//! TIFF codec adapter using zentiff via trait interface.

use alloc::borrow::Cow;

use crate::config::CodecConfig;
use crate::error::Result;
use crate::limits::to_resource_limits;
use crate::{CodecError, DecodeOutput, ImageFormat, ImageInfo, Limits, SharedPulse};
use whereat::{ResultAtExt, at_crate};
use zencodec::decode::{Decode as _, DecodeJob as _, DecoderConfig as _};
use zencodec::encode::EncoderConfig as _;

/// Probe TIFF metadata without decoding pixels.
pub(crate) fn probe(data: &[u8], limits: Option<&Limits>) -> Result<ImageInfo> {
    let mut job = zentiff::codec::TiffDecoderCodecConfig::new().job();
    if let Some(lim) = limits {
        job = job.with_limits(to_resource_limits(lim));
    }
    at_crate!(job.probe(data)).map_err_at(|e| CodecError::from_codec(ImageFormat::Tiff, e))
}

/// Decode TIFF to pixels.
pub(crate) fn decode(
    data: &[u8],
    limits: Option<&Limits>,
    pulse: SharedPulse,
    decode_policy: Option<zencodec::decode::DecodePolicy>,
    orientation: zencodec::OrientationHint,
) -> Result<DecodeOutput> {
    let dec = zentiff::codec::TiffDecoderCodecConfig::new();
    let mut job = dec.job().with_orientation(orientation);
    if let Some(lim) = limits {
        job = job.with_limits(to_resource_limits(lim));
    }
    job = job.with_pulse(pulse);
    if let Some(dp) = decode_policy {
        // Refuse a policy the codec cannot enforce instead of ignoring it.
        job.try_set_policy(dp)
            .map_err(|e| whereat::at!(CodecError::from_codec(ImageFormat::Tiff, e)))?;
    }
    let decoder = at_crate!(job.decoder(Cow::Borrowed(data), &[]))
        .map_err_at(|e| CodecError::from_codec(ImageFormat::Tiff, e))?;
    at_crate!(decoder.decode()).map_err_at(|e| CodecError::from_codec(ImageFormat::Tiff, e))
}

/// Build a TiffEncoderCodecConfig from effort and optional codec_config.
pub(crate) fn build_encoding(
    effort: Option<u32>,
    codec_config: Option<&CodecConfig>,
) -> zentiff::codec::TiffEncoderCodecConfig {
    if let Some(cfg) = codec_config.and_then(|c| c.tiff_encoder.as_ref()) {
        zentiff::codec::TiffEncoderCodecConfig::from_config(cfg.as_ref().clone())
    } else {
        let mut enc = zentiff::codec::TiffEncoderCodecConfig::new();
        if let Some(e) = effort {
            enc = enc.with_generic_effort(e as i32);
        }
        enc
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Trait-based encoder dispatch
// ═══════════════════════════════════════════════════════════════════════

use crate::dispatch::{BuiltEncoder, EncodeParams, StreamingEncoder, build_from_config};

pub(crate) fn estimate_encoding(
    effort: Option<u32>,
    codec_config: Option<&CodecConfig>,
    image: &zencodec::estimate::ImageCharacteristics,
    compute: &zencodec::estimate::ComputeEnvironment,
) -> zencodec::estimate::ResourceEstimate {
    use zentiff::{Compression, codec::TiffCustomParams};

    let encoder = build_encoding(effort, codec_config);
    let estimate = encoder.estimate_encode_resources(image, compute);
    let resolved = encoder.try_resolve_operating_point(image).ok();
    let compression = resolved
        .as_ref()
        .and_then(|point| point.resolved_custom())
        .and_then(|custom| (custom as &dyn core::any::Any).downcast_ref::<TiffCustomParams>())
        .and_then(TiffCustomParams::compression);
    if compression.is_some_and(|compression| compression != Compression::Lzw) {
        return estimate;
    }

    // The pinned TIFF LZW writer opens a stream with a 16 MiB output
    // scratch buffer for each strip. One such buffer lives at a time.
    const LZW_STREAM_SCRATCH: u64 = 16 << 20;
    let typical = estimate.peak_memory_bytes_est().unwrap_or(0);
    let bound = estimate.peak_memory_bytes_max().unwrap_or(typical);
    estimate
        .with_peak_memory_bytes_est(typical.saturating_add(LZW_STREAM_SCRATCH))
        .with_peak_memory_bytes_max(bound.saturating_add(LZW_STREAM_SCRATCH))
}

pub(crate) fn build_trait_encoder<'a>(params: EncodeParams<'a>) -> BuiltEncoder<'a> {
    build_from_config(|p| build_encoding(p.effort, p.codec_config), params)
}

pub(crate) fn build_streaming(params: EncodeParams<'_>) -> crate::error::Result<StreamingEncoder> {
    crate::dispatch::build_streaming_from_config(
        |p| build_encoding(p.effort, p.codec_config),
        params,
    )
}
