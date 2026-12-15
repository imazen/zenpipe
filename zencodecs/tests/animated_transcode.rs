//! Default animation fidelity and explicit refusal through the public API.
#![cfg(all(feature = "gif-zenquant", feature = "png", feature = "webp"))]

use zencodec::time::FrameDuration;
use zencodecs::{
    AllowedFormats, AnimationRefusal, CodecError, DecodeRequest, EncodeRequest, FormatDecision,
    ImageFormat, Limits, SharedPulse, TranscodeOptions, TranscodeOutput, transcode,
};
use zenpixels::{PixelView, formats::RGBA8_SRGB};

const W: u32 = 18;
const H: u32 = 16;
const FORMATS: &[(ImageFormat, &str)] = &[
    (ImageFormat::Gif, "gif"),
    (ImageFormat::WebP, "webp"),
    (ImageFormat::Png, "png"),
    #[cfg(all(feature = "avif-encode", feature = "avif-decode"))]
    (ImageFormat::Avif, "avif"),
    #[cfg(all(feature = "jxl-encode", feature = "jxl-decode"))]
    (ImageFormat::Jxl, "jxl"),
];
const DURATIONS: [u32; 3] = [40, 70, 130];

fn duration(ms: u32) -> FrameDuration {
    FrameDuration::from_millis(ms)
}

fn animated(format: ImageFormat, times: &[FrameDuration], plays: u32) -> Vec<u8> {
    let mut encoder = EncodeRequest::new(format)
        .with_lossless(true)
        .with_loop_count(Some(plays))
        .animation_frame_encoder(W, H)
        .unwrap();
    for (i, &time) in times.iter().enumerate() {
        let mut bytes = vec![0; (W * H * 4) as usize];
        for y in 2..8 {
            for x in (2 + 2 * i)..(8 + 2 * i) {
                let n = (y * W as usize + x) * 4;
                bytes[n + i % 3] = 255;
                bytes[n + 3] = 255;
            }
        }
        let pixels = PixelView::new(&bytes, W, H, W as usize * 4, &RGBA8_SRGB).unwrap();
        encoder.push_frame_exact(pixels, time, None).unwrap();
    }
    encoder.finish(None).unwrap().into_vec()
}

fn partial_apng() -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, W, H);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_animated(3, 3).unwrap();
    let mut writer = encoder.write_header().unwrap();
    let mut full = [0, 0, 0, 0].repeat((W * H) as usize);
    full[(W as usize + 1) * 4..(W as usize + 2) * 4].copy_from_slice(&[255, 0, 0, 255]);
    writer.set_frame_delay(4, 100).unwrap();
    writer.write_image_data(&full).unwrap();

    writer.set_frame_dimension(2, 2).unwrap();
    writer.set_frame_position(4, 4).unwrap();
    writer.set_frame_delay(7, 100).unwrap();
    writer.set_blend_op(png::BlendOp::Over).unwrap();
    writer.set_dispose_op(png::DisposeOp::Previous).unwrap();
    writer
        .write_image_data(&[0, 0, 255, 255].repeat(4))
        .unwrap();

    writer.set_frame_position(6, 6).unwrap();
    writer.set_frame_delay(13, 100).unwrap();
    writer.set_blend_op(png::BlendOp::Source).unwrap();
    writer.set_dispose_op(png::DisposeOp::Background).unwrap();
    writer
        .write_image_data(&[0, 255, 0, 255].repeat(4))
        .unwrap();
    writer.finish().unwrap();
    bytes
}

fn convert(
    source: &[u8],
    target: ImageFormat,
    opts: &TranscodeOptions,
) -> zencodecs::Result<TranscodeOutput> {
    transcode(
        source,
        &FormatDecision::for_format(target),
        opts,
        &AllowedFormats::all(),
    )
}

#[derive(Debug, PartialEq, Eq)]
struct Displayed {
    plays: Option<u32>,
    timings: Vec<FrameDuration>,
    frames: Vec<Vec<u8>>,
}

fn read(data: &[u8]) -> Displayed {
    let mut decoder = DecodeRequest::new(data).animation_frame_decoder().unwrap();
    assert_eq!((decoder.info().width, decoder.info().height), (W, H));
    let mut frames = Vec::new();
    let mut timings = Vec::new();
    while let Some(frame) = decoder.render_next_frame(None).unwrap() {
        let pixels = frame.pixels();
        let mut buffer = Vec::new();
        let channels = pixels.format().layout().bytes_per_pixel();
        for y in 0..H {
            for p in pixels.row(y).chunks_exact(channels) {
                buffer.extend_from_slice(&[p[0], p[1], p[2], p.get(3).copied().unwrap_or(255)]);
            }
        }
        frames.push(buffer);
        timings.push(frame.duration());
    }
    let info = zencodecs::from_bytes(data).unwrap();
    let plays = info
        .source_encoding_details()
        .and_then(|d| d.codec_details::<zengif::detect::GifProbe>())
        .and_then(|p| p.repeat)
        .map(|n| if n == 0 { 0 } else { u32::from(n) + 1 })
        .or_else(|| decoder.loop_count());
    Displayed {
        plays,
        timings,
        frames,
    }
}

