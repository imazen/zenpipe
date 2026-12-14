#![allow(dead_code, unused_imports)]
//! Integration tests verifying that `zencodecs` wires full capabilities from
//! the latest upstream codec `main` branches cleanly through unified dispatch.

use zencodec::{Orientation, OrientationHint};
use zencodecs::config::CodecConfig;
use zencodecs::{DecodeRequest, EncodeRequest, ImageFormat};
use zenpixels::{PixelFormat, PixelView, formats};

fn gradient_rgb8(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 3) as usize);
    for y in 0..h {
        for x in 0..w {
            out.push(((x * 255) / w.max(1)) as u8);
            out.push(((y * 255) / h.max(1)) as u8);
            out.push((((x ^ y) * 19) % 256) as u8);
        }
    }
    out
}

fn gradient_rgba8(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            out.push(((x * 255) / w.max(1)) as u8);
            out.push(((y * 255) / h.max(1)) as u8);
            out.push((((x + y) * 13) % 256) as u8);
            out.push(if (x + y) % 5 == 0 { 180 } else { 255 });
        }
    }
    out
}

#[cfg(all(feature = "avif-encode", feature = "avif-decode"))]
#[test]
fn avif_backend_selection_and_native_encoder_config() {
    use zencodecs::config::avif_encode::{Av1Backend, EncodeColorModel, EncoderConfig};

    let (w, h) = (32, 24);
    let pixels = gradient_rgb8(w, h);
    let view = PixelView::new(&pixels, w, h, w as usize * 3, &formats::RGB8_SRGB).unwrap();

    // Explicit backend selection via CodecConfig::with_avif_backend
    #[cfg(feature = "avif-aom")]
    let backends = [
        Av1Backend::Zenravif,
        Av1Backend::Zenav1Svt,
        Av1Backend::Zenav1Aom,
    ];
    #[cfg(not(feature = "avif-aom"))]
    let backends = [Av1Backend::Zenravif, Av1Backend::Zenav1Svt];

    for backend in backends {
        let cfg = CodecConfig::default().with_avif_backend(backend);
        let encoded = EncodeRequest::new(ImageFormat::Avif)
            .with_quality(75.0)
            .with_effort(2)
            .with_codec_config(&cfg)
            .encode(view.clone())
            .unwrap_or_else(|e| panic!("AVIF encode with {backend:?} failed: {e}"));
        let decoded = DecodeRequest::new(encoded.data())
            .decode_full_frame()
            .unwrap_or_else(|e| panic!("AVIF decode for {backend:?} failed: {e}"));
        assert_eq!((decoded.width(), decoded.height()), (w, h));
    }

    // Generic with_lossless(true) + Zenav1Svt must produce bit-exact RGB8 lossless AVIF
    let svt_cfg = CodecConfig::default().with_avif_backend(Av1Backend::Zenav1Svt);
    let lossless_enc = EncodeRequest::new(ImageFormat::Avif)
        .with_lossless(true)
        .with_codec_config(&svt_cfg)
        .encode(view.clone())
        .expect("AVIF SVT generic lossless encode failed");
    let lossless_dec = DecodeRequest::new(lossless_enc.data())
        .decode_full_frame()
        .expect("AVIF SVT generic lossless decode failed");
    let got_rgb = lossless_dec
        .pixels()
        .to_contiguous_bytes()
        .expect("contiguous");
    assert_eq!(
        got_rgb.as_ref(),
        pixels.as_slice(),
        "SVT lossless AVIF must roundtrip RGB8 bit-exact"
    );

    // Full native EncoderConfig (4:4:4 RGB lossless) preserved through dispatch
    let native = EncoderConfig::new()
        .color_model(EncodeColorModel::Rgb)
        .quality(100.0)
        .speed(8);
    let cfg = CodecConfig::default().with_avif_encoder(native);
    let encoded = EncodeRequest::new(ImageFormat::Avif)
        .with_codec_config(&cfg)
        .encode(view)
        .expect("AVIF native EncoderConfig failed");
    let decoded = DecodeRequest::new(encoded.data())
        .decode_full_frame()
        .expect("AVIF native decode failed");
    assert_eq!((decoded.width(), decoded.height()), (w, h));
}

