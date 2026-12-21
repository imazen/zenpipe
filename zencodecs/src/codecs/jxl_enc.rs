//! JXL encode adapter — delegates to zenjxl via trait interface.

use crate::config::CodecConfig;
use crate::dispatch::{BuiltEncoder, EncodeParams, StreamingEncoder, build_from_config};

/// Build a JxlEncoderConfig from encoding params.
pub(crate) fn build_encoding(
    quality: Option<f32>,
    effort: Option<u32>,
    lossless: bool,
    codec_config: Option<&CodecConfig>,
) -> zenjxl::JxlEncoderConfig {
    use zencodec::encode::{EncoderConfig, Fidelity};

    if let Some(cfg) = codec_config.and_then(|c| c.jxl_encoder.as_ref()) {
        let mut enc = cfg.as_ref().clone();
        if lossless {
            enc = enc.with_fidelity(Fidelity::Lossless);
        }
        return enc;
    }

    let mut enc = zenjxl::JxlEncoderConfig::default();
    if let Some(q) = quality {
        enc = enc.with_fidelity(Fidelity::codec_quality(q));
    }
    if let Some(e) = effort {
        enc = enc.with_generic_effort(e as i32);
    }
    if lossless {
        enc = enc.with_fidelity(Fidelity::Lossless);
    }
    enc
}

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

/// Encode base image pixels + precomputed gain map to JXL with embedded jhgm box.
///
/// The gain map image is encoded as a bare JXL codestream (lossless), then
/// wrapped in a [`GainMapBundle`](zenjxl::GainMapBundle) with serialized
/// ISO 21496-1 metadata. The bundle is attached to the encoder config so the
/// output JXL file contains a `jhgm` container box. Uses `zenmeta::gainmap`
/// directly so this works without `jpeg-ultrahdr`.
#[cfg(all(feature = "jxl-encode", feature = "jxl-decode"))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_with_precomputed_gainmap(
    pixel_data: &[u8],
    width: u32,
    height: u32,
    pixel_format: zenpixels::PixelFormat,
    quality: Option<f32>,
    effort: Option<u32>,
    codec_config: Option<&CodecConfig>,
    gain_map_data: &[u8],
    gain_map_width: u32,
    gain_map_height: u32,
    gain_map_channels: u8,
    metadata: &zencodec::gainmap::GainMapMetadata,
    source_metadata: &zencodec::Metadata,
    limits: Option<&crate::Limits>,
    pulse: &crate::SharedPulse,
) -> crate::error::Result<crate::encode::EncodeOutput> {
    use enough::Stop as _;
    use whereat::at;
    use zencodec::ImageFormat;
    use zenjxl::GainMapBundle;

    pulse
        .check()
        .map_err(|r| at!(crate::CodecError::Stopped(r)))?;
    if let Some(lim) = limits {
        lim.check_dimensions(width, height)
            .map_err(|e| at!(crate::CodecError::LimitExceeded(alloc::format!("{e}"))))?;
        lim.check_dimensions(gain_map_width, gain_map_height)
            .map_err(|e| at!(crate::CodecError::LimitExceeded(alloc::format!("{e}"))))?;
    }
    let expected_gm_bytes = (gain_map_width as usize)
        .checked_mul(gain_map_height as usize)
        .and_then(|n| n.checked_mul(gain_map_channels as usize))
        .ok_or_else(|| {
            at!(crate::CodecError::InvalidInput(
                "gain map dimensions overflow".into()
            ))
        })?;
    if gain_map_data.len() != expected_gm_bytes {
        return Err(at!(crate::CodecError::InvalidInput(alloc::format!(
            "gain map byte length {} does not match {}x{}x{}",
            gain_map_data.len(),
            gain_map_width,
            gain_map_height,
            gain_map_channels,
        ))));
    }

    // 2. Encode the gain map as a bare JXL codestream (lossless for quality),
    // forwarding cooperative cancellation directly through `LosslessConfig::encode_request`.
    let lossless_config = zenjxl::LosslessConfig::default();
    let layout = match gain_map_channels {
        1 => zenjxl::PixelLayout::Gray8,
        3 => zenjxl::PixelLayout::Rgb8,
        _ => {
            return Err(at!(crate::CodecError::InvalidInput(alloc::format!(
                "gain map channels must be 1 or 3, got {gain_map_channels}",
            ))));
        }
    };
    let stop: &dyn enough::Stop = pulse;
    let gain_map_codestream = lossless_config
        .encode_request(gain_map_width, gain_map_height, layout)
        .with_stop(stop)
        .encode(gain_map_data)
        .map_err(|e| {
            if let Err(reason) = stop.check() {
                at!(crate::CodecError::Stopped(reason))
            } else {
                at!(crate::CodecError::from_codec(ImageFormat::Jxl, e))
            }
        })?;

    pulse
        .check()
        .map_err(|r| at!(crate::CodecError::Stopped(r)))?;

    // 3. Serialize ISO 21496-1 metadata. The jhgm box carries the bare ISO
    // payload (`minimum_version(u16)` prefix — no URN, no extra version byte).
    let iso_bytes = zenmeta::gainmap::serialize_iso21496_metadata(
        metadata,
        zenmeta::gainmap::Iso21496Format::JxlJhgm,
    )
    .map_err(|e| {
        at!(crate::CodecError::InvalidInput(alloc::format!(
            "iso21496: {e}"
        )))
    })?;

    // 4. Build GainMapBundle and serialize
    let bundle = GainMapBundle {
        metadata: iso_bytes,
        color_encoding: None,
        alt_icc_compressed: None,
        gain_map_codestream,
    };
    let jhgm_payload = bundle.serialize();

    // 5. Build encoder config with gain map attached
    let mut enc = build_encoding(quality, effort, false, codec_config);
    enc = enc.with_gain_map(jhgm_payload);

    // 6. Encode the base image through the normal trait-based path
    use zencodec::encode::{EncodeJob, Encoder, EncoderConfig};
    let mut job = enc
        .job()
        .with_pulse(pulse.clone())
        .with_canvas_size(width, height)
        .with_unfiltered_metadata(zenmeta::metadata::filter(
            source_metadata,
            &zencodec::MetadataPolicy::PreserveExact,
        ));
    if let Some(lim) = limits {
        job = job.with_limits(crate::limits::to_resource_limits(lim));
    }
    let encoder = job
        .encoder()
        .map_err(|e| at!(crate::CodecError::from_codec(ImageFormat::Jxl, e)))?;

    // Negotiate pixel format: adapt input to what JXL encoder supports
    let stride = (width as usize)
        .checked_mul(pixel_format.layout().bytes_per_pixel())
        .ok_or_else(|| {
            at!(crate::CodecError::InvalidInput(
                "pixel stride overflow".into()
            ))
        })?;
    let view = zenpixels::PixelView::new(pixel_data, width, height, stride, &pixel_format)
        .map_err(|e| {
            at!(crate::CodecError::InvalidInput(alloc::format!(
                "pixel view for JXL gain map encode: {e}"
            )))
        })?;
    let supported = zenjxl::JxlEncoderConfig::supported_pixel_formats();

    let (_, adapted) = zenpixels_convert::OutputPlan::adapt_for_encode(
        view,
        &zenpixels::ColorOrigin::assumed(),
        supported,
        &zenpixels_convert::ConvertPolicy::permissive()
            .with_accelerators(crate::DEFAULT_ACCELERATORS),
        zenpixels::PeakSource::Declared,
        zenpixels_convert::OutputSignaling::Strip,
    )
    .map_err(|e| {
        at!(crate::CodecError::InvalidInput(alloc::format!(
            "pixel format negotiation for JXL gain map encode: {e}"
        )))
    })?;

    let output = encoder
        .encode(adapted.pixels().as_view())
        .map_err(|e| at!(crate::CodecError::from_codec(ImageFormat::Jxl, e)))?;

    Ok(output)
}

