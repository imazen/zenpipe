//! AVIF encode adapter using zenavif via trait interface.

use crate::config::CodecConfig;
use zencodec::encode::EncoderConfig as _;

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

/// Build an AvifEncoderConfig for animated AVIF encoding.
///
/// Delegates to [`build_encoding`] so `zenavif`'s automatic router prefers
/// `Av1Backend::Zenav1Svt` for 4:2:0 lossy animations and falls back cleanly
/// to `Av1Backend::Zenravif` for 4:4:4 or lossless animations unless the caller
/// explicitly selects a backend or native `avif_encoder`.
pub(crate) fn build_animation_encoding(
    quality: Option<f32>,
    effort: Option<u32>,
    lossless: bool,
    codec_config: Option<&CodecConfig>,
) -> zenavif::AvifEncoderConfig {
    build_encoding(quality, effort, lossless, codec_config)
}

/// Build an AvifEncoderConfig from quality/effort/codec_config for still images.
///
/// Leaves `zenavif`'s backend selection automatic (`Av1Backend::Zenav1Svt` first,
/// with transparent capability fallback to `Zenav1Aom` / `Zenravif`) unless the
/// caller explicitly supplies `codec_config.avif_backend` or `avif_encoder`.
pub(crate) fn build_encoding(
    quality: Option<f32>,
    effort: Option<u32>,
    lossless: bool,
    codec_config: Option<&CodecConfig>,
) -> zenavif::AvifEncoderConfig {
    let mut enc = zenavif::AvifEncoderConfig::new();
    let has_native_encoder = codec_config
        .and_then(|cfg| cfg.avif_encoder.as_ref())
        .is_some();

    // Format-specific overrides from codec_config take priority
    if let Some(cfg) = codec_config {
        if let Some(native) = cfg.avif_encoder.as_ref() {
            *enc.inner_mut() = native.as_ref().clone();
        }
        if let Some(backend) = cfg.avif_backend {
            let updated = enc.inner().clone().backend(backend);
            *enc.inner_mut() = updated;
        }
        if let Some(q) = cfg.avif_quality {
            enc = enc.with_quality(q);
        } else if !has_native_encoder && let Some(q) = quality {
            enc = enc.with_generic_quality(q);
        }
        // avif_speed is a direct speed value (higher = faster),
        // distinct from generic effort (higher = more work)
        if let Some(speed) = cfg.avif_speed {
            enc = enc.with_effort_u32(speed as u32);
        } else if !has_native_encoder && let Some(e) = effort {
            enc = enc.with_generic_effort(e as i32);
        }
        if let Some(alpha_q) = cfg.avif_alpha_quality {
            enc = enc.with_alpha_quality(alpha_q);
        }
    } else {
        if let Some(q) = quality {
            enc = enc.with_generic_quality(q);
        }
        if let Some(e) = effort {
            enc = enc.with_generic_effort(e as i32);
        }
    }
    // After quality: a generic quality below 100 would otherwise win.
    // Generic lossless selects RGB identity + 4:4:4 + unassociated-dirty alpha
    // unless the caller supplied a full native `avif_encoder` config, so
    // `Av1Backend::Zenav1Svt` and `Zenav1Aom` produce bit-exact RGB lossless
    // instead of rejecting default YCbCr 4:2:0.
    if lossless {
        if !has_native_encoder {
            let updated = enc
                .inner()
                .clone()
                .color_model(zenavif::EncodeColorModel::Rgb)
                .chroma_subsampling(zenavif::EncodeChromaSubsampling::Yuv444)
                .alpha_color_mode(zenavif::EncodeAlphaMode::UnassociatedDirty);
            *enc.inner_mut() = updated;
        }
        enc = enc.with_lossless(true);
    }

    enc
}

