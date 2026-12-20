//! Encoding — render native `MaterializedSource` buffers to compressed image
//! formats via `zencodecs` while honoring `ExportModel` (`hdr_mode`, `colorspace`,
//! `transfer_function`, `bit_depth`, `metadata_policy`) and `DisplayModel` (`zentone 0.3` AgX).

use crate::model::display::DisplayModel;
use crate::model::export::{
    ColorspaceTarget, ExportModel, GamutHandling, HdrMode, MetadataKind, MetadataPolicy,
    TransferFunction,
};
use zenpipe::Source;
use zenpipe::sources::MaterializedSource;

/// Result of encoding pixels to a specific format.
pub struct EncodeResult {
    pub data: Vec<u8>,
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
}

/// Parse a format string into a zencodecs ImageFormat.
#[cfg(feature = "encode")]
fn parse_image_format(format: &str) -> Result<zencodec::ImageFormat, String> {
    match format {
        "jpeg" | "jpg" => Ok(zencodec::ImageFormat::Jpeg),
        "webp" => Ok(zencodec::ImageFormat::WebP),
        "png" => Ok(zencodec::ImageFormat::Png),
        "gif" => Ok(zencodec::ImageFormat::Gif),
        "jxl" => Ok(zencodec::ImageFormat::Jxl),
        "avif" => Ok(zencodec::ImageFormat::Avif),
        _ => Err(format!("Unsupported format: {format}")),
    }
}

/// Filter metadata according to `MetadataPolicy`.
#[cfg(feature = "encode")]
pub(crate) fn filter_metadata(
    meta: Option<&zencodec::Metadata>,
    policy: &MetadataPolicy,
    strip_hdr_cicp: bool,
) -> Option<zencodec::Metadata> {
    let src = meta?;
    let mut out = src.clone();
    if !policy.preserves(MetadataKind::Exif) {
        out.exif = None;
    }
    if !policy.preserves(MetadataKind::Icc) {
        out.icc_profile = None;
    }
    if !policy.preserves(MetadataKind::Xmp) {
        out.xmp = None;
    }
    if !policy.preserves(MetadataKind::Cicp) || strip_hdr_cicp {
        out.cicp = None;
        out.content_light_level = None;
        out.mastering_display = None;
    }
    Some(out)
}

#[cfg(feature = "encode")]
fn format_supports_hdr(fmt: zencodec::ImageFormat) -> bool {
    matches!(
        fmt,
        zencodec::ImageFormat::Png | zencodec::ImageFormat::Avif | zencodec::ImageFormat::Jxl
    )
}

#[cfg(feature = "encode")]
fn format_supports_16bit(fmt: zencodec::ImageFormat) -> bool {
    matches!(
        fmt,
        zencodec::ImageFormat::Png | zencodec::ImageFormat::Avif | zencodec::ImageFormat::Jxl
    )
}

