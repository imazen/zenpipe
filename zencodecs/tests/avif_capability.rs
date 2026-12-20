//! AVIF codec capability tests.
//!
//! Atomic per-leaf tests for the AVIF codec adapter — base decode/encode,
//! ICC byte-equal preservation, CICP code-point fidelity, EXIF and XMP
//! round-trips, gain-map decode (positive + negative cases), and the
//! `encode_with_precomputed_gainmap` resplitting path.
//!
//! See `docs/hdr-per-codec.md` for the full per-codec test plan.

#![cfg(feature = "avif-decode")]

#[cfg(feature = "avif-encode")]
use imgref::{ImgRef, ImgVec};
#[cfg(feature = "avif-encode")]
use rgb::Rgb;
use zencodecs::DecodeRequest;
#[cfg(feature = "avif-encode")]
use zencodecs::{EncodeRequest, ImageFormat, Metadata};
#[cfg(feature = "avif-encode")]
use zenpixels::{ColorSpace, PixelView};

#[cfg(feature = "avif-encode")]
#[path = "avif_capability/orientation.rs"]
mod orientation;

// ─── Inline fixtures (avoid common/mod.rs feature drift) ──────────────────

#[cfg(feature = "avif-encode")]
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

#[cfg(feature = "avif-encode")]
fn encode_avif_rgb8(img: ImgRef<'_, Rgb<u8>>, quality: f32) -> Vec<u8> {
    EncodeRequest::new(ImageFormat::Avif)
        .with_quality(quality)
        .encode_full_frame_rgb8(img)
        .expect("encode AVIF rgb8")
        .into_vec()
}

#[cfg(feature = "avif-encode")]
fn encode_avif_with_meta(img: ImgRef<'_, Rgb<u8>>, meta: Metadata, quality: f32) -> Vec<u8> {
    let view = PixelView::from_imgref(img, ColorSpace::SRGB).expect("from_imgref");
    EncodeRequest::new(ImageFormat::Avif)
        .with_quality(quality)
        .with_metadata(meta)
        .encode(view)
        .expect("encode AVIF with metadata")
        .into_vec()
}

#[cfg(feature = "avif-encode")]
fn decode_full(bytes: &[u8]) -> zencodecs::DecodeOutput {
    DecodeRequest::new(bytes)
        .decode_full_frame()
        .expect("decode AVIF")
}

#[cfg(feature = "avif-encode")]
fn synthetic_icc(len: usize) -> Vec<u8> {
    let mut v = Vec::with_capacity(len);
    v.extend_from_slice(&(len as u32).to_be_bytes());
    while v.len() < len {
        v.push((v.len() as u8).wrapping_mul(31));
    }
    if len >= 20 {
        v[12..16].copy_from_slice(b"mntr");
        v[16..20].copy_from_slice(b"RGB ");
    }
    if len >= 40 {
        v[36..40].copy_from_slice(b"acsp");
    }
    if len >= 132 {
        v[128..132].copy_from_slice(&0u32.to_be_bytes());
    }
    v
}

// ─── Base decode/encode ───────────────────────────────────────────────────

#[cfg(feature = "avif-encode")]
#[test]
fn avif_rgb8_round_trip_dimensions_preserved() {
    let img = rgb8_image(32, 24);
    let bytes = encode_avif_rgb8(img.as_ref(), 80.0);
    let decoded = decode_full(&bytes);
    assert_eq!(decoded.info().width, 32);
    assert_eq!(decoded.info().height, 24);
    assert_eq!(decoded.info().format, ImageFormat::Avif);
}

#[cfg(feature = "avif-encode")]
#[test]
fn avif_quality_parameter_changes_size() {
    let img = rgb8_image(64, 64);
    let high = encode_avif_rgb8(img.as_ref(), 95.0);
    let low = encode_avif_rgb8(img.as_ref(), 20.0);
    assert!(
        high.len() > low.len(),
        "AVIF quality=95 should be larger than quality=20, got {} vs {}",
        high.len(),
        low.len(),
    );
}

// ─── ICC profile round-trip ───────────────────────────────────────────────

