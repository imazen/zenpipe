//! Effort-aware `TargetFormat::Auto` selection through `Engine::encode_pixels`.
//!
//! The same preference list resolves to a cheap encoder (WebP/JPEG) at `Effort::Fast` and to
//! the caller's high-compression head (AVIF/JXL) at `Effort::Balanced`/`Effort::Thorough`,
//! while explicit `TargetFormat::Exact` targets ignore effort.

#![cfg(all(
    feature = "std",
    feature = "jpeg",
    feature = "png",
    feature = "webp",
    feature = "avif-encode",
    feature = "jxl-encode"
))]

use zencodec::{CodecSet, ImageFormat, Metadata};
use zencodecs::bundles;
use zencodecs::engine::{
    AlphaPolicy, Coding, Effort, Engine, FormatPreferences, OutputIntent, Run, TargetFormat,
};
use zenpixels::{PixelBuf, PixelFormat};

fn engine() -> Engine {
    let set = bundles::register_all_enabled(CodecSet::new()).unwrap();
    Engine::new(set).unwrap()
}

fn gradient(w: u32, h: u32, bpp: usize, alpha: Option<u8>) -> PixelBuf {
    let mut data = vec![0u8; (w as usize) * (h as usize) * bpp];
    for y in 0..h as usize {
        for x in 0..w as usize {
            let i = (y * w as usize + x) * bpp;
            data[i] = (x * 5) as u8;
            data[i + 1] = (y * 7) as u8;
            data[i + 2] = ((x + y) * 3) as u8;
            if bpp == 4 {
                data[i + 3] = alpha.unwrap_or(((x * 9) % 256) as u8);
            }
        }
    }
    let fmt = if bpp == 4 {
        PixelFormat::RGBA8_SRGB
    } else {
        PixelFormat::RGB8_SRGB
    };
    PixelBuf::from_bytes(data, w, h, fmt).unwrap()
}

fn auto(formats: &[ImageFormat], effort: Effort) -> OutputIntent {
    OutputIntent::new(TargetFormat::Auto(
        FormatPreferences::ordered(formats.iter().copied()).unwrap(),
    ))
    .with_effort(effort)
    .with_coding(Coding::CalibratedQuality(80.0))
}

fn encode(engine: &Engine, intent: &OutputIntent, img: &PixelBuf) -> ImageFormat {
    let done = engine
        .encode_pixels(intent, img.as_view(), &Metadata::none(), None, &Run::new())
        .unwrap();
    let fmt = done.output.format().expect("still image format");
    assert_eq!(done.report.output_format, Some(fmt));
    let detected = zencodec::ImageFormatRegistry::common()
        .detect(done.output.as_bytes())
        .expect("encoded bytes carry a known signature");
    assert_eq!(
        detected, fmt,
        "reported format must match the emitted bytes"
    );
    fmt
}

const WEB: [ImageFormat; 5] = [
    ImageFormat::Avif,
    ImageFormat::Jxl,
    ImageFormat::WebP,
    ImageFormat::Jpeg,
    ImageFormat::Png,
];

#[test]
fn fast_effort_emits_webp_and_thorough_emits_avif_for_the_same_list() {
    let e = engine();
    let img = gradient(48, 32, 3, None);
    assert_eq!(
        encode(&e, &auto(&WEB, Effort::Fast), &img),
        ImageFormat::WebP
    );
    assert_eq!(
        encode(&e, &auto(&WEB, Effort::Balanced), &img),
        ImageFormat::Avif
    );
    assert_eq!(
        encode(&e, &auto(&WEB, Effort::Thorough), &img),
        ImageFormat::Avif
    );

    let jxl_first = [ImageFormat::Jxl, ImageFormat::Jpeg];
    assert_eq!(
        encode(&e, &auto(&jxl_first, Effort::Fast), &img),
        ImageFormat::Jpeg
    );
    assert_eq!(
        encode(&e, &auto(&jxl_first, Effort::Thorough), &img),
        ImageFormat::Jxl
    );
}

#[test]
fn fast_effort_with_only_slow_formats_still_encodes() {
    let e = engine();
    let img = gradient(24, 16, 3, None);
    assert_eq!(
        encode(&e, &auto(&[ImageFormat::Avif], Effort::Fast), &img),
        ImageFormat::Avif
    );
}

#[test]
fn exact_target_ignores_effort() {
    let e = engine();
    let img = gradient(24, 16, 3, None);
    for effort in [Effort::Fast, Effort::Balanced, Effort::Thorough] {
        let intent = OutputIntent::format(ImageFormat::Avif)
            .with_effort(effort)
            .with_coding(Coding::CalibratedQuality(80.0));
        assert_eq!(encode(&e, &intent, &img), ImageFormat::Avif, "{effort:?}");
    }
}

#[test]
fn translucent_alpha_skips_jpeg_but_opaque_rgba_may_use_it() {
    let e = engine();
    let list = [ImageFormat::Jpeg, ImageFormat::Png];
    let translucent = gradient(24, 16, 4, None);
    assert_eq!(
        encode(&e, &auto(&list, Effort::Fast), &translucent),
        ImageFormat::Png
    );
    let opaque = gradient(24, 16, 4, Some(255));
    assert_eq!(
        encode(&e, &auto(&list, Effort::Fast), &opaque),
        ImageFormat::Jpeg
    );
    // Flattening onto a matte lifts the alpha requirement entirely.
    let flatten = auto(&list, Effort::Fast).with_alpha(AlphaPolicy::FlattenSrgb([255, 255, 255]));
    assert_eq!(encode(&e, &flatten, &translucent), ImageFormat::Jpeg);
}
