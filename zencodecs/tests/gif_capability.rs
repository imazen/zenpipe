//! GIF codec capability tests.
//!
//! Tier 2 codec — 8-bit indexed palette, no metadata in the standard
//! GIF spec, lossy via palette quantisation. Animation is GIF's reason
//! for existing in 2026, so animation round-trip is a first-class test.
//!
//! See `docs/hdr-per-codec.md` for the per-codec test plan.

#![cfg(feature = "gif")]

use imgref::{ImgRef, ImgVec};
use rgb::Rgba;
use zencodecs::{DecodeRequest, EncodeRequest, ImageFormat, Metadata};
use zenpixels::{ColorSpace, PixelView};

fn rgba8_image(w: usize, h: usize) -> ImgVec<Rgba<u8>> {
    let pixels: Vec<Rgba<u8>> = (0..w * h)
        .map(|i| Rgba {
            r: (i % w) as u8,
            g: (i / w) as u8,
            b: 128,
            a: 255,
        })
        .collect();
    ImgVec::new(pixels, w, h)
}

fn encode_gif_rgba8(img: ImgRef<'_, Rgba<u8>>, quality: f32) -> Vec<u8> {
    EncodeRequest::new(ImageFormat::Gif)
        .with_quality(quality)
        .encode_full_frame_rgba8(img)
        .expect("encode GIF")
        .into_vec()
}

fn decode_full(bytes: &[u8]) -> zencodecs::DecodeOutput {
    DecodeRequest::new(bytes)
        .decode_full_frame()
        .expect("decode GIF")
}

// ─── Base decode/encode ───────────────────────────────────────────────────

#[test]
fn gif_rgba8_round_trip_dimensions_preserved() {
    let img = rgba8_image(48, 32);
    let bytes = encode_gif_rgba8(img.as_ref(), 75.0);
    let decoded = decode_full(&bytes);
    assert_eq!(decoded.info().width, 48);
    assert_eq!(decoded.info().height, 32);
    assert_eq!(decoded.info().format, ImageFormat::Gif);
}

fn rgb_rmse(expected: &ImgVec<Rgba<u8>>, encoded: &[u8]) -> f64 {
    let decoded = decode_full(encoded);
    let rgba_buf = zencodecs::to_rgba8(&decoded.pixels()).expect("to_rgba8");
    let got = rgba_buf
        .as_view()
        .to_contiguous_bytes()
        .expect("contiguous");
    let src = expected.buf();
    assert_eq!(got.len(), src.len() * 4);
    let mut sum_sq = 0.0_f64;
    for (px, chunk) in src.iter().zip(got.as_chunks::<4>().0) {
        let dr = f64::from(chunk[0]) - f64::from(px.r);
        let dg = f64::from(chunk[1]) - f64::from(px.g);
        let db = f64::from(chunk[2]) - f64::from(px.b);
        sum_sq += dr * dr + dg * dg + db * db;
    }
    (sum_sq / (src.len() * 3) as f64).sqrt()
}

#[test]
fn gif_quality_parameter_changes_size() {
    // Use a more colourful image so palette quantisation actually shows
    // a quality difference. Solid gradients can collapse to a tiny
    // palette regardless of the quality knob.
    let mut pixels = Vec::with_capacity(96 * 96);
    for y in 0..96 {
        for x in 0..96 {
            let r = ((x as usize * y as usize) % 256) as u8;
            let g = ((x as usize + (y as usize * 7)) % 256) as u8;
            let b = ((x as usize * 11 + y as usize * 3) % 256) as u8;
            pixels.push(Rgba { r, g, b, a: 255 });
        }
    }
    let img = ImgVec::new(pixels, 96, 96);

    let high = encode_gif_rgba8(img.as_ref(), 95.0);
    let low = encode_gif_rgba8(img.as_ref(), 20.0);
    // GIF's quality knob drives quantizer effort/fidelity (256-color palette
    // optimization): higher quality must produce distinct output AND strictly
    // lower reconstruction error (better palettes can also LZW-compress smaller).
    assert_ne!(
        high, low,
        "GIF quality=95 and quality=20 must not produce identical bytes"
    );
    let rmse_high = rgb_rmse(&img, &high);
    let rmse_low = rgb_rmse(&img, &low);
    assert!(
        rmse_high < rmse_low,
        "GIF quality=95 should have lower RMSE than quality=20, got {rmse_high:.3} vs {rmse_low:.3}"
    );
}

// ─── Negative metadata cases (GIF spec carries no ICC/EXIF/XMP) ──────────

#[test]
fn gif_no_icc_returned_after_round_trip() {
    let img = rgba8_image(16, 16);
    let bytes = encode_gif_rgba8(img.as_ref(), 75.0);
    let decoded = decode_full(&bytes);
    assert!(
        decoded.info().source_color.icc_profile.is_none(),
        "GIF spec doesn't carry ICC; decode must report None"
    );
}

#[test]
fn gif_icc_input_is_dropped_by_default_and_refused_when_strict() {
    // GIF carries no colour metadata. zencodecs fits the description before
    // the codec runs (`color_fit`): a profile that describes no colour space
    // is dropped with the pixels unchanged, and under `EncodePolicy::strict`
    // the encode refuses instead of dropping it.
    let img = rgba8_image(16, 16);
    let meta = Metadata::none().with_icc(vec![0u8; 256]);

    let view = PixelView::from_imgref(img.as_ref(), ColorSpace::SRGB_ALPHA).expect("from_imgref");
    let bytes = EncodeRequest::new(ImageFormat::Gif)
        .with_quality(75.0)
        .with_metadata(meta.clone())
        .encode(view)
        .expect("default policy drops an unusable profile")
        .into_vec();
    assert!(
        decode_full(&bytes)
            .info()
            .source_color
            .icc_profile
            .is_none(),
        "GIF output must not claim an ICC profile"
    );

    let view = PixelView::from_imgref(img.as_ref(), ColorSpace::SRGB_ALPHA).expect("from_imgref");
    let strict = EncodeRequest::new(ImageFormat::Gif)
        .with_quality(75.0)
        .with_metadata(meta)
        .with_encode_policy(zencodec::encode::EncodePolicy::none().with_strict(true))
        .encode(view);
    assert!(
        strict.is_err(),
        "strict encode must refuse to drop a profile GIF cannot carry"
    );
}

// ─── Negative gain map ───────────────────────────────────────────────────

#[cfg(feature = "jpeg-ultrahdr")]
#[test]
fn decode_gain_map_returns_none_for_gif() {
    let img = rgba8_image(32, 32);
    let bytes = encode_gif_rgba8(img.as_ref(), 75.0);
    let (_, gainmap) = DecodeRequest::new(&bytes)
        .decode_gain_map()
        .expect("decode_gain_map shouldn't error on GIF");
    assert!(
        gainmap.is_none(),
        "GIF must not produce a gain map (no spec support)"
    );
}

// ─── Robustness ──────────────────────────────────────────────────────────

#[test]
fn decode_handles_garbage_gif_without_panic() {
    // GIF87a/89a magic followed by garbage.
    let bytes: Vec<u8> = b"GIF89a\x00\x00garbage past header".to_vec();
    let _ = DecodeRequest::new(&bytes).decode_full_frame();
}
