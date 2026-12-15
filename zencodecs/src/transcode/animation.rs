use alloc::boxed::Box;
#[cfg(feature = "webp")]
use alloc::vec::Vec;

use whereat::at;
use zencodec::CodecErrorExt as _;
use zencodec::decode::DynAnimationFrameDecoder;
use zencodec::time::FrameDuration;
use zenpixels::{PixelView, SampleLayout};

use super::{FormatDecision, TranscodeColor, TranscodeOptions, TranscodeOutput, encode_request};
use crate::error::Result;
use crate::estimate::{ComputeEnvironment, ImageCharacteristics, ResourceEstimate};
use crate::{AllowedFormats, CodecError, DecodeRequest, ImageFormat, ImageInfo, Limits};

/// A fidelity requirement that prevented the animated transcode from completing.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum AnimationRefusal {
    /// The selected source or target has no qualified animated transcode route.
    #[error("exact animation transcode from {source_format:?} is unavailable")]
    Route { source_format: ImageFormat },
    /// The target cannot retain the source's play count.
    #[error("cannot retain the source play count {plays:?}")]
    LoopCount { plays: Option<u32> },
    /// The target cannot encode a displayed frame's exact duration.
    #[error("cannot retain duration {duration:?} of displayed frame {frame}")]
    Timing { frame: u32, duration: FrameDuration },
    /// The GIF palette or binary alpha cannot represent the displayed frame.
    #[error("displayed frame {frame} exceeds GIF palette or binary alpha capacity")]
    GifPalette { frame: u32 },
    /// The requested color signaling cannot be retained by this route.
    #[error("cannot retain the requested color description")]
    Color,
    /// The route cannot apply the requested color conversion or orientation.
    #[error("color conversion and non-identity orientation are unavailable for animated transcode")]
    PixelTransform,
    /// A frame's dimensions or decoded samples differ after encoding.
    #[error("target changes the canvas, alpha or exact samples of displayed frame {frame}")]
    Pixels { frame: u32 },
    /// The output cannot retain the animation container and displayed frame count.
    #[error("target changes the animation container or displayed frame count")]
    Sequence,
}

fn refuse(format: ImageFormat, reason: AnimationRefusal) -> whereat::At<CodecError> {
    at!(CodecError::AnimationRefused { format, reason })
}

pub(super) fn classify_gif(
    _data: &[u8],
    mut info: ImageInfo,
    _opts: &TranscodeOptions,
) -> Result<ImageInfo> {
    #[cfg(feature = "gif")]
    if info.format == ImageFormat::Gif
        && info.source_encoding_details().is_none()
        && _opts.animation != super::AnimationPolicy::FirstFrame
    {
        // The native header probe can return still metadata after dropping a
        // structural error, including a frame-count limit. Recover the cause.
        let cap = _opts
            .limits
            .unwrap_or_else(crate::limits::server_limits)
            .max_frames;
        let native = zengif::Limits::none().max_frame_count(cap.map_or(u64::MAX, u64::from));
        let control = _opts.pulse.clone().unwrap_or_default();
        let stop = control.as_pulse();
        let probe = zengif::detect::probe_with_limits(_data, &native, stop).map_err(|e| {
            use zengif::detect::ProbeError;
            match e {
                ProbeError::TooManyFrames { .. } => {
                    at!(CodecError::LimitExceeded(alloc::format!("{e}")))
                }
                ProbeError::Cancelled => at!(CodecError::Stopped(
                    stop.check().err().unwrap_or(enough::StopReason::Cancelled),
                )),
                _ => at!(CodecError::from_codec(ImageFormat::Gif, e)),
            }
        })?;
        info = info.with_source_encoding_details(probe);
    }
    if let Some(sequence) = gif_sequence(&info) {
        info.sequence = sequence;
    }
    Ok(info)
}

