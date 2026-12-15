//! AVIF decode adapter using zenavif via trait interface.

use alloc::borrow::Cow;

use crate::dyn_dispatch::DecodeParams;
use crate::error::Result;
use crate::limits::to_resource_limits;
use crate::{CodecError, DecodeJob, DecodeOutput, DecoderConfig, ImageFormat, ImageInfo};
use whereat::{ResultAtExt, at_crate};
use zencodec::decode::Decode;

/// Probe AVIF metadata without decoding pixels.
pub(crate) fn probe(data: &[u8]) -> Result<ImageInfo> {
    at_crate!(zenavif::AvifDecoderConfig::new().probe_header(data))
        .map_err_at(|e| CodecError::from_codec(ImageFormat::Avif, e))
}

/// Decode AVIF to pixels.
pub(crate) fn decode(
    params: &DecodeParams<'_>,
    gain_map_render: zencodec::gainmap::GainMapRender,
    orientation: zencodec::OrientationHint,
) -> Result<DecodeOutput> {
    let mut dec = zenavif::AvifDecoderConfig::new();
    // Apply codec config if provided
    if let Some(cfg) = params.codec_config.and_then(|c| c.avif_decoder.as_ref()) {
        *dec.inner_mut() = cfg.as_ref().clone();
    }
    // AvifDecoderConfig has inherent with_limits
    if let Some(lim) = params.limits {
        dec = dec.with_limits(to_resource_limits(lim));
    }
    let mut job = dec
        .job()
        .with_orientation(orientation)
        .with_gain_map_render(gain_map_render);
    if params.extract_gain_map {
        job = job.with_extract_gain_map(true);
    }
    job = job.with_pulse(params.pulse.clone());
    if let Some(dp) = params.decode_policy {
        // Refuse a policy the codec cannot enforce instead of ignoring it.
        job.try_set_policy(dp)
            .map_err(|e| whereat::at!(CodecError::from_codec(ImageFormat::Avif, e)))?;
    }
    let decoder = at_crate!(job.decoder(Cow::Borrowed(params.data), params.preferred))
        .map_err_at(|e| CodecError::from_codec(ImageFormat::Avif, e))?;
    at_crate!(decoder.decode()).map_err_at(|e| CodecError::from_codec(ImageFormat::Avif, e))
}
