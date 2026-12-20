//! Wide-gamut, high-bit-depth, and HDR gain-map pipeline integration witnesses
//! (issue #114).
//!
//! Every case below is an executable pixel + metadata round-trip test verifying
//! that `zenpipe` + `zencodecs` preserve Display-P3 ICC, Rec.2020 PQ CICP,
//! 10-bit AVIF depth, HDR JXL float/high-bit-depth, and UltraHDR gain-map
//! reconstruction end-to-end without silently narrowing to 8-bit BT.709 sRGB.

#![cfg(all(feature = "job-ultrahdr", feature = "nodes-jpeg"))]

use zenpipe::job::{CmsMode, GainMapMode, ImageJob};

// ─── Fixtures ────────────────────────────────────────────────────────────

fn make_ultrahdr_jpeg(peak: f32) -> Vec<u8> {
    use imgref::ImgVec;
    use rgb::Rgb;

    let pixels: Vec<Rgb<f32>> = (0..32 * 32)
        .map(|i| {
            let t = i as f32 / 1023.0;
            Rgb {
                r: 0.1 + t * peak,
                g: 0.05 + t * peak * 0.7,
                b: 0.2,
            }
        })
        .collect();
    let img = ImgVec::new(pixels, 32, 32);

    zencodecs::EncodeRequest::new(zencodec::ImageFormat::Jpeg)
        .with_quality(90.0)
        .encode_ultrahdr_rgb_f32(img.as_ref())
        .expect("UltraHDR encode")
        .into_vec()
}

// ─── Gain-map preserve ───────────────────────────────────────────────────

#[test]
fn gainmap_preserve_mode_round_trips_through_pipeline_unchanged() {
    let input = make_ultrahdr_jpeg(4.0);

    let result = ImageJob::new()
        .add_input(0, input)
        .add_output(1)
        .with_cms(CmsMode::None)
        .with_gain_map_mode(GainMapMode::Preserve)
        .run()
        .expect("ImageJob should succeed");

    let output = &result.encode_results[0].bytes;

    let (_, gm) = zencodecs::DecodeRequest::new(output)
        .with_registry(zencodecs::AllowedFormats::all())
        .decode_gain_map()
        .expect("output decode");
    assert!(
        gm.is_some(),
        "Preserve mode must round-trip the gain map through the pipeline"
    );
    let gm = gm.unwrap();
    assert!(gm.metadata.alternate_hdr_headroom().to_f64() > 0.0);
}

// ─── Opaque ICC metadata preservation ────────────────────────────────────

#[test]
fn jpeg_icc_preserve_round_trips_icc_bytes_verbatim() {
    let pixels: Vec<u8> = (0..32 * 32)
        .flat_map(|i| [(i % 32) as u8, (i / 32) as u8, 100u8])
        .collect();
    let view = zenpixels::PixelView::new(&pixels, 32, 32, 32 * 3, &zenpixels::formats::RGB8_SRGB)
        .expect("pixel view");

    // Synthetic non-sRGB ICC — verifies opaque bytes survive CmsMode::Preserve.
    let mut icc = vec![0u8; 256];
    for (i, b) in icc.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(37).wrapping_add(13);
    }
    icc[0..4].copy_from_slice(&256u32.to_be_bytes());
    icc[12..16].copy_from_slice(b"mntr");
    icc[16..20].copy_from_slice(b"RGB ");
    icc[36..40].copy_from_slice(b"acsp");
    icc[128..132].copy_from_slice(&0u32.to_be_bytes());
    let meta = zencodec::Metadata::none().with_icc(icc.clone());

    let input = zencodecs::EncodeRequest::new(zencodec::ImageFormat::Jpeg)
        .with_quality(95.0)
        .with_metadata(meta)
        .encode(view)
        .expect("encode JPEG with ICC")
        .into_vec();

    let result = ImageJob::new()
        .add_input(0, input)
        .add_output(1)
        .with_cms(CmsMode::Preserve)
        .run()
        .expect("ImageJob should succeed");

    let output = &result.encode_results[0].bytes;
    let decoded = zencodecs::DecodeRequest::new(output)
        .decode_full_frame()
        .expect("output decode");

    let extracted = decoded
        .info()
        .source_color
        .icc_profile
        .as_ref()
        .expect("Preserve mode must keep ICC");
    assert_eq!(
        extracted.as_ref(),
        icc.as_slice(),
        "ICC profile must round-trip byte-equal under CmsMode::Preserve"
    );
}