#[cfg(all(
    feature = "avif-encode",
    feature = "avif-decode",
    feature = "jpeg-ultrahdr"
))]
#[test]
fn avif_gain_map_reconstruct_hdr_through_zencodecs() {
    use zencodecs::gainmap::{GainMap, GainMapMetadata, GainMapSource};

    let (w, h) = (32, 32);
    let pixels = gradient_rgb8(w, h);
    let view = PixelView::new(&pixels, w, h, w as usize * 3, &formats::RGB8_SRGB).unwrap();
    let gm = GainMap {
        data: vec![200u8; 16 * 16],
        width: 16,
        height: 16,
        channels: 1,
    };
    let gm_meta = GainMapMetadata::sdr_to_hdr_stops(2.0).unwrap();

    let encoded = EncodeRequest::new(ImageFormat::Avif)
        .with_quality(80.0)
        .with_gain_map(GainMapSource::Precomputed {
            gain_map: &gm,
            metadata: &gm_meta,
        })
        .encode(view)
        .expect("AVIF gain-map encode failed");

    let hdr = DecodeRequest::new(encoded.data())
        .reconstruct_gain_map_hdr(None)
        .decode_full_frame()
        .expect("AVIF ReconstructHdr through zencodecs failed");
    assert_eq!((hdr.width(), hdr.height()), (w, h));
    assert!(
        hdr.pixel_format().layout().sample().is_float(),
        "expected linear float HDR pixels from AVIF ReconstructHdr, got {:?}",
        hdr.pixel_format()
    );
}

#[cfg(all(feature = "jxl-encode", feature = "jxl-decode"))]
#[test]
fn jxl_encoder_config_and_orientation_hint() {
    use zencodecs::config::jxl_encode::JxlEncoderConfig;

    let (w, h) = (24, 16);
    let pixels = gradient_rgb8(w, h);
    let view = PixelView::new(&pixels, w, h, w as usize * 3, &formats::RGB8_SRGB).unwrap();

    let high_q =
        CodecConfig::default().with_jxl_encoder(JxlEncoderConfig::new().with_distance(0.5));
    let low_q = CodecConfig::default().with_jxl_encoder(JxlEncoderConfig::new().with_distance(6.0));
    let bytes_hi = EncodeRequest::new(ImageFormat::Jxl)
        .with_codec_config(&high_q)
        .encode(view.clone())
        .expect("JXL high-quality config encode failed")
        .into_vec();
    let bytes_lo = EncodeRequest::new(ImageFormat::Jxl)
        .with_codec_config(&low_q)
        .encode(view)
        .expect("JXL low-quality config encode failed")
        .into_vec();
    assert!(
        bytes_hi.len() > bytes_lo.len(),
        "CodecConfig::with_jxl_encoder distance override must take effect ({} vs {})",
        bytes_hi.len(),
        bytes_lo.len()
    );

    let decoded = DecodeRequest::new(&bytes_hi)
        .with_orientation(OrientationHint::Correct)
        .decode_full_frame()
        .expect("JXL decode with OrientationHint::Correct failed");
    assert_eq!((decoded.width(), decoded.height()), (w, h));
    assert_eq!(decoded.info().orientation, Orientation::Identity);
}

#[cfg(all(
    feature = "jxl-encode",
    feature = "jxl-decode",
    feature = "jpeg-ultrahdr"
))]
#[test]
fn jxl_gain_map_reconstruct_hdr_through_zencodecs() {
    use zencodecs::gainmap::{GainMap, GainMapMetadata, GainMapSource};

    let (w, h) = (32, 32);
    let pixels = gradient_rgb8(w, h);
    let view = PixelView::new(&pixels, w, h, w as usize * 3, &formats::RGB8_SRGB).unwrap();
    let gm = GainMap {
        data: vec![190u8; 16 * 16],
        width: 16,
        height: 16,
        channels: 1,
    };
    let gm_meta = GainMapMetadata::sdr_to_hdr_stops(2.0).unwrap();

    let encoded = EncodeRequest::new(ImageFormat::Jxl)
        .with_quality(85.0)
        .with_gain_map(GainMapSource::Precomputed {
            gain_map: &gm,
            metadata: &gm_meta,
        })
        .encode(view)
        .expect("JXL gain-map encode failed");

    let hdr = DecodeRequest::new(encoded.data())
        .reconstruct_gain_map_hdr(None)
        .decode_full_frame()
        .expect("JXL ReconstructHdr through zencodecs failed");
    assert_eq!((hdr.width(), hdr.height()), (w, h));
    assert!(
        hdr.pixel_format().layout().sample().is_float(),
        "expected linear float HDR pixels from JXL ReconstructHdr, got {:?}",
        hdr.pixel_format()
    );
}

