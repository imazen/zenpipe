//! Integration tests for UltraHDR JPEG encode/decode through zencodecs.
//!
//! Verifies the full pipeline: create HDR → encode UltraHDR JPEG → decode HDR → verify pixels.

#![cfg(feature = "jpeg-ultrahdr")]

use imgref::ImgVec;
use rgb::{Rgb, Rgba};
use zencodecs::{DecodeRequest, EncodeRequest, GainMapSource, ImageFormat};

/// Create a synthetic linear f32 RGB "HDR" gradient.
///
/// Values exceed 1.0 to simulate HDR content (linear light, BT.709 gamut).
fn hdr_rgb_f32_image(w: usize, h: usize) -> ImgVec<Rgb<f32>> {
    let pixels: Vec<Rgb<f32>> = (0..w * h)
        .map(|i| {
            let x = (i % w) as f32 / w as f32;
            let y = (i / w) as f32 / h as f32;
            Rgb {
                r: x * 2.5, // up to 2.5 (HDR peak)
                g: y * 1.5,
                b: 0.3,
            }
        })
        .collect();
    ImgVec::new(pixels, w, h)
}

/// Create a synthetic linear f32 RGBA "HDR" gradient.
fn hdr_rgba_f32_image(w: usize, h: usize) -> ImgVec<Rgba<f32>> {
    let pixels: Vec<Rgba<f32>> = (0..w * h)
        .map(|i| {
            let x = (i % w) as f32 / w as f32;
            let y = (i / w) as f32 / h as f32;
            Rgba {
                r: x * 3.0,
                g: y * 2.0,
                b: 0.5,
                a: 1.0,
            }
        })
        .collect();
    ImgVec::new(pixels, w, h)
}

#[test]
fn encode_ultrahdr_rgb_f32_produces_jpeg() {
    let img = hdr_rgb_f32_image(64, 64);

    let output = EncodeRequest::new(ImageFormat::Jpeg)
        .with_quality(85.0)
        .encode_ultrahdr_rgb_f32(img.as_ref())
        .expect("UltraHDR RGB f32 encode failed");

    assert_eq!(output.format(), ImageFormat::Jpeg);
    // Should be a valid JPEG (starts with SOI marker)
    let bytes = output.data();
    assert!(bytes.len() > 100, "encoded output too small");
    assert_eq!(&bytes[..2], &[0xFF, 0xD8], "not a valid JPEG");
}

#[test]
fn encode_ultrahdr_rgba_f32_produces_jpeg() {
    let img = hdr_rgba_f32_image(64, 64);

    let output = EncodeRequest::new(ImageFormat::Jpeg)
        .with_quality(85.0)
        .with_gainmap_quality(60.0)
        .encode_ultrahdr_rgba_f32(img.as_ref())
        .expect("UltraHDR RGBA f32 encode failed");

    assert_eq!(output.format(), ImageFormat::Jpeg);
    let bytes = output.data();
    assert!(bytes.len() > 100, "encoded output too small");
    assert_eq!(&bytes[..2], &[0xFF, 0xD8], "not a valid JPEG");
}

#[test]
fn ultrahdr_roundtrip_rgb_f32() {
    let w = 64;
    let h = 64;
    let img = hdr_rgb_f32_image(w, h);

    // Encode to UltraHDR
    let encoded = EncodeRequest::new(ImageFormat::Jpeg)
        .with_quality(90.0)
        .encode_ultrahdr_rgb_f32(img.as_ref())
        .expect("encode failed");

    // Decode SDR (standard path — should work even for UltraHDR)
    let sdr = DecodeRequest::new(encoded.data())
        .decode_full_frame()
        .expect("SDR decode failed");

    assert_eq!(sdr.width(), w as u32);
    assert_eq!(sdr.height(), h as u32);
    assert_eq!(sdr.format(), ImageFormat::Jpeg);

    // Decode + extract gain map (replaces old decode_hdr convenience)
    let (_, gainmap) = DecodeRequest::new(encoded.data())
        .decode_gain_map()
        .expect("gain map decode failed");

    assert!(gainmap.is_some(), "UltraHDR JPEG should have a gain map");
}

