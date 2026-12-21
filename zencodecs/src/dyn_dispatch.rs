//! Dynamic codec dispatch for streaming, animation, and push-based decode/encode.
//!
//! # Lifetime design
//!
//! `DynAnimationFrameDecoder` is `'static` — no lifetime parameter — so it works
//! through the dyn dispatch layer with `Cow::Owned` data.
//!
//! `DynStreamingDecoder + 'a` carries a lifetime tied to the decode job, which
//! borrows the config. For pull-based streaming, we use a wrapper around
//! `DynAnimationFrameDecoder`. For true zero-copy streaming, callers should use
//! `push_decode()` which runs to completion with borrowed data.

use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::vec::Vec;
use enough::Stop as _;

use crate::codec_id::CodecId;
use crate::config::CodecConfig;
use crate::error::Result;
use crate::limits::to_resource_limits;
use crate::macros::dispatch_format;
use crate::trace::{SelectionStep, SelectionTrace};
use crate::{CodecError, ImageFormat, Limits, SharedPulse};
use whereat::at;
use zencodec::decode::{DecodeJob as _, DecoderConfig as _, DynDecoderConfig, OutputInfo};

/// Wrap a BoxedError from a codec into a CodecError.
fn wrap_boxed(format: ImageFormat, e: zencodec::decode::BoxedError) -> whereat::At<CodecError> {
    at!(CodecError::from_codec_boxed(format, e))
}

#[cfg(any(
    feature = "gif",
    feature = "webp",
    feature = "png",
    feature = "avif-encode",
    feature = "jxl-encode"
))]
fn wrap_enc_boxed(format: ImageFormat, e: zencodec::encode::BoxedError) -> whereat::At<CodecError> {
    at!(CodecError::from_codec_boxed(format, e))
}

// ═══════════════════════════════════════════════════════════════════════════
// Decode parameters
// ═══════════════════════════════════════════════════════════════════════════

/// Parameters for creating a decoder.
pub(crate) struct DecodeParams<'a> {
    pub data: &'a [u8],
    pub codec_config: Option<&'a CodecConfig>,
    pub limits: Option<&'a Limits>,
    pub pulse: SharedPulse,
    pub preferred: &'a [zenpixels::PixelFormat],
    pub decode_policy: Option<zencodec::decode::DecodePolicy>,
    /// When true, codecs that support gain maps will extract and attach
    /// gain map data to the `DecodeOutput` extras.
    pub extract_gain_map: bool,
    /// Orientation handling hint forwarded to codec decode jobs.
    pub orientation: zencodec::OrientationHint,
    /// Gain map rendering mode forwarded to codec decode jobs.
    pub gain_map_render: zencodec::decode::GainMapRender,
}

// ═══════════════════════════════════════════════════════════════════════════
// Build a Box<dyn DynDecoderConfig> for a format
// ═══════════════════════════════════════════════════════════════════════════