#[cfg(feature = "avif-encode")]
#[test]
fn avif_icc_profile_byte_equal_round_trip() {
    let img = rgb8_image(32, 32);
    let icc = synthetic_icc(256);
    let meta = Metadata::none().with_icc(icc.clone());

    let bytes = encode_avif_with_meta(img.as_ref(), meta, 80.0);
    let decoded = decode_full(&bytes);

    let extracted = decoded
        .info()
        .source_color
        .icc_profile
        .as_ref()
        .expect("ICC should round-trip on AVIF");
    assert_eq!(
        extracted.as_ref(),
        icc.as_slice(),
        "ICC bytes must be byte-equal after AVIF round-trip"
    );
}

// ─── CICP extraction (the AVIF-specific capability) ──────────────────────

#[cfg(feature = "avif-encode")]
#[test]
fn avif_default_encode_emits_some_cicp() {
    // Even when the caller doesn't specify CICP, AVIF's colr box should
    // describe the encoded color space. After decode, source_color.cicp
    // must be Some — that's the format's invariant.
    let img = rgb8_image(16, 16);
    let bytes = encode_avif_rgb8(img.as_ref(), 80.0);
    let decoded = decode_full(&bytes);
    assert!(
        decoded.info().source_color.cicp.is_some(),
        "AVIF decode must surface CICP from the colr box"
    );
}

#[cfg(feature = "avif-encode")]
#[test]
fn avif_default_encode_yields_srgb_cicp() {
    // Default encode of sRGB pixels should produce CICP indicating BT.709
    // primaries and sRGB transfer (1, 13, *, true) or close. We assert the
    // primaries+transfer pair specifically; the matrix coefficient may
    // vary by encoder default.
    let img = rgb8_image(16, 16);
    let bytes = encode_avif_rgb8(img.as_ref(), 80.0);
    let decoded = decode_full(&bytes);
    let cicp = decoded
        .info()
        .source_color
        .cicp
        .expect("CICP must be present after AVIF decode");
    assert_eq!(
        cicp.color_primaries, 1,
        "default sRGB encode → CICP primaries must be 1 (BT.709), got {}",
        cicp.color_primaries
    );
    assert_eq!(
        cicp.transfer_characteristics, 13,
        "default sRGB encode → CICP transfer must be 13 (sRGB), got {}",
        cicp.transfer_characteristics
    );
}

// ─── EXIF / XMP round-trip ───────────────────────────────────────────────

/// Build a minimal little-endian TIFF/EXIF blob with one Orientation tag.
#[cfg(feature = "avif-encode")]
fn build_minimal_exif_with_orientation(value: u16) -> Vec<u8> {
    let mut v = Vec::new();
    v.extend_from_slice(b"II\x2a\x00");
    v.extend_from_slice(&8u32.to_le_bytes());
    v.extend_from_slice(&1u16.to_le_bytes());
    v.extend_from_slice(&0x0112u16.to_le_bytes());
    v.extend_from_slice(&3u16.to_le_bytes());
    v.extend_from_slice(&1u32.to_le_bytes());
    v.extend_from_slice(&(value as u32).to_le_bytes());
    v.extend_from_slice(&0u32.to_le_bytes());
    v
}

/// Preserving stored orientation retains the original EXIF Orientation tag.
#[cfg(feature = "avif-encode")]
#[test]
fn avif_exif_round_trip_preserves_blob() {
    use zencodec::{Orientation, OrientationHint, encode::EncodeOrientation};

    let img = rgb8_image(32, 24);
    let exif = build_minimal_exif_with_orientation(6);
    let meta = Metadata::none().with_exif(exif.clone());
    let view = PixelView::from_imgref(img.as_ref(), ColorSpace::SRGB).unwrap();
    let encoded = EncodeRequest::new(ImageFormat::Avif)
        .with_quality(75.0)
        .with_metadata(meta)
        .with_orientation_mode(EncodeOrientation::PreserveStored)
        .encode(view)
        .unwrap();
    let decoded = DecodeRequest::new(encoded.as_ref())
        .with_orientation(OrientationHint::Preserve)
        .decode_full_frame()
        .unwrap();
    assert_eq!((decoded.width(), decoded.height()), (32, 24));
    assert_eq!(decoded.info().orientation, Orientation::Rotate90);

    // The Exif box payload may be re-wrapped by the encoder; what we
    // require is that *some* EXIF blob comes back, containing our
    // orientation tag bytes. A byte-equal assertion is too strict because
    // AVIF Exif boxes prepend a 4-byte `tiff_header_offset` field per
    // ISO/IEC 23008-12 §A.2.1.
    let extracted_meta = decoded.info().metadata();
    let extracted = extracted_meta
        .exif
        .as_ref()
        .expect("EXIF should round-trip on AVIF");
    let needle = &exif[8..]; // skip 8-byte TIFF header — search for IFD bytes
    assert!(
        extracted.windows(needle.len()).any(|w| w == needle),
        "EXIF round-trip should contain the original IFD payload"
    );
}