fn gif_sequence(_info: &ImageInfo) -> Option<zencodec::ImageSequence> {
    // One image descriptor can still carry an explicit repeat extension.
    #[cfg(feature = "gif")]
    if let Some(probe) = _info
        .source_encoding_details()
        .and_then(|d| d.codec_details::<zengif::detect::GifProbe>())
        && (probe.is_animated || probe.frame_count == 1 && probe.repeat.is_some())
    {
        return Some(zencodec::ImageSequence::Animation {
            frame_count: Some(probe.frame_count),
            loop_count: Some(match probe.repeat {
                Some(0) => 0,
                Some(repeat) => u32::from(repeat) + 1,
                None => 1,
            }),
            random_access: false,
        });
    }
    None
}

fn loop_count(info: &ImageInfo) -> Option<u32> {
    match info.sequence {
        zencodec::ImageSequence::Animation { loop_count, .. } => loop_count,
        _ => None,
    }
}

fn animation_metadata(info: &ImageInfo) -> zencodec::Metadata {
    let mut metadata = info.metadata();
    // A JXL structured color encoding can be exposed as CICP plus an ICC
    // synthesized by the decoder. Preserve the structured description.
    if info.format == ImageFormat::Jxl
        && info.source_color.color_authority == zencodec::decode::ColorAuthority::Cicp
        && metadata.cicp.is_some()
    {
        metadata.icc_profile = None;
    }
    // AVIF decoding has already upsampled and expanded the coded YUV
    // samples to full-range RGB. Carry the primaries and transfer function.
    if info.format == ImageFormat::Avif
        && let Some(cicp) = metadata.cicp
    {
        metadata.cicp = Some(zencodec::Cicp::new(
            cicp.color_primaries,
            cicp.transfer_characteristics,
            0,
            true,
        ));
    }
    metadata
}

fn supports(format: ImageFormat) -> bool {
    matches!(
        format,
        ImageFormat::Gif
            | ImageFormat::WebP
            | ImageFormat::Png
            | ImageFormat::Avif
            | ImageFormat::Jxl
    )
}

/// Estimate animated transcode work using a known displayed frame count.
///
/// Uses the per-frame codec time models for one encode, two source decode
/// passes, and one output decode. Times stay
/// unknown when a required model is missing. The memory estimate includes
/// the retained input copy, active canvases, and decoded frames retained by
/// the native AVIF and JPEG XL encoders. Compressed output and codec working
/// sets are content-dependent, so no upper bound is reported. `image` describes one composited frame and the sequence length.
pub fn estimate_animation_transcode(
    source: ImageFormat,
    decision: &FormatDecision,
    input_bytes: u64,
    image: &ImageCharacteristics,
    compute: &ComputeEnvironment,
) -> Result<ResourceEstimate> {
    let frame = image.clone().with_frame_count(1);
    let decode_source = crate::estimate::estimate_decode(source, &frame, compute);
    let decode_output = crate::estimate::estimate_decode(decision.format, &frame, compute);
    let encode = crate::estimate::estimate_encode(
        decision.format,
        &decision.quality,
        None,
        &frame,
        compute,
    )?;
    let frames = u64::from(image.frame_count());
    let live_frames = if matches!(decision.format, ImageFormat::Avif | ImageFormat::Jxl) {
        frames.saturating_add(1)
    } else {
        2
    };
    let canvases = frame
        .pixels()
        .saturating_mul(frame.pixel_format().layout().bytes_per_pixel() as u64)
        .saturating_mul(live_frames);
    let mut estimate = ResourceEstimate::unknown()
        .with_peak_memory_bytes_est(input_bytes.saturating_add(canvases));
    let total = |a: Option<u64>, b: Option<u64>, c: Option<u64>| {
        Some(
            a?.saturating_mul(2)
                .saturating_add(b?)
                .saturating_add(c?)
                .saturating_mul(frames),
        )
    };
    if let Some(ms) = total(
        decode_source.cpu_ms(),
        decode_output.cpu_ms(),
        encode.cpu_ms(),
    ) {
        estimate = estimate.with_cpu_ms(ms);
    }
    if let Some(ms) = total(
        decode_source.wall_ms(),
        decode_output.wall_ms(),
        encode.wall_ms(),
    ) {
        estimate = estimate.with_wall_ms(ms);
    }
    Ok(estimate)
}

