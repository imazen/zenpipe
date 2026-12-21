//! WebP codec adapter using zenwebp.
//!
//! Probe, decode, and encode all use the trait interface.

use alloc::borrow::Cow;

use crate::config::CodecConfig;
use crate::error::Result;
use crate::limits::to_resource_limits;
use crate::{CodecError, DecodeOutput, ImageFormat, ImageInfo, Limits, SharedPulse};
use whereat::{ResultAtExt, at_crate};
use zencodec::decode::{Decode as _, DecodeJob as _, DecoderConfig as _};

/// Probe WebP metadata without decoding pixels.
pub(crate) fn probe(data: &[u8], limits: Option<&Limits>) -> Result<ImageInfo> {
    let mut dec = zenwebp::zencodec::WebpDecoderConfig::new();
    if let Some(lim) = limits {
        dec = dec.with_limits(to_resource_limits(lim));
    }
    let mut job = dec.job();
    if let Some(lim) = limits {
        job = job.with_limits(to_resource_limits(lim));
    }
    at_crate!(job.probe(data)).map_err_at(|e| CodecError::from_codec(ImageFormat::WebP, e))
}

/// Decode WebP to pixels.
pub(crate) fn decode(
    data: &[u8],
    codec_config: Option<&CodecConfig>,
    limits: Option<&Limits>,
    pulse: SharedPulse,
    decode_policy: Option<zencodec::decode::DecodePolicy>,
    orientation: zencodec::OrientationHint,
) -> Result<DecodeOutput> {
    let mut dec = zenwebp::zencodec::WebpDecoderConfig::new();
    if let Some(cfg) = codec_config.and_then(|c| c.webp_decoder.as_ref()) {
        *dec.inner_mut() = cfg.as_ref().clone();
    }
    // Set limits on both config (native limits) and job (pre-flight checks)
    if let Some(lim) = limits {
        let rl = to_resource_limits(lim);
        dec = dec.with_limits(rl);
    }
    let mut job = dec.job().with_orientation(orientation);
    if let Some(lim) = limits {
        job = job.with_limits(to_resource_limits(lim));
    }
    job = job.with_pulse(pulse);
    if let Some(dp) = decode_policy {
        // Refuse a policy the codec cannot enforce instead of ignoring it.
        job.try_set_policy(dp)
            .map_err(|e| whereat::at!(CodecError::from_codec(ImageFormat::WebP, e)))?;
    }
    let decoder = at_crate!(job.decoder(Cow::Borrowed(data), &[]))
        .map_err_at(|e| CodecError::from_codec(ImageFormat::WebP, e))?;
    at_crate!(decoder.decode()).map_err_at(|e| CodecError::from_codec(ImageFormat::WebP, e))
}

/// Build a WebpEncoderConfig from quality/lossless/codec_config.
///
/// Uses `EncoderConfig` trait methods for generic params, with
/// codec_config taking priority for format-specific overrides.
pub(crate) fn build_encoding(
    quality: Option<f32>,
    effort: Option<u32>,
    lossless: bool,
    codec_config: Option<&CodecConfig>,
) -> zenwebp::zencodec::WebpEncoderConfig {
    use zencodec::encode::EncoderConfig;

    if lossless {
        if let Some(cfg) = codec_config.and_then(|c| c.webp_lossless.as_ref()) {
            let mut e = zenwebp::zencodec::WebpEncoderConfig::lossless();
            *e.inner_mut() =
                zenwebp::encoder::config::EncoderConfig::Lossless(cfg.as_ref().clone());
            e
        } else {
            let mut e = zenwebp::zencodec::WebpEncoderConfig::lossless();
            if let Some(effort) = effort {
                e = e.with_generic_effort(effort as i32);
            }
            e
        }
    } else if let Some(cfg) = codec_config.and_then(|c| c.webp_lossy.as_ref()) {
        let mut e = zenwebp::zencodec::WebpEncoderConfig::lossy();
        *e.inner_mut() = zenwebp::encoder::config::EncoderConfig::Lossy(cfg.as_ref().clone());
        e
    } else {
        let mut e = zenwebp::zencodec::WebpEncoderConfig::lossy();
        if let Some(q) = quality {
            e = e.with_fidelity(zencodec::encode::Fidelity::codec_quality(q));
        }
        if let Some(effort) = effort {
            e = e.with_generic_effort(effort as i32);
        }
        e
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Trait-based encoder dispatch
// ═══════════════════════════════════════════════════════════════════════

use crate::dispatch::{BuiltEncoder, EncodeParams, StreamingEncoder, build_from_config};

pub(crate) fn build_trait_encoder<'a>(params: EncodeParams<'a>) -> BuiltEncoder<'a> {
    build_from_config(
        |p| build_encoding(p.quality, p.effort, p.lossless, p.codec_config),
        params,
    )
}

pub(crate) fn build_streaming(params: EncodeParams<'_>) -> crate::error::Result<StreamingEncoder> {
    crate::dispatch::build_streaming_from_config(
        |p| build_encoding(p.quality, p.effort, p.lossless, p.codec_config),
        params,
    )
}
