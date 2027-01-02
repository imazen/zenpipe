//! PNG codec capability tests.
//!
//! Tier 2 codec — no gain map (per PNG spec for the standard chunks),
//! sRGB only by convention. PNG does have a `cICP` chunk in the spec
//! but `zenpng` doesn't currently surface it — that gap is captured as
//! an `#[ignore]`d test.
//!
//! See `docs/hdr-per-codec.md` for the full per-codec test plan.

#![cfg(feature = "png")]

use imgref::{ImgRef, ImgVec};
use rgb::{Rgb, Rgba};
use zencodecs::{DecodeRequest, EncodeRequest, ImageFormat, Metadata};
use zenpixels::{ColorSpace, PixelView};

// ─── Inline fixtures ─────────────────────────────────────────────────────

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

fn rgba8_image(w: usize, h: usize) -> ImgVec<Rgba<u8>> {
    let pixels: Vec<Rgba<u8>> = (0..w * h)
        .map(|i| Rgba {
            r: (i % w) as u8,
            g: (i / w) as u8,
            b: 128,
            a: 200,
        })
        .collect();
    ImgVec::new(pixels, w, h)
}

fn encode_png_rgb8(img: ImgRef<'_, Rgb<u8>>) -> Vec<u8> {
    EncodeRequest::new(ImageFormat::Png)
        .encode_full_frame_rgb8(img)
        .expect("encode PNG rgb8")
        .into_vec()
}

fn encode_png_rgba8(img: ImgRef<'_, Rgba<u8>>) -> Vec<u8> {
    EncodeRequest::new(ImageFormat::Png)
        .encode_full_frame_rgba8(img)
        .expect("encode PNG rgba8")
        .into_vec()
}

fn encode_png_with_meta(img: ImgRef<'_, Rgb<u8>>, meta: Metadata) -> Vec<u8> {
    let view = PixelView::from_imgref(img, ColorSpace::SRGB).expect("from_imgref");
    EncodeRequest::new(ImageFormat::Png)
        .with_metadata(meta)
        .encode(view)
        .expect("encode PNG with metadata")
        .into_vec()
}

fn decode_full(bytes: &[u8]) -> zencodecs::DecodeOutput {
    DecodeRequest::new(bytes)
        .decode_full_frame()
        .expect("decode PNG")
}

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

// ─── Base decode/encode (lossless) ───────────────────────────────────────

#[test]
fn png_rgb8_round_trip_dimensions_preserved() {
    let img = rgb8_image(48, 32);
    let bytes = encode_png_rgb8(img.as_ref());
    let decoded = decode_full(&bytes);
    assert_eq!(decoded.info().width, 48);
    assert_eq!(decoded.info().height, 32);
    assert_eq!(decoded.info().format, ImageFormat::Png);
}

#[test]
fn png_rgba8_round_trip_alpha_preserved() {
    let img = rgba8_image(32, 32);
    let bytes = encode_png_rgba8(img.as_ref());
    let decoded = decode_full(&bytes);
    assert!(
        decoded.info().has_alpha,
        "PNG RGBA8 must round-trip with has_alpha=true"
    );
}

#[test]
fn png_rgba8_round_trip_is_lossless_pixel_byte_equal() {
    let img = rgba8_image(16, 16);
    let bytes = encode_png_rgba8(img.as_ref());
    let decoded = decode_full(&bytes);

    let pixels = decoded.pixels();
    let actual: &[u8] = pixels.as_strided().unwrap().0;
    let original: &[u8] = bytemuck::cast_slice(img.buf());
    assert_eq!(
        actual.len(),
        original.len(),
        "PNG must preserve buffer size exactly"
    );
    assert_eq!(
        actual, original,
        "PNG is lossless — pixels must be byte-equal after round-trip"
    );
}

// ─── 16-bit (16 bpc) round-trip ──────────────────────────────────────────

