//! Animated AVIF and JXL encode through zencodecs' animation dispatcher and
//! read back as animations with every frame.
#![cfg(any(
    all(feature = "avif-encode", feature = "avif-decode"),
    all(feature = "jxl-encode", feature = "jxl-decode")
))]

use zencodec::ImageSequence;
use zencodecs::{EncodeRequest, ImageFormat};
use zenpixels::{PixelFormat, PixelView};

const W: u32 = 19;
const H: u32 = 23;
const FRAMES: usize = 3;

fn encode_animation(format: ImageFormat) -> Vec<u8> {
    let mut encoder = EncodeRequest::new(format)
        .with_quality(80.0)
        .animation_frame_encoder(W, H)
        .unwrap();
    encoder
        .begin(W, H, PixelFormat::RGBA8_SRGB, Some(FRAMES as u32))
        .unwrap();
    for frame in 0..FRAMES {
        let stride = W as usize * 4;
        let mut data = vec![0u8; stride * H as usize];
        for y in 0..H as usize {
            for x in 0..W as usize {
                let o = y * stride + x * 4;
                data[o..o + 4].copy_from_slice(&[
                    (x * 11 + frame * 61) as u8,
                    (y * 7 + frame * 37) as u8,
                    (x * y + frame * 43) as u8,
                    255,
                ]);
            }
        }
        let pixels = PixelView::new(&data, W, H, stride, &zenpixels::formats::RGBA8_SRGB).unwrap();
        encoder
            .push_frame(pixels, zencodec::time::FrameDuration::from_millis(50), None)
            .unwrap();
    }
    encoder.finish(None).unwrap().data().to_vec()
}

fn assert_animation(format: ImageFormat) {
    let bytes = encode_animation(format);
    let info = zencodecs::from_bytes(&bytes).unwrap();
    assert_eq!(info.format, format);
    assert_eq!((info.width, info.height), (W, H));
    match info.sequence {
        ImageSequence::Animation { frame_count, .. } => {
            if let Some(n) = frame_count {
                assert_eq!(n as usize, FRAMES, "{format:?} lost frames");
            }
        }
        other => panic!("{format:?} encoded as {other:?}, not an animation"),
    }
}

#[cfg(all(feature = "avif-encode", feature = "avif-decode"))]
#[test]
fn animated_avif_round_trips_as_an_animation() {
    assert_animation(ImageFormat::Avif);
}

#[cfg(all(feature = "jxl-encode", feature = "jxl-decode"))]
#[test]
fn animated_jxl_round_trips_as_an_animation() {
    assert_animation(ImageFormat::Jxl);
}
