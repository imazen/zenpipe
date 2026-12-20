//! Integration tests for configurable [`OrientationMode`] (`Bake` vs `PreserveCarrier`).
//!
//! `OrientationMode::PreserveCarrier` streams stored row order end-to-end on
//! carrier-capable targets (`JPEG`, `PNG`, `WebP`, `AVIF`, `JXL`, `TIFF`),
//! transforming transposable crop/resize coordinates into stored space and
//! writing the EXIF/container orientation tag with zero raster rotation
//! materialization. Targets without an orientation carrier (`BMP`) fall back
//! transparently to `Bake`.

#![cfg(all(
    feature = "job",
    feature = "nodes-jpeg",
    feature = "nodes-webp",
    feature = "nodes-bmp",
    feature = "nodes-resize",
    feature = "nodes-layout"
))]

use zencodec::{Orientation, OrientationHint};
use zenpipe::job::{ImageJob, OrientationMode};
use zenpipe::trace::TraceConfig;

/// Build a minimal little-endian EXIF TIFF blob carrying only the Orientation tag.
fn exif_with_orientation(value: u16) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"II");
    v.extend_from_slice(&42u16.to_le_bytes());
    v.extend_from_slice(&8u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&0x0112u16.to_le_bytes());
    v.extend_from_slice(&3u16.to_le_bytes());
    v.extend_from_slice(&1u32.to_le_bytes());
    v.extend_from_slice(&value.to_le_bytes());
    v.extend_from_slice(&0u16.to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v
}

/// Encode an asymmetric `stored_w × stored_h` RGB JPEG carrying EXIF Orientation 6 (Rotate90).
///
/// The 4 quadrants have distinct colors so any rotation/swap error is immediately visible.
fn make_rotate90_jpeg(stored_w: u32, stored_h: u32) -> Vec<u8> {
    let mut pixels = Vec::with_capacity((stored_w * stored_h * 3) as usize);
    for y in 0..stored_h {
        for x in 0..stored_w {
            let (r, g, b) = match (x < stored_w / 2, y < stored_h / 2) {
                (true, true) => (220u8, 40, 40),  // top-left stored: red
                (false, true) => (40, 210, 40),   // top-right stored: green
                (true, false) => (40, 40, 220),   // bottom-left stored: blue
                (false, false) => (220, 220, 40), // bottom-right stored: yellow
            };
            pixels.extend_from_slice(&[r, g, b]);
        }
    }
    let view = zenpixels::PixelView::new(
        &pixels,
        stored_w,
        stored_h,
        stored_w as usize * 3,
        &zenpixels::formats::RGB8_SRGB,
    )
    .expect("pixel view");
    zencodecs::EncodeRequest::new(zencodec::ImageFormat::Jpeg)
        .with_quality(95.0)
        .with_orientation_mode(zencodec::encode::EncodeOrientation::PreserveStored)
        .with_metadata(
            zencodec::Metadata::none()
                .with_exif(exif_with_orientation(6))
                .with_orientation(Orientation::Rotate90),
        )
        .encode(view)
        .expect("encode rotate90 jpeg")
        .into_vec()
}

#[test]
fn preserve_carrier_streams_rotate90_resize_without_orientation_materialization() {
    // Stored 64x32 with EXIF Rotate90 -> displays upright as 32x64.
    let input = make_rotate90_jpeg(64, 32);
    let raw_in = zencodecs::from_bytes(&input).expect("probe input");
    assert_eq!((raw_in.width, raw_in.height), (64, 32));
    assert_eq!(raw_in.orientation, Orientation::Rotate90);

    // Resize to upright 16x32.
    let resize_nodes: Vec<Box<dyn zennode::NodeInstance>> =
        vec![Box::new(zenpipe::zennode_defs::Resize {
            w: 16,
            h: 32,
            ..Default::default()
        })];

    let trace_cfg = TraceConfig::full();
    let preserve = ImageJob::new()
        .add_input(0, input.clone())
        .add_output(1)
        .with_nodes(&resize_nodes)
        .with_orientation_mode(OrientationMode::PreserveCarrier)
        .with_trace(&trace_cfg)
        .with_output_extension("jpg")
        .run()
        .expect("PreserveCarrier job should succeed");

    // Trace must record zero orientation materialization barriers.
    let trace = preserve.trace.as_ref().expect("trace present");
    let mat_count = trace
        .graph
        .entries
        .iter()
        .filter(|e| e.materializes)
        .count();
    assert_eq!(
        mat_count, 0,
        "PreserveCarrier resize must stream with zero materialization, got {mat_count}"
    );

    let out_bytes = &preserve.encode_results[0].bytes;
    let raw_out = zencodecs::from_bytes(out_bytes).expect("probe output");
    assert_eq!(
        (raw_out.width, raw_out.height),
        (32, 16),
        "stored dimensions must stay transposed (32x16)"
    );
    assert_eq!(
        raw_out.orientation,
        Orientation::Rotate90,
        "output must carry Rotate90 orientation tag"
    );

    // Upright decode of PreserveCarrier output must be 16x32 with Rotate90 quadrants in place.
    let upright = zencodecs::DecodeRequest::new(out_bytes)
        .with_orientation(OrientationHint::Correct)
        .decode_full_frame()
        .expect("decode upright");
    assert_eq!((upright.width(), upright.height()), (16, 32));
    assert_eq!(upright.info().orientation, Orientation::Identity);

    // After Rotate90 CW of stored (TL=red, TR=green, BL=blue, BR=yellow):
    // upright TL = blue, TR = red, BL = yellow, BR = green.
    let view = upright.pixels();
    let bpp = upright.pixel_format().layout().bytes_per_pixel();
    let sample_rgb = |x: u32, y: u32| -> [u8; 3] {
        let row = view.row(y);
        let off = x as usize * bpp;
        [row[off], row[off + 1], row[off + 2]]
    };
    let tl = sample_rgb(4, 8);
    let tr = sample_rgb(12, 8);
    let bl = sample_rgb(4, 24);
    let br = sample_rgb(12, 24);
    assert!(
        tl[2] > 180 && tl[0] < 80,
        "upright TL should be blue, got {tl:?}"
    );
    assert!(
        tr[0] > 180 && tr[1] < 80,
        "upright TR should be red, got {tr:?}"
    );
    assert!(
        bl[0] > 180 && bl[1] > 180 && bl[2] < 80,
        "upright BL should be yellow, got {bl:?}"
    );
    assert!(
        br[1] > 170 && br[0] < 80,
        "upright BR should be green, got {br:?}"
    );
}

#[test]
fn preserve_carrier_falls_back_to_bake_for_carrierless_bmp() {
    let input = make_rotate90_jpeg(64, 32);
    let result = ImageJob::new()
        .add_input(0, input)
        .add_output(1)
        .with_orientation_mode(OrientationMode::PreserveCarrier)
        .with_output_extension("bmp")
        .run()
        .expect("PreserveCarrier -> BMP should fall back cleanly to Bake");

    let decoded = zencodecs::DecodeRequest::new(&result.encode_results[0].bytes)
        .decode_full_frame()
        .expect("decode bmp");
    assert_eq!((decoded.width(), decoded.height()), (32, 64));
    assert_eq!(decoded.info().orientation, Orientation::Identity);
}
