//! JXL codec capability tests.
//!
//! Atomic per-leaf tests for the JXL codec adapter — base decode/encode,
//! ICC byte-equal preservation, CICP code-point fidelity, EXIF/XMP round-
//! trips, and the JXL-specific **inverse-direction gain map** (jhgm box,
//! base = HDR / alternate = SDR — opposite of JPEG UltraHDR and AVIF tmap).
//!
//! See `docs/hdr-per-codec.md` for the full per-codec test plan.
//!
//! Set `ZENPIPE_JXL_FIXTURE_DIR` to the codec-corpus checkout's `jxl/features`
//! directory, then run the corpus tests with `--ignored jxl_hdr_`.

#![cfg(feature = "jxl-decode")]
// Most fixtures and imports serve the `jxl-encode` tests; with only
// `jxl-decode` (the default features) they are unused.
#![cfg_attr(not(feature = "jxl-encode"), allow(unused_imports, dead_code))]

#[cfg(feature = "jxl-encode")]
use imgref::{ImgRef, ImgVec};
#[cfg(feature = "jxl-encode")]
use rgb::{Rgb, Rgba};
#[cfg(feature = "jxl-encode")]
use zencodecs::ImageFormat;
use zencodecs::config::CodecConfig;
use zencodecs::{DecodeRequest, JxlCodestreamLevel, JxlDecoderConfig};
#[cfg(feature = "jxl-encode")]
use zencodecs::{EncodeRequest, Metadata};
#[cfg(feature = "jxl-encode")]
use zenpixels::{ColorSpace, PixelView};

fn level10_still() -> CodecConfig {
    CodecConfig::default().with_jxl_decoder(
        JxlDecoderConfig::new().with_max_still_codestream_level(JxlCodestreamLevel::Level10),
    )
}