fn limit<T>(value: core::result::Result<T, zencodec::LimitExceeded>) -> Result<T> {
    value.map_err(|e| at!(CodecError::LimitExceeded(alloc::format!("{e}"))))
}

fn check_frames(count: u32, canvas_pixels: u64, limits: &Limits) -> Result<()> {
    limit(limits.check_frames(count))?;
    limit(limits.check_total_pixels(canvas_pixels.saturating_mul(u64::from(count))))
}

fn next_frame(count: u32, canvas_pixels: u64, limits: &Limits) -> Result<u32> {
    let next = count.checked_add(1).ok_or_else(|| {
        at!(CodecError::LimitExceeded(
            "too many animation frames".into()
        ))
    })?;
    check_frames(next, canvas_pixels, limits)?;
    Ok(next)
}

fn check_stop(pulse: Option<&dyn zencodec::Pulse>) -> Result<()> {
    if let Some(pulse) = pulse {
        pulse.check().map_err(|e| at!(CodecError::Stopped(e)))?;
    }
    Ok(())
}

pub(super) fn transcode<'a>(
    input: &[u8],
    build_decode: impl Fn() -> DecodeRequest<'a>,
    info: ImageInfo,
    decision: &FormatDecision,
    opts: &TranscodeOptions,
    registry: &AllowedFormats,
) -> Result<TranscodeOutput> {
    use AnimationRefusal as Refusal;
    let format = decision.format;
    if !supports(info.format)
        || !supports(format)
        || !crate::dyn_dispatch::animation_encode_compiled(format)
        || !AllowedFormats::all().can_decode(format)
    {
        return Err(refuse(
            format,
            Refusal::Route {
                source_format: info.format,
            },
        ));
    }
    if !registry.can_encode(format) {
        return Err(at!(CodecError::DisabledFormat(format)));
    }

    let limits = opts.limits.unwrap_or_else(crate::limits::server_limits);
    limit(limits.check_input_size(input.len() as u64))?;
    let (width, height) = (info.width, info.height);
    limit(limits.check_dimensions(width, height))?;
    let canvas_pixels = u64::from(width) * u64::from(height);
    if let Some(count) = info.sequence.count() {
        check_frames(count, canvas_pixels, &limits)?;
    }
    let pulse = opts.pulse.as_ref().map(|pulse| pulse.as_pulse());
    check_stop(pulse)?;

    let mut metadata = opts
        .metadata
        .clone()
        .unwrap_or_else(|| animation_metadata(&info));
    if opts.color != TranscodeColor::Preserve
        || info.orientation != zencodec::Orientation::Identity
        || metadata.orientation != zencodec::Orientation::Identity
    {
        return Err(refuse(format, Refusal::PixelTransform));
    }
    metadata.cicp = metadata.cicp.or_else(|| animation_metadata(&info).cicp);
    #[cfg(feature = "cms")]
    if format == ImageFormat::WebP
        && metadata.icc_profile.is_none()
        && let Some(cicp) = metadata.cicp.filter(|c| *c != zencodec::Cicp::SRGB)
    {
        metadata.icc_profile = crate::cms::synthesize_icc_from_cicp(cicp).map(Into::into);
    }
    let incompatible_cicp =
        metadata.icc_profile.is_none() && metadata.cicp.is_some_and(|c| c != zencodec::Cicp::SRGB);
    if format == ImageFormat::Gif && (metadata.icc_profile.is_some() || incompatible_cicp)
        || format == ImageFormat::WebP && incompatible_cicp
    {
        return Err(refuse(format, Refusal::Color));
    }
    let expected_color = zenmeta::metadata::filter(&metadata, &opts.metadata_policy);
    let cicp = if expected_color.icc_profile.is_none() {
        expected_color.cicp
    } else {
        None
    };
    let lossless = format != ImageFormat::WebP || super::lossless_hint(decision) != Some(false);
    let mut decoder = build_decode()
        .with_limits(limits)
        .animation_frame_decoder()?;
    let plays = loop_count(&info).or_else(|| decoder.loop_count());
    let mut declared = info.sequence.count().or_else(|| decoder.frame_count());
    if format == ImageFormat::Png && declared.is_none() {
        // APNG writes the count in acTL before any frame bytes. Count without
        // retaining frames so the native encoder can use its streaming route.
        let mut count = 0u32;
        while decoder
            .render_next_frame(pulse)
            .map_err(|e| native(info.format, e))?
            .is_some()
        {
            count = next_frame(count, canvas_pixels, &limits)?;
            check_stop(pulse)?;
        }
        declared = Some(count);
        drop(decoder);
        decoder = build_decode()
            .with_limits(limits)
            .animation_frame_decoder()?;
    }
    let max_plays = match format {
        ImageFormat::WebP => u32::from(u16::MAX),
        ImageFormat::Gif => u32::from(u16::MAX) + 1,
        _ => u32::MAX,
    };
    if plays.is_none_or(|plays| plays > max_plays) {
        return Err(refuse(format, Refusal::LoopCount { plays }));
    }
    let request = encode_request(decision, opts, registry)
        .with_limits(limits)
        .with_lossless(lossless)
        .with_metadata(metadata)
        .with_cicp(cicp)
        .with_loop_count(plays);
    #[cfg(feature = "gif")]
    let config = crate::config::CodecConfig::default().with_gif_encoder(
        zengif::GifEncoderConfig::new()
            .with_dithering(0.0)
            .with_max_buffer_frames(1)
            .inner()
            .clone(),
    );
    #[cfg(feature = "gif")]
    let request = if format == ImageFormat::Gif {
        request.with_codec_config(&config)
    } else {
        request
    };
    #[cfg(feature = "webp")]
    let webp = crate::config::CodecConfig::default()
        .with_webp_lossless(zenwebp::LosslessConfig::new().with_exact(true));
    #[cfg(feature = "webp")]
    let request = if format == ImageFormat::WebP && lossless {
        request.with_codec_config(&webp)
    } else {
        request
    };
    let request = if format == ImageFormat::Png {
        request.with_prefer_streaming(true).with_effort(2)
    } else {
        request
    };
    let mut encoder = request.animation_frame_encoder(width, height)?;
    let mut count = 0u32;
    #[cfg(feature = "webp")]
    let mut first_duration = FrameDuration::from_millis(0);
    loop {
        check_stop(pulse)?;
        let Some(frame) = decoder
            .render_next_frame(pulse)
            .map_err(|e| native(info.format, e))?
        else {
            break;
        };
        check_stop(pulse)?;
        let pixels = frame.pixels();
        if (pixels.width(), pixels.height()) != (width, height) {
            return Err(refuse(format, Refusal::Pixels { frame: count }));
        }
        if count == 0 && format == ImageFormat::Png {
            encoder
                .begin(width, height, pixels.format().clone(), declared)
                .map_err(|e| native(format, e))?;
        }
        let frame_index = count;
        count = next_frame(count, canvas_pixels, &limits)?;
        let duration = frame.duration();
        #[cfg(feature = "webp")]
        if frame_index == 0 {
            first_duration = duration;
        }
        if format == ImageFormat::Gif {
            check_gif_palette(pixels, frame_index, pulse)?;
        }
        encoder
            .push_frame_exact(pixels.reborrow(), duration, pulse)
            .map_err(|e| {
                if e.as_ref().unsupported_operation()
                    == Some(&zencodec::UnsupportedOperation::AnimationTiming)
                {
                    refuse(
                        format,
                        Refusal::Timing {
                            frame: frame_index,
                            duration,
                        },
                    )
                } else {
                    native(format, e)
                }
            })?;
    }
    if count == 0 || declared.is_some_and(|n| n != count) {
        return Err(refuse(format, Refusal::Sequence));
    }
    drop(decoder);
    check_stop(pulse)?;
    let data = encoder
        .finish(pulse)
        .map_err(|e| native(format, e))?
        .into_vec();
    #[cfg(feature = "webp")]
    let data = if format == ImageFormat::WebP && count == 1 {
        retain_webp_animation(data, first_duration, plays.unwrap_or(0))?
    } else {
        data
    };
    limit(limits.check_output_size(data.len() as u64))?;
    check_stop(pulse)?;
    let output_info = classify_gif(
        &data,
        crate::from_bytes_with_registry(&data, &AllowedFormats::all())?,
        opts,
    )?;
    if !output_info.sequence.is_animation()
        || output_info.sequence.count().is_some_and(|n| n != count)
        || (output_info.width, output_info.height) != (width, height)
    {
        return Err(refuse(format, Refusal::Sequence));
    }
    let output_color = animation_metadata(&output_info);
    if output_color.icc_profile != expected_color.icc_profile
        || expected_color.icc_profile.is_none()
            && expected_color.cicp.is_some()
            && output_color.cicp != expected_color.cicp
        || expected_color.content_light_level.is_some()
            && output_color.content_light_level != expected_color.content_light_level
        || expected_color.mastering_display.is_some()
            && output_color.mastering_display != expected_color.mastering_display
    {
        return Err(refuse(format, Refusal::Color));
    }

    // Encoders can change samples even on exact timing calls (e.g. GIF
    // palette selection and WebP transparent RGB cleanup). Compare displayed
    // frames directly with bounded scratch instead of retaining frame copies.
    limit(
        limits.check_memory(
            (input.len() as u64).saturating_add((data.len() as u64).saturating_mul(2)),
        ),
    )?;
    let mut original = build_decode()
        .with_limits(limits)
        .animation_frame_decoder()?;
    let mut output_request =
        DecodeRequest::new(&data).with_limits(limits.with_max_input_bytes(data.len() as u64));
    if let Some(pulse) = &opts.pulse {
        output_request = output_request.with_pulse(pulse.clone());
    }
    let mut encoded = output_request.animation_frame_decoder()?;
    verify_frames(
        original.as_mut(),
        encoded.as_mut(),
        info.format,
        format,
        count,
        pulse,
        lossless,
    )?;
    if loop_count(&output_info).or_else(|| encoded.loop_count()) != plays {
        return Err(refuse(format, Refusal::LoopCount { plays }));
    }
    let mut source_sequence = info.sequence;
    if let zencodec::ImageSequence::Animation {
        frame_count,
        loop_count,
        ..
    } = &mut source_sequence
    {
        *frame_count = Some(count);
        *loop_count = plays;
    }
    Ok(TranscodeOutput {
        data,
        format,
        mime_type: format.mime_type(),
        source_sequence,
    })
}

