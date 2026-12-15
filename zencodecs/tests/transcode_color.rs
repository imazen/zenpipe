//! Color conversion must change samples before dropping their source profile.
#![cfg(all(feature = "cms", feature = "png", feature = "gif"))]
#![allow(deprecated)] // The stable facade is the consumer under test.

use std::sync::Arc;
use zencodec::time::FrameDuration;
use zencodecs::{
    AllowedFormats, DecodeRequest, EncodeRequest, FormatDecision, ImageFormat, Metadata,
    TranscodeColor, TranscodeOptions, transcode,
};
use zenpixels::{
    AlphaMode, ColorOrigin, ColorSpace, HlgMode, PixelBuf, PixelFormat, Primaries, RenderingIntent,
    SampleLayout, Transfer,
};
use zenpixels_convert::{
    cms::{CmsBackend, Lcms},
    icc_profiles::ADOBE_RGB,
};

fn source_png(icc: &[u8]) -> Vec<u8> {
    let buffer = PixelBuf::from_bytes(
        [191, 97, 53, 255].repeat(16),
        4,
        4,
        PixelFormat::RGBA8_SRGB
            .with_primaries(Primaries::Unknown)
            .unwrap()
            .with_transfer(Transfer::Unknown)
            .unwrap(),
    )
    .unwrap()
    .with_origin(ColorOrigin::from_icc(Arc::from(icc)));
    EncodeRequest::new(ImageFormat::Png)
        .with_lossless(true)
        .with_metadata(Metadata::none().with_icc(icc.to_vec()))
        .encode(buffer.as_view())
        .unwrap()
        .into_vec()
}

#[test]
fn explicit_srgb_transcode_converts_adobe_rgb_before_png_and_gif() {
    let source = source_png(ADOBE_RGB);
    let all = AllowedFormats::all();
    let src_fmt = PixelFormat::new(
        SampleLayout::RGBA8,
        ColorSpace::icc(
            Arc::from(ADOBE_RGB),
            3,
            AlphaMode::Straight,
            RenderingIntent::Perceptual,
        ),
    )
    .unwrap();
    let transform = Lcms
        .build_transform(&src_fmt, &zenpixels::formats::RGBA8_SRGB, None)
        .unwrap();
    let mut expected = [0; 4];
    transform
        .transform_row(&[191, 97, 53, 255], &mut expected, 1)
        .unwrap();
    assert_ne!(expected, [191, 97, 53, 255]);
    // Explicit sRGB conversion for both; GIF also by default, because a
    // format that cannot carry the profile has its pixels fitted to sRGB
    // (`color_fit`) rather than relabelled.
    for (format, color) in [
        (ImageFormat::Png, TranscodeColor::Srgb8),
        (ImageFormat::Gif, TranscodeColor::Srgb8),
        (ImageFormat::Gif, TranscodeOptions::default().color),
    ] {
        let mut decision = FormatDecision::for_format_quality(format, 100.0);
        decision.lossless = true;
        let opts = TranscodeOptions::new().with_color(color);
        let output = transcode(&source, &decision, &opts, &all).unwrap();
        let decoded = DecodeRequest::new(&output.data)
            .decode_full_frame()
            .unwrap();
        assert!(decoded.info().source_color.icc_profile.is_none());
        let pixels = decoded.into_buffer();
        let view = pixels.as_view();
        assert!(matches!(
            view.format().color(),
            ColorSpace::Rgb {
                transfer: Transfer::Srgb,
                ..
            } | ColorSpace::Gray {
                transfer: Transfer::Srgb,
                ..
            }
        ));
        for y in 0..4 {
            for pixel in view
                .row(y)
                .chunks_exact(view.format().layout().bytes_per_pixel())
            {
                assert_eq!(&pixel[..3], &expected[..3], "{format:?}");
                if pixel.len() == 4 {
                    assert_eq!(pixel[3], 255);
                }
            }
        }
    }
}