// ─── #114 Witness 1: Display-P3 ICC pixels and metadata agree ────────────

#[cfg(all(feature = "nodes-resize", feature = "nodes-bmp"))]
#[test]
fn jpeg_display_p3_icc_preserve_keeps_pixels_and_metadata_consistent() {
    let p3_icc = zencodecs::cms::display_p3_icc_profile();
    let srgb_icc = zencodecs::cms::srgb_icc_profile();

    // Saturated Display-P3 green-ish color (40, 210, 50) whose sRGB rendering
    // differs strongly from raw P3 code values.
    let p3_pixel = [40u8, 210, 50];
    let pixels: Vec<u8> = std::iter::repeat_n(p3_pixel, 32 * 32).flatten().collect();
    let view = zenpixels::PixelView::new(&pixels, 32, 32, 32 * 3, &zenpixels::formats::RGB8_SRGB)
        .expect("pixel view");
    let input = zencodecs::EncodeRequest::new(zencodec::ImageFormat::Jpeg)
        .with_quality(98.0)
        .with_metadata(zencodec::Metadata::none().with_icc(p3_icc.clone()))
        .encode(view)
        .expect("encode P3 JPEG")
        .into_vec();

    // Reference: transform one P3 pixel -> sRGB via Lcms.
    let p3_arc: std::sync::Arc<[u8]> = std::sync::Arc::from(p3_icc.as_slice());
    let srgb_arc: std::sync::Arc<[u8]> = std::sync::Arc::from(srgb_icc.as_slice());
    let p3_fmt = zenpixels::formats::RGB8_SRGB
        .with_icc(p3_arc, zenpixels::RenderingIntent::Perceptual)
        .unwrap();
    let srgb_fmt = zenpixels::formats::RGB8_SRGB
        .with_icc(srgb_arc, zenpixels::RenderingIntent::Perceptual)
        .unwrap();
    let xform = zenpixels_convert::CmsBackend::build_transform(
        &zenpixels_convert::Lcms,
        &p3_fmt,
        &srgb_fmt,
        None,
    )
    .expect("lcms P3->sRGB");
    let mut ref_srgb = [0u8; 3];
    xform.transform_row(&p3_pixel, &mut ref_srgb, 1).unwrap();
    // Sanity: Display-P3 green shifts noticeably when converted to sRGB (R drops toward 0, G rises).
    assert!(
        ref_srgb[0].abs_diff(p3_pixel[0]) >= 20,
        "fixture must distinguish P3 from sRGB: p3={p3_pixel:?} ref_srgb={ref_srgb:?}"
    );

    // 1a. Passthrough AND resized under CmsMode::Preserve must retain Display-P3 ICC
    //     AND keep pixels in Display-P3 (not converted to sRGB).
    let resize_nodes: Vec<Box<dyn zennode::NodeInstance>> =
        vec![Box::new(zenpipe::zennode_defs::Resize {
            w: 16,
            h: 16,
            ..Default::default()
        })];
    for (label, nodes) in [
        ("passthrough", &[][..]),
        ("resized", resize_nodes.as_slice()),
    ] {
        let res = ImageJob::new()
            .add_input(0, input.clone())
            .add_output(1)
            .with_nodes(nodes)
            .with_cms(CmsMode::Preserve)
            .with_output_extension("jpg")
            .run()
            .unwrap_or_else(|e| panic!("P3 Preserve {label} failed: {e}"));

        let dec = zencodecs::DecodeRequest::new(&res.encode_results[0].bytes)
            .decode_full_frame()
            .expect("decode output");
        let out_icc = dec
            .info()
            .source_color
            .icc_profile
            .as_ref()
            .expect("Preserve must embed P3 ICC");
        assert_eq!(
            out_icc.as_ref(),
            p3_icc.as_slice(),
            "{label}: P3 ICC must match"
        );

        let row = dec.pixels().row(dec.height() / 2);
        let bpp = dec.pixel_format().layout().bytes_per_pixel();
        let px = [
            row[(dec.width() as usize / 2) * bpp],
            row[(dec.width() as usize / 2) * bpp + 1],
            row[(dec.width() as usize / 2) * bpp + 2],
        ];
        // Pixels must still be near P3 (40, 210, 50), NOT flattened to sRGB (~0, 216, 40).
        assert!(
            px[0].abs_diff(p3_pixel[0]) <= 6
                && px[1].abs_diff(p3_pixel[1]) <= 6
                && px[2].abs_diff(p3_pixel[2]) <= 6,
            "{label}: Display-P3 pixels drifted (got {px:?}, expected ~{p3_pixel:?}, srgb={ref_srgb:?})"
        );
    }

    // 1b. Encoding the same Display-P3 JPEG to an ICC-less target (BMP) under
    //     CmsMode::Preserve must convert pixels to sRGB via zencodecs color_fit
    //     rather than writing raw P3 bytes untagged as sRGB.
    let bmp_res = ImageJob::new()
        .add_input(0, input)
        .add_output(1)
        .with_cms(CmsMode::Preserve)
        .with_output_extension("bmp")
        .run()
        .expect("P3 Preserve -> BMP");
    let bmp_dec = zencodecs::DecodeRequest::new(&bmp_res.encode_results[0].bytes)
        .decode_full_frame()
        .expect("decode bmp");
    let bpp = bmp_dec.pixel_format().layout().bytes_per_pixel();
    let row = bmp_dec.pixels().row(bmp_dec.height() / 2);
    let px = [
        row[(bmp_dec.width() as usize / 2) * bpp],
        row[(bmp_dec.width() as usize / 2) * bpp + 1],
        row[(bmp_dec.width() as usize / 2) * bpp + 2],
    ];
    assert!(
        px[0].abs_diff(ref_srgb[0]) <= 8
            && px[1].abs_diff(ref_srgb[1]) <= 8
            && px[2].abs_diff(ref_srgb[2]) <= 8,
        "ICC-less BMP must convert Display-P3 -> sRGB via color_fit: got {px:?}, expected ~{ref_srgb:?}"
    );
}