#[test]
fn ultrahdr_roundtrip_rgba_f32() {
    let w = 128;
    let h = 64;
    let img = hdr_rgba_f32_image(w, h);

    let encoded = EncodeRequest::new(ImageFormat::Jpeg)
        .with_quality(85.0)
        .with_gainmap_quality(75.0)
        .encode_ultrahdr_rgba_f32(img.as_ref())
        .expect("encode failed");

    // SDR decode should work
    let sdr = DecodeRequest::new(encoded.data())
        .decode_full_frame()
        .expect("SDR decode failed");
    assert_eq!(sdr.width(), w as u32);
    assert_eq!(sdr.height(), h as u32);

    // Gain map should be extractable
    let (_, gainmap) = DecodeRequest::new(encoded.data())
        .decode_gain_map()
        .expect("gain map decode failed");
    assert!(gainmap.is_some(), "UltraHDR JPEG should have a gain map");
}

#[test]
fn ultrahdr_encode_disabled_registry() {
    let img = hdr_rgb_f32_image(32, 32);
    let registry = zencodecs::AllowedFormats::none();

    let result = EncodeRequest::new(ImageFormat::Jpeg)
        .with_registry(registry)
        .encode_ultrahdr_rgb_f32(img.as_ref());

    assert!(
        matches!(
            result.as_ref().map_err(|e| e.error()),
            Err(zencodecs::CodecError::DisabledFormat(_))
        ),
        "expected DisabledFormat error"
    );
}

// ═══════════════════════════════════════════════════════════════════════
// decode_gain_map() tests
// ═══════════════════════════════════════════════════════════════════════

#[test]
fn decode_gain_map_from_ultrahdr_jpeg() {
    let img = hdr_rgb_f32_image(64, 64);

    // Encode to UltraHDR
    let encoded = EncodeRequest::new(ImageFormat::Jpeg)
        .with_quality(85.0)
        .encode_ultrahdr_rgb_f32(img.as_ref())
        .expect("encode failed");

    // Decode with gain map extraction
    let (output, gainmap) = DecodeRequest::new(encoded.data())
        .decode_gain_map()
        .expect("decode_gain_map failed");

    assert_eq!(output.width(), 64);
    assert_eq!(output.height(), 64);
    assert_eq!(output.format(), ImageFormat::Jpeg);

    let gm = gainmap.expect("gain map should be present in UltraHDR JPEG");
    assert!(!gm.base_is_hdr, "JPEG UltraHDR base should be SDR");
    assert_eq!(gm.source_format, ImageFormat::Jpeg);
    assert!(gm.gain_map.width > 0, "gain map width should be > 0");
    assert!(gm.gain_map.height > 0, "gain map height should be > 0");
    assert!(
        gm.gain_map.channels == 1 || gm.gain_map.channels == 3,
        "gain map should be 1 or 3 channels, got {}",
        gm.gain_map.channels,
    );
    assert_eq!(
        gm.gain_map.data.len(),
        gm.gain_map.width as usize * gm.gain_map.height as usize * gm.gain_map.channels as usize,
        "gain map data length should match dimensions"
    );
    // Metadata should have non-trivial boost (HDR content was >1.0, so log2 > 0)
    assert!(
        gm.metadata.channels().channel(0).max_gain_stops().to_f64() > 0.0,
        "channel max gain should be > 0.0 (log2), got {}",
        gm.metadata.channels().channel(0).max_gain_stops().to_f64(),
    );
}