/// zenpng preserves 16-bit precision end-to-end. Encoding RGBA16 input
/// and decoding must return the same u16 bytes (PNG is lossless) and
/// the decoded pixel buffer's channel type must be `U16`, not narrowed
/// to `U8` by the trait layer.
#[test]
fn png_rgba16_round_trip_is_lossless_pixel_byte_equal() {
    use imgref::ImgVec;
    use rgb::Rgba;
    use zenpixels::SampleType;

    let pixels: Vec<Rgba<u16>> = (0..32 * 32)
        .map(|i| Rgba {
            r: (i * 257) as u16,
            g: (i * 251) as u16,
            b: (65535 - i * 257) as u16,
            a: 0xC0DE,
        })
        .collect();
    let img = ImgVec::new(pixels, 32, 32);
    let view = PixelView::from_imgref(img.as_ref(), ColorSpace::SRGB_ALPHA).expect("from_imgref");

    let bytes = EncodeRequest::new(ImageFormat::Png)
        .encode(view)
        .expect("encode PNG rgba16")
        .into_vec();

    let decoded = DecodeRequest::new(&bytes)
        .decode_full_frame()
        .expect("decode PNG");
    let pixels = decoded.pixels();
    let fmt = pixels.format();
    assert_eq!(
        fmt.layout().sample(),
        SampleType::U16,
        "16-bit PNG must not narrow to U8; got {:?}",
        fmt.layout().sample()
    );

    let actual: &[u8] = decoded.pixels().as_strided().unwrap().0;
    let original: &[u8] = bytemuck::cast_slice(img.buf());
    assert_eq!(
        actual.len(),
        original.len(),
        "PNG 16bpc must preserve buffer size exactly"
    );
    assert_eq!(
        actual, original,
        "PNG is lossless — 16bpc pixels must be byte-equal"
    );
}

/// External 16-bit PNG fixtures from pngsuite (via image-rs test corpus):
/// decode must surface `ChannelType::U16` and `info.source_color.bit_depth
/// = Some(16)`.
#[ignore = "needs codec-corpus PNG pngsuite at /mnt/v/GitHub/codec-corpus/; run with cargo test -- --ignored"]
#[test]
fn png_external_16bit_samples_decode_at_16bpc() {
    use zenpixels::SampleType;
    let files = [
        "/mnt/v/GitHub/codec-corpus/image-rs/test-images/png/16bpc/basi0g16.png",
        "/mnt/v/GitHub/codec-corpus/image-rs/test-images/png/16bpc/basn2c16.png",
        "/mnt/v/GitHub/codec-corpus/image-rs/test-images/png/16bpc/basn6a16.png",
    ];
    for f in &files {
        let bytes = std::fs::read(f).expect("fixture must be present");
        let decoded = DecodeRequest::new(&bytes)
            .decode_full_frame()
            .expect("decode 16bpc PNG");
        assert_eq!(
            decoded.pixels().format().layout().sample(),
            SampleType::U16,
            "{}: expected U16 channel type",
            f
        );
        assert_eq!(
            decoded.info().source_color.bit_depth,
            Some(16),
            "{}: expected bit_depth=Some(16)",
            f
        );
    }
}

// ─── ICC profile round-trip (iCCP chunk) ─────────────────────────────────

#[test]
fn png_icc_profile_byte_equal_round_trip() {
    let img = rgb8_image(32, 32);
    let icc = synthetic_icc(256);
    let meta = Metadata::none().with_icc(icc.clone());

    let bytes = encode_png_with_meta(img.as_ref(), meta);
    let decoded = decode_full(&bytes);

    let extracted = decoded
        .info()
        .source_color
        .icc_profile
        .as_ref()
        .expect("ICC must round-trip on PNG (iCCP chunk)");
    assert_eq!(
        extracted.as_ref(),
        icc.as_slice(),
        "PNG must preserve ICC bytes verbatim"
    );
}

#[test]
fn png_no_icc_decodes_with_none_icc() {
    let img = rgb8_image(32, 32);
    let bytes = encode_png_rgb8(img.as_ref());
    let decoded = decode_full(&bytes);
    assert!(
        decoded.info().source_color.icc_profile.is_none(),
        "PNG without iCCP must report None"
    );
}

// ─── XMP round-trip (iTXt chunk) ─────────────────────────────────────────

