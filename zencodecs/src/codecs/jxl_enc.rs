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
/// output JXL file contains a `jhgm` container box.
#[cfg(all(
    feature = "jxl-encode",
    feature = "jxl-decode",
    feature = "jpeg-ultrahdr"
))]
#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_with_precomputed_gainmap(
    pixel_data: &[u8],
    width: u32,
    height: u32,
    pixel_format: zenpixels::PixelFormat,
    quality: Option<f32>,
    effort: Option<u32>,
    codec_config: Option<&CodecConfig>,
    gain_map: &crate::gainmap::GainMap,
    metadata: &crate::gainmap::GainMapMetadata,
    source_metadata: &zencodec::Metadata,
    pulse: &crate::SharedPulse,
) -> crate::error::Result<crate::encode::EncodeOutput> {
    use imgref::{Img, ImgExt as _};
    use rgb::{Gray, Rgb};
    use whereat::at;
    use zencodec::ImageFormat;
    use zenjxl::GainMapBundle;

    let _ = pulse; // JXL encoder doesn't support cancellation yet

    // 2. Encode the gain map as a bare JXL codestream (lossless for quality)
    let lossless_config = zenjxl::LosslessConfig::default();
    let gain_map_codestream = match gain_map.channels {
        1 => {
            let gray_pixels: &[Gray<u8>] = bytemuck::cast_slice(&gain_map.data);
            let img = Img::new(
                gray_pixels,
                gain_map.width as usize,
                gain_map.height as usize,
            );
            zenjxl::encode_gray8_lossless(img.as_ref(), &lossless_config)
                .map_err(|e| at!(crate::CodecError::from_codec(ImageFormat::Jxl, e)))?
        }
        3 => {
            let rgb_pixels: &[Rgb<u8>] = bytemuck::cast_slice(&gain_map.data);
            let img = Img::new(
                rgb_pixels,
                gain_map.width as usize,
                gain_map.height as usize,
            );
            zenjxl::encode_rgb8_lossless(img.as_ref(), &lossless_config)
                .map_err(|e| at!(crate::CodecError::from_codec(ImageFormat::Jxl, e)))?
        }
        _ => {
            return Err(at!(crate::CodecError::InvalidInput(alloc::format!(
                "gain map channels must be 1 or 3, got {}",
                gain_map.channels,
            ))));
        }
    };

    // 3. Serialize ISO 21496-1 metadata. The jhgm box carries the bare ISO
    // payload (`minimum_version(u16)` prefix — no URN, no extra version byte).
    let iso_bytes = zenjpeg::ultrahdr::serialize_iso21496_fmt(
        metadata,
        zenjpeg::ultrahdr::Iso21496Format::JxlJhgm,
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
    let job = enc
        .job()
        .with_pulse(pulse.clone())
        .with_unfiltered_metadata(zenmeta::metadata::filter(
            source_metadata,
            &zencodec::MetadataPolicy::PreserveExact,
        ));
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