/// Construct a valid 4x4 RGBA8 PNG carrying an arbitrary (possibly invalid) iCCP payload.
/// Uses the `png` crate directly so malformed ICC bytes can still be tested as decode inputs
/// even though `zenpng 0.2` validates ICC headers at encode time.
fn raw_png_with_iccp(icc: &[u8]) -> Vec<u8> {
    let mut zlib = Vec::with_capacity(icc.len() + 11);
    zlib.extend_from_slice(&[0x78, 0x01, 0x01]);
    let len = u16::try_from(icc.len()).expect("short icc payload");
    zlib.extend_from_slice(&len.to_le_bytes());
    zlib.extend_from_slice(&(!len).to_le_bytes());
    zlib.extend_from_slice(icc);
    let (mut s1, mut s2) = (1u32, 0u32);
    for &b in icc {
        s1 = (s1 + u32::from(b)) % 65521;
        s2 = (s2 + s1) % 65521;
    }
    zlib.extend_from_slice(&((s2 << 16) | s1).to_be_bytes());

    let mut iccp = Vec::with_capacity(5 + zlib.len());
    iccp.extend_from_slice(b"bad\0\0");
    iccp.extend_from_slice(&zlib);

    let mut out = Vec::new();
    let mut enc = png::Encoder::new(&mut out, 4, 4);
    enc.set_color(png::ColorType::Rgba);
    enc.set_depth(png::BitDepth::Eight);
    let mut writer = enc.write_header().unwrap();
    writer.write_chunk(png::chunk::iCCP, &iccp).unwrap();
    writer
        .write_image_data(&[191, 97, 53, 255].repeat(16))
        .unwrap();
    drop(writer);
    out
}

#[test]
fn sdr_conversion_rejects_hdr_and_invalid_icc() {
    let options = TranscodeOptions::new().with_color(TranscodeColor::Srgb8);
    let target = FormatDecision::for_format(ImageFormat::Png);
    for transfer in [Transfer::Pq, Transfer::Hlg(HlgMode::Scene)] {
        let pixels = PixelBuf::from_bytes(
            1000_u16.to_ne_bytes().repeat(3 * 4 * 4),
            4,
            4,
            PixelFormat::RGB16_SRGB
                .with_transfer(transfer)
                .unwrap()
                .with_primaries(Primaries::Bt2020)
                .unwrap(),
        )
        .unwrap();
        let source = EncodeRequest::new(ImageFormat::Png)
            .with_lossless(true)
            .encode(pixels.as_view())
            .unwrap()
            .into_vec();
        let err = transcode(&source, &target, &options, &AllowedFormats::all()).unwrap_err();
        assert!(err.to_string().contains("tone-map policy"), "{err}");
    }
    let source = raw_png_with_iccp(b"not an ICC profile");
    assert!(transcode(&source, &target, &options, &AllowedFormats::all()).is_err());
}

#[cfg(feature = "tonemap")]
#[test]
fn sdr_conversion_with_bt2408_tone_map_policy_succeeds_for_hdr() {
    let pixels = PixelBuf::from_bytes(
        38_000_u16.to_ne_bytes().repeat(3 * 4 * 4),
        4,
        4,
        PixelFormat::RGB16_SRGB
            .with_transfer(Transfer::Pq)
            .unwrap()
            .with_primaries(Primaries::Bt2020)
            .unwrap(),
    )
    .unwrap();
    let source = EncodeRequest::new(ImageFormat::Png)
        .with_lossless(true)
        .encode(pixels.as_view())
        .unwrap()
        .into_vec();
    let options = TranscodeOptions::new()
        .with_color(TranscodeColor::Srgb8)
        .with_tone_map_policy(zencodecs::ToneMapPolicy::Bt2408);
    let target = FormatDecision::for_format(ImageFormat::Png);
    let out = transcode(&source, &target, &options, &AllowedFormats::all())
        .expect("explicit Bt2408 tone-map policy should allow HDR -> Srgb8 transcode");
    let decoded = DecodeRequest::new(&out.data).decode_full_frame().unwrap();
    assert_eq!((decoded.width(), decoded.height()), (4, 4));
}