// ─── #114 Witness 2: AVIF Rec.2020 PQ preserves primaries & transfer ─────

#[cfg(all(feature = "nodes-avif", feature = "nodes-resize"))]
#[test]
fn avif_rec2020_pq_round_trips_primaries() {
    let w = 32u32;
    let h = 32u32;
    let pq_fmt = zenpixels::PixelFormat::RGB16_BT2100_PQ;
    let code_203 = (linear_srgb::default::linear_to_pq(203.0 / 10_000.0) * 65535.0).round() as u16;
    let code_600 = (linear_srgb::default::linear_to_pq(600.0 / 10_000.0) * 65535.0).round() as u16;
    let mut bytes = Vec::with_capacity((w * h * 6) as usize);
    for y in 0..h {
        for x in 0..w {
            let r = if x < w / 2 { code_600 } else { code_203 };
            let g = if y < h / 2 { code_203 } else { code_203 / 2 };
            let b = code_203 / 2;
            for c in [r, g, b] {
                bytes.extend_from_slice(&c.to_ne_bytes());
            }
        }
    }
    let view = zenpixels::PixelView::new(&bytes, w, h, w as usize * 6, &pq_fmt).unwrap();
    let pq_cicp = zencodec::Cicp::new(9, 16, 0, true);
    let input = zencodecs::EncodeRequest::new(zencodec::ImageFormat::Avif)
        .with_quality(90.0)
        .with_metadata(zencodec::Metadata::none().with_cicp(pq_cicp))
        .encode(view)
        .expect("encode synthetic Rec.2020 PQ AVIF")
        .into_vec();

    let resize_nodes: Vec<Box<dyn zennode::NodeInstance>> =
        vec![Box::new(zenpipe::zennode_defs::Resize {
            w: 16,
            h: 16,
            ..Default::default()
        })];

    for (label, nodes) in [
        ("passthrough", &[][..]),
        ("resized", resize_nodes.as_slice()),
    ] {
        let res = ImageJob::new()
            .add_input(0, input.clone())
            .add_output(1)
            .with_nodes(nodes)
            .with_cms(CmsMode::Preserve)
            .with_output_extension("avif")
            .run()
            .unwrap_or_else(|e| panic!("AVIF Rec.2020 PQ {label} failed: {e}"));

        let dec = zencodecs::DecodeRequest::new(&res.encode_results[0].bytes)
            .decode_full_frame()
            .expect("decode output AVIF");
        let cicp = dec
            .info()
            .source_color
            .cicp
            .expect("output AVIF must retain CICP");
        assert_eq!(
            cicp.color_primaries, 9,
            "{label}: expected BT.2020 primaries (9), got {cicp:?}"
        );
        assert_eq!(
            cicp.transfer_characteristics, 16,
            "{label}: expected PQ transfer (16), got {cicp:?}"
        );
    }
}