pub(crate) fn build_dyn_decoder_config(
    format: ImageFormat,
    codec_config: Option<&CodecConfig>,
    _limits: Option<&Limits>,
) -> Result<Box<dyn DynDecoderConfig>> {
    #[cfg(not(any(
        feature = "jpeg",
        feature = "webp",
        feature = "avif-decode",
        feature = "jxl-decode",
        feature = "raw-decode"
    )))]
    let _ = codec_config;
    dispatch_format! {
        format, unsupported = Err(at!(CodecError::UnsupportedFormat(format)));
        Jpeg => "jpeg" => Ok(Box::new(build_jpeg_decoder(codec_config))),
        WebP => "webp" => Ok(Box::new(build_webp_decoder(codec_config, _limits))),
        Gif => "gif" => Ok(Box::new(zengif::GifDecoderConfig::new())),
        Png => "png" => Ok(Box::new(zenpng::PngDecoderConfig::new())),
        Avif => "avif-decode" => Ok(Box::new(build_avif_decoder(codec_config))),
        Jxl => "jxl-decode" => Ok(Box::new(crate::codecs::jxl_dec::build_decoder(codec_config))),
        Heic => "heic-decode" => Ok(Box::new(heic::HeicDecoderConfig::new())),
        Pnm => "bitmaps" => Ok(Box::new(zenbitmaps::PnmDecoderConfig::new())),
        Bmp => "bitmaps-bmp" => Ok(Box::new(zenbitmaps::BmpDecoderConfig::new())),
        Farbfeld => "bitmaps" => Ok(Box::new(zenbitmaps::FarbfeldDecoderConfig::new())),
        Tiff => "tiff" => Ok(Box::new(zentiff::codec::TiffDecoderCodecConfig::new())),
        Qoi => "bitmaps-qoi" => Ok(Box::new(zenbitmaps::QoiDecoderConfig::new())),
        Tga => "bitmaps-tga" => Ok(Box::new(zenbitmaps::TgaDecoderConfig::new())),
        Hdr => "bitmaps-hdr" => Ok(Box::new(zenbitmaps::HdrDecoderConfig::new()));
        // RAW/DNG: built-in Raw and zenraw Custom definitions
        #[cfg(feature = "raw-decode")]
        ImageFormat::Raw => Ok(Box::new(build_raw_decoder(codec_config))),
        #[cfg(feature = "raw-decode")]
        ImageFormat::Custom(def) if def.name == "dng" || def.name == "raw" => {
            Ok(Box::new(build_raw_decoder(codec_config)))
        }
        // JPEG 2000: Custom format from zenjp2
        #[cfg(feature = "jp2-decode")]
        ImageFormat::Jp2 => Ok(Box::new(zenjp2::Jp2DecoderConfig::new())),
        // SVG/SVGZ: Custom format from zensvg
        #[cfg(feature = "svg")]
        ImageFormat::Custom(def) if def.name == "svg" => {
            Ok(Box::new(zensvg::SvgDecoderConfig::new()))
        }
        // PDF: built-in Pdf and zenpdf Custom definition
        #[cfg(feature = "pdf-decode")]
        ImageFormat::Pdf => Ok(Box::new(zenpdf::PdfDecoderConfig::new())),
        #[cfg(feature = "pdf-decode")]
        ImageFormat::Custom(def) if def.name == "pdf" => {
            Ok(Box::new(zenpdf::PdfDecoderConfig::new()))
        }
        _ => Err(at!(CodecError::UnsupportedFormat(format))),
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Push decode — runs to completion, borrows data (concrete types)
// ═══════════════════════════════════════════════════════════════════════════

/// Push-based decode: decoder writes rows into the sink, runs to completion.
///
/// This is the most memory-efficient decode path — zero-copy from input data.
pub(crate) fn dyn_push_decode(
    format: ImageFormat,
    params: &DecodeParams<'_>,
    sink: &mut dyn zencodec::decode::DecodeRowSink,
) -> Result<OutputInfo> {
    if matches!(
        params.gain_map_render,
        zencodec::decode::GainMapRender::ReconstructHdr { .. }
    ) && !matches!(
        format,
        ImageFormat::Jpeg | ImageFormat::Heic | ImageFormat::Avif | ImageFormat::Jxl
    ) {
        return Err(at!(CodecError::UnsupportedOperation {
            format,
            detail: "HDR reconstruction (GainMapRender::ReconstructHdr) is not \
                     supported for this format",
        }));
    }
    // For codecs that return plain errors (zenjpeg, zenbitmaps). Only expanded by
    // the jpeg/bitmaps/raw/svg/pdf arms, so it is unused in feature sets without them.
    #[allow(unused_macros)]
    macro_rules! push_dec {
        ($config:expr) => {{
            let config = $config;
            let mut job = config.job();
            if let Some(lim) = params.limits {
                job = job.with_limits(to_resource_limits(lim));
            }
            job = job.with_pulse(params.pulse.clone());
            job = job.with_orientation(params.orientation);
            job = job.with_gain_map_render(params.gain_map_render);
            if let Some(dp) = params.decode_policy {
                // Refuse a policy the codec cannot enforce instead of ignoring it.
                job.try_set_policy(dp)
                    .map_err(|e| at!(CodecError::from_codec(format, e)))?;
            }
            if params.extract_gain_map {
                job = job.with_extract_gain_map(true);
            }
            job.push_decoder(Cow::Borrowed(params.data), sink, params.preferred)
                .map_err(|e| at!(CodecError::from_codec(format, e)))
        }};
    }
    // For codecs that return At<E> (instrumented crates: zengif, zenpng, zenwebp, etc.).
    #[allow(unused_macros)] // Feature subsets may have no instrumented decoder.
    macro_rules! push_dec_at {
        ($config:expr) => {{
            use whereat::ResultAtExt as _;
            let config = $config;
            let mut job = config.job();
            if let Some(lim) = params.limits {
                job = job.with_limits(to_resource_limits(lim));
            }
            job = job.with_pulse(params.pulse.clone());
            job = job.with_orientation(params.orientation);
            job = job.with_gain_map_render(params.gain_map_render);
            if let Some(dp) = params.decode_policy {
                // Refuse a policy the codec cannot enforce instead of ignoring it.
                job.try_set_policy(dp)
                    .map_err(|e| at!(CodecError::from_codec(format, e)))?;
            }
            if params.extract_gain_map {
                job = job.with_extract_gain_map(true);
            }
            whereat::at_crate!(job.push_decoder(Cow::Borrowed(params.data), sink, params.preferred))
                .map_err_at(|e| CodecError::from_codec(format, e))
        }};
    }

    match format {
        #[cfg(feature = "jpeg")]
        ImageFormat::Jpeg => push_dec!(build_jpeg_decoder(params.codec_config)),
        #[cfg(not(feature = "jpeg"))]
        ImageFormat::Jpeg => Err(at!(CodecError::UnsupportedFormat(format))),

        #[cfg(feature = "webp")]
        ImageFormat::WebP => push_dec_at!(build_webp_decoder(params.codec_config, params.limits)),
        #[cfg(not(feature = "webp"))]
        ImageFormat::WebP => Err(at!(CodecError::UnsupportedFormat(format))),

        #[cfg(feature = "gif")]
        ImageFormat::Gif => push_dec_at!(zengif::GifDecoderConfig::new()),
        #[cfg(not(feature = "gif"))]
        ImageFormat::Gif => Err(at!(CodecError::UnsupportedFormat(format))),

        #[cfg(feature = "png")]
        ImageFormat::Png => push_dec_at!(zenpng::PngDecoderConfig::new()),
        #[cfg(not(feature = "png"))]
        ImageFormat::Png => Err(at!(CodecError::UnsupportedFormat(format))),

        #[cfg(feature = "avif-decode")]
        ImageFormat::Avif => push_dec_at!(build_avif_decoder(params.codec_config)),
        #[cfg(not(feature = "avif-decode"))]
        ImageFormat::Avif => Err(at!(CodecError::UnsupportedFormat(format))),

        #[cfg(feature = "jxl-decode")]
        ImageFormat::Jxl => {
            push_dec_at!(crate::codecs::jxl_dec::build_decoder(params.codec_config))
        }
        #[cfg(not(feature = "jxl-decode"))]
        ImageFormat::Jxl => Err(at!(CodecError::UnsupportedFormat(format))),

        #[cfg(feature = "heic-decode")]
        ImageFormat::Heic => push_dec_at!(heic::HeicDecoderConfig::new()),
        #[cfg(not(feature = "heic-decode"))]
        ImageFormat::Heic => Err(at!(CodecError::UnsupportedFormat(format))),

        #[cfg(feature = "bitmaps")]
        ImageFormat::Pnm => push_dec!(zenbitmaps::PnmDecoderConfig::new()),
        #[cfg(not(feature = "bitmaps"))]
        ImageFormat::Pnm => Err(at!(CodecError::UnsupportedFormat(format))),

        #[cfg(feature = "bitmaps-bmp")]
        ImageFormat::Bmp => push_dec!(zenbitmaps::BmpDecoderConfig::new()),
        #[cfg(not(feature = "bitmaps-bmp"))]
        ImageFormat::Bmp => Err(at!(CodecError::UnsupportedFormat(format))),

        #[cfg(feature = "bitmaps")]
        ImageFormat::Farbfeld => push_dec!(zenbitmaps::FarbfeldDecoderConfig::new()),
        #[cfg(not(feature = "bitmaps"))]
        ImageFormat::Farbfeld => Err(at!(CodecError::UnsupportedFormat(format))),

        #[cfg(feature = "tiff")]
        ImageFormat::Tiff => push_dec_at!(zentiff::codec::TiffDecoderCodecConfig::new()),
        #[cfg(not(feature = "tiff"))]
        ImageFormat::Tiff => Err(at!(CodecError::UnsupportedFormat(format))),

        #[cfg(feature = "bitmaps-qoi")]
        ImageFormat::Qoi => push_dec!(zenbitmaps::QoiDecoderConfig::new()),
        #[cfg(not(feature = "bitmaps-qoi"))]
        ImageFormat::Qoi => Err(at!(CodecError::UnsupportedFormat(format))),

        #[cfg(feature = "bitmaps-tga")]
        ImageFormat::Tga => push_dec!(zenbitmaps::TgaDecoderConfig::new()),
        #[cfg(not(feature = "bitmaps-tga"))]
        ImageFormat::Tga => Err(at!(CodecError::UnsupportedFormat(format))),

        #[cfg(feature = "bitmaps-hdr")]
        ImageFormat::Hdr => push_dec!(zenbitmaps::HdrDecoderConfig::new()),
        #[cfg(not(feature = "bitmaps-hdr"))]
        ImageFormat::Hdr => Err(at!(CodecError::UnsupportedFormat(format))),

        // RAW/DNG: built-in Raw and zenraw Custom definitions
        #[cfg(feature = "raw-decode")]
        ImageFormat::Raw => push_dec!(build_raw_decoder(params.codec_config)),
        #[cfg(feature = "raw-decode")]
        ImageFormat::Custom(def) if def.name == "dng" || def.name == "raw" => {
            push_dec!(build_raw_decoder(params.codec_config))
        }

        // JPEG 2000: Custom format from zenjp2
        #[cfg(feature = "jp2-decode")]
        ImageFormat::Jp2 => {
            push_dec_at!(zenjp2::Jp2DecoderConfig::new())
        }

        // SVG/SVGZ: Custom format from zensvg
        #[cfg(feature = "svg")]
        ImageFormat::Custom(def) if def.name == "svg" => {
            push_dec!(zensvg::SvgDecoderConfig::new())
        }

        // PDF: built-in Pdf and zenpdf Custom definition
        #[cfg(feature = "pdf-decode")]
        ImageFormat::Pdf => push_dec!(zenpdf::PdfDecoderConfig::new()),
        #[cfg(feature = "pdf-decode")]
        ImageFormat::Custom(def) if def.name == "pdf" => {
            push_dec!(zenpdf::PdfDecoderConfig::new())
        }

        _ => Err(at!(CodecError::UnsupportedFormat(format))),
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Full-frame decode — 'static (DynAnimationFrameDecoder has no lifetime param)
// ═══════════════════════════════════════════════════════════════════════════

/// Full-frame decoder for animation. Data is copied to owned ('static).
///
/// `DynAnimationFrameDecoder` is `'static` — no lifetime parameter — so the
/// returned decoder outlives the config and request.
pub(crate) fn dyn_animation_frame_decoder(
    format: ImageFormat,
    params: &DecodeParams<'_>,
) -> Result<Box<dyn zencodec::decode::DynAnimationFrameDecoder>> {
    let config = build_dyn_decoder_config(format, params.codec_config, params.limits)?;
    let mut job = config.dyn_job();
    job.set_pulse(params.pulse.clone());
    job.set_orientation(params.orientation);
    if let Some(lim) = params.limits {
        job.set_limits(to_resource_limits(lim));
    }
    if let Some(dp) = params.decode_policy {
        // Refuse a policy the codec cannot enforce instead of ignoring it.
        job.try_set_policy(dp)
            .map_err(|e| at!(CodecError::from_codec_boxed(format, e)))?;
    }
    if params.extract_gain_map {
        job.set_extract_gain_map(true);
    }
    let data = own_animation_input(format, params, copy_animation_input)?;
    let decoder = job
        .into_animation_frame_decoder(Cow::Owned(data), params.preferred)
        .map_err(|e| wrap_boxed(format, e))?;
    Ok(match params.limits.and_then(|l| l.max_total_pixels) {
        Some(max) => Box::new(TotalPixelGuard {
            inner: decoder,
            max,
            consumed: 0,
        }),
        None => decoder,
    })
}

/// Admit the complete input before the ownership transfer required by the
/// erased animation decoder.
fn own_animation_input(
    format: ImageFormat,
    params: &DecodeParams<'_>,
    copy: impl FnOnce(&[u8], &SharedPulse) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    use zencodec::errors::CategorizedError as _;

    if let Some(limits) = params.limits {
        limits
            .check_input_size(params.data.len() as u64)
            .map_err(|error| {
                at!(CodecError::from_codec(
                    format,
                    zencodec::CodecError::from_parts(None, error.category(), Box::new(error)),
                ))
            })?;
    }
    params
        .pulse
        .check()
        .map_err(|reason| at!(CodecError::Stopped(reason)))?;
    copy(params.data, &params.pulse)
}

fn copy_animation_input(data: &[u8], pulse: &SharedPulse) -> Result<Vec<u8>> {
    let mut owned = Vec::new();
    owned
        .try_reserve_exact(data.len())
        .map_err(|_| at!(CodecError::Oom))?;
    // Check the same pulse while moving large inputs into the reserved buffer.
    for chunk in data.chunks(1024 * 1024) {
        pulse
            .check()
            .map_err(|reason| at!(CodecError::Stopped(reason)))?;
        owned.extend_from_slice(chunk);
    }
    Ok(owned)
}

/// Cumulative `max_total_pixels` enforcement over an animation frame decoder
/// (zenpipe#18).
///
/// Probe-time enforcement (`width × height × frame_count`) only works when
/// the container states its frame count up front; GIF and APNG frame counts
/// are unknown until the stream is walked. This wrapper charges every
/// rendered frame's pixels against the budget as frames are produced, so an
/// animation that keeps yielding frames is cut off codec-independently once
/// the cumulative count crosses `max_total_pixels`. Downcasts (`as_any`)
/// are forwarded to the wrapped codec decoder.
struct TotalPixelGuard {
    inner: Box<dyn zencodec::decode::DynAnimationFrameDecoder>,
    max: u64,
    consumed: u64,
}

impl TotalPixelGuard {
    fn charge_counters(
        consumed: &mut u64,
        max: u64,
        width: u32,
        height: u32,
    ) -> core::result::Result<(), zencodec::decode::BoxedError> {
        *consumed = consumed.saturating_add(width as u64 * height as u64);
        if *consumed > max {
            return Err(Box::new(zencodec::LimitExceeded::TotalPixels {
                actual: *consumed,
                max,
            }));
        }
        Ok(())
    }

    fn charge(
        &mut self,
        width: u32,
        height: u32,
    ) -> core::result::Result<(), zencodec::decode::BoxedError> {
        Self::charge_counters(&mut self.consumed, self.max, width, height)
    }
}

impl zencodec::decode::DynAnimationFrameDecoder for TotalPixelGuard {
    fn as_any(&self) -> &dyn core::any::Any {
        self.inner.as_any()
    }

    fn as_any_mut(&mut self) -> &mut dyn core::any::Any {
        self.inner.as_any_mut()
    }

    fn into_any(self: Box<Self>) -> Box<dyn core::any::Any> {
        self.inner.into_any()
    }

    fn info(&self) -> &zencodec::ImageInfo {
        self.inner.info()
    }

    fn frame_count(&self) -> Option<u32> {
        self.inner.frame_count()
    }

    fn loop_count(&self) -> Option<u32> {
        self.inner.loop_count()
    }

    fn render_next_frame(
        &mut self,
        pulse: Option<&dyn zencodec::Pulse>,
    ) -> core::result::Result<
        Option<zencodec::decode::AnimationFrame<'_>>,
        zencodec::decode::BoxedError,
    > {
        let frame = self.inner.render_next_frame(pulse)?;
        if let Some(f) = &frame {
            let px = f.pixels();
            Self::charge_counters(&mut self.consumed, self.max, px.width(), px.height())?;
        }
        Ok(frame)
    }

    fn render_next_frame_owned(
        &mut self,
        pulse: Option<&dyn zencodec::Pulse>,
    ) -> core::result::Result<
        Option<zencodec::decode::OwnedAnimationFrame>,
        zencodec::decode::BoxedError,
    > {
        let frame = self.inner.render_next_frame_owned(pulse)?;
        if let Some(f) = &frame {
            let px = f.pixels();
            self.charge(px.width(), px.height())?;
        }
        Ok(frame)
    }

    fn render_next_frame_to_sink(
        &mut self,
        pulse: Option<&dyn zencodec::Pulse>,
        sink: &mut dyn zencodec::decode::DecodeRowSink,
    ) -> core::result::Result<Option<OutputInfo>, zencodec::decode::BoxedError> {
        let out = self.inner.render_next_frame_to_sink(pulse, sink)?;
        if let Some(info) = &out {
            self.charge(info.width, info.height)?;
        }
        Ok(out)
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Streaming decode — 'static (data copied to owned)
// ═══════════════════════════════════════════════════════════════════════════

/// Wrap a concrete `StreamingDecode` into a boxed `DynStreamingDecoder`.
///
/// Local shim — zencodec's `StreamingDecoderShim` is `pub(super)`, so we
/// implement the trait directly for a newtype wrapper. Only the formats with an
/// owned streaming decoder construct it.
#[cfg(any(
    feature = "gif",
    feature = "avif-decode",
    feature = "heic-decode",
    feature = "jpeg",
    feature = "png"
))]
struct OwnedStreamingDecoderShim<S>(S);

#[cfg(any(
    feature = "gif",
    feature = "avif-decode",
    feature = "heic-decode",
    feature = "jpeg",
    feature = "png"
))]
impl<S: zencodec::decode::StreamingDecode + Send> zencodec::decode::DynStreamingDecoder
    for OwnedStreamingDecoderShim<S>
{
    fn next_batch(
        &mut self,
    ) -> core::result::Result<Option<(u32, zenpixels::PixelView<'_>)>, zencodec::decode::BoxedError>
    {
        self.0
            .next_batch()
            .map_err(|e| Box::new(e) as zencodec::decode::BoxedError)
    }

    fn info(&self) -> &zencodec::ImageInfo {
        self.0.info()
    }
}

/// Build a streaming decoder that yields scanline batches (pull model).
///
/// The input data is copied into owned storage so the returned decoder is
/// `'static` and can outlive the `DecodeRequest`.
///
/// Not all codecs support streaming decode with owned data. Codecs that
/// require borrowed data (JPEG, PNG) or don't support row-level decode at
/// all (WebP, TIFF, bitmaps) will return an error. Currently GIF and AVIF
/// support this path.
pub(crate) fn dyn_streaming_decoder(
    format: ImageFormat,
    params: &DecodeParams<'_>,
) -> Result<Box<dyn zencodec::decode::DynStreamingDecoder + 'static>> {
    // Only the owned-streaming arms below read the request.
    #[cfg(not(any(
        feature = "gif",
        feature = "avif-decode",
        feature = "heic-decode",
        feature = "jpeg",
        feature = "png"
    )))]
    let _ = params;
    #[cfg(any(
        feature = "gif",
        feature = "avif-decode",
        feature = "heic-decode",
        feature = "jpeg",
        feature = "png"
    ))]
    use zencodec::decode::{DecodeJob as _, DecoderConfig as _};

    // For instrumented codecs that return At<E> from streaming_decoder.
    // Only referenced by the arms below; gate it so a build with none of
    // those codecs doesn't trip `unused_macros` under `-D warnings`.
    #[cfg(any(feature = "gif", feature = "avif-decode", feature = "heic-decode"))]
    macro_rules! stream_dec {
        ($config:expr) => {{
            let config = $config;
            let mut job = config.job();
            if let Some(lim) = params.limits {
                job = job.with_limits(to_resource_limits(lim));
            }
            job = job.with_pulse(params.pulse.clone());
            job = job.with_orientation(params.orientation);
            job = job.with_gain_map_render(params.gain_map_render);
            if let Some(dp) = params.decode_policy {
                // Refuse a policy the codec cannot enforce instead of ignoring it.
                job.try_set_policy(dp)
                    .map_err(|e| at!(CodecError::from_codec(format, e)))?;
            }
            if params.extract_gain_map {
                job = job.with_extract_gain_map(true);
            }
            use whereat::ResultAtExt as _;
            let dec = whereat::at_crate!(
                job.streaming_decoder(Cow::Owned(params.data.to_vec()), params.preferred)
            )
            .map_err_at(|e| CodecError::from_codec(format, e))?;
            Ok(Box::new(OwnedStreamingDecoderShim(dec)))
        }};
    }

    match format {
        // Codecs with 'static streaming decoders (owned data supported):
        #[cfg(feature = "gif")]
        ImageFormat::Gif => stream_dec!(zengif::GifDecoderConfig::new()),
        #[cfg(not(feature = "gif"))]
        ImageFormat::Gif => Err(at!(CodecError::UnsupportedFormat(format))),

        #[cfg(feature = "avif-decode")]
        ImageFormat::Avif => stream_dec!(build_avif_decoder(params.codec_config)),
        #[cfg(not(feature = "avif-decode"))]
        ImageFormat::Avif => Err(at!(CodecError::UnsupportedFormat(format))),

        #[cfg(feature = "heic-decode")]
        ImageFormat::Heic => stream_dec!(heic::HeicDecoderConfig::new()),
        #[cfg(not(feature = "heic-decode"))]
        ImageFormat::Heic => Err(at!(CodecError::UnsupportedFormat(format))),

        // JPEG/PNG: job(self) consumes the config, producing a 'static Job.
        // Combined with Cow::Owned data, the streaming decoder is 'static.
        // Note: zenjpeg returns plain errors (not At<E>), so at!() is used here.
        #[cfg(feature = "jpeg")]
        ImageFormat::Jpeg => {
            let mut job = build_jpeg_decoder(params.codec_config).job();
            if let Some(lim) = params.limits {
                job = job.with_limits(to_resource_limits(lim));
            }
            job = job.with_pulse(params.pulse.clone());
            job = job.with_orientation(params.orientation);
            job = job.with_gain_map_render(params.gain_map_render);
            if let Some(dp) = params.decode_policy {
                // Refuse a policy the codec cannot enforce instead of ignoring it.
                job.try_set_policy(dp)
                    .map_err(|e| at!(CodecError::from_codec(format, e)))?;
            }
            let dec = job
                .streaming_decoder(Cow::Owned(params.data.to_vec()), params.preferred)
                .map_err(|e| at!(CodecError::from_codec(format, e)))?;
            Ok(Box::new(OwnedStreamingDecoderShim(dec)))
        }
        #[cfg(not(feature = "jpeg"))]
        ImageFormat::Jpeg => Err(at!(CodecError::UnsupportedFormat(format))),

        #[cfg(feature = "png")]
        ImageFormat::Png => {
            let mut job = zenpng::PngDecoderConfig::new().job();
            if let Some(lim) = params.limits {
                job = job.with_limits(to_resource_limits(lim));
            }
            job = job.with_pulse(params.pulse.clone());
            job = job.with_orientation(params.orientation);
            job = job.with_gain_map_render(params.gain_map_render);
            if let Some(dp) = params.decode_policy {
                // Refuse a policy the codec cannot enforce instead of ignoring it.
                job.try_set_policy(dp)
                    .map_err(|e| at!(CodecError::from_codec(format, e)))?;
            }
            use whereat::ResultAtExt as _;
            let dec = whereat::at_crate!(
                job.streaming_decoder(Cow::Owned(params.data.to_vec()), params.preferred)
            )
            .map_err_at(|e| CodecError::from_codec(format, e))?;
            Ok(Box::new(OwnedStreamingDecoderShim(dec)))
        }
        #[cfg(not(feature = "png"))]
        ImageFormat::Png => Err(at!(CodecError::UnsupportedFormat(format))),

        // Codecs that don't support row-level streaming decode at all.
        _ => Err(at!(CodecError::UnsupportedOperation {
            format,
            detail: "streaming decode not supported for this format; use push_decode()",
        })),
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Per-codec config builders
// ═══════════════════════════════════════════════════════════════════════════

#[cfg(feature = "jpeg")]
fn build_jpeg_decoder(codec_config: Option<&CodecConfig>) -> zenjpeg::JpegDecoderConfig {
    let mut config = zenjpeg::JpegDecoderConfig::new();
    if let Some(cfg) = codec_config.and_then(|c| c.jpeg_decoder.as_ref()) {
        *config.inner_mut() = cfg.as_ref().clone();
    }
    config
}

#[cfg(feature = "webp")]
fn build_webp_decoder(
    codec_config: Option<&CodecConfig>,
    limits: Option<&Limits>,
) -> zenwebp::zencodec::WebpDecoderConfig {
    let mut config = zenwebp::zencodec::WebpDecoderConfig::new();
    if let Some(cfg) = codec_config.and_then(|c| c.webp_decoder.as_ref()) {
        *config.inner_mut() = cfg.as_ref().clone();
    }
    if let Some(lim) = limits {
        config = config.with_limits(to_resource_limits(lim));
    }
    config
}

#[cfg(feature = "avif-decode")]
fn build_avif_decoder(codec_config: Option<&CodecConfig>) -> zenavif::AvifDecoderConfig {
    let mut config = zenavif::AvifDecoderConfig::new();
    if let Some(cfg) = codec_config.and_then(|c| c.avif_decoder.as_ref()) {
        *config.inner_mut() = cfg.as_ref().clone();
    }
    config
}

#[cfg(feature = "raw-decode")]
fn build_raw_decoder(codec_config: Option<&CodecConfig>) -> zenraw::RawDecoderConfig {
    let mut config = zenraw::RawDecoderConfig::new();
    if let Some(cfg) = codec_config.and_then(|c| c.raw_decoder.as_ref()) {
        config = zenraw::RawDecoderConfig::from_config(cfg.as_ref().clone());
    }
    config
}

// ═══════════════════════════════════════════════════════════════════════════
// Encode dispatch for animation
// ═══════════════════════════════════════════════════════════════════════════

/// Parameters for creating an animation encoder.
#[allow(dead_code)] // A JPEG-only build has no animation encoder arm.
pub(crate) struct AnimEncodeParams<'a> {
    pub quality: Option<f32>,
    pub effort: Option<u32>,
    pub lossless: bool,
    pub cicp: Option<zencodec::Cicp>,
    pub prefer_streaming: bool,
    pub metadata: Option<crate::Metadata>,
    /// Retention policy applied to `metadata` at the codec boundary.
    pub metadata_policy: zencodec::MetadataPolicy,
    pub codec_config: Option<&'a CodecConfig>,
    pub limits: Option<&'a Limits>,
    pub pulse: SharedPulse,
    pub encode_policy: Option<zencodec::encode::EncodePolicy>,
    pub orientation_mode: Option<zencodec::encode::EncodeOrientation>,
    pub canvas_width: u32,
    pub canvas_height: u32,
    pub loop_count: Option<u32>,
}