#[test]
fn transcode_supports_explicit_refusal_and_first_frame_for_gif() {
    // Build a 2-frame animated GIF via EncodeRequest::animation_frame_encoder.
    let mut anim = EncodeRequest::new(ImageFormat::Gif)
        .with_loop_count(Some(2))
        .animation_frame_encoder(4, 4)
        .expect("gif animation encoder");
    let f0 = [255u8, 0, 0, 255].repeat(16);
    let f1 = [0u8, 0, 255, 255].repeat(16);
    let v0 = zenpixels::PixelView::new(&f0, 4, 4, 16, &zenpixels::formats::RGBA8_SRGB).unwrap();
    let v1 = zenpixels::PixelView::new(&f1, 4, 4, 16, &zenpixels::formats::RGBA8_SRGB).unwrap();
    anim.push_frame(v0, FrameDuration::from_millis(100), None)
        .unwrap();
    anim.push_frame(v1, FrameDuration::from_millis(100), None)
        .unwrap();
    let gif_bytes = anim.finish(None).unwrap().into_vec();

    let decision = FormatDecision::for_format(ImageFormat::Png);
    let all = AllowedFormats::all();

    let refuse = TranscodeOptions::new().with_animation(zencodecs::AnimationPolicy::Refuse);
    let err = transcode(&gif_bytes, &decision, &refuse, &all)
        .expect_err("Refuse must reject animated input");
    assert!(
        matches!(
            err.error(),
            zencodecs::CodecError::UnsupportedOperation { .. }
        ),
        "expected UnsupportedOperation, got {err:?}"
    );

    // Explicit AnimationPolicy::FirstFrame must succeed, output frame 0, and
    // report the dropped animation sequence on `TranscodeOutput::source_sequence`.
    let opts = TranscodeOptions::new().with_animation(zencodecs::AnimationPolicy::FirstFrame);
    let out = transcode(&gif_bytes, &decision, &opts, &all)
        .expect("FirstFrame animation policy must succeed");
    assert!(
        out.source_sequence.is_animation(),
        "FirstFrame output must report source Animation sequence, got {:?}",
        out.source_sequence
    );
    let decoded = DecodeRequest::new(&out.data).decode_full_frame().unwrap();
    assert_eq!((decoded.width(), decoded.height()), (4, 4));
}

#[test]
fn transcode_still_image_reports_single_source_sequence() {
    let png = source_png(ADOBE_RGB);
    let out = transcode(
        &png,
        &FormatDecision::for_format(ImageFormat::Png),
        &TranscodeOptions::default(),
        &AllowedFormats::all(),
    )
    .expect("still PNG transcode must succeed");
    assert_eq!(out.source_sequence, zencodec::ImageSequence::Single);
}

#[cfg(feature = "webp")]
#[test]
fn transcode_supports_explicit_refusal_and_first_frame_for_webp() {
    let mut anim = EncodeRequest::new(ImageFormat::WebP)
        .with_loop_count(Some(0))
        .animation_frame_encoder(4, 4)
        .expect("webp animation encoder");
    let f0 = [255u8, 0, 0, 255].repeat(16);
    let f1 = [0u8, 255, 0, 255].repeat(16);
    let v0 = zenpixels::PixelView::new(&f0, 4, 4, 16, &zenpixels::formats::RGBA8_SRGB).unwrap();
    let v1 = zenpixels::PixelView::new(&f1, 4, 4, 16, &zenpixels::formats::RGBA8_SRGB).unwrap();
    anim.push_frame(v0, FrameDuration::from_millis(100), None)
        .unwrap();
    anim.push_frame(v1, FrameDuration::from_millis(150), None)
        .unwrap();
    let webp_bytes = anim.finish(None).unwrap().into_vec();

    let decision = FormatDecision::for_format(ImageFormat::Png);
    let all = AllowedFormats::all();

    let refuse = TranscodeOptions::new().with_animation(zencodecs::AnimationPolicy::Refuse);
    let err = transcode(&webp_bytes, &decision, &refuse, &all)
        .expect_err("Refuse must reject animated WebP");
    assert!(
        matches!(
            err.error(),
            zencodecs::CodecError::UnsupportedOperation {
                format: ImageFormat::WebP,
                ..
            }
        ),
        "expected UnsupportedOperation for WebP, got {err:?}"
    );

    let opts = TranscodeOptions::new().with_animation(zencodecs::AnimationPolicy::FirstFrame);
    let out = transcode(&webp_bytes, &decision, &opts, &all)
        .expect("FirstFrame must succeed for animated WebP");
    assert!(
        out.source_sequence.is_animation(),
        "expected Animation sequence, got {:?}",
        out.source_sequence
    );
    assert_eq!(out.source_sequence.count(), Some(2));
}