/// Encode a rendered native `MaterializedSource` honoring `ExportModel` & `DisplayModel`.
#[cfg(feature = "encode")]
pub(crate) fn encode_rendered_source(
    mat: &MaterializedSource,
    export: &ExportModel,
    display: &DisplayModel,
    format: &str,
    options: &serde_json::Value,
    metadata: Option<&zencodec::Metadata>,
) -> Result<EncodeResult, String> {
    use zenpixels::{
        AlphaMode, ColorSpace, DiffuseWhite, PixelBuf, PixelFormat, PixelView, Primaries,
        SampleLayout, SignalRange, Transfer,
    };
    use zenpixels_convert::{ConvertPolicy, GamutPolicy, PixelPlan};

    let image_format = parse_image_format(format)?;
    let cs = zencodecs::bundles::lcms_color_services();
    let src_fmt = mat.format();
    let src_is_hdr = src_fmt.color().is_hdr();
    let has_alpha = src_fmt.layout().order().has_alpha_slot();

    let src_view = PixelView::new(
        mat.data(),
        mat.width(),
        mat.height(),
        mat.stride(),
        &src_fmt,
    )
    .map_err(|e| format!("PixelView: {e}"))?;

    // Decide whether we must tone-map to SDR before encoding.
    let force_sdr = matches!(export.hdr_mode, HdrMode::Strip | HdrMode::Tonemap)
        || (src_is_hdr
            && !format_supports_hdr(image_format)
            && export.hdr_mode != HdrMode::Reconstruct);

    // Optional ISO 21496-1 gain-map split for HDR -> JPEG/AVIF when HdrMode::Reconstruct is requested.
    let mut split_gainmap: Option<(
        PixelBuf,
        zencodecs::gainmap::GainMap,
        zencodecs::gainmap::GainMapMetadata,
    )> = None;
    if src_is_hdr
        && export.hdr_mode == HdrMode::Reconstruct
        && matches!(
            image_format,
            zencodec::ImageFormat::Jpeg | zencodec::ImageFormat::Avif
        )
    {
        if let Ok(split) = split_hdr_to_ultrahdr(&src_view, &cs) {
            split_gainmap = Some(split);
        }
    }

    let prepared_buf: PixelBuf = if let Some((base_sdr, _, _)) = split_gainmap.as_ref() {
        base_sdr.clone()
    } else if force_sdr && (src_is_hdr || display.effective_method(false).is_some()) {
        let mut export_disp = display.clone();
        if export.colorspace == ColorspaceTarget::DisplayP3 {
            export_disp.canvas_color_space = "display_p3".into();
        } else if export.colorspace == ColorspaceTarget::Srgb {
            export_disp.canvas_color_space = "srgb".into();
        }
        let tm = export_disp
            .to_zencodecs_tonemap(true, None)
            .or_else(|| export_disp.to_zencodecs_tonemap(true, Some("agx_default")))
            .ok_or_else(|| "failed to build export tone map".to_string())?;
        zencodecs::tonemap_agx::render_view_with_tonemap(src_view, &tm, &cs)
            .map_err(|e| format!("export tone-map: {e}"))?
    } else {
        // Resolve target primaries, transfer, and bit depth.
        let want_16 = (export.bit_depth == 16
            || (export.bit_depth == 0
                && matches!(
                    src_fmt.layout().sample(),
                    zenpixels::SampleType::U16 | zenpixels::SampleType::F32
                )))
            && format_supports_16bit(image_format);

        let target_primaries = match export.colorspace {
            ColorspaceTarget::Srgb => Primaries::Bt709,
            ColorspaceTarget::DisplayP3 => Primaries::DisplayP3,
            ColorspaceTarget::Rec2020 => Primaries::Bt2020,
            ColorspaceTarget::Auto => match src_fmt.color().primaries().unwrap_or(Primaries::Bt709)
            {
                Primaries::Unknown => Primaries::Bt709,
                p => p,
            },
        };
        let target_transfer = match (export.colorspace, export.transfer_function) {
            (ColorspaceTarget::Rec2020, TransferFunction::Pq)
                if format_supports_hdr(image_format) =>
            {
                Transfer::Pq
            }
            (ColorspaceTarget::Rec2020, TransferFunction::Hlg)
                if format_supports_hdr(image_format) =>
            {
                Transfer::Hlg(zenpixels::HlgMode::Scene)
            }
            (_, TransferFunction::Auto) if src_is_hdr && format_supports_hdr(image_format) => {
                src_fmt.color().transfer().unwrap_or(Transfer::Srgb)
            }
            _ => Transfer::Srgb,
        };
        let layout = match (want_16, has_alpha) {
            (true, true) => SampleLayout::RGBA16,
            (true, false) => SampleLayout::RGB16,
            (false, true) => SampleLayout::RGBA8,
            (false, false) => SampleLayout::RGB8,
        };
        let alpha = if has_alpha {
            AlphaMode::Straight
        } else {
            AlphaMode::None
        };
        let dst_cs = ColorSpace::rgb(
            target_primaries,
            target_transfer,
            SignalRange::Full,
            alpha,
            if target_transfer == Transfer::Pq {
                Some(DiffuseWhite::BT2408)
            } else {
                None
            },
        );
        let dst_fmt = PixelFormat::new(layout, dst_cs).unwrap_or(PixelFormat::RGBA8_SRGB);
        let gamut_policy = match export.gamut_handling {
            GamutHandling::Perceptual => GamutPolicy::SoftCompress,
            GamutHandling::RelativeColorimetric | GamutHandling::AbsoluteColorimetric => {
                GamutPolicy::Clip
            }
        };
        let policy = ConvertPolicy::canvas_render()
            .with_accelerators(zenpipe::format::DEFAULT_ACCELERATORS)
            .with_color_services(&cs)
            .with_gamut(gamut_policy);
        PixelPlan::convert(&src_view, dst_fmt, &policy)
            .map_err(|e| format!("export pixel conversion: {e}"))?
    };

    let quality = options
        .get("quality")
        .and_then(|v| v.as_f64())
        .map(|q| q as f32);
    let effort = options
        .get("effort")
        .and_then(|v| v.as_u64())
        .map(|e| e as u32);
    let lossless = options
        .get("lossless")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);

    let strip_hdr_cicp = force_sdr || !prepared_buf.format().color().is_hdr();
    let filtered_meta = filter_metadata(metadata, &export.metadata_policy, strip_hdr_cicp);

    let mut req = zencodecs::EncodeRequest::new(image_format).with_lossless(lossless);
    if let Some(q) = quality {
        req = req.with_quality(q);
    }
    if let Some(e) = effort {
        req = req.with_effort(e);
    }
    if let Some(ref meta) = filtered_meta {
        req = req.with_metadata(meta.clone());
    }
    if let Some((_, ref gm, ref gm_meta)) = split_gainmap {
        req = req.with_gain_map(zencodecs::gainmap::GainMapSource::Precomputed {
            gain_map: gm,
            metadata: gm_meta,
        });
    }

    let output = req
        .encode(prepared_buf.as_view())
        .map_err(|e| format!("{format} encode: {e}"))?;
    let mime = image_format.mime_type();
    Ok(EncodeResult {
        data: output.into_vec(),
        mime,
        width: prepared_buf.width(),
        height: prepared_buf.height(),
    })
}