#[cfg(feature = "png")]
#[test]
fn png_effort_still_applies_when_unrelated_codec_config_is_present() {
    let (w, h) = (64, 64);
    let pixels = gradient_rgb8(w, h);
    let view = PixelView::new(&pixels, w, h, w as usize * 3, &formats::RGB8_SRGB).unwrap();
    let empty_cfg = CodecConfig::default();

    let fast_no_cfg = EncodeRequest::new(ImageFormat::Png)
        .with_effort(0)
        .encode(view.clone())
        .unwrap()
        .into_vec();
    let fast_with_cfg = EncodeRequest::new(ImageFormat::Png)
        .with_effort(0)
        .with_codec_config(&empty_cfg)
        .encode(view.clone())
        .unwrap()
        .into_vec();
    let high_with_cfg = EncodeRequest::new(ImageFormat::Png)
        .with_effort(9)
        .with_codec_config(&empty_cfg)
        .encode(view)
        .unwrap()
        .into_vec();

    assert_eq!(
        fast_no_cfg, fast_with_cfg,
        "an empty CodecConfig must not suppress PNG effort"
    );
    assert!(
        high_with_cfg.len() <= fast_with_cfg.len(),
        "PNG effort=9 ({}) should not exceed effort=0 ({})",
        high_with_cfg.len(),
        fast_with_cfg.len()
    );
}

#[cfg(feature = "gif")]
#[test]
fn gif_quality_and_effort_roundtrip() {
    let (w, h) = (32, 32);
    let pixels = gradient_rgba8(w, h);
    let view = PixelView::new(&pixels, w, h, w as usize * 4, &formats::RGBA8_SRGB).unwrap();

    let encoded = EncodeRequest::new(ImageFormat::Gif)
        .with_quality(85.0)
        .with_effort(5)
        .encode(view)
        .expect("GIF encode with quality+effort failed");
    let decoded = DecodeRequest::new(encoded.data())
        .decode_full_frame()
        .expect("GIF decode failed");
    assert_eq!((decoded.width(), decoded.height()), (w, h));
}

#[cfg(feature = "tiff")]
#[test]
fn tiff_effort_config_estimate_and_orientation() {
    use zencodecs::config::tiff::TiffEncodeConfig;

    let (w, h) = (24, 16);
    let pixels = gradient_rgb8(w, h);
    let view = PixelView::new(&pixels, w, h, w as usize * 3, &formats::RGB8_SRGB).unwrap();

    let encoded = EncodeRequest::new(ImageFormat::Tiff)
        .with_effort(5)
        .encode(view.clone())
        .expect("TIFF encode with effort failed");
    let decoded = DecodeRequest::new(encoded.data())
        .with_orientation(OrientationHint::Correct)
        .decode_full_frame()
        .expect("TIFF decode with OrientationHint::Correct failed");
    assert_eq!((decoded.width(), decoded.height()), (w, h));
    assert_eq!(decoded.info().orientation, Orientation::Identity);

    let cfg = CodecConfig::default().with_tiff_encoder(TiffEncodeConfig::default());
    let encoded_cfg = EncodeRequest::new(ImageFormat::Tiff)
        .with_codec_config(&cfg)
        .encode(view)
        .expect("TIFF encode with CodecConfig failed");
    assert!(!encoded_cfg.data().is_empty());

    let est = EncodeRequest::new(ImageFormat::Tiff)
        .with_effort(5)
        .estimate(w, h, PixelFormat::RGB8_SRGB)
        .expect("TIFF estimate should succeed");
    assert!(
        est.peak_memory_bytes_est().unwrap_or(0) > 0,
        "TIFF estimate_encode should return calibrated memory, got {:?}",
        est
    );
}

#[cfg(feature = "webp")]
#[test]
fn webp_orientation_hint_correct_bakes_exif_rotation() {
    let (w, h) = (16, 8);
    let pixels = gradient_rgb8(w, h);

    let mut exif = zenmeta::exif::Exif::new(zenmeta::exif::TextEncoding::Ascii);
    exif.set_orientation(Orientation::Rotate90);
    let exif_bytes = zenmeta::exif::serialize(&exif);

    // Build a WebP carrying raw EXIF Orientation=Rotate90 on 16x8 stored pixels.
    let cfg = zencodecs::config::webp::LosslessConfig::new();
    let encoded = zenwebp::EncodeRequest::lossless(
        &cfg,
        &pixels,
        zencodecs::config::webp::WebpPixelLayout::Rgb8,
        w,
        h,
    )
    .with_exif(&exif_bytes)
    .encode()
    .expect("WebP fixture encode failed");

    let preserved = DecodeRequest::new(&encoded)
        .with_orientation(OrientationHint::Preserve)
        .decode_full_frame()
        .expect("WebP Preserve decode failed");
    assert_eq!((preserved.width(), preserved.height()), (16, 8));
    assert_eq!(preserved.info().orientation, Orientation::Rotate90);

    let corrected = DecodeRequest::new(&encoded)
        .with_orientation(OrientationHint::Correct)
        .decode_full_frame()
        .expect("WebP Correct decode failed");
    assert_eq!((corrected.width(), corrected.height()), (8, 16));
    assert_eq!(corrected.info().orientation, Orientation::Identity);
}
