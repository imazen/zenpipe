//! GIF codec adapter using zengif via trait interface.

use alloc::borrow::Cow;

use crate::config::CodecConfig;
use crate::error::Result;
use crate::limits::to_resource_limits;
use crate::{CodecError, DecodeOutput, ImageFormat, ImageInfo, Limits, SharedPulse};
use whereat::{ResultAtExt, at_crate};
use zencodec::decode::{Decode, DecodeJob as _, DecoderConfig as _};

/// Probe GIF metadata without decoding pixels.
pub(crate) fn probe(data: &[u8], limits: Option<&Limits>) -> Result<ImageInfo> {
    let mut job = zengif::GifDecoderConfig::new().job();
    if let Some(lim) = limits {
        job = job.with_limits(to_resource_limits(lim));
    }
    at_crate!(job.probe(data)).map_err_at(|e| CodecError::from_codec(ImageFormat::Gif, e))
}

/// Decode GIF to pixels (first frame only).
pub(crate) fn decode(
    data: &[u8],
    limits: Option<&Limits>,
    pulse: SharedPulse,
    decode_policy: Option<zencodec::decode::DecodePolicy>,
    orientation: zencodec::OrientationHint,
) -> Result<DecodeOutput> {
    let dec = zengif::GifDecoderConfig::new();
    let mut job = dec.job().with_orientation(orientation);
    if let Some(lim) = limits {
        job = job.with_limits(to_resource_limits(lim));
    }
    job = job.with_pulse(pulse);
    if let Some(dp) = decode_policy {
        // Refuse a policy the codec cannot enforce instead of ignoring it.
        job.try_set_policy(dp)
            .map_err(|e| whereat::at!(CodecError::from_codec(ImageFormat::Gif, e)))?;
    }
    let decoder = at_crate!(job.decoder(Cow::Borrowed(data), &[]))
        .map_err_at(|e| CodecError::from_codec(ImageFormat::Gif, e))?;
    at_crate!(decoder.decode()).map_err_at(|e| CodecError::from_codec(ImageFormat::Gif, e))
}

/// Build a GifEncoderConfig from quality/effort/codec_config.
pub(crate) fn build_gif_encoding(
    quality: Option<f32>,
    effort: Option<u32>,
    codec_config: Option<&CodecConfig>,
) -> zengif::GifEncoderConfig {
    use zencodec::encode::EncoderConfig as _;

    let mut enc = zengif::GifEncoderConfig::new();
    if let Some(cfg) = codec_config.and_then(|c| c.gif_encoder.as_ref()) {
        *enc.inner_mut() = cfg.as_ref().clone();
    } else {
        if let Some(q) = quality {
            enc = enc.with_fidelity(zencodec::encode::Fidelity::codec_quality(q));
        }
        if let Some(e) = effort {
            enc = enc.with_generic_effort(e as i32);
        }
    }
    enc
}

// ===================================================================
// Trait-based encoder dispatch
// ===================================================================

use crate::dispatch::{BuiltEncoder, EncodeParams, StreamingEncoder, build_from_config};

pub(crate) fn build_trait_encoder<'a>(params: EncodeParams<'a>) -> BuiltEncoder<'a> {
    build_from_config(
        |p| build_gif_encoding(p.quality, p.effort, p.codec_config),
        params,
    )
}

pub(crate) fn build_streaming(params: EncodeParams<'_>) -> crate::error::Result<StreamingEncoder> {
    crate::dispatch::build_streaming_from_config(
        |p| build_gif_encoding(p.quality, p.effort, p.codec_config),
        params,
    )
}