/// A re-encode writes upright pixels and orientation 1 (imazen/zencodec#132:
/// HEIF `imir` reads opposite ways in the 2017 and 2022 editions, and several
/// readers ignore `irot` without being asked), so no `irot`/`imir` is written:
/// the decode reports `Identity` with the dimensions rotated.
#[cfg(feature = "avif-encode")]
#[test]
fn avif_explicit_orientation_is_baked() {
    use zencodec::Orientation;
    let img = rgb8_image(32, 16);
    let meta = Metadata::none().with_orientation(Orientation::Rotate90);
    let decoded = decode_full(&encode_avif_with_meta(img.as_ref(), meta, 75.0));
    assert_eq!(decoded.info().orientation, Orientation::Identity);
    assert_eq!((decoded.width(), decoded.height()), (16, 32), "rotated 90°");
}

/// An EXIF Orientation tag reaches `Metadata::orientation` through
/// `Metadata::with_exif`, and is baked the same way.
#[cfg(feature = "avif-encode")]
#[test]
fn avif_exif_orientation_is_baked() {
    let img = rgb8_image(32, 16);
    let exif = build_minimal_exif_with_orientation(6);
    let meta = Metadata::none().with_exif(exif);
    let decoded = decode_full(&encode_avif_with_meta(img.as_ref(), meta, 75.0));
    assert_eq!(decoded.info().orientation, zencodec::Orientation::Identity);
    assert_eq!((decoded.width(), decoded.height()), (16, 32), "rotated 90°");
}

#[cfg(feature = "avif-encode")]
#[test]
fn avif_xmp_round_trip_preserves_marker() {
    let img = rgb8_image(32, 32);
    let xmp = br#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description xmlns:tiff="http://ns.adobe.com/tiff/1.0/">
<tiff:ImageDescription>avif capability marker</tiff:ImageDescription>
</rdf:Description>
</rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#
        .to_vec();
    let meta = Metadata::none().with_xmp(xmp);
    let bytes = encode_avif_with_meta(img.as_ref(), meta, 75.0);
    let decoded = decode_full(&bytes);

    let extracted_meta = decoded.info().metadata();
    let extracted = extracted_meta.xmp.as_ref().expect("XMP should round-trip");
    let s = core::str::from_utf8(extracted).expect("XMP must be UTF-8");
    assert!(
        s.contains("avif capability marker"),
        "XMP packet must preserve our marker; got: {s:?}",
    );
}

// ─── Gain map detection (negative case) ───────────────────────────────────

#[cfg(all(feature = "avif-encode", feature = "jpeg-ultrahdr"))]
#[test]
fn decode_gain_map_returns_none_for_plain_avif() {
    let img = rgb8_image(32, 32);
    let bytes = encode_avif_rgb8(img.as_ref(), 80.0);
    let (_decoded, gainmap) = DecodeRequest::new(&bytes)
        .decode_gain_map()
        .expect("decode_gain_map shouldn't error on plain AVIF");
    assert!(
        gainmap.is_none(),
        "plain AVIF must not produce a gain map (negative case)"
    );
}

// ─── Real HDR fixture: BT.709 + PQ transfer (ISO 21496-1 HDR base) ───────
//
// Fixture: seine_hdr_gainmap_srgb.avif (from AOMediaCodec/libavif tests/data,
// fetched and SHA-256 verified by `scripts/setup-gainmap-fixtures.sh`).
// CICP = (1, 16, 6, true) = BT.709 primaries + PQ transfer + BT.709 matrix
// + full range. 10-bit. Real-world HDR AVIF shipped by content pipelines.