#[test]
fn png_xmp_round_trip_preserves_marker() {
    let img = rgb8_image(32, 32);
    let xmp = br#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?>
<x:xmpmeta xmlns:x="adobe:ns:meta/">
<rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#">
<rdf:Description xmlns:tiff="http://ns.adobe.com/tiff/1.0/">
<tiff:ImageDescription>png capability marker</tiff:ImageDescription>
</rdf:Description>
</rdf:RDF>
</x:xmpmeta>
<?xpacket end="w"?>"#
        .to_vec();
    let meta = Metadata::none().with_xmp(xmp);
    let bytes = encode_png_with_meta(img.as_ref(), meta);
    let decoded = decode_full(&bytes);

    let extracted_meta = decoded.info().metadata();
    let extracted = extracted_meta
        .xmp
        .as_ref()
        .expect("XMP should round-trip on PNG (iTXt chunk)");
    let s = core::str::from_utf8(extracted).expect("XMP must be UTF-8");
    assert!(
        s.contains("png capability marker"),
        "XMP packet must preserve marker; got {s:?}"
    );
}

// ─── Negative gain map ───────────────────────────────────────────────────

#[cfg(feature = "jpeg-ultrahdr")]
#[test]
fn decode_gain_map_returns_none_for_png() {
    let img = rgb8_image(32, 32);
    let bytes = encode_png_rgb8(img.as_ref());
    let (_, gainmap) = DecodeRequest::new(&bytes)
        .decode_gain_map()
        .expect("decode_gain_map shouldn't error on PNG");
    assert!(
        gainmap.is_none(),
        "PNG must not produce a gain map (no spec support)"
    );
}

// ─── Robustness ──────────────────────────────────────────────────────────

#[test]
fn decode_handles_garbage_png_without_panic() {
    let bytes: Vec<u8> = b"\x89PNG\r\n\x1a\ngarbage past PNG signature".to_vec();
    let _ = DecodeRequest::new(&bytes).decode_full_frame();
}

// ─── PNG cICP chunk round-trip ──────────────────────────────────────────

/// PNG 1.3+ defines the `cICP` chunk for CICP-style color metadata
/// (ITU-T H.273). zenpng's encode + decode both wire the chunk through
/// (zenpng/src/codec.rs:2349 → with_cicp on encode,
/// zenpng/src/decoder/mod.rs:58 → ancillary.cicp on decode), and the
/// zencodecs adapter forwards Metadata::cicp into PngWriteMetadata.
///
/// This test verifies the full round-trip:
/// `Metadata::with_cicp(BT2100_PQ)` → cICP chunk → decode →
/// `info.source_color.cicp == Some(BT2100_PQ)`.
#[test]
fn png_cicp_chunk_round_trips() {
    use zencodec::Cicp;
    let img = rgb8_image(32, 32);
    // BT.2100 PQ — primaries=9, transfer=16, matrix=9, full_range=true.
    // (Picked deliberately non-default to prove it's the value we set.)
    let cicp = Cicp::BT2100_PQ_RGB;
    let meta = Metadata::none().with_cicp(cicp);

    let bytes = encode_png_with_meta(img.as_ref(), meta);
    let decoded = decode_full(&bytes);

    let extracted = decoded
        .info()
        .source_color
        .cicp
        .expect("CICP must round-trip on PNG via the cICP chunk");
    assert_eq!(extracted.color_primaries, 9);
    assert_eq!(extracted.transfer_characteristics, 16);
    // PNG-3 §11.3.2.6: cICP matrix_coefficients SHALL be 0 — PNG stores
    // RGB, not YCbCr. The color-emit resolver normalizes BT2100_PQ's
    // matrix 9 to 0 on the way into the chunk (echoing 9 verbatim, as
    // this test originally expected, was a spec violation).
    assert_eq!(extracted.matrix_coefficients, 0);
    assert!(extracted.full_range);
}