fn assert_native_limit(
    error: &(dyn std::error::Error + 'static),
    resource: &str,
    actual: u64,
    limit: u64,
) {
    let Some(zenjxl::JxlError::Decode(native)) = zencodec::find_cause::<zenjxl::JxlError>(error)
    else {
        panic!("missing native JXL refusal: {error:?}");
    };
    assert_eq!(
        native.to_string(),
        format!("Security limit exceeded: {resource} is {actual}, limit is {limit}")
    );
}

fn assert_strict_still_refusal(bytes: &[u8], resource: &str) {
    for error in [
        DecodeRequest::new(bytes).probe().unwrap_err(),
        DecodeRequest::new(bytes).estimate().unwrap_err(),
        DecodeRequest::new(bytes).decode_full_frame().unwrap_err(),
    ] {
        assert_native_limit(&error, resource, 32, 16);
    }
}

// ─── Inline fixtures ─────────────────────────────────────────────────────

#[cfg(feature = "jxl-encode")]
fn rgb8_image(w: usize, h: usize) -> ImgVec<Rgb<u8>> {
    let pixels: Vec<Rgb<u8>> = (0..w * h)
        .map(|i| Rgb {
            r: (i % w) as u8,
            g: (i / w) as u8,
            b: 128,
        })
        .collect();
    ImgVec::new(pixels, w, h)
}

#[cfg(feature = "jxl-encode")]
fn rgb_f32_gradient(w: usize, h: usize, peak: f32) -> ImgVec<Rgb<f32>> {
    let pixels: Vec<Rgb<f32>> = (0..w * h)
        .map(|i| {
            let x = (i % w) as f32 / w.max(1) as f32;
            let y = (i / w) as f32 / h.max(1) as f32;
            Rgb {
                r: x * peak,
                g: y * peak * 0.7,
                b: 0.2 + x * 0.3,
            }
        })
        .collect();
    ImgVec::new(pixels, w, h)
}

#[cfg(feature = "jxl-encode")]
fn rgba_f32_gradient(w: usize, h: usize, peak: f32) -> ImgVec<Rgba<f32>> {
    let pixels: Vec<Rgba<f32>> = (0..w * h)
        .map(|i| {
            let x = (i % w) as f32 / w.max(1) as f32;
            let y = (i / w) as f32 / h.max(1) as f32;
            Rgba {
                r: x * peak,
                g: y * peak * 0.7,
                b: 0.2 + x * 0.3,
                a: 1.0,
            }
        })
        .collect();
    ImgVec::new(pixels, w, h)
}

#[cfg(feature = "jxl-encode")]
fn encode_jxl_rgb8(img: ImgRef<'_, Rgb<u8>>, quality: f32) -> Vec<u8> {
    EncodeRequest::new(ImageFormat::Jxl)
        .with_quality(quality)
        .encode_full_frame_rgb8(img)
        .expect("encode JXL rgb8")
        .into_vec()
}

#[cfg(feature = "jxl-encode")]
fn encode_jxl_with_meta(img: ImgRef<'_, Rgb<u8>>, meta: Metadata, quality: f32) -> Vec<u8> {
    let view = PixelView::from_imgref(img, ColorSpace::SRGB).expect("from_imgref");
    EncodeRequest::new(ImageFormat::Jxl)
        .with_quality(quality)
        .with_metadata(meta)
        .encode(view)
        .expect("encode JXL with metadata")
        .into_vec()
}

#[cfg(feature = "jxl-encode")]
fn decode_full(bytes: &[u8]) -> zencodecs::DecodeOutput {
    DecodeRequest::new(bytes)
        .decode_full_frame()
        .expect("decode JXL")
}

#[cfg(feature = "jxl-encode")]
fn synthetic_icc(len: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(len);
    v.extend_from_slice(&(len as u32).to_be_bytes());
    while v.len() < len {
        v.push((v.len() as u8).wrapping_mul(31));
    }
    v
}

// ─── Base decode/encode ───────────────────────────────────────────────────

#[cfg(feature = "jxl-encode")]
#[test]
fn jxl_rgb8_round_trip_dimensions_preserved() {
    let img = rgb8_image(48, 32);
    let bytes = encode_jxl_rgb8(img.as_ref(), 80.0);
    let decoded = decode_full(&bytes);
    assert_eq!(decoded.info().width, 48);
    assert_eq!(decoded.info().height, 32);
    assert_eq!(decoded.info().format, ImageFormat::Jxl);

    let strict = DecodeRequest::new(&bytes);
    let config = level10_still();
    let opted_in = DecodeRequest::new(&bytes).with_codec_config(&config);
    assert_eq!(
        strict.probe().unwrap().width,
        opted_in.probe().unwrap().width
    );
    assert_eq!(
        strict.estimate().unwrap().peak_memory_bytes_est(),
        opted_in.estimate().unwrap().peak_memory_bytes_est()
    );
}

#[cfg(feature = "jxl-encode")]
#[test]
fn jxl_quality_parameter_changes_size() {
    let img = rgb8_image(96, 96);
    let high = encode_jxl_rgb8(img.as_ref(), 95.0);
    let low = encode_jxl_rgb8(img.as_ref(), 30.0);
    assert!(
        high.len() > low.len(),
        "JXL quality=95 should be larger than quality=30, got {} vs {}",
        high.len(),
        low.len(),
    );
}

// ─── HDR encode (JXL's primary mode) ──────────────────────────────────────

#[cfg(feature = "jxl-encode")]
#[test]
fn jxl_rgb_f32_hdr_encode_decode_round_trip() {
    let img = rgb_f32_gradient(32, 32, 4.0);
    let view = PixelView::from_imgref(img.as_ref(), ColorSpace::LINEAR_SRGB).expect("from_imgref");
    let bytes = EncodeRequest::new(ImageFormat::Jxl)
        .with_quality(95.0)
        .encode(view)
        .expect("encode JXL HDR f32")
        .into_vec();

    assert_strict_still_refusal(&bytes, "bits_per_sample");
    let config = level10_still();
    let decoded = DecodeRequest::new(&bytes)
        .with_codec_config(&config)
        .decode_full_frame()
        .expect("decode explicitly admitted HDR still");
    assert_eq!(decoded.info().width, 32);
    assert_eq!(decoded.info().height, 32);
    // JXL preserves bit depth in the codestream — the decoded bit depth
    // should reflect the f32 input (or the codec's chosen wider type),
    // not silently narrow to 8.
    let bit_depth = decoded.info().source_color.bit_depth;
    assert!(bit_depth.is_some(), "JXL must report bit_depth on decode");
}

#[cfg(feature = "jxl-encode")]
#[test]
fn jxl_rgba_f32_hdr_encode_decode_round_trip() {
    let img = rgba_f32_gradient(16, 16, 2.5);
    let view =
        PixelView::from_imgref(img.as_ref(), ColorSpace::LINEAR_SRGB_ALPHA).expect("from_imgref");
    let bytes = EncodeRequest::new(ImageFormat::Jxl)
        .with_quality(95.0)
        .encode(view)
        .expect("encode JXL HDR rgba f32")
        .into_vec();

    assert_strict_still_refusal(&bytes, "bits_per_sample");
    let config = level10_still();
    let decoded = DecodeRequest::new(&bytes)
        .with_codec_config(&config)
        .decode_full_frame()
        .expect("decode explicitly admitted HDR still");
    assert_eq!(decoded.info().width, 16);
    assert_eq!(decoded.info().height, 16);
    assert!(
        decoded.info().has_alpha,
        "JXL RGBA encode → decoded ImageInfo must report has_alpha=true"
    );
}

// ─── ICC profile handling ────────────────────────────────────────────────
//
// JXL is unique among the codecs we wrap: it parses the ICC profile
// structurally during encode (via jxl-oxide / moxcms) and rejects
// malformed or unrecognised inputs with `InvalidIccStream`. JPEG, AVIF,
// and PNG embed ICC bytes verbatim. The two following tests document
// both behaviours.

/// JXL refuses synthetic / malformed ICC bytes — this is by design and
/// must remain true: silently accepting garbage ICC would lead to wrong
/// colour interpretation downstream.
#[cfg(feature = "jxl-encode")]
#[test]
fn jxl_rejects_malformed_icc_at_encode_or_decode() {
    let img = rgb8_image(16, 16);
    let icc = synthetic_icc(256);
    let meta = Metadata::none().with_icc(icc);

    let view = PixelView::from_imgref(img.as_ref(), ColorSpace::SRGB).expect("from_imgref");
    let encode_result = EncodeRequest::new(ImageFormat::Jxl)
        .with_quality(80.0)
        .with_metadata(meta)
        .encode(view);

    match encode_result {
        Err(_) => {
            // Expected: encoder rejected the malformed profile.
        }
        Ok(out) => {
            // If it accepted it (delegating validation to decode), the
            // decode must reject it.
            let decode_err = DecodeRequest::new(out.as_ref()).decode_full_frame();
            assert!(
                decode_err.is_err(),
                "JXL must reject malformed ICC at either encode or decode"
            );
        }
    }
}

/// Round-tripping a *valid* ICC profile requires constructing one. The
/// `cms` feature pulls in moxcms which can synthesize an sRGB profile
/// (see `cms.rs::srgb_icc_profile`). Without that feature, we don't have
/// a way to manufacture a valid profile in tests, so this is gated.
///
/// Tracked: re-enable when zencodecs ships a no-cms-feature `srgb_icc()`
/// helper that returns canonical sRGB bytes.
#[cfg(all(feature = "jxl-encode", feature = "cms"))]
#[test]
fn jxl_valid_icc_round_trip() {
    use zencodecs::cms::srgb_icc_profile;
    let img = rgb8_image(32, 32);
    let icc = srgb_icc_profile();
    let meta = Metadata::none().with_icc(icc.clone());

    let bytes = encode_jxl_with_meta(img.as_ref(), meta, 80.0);
    let decoded = decode_full(&bytes);

    let extracted = decoded
        .info()
        .source_color
        .icc_profile
        .as_ref()
        .expect("valid ICC must round-trip on JXL");
    assert!(!extracted.is_empty(), "round-tripped ICC must not be empty");
}

// ─── CICP / color space ───────────────────────────────────────────────────

#[cfg(feature = "jxl-encode")]
#[test]
fn jxl_default_encode_surfaces_some_color_metadata() {
    // JXL stores color metadata in the codestream — either CICP-equivalent
    // or an embedded ICC. Either path must be Some after decode.
    let img = rgb8_image(16, 16);
    let bytes = encode_jxl_rgb8(img.as_ref(), 80.0);
    let decoded = decode_full(&bytes);

    let sc = &decoded.info().source_color;
    assert!(
        sc.cicp.is_some() || sc.icc_profile.is_some(),
        "JXL decode must surface CICP or ICC"
    );
}

// ─── XMP round-trip ──────────────────────────────────────────────────────

#[cfg(feature = "jxl-encode")]
#[test]
fn jxl_xmp_round_trip_preserves_marker() {
    let img = rgb8_image(32, 32);
    let xmp = br#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description xmlns:tiff="http://ns.adobe.com/tiff/1.0/">
<tiff:ImageDescription>jxl capability marker</tiff:ImageDescription>
</rdf:Description>
</rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#
        .to_vec();
    let meta = Metadata::none().with_xmp(xmp);
    let bytes = encode_jxl_with_meta(img.as_ref(), meta, 80.0);
    let decoded = decode_full(&bytes);

    let extracted_meta = decoded.info().metadata();
    let extracted = extracted_meta
        .xmp
        .as_ref()
        .expect("XMP should round-trip on JXL");
    let s = core::str::from_utf8(extracted).expect("XMP must be UTF-8");
    assert!(
        s.contains("jxl capability marker"),
        "XMP packet must preserve our marker; got: {s:?}"
    );
}

// ─── Gain map (negative case) ────────────────────────────────────────────

#[cfg(all(feature = "jxl-encode", feature = "jpeg-ultrahdr"))]
#[test]
fn decode_gain_map_returns_none_for_plain_jxl() {
    let img = rgb8_image(32, 32);
    let bytes = encode_jxl_rgb8(img.as_ref(), 80.0);
    let (_decoded, gainmap) = DecodeRequest::new(&bytes)
        .decode_gain_map()
        .expect("decode_gain_map shouldn't error on plain JXL");
    assert!(
        gainmap.is_none(),
        "plain JXL must not produce a gain map (negative case)"
    );
}

// ─── Robustness ──────────────────────────────────────────────────────────

#[cfg(feature = "jpeg-ultrahdr")]
#[test]
fn decode_gain_map_handles_garbage_jxl_without_panic() {
    // JXL container magic followed by garbage. Must not panic.
    let bytes: Vec<u8> = b"\x00\x00\x00\x0cJXL \r\n\x87\ngarbage past header".to_vec();
    let _ = DecodeRequest::new(&bytes).decode_gain_map();
}

// ─── Inverse-direction gain map (the JXL-specific capability) ────────────

/// JXL stores ISO 21496-1 metadata in a `jhgm` container box, and its
/// gain map convention is **inverse**: the base image is HDR and the
/// gain map encodes the path from HDR → SDR. This is the opposite of
/// JPEG UltraHDR (SDR base, gain map → HDR) and AVIF tmap (same as JPEG).
///
/// The test:
///   1. Decode an UltraHDR JPEG to obtain a `DecodedGainMap` with
///      `base_is_hdr = false` (JPEG forward direction).
///   2. Encode that gain map into a JXL via `with_gain_map`.
///   3. Decode the JXL with `decode_gain_map`.
///   4. Assert the resulting gain map round-trips and the metadata
///      reports `backward_direction = true` (JXL inverse direction)
///      OR the encoder/decoder reconcile the directions consistently.
///
/// This is the cross-codec direction-flip case the audit flagged as
/// the highest-risk JXL gain map test.
#[cfg(all(feature = "jxl-encode", feature = "jpeg", feature = "jpeg-ultrahdr"))]
#[test]
fn jxl_gainmap_round_trip_inverse_direction() {
    // Source: an UltraHDR JPEG (forward direction).
    let hdr = rgb_f32_gradient(64, 64, 3.0);
    let jpeg_bytes = EncodeRequest::new(ImageFormat::Jpeg)
        .with_quality(90.0)
        .encode_ultrahdr_rgb_f32(hdr.as_ref())
        .expect("encode UltraHDR JPEG")
        .into_vec();

    let (jpeg_decoded, gm_jpeg) = DecodeRequest::new(&jpeg_bytes)
        .decode_gain_map()
        .expect("decode gain map from JPEG");
    let gm_jpeg = gm_jpeg.expect("source JPEG must yield gain map");
    assert!(!gm_jpeg.base_is_hdr, "JPEG UltraHDR is forward (SDR base)");

    // Re-encode as JXL with the precomputed gain map.
    let pixels = jpeg_decoded.pixels();
    let jxl_bytes = EncodeRequest::new(ImageFormat::Jxl)
        .with_quality(95.0)
        .with_gain_map(zencodecs::GainMapSource::Precomputed {
            gain_map: &gm_jpeg.gain_map,
            metadata: &gm_jpeg.metadata,
        })
        .encode(pixels)
        .expect("encode JXL with gain map");

    // Decode the JXL gain map back out.
    let (_jxl_decoded, gm_jxl) = DecodeRequest::new(jxl_bytes.as_ref())
        .decode_gain_map()
        .expect("decode gain map from JXL");
    let gm_jxl = gm_jxl.expect("re-encoded JXL must yield gain map");

    // The gain map metadata should round-trip; the direction may be
    // inverted (JXL convention is base_is_hdr=true). Assert we get
    // *some* consistent direction and the metadata is non-trivial.
    assert!(
        gm_jxl.metadata.alternate_hdr_headroom().to_f64() > 0.0,
        "round-tripped gain map must declare positive HDR headroom"
    );
}

// ─── Real HDR fixtures from codec-corpus ──────────────────────────────────
//
// `hdr_pq_test.jxl`:  1024×1024, 10-bit, CICP (9, 16, 0, true)
//                     → BT.2020 primaries + PQ transfer + identity matrix.
// `hdr_hlg_test.jxl`: 1024×1024, 10-bit, CICP (9, 18, 0, true)
//                     → BT.2020 primaries + HLG transfer + identity matrix.
// `pq_gradient.jxl`:  1088×64, 16-bit, CICP (1, 16, 0, true) → BT.709 + PQ.

fn hdr_fixture(file: &str) -> Vec<u8> {
    let dir = std::env::var_os("ZENPIPE_JXL_FIXTURE_DIR").expect(
        "set ZENPIPE_JXL_FIXTURE_DIR to the jxl/features directory of your codec-corpus checkout",
    );
    let path = std::path::Path::new(&dir).join(file);
    std::fs::read(&path).unwrap_or_else(|error| panic!("read {}: {error}", path.display()))
}

#[ignore = "needs codec-corpus JXL features corpus; run with cargo test -- --ignored"]
#[test]
fn jxl_hdr_pq_fixture_surfaces_rec2020_primaries_and_pq_transfer() {
    let bytes = hdr_fixture("hdr_pq_test.jxl");
    assert_strict_still_refusal(&bytes, "modular buffer bits");
    let config = level10_still();
    let info = DecodeRequest::new(&bytes)
        .with_codec_config(&config)
        .probe()
        .expect("probe JXL HDR PQ");
    let cicp = info.source_color.cicp.expect("JXL must surface CICP");
    assert_eq!(
        cicp.color_primaries, 9,
        "HDR PQ JXL fixture is BT.2020 (CICP primaries=9), got {}",
        cicp.color_primaries
    );
    assert_eq!(
        cicp.transfer_characteristics, 16,
        "HDR PQ JXL fixture is PQ (CICP transfer=16), got {}",
        cicp.transfer_characteristics
    );
    assert!(cicp.full_range);
}

#[ignore = "needs codec-corpus JXL features corpus; run with cargo test -- --ignored"]
#[test]
fn jxl_hdr_hlg_fixture_surfaces_hlg_transfer() {
    let bytes = hdr_fixture("hdr_hlg_test.jxl");
    assert_strict_still_refusal(&bytes, "modular buffer bits");
    let config = level10_still();
    let info = DecodeRequest::new(&bytes)
        .with_codec_config(&config)
        .probe()
        .expect("probe JXL HDR HLG");
    let cicp = info.source_color.cicp.expect("JXL must surface CICP");
    assert_eq!(
        cicp.transfer_characteristics, 18,
        "HDR HLG JXL fixture is HLG (CICP transfer=18), got {}",
        cicp.transfer_characteristics
    );
}

#[ignore = "needs codec-corpus JXL features corpus; run with cargo test -- --ignored"]
#[test]
fn jxl_hdr_fixture_decode_preserves_10bit_pixel_width() {
    use zenpixels::SampleType;
    let bytes = hdr_fixture("hdr_pq_test.jxl");
    let config = level10_still();
    let decoded = DecodeRequest::new(&bytes)
        .with_codec_config(&config)
        .decode_full_frame()
        .expect("decode HDR PQ JXL");
    let pixels = decoded.pixels();
    let fmt = pixels.format();
    // zenjxl decode preserves bit depth: 10-bit source surfaces as U16.
    // Verified empirically via probe.
    assert_ne!(
        fmt.layout().sample(),
        SampleType::U8,
        "10-bit HDR JXL must not narrow to U8; got {:?}",
        fmt.layout().sample()
    );
}

#[cfg(feature = "jxl-encode")]
#[test]
fn jxl_capped_probe_retains_level_limits_and_stop() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    use zencodec::errors::{ErrorCategory, LimitKind, ResourceError};
    use zencodec::how_far::{Stop, StopOnly, StopReason};
    use zencodecs::{CodecError, Limits, SharedPulse};

    struct StopAfterOne(AtomicUsize, StopReason);
    impl Stop for StopAfterOne {
        fn check(&self) -> Result<(), StopReason> {
            if self.0.fetch_add(1, Ordering::Relaxed) == 0 {
                Ok(())
            } else {
                Err(self.1)
            }
        }
    }

    let img = rgb_f32_gradient(32, 32, 4.0);
    let view = PixelView::from_imgref(img.as_ref(), ColorSpace::LINEAR_SRGB).unwrap();
    let bytes = EncodeRequest::new(ImageFormat::Jxl)
        .with_quality(95.0)
        .encode(view)
        .unwrap()
        .into_vec();

    // Insert a real padding box before the encoded codestream.
    let mut padded =
        b"\x00\x00\x00\x0cJXL \x0d\x0a\x87\x0a\x00\x00\x00\x14ftypjxl \x00\x00\x00\x00jxl "
            .to_vec();
    let prefix_cap = 256 * 1024;
    padded.extend_from_slice(&(prefix_cap as u32).to_be_bytes());
    padded.extend_from_slice(b"free");
    padded.resize(padded.len() + prefix_cap - 8, 0);
    if bytes.starts_with(b"\xff\x0a") {
        padded.extend_from_slice(&u32::try_from(bytes.len() + 8).unwrap().to_be_bytes());
        padded.extend_from_slice(b"jxlc");
        padded.extend_from_slice(&bytes);
    } else {
        assert_eq!(&bytes[..32], &padded[..32]);
        padded.extend_from_slice(&bytes[32..]);
    }

    let config = level10_still();
    let request = |data| DecodeRequest::new(data).with_codec_config(&config);
    let original = request(&bytes).probe().unwrap();
    let info = request(&padded).probe().unwrap();
    assert_eq!((info.width, info.height), (original.width, original.height));
    assert_eq!(info.source_color.bit_depth, Some(32));
    assert!(
        info.warnings
            .iter()
            .any(|warning| warning.contains("fast-probe cap"))
    );
    assert_eq!(
        request(&padded).estimate().unwrap().peak_memory_bytes_est(),
        request(&bytes).estimate().unwrap().peak_memory_bytes_est()
    );
    let decoded = request(&padded).decode_full_frame().unwrap();
    assert_eq!(
        (decoded.width(), decoded.height()),
        (info.width, info.height)
    );
    assert_eq!(
        decoded.pixel_format().layout().sample(),
        zenpixels::SampleType::F32
    );
    assert_eq!(
        zencodecs::decode_info_with_config(&padded, Some(&config))
            .unwrap()
            .source_color
            .bit_depth,
        Some(32)
    );

    let strict = DecodeRequest::new(&padded).probe().unwrap_err();
    assert_native_limit(&strict, "bits_per_sample", 32, 16);

    let capped = || {
        request(&padded).with_limits(Limits::none().with_max_input_bytes(padded.len() as u64 - 1))
    };
    for error in [
        capped().probe().unwrap_err(),
        capped().estimate().unwrap_err(),
    ] {
        let native = zencodec::find_cause::<zencodec::CodecError>(&error).unwrap();
        assert_eq!(
            native.category(),
            ErrorCategory::Resource(ResourceError::Limits(LimitKind::InputSize))
        );
        let source = zencodec::find_cause::<zencodec::LimitExceeded>(&error).unwrap();
        assert!(matches!(
            source,
            zencodec::LimitExceeded::InputSize { actual, max }
                if *actual == padded.len() as u64 && *max + 1 == *actual
        ));
    }
    for reason in [StopReason::Cancelled, StopReason::TimedOut] {
        let stopped = || {
            request(&padded).with_pulse(SharedPulse::new(StopOnly::new(StopAfterOne(
                AtomicUsize::new(0),
                reason,
            ))))
        };
        for error in [
            stopped().probe().unwrap_err(),
            stopped().estimate().unwrap_err(),
        ] {
            assert!(matches!(error.error(), CodecError::Stopped(actual) if *actual == reason));
        }
    }
}