#[test]
fn lossless_matrix() {
    // ANIMATION_ORACLE_DIR collects exactly the inputs and outputs from this
    // matrix for independent readback. The matrix always runs.
    let oracle = std::env::var_os("ANIMATION_ORACLE_DIR").map(std::path::PathBuf::from);
    for (source, src_ext) in FORMATS.iter().copied() {
        let source_data = if source == ImageFormat::Png {
            partial_apng()
        } else {
            animated(source, &DURATIONS.map(duration), 3)
        };
        let expected = read(&source_data);
        assert_eq!(expected.plays, Some(3));
        assert_eq!(expected.timings, DURATIONS.map(duration));
        assert_eq!(expected.frames.len(), 3);
        if source == ImageFormat::Png {
            let inside_previous_rect = ((4 * W + 4) * 4) as usize;
            assert_eq!(
                &expected.frames[1][inside_previous_rect..][..4],
                &[0, 0, 255, 255]
            );
            assert_eq!(
                &expected.frames[2][inside_previous_rect..][..4],
                &[0, 0, 0, 0]
            );
        }
        if let Some(dir) = &oracle {
            std::fs::write(dir.join(format!("source.{src_ext}")), &source_data).unwrap();
        }
        for (target, dst_ext) in FORMATS.iter().copied() {
            let out = convert(&source_data, target, &TranscodeOptions::default())
                .unwrap_or_else(|e| panic!("{source:?} -> {target:?}: {e:?}"));
            assert!(out.source_sequence.is_animation());
            assert_eq!(read(&out.data), expected, "{source:?} -> {target:?}");
            if let Some(dir) = &oracle {
                std::fs::write(dir.join(format!("{src_ext}-to.{dst_ext}")), out.data).unwrap();
            }
        }
    }
}

#[test]
fn one_frame_stays_an_animation() {
    // The APNG and looping GIF containers describe a one-frame animation.
    for source in [ImageFormat::Png, ImageFormat::Gif] {
        let source_data = animated(source, &[duration(70)], 3);
        for (target, _) in FORMATS.iter().copied() {
            let output = convert(&source_data, target, &TranscodeOptions::default())
                .unwrap_or_else(|e| panic!("{source:?} -> {target:?}: {e:?}"));
            assert!(output.source_sequence.is_animation());
            assert_eq!(read(&output.data), read(&source_data));
            if target == ImageFormat::WebP {
                assert!(zencodecs::from_bytes(&output.data).unwrap().is_animation());
                let again =
                    convert(&output.data, ImageFormat::Png, &TranscodeOptions::default()).unwrap();
                assert_eq!(read(&again.data), read(&source_data));
            }
        }
    }
}

#[test]
fn exact_rational_timing_and_typed_refusals() {
    let time = FrameDuration::new(1, 3).unwrap();
    let source = animated(ImageFormat::Png, &[duration(40), time], 0);
    let converted = convert(&source, ImageFormat::Png, &TranscodeOptions::default()).unwrap();
    assert_eq!(read(&converted.data), read(&source));
    for target in [ImageFormat::Gif, ImageFormat::WebP] {
        let error = convert(&source, target, &TranscodeOptions::default()).unwrap_err();
        assert!(
            matches!(
                error.error(),
                CodecError::AnimationRefused {
                    reason: AnimationRefusal::Timing { frame: 1, duration },
                    ..
                } if *duration == time
            ),
            "{error:?}"
        );
    }
    let error = convert(&source, ImageFormat::Jpeg, &TranscodeOptions::default()).unwrap_err();
    assert!(matches!(
        error.error(),
        CodecError::AnimationRefused {
            reason: AnimationRefusal::Route { .. },
            ..
        }
    ));
}

#[test]
fn gif_refuses_palette_and_partial_alpha() {
    for overflow in [false, true] {
        let bytes: Vec<u8> = (0..W * H)
            .flat_map(|n| [n as u8, (n >> 8) as u8, 0, if overflow { 255 } else { 128 }])
            .collect();
        let mut encoder = EncodeRequest::new(ImageFormat::Png)
            .animation_frame_encoder(W, H)
            .unwrap();
        let pixels = PixelView::new(&bytes, W, H, W as usize * 4, &RGBA8_SRGB).unwrap();
        encoder
            .push_frame_exact(pixels, duration(40), None)
            .unwrap();
        let source = encoder.finish(None).unwrap().into_vec();
        let error = convert(&source, ImageFormat::Gif, &TranscodeOptions::default()).unwrap_err();
        assert!(
            matches!(
                error.error(),
                CodecError::AnimationRefused {
                    reason: AnimationRefusal::GifPalette { frame: 0 },
                    ..
                }
            ),
            "{error:?}"
        );
    }
}