/// Encode SDR pixels + precomputed gain map to AVIF with embedded tmap item.
///
/// The gain map pixels are first encoded as AV1, then the ISO 21496-1
/// metadata and AV1 gain map are embedded via zenavif-serialize's tmap support.
/// Uses `zenmeta::gainmap` directly so this works without `jpeg-ultrahdr`.
#[cfg(feature = "avif-encode")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_with_precomputed_gainmap(
    pixel_data: &[u8],
    width: u32,
    height: u32,
    pixel_format: zenpixels::PixelFormat,
    quality: Option<f32>,
    effort: Option<u32>,
    codec_config: Option<&crate::config::CodecConfig>,
    gain_map_data: &[u8],
    gain_map_width: u32,
    gain_map_height: u32,
    gain_map_channels: u8,
    metadata: &zencodec::gainmap::GainMapMetadata,
    source_metadata: &zencodec::Metadata,
    limits: Option<&crate::Limits>,
    pulse: &crate::SharedPulse,
) -> crate::error::Result<crate::EncodeOutput> {
    use crate::{CodecError, ImageFormat};
    use enough::Stop as _;
    use whereat::{ResultAtExt, at_crate};

    pulse
        .check()
        .map_err(|r| whereat::at!(CodecError::Stopped(r)))?;
    if let Some(lim) = limits {
        lim.check_dimensions(width, height)
            .map_err(|e| whereat::at!(CodecError::LimitExceeded(alloc::format!("{e}"))))?;
        lim.check_dimensions(gain_map_width, gain_map_height)
            .map_err(|e| whereat::at!(CodecError::LimitExceeded(alloc::format!("{e}"))))?;
    }
    let expected_gm_bytes = (gain_map_width as usize)
        .checked_mul(gain_map_height as usize)
        .and_then(|n| n.checked_mul(gain_map_channels as usize))
        .ok_or_else(|| {
            whereat::at!(CodecError::InvalidInput(
                "gain map dimensions overflow".into()
            ))
        })?;
    if gain_map_data.len() != expected_gm_bytes {
        return Err(whereat::at!(CodecError::InvalidInput(alloc::format!(
            "gain map byte length {} does not match {}x{}x{}",
            gain_map_data.len(),
            gain_map_width,
            gain_map_height,
            gain_map_channels,
        ))));
    }

    // Step 1: Encode gain map pixels as a small AVIF to get AV1 bytes
    let gm_enc = zenavif::EncoderConfig::new(); // Default quality for gain map

    let gm_av1_data = match gain_map_channels {
        1 => {
            // Grayscale gain map — encode as grayscale AVIF
            let rgb_pixels: alloc::vec::Vec<rgb::Rgb<u8>> = gain_map_data
                .iter()
                .map(|&v| rgb::Rgb { r: v, g: v, b: v })
                .collect();
            let img = imgref::ImgVec::new(
                rgb_pixels,
                gain_map_width as usize,
                gain_map_height as usize,
            );
            let result = at_crate!(zenavif::encode_rgb8(
                img.as_ref(),
                &gm_enc,
                almost_enough::StopToken::new(pulse.clone()),
            ))
            .map_err_at(|e| CodecError::from_codec(ImageFormat::Avif, e))?;
            extract_av1_from_avif(&result.avif_file)?
        }
        3 => {
            // RGB gain map
            let rgb_pixels: &[rgb::Rgb<u8>] = bytemuck::cast_slice(gain_map_data);
            let img = imgref::Img::new(
                rgb_pixels,
                gain_map_width as usize,
                gain_map_height as usize,
            );
            let result = at_crate!(zenavif::encode_rgb8(
                img,
                &gm_enc,
                almost_enough::StopToken::new(pulse.clone())
            ))
            .map_err_at(|e| CodecError::from_codec(ImageFormat::Avif, e))?;
            extract_av1_from_avif(&result.avif_file)?
        }
        _ => {
            return Err(whereat::at!(CodecError::InvalidInput(alloc::format!(
                "gain map channels must be 1 or 3, got {gain_map_channels}"
            ))));
        }
    };

    // Step 2: Serialize ISO 21496-1 metadata in the AVIF tmap container format.
    let iso_metadata = zenmeta::gainmap::serialize_iso21496_metadata(
        metadata,
        zenmeta::gainmap::Iso21496Format::AvifTmap,
    )
    .map_err(|e| whereat::at!(CodecError::InvalidInput(alloc::format!("iso21496: {e}"))))?;

    // Step 3: Build the main encoder with gain map attached
    let mut enc = build_encoding(quality, effort, false, codec_config);
    enc = enc.with_gain_map(
        gm_av1_data,
        gain_map_width,
        gain_map_height,
        8, // bit depth
        iso_metadata,
    );

    // Step 4: Encode the base image through the normal trait path
    use zencodec::encode::{EncodeJob as _, Encoder as _};
    let mut job = enc
        .job()
        .with_unfiltered_metadata(zenmeta::metadata::filter(
            source_metadata,
            &zencodec::MetadataPolicy::PreserveExact,
        ));
    if let Some(lim) = limits {
        job = job.with_limits(crate::limits::to_resource_limits(lim));
    }
    job = job.with_pulse(pulse.clone());
    job = job.with_canvas_size(width, height);

    let encoder =
        at_crate!(job.encoder()).map_err_at(|e| CodecError::from_codec(ImageFormat::Avif, e))?;

    let stride = (width as usize)
        .checked_mul(pixel_format.layout().bytes_per_pixel())
        .ok_or_else(|| whereat::at!(CodecError::InvalidInput("pixel stride overflow".into())))?;
    let view = at_crate!(zenpixels::PixelView::new(
        pixel_data,
        width,
        height,
        stride,
        &pixel_format,
    ))
    .map_err_at(|e| CodecError::InvalidInput(alloc::format!("pixel view: {e}")))?;

    let (_, adapted) = at_crate!(zenpixels_convert::OutputPlan::adapt_for_encode(
        view,
        &zenpixels::ColorOrigin::assumed(),
        zenavif::AvifEncoderConfig::supported_pixel_formats(),
        &zenpixels_convert::ConvertPolicy::permissive()
            .with_accelerators(crate::DEFAULT_ACCELERATORS),
        zenpixels::PeakSource::Declared,
        zenpixels_convert::OutputSignaling::Strip,
    ))
    .map_err_at(|e| CodecError::InvalidInput(alloc::format!("pixel format: {e}")))?;

    at_crate!(encoder.encode(adapted.pixels().as_view()))
        .map_err_at(|e| CodecError::from_codec(ImageFormat::Avif, e))
}