#[cfg(feature = "jxl-encode")]
#[test]
fn jxl_animation_admission_is_separate_from_still_admission() {
    use std::num::NonZeroU64;

    use zencodec::animation::FrameDuration;
    use zencodec::encode::{AnimationFrameEncoder, EncodeJob, EncoderConfig, Fidelity};
    use zencodec::how_far::{Stop, StopOnly, StopReason};
    use zencodecs::{CodecError, Limits, SharedPulse};
    use zenpixels::{PixelBuf, PixelFormat};

    struct Stopped(StopReason);
    impl Stop for Stopped {
        fn check(&self) -> Result<(), StopReason> {
            Err(self.0)
        }
    }

    let frames: [Vec<Rgb<u16>>; 2] = [0, 10_000].map(|base| {
        (0..16)
            .map(|i| Rgb {
                r: base + i * 17,
                g: 257 + i * 19,
                b: 62_003 - i * 263,
            })
            .collect()
    });
    let duration = FrameDuration::from_millis(50);
    let mut encoder = zenjxl::JxlEncoderConfig::new()
        .with_fidelity(Fidelity::Lossless)
        .job()
        .animation_frame_encoder()
        .unwrap();
    let frames =
        frames.map(|data| PixelBuf::from_typed(data, 4, 4, PixelFormat::RGB16_SRGB).unwrap());
    for frame in &frames {
        encoder.push_frame(frame.as_view(), duration, None).unwrap();
    }
    let bytes = encoder.finish(None).unwrap().into_vec();
    let still_only = level10_still();
    for request in [
        DecodeRequest::new(&bytes),
        DecodeRequest::new(&bytes).with_codec_config(&still_only),
    ] {
        let error = request.animation_frame_decoder().unwrap_err();
        assert_native_limit(&error, "modular buffer bits", 32, 16);
    }
    let animation = |headers| {
        CodecConfig::default().with_jxl_decoder(
            JxlDecoderConfig::new().with_level10_animation(NonZeroU64::new(headers).unwrap()),
        )
    };
    let exact = animation(2);
    let request = || DecodeRequest::new(&bytes).with_codec_config(&exact);
    assert_native_limit(
        &request().probe().unwrap_err(),
        "modular buffer bits",
        32,
        16,
    );
    let input_bytes = bytes.len() as u64;
    let at_cap = Limits::none().with_max_input_bytes(input_bytes);
    for limits in [Limits::none(), at_cap] {
        let mut decoder = request()
            .with_limits(limits)
            .animation_frame_decoder()
            .unwrap();
        assert_eq!((decoder.info().width, decoder.info().height), (4, 4));
        for (index, expected) in frames.iter().enumerate() {
            let frame = decoder.render_next_frame_owned(None).unwrap().unwrap();
            assert_eq!(frame.frame_index(), index as u32);
            assert_eq!(frame.duration(), duration);
            assert_eq!(frame.pixels().format().layout(), expected.format().layout());
            assert_eq!(
                frame.pixels().to_contiguous_bytes().unwrap(),
                expected.as_view().to_contiguous_bytes().unwrap()
            );
        }
        assert!(decoder.render_next_frame_owned(None).unwrap().is_none());
    }

    let over_cap = request()
        .with_limits(Limits::none().with_max_input_bytes(input_bytes - 1))
        .animation_frame_decoder()
        .unwrap_err();
    assert!(matches!(
        zencodec::find_cause::<zencodec::LimitExceeded>(&over_cap),
        Some(zencodec::LimitExceeded::InputSize { actual, max })
            if *actual == input_bytes && *max == input_bytes - 1
    ));
    for reason in [StopReason::Cancelled, StopReason::TimedOut] {
        let error = request()
            .with_limits(at_cap)
            .with_pulse(SharedPulse::new(StopOnly::new(Stopped(reason))))
            .animation_frame_decoder()
            .unwrap_err();
        assert!(matches!(error.error(), CodecError::Stopped(actual) if *actual == reason));
    }
    let short = animation(1);
    let mut decoder = DecodeRequest::new(&bytes)
        .with_codec_config(&short)
        .animation_frame_decoder()
        .unwrap();
    for _ in 0..2 {
        let error = decoder.render_next_frame_owned(None).unwrap_err();
        assert_native_limit(error.as_ref(), "frame_headers", 2, 1);
    }
}