fn hdr_avif_fixture() -> std::path::PathBuf {
    let workspace = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .expect("member crate has a workspace parent");
    let directory = std::env::var_os("ZENPIPE_GAINMAP_FIXTURES")
        .filter(|directory| !directory.is_empty())
        .map(|directory| workspace.join(directory))
        .unwrap_or_else(|| workspace.join("target/test-fixtures/gainmap"));
    let path = directory.join("seine_hdr_gainmap_srgb.avif");
    assert!(
        path.is_file(),
        "missing fixture {}; run `bash scripts/setup-gainmap-fixtures.sh` from the workspace root (ZENPIPE_GAINMAP_FIXTURES selects the cache)",
        path.display(),
    );
    path
}

#[test]
fn avif_hdr_fixture_surfaces_pq_transfer_characteristic() {
    let bytes = std::fs::read(hdr_avif_fixture()).expect("HDR AVIF fixture must be readable");
    let info = zencodecs::from_bytes_with_registry(&bytes, &zencodecs::AllowedFormats::all())
        .expect("probe HDR AVIF");
    let cicp = info
        .source_color
        .cicp
        .expect("AVIF colr box must surface CICP");
    assert_eq!(
        cicp.transfer_characteristics, 16,
        "HDR fixture must report PQ (CICP transfer=16), got {}",
        cicp.transfer_characteristics
    );
    assert!(cicp.full_range, "HDR AVIF fixture is full-range");
}

#[test]
fn avif_hdr_fixture_surfaces_10bit_depth() {
    let bytes = std::fs::read(hdr_avif_fixture()).expect("HDR AVIF fixture must be readable");
    let info = zencodecs::from_bytes_with_registry(&bytes, &zencodecs::AllowedFormats::all())
        .expect("probe HDR AVIF");
    assert_eq!(
        info.source_color.bit_depth,
        Some(10),
        "HDR AVIF fixture is 10-bit — probe must surface bit_depth=Some(10)"
    );
}

/// Pins 10-bit HDR AVIF decode precision: `decode_full_frame()` must return a
/// 16-bit `PixelBuffer` rather than narrowing 10-bit PQ samples to `SampleType::U8`.
#[test]
fn avif_hdr_fixture_decode_preserves_10bit_pixel_width() {
    use zenpixels::SampleType;
    let bytes = std::fs::read(hdr_avif_fixture()).expect("HDR AVIF fixture must be readable");
    let decoded = DecodeRequest::new(&bytes)
        .decode_full_frame()
        .expect("decode HDR AVIF");
    let pixels = decoded.pixels();
    let fmt = pixels.format();
    // zenavif-trait returns a 16-bit buffer for 10-bit sources (rather
    // than narrowing to u8). This test pins that invariant — if a future
    // refactor accidentally narrows to U8, we catch it.
    assert_ne!(
        fmt.layout().sample(),
        SampleType::U8,
        "10-bit HDR AVIF must not narrow to U8; got {:?}",
        fmt.layout().sample()
    );
    // Verified empirically: zenavif returns SampleType::U16 for 10-bit sources.
}

#[cfg(feature = "avif-encode")]
#[test]
fn avif_16bit_lossless_falls_back_cleanly_under_automatic_svt_first() {
    let pixels = vec![[1024u16, 32768u16, 65000u16]; 16 * 16];
    let bytes: &[u8] = bytemuck::cast_slice(&pixels);
    let fmt = zenpixels::PixelFormat::RGB16_SRGB;
    let view = PixelView::new(bytes, 16, 16, 16 * 6, &fmt).expect("RGB16 PixelView");
    let encoded = EncodeRequest::new(ImageFormat::Avif)
        .with_lossless(true)
        .encode(view)
        .expect("16-bit lossless AVIF via automatic fallback");
    let decoded = decode_full(encoded.data());
    assert_eq!(decoded.info().width, 16);
    assert_eq!(decoded.info().height, 16);
    assert_eq!(decoded.info().format, ImageFormat::Avif);
}

// ─── Robustness ───────────────────────────────────────────────────────────

#[cfg(feature = "jpeg-ultrahdr")]
#[test]
fn decode_gain_map_handles_garbage_avif_without_panic() {
    // Truncated AVIF magic. Implementation must error or return None,
    // never panic.
    let bytes: Vec<u8> = b"\x00\x00\x00\x20ftypavif\x00\x00\x00\x00garbage".to_vec();
    let _ = DecodeRequest::new(&bytes).decode_gain_map();
}