/// Build a minimal valid little-endian two-IFD (multi-page) uncompressed 2×2 RGB8 TIFF.
#[cfg(feature = "tiff")]
fn make_two_page_tiff() -> Vec<u8> {
    let mut buf = Vec::new();
    // Little-endian TIFF header ("II", magic 42, offset to IFD0 = 8).
    buf.extend_from_slice(b"II");
    buf.extend_from_slice(&42u16.to_le_bytes());
    buf.extend_from_slice(&8u32.to_le_bytes());

    // Layout:
    //   8..134   : IFD0 (10 entries * 12 + 2 count + 4 next_ifd = 126 bytes -> ends at 134)
    //   134..140 : BitsPerSample [8, 8, 8] (6 bytes)
    //   140..152 : Page 0 pixels (2*2*3 = 12 bytes)
    //   152..278 : IFD1 (126 bytes -> ends at 278)
    //   278..284 : BitsPerSample [8, 8, 8] (6 bytes)
    //   284..296 : Page 1 pixels (2*2*3 = 12 bytes)
    let write_ifd = |out: &mut Vec<u8>, bps_off: u32, strip_off: u32, next_ifd: u32| {
        let entries: [(u16, u16, u32, u32); 10] = [
            (256, 4, 1, 2),         // ImageWidth = 2
            (257, 4, 1, 2),         // ImageLength = 2
            (258, 3, 3, bps_off),   // BitsPerSample = [8, 8, 8]
            (259, 3, 1, 1),         // Compression = None
            (262, 3, 1, 2),         // PhotometricInterpretation = RGB
            (273, 4, 1, strip_off), // StripOffsets
            (277, 3, 1, 3),         // SamplesPerPixel = 3
            (278, 4, 1, 2),         // RowsPerStrip = 2
            (279, 4, 1, 12),        // StripByteCounts = 12
            (284, 3, 1, 1),         // PlanarConfiguration = Chunky
        ];
        out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
        for (tag, ty, count, val) in entries {
            out.extend_from_slice(&tag.to_le_bytes());
            out.extend_from_slice(&ty.to_le_bytes());
            out.extend_from_slice(&count.to_le_bytes());
            out.extend_from_slice(&val.to_le_bytes());
        }
        out.extend_from_slice(&next_ifd.to_le_bytes());
    };

    write_ifd(&mut buf, 134, 140, 152);
    for v in [8u16, 8, 8] {
        buf.extend_from_slice(&v.to_le_bytes());
    }
    buf.extend_from_slice(&[200, 30, 30].repeat(4));
    assert_eq!(buf.len(), 152);

    write_ifd(&mut buf, 278, 284, 0);
    for v in [8u16, 8, 8] {
        buf.extend_from_slice(&v.to_le_bytes());
    }
    buf.extend_from_slice(&[30, 30, 200].repeat(4));
    assert_eq!(buf.len(), 296);
    buf
}

#[cfg(feature = "tiff")]
#[test]
fn transcode_refuses_multi_page_tiff_by_default_and_reports_multi_on_first_frame() {
    let tiff_bytes = make_two_page_tiff();
    let all = AllowedFormats::all();

    let info = zencodecs::from_bytes_with_registry(&tiff_bytes, &all).expect("probe 2-page TIFF");
    assert!(
        info.sequence.is_multi(),
        "expected Multi sequence from 2-page TIFF, got {:?}",
        info.sequence
    );

    let decision = FormatDecision::for_format(ImageFormat::Png);

    // Default AnimationPolicy::Preserve must reject Multi containers rather than
    // silently dropping pages 2..N.
    let err = transcode(&tiff_bytes, &decision, &TranscodeOptions::default(), &all)
        .expect_err("default transcode must refuse multi-page TIFF");
    assert!(
        matches!(
            err.error(),
            zencodecs::CodecError::UnsupportedOperation {
                format: ImageFormat::Tiff,
                ..
            }
        ),
        "expected UnsupportedOperation for TIFF, got {err:?}"
    );

    // Explicit FirstFrame transcodes the primary page and reports the Multi sequence.
    let opts = TranscodeOptions::new().with_animation(zencodecs::AnimationPolicy::FirstFrame);
    let out = transcode(&tiff_bytes, &decision, &opts, &all)
        .expect("FirstFrame must succeed for multi-page TIFF");
    assert!(
        out.source_sequence.is_multi(),
        "FirstFrame output must report Multi sequence, got {:?}",
        out.source_sequence
    );
    assert_eq!(out.source_sequence.count(), Some(2));
}