#[cfg(all(feature = "png-zenquant", feature = "tonemap"))]
#[test]
fn lossy_png_tone_maps_hdr_pq_while_lossless_preserves_hdr() {
    use zencodec::Cicp;
    use zenpixels::hdr::ContentLightLevel;
    use zenpixels::{PixelFormat, SampleType};

    const NITS: [f32; 8] = [0.0, 1.0, 10.0, 50.0, 100.0, 203.0, 400.0, 1000.0];
    let w = NITS.len() as u32;
    let h = 4u32;
    let row: Vec<u8> = NITS
        .iter()
        .flat_map(|&n| {
            let v = (linear_srgb::default::linear_to_pq(n / 10_000.0).clamp(0.0, 1.0) * 65535.0
                + 0.5) as u16;
            [v, v, v]
        })
        .flat_map(u16::to_ne_bytes)
        .collect();
    let px = row.repeat(h as usize);
    let stride = w as usize * 6;
    let fmt = PixelFormat::RGB16_BT2100_PQ;
    let mut meta = Metadata::none().with_cicp(Cicp::new(9, 16, 0, true));
    meta.content_light_level = Some(ContentLightLevel::new(1000, 400));

    // 1. One-shot lossy PNG (quality < 100, !lossless) must tone-map HDR -> SDR 8-bit.
    let lossy_bytes = EncodeRequest::new(ImageFormat::Png)
        .with_quality(80.0)
        .with_metadata(meta.clone())
        .encode(PixelView::new(&px, w, h, stride, &fmt).unwrap())
        .expect("lossy PNG encode of RGB16_BT2100_PQ must succeed")
        .into_vec();
    let lossy_dec = DecodeRequest::new(&lossy_bytes)
        .decode_full_frame()
        .unwrap();
    assert_eq!(
        lossy_dec.pixel_format().layout().sample(),
        SampleType::U8,
        "lossy PNG of HDR PQ must produce 8-bit SDR"
    );
    assert_ne!(
        lossy_dec.info().source_color.cicp,
        Some(Cicp::new(9, 16, 0, true)),
        "lossy PNG of HDR PQ must not retain PQ CICP"
    );
    let bpp = lossy_dec.pixel_format().layout().bytes_per_pixel();
    let r0 = lossy_dec.pixels().row(0);
    let grays: Vec<u8> = (0..w as usize).map(|x| r0[x * bpp]).collect();
    assert!(
        grays[5] >= 200,
        "203-nit reference white must tone-map near SDR white (raw PQ would be ~148): {grays:?}"
    );
    assert!(
        grays[7] >= 245,
        "1000-nit MaxCLL peak must tone-map near 255: {grays:?}"
    );

    // 2. Streaming lossy PNG must also tone-map HDR -> SDR 8-bit.
    let mut se = EncodeRequest::new(ImageFormat::Png)
        .with_quality(80.0)
        .with_metadata(meta.clone())
        .build_streaming_encoder(w, h)
        .unwrap();
    se.encoder.begin(w, h, fmt.clone()).unwrap();
    for y in 0..h as usize {
        se.encoder
            .push_rows(
                PixelView::new(&px[y * stride..(y + 1) * stride], w, 1, stride, &fmt).unwrap(),
            )
            .unwrap();
    }
    let mut stream_bytes = Vec::new();
    se.encoder.take_output(&mut stream_bytes);
    stream_bytes.extend_from_slice(se.encoder.finish().unwrap().data());
    let stream_dec = DecodeRequest::new(&stream_bytes)
        .decode_full_frame()
        .unwrap();
    assert_eq!(stream_dec.pixel_format().layout().sample(), SampleType::U8);
    assert_ne!(
        stream_dec.info().source_color.cicp,
        Some(Cicp::new(9, 16, 0, true))
    );

    // 3. Lossless PNG (default, explicit lossless=true, or quality=100) must preserve 16-bit HDR.
    for (label, req) in [
        ("default lossless", EncodeRequest::new(ImageFormat::Png)),
        (
            "explicit lossless",
            EncodeRequest::new(ImageFormat::Png)
                .with_quality(80.0)
                .with_lossless(true),
        ),
        (
            "quality 100",
            EncodeRequest::new(ImageFormat::Png).with_quality(100.0),
        ),
    ] {
        let bytes = req
            .with_metadata(meta.clone())
            .encode(PixelView::new(&px, w, h, stride, &fmt).unwrap())
            .unwrap_or_else(|e| panic!("{label} encode failed: {e}"))
            .into_vec();
        let dec = DecodeRequest::new(&bytes).decode_full_frame().unwrap();
        assert_eq!(
            dec.pixel_format().layout().sample(),
            SampleType::U16,
            "{label} must preserve 16-bit HDR samples"
        );
        assert_eq!(
            dec.info().source_color.cicp,
            Some(Cicp::new(9, 16, 0, true)),
            "{label} must preserve BT.2100 PQ CICP"
        );
    }
}