/// Whether [`dyn_animation_frame_encoder`] can build an encoder for `format`
/// in this build. Format auto-selection uses it so an animated source never
/// routes to a still-only encoder. Keep the arms in step with that function.
pub(crate) const fn animation_encode_compiled(format: ImageFormat) -> bool {
    match format {
        #[cfg(feature = "gif")]
        ImageFormat::Gif => true,
        #[cfg(feature = "webp")]
        ImageFormat::WebP => true,
        #[cfg(feature = "png")]
        ImageFormat::Png => true,
        #[cfg(feature = "avif-encode")]
        ImageFormat::Avif => true,
        #[cfg(feature = "jxl-encode")]
        ImageFormat::Jxl => true,
        _ => false,
    }
}

/// Create a full-frame animation encoder for the specified format.
pub(crate) fn dyn_animation_frame_encoder(
    format: ImageFormat,
    _params: AnimEncodeParams<'_>,
) -> Result<Box<dyn zencodec::encode::DynAnimationFrameEncoder>> {
    #[allow(unused_macros)] // JPEG-only builds have no animation encoder.
    macro_rules! build_ffe {
        ($config:expr) => {{
            use zencodec::encode::{EncodeJob as _, EncoderConfig as _};
            let mut config = $config;
            if _params.prefer_streaming
                && !_params
                    .codec_config
                    .is_some_and(|c| c.has_encode_override(format))
            {
                config = config.with_prefer_streaming(true);
            }
            let mut job = config.job();
            job = job.with_pulse(_params.pulse);
            if let Some(lim) = _params.limits {
                job = job.with_limits(to_resource_limits(lim));
            }
            if let Some(meta) = _params.metadata {
                let meta = crate::color_fit::exif_color_space(meta);
                let filtered = zenmeta::metadata::filter(&meta, &_params.metadata_policy);
                job = job.with_unfiltered_metadata(filtered);
            }
            if let Some(mode) = _params.orientation_mode {
                job.try_set_orientation_mode(mode)
                    .map_err(|e| at!(CodecError::from_codec(format, e)))?;
            }
            if let Some(ep) = _params.encode_policy {
                // Refuse a policy the codec cannot enforce instead of ignoring it.
                job.try_set_policy(ep)
                    .map_err(|e| at!(CodecError::from_codec(format, e)))?;
            }
            job = job.with_canvas_size(_params.canvas_width, _params.canvas_height);
            if let Some(lc) = _params.loop_count {
                job = job.with_loop_count(Some(lc));
            }
            job.dyn_animation_frame_encoder()
                .map_err(|e| wrap_enc_boxed(format, e))
        }};
    }

    match format {
        #[cfg(feature = "gif")]
        ImageFormat::Gif => {
            build_ffe!(crate::codecs::gif::build_gif_encoding(
                _params.quality,
                _params.effort,
                _params.codec_config,
            ))
        }

        #[cfg(feature = "webp")]
        ImageFormat::WebP => {
            build_ffe!(crate::codecs::webp::build_encoding(
                _params.quality,
                _params.effort,
                _params.lossless,
                _params.codec_config,
            ))
        }

        #[cfg(feature = "png")]
        ImageFormat::Png => {
            build_ffe!(crate::codecs::png::build_encoding(
                _params.quality,
                _params.effort,
                _params.lossless,
                _params.codec_config,
                _params.cicp,
            ))
        }

        #[cfg(feature = "avif-encode")]
        ImageFormat::Avif => {
            build_ffe!(crate::codecs::avif_enc::build_animation_encoding(
                _params.quality,
                _params.effort,
                _params.lossless,
                _params.codec_config,
            ))
        }

        #[cfg(feature = "jxl-encode")]
        ImageFormat::Jxl => {
            build_ffe!(crate::codecs::jxl_enc::build_encoding(
                _params.quality,
                _params.effort,
                _params.lossless,
                _params.codec_config,
            ))
        }

        _ => Err(at!(CodecError::UnsupportedOperation {
            format,
            detail: "animation encoding not supported for this format",
        })),
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Codec ID resolution (for tracing)
// ═══════════════════════════════════════════════════════════════════════════

/// Get the decoder CodecId for a format.
#[allow(dead_code)]
pub(crate) fn decoder_id_for_format(format: ImageFormat) -> CodecId {
    match format {
        ImageFormat::Jpeg => CodecId::ZenjpegDecode,
        ImageFormat::WebP => CodecId::ZenwebpDecode,
        ImageFormat::Gif => CodecId::ZengifDecode,
        ImageFormat::Png => CodecId::PngDecode,
        ImageFormat::Avif => CodecId::ZenavifDecode,
        ImageFormat::Jxl => CodecId::ZenjxlDecode,
        ImageFormat::Heic => CodecId::HeicDecode,
        ImageFormat::Pnm => CodecId::PnmDecode,
        ImageFormat::Bmp => CodecId::BmpDecode,
        ImageFormat::Farbfeld => CodecId::FarbfeldDecode,
        ImageFormat::Tiff => CodecId::TiffDecode,
        #[cfg(feature = "raw-decode")]
        ImageFormat::Raw => CodecId::ZenrawDecode,
        #[cfg(feature = "raw-decode")]
        ImageFormat::Custom(def) if def.name == "dng" || def.name == "raw" => CodecId::ZenrawDecode,
        #[cfg(feature = "svg")]
        ImageFormat::Custom(def) if def.name == "svg" => CodecId::ZensvgDecode,
        _ => CodecId::Custom("unknown"),
    }
}

/// Build a selection trace for a decode operation.
#[allow(dead_code)]
pub(crate) fn trace_decode_selection(format: ImageFormat) -> SelectionTrace {
    let mut trace = SelectionTrace::new();
    let id = decoder_id_for_format(format);
    trace.push(SelectionStep::DecoderChosen {
        id,
        priority: 100,
        reason: "single implementation",
    });
    trace
}

/// Structural inventory through the format's decoder (see
/// [`crate::inventory`]). `Ok(None)` when that decoder doesn't implement it.
pub(crate) fn dyn_inventory(
    format: ImageFormat,
    data: &[u8],
    limits: Option<&Limits>,
) -> Result<Option<zencodec::inventory::Inventory>> {
    let config = inventory_decoder_config(format, limits)?;
    if !config.capabilities().inventory() {
        return Ok(None);
    }
    let mut job = config.dyn_job();
    if let Some(lim) = limits {
        job.set_limits(to_resource_limits(lim));
    }
    job.inventory(data)
        .map(Some)
        .map_err(|e| wrap_boxed(format, e))
}

/// The decoder config whose job carries `format`'s inventory. PDF decodes
/// through `codecs::pdf` (page rendering) rather than the dyn decoder table,
/// but zenpdf's zencodec config implements the inventory like any other.
fn inventory_decoder_config(
    format: ImageFormat,
    limits: Option<&Limits>,
) -> Result<Box<dyn DynDecoderConfig>> {
    #[cfg(feature = "pdf-decode")]
    if format == ImageFormat::Pdf || matches!(format, ImageFormat::Custom(def) if def.name == "pdf")
    {
        return Ok(Box::new(zenpdf::PdfDecoderConfig::new()));
    }
    build_dyn_decoder_config(format, None, limits)
}

#[cfg(test)]
mod animation_input_tests {
    use super::*;
    use enough::StopReason;
    use zencodec::errors::{ErrorCategory, LimitKind, ResourceError};
    use zencodec::how_far::StopOnly;

    struct Stopped(StopReason);

    impl enough::Stop for Stopped {
        fn check(&self) -> core::result::Result<(), StopReason> {
            Err(self.0)
        }
    }

    #[test]
    fn animation_admission_rejects_before_calling_the_copy() {
        let data = b"encoded animation";
        let short = Limits::none().with_max_input_bytes(data.len() as u64 - 1);
        let exact = Limits::none().with_max_input_bytes(data.len() as u64);
        let mut params = DecodeParams {
            data,
            codec_config: None,
            limits: Some(&short),
            pulse: SharedPulse::default(),
            preferred: &[],
            decode_policy: None,
            extract_gain_map: false,
            orientation: zencodec::OrientationHint::Preserve,
            gain_map_render: zencodec::decode::GainMapRender::BaseOnly,
        };
        let must_not_copy = |_: &[u8], _: &SharedPulse| panic!("refused input reached the copy");
        let error = own_animation_input(ImageFormat::Jxl, &params, must_not_copy).unwrap_err();
        let limit = zencodec::find_cause::<zencodec::LimitExceeded>(&error).unwrap();
        assert!(matches!(
            limit,
            zencodec::LimitExceeded::InputSize { actual, max }
                if *actual == data.len() as u64 && *max + 1 == *actual
        ));
        assert_eq!(
            zencodec::find_cause::<zencodec::CodecError>(&error)
                .unwrap()
                .category(),
            ErrorCategory::Resource(ResourceError::Limits(LimitKind::InputSize))
        );

        params.limits = Some(&exact);
        for reason in [StopReason::Cancelled, StopReason::TimedOut] {
            params.pulse = SharedPulse::new(StopOnly::new(Stopped(reason)));
            let error = own_animation_input(ImageFormat::Jxl, &params, must_not_copy).unwrap_err();
            assert!(matches!(error.error(), CodecError::Stopped(actual) if *actual == reason));
        }

        params.pulse = SharedPulse::default();
        let owned = own_animation_input(ImageFormat::Jxl, &params, copy_animation_input).unwrap();
        assert_eq!(owned, data);
    }
}
