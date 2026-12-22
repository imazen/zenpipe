//! Radiance HDR codec adapter using zenbitmaps via trait interface.

use alloc::borrow::Cow;

use crate::error::Result;
use crate::limits::to_resource_limits;
use crate::{CodecError, DecodeOutput, ImageFormat, ImageInfo, Limits, SharedPulse};
use whereat::at;
use zencodec::decode::{Decode as _, DecodeJob as _, DecoderConfig as _};

pub(crate) fn probe(data: &[u8], limits: Option<&Limits>) -> Result<ImageInfo> {
    let mut job = zenbitmaps::HdrDecoderConfig::new().job();
    if let Some(lim) = limits {
        job = job.with_limits(to_resource_limits(lim));
    }
    job.probe(data)
        .map_err(|e| at!(CodecError::from_codec(ImageFormat::Hdr, e)))
}

pub(crate) fn decode(
    data: &[u8],
    limits: Option<&Limits>,
    pulse: SharedPulse,
    decode_policy: Option<zencodec::decode::DecodePolicy>,
    orientation: zencodec::OrientationHint,
) -> Result<DecodeOutput> {
    let dec = zenbitmaps::HdrDecoderConfig::new();
    let mut job = dec.job().with_orientation(orientation);
    if let Some(lim) = limits {
        job = job.with_limits(to_resource_limits(lim));
    }
    job = job.with_pulse(pulse);
    if let Some(dp) = decode_policy {
        // Refuse a policy the codec cannot enforce instead of ignoring it.
        job.try_set_policy(dp)
            .map_err(|e| at!(CodecError::from_codec(ImageFormat::Hdr, e)))?;
    }
    job.decoder(Cow::Borrowed(data), &[])
        .map_err(|e| at!(CodecError::from_codec(ImageFormat::Hdr, e)))?
        .decode()
        .map_err(|e| at!(CodecError::from_codec(ImageFormat::Hdr, e)))
}

use crate::dispatch::{BuiltEncoder, EncodeParams, StreamingEncoder, build_from_config};

fn hdr_config(p: &EncodeParams<'_>) -> zenbitmaps::HdrEncoderConfig {
    let policy = if p.lossless {
        zenbitmaps::HdrSamplePolicy::Exact
    } else {
        zenbitmaps::HdrSamplePolicy::Quantize
    };
    zenbitmaps::HdrEncoderConfig::new().with_sample_policy(policy)
}

pub(crate) fn build_trait_encoder<'a>(params: EncodeParams<'a>) -> BuiltEncoder<'a> {
    build_from_config(hdr_config, params)
}

pub(crate) fn build_streaming(params: EncodeParams<'_>) -> crate::error::Result<StreamingEncoder> {
    crate::dispatch::build_streaming_from_config(hdr_config, params)
}