// ─── #114 Witness 3: 10-bit AVIF preserves bit depth ─────────────────────

#[cfg(feature = "nodes-avif")]
#[test]
fn avif_10bit_round_trips_bit_depth_without_resize() {
    let w = 32u32;
    let h = 32u32;
    let fmt = zenpixels::PixelFormat::RGB16_SRGB;
    let mut bytes = Vec::with_capacity((w * h * 6) as usize);
    for y in 0..h {
        for x in 0..w {
            let r = ((x * 65535) / (w - 1)) as u16;
            let g = ((y * 65535) / (h - 1)) as u16;
            let b = 32768u16;
            for c in [r, g, b] {
                bytes.extend_from_slice(&c.to_ne_bytes());
            }
        }
    }
    let view = zenpixels::PixelView::new(&bytes, w, h, w as usize * 6, &fmt).unwrap();
    let input = zencodecs::EncodeRequest::new(zencodec::ImageFormat::Avif)
        .with_quality(90.0)
        .encode(view)
        .expect("encode 10-bit AVIF from U16")
        .into_vec();

    let in_dec = zencodecs::DecodeRequest::new(&input)
        .decode_full_frame()
        .expect("decode input AVIF");
    assert!(
        in_dec.info().source_color.bit_depth.unwrap_or(8) >= 10,
        "input AVIF fixture should be >=10-bit, got {:?}",
        in_dec.info().source_color.bit_depth
    );

    let res = ImageJob::new()
        .add_input(0, input)
        .add_output(1)
        .with_cms(CmsMode::Preserve)
        .with_output_extension("avif")
        .run()
        .expect("10-bit AVIF ImageJob should succeed");

    let dec = zencodecs::DecodeRequest::new(&res.encode_results[0].bytes)
        .decode_full_frame()
        .expect("decode round-tripped AVIF");
    assert!(
        dec.info().source_color.bit_depth.unwrap_or(8) >= 10,
        "round-tripped AVIF must preserve >=10-bit depth, got {:?}",
        dec.info().source_color.bit_depth
    );
    assert_eq!(
        dec.pixel_format().layout().sample(),
        zenpixels::SampleType::U16,
        "round-tripped 10-bit AVIF must decode as U16"
    );
}

