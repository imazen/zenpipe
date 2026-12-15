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
pub(crate) fn probe(data: &[u8]) -> Result<ImageInfo> {
    at_crate!(
        zentiff::codec::TiffDecoderCodecConfig::new()
            .job()
            .probe(data)
    )
    .map_err_at(|e| CodecError::from_codec(ImageFormat::Tiff, e))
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

pub(crate) fn build_trait_encoder<'a>(params: EncodeParams<'a>) -> BuiltEncoder<'a> {
    build_from_config(|p| build_encoding(p.effort, p.codec_config), params)
}

pub(crate) fn build_streaming(params: EncodeParams<'_>) -> crate::error::Result<StreamingEncoder> {
    crate::dispatch::build_streaming_from_config(
        |p| build_encoding(p.effort, p.codec_config),
        params,
    )
}