#[cfg(all(test, feature = "jxl-encode", feature = "jxl-decode"))]
mod pulse_tests {
    use super::*;
    use alloc::{vec, vec::Vec};
    use zencodec::enough::{Stop, StopReason};
    use zencodec::how_far::{Child, Execution, PhaseSpec, PlanError, Pulse, Report};

    struct Deadline;
    impl Stop for Deadline {
        fn check(&self) -> Result<(), StopReason> {
            Err(StopReason::TimedOut)
        }
    }
    impl Report for Deadline {
        fn advance(&self, _: u64) {}
    }
    impl Pulse for Deadline {
        fn split(&self, _: Execution, _: &[PhaseSpec<'_>]) -> Result<Vec<Child<'_>>, PlanError> {
            Err(PlanError::Unsupported)
        }
    }

    #[test]
    fn jxl_gain_map_encode_honors_pulse_deadline() {
        for channels in [1usize, 3] {
            let gm_data = vec![128u8; 8 * 8 * channels];
            let err = encode_with_precomputed_gainmap(
                &[],
                8,
                8,
                zenpixels::PixelFormat::RGB8_SRGB,
                None,
                None,
                None,
                &gm_data,
                8,
                8,
                channels as u8,
                &zencodec::gainmap::GainMapMetadata::sdr_to_hdr_stops(2.0).unwrap(),
                &zencodec::Metadata::none(),
                None,
                &crate::SharedPulse::new(Deadline),
            )
            .unwrap_err();
            assert!(
                matches!(
                    err.error(),
                    crate::CodecError::Stopped(StopReason::TimedOut)
                ),
                "channel count {channels}: {err:?}"
            );
        }
    }
}