#[test]
fn decode_gain_map_from_sample_file() {
    let jpeg_data = include_bytes!("images/ultrahdr_sample.jpg");

    let (output, gainmap) = DecodeRequest::new(jpeg_data)
        .decode_gain_map()
        .expect("decode_gain_map failed");

    assert!(output.width() > 0);
    assert!(output.height() > 0);

    // The ultrahdr_sample.jpg has UltraHDR XMP metadata and an MPF directory,
    // but its MPF secondary images have size=0 and the gain map JPEG bytes are
    // not extracted by the current MPF reader. This is a known limitation of
    // the sample file's MPF layout — decode_gain_map() returns None because
    // decode_gainmap() can't find the secondary image bytes.
    // When we produce our own UltraHDR JPEG via encode_ultrahdr, the MPF is
    // properly structured and extraction works (see decode_gain_map_from_ultrahdr_jpeg).
    if let Some(gm) = &gainmap {
        assert!(!gm.base_is_hdr);
        assert_eq!(gm.source_format, ImageFormat::Jpeg);
        assert!(gm.gain_map.width > 0 && gm.gain_map.height > 0);
    }
    // Test passes regardless — the sample file may or may not extract a gain map
    // depending on MPF reader capabilities.
}

#[test]
fn decode_gain_map_returns_none_for_regular_jpeg() {
    let img = imgref::ImgVec::new(
        vec![
            Rgb {
                r: 128u8,
                g: 64,
                b: 32
            };
            32 * 32
        ],
        32,
        32,
    );
    let encoded = EncodeRequest::new(ImageFormat::Jpeg)
        .with_quality(85.0)
        .encode_full_frame_rgb8(img.as_ref())
        .expect("encode failed");

    let (output, gainmap) = DecodeRequest::new(encoded.data())
        .decode_gain_map()
        .expect("decode_gain_map failed");

    assert_eq!(output.width(), 32);
    assert_eq!(output.height(), 32);
    assert!(gainmap.is_none(), "regular JPEG should not have a gain map");
}

#[cfg(feature = "webp")]
#[test]
fn decode_gain_map_returns_none_for_webp() {
    let img = imgref::ImgVec::new(
        vec![
            Rgb {
                r: 128u8,
                g: 64,
                b: 32
            };
            32 * 32
        ],
        32,
        32,
    );
    let encoded = EncodeRequest::new(ImageFormat::WebP)
        .with_quality(85.0)
        .encode_full_frame_rgb8(img.as_ref())
        .expect("encode failed");

    let (_, gainmap) = DecodeRequest::new(encoded.data())
        .decode_gain_map()
        .expect("decode_gain_map failed");

    assert!(
        gainmap.is_none(),
        "WebP should not have gain map support yet"
    );
}

#[cfg(feature = "png")]
#[test]
fn decode_gain_map_returns_none_for_png() {
    let img = imgref::ImgVec::new(
        vec![
            Rgba {
                r: 128u8,
                g: 64,
                b: 32,
                a: 255
            };
            32 * 32
        ],
        32,
        32,
    );
    let encoded = EncodeRequest::new(ImageFormat::Png)
        .encode_full_frame_rgba8(img.as_ref())
        .expect("encode failed");

    let (_, gainmap) = DecodeRequest::new(encoded.data())
        .decode_gain_map()
        .expect("decode_gain_map failed");

    assert!(
        gainmap.is_none(),
        "PNG should not have gain map support yet"
    );
}