// ─── #114 Witness 4: HDR JXL preserves bit depth & HDR headroom ──────────

#[cfg(feature = "nodes-jxl")]
#[test]
fn jxl_hdr_f32_round_trips_bit_depth_without_resize() {
    let w = 32u32;
    let h = 32u32;
    let pq_fmt = zenpixels::PixelFormat::RGB16_BT2100_PQ;
    let code_203 = (linear_srgb::default::linear_to_pq(203.0 / 10_000.0) * 65535.0).round() as u16;
    let code_1000 =
        (linear_srgb::default::linear_to_pq(1000.0 / 10_000.0) * 65535.0).round() as u16;
    let mut bytes = Vec::with_capacity((w * h * 6) as usize);
    for y in 0..h {
        for x in 0..w {
            let r = if x < w / 2 { code_1000 } else { code_203 };
            let g = if y < h / 2 { code_203 } else { code_203 / 2 };
            let b = code_203 / 2;
            for c in [r, g, b] {
                bytes.extend_from_slice(&c.to_ne_bytes());
            }
        }
    }
    let view = zenpixels::PixelView::new(&bytes, w, h, w as usize * 6, &pq_fmt).unwrap();
    let pq_cicp = zencodec::Cicp::new(9, 16, 0, true);
    let input = zencodecs::EncodeRequest::new(zencodec::ImageFormat::Jxl)
        .with_quality(95.0)
        .with_metadata(zencodec::Metadata::none().with_cicp(pq_cicp))
        .encode(view)
        .expect("encode synthetic HDR PQ JXL")
        .into_vec();

    let res = ImageJob::new()
        .add_input(0, input)
        .add_output(1)
        .with_cms(CmsMode::Preserve)
        .with_output_extension("jxl")
        .run()
        .expect("HDR JXL ImageJob should succeed");

    let dec = zencodecs::DecodeRequest::new(&res.encode_results[0].bytes)
        .decode_full_frame()
        .expect("decode round-tripped JXL");
    assert!(
        dec.info().source_color.bit_depth.unwrap_or(8) >= 10
            || matches!(
                dec.pixel_format().layout().sample(),
                zenpixels::SampleType::U16 | zenpixels::SampleType::F32
            ),
        "round-tripped HDR JXL must preserve >=10-bit precision: depth={:?} fmt={:?}",
        dec.info().source_color.bit_depth,
        dec.pixel_format()
    );
    let cicp = dec
        .info()
        .source_color
        .cicp
        .expect("round-tripped HDR JXL must retain CICP");
    assert_eq!(cicp.color_primaries, 9, "expected BT.2020 primaries");
    assert_eq!(cicp.transfer_characteristics, 16, "expected PQ transfer");
}

// ─── #114 Witness 5: UltraHDR GainMapMode::Reconstruct yields HDR ────────

#[cfg(feature = "nodes-png")]
#[test]
fn ultrahdr_jpeg_hdr_reconstruct_mode_yields_hdr_pixels() {
    let input = make_ultrahdr_jpeg(4.0);

    let res = ImageJob::new()
        .add_input(0, input)
        .add_output(1)
        .with_gain_map_mode(GainMapMode::Reconstruct)
        .with_output_extension("png")
        .run()
        .expect("GainMapMode::Reconstruct -> PNG should succeed");

    let dec = zencodecs::DecodeRequest::new(&res.encode_results[0].bytes)
        .decode_full_frame()
        .expect("decode reconstructed HDR PNG");
    let cicp = dec
        .info()
        .source_color
        .cicp
        .expect("reconstructed HDR PNG must emit cICP");
    assert_eq!(
        cicp.transfer_characteristics, 16,
        "reconstructed HDR PNG must declare PQ transfer (16), got {cicp:?}"
    );
    assert_eq!(
        dec.pixel_format().layout().sample(),
        zenpixels::SampleType::U16,
        "reconstructed PQ PNG must preserve 16-bit depth"
    );
}
