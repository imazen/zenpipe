//! PNG codec adapter -- delegates to zenpng via trait interface.

use alloc::borrow::Cow;

use crate::config::CodecConfig;
use crate::error::Result;
use crate::limits::to_resource_limits;
use crate::{CodecError, DecodeOutput, ImageFormat, ImageInfo, Limits, SharedPulse};
use whereat::{ResultAtExt, at_crate};
use zencodec::decode::{Decode as _, DecodeJob as _, DecoderConfig as _};
use zencodec::encode::EncoderConfig as _;

/// Probe PNG metadata without decoding pixels.
pub(crate) fn probe(data: &[u8], limits: Option<&Limits>) -> Result<ImageInfo> {
    let mut job = zenpng::PngDecoderConfig::new().job();
    if let Some(lim) = limits {
        job = job.with_limits(to_resource_limits(lim));
    }
    at_crate!(job.probe(data)).map_err_at(|e| CodecError::from_codec(ImageFormat::Png, e))
}

/// Decode PNG to pixels.
pub(crate) fn decode(
    data: &[u8],
    limits: Option<&Limits>,
    pulse: SharedPulse,
    decode_policy: Option<zencodec::decode::DecodePolicy>,
    orientation: zencodec::OrientationHint,
) -> Result<DecodeOutput> {
    let dec = zenpng::PngDecoderConfig::new();
    let mut job = dec.job().with_orientation(orientation);
    if let Some(lim) = limits {
        job = job.with_limits(to_resource_limits(lim));
    }
    job = job.with_pulse(pulse);
    if let Some(dp) = decode_policy {
        // Refuse a policy the codec cannot enforce instead of ignoring it.
        job.try_set_policy(dp)
            .map_err(|e| whereat::at!(CodecError::from_codec(ImageFormat::Png, e)))?;
    }
    let decoder = at_crate!(job.decoder(Cow::Borrowed(data), &[]))
        .map_err_at(|e| CodecError::from_codec(ImageFormat::Png, e))?;
    at_crate!(decoder.decode()).map_err_at(|e| CodecError::from_codec(ImageFormat::Png, e))
}

/// Build a PngEncoderConfig from quality/effort/codec_config.
///
/// Uses `EncoderConfig` trait methods for generic params, with
/// codec_config taking priority for format-specific overrides.
pub(crate) fn build_encoding(
    quality: Option<f32>,
    effort: Option<u32>,
    lossless: bool,
    codec_config: Option<&CodecConfig>,
    cicp: Option<zencodec::Cicp>,
) -> zenpng::PngEncoderConfig {
    let mut enc = zenpng::PngEncoderConfig::new();
    // Explicit color signal (e.g. an ICC-resolved source primary set the pixel
    // descriptor's color-space enum can't carry) → emit it as the PNG cICP chunk.
    if cicp.is_some() {
        enc = enc.with_cicp(cicp);
    }
    let mut has_compression_override = false;
    if let Some(cfg) = codec_config {
        if let Some(compression) = cfg.png_compression {
            enc = enc.with_compression(compression);
            has_compression_override = true;
        }
        if let Some(filter) = cfg.png_filter {
            enc = enc.with_filter(filter);
        }
    }
    if !has_compression_override && let Some(effort) = effort {
        enc = enc.with_generic_effort(effort as i32);
    }
    if let Some(q) = quality {
        enc = enc.with_generic_quality(q);
    }
    // Restore lossless if explicitly requested — with_generic_quality may
    // have overridden it when quality < 100.
    if lossless {
        enc = enc.with_lossless(true);
    }
    enc
}

// ===================================================================
// Trait-based encoder dispatch
// ===================================================================

use crate::dispatch::{BuiltEncoder, EncodeParams, StreamingEncoder, build_from_config};

pub(crate) fn build_trait_encoder<'a>(params: EncodeParams<'a>) -> BuiltEncoder<'a> {
    build_from_config(
        |p| build_encoding(p.quality, p.effort, p.lossless, p.codec_config, p.cicp),
        params,
    )
}

pub(crate) fn build_streaming(params: EncodeParams<'_>) -> crate::error::Result<StreamingEncoder> {
    crate::dispatch::build_streaming_from_config(
        |p| build_encoding(p.quality, p.effort, p.lossless, p.codec_config, p.cicp),
        params,
    )
}

pub(crate) fn build_job(
    params: EncodeParams<'_>,
) -> crate::error::Result<crate::dispatch::ConfiguredJob> {
    crate::dispatch::build_job_from_config(
        |p| build_encoding(p.quality, p.effort, p.lossless, p.codec_config, p.cicp),
        params,
    )
}
