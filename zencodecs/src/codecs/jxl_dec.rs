//! JPEG XL decode and admission via the typed zenjxl adapter.

use alloc::borrow::Cow;
use alloc::boxed::Box;

use crate::config::CodecConfig;
use crate::dyn_dispatch::DecodeParams;
use crate::error::Result;
use crate::info::PROBE_CAP;
use crate::{CodecError, DecodeJob, DecodeOutput, DecoderConfig, ImageFormat, ImageInfo, Limits};
use whereat::{At, ResultAtExt, at, at_crate};
use zencodec::decode::{Decode, OutputInfo};
use zencodec::errors::{ErrorCategory, ImageError, ResourceError};
use zenjxl::{JxlDecodeJob, JxlDecoderConfig};

pub(crate) fn build_decoder(config: Option<&CodecConfig>) -> JxlDecoderConfig {
    config
        .and_then(|config| config.jxl_decoder.as_deref())
        .cloned()
        .unwrap_or_default()
}

fn job(config: JxlDecoderConfig, params: &DecodeParams<'_>) -> Result<JxlDecodeJob> {
    let mut job = config.job().with_pulse(params.pulse.clone());
    if let Some(limits) = params.limits {
        job = job.with_limits(*limits);
    }
    if let Some(policy) = params.decode_policy {
        job.try_set_policy(policy)
            .map_err(|e| at!(CodecError::from_codec(ImageFormat::Jxl, e)))?;
    }
    Ok(job)
}

/// Use the same configured job on both attempts. Short input is the only
/// reason to retry, since a larger slice cannot resolve other refusals.
fn probe_capped<T>(
    data: &[u8],
    limits: Option<&Limits>,
    probe: impl Fn(&[u8]) -> core::result::Result<T, At<zencodec::CodecError>>,
) -> Result<(T, bool)> {
    if let Some(limits) = limits {
        limits.check_input_size(data.len() as u64).map_err(|e| {
            at!(CodecError::from_codec(
                ImageFormat::Jxl,
                zencodec::CodecError::from_parts(
                    Some("zenjxl"),
                    ErrorCategory::Resource(ResourceError::Limits(e.kind())),
                    Box::new(e),
                )
            ))
        })?;
    }
    let wrap = |error| CodecError::from_codec(ImageFormat::Jxl, error);
    if data.len() > PROBE_CAP {
        match at_crate!(probe(&data[..PROBE_CAP])) {
            Err(error)
                if error.error().category() == ErrorCategory::Image(ImageError::UnexpectedEof) => {}
            result => return result.map(|info| (info, false)).map_err_at(wrap),
        }
    }
    at_crate!(probe(data))
        .map(|info| (info, data.len() > PROBE_CAP))
        .map_err_at(wrap)
}

pub(crate) fn probe(params: &DecodeParams<'_>) -> Result<ImageInfo> {
    let config = build_decoder(params.codec_config);
    let job = job(config, params)?;
    let (mut info, retried) = probe_capped(params.data, params.limits, |data| job.probe(data))?;
    if retried {
        info.warnings.push(alloc::format!(
            "metadata located beyond {}KB fast-probe cap; required full scan",
            PROBE_CAP / 1024
        ));
    }
    Ok(info)
}

pub(crate) fn output_info(
    config: &JxlDecoderConfig,
    params: &DecodeParams<'_>,
) -> Result<OutputInfo> {
    let job = job(config.clone(), params)?;
    let (info, _) = probe_capped(params.data, params.limits, |data| job.output_info(data))?;
    Ok(info)
}

pub(crate) fn decode(
    params: &DecodeParams<'_>,
    gain_map_render: zencodec::gainmap::GainMapRender,
    orientation: zencodec::OrientationHint,
) -> Result<DecodeOutput> {
    let config = build_decoder(params.codec_config);
    let job = job(config, params)?
        .with_extract_gain_map(params.extract_gain_map)
        .with_gain_map_render(gain_map_render)
        .with_orientation(orientation);
    let decoder = at_crate!(job.decoder(Cow::Borrowed(params.data), params.preferred))
        .map_err_at(|e| CodecError::from_codec(ImageFormat::Jxl, e))?;
    at_crate!(decoder.decode()).map_err_at(|e| CodecError::from_codec(ImageFormat::Jxl, e))
}