fn native(
    format: ImageFormat,
    error: Box<dyn core::error::Error + Send + Sync>,
) -> whereat::At<CodecError> {
    if let Some(limit) = error.as_ref().limit_exceeded() {
        return at!(CodecError::LimitExceeded(alloc::format!("{limit}")));
    }
    at!(CodecError::from_codec_boxed(format, error))
}

fn check_gif_palette(
    pixels: &PixelView<'_>,
    frame: u32,
    pulse: Option<&dyn zencodec::Pulse>,
) -> Result<()> {
    let invalid = || refuse(ImageFormat::Gif, AnimationRefusal::GifPalette { frame });
    let bytes_per_pixel = match pixels.format().layout() {
        SampleLayout::RGB8 => 3,
        SampleLayout::RGBA8 => 4,
        _ => return Err(refuse(ImageFormat::Gif, AnimationRefusal::Pixels { frame })),
    };
    let mut colors = alloc::collections::BTreeSet::new();
    for y in 0..pixels.height() {
        check_stop(pulse)?;
        for pixel in pixels.row(y).chunks_exact(bytes_per_pixel) {
            let alpha = pixel.get(3).copied().unwrap_or(255);
            if !matches!(alpha, 0 | 255) {
                return Err(invalid());
            }
            colors.insert([pixel[0], pixel[1], pixel[2], alpha]);
            if colors.len() > 256 {
                return Err(invalid());
            }
        }
    }
    Ok(())
}