#[test]
fn limits_and_cancellation_reach_animation_route() {
    let source = partial_apng();
    for limits in [
        Limits::none().with_max_frames(2),
        Limits::none().with_max_total_pixels(u64::from(W * H) * 2),
        Limits::none().with_max_input_bytes(source.len() as u64 - 1),
        Limits::none().with_max_output(30),
    ] {
        let err = convert(
            &source,
            ImageFormat::Png,
            &TranscodeOptions::new().with_limits(limits),
        )
        .unwrap_err();
        assert!(
            matches!(err.error(), CodecError::LimitExceeded(_)),
            "{err:?}"
        );
    }

    use core::sync::atomic::{AtomicBool, Ordering};
    use zencodec::how_far::{Child, Execution, PhaseSpec, PlanError, Pulse, Report};
    struct StopAfterFrame(AtomicBool);
    impl enough::Stop for StopAfterFrame {
        fn check(&self) -> Result<(), enough::StopReason> {
            if self.0.load(Ordering::Relaxed) {
                return Err(enough::StopReason::TimedOut);
            }
            Ok(())
        }
    }
    impl Report for StopAfterFrame {
        fn advance(&self, completed: u64) {
            if completed > 0 {
                self.0.store(true, Ordering::Relaxed);
            }
        }
    }
    impl Pulse for StopAfterFrame {
        fn split(
            &self,
            _execution: Execution,
            _parts: &[PhaseSpec<'_>],
        ) -> Result<Vec<Child<'_>>, PlanError> {
            Err(PlanError::Unsupported)
        }
    }
    let opts = TranscodeOptions::new().with_pulse(SharedPulse::new(StopAfterFrame(false.into())));
    let error = convert(&source, ImageFormat::Png, &opts).unwrap_err();
    assert!(
        matches!(
            error.error(),
            CodecError::Stopped(enough::StopReason::TimedOut)
        ),
        "{error:?}"
    );
}

#[test]
fn lossy_webp_uses_the_requested_quality_with_exact_timing() {
    let mut source = Vec::new();
    let mut fixture = png::Encoder::new(&mut source, W, H);
    fixture.set_color(png::ColorType::Rgba);
    fixture.set_animated(3, 3).unwrap();
    let mut writer = fixture.write_header().unwrap();
    for (i, millis) in DURATIONS.into_iter().enumerate() {
        let bytes: Vec<u8> = (0..W * H)
            .flat_map(|n| {
                let gray = (64 + n % W * 5 + i as u32 * 10) as u8;
                [gray, gray, gray, if n % W < 2 { 0 } else { 255 }]
            })
            .collect();
        writer.set_frame_delay(millis as u16, 1000).unwrap();
        writer.write_image_data(&bytes).unwrap();
    }
    writer.finish().unwrap();
    let mut decision = FormatDecision::for_format_quality(ImageFormat::WebP, 90.0);
    decision.hints.insert("lossless".into(), "false".into());
    let output = transcode(
        &source,
        &decision,
        &TranscodeOptions::default(),
        &AllowedFormats::all(),
    )
    .unwrap();
    let demux = zenwebp::mux::WebPDemuxer::new(&output.data).unwrap();
    assert_eq!(demux.frames().filter(|f| f.is_lossy).count(), 3);

    let expected = read(&source);
    let actual = read(&output.data);
    assert_eq!(actual.plays, expected.plays);
    assert_eq!(actual.timings, expected.timings);
    for (expected, actual) in expected.frames.iter().zip(actual.frames.iter()) {
        let mut error = 0u32;
        let mut samples = 0u32;
        for (expected, actual) in expected
            .as_chunks::<4>()
            .0
            .iter()
            .zip(actual.as_chunks::<4>().0)
        {
            assert_eq!(expected[3], actual[3]);
            if expected[3] != 0 {
                error += expected[..3]
                    .iter()
                    .zip(&actual[..3])
                    .map(|(&a, &b)| u32::from(a.abs_diff(b)))
                    .sum::<u32>();
                samples += 3;
            }
        }
        assert!(error <= samples * 10, "mean RGB error {error}/{samples}");
    }
    if let Some(dir) = std::env::var_os("ANIMATION_ORACLE_DIR") {
        let dir = std::path::PathBuf::from(dir);
        std::fs::write(dir.join("lossy-source.png"), source).unwrap();
        std::fs::write(dir.join("png-lossy.webp"), output.data).unwrap();
    }
}

#[test]
fn gif_over_the_probe_frame_limit_cannot_fall_back_to_still() {
    let mut source = b"GIF89a\x01\x00\x01\x00\x80\x00\x00\x00\x00\x00\xff\xff\xff".to_vec();
    let image = [0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, 0x44, 0x01, 0];
    for _ in 0..10_001 {
        source.extend_from_slice(&image);
    }
    source.push(0x3b);
    let err = convert(&source, ImageFormat::Png, &TranscodeOptions::default()).unwrap_err();
    assert!(
        matches!(err.error(), CodecError::LimitExceeded(_)),
        "{err:?}"
    );
}