/// Extract the primary item's AV1 data from an AVIF file.
#[cfg(feature = "avif-encode")]
fn extract_av1_from_avif(avif_data: &[u8]) -> crate::error::Result<alloc::vec::Vec<u8>> {
    use crate::CodecError;
    use whereat::at;

    // zenavif_parse returns plain errors (not At<E>), so at!() creates the trace here.
    let parser = zenavif_parse::AvifParser::from_bytes(avif_data).map_err(|e| {
        at!(CodecError::InvalidInput(alloc::format!(
            "parse gain map AVIF: {e}"
        )))
    })?;
    let primary = parser
        .primary_data()
        .map_err(|e| at!(CodecError::InvalidInput(alloc::format!("extract AV1: {e}"))))?;
    Ok(primary.to_vec())
}

#[cfg(all(test, feature = "avif-encode"))]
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
    fn auxiliary_gain_map_observes_deadline_before_base_adaptation() {
        for channels in [1usize, 3] {
            let gm_data = vec![128u8; 8 * 8 * channels];
            // Deliberately invalid base storage: a timeout must arrive before
            // reaching base pixel adaptation.
            let error = encode_with_precomputed_gainmap(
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
                    error.error(),
                    crate::CodecError::Stopped(StopReason::TimedOut)
                ) || matches!(
                    zencodec::find_cause::<zenavif::Error>(&error),
                    Some(zenavif::Error::Cancelled(StopReason::TimedOut))
                ),
                "channel count {channels}: {error:?}"
            );
        }
    }
}