fn verify_frames(
    original: &mut dyn DynAnimationFrameDecoder,
    encoded: &mut dyn DynAnimationFrameDecoder,
    source: ImageFormat,
    target: ImageFormat,
    count: u32,
    pulse: Option<&dyn zencodec::Pulse>,
    lossless: bool,
) -> Result<()> {
    for frame in 0..count {
        check_stop(pulse)?;
        let src = original
            .render_next_frame(pulse)
            .map_err(|e| native(source, e))?;
        let dst = encoded
            .render_next_frame(pulse)
            .map_err(|e| native(target, e))?;
        let (Some(src), Some(dst)) = (src, dst) else {
            return Err(refuse(target, AnimationRefusal::Sequence));
        };
        if src.duration() != dst.duration() {
            return Err(refuse(
                target,
                AnimationRefusal::Timing {
                    frame,
                    duration: src.duration(),
                },
            ));
        }
        let (a, b) = (src.pixels(), dst.pixels());
        if (a.width(), a.height()) != (b.width(), b.height()) {
            return Err(refuse(target, AnimationRefusal::Pixels { frame }));
        }
        for y in 0..a.height() {
            check_stop(pulse)?;
            if !same_row(a, b, y, lossless) {
                return Err(refuse(target, AnimationRefusal::Pixels { frame }));
            }
        }
    }
    check_stop(pulse)?;
    if encoded
        .render_next_frame(pulse)
        .map_err(|e| native(target, e))?
        .is_some()
    {
        return Err(refuse(target, AnimationRefusal::Sequence));
    }
    check_stop(pulse)
}