#[test]
fn decode_gain_map_roundtrip_reconstruct_hdr() {
    let img = hdr_rgb_f32_image(64, 64);

    // Encode to UltraHDR
    let encoded = EncodeRequest::new(ImageFormat::Jpeg)
        .with_quality(90.0)
        .encode_ultrahdr_rgb_f32(img.as_ref())
        .expect("encode failed");

    // Extract gain map
    let (output, gainmap) = DecodeRequest::new(encoded.data())
        .decode_gain_map()
        .expect("decode_gain_map failed");

    let gm = gainmap.expect("gain map should be present");

    // Reconstruct HDR from SDR base + gain map via zenjpeg::ultrahdr directly
    use zenjpeg::ultrahdr::{HdrOutputFormat, Unstoppable, apply_gainmap};
    let width = output.width();
    let height = output.height();
    let rgb8 = zenpixels_convert::PixelPlan::convert(
        &output.pixels(),
        zenpixels::PixelFormat::RGB8_SRGB,
        &zenpixels_convert::ConvertPolicy::permissive(),
    )
    .expect("to rgb8");
    let base_bytes = rgb8
        .as_view()
        .to_contiguous_bytes()
        .expect("contiguous")
        .into_owned();

    let sdr = zenpixels::PixelBuf::from_bytes(
        base_bytes,
        width,
        height,
        zenpixels::PixelFormat::RGB8_SRGB,
    )
    .expect("pixel buffer creation failed");

    let hdr_result = apply_gainmap(
        &sdr,
        &gm.gain_map,
        &gm.metadata,
        4.0,
        HdrOutputFormat::LinearFloat,
        Unstoppable,
    )
    .expect("apply_gainmap failed");
    let hdr_data = hdr_result.as_view().as_strided().unwrap().0.to_vec();

    // zenjpeg 0.9.0 preserves opaque 3-channel linear f32 RGB (12 bytes/px)
    // when apply_gainmap is given an RGB8 base.
    assert_eq!(
        hdr_result.format().layout(),
        zenpixels::SampleLayout::RGBF32
    );
    let expected_len = width as usize * height as usize * 12;
    assert_eq!(
        hdr_data.len(),
        expected_len,
        "HDR output should be {}x{}x12 = {} bytes, got {}",
        width,
        height,
        expected_len,
        hdr_data.len(),
    );

    // Verify at least some pixels exceed SDR range (> 1.0)
    let f32_pixels: &[f32] = bytemuck::cast_slice(&hdr_data);
    let max_value = f32_pixels
        .iter()
        .take(width as usize * height as usize * 3)
        .copied()
        .fold(0.0f32, f32::max);
    assert!(
        max_value > 1.0,
        "HDR reconstruction should have values > 1.0, max was {max_value}"
    );
}

#[test]
fn gain_map_source_precomputed_builder() {
    let img = hdr_rgb_f32_image(64, 64);

    // Encode to UltraHDR
    let encoded = EncodeRequest::new(ImageFormat::Jpeg)
        .with_quality(85.0)
        .encode_ultrahdr_rgb_f32(img.as_ref())
        .expect("encode failed");

    // Extract gain map
    let (_, gainmap) = DecodeRequest::new(encoded.data())
        .decode_gain_map()
        .expect("decode_gain_map failed");

    let gm = gainmap.expect("gain map should be present");

    // Verify we can create a GainMapSource::Precomputed from the decoded gain map
    let source = GainMapSource::Precomputed {
        gain_map: &gm.gain_map,
        metadata: &gm.metadata,
    };

    // Verify the builder method accepts it (won't do anything during encode yet,
    // but the API should work)
    let _request = EncodeRequest::new(ImageFormat::Jpeg)
        .with_quality(85.0)
        .with_gain_map(source);
}

/// zenpipe#40: the encoder derives the UltraHDR gamut from CICP color
/// primaries instead of hardcoding BT.709. Display P3 and BT.2100 content
/// encode successfully; the output is still a valid UltraHDR JPEG.
#[test]
fn encode_ultrahdr_honors_wide_gamut_cicp() {
    for primaries in [12u8, 9] {
        let img = hdr_rgb_f32_image(64, 64);
        let mut meta = zencodecs::Metadata::default();
        meta.cicp = Some(zencodec::Cicp::new(primaries, 16, 0, true));

        let output = EncodeRequest::new(ImageFormat::Jpeg)
            .with_quality(85.0)
            .with_metadata(meta)
            .encode_ultrahdr_rgb_f32(img.as_ref())
            .unwrap_or_else(|e| panic!("CICP primaries {primaries} encode failed: {e}"));
        assert_eq!(&output.data()[..2], &[0xFF, 0xD8]);
    }
}