/// Split an HDR `PixelView` into an SDR RGB8 base + ISO 21496-1 `GainMap` via `zentone 0.3`.
#[cfg(feature = "encode")]
fn split_hdr_to_ultrahdr(
    view: &zenpixels::PixelView<'_>,
    cs: &zenpixels_convert::ColorServices,
) -> Result<
    (
        zenpixels::PixelBuf,
        zencodecs::gainmap::GainMap,
        zencodecs::gainmap::GainMapMetadata,
    ),
    String,
> {
    use zenpixels::{
        AlphaMode, ColorSpace, DiffuseWhite, Nits, PixelBuf, PixelFormat, PlaneFormat, PlaneRole,
        PlaneViewMut, Primaries, SampleLayout, SampleType, SignalRange, Transfer,
    };
    use zenpixels_convert::{ConvertPolicy, PixelPlan};
    use zentone::gainmap::{LumaGainMapSplitter, SplitConfig, SplitStats};

    let w = view.width();
    let h = view.height();
    let lin_fmt = PixelFormat::new(
        SampleLayout::RGBF32,
        ColorSpace::rgb(
            Primaries::Bt709,
            Transfer::Linear,
            SignalRange::Full,
            AlphaMode::None,
            Some(DiffuseWhite::BT2408),
        ),
    )
    .map_err(|e| format!("split linear fmt: {e}"))?;
    let to_lin = ConvertPolicy::working_linear()
        .with_accelerators(zenpipe::format::DEFAULT_ACCELERATORS)
        .with_color_services(cs);
    let hdr_lin = PixelPlan::convert(view, lin_fmt.clone(), &to_lin)
        .map_err(|e| format!("split lin: {e}"))?;

    let mut sdr_lin =
        PixelBuf::new_raw_zeroed(w, h, lin_fmt).map_err(|e| format!("sdr buf: {e}"))?;
    let mut gain_f32 = vec![0.0_f32; (w as usize) * (h as usize)];
    let gain_fmt = PlaneFormat::new(PlaneRole::Y, SampleType::F32);
    let mut gain_plane = PlaneViewMut::from_samples(&mut gain_f32, w, h, gain_fmt)
        .map_err(|e| format!("gain plane: {e}"))?;

    let curve = zentone::Bt2408::new(
        Nits::new_positive_or_panic(1000.0),
        Nits::new_positive_or_panic(203.0),
    );
    let splitter =
        LumaGainMapSplitter::new(curve, SplitConfig::new().with_primaries(Primaries::Bt709));
    let mut stats = SplitStats::default();
    splitter
        .split_view(
            &hdr_lin.as_view(),
            &mut sdr_lin.as_view_mut(),
            &mut gain_plane,
            &mut stats,
        )
        .map_err(|e| format!("gainmap split: {e}"))?;

    let min_g = stats.observed_min_log2().min(0.0);
    let max_g = stats.observed_max_log2().max(min_g + 0.01);
    let inv_span = 1.0 / (max_g - min_g);
    let gm_u8: Vec<u8> = gain_f32
        .iter()
        .map(|&g| (((g - min_g) * inv_span).clamp(0.0, 1.0) * 255.0 + 0.5) as u8)
        .collect();

    let to_srgb = ConvertPolicy::canvas_render()
        .with_accelerators(zenpipe::format::DEFAULT_ACCELERATORS)
        .with_color_services(cs);
    let sdr_u8 = PixelPlan::convert(&sdr_lin.as_view(), PixelFormat::RGB8_SRGB, &to_srgb)
        .map_err(|e| format!("sdr u8: {e}"))?;

    let gm = zencodecs::gainmap::GainMap {
        data: gm_u8,
        width: w,
        height: h,
        channels: 1,
    };
    let gm_meta = zencodecs::gainmap::GainMapMetadata::sdr_to_hdr_stops(max_g.max(0.1))
        .ok_or_else(|| "invalid gain map headroom".to_string())?;

    Ok((sdr_u8, gm, gm_meta))
}

/// Legacy RGBA8 sRGB encode entry point (retained for direct callers).
#[cfg(feature = "encode")]
#[allow(dead_code)]
pub(crate) fn encode_pixels(
    rgba_data: &[u8],
    width: u32,
    height: u32,
    format: &str,
    options: &serde_json::Value,
    metadata: Option<&zencodec::Metadata>,
) -> Result<EncodeResult, String> {
    let mat = MaterializedSource::from_data(
        rgba_data.to_vec(),
        width,
        height,
        zenpixels::formats::RGBA8_SRGB.clone(),
    );
    encode_rendered_source(
        &mat,
        &ExportModel::default(),
        &DisplayModel::default(),
        format,
        options,
        metadata,
    )
}