#[cfg(feature = "jpeg-ultrahdr")]
#[test]
fn transcode_does_not_refuse_single_image_with_gain_map_supplement() {
    let pixels: Vec<u8> = (0..16 * 16 * 3)
        .map(|i| ((i * 37 + i / 7 * 53) % 256) as u8)
        .collect();
    let gain_map = zencodecs::GainMap {
        width: 4,
        height: 4,
        channels: 1,
        data: vec![128; 16],
    };
    let params = zencodecs::GainMapMetadata::sdr_to_hdr_stops(2.0).unwrap();
    let view =
        zenpixels::PixelView::new(&pixels, 16, 16, 48, &zenpixels::formats::RGB8_SRGB).unwrap();
    let uhdr = EncodeRequest::new(ImageFormat::Jpeg)
        .with_quality(85.0)
        .with_gain_map(zencodecs::GainMapSource::Precomputed {
            gain_map: &gain_map,
            metadata: &params,
        })
        .encode(view)
        .expect("encode UltraHDR JPEG with gain map")
        .into_vec();

    let all = AllowedFormats::all();
    let (decoded, gm) = DecodeRequest::new(&uhdr)
        .decode_gain_map()
        .expect("decode UltraHDR gain map");
    assert!(gm.is_some(), "source must carry a decodable gain map");
    assert_eq!(decoded.info().sequence, zencodec::ImageSequence::Single);

    // Keep default `AnimationPolicy::Refuse`; only strip supplements for PNG output.
    let opts = TranscodeOptions::new().with_supplements(zencodecs::SupplementPolicy::Strip);
    let out = transcode(
        &uhdr,
        &FormatDecision::for_format(ImageFormat::Png),
        &opts,
        &all,
    )
    .expect("supplement-bearing Single image must not be refused as a sequence");
    assert_eq!(out.source_sequence, zencodec::ImageSequence::Single);
}

#[cfg(feature = "webp")]
#[test]
fn animation_keeps_embedded_icc_and_refuses_gif_without_color_conversion() {
    let metadata = Metadata::none().with_icc(ADOBE_RGB.to_vec());
    let format = PixelFormat::new(
        SampleLayout::RGBA8,
        ColorSpace::icc(
            Arc::from(ADOBE_RGB),
            3,
            AlphaMode::Straight,
            RenderingIntent::Perceptual,
        ),
    )
    .unwrap();
    let mut encoder = EncodeRequest::new(ImageFormat::Png)
        .with_lossless(true)
        .with_metadata(metadata)
        .with_loop_count(Some(0))
        .animation_frame_encoder(4, 4)
        .unwrap();
    let bytes = [51u8, 91, 63, 255].repeat(16);
    let pixels = zenpixels::PixelView::new(&bytes, 4, 4, 16, &format).unwrap();
    encoder
        .push_frame_exact(pixels, FrameDuration::from_millis(40), None)
        .unwrap();
    let source = encoder.finish(None).unwrap().into_vec();
    for target in [ImageFormat::Png, ImageFormat::WebP] {
        let output = transcode(
            &source,
            &FormatDecision::for_format(target),
            &TranscodeOptions::default(),
            &AllowedFormats::all(),
        )
        .unwrap();
        let info = zencodecs::from_bytes(&output.data).unwrap();
        assert!(info.is_animation());
        assert_eq!(info.source_color.icc_profile.as_deref(), Some(ADOBE_RGB));
    }
    let error = transcode(
        &source,
        &FormatDecision::for_format(ImageFormat::Gif),
        &TranscodeOptions::default(),
        &AllowedFormats::all(),
    )
    .unwrap_err();
    assert!(matches!(
        error.error(),
        zencodecs::CodecError::AnimationRefused {
            reason: zencodecs::AnimationRefusal::Color,
            ..
        }
    ));
}