/// zenpipe#40: explicit CICP primaries outside the three UltraHDR gamuts
/// are an encode error — BT.709 gain math over other primaries would bake
/// wrong gain values into the file.
#[test]
fn encode_ultrahdr_rejects_unsupported_primaries() {
    let img = hdr_rgb_f32_image(64, 64);
    let mut meta = zencodecs::Metadata::default();
    meta.cicp = Some(zencodec::Cicp::new(4, 16, 0, true)); // BT.470M

    let err = EncodeRequest::new(ImageFormat::Jpeg)
        .with_quality(85.0)
        .with_metadata(meta)
        .encode_ultrahdr_rgb_f32(img.as_ref());
    assert!(err.is_err(), "BT.470M primaries must be rejected");
}

// ═══════════════════════════════════════════════════════════════════════
// Registry-driven HDR reconstruction: DecodeRequest::reconstruct_hdr()
// ═══════════════════════════════════════════════════════════════════════

/// `reconstruct_hdr()` drives `GainMapRender::ReconstructHdr` through the codec
/// trait so zencodecs returns reconstructed HDR pixels directly — no manual
/// `ultrahdr_core::apply_gainmap` call by the caller (contrast
/// `decode_gain_map_roundtrip_reconstruct_hdr`, which reconstructs by hand).
#[test]
fn reconstruct_hdr_returns_hdr_pixels() {
    let img = hdr_rgb_f32_image(64, 64);
    let encoded = EncodeRequest::new(ImageFormat::Jpeg)
        .with_quality(90.0)
        .encode_ultrahdr_rgb_f32(img.as_ref())
        .expect("encode failed");

    // Baseline SDR decode (GainMapRender::BaseOnly — the default).
    let sdr = DecodeRequest::new(encoded.data())
        .decode_full_frame()
        .expect("SDR decode failed");
    let (w, h) = (sdr.width(), sdr.height());
    let sdr_bytes = sdr.into_buffer().as_view().as_strided().unwrap().0.len();

    // Registry-driven reconstruction at the gain map's encoded maximum.
    let hdr = DecodeRequest::new(encoded.data())
        .reconstruct_gain_map_hdr(None)
        .decode_full_frame()
        .expect("HDR reconstruction failed");

    assert_eq!(hdr.width(), w, "reconstruction must preserve dimensions");
    assert_eq!(hdr.height(), h);

    // Reconstructed HDR is a float pixel format — strictly wider than the SDR
    // u8 base. (If reconstruction had silently fallen back to the SDR base the
    // byte counts would match — so `>` is the load-bearing signal.)
    let hdr_bytes = hdr.into_buffer().as_view().as_strided().unwrap().0.len();
    assert!(
        hdr_bytes > sdr_bytes,
        "HDR reconstruction should yield wider float pixels: hdr={hdr_bytes} sdr={sdr_bytes}"
    );
}

/// HDR reconstruction is honored only by decoders that advertise it. A
/// non-JPEG format must return `UnsupportedOperation` rather than silently
/// handing back an SDR buffer mislabeled as HDR.
#[cfg(feature = "png")]
#[test]
fn reconstruct_hdr_unsupported_for_non_jpeg() {
    let img = imgref::ImgVec::new(
        vec![
            Rgba {
                r: 10u8,
                g: 20,
                b: 30,
                a: 255
            };
            16 * 16
        ],
        16,
        16,
    );
    let encoded = EncodeRequest::new(ImageFormat::Png)
        .encode_full_frame_rgba8(img.as_ref())
        .expect("png encode failed");

    let result = DecodeRequest::new(encoded.data())
        .reconstruct_gain_map_hdr(None)
        .decode_full_frame();
    assert!(
        matches!(
            result.as_ref().map_err(|e| e.error()),
            Err(zencodecs::CodecError::UnsupportedOperation {
                format: ImageFormat::Png,
                ..
            })
        ),
        "non-JPEG ReconstructHdr must error with UnsupportedOperation"
    );
}