fn same_row(a: &PixelView<'_>, b: &PixelView<'_>, y: u32, lossless: bool) -> bool {
    let (al, bl) = (a.format().layout(), b.format().layout());
    if lossless && al == bl {
        return a.row(y) == b.row(y);
    }
    let size = |layout| match layout {
        SampleLayout::RGB8 => Some(3),
        SampleLayout::RGBA8 => Some(4),
        _ => None,
    };
    let (Some(an), Some(bn)) = (size(al), size(bl)) else {
        return false;
    };
    a.row(y)
        .chunks_exact(an)
        .zip(b.row(y).chunks_exact(bn))
        .all(|(a, b)| {
            a.get(3).copied().unwrap_or(255) == b.get(3).copied().unwrap_or(255)
                && (!lossless || a[..3] == b[..3])
        })
}

#[cfg(feature = "webp")]
fn retain_webp_animation(data: Vec<u8>, duration: FrameDuration, plays: u32) -> Result<Vec<u8>> {
    use zenwebp::mux::{BlendMethod, DisposeMethod, MuxFrame, WebPDemuxer, WebPMux};
    let codec_error = |e| at!(CodecError::from_codec(ImageFormat::WebP, e));
    let demux = WebPDemuxer::new(&data).map_err(codec_error)?;
    if demux.is_animated() {
        return Ok(data);
    }
    let frame = demux
        .frame(1)
        .ok_or_else(|| refuse(ImageFormat::WebP, AnimationRefusal::Sequence))?;
    let duration_ms = duration
        .ticks_at(1000)
        .ok()
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| {
            refuse(
                ImageFormat::WebP,
                AnimationRefusal::Timing { frame: 0, duration },
            )
        })?;
    let mut mux = WebPMux::from_data(&data).map_err(codec_error)?;
    mux.set_animation([0; 4], zenwebp::decoder::LoopCount::from(plays as u16));
    mux.push_frame(MuxFrame {
        x_offset: 0,
        y_offset: 0,
        width: frame.width,
        height: frame.height,
        duration_ms,
        dispose: DisposeMethod::None,
        blend: BlendMethod::Overwrite,
        bitstream: frame.bitstream.to_vec(),
        alpha_data: frame.alpha_data.map(|d| d.to_vec()),
        is_lossless: !frame.is_lossy,
    })
    .map_err(codec_error)?;
    mux.assemble().map_err(codec_error)
}
