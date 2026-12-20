use super::*;

/// Convert a [`PixelView`] to `target` using frozen [`ColorServices`] (`CmsChoice::StrictNoIcc`
/// refuses arbitrary ICC conversions cleanly with [`Failure::MissingCms`]).
pub(super) fn convert_pixel_view_with_src_format(
    src: PixelView<'_>,
    src_fmt: &PixelFormat,
    target: PixelFormat,
    eff: &mut EffectiveRun,
    report: &mut RouteReport,
) -> EngineResult<PixelBuf> {
    let policy = ConvertPolicy::codec_fit()
        .with_accelerators(crate::DEFAULT_ACCELERATORS)
        .with_source_claims(src.attached_claims())
        .with_color_services(&eff.color_services);
    if let CmsChoice::Use(binding) = eff.color_services.cms_choice() {
        report.cms_id = Some(binding.id().to_string());
        eff.trace_event(SelectionEvent::CmsUsed {
            id: binding.id().to_string(),
            revision: binding.revision().to_string(),
        });
    }

    let row_plan = RowPlan::build(src_fmt, &target, &policy, None).map_err(|e| {
        let failure = if matches!(eff.color_services.cms_choice(), CmsChoice::StrictNoIcc) {
            Failure::MissingCms
        } else {
            Failure::UnsupportedEffect
        };
        at!(EngineError::simple(
            Stage::Prepare,
            failure,
            "row conversion plan could not be built",
        )
        .with_cause(e))
    })?;

    let width = src.width();
    let height = src.height();
    let bpp = target.layout().bytes_per_pixel();
    let stride = (width as usize).checked_mul(bpp).ok_or_else(|| {
        at!(EngineError::simple(
            Stage::Prepare,
            Failure::ResourceLimit,
            "stride overflow"
        ))
    })?;
    let total = stride.checked_mul(height as usize).ok_or_else(|| {
        at!(EngineError::simple(
            Stage::Prepare,
            Failure::ResourceLimit,
            "buffer size overflow"
        ))
    })?;

    let mut dst = vec![0u8; total];
    for y in 0..height {
        if y & 63 == 0 {
            eff.check_stop(Stage::Execute)?;
        }
        let src_row = src.row(y);
        let dst_row = &mut dst[(y as usize) * stride..(y as usize + 1) * stride];
        row_plan.convert_row(src_row, dst_row, width).map_err(|e| {
            at!(EngineError::simple(
                Stage::Execute,
                Failure::BackendFailure,
                "row conversion failed",
            )
            .with_cause(e))
        })?;
    }

    PixelBuf::from_bytes(dst, width, height, target).map_err(|e| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::BackendFailure,
            "converted pixel buffer validation failed",
        )
        .with_cause(e))
    })
}

pub(super) fn bake_orientation_pixels(
    view: PixelView<'_>,
    orientation: Orientation,
    eff: &EffectiveRun,
) -> EngineResult<PixelBuf> {
    eff.check_stop(Stage::Execute)?;
    let (sw, sh) = (view.width(), view.height());
    let (dw, dh) = orientation.output_dimensions(sw, sh);
    let bpp = view.format().layout().bytes_per_pixel();
    let dst_stride = (dw as usize).checked_mul(bpp).ok_or_else(|| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::ResourceLimit,
            "orientation bake stride overflow",
        ))
    })?;
    let total = dst_stride.checked_mul(dh as usize).ok_or_else(|| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::ResourceLimit,
            "orientation bake buffer overflow",
        ))
    })?;
    let mut dst = Vec::new();
    dst.try_reserve_exact(total).map_err(|_| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::ResourceLimit,
            "orientation bake allocation failed",
        ))
    })?;
    dst.resize(total, 0u8);
    for sy in 0..sh {
        if sy & 63 == 0 {
            eff.check_stop(Stage::Execute)?;
        }
        let srow = view.row(sy);
        for sx in 0..sw {
            let (dx, dy) = orientation.map_pixel_coordinates((sx, sy), (sw, sh));
            let s0 = (sx as usize) * bpp;
            let d0 = (dy as usize) * dst_stride + (dx as usize) * bpp;
            dst[d0..d0 + bpp].copy_from_slice(&srow[s0..s0 + bpp]);
        }
    }
    eff.check_stop(Stage::Execute)?;
    PixelBuf::from_bytes(dst, dw, dh, view.format().clone()).map_err(|e| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::BackendFailure,
            "orientation bake PixelBuf construction failed",
        )
        .with_cause(e))
    })
}

pub(super) fn calibrated_aim_seed(target: &MetricTarget) -> f32 {
    match target.metric {
        Metric::Ssimulacra2 => target.value.clamp(10.0, 99.0),
        Metric::ZensimA | Metric::ZensimB => target.value.clamp(10.0, 99.0),
        Metric::ButteraugliMax => (100.0 - target.value * 12.0).clamp(15.0, 98.0),
    }
}

/// Validate both [`PixelView::hdr`] sideband HDR signaling and [`PixelFormat`] SDR eligibility.
pub(super) fn validate_sdr_verify_view(view: &PixelView<'_>, role: &str) -> EngineResult<()> {
    if !view.hdr().is_empty() {
        return Err(at!(EngineError::simple(
            Stage::Admit,
            Failure::UnsupportedEffect,
            alloc::format!("Coding::Verify refuses PixelView HDR metadata on {role}"),
        )));
    }
    validate_sdr_verify_interpretation(view.format(), role)
}

/// Parse an optional ICC v4.4 `cicp` tag directly from structurally validated ICC bytes
/// (works in both `cms` and `no_std` builds without relying on external CMS parsing).
pub(super) fn parse_icc_embedded_cicp(icc: &[u8]) -> Option<(u8, u8, u8, bool)> {
    if icc.len() < 132 {
        return None;
    }
    let declared_size = u32::from_be_bytes([icc[0], icc[1], icc[2], icc[3]]) as usize;
    let limit = declared_size.min(icc.len());
    let tag_count = u32::from_be_bytes([icc[128], icc[129], icc[130], icc[131]]) as usize;
    let table_end = tag_count.checked_mul(12)?.checked_add(132)?;
    if table_end > limit {
        return None;
    }
    for i in 0..tag_count {
        let base = 132 + i * 12;
        if &icc[base..base + 4] != b"cicp" {
            continue;
        }
        let off = u32::from_be_bytes([icc[base + 4], icc[base + 5], icc[base + 6], icc[base + 7]])
            as usize;
        let len = u32::from_be_bytes([icc[base + 8], icc[base + 9], icc[base + 10], icc[base + 11]])
            as usize;
        if len >= 12
            && off >= table_end
            && off.checked_add(len).is_some_and(|end| end <= limit)
            && &icc[off..off + 4] == b"cicp"
        {
            return Some((
                icc[off + 8],
                icc[off + 9],
                icc[off + 10],
                icc[off + 11] != 0,
            ));
        }
    }
    None
}

/// Structurally validate ICC profile bytes and verify they describe a full-range RGB/Gray SDR space.
pub(super) fn validate_sdr_icc_bytes(icc: &[u8], role: &str) -> EngineResult<()> {
    if let Err(e) = zenpixels::validate_icc_structure(icc) {
        return Err(at!(EngineError::simple(
            Stage::Admit,
            Failure::InvalidData,
            alloc::format!(
                "Coding::Verify refuses structurally invalid ICC profile on {role}: {e}"
            ),
        )));
    }
    match zenpixels::IccColorSpace::from_icc(icc) {
        Some(zenpixels::IccColorSpace::Rgb | zenpixels::IccColorSpace::Gray) => {}
        Some(_) => {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::UnsupportedEffect,
                alloc::format!("Coding::Verify refuses non-RGB/Gray ICC profile on {role}"),
            )));
        }
        None => {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::InvalidData,
                alloc::format!(
                    "Coding::Verify refuses unrecognized ICC profile color space on {role}"
                ),
            )));
        }
    }
    // Check embedded ICC v4.4 `cicp` tag directly in ALL feature builds (including without `cms`).
    if let Some((_primaries, tf, _matrix, full_range)) = parse_icc_embedded_cicp(icc) {
        if tf == 16 || tf == 18 {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::UnsupportedEffect,
                alloc::format!(
                    "Coding::Verify refuses HDR ICC embedded CICP transfer {tf} on {role}"
                ),
            )));
        }
        if tf == 8 || tf == 2 || tf == 0 {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::UnsupportedEffect,
                alloc::format!(
                    "Coding::Verify refuses ambiguous/linear/unspecified ICC CICP transfer {tf} on {role}"
                ),
            )));
        }
        if !full_range {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::UnsupportedEffect,
                alloc::format!("Coding::Verify requires full-range SDR ICC CICP on {role}"),
            )));
        }
    }
    #[cfg(not(feature = "cms"))]
    {
        Err(at!(EngineError::simple(
            Stage::Admit,
            Failure::MissingCms,
            alloc::format!(
                "Coding::Verify requires the cms feature to validate and transform embedded ICC profiles on {role}"
            ),
        )))
    }
    #[cfg(feature = "cms")]
    {
        let profile = lcms::api::Profile::open(icc).map_err(|e| {
            at!(EngineError::simple(
                Stage::Admit,
                Failure::InvalidData,
                alloc::format!("Coding::Verify refuses malformed ICC profile on {role}: {e:?}"),
            ))
        })?;
        match profile.color_space() {
            lcms::api::ColorSpace::Rgb | lcms::api::ColorSpace::Gray => {}
            other => {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnsupportedEffect,
                    alloc::format!(
                        "Coding::Verify refuses non-RGB/Gray ICC data space {other:?} on {role}"
                    ),
                )));
            }
        }
        if let Some(cicp) = zenpixels::Cicp::from_icc(icc) {
            let tf = cicp.transfer_characteristics;
            if tf == 16 || tf == 18 {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnsupportedEffect,
                    alloc::format!(
                        "Coding::Verify refuses HDR ICC embedded CICP transfer {tf} on {role}"
                    ),
                )));
            }
            if tf == 8 || tf == 2 || tf == 0 {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnsupportedEffect,
                    alloc::format!(
                        "Coding::Verify refuses ambiguous/linear/unspecified ICC CICP transfer {tf} on {role}"
                    ),
                )));
            }
            if !cicp.full_range {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnsupportedEffect,
                    alloc::format!("Coding::Verify requires full-range SDR ICC CICP on {role}"),
                )));
            }
        }
        Ok(())
    }
}

/// Validate that `fmt` carries a known, full-packed, full-range SDR color interpretation
/// before allowing any `Coding::Verify` format-equality shortcut or conversion.
pub(super) fn validate_sdr_verify_interpretation(
    fmt: &PixelFormat,
    role: &str,
) -> EngineResult<()> {
    if fmt.layout().packing() != BitPacking::Full {
        return Err(at!(EngineError::simple(
            Stage::Admit,
            Failure::UnsupportedEffect,
            alloc::format!("Coding::Verify {role} must use full-packed pixel layout"),
        )));
    }
    if fmt.color().is_hdr() {
        return Err(at!(EngineError::simple(
            Stage::Admit,
            Failure::UnsupportedEffect,
            alloc::format!("Coding::Verify is qualified for still SDR images only ({role} is HDR)"),
        )));
    }
    match &fmt.color() {
        ColorSpace::Rgb {
            transfer,
            range,
            alpha,
            diffuse_white: white,
            ..
        }
        | ColorSpace::RgbCustom {
            transfer,
            range,
            alpha,
            diffuse_white: white,
            ..
        } => {
            if fmt.color().primaries() == Some(zenpixels::Primaries::Unknown) {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnknownInterpretation,
                    alloc::format!("Coding::Verify refuses unknown RGB primaries on {role}"),
                )));
            }
            if *transfer == Transfer::Unknown {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnknownInterpretation,
                    alloc::format!("Coding::Verify refuses unknown transfer on {role}"),
                )));
            }
            if matches!(transfer, Transfer::Pq | Transfer::Hlg(_)) {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnsupportedEffect,
                    alloc::format!("Coding::Verify refuses HDR transfer on SDR {role}"),
                )));
            }
            if *range != SignalRange::Full {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnsupportedEffect,
                    alloc::format!("Coding::Verify requires full-range SDR pixels on {role}"),
                )));
            }
            if white.is_some() {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnsupportedEffect,
                    alloc::format!("Coding::Verify refuses HDR DiffuseWhite anchor on SDR {role}"),
                )));
            }
            if *alpha == AlphaMode::Premultiplied {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnsupportedEffect,
                    alloc::format!(
                        "Coding::Verify requires straight/opaque alpha (or AlphaPolicy::FlattenSrgb) on {role}"
                    ),
                )));
            }
            Ok(())
        }
        ColorSpace::Gray {
            transfer,
            range,
            alpha,
            diffuse_white: white,
            ..
        } => {
            if *transfer == Transfer::Unknown {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnknownInterpretation,
                    alloc::format!("Coding::Verify refuses unknown grayscale transfer on {role}"),
                )));
            }
            if matches!(transfer, Transfer::Pq | Transfer::Hlg(_))
                || *range != SignalRange::Full
                || white.is_some()
                || *alpha == AlphaMode::Premultiplied
            {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnsupportedEffect,
                    alloc::format!(
                        "Coding::Verify refuses unsupported grayscale SDR interpretation on {role}"
                    ),
                )));
            }
            Ok(())
        }
        ColorSpace::Icc {
            profile,
            color_channels,
            alpha,
            ..
        } => {
            if !matches!(*color_channels, 1 | 3) {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnsupportedEffect,
                    alloc::format!(
                        "Coding::Verify refuses {color_channels}-channel ICC color space on {role}"
                    ),
                )));
            }
            if *alpha == AlphaMode::Premultiplied {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnsupportedEffect,
                    alloc::format!("Coding::Verify refuses premultiplied ICC alpha on {role}"),
                )));
            }
            validate_sdr_icc_bytes(profile, role)
        }
        _ => Err(at!(EngineError::simple(
            Stage::Admit,
            Failure::UnsupportedEffect,
            alloc::format!(
                "Coding::Verify requires RGB, Gray, or SDR ICC interpretation on {role}"
            ),
        ))),
    }
}

/// Returns `true` if `view` has meaningful alpha (`Straight` or `Premultiplied`) AND
/// at least one pixel has a non-opaque alpha value.
pub(super) fn pixel_view_has_translucent_alpha(
    view: &PixelView<'_>,
    eff: &EffectiveRun,
) -> EngineResult<bool> {
    let fmt = view.format();
    if !matches!(
        fmt.color().alpha(),
        AlphaMode::Straight | AlphaMode::Premultiplied
    ) {
        return Ok(false);
    }
    let (w, h) = (view.width() as usize, view.height());
    match fmt.layout() {
        SampleLayout::RGBA8 | SampleLayout::BGRA8 => {
            for y in 0..h {
                if y & 63 == 0 {
                    eff.check_stop(Stage::Admit)?;
                }
                let row = view.row(y);
                for px in row[..w * 4].as_chunks::<4>().0 {
                    if px[3] != 255 {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        }
        SampleLayout::GRAYA8 => {
            for y in 0..h {
                if y & 63 == 0 {
                    eff.check_stop(Stage::Admit)?;
                }
                let row = view.row(y);
                for px in row[..w * 2].as_chunks::<2>().0 {
                    if px[1] != 255 {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        }
        SampleLayout::RGBA16 => {
            for y in 0..h {
                if y & 63 == 0 {
                    eff.check_stop(Stage::Admit)?;
                }
                let row = view.row(y);
                for px in row[..w * 8].as_chunks::<8>().0 {
                    if u16::from_ne_bytes([px[6], px[7]]) != u16::MAX {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        }
        SampleLayout::RGBAF32 => {
            for y in 0..h {
                if y & 63 == 0 {
                    eff.check_stop(Stage::Admit)?;
                }
                let row = view.row(y);
                for px in row[..w * 16].as_chunks::<16>().0 {
                    let a = f32::from_ne_bytes([px[12], px[13], px[14], px[15]]);
                    if !a.is_finite() || a.to_bits() != 1.0_f32.to_bits() {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        }
        _ => Ok(true),
    }
}

/// Composite an alpha-bearing SDR view (honoring its resolved authoritative `src_fmt`) onto an
/// sRGB matte color in linear light, emitting opaque [`PixelFormat::RGB8_SRGB`].
pub(super) fn flatten_alpha_onto_srgb_matte(
    src: PixelView<'_>,
    src_fmt: &PixelFormat,
    matte: [u8; 3],
    eff: &mut EffectiveRun,
    report: &mut RouteReport,
) -> EngineResult<PixelBuf> {
    // Premultiplied + arbitrary ICC: CMS backends require straight alpha, so unpremultiply
    // into F32 within the source ICC space before converting row-by-row to linear sRGB.
    if src_fmt.color().alpha() == AlphaMode::Premultiplied
        && matches!(src_fmt.color(), ColorSpace::Icc { .. })
    {
        return flatten_premultiplied_icc_onto_srgb_matte(src, src_fmt, matte, eff, report);
    }

    let rgba_buf: Option<PixelBuf>;
    let rgba_view = if *src_fmt == PixelFormat::RGBA8_SRGB {
        src.reborrow()
    } else {
        let b =
            convert_pixel_view_with_src_format(src, src_fmt, PixelFormat::RGBA8_SRGB, eff, report)?;
        rgba_buf = Some(b);
        rgba_buf.as_ref().expect("just set").as_view()
    };

    let (w, h) = (rgba_view.width(), rgba_view.height());
    let stride = (w as usize).checked_mul(3).ok_or_else(|| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::ResourceLimit,
            "matte flatten stride overflow",
        ))
    })?;
    let total = stride.checked_mul(h as usize).ok_or_else(|| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::ResourceLimit,
            "matte flatten buffer overflow",
        ))
    })?;
    let mut out = Vec::new();
    out.try_reserve_exact(total).map_err(|_| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::ResourceLimit,
            "matte flatten allocation failed",
        ))
    })?;
    out.resize(total, 0u8);

    let bg_lin = [
        linear_srgb::default::srgb_u8_to_linear(matte[0]),
        linear_srgb::default::srgb_u8_to_linear(matte[1]),
        linear_srgb::default::srgb_u8_to_linear(matte[2]),
    ];
    for y in 0..h {
        if y & 63 == 0 {
            eff.check_stop(Stage::Execute)?;
        }
        let srow = rgba_view.row(y);
        let drow = &mut out[(y as usize) * stride..(y as usize + 1) * stride];
        for x in 0..(w as usize) {
            let sp = &srow[x * 4..x * 4 + 4];
            let dp = &mut drow[x * 3..x * 3 + 3];
            let a = sp[3];
            if a == 255 {
                dp.copy_from_slice(&sp[..3]);
            } else if a == 0 {
                dp.copy_from_slice(&matte);
            } else {
                let af = f32::from(a) * (1.0 / 255.0);
                let inv_a = 1.0 - af;
                for c in 0..3 {
                    let fg = linear_srgb::default::srgb_u8_to_linear(sp[c]);
                    let lin = fg * af + bg_lin[c] * inv_a;
                    let enc = linear_srgb::default::linear_to_srgb(lin).clamp(0.0, 1.0);
                    dp[c] = (enc * 255.0 + 0.5) as u8;
                }
            }
        }
    }

    PixelBuf::from_bytes(out, w, h, PixelFormat::RGB8_SRGB).map_err(|e| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::BackendFailure,
            "flattened PixelBuf validation failed",
        )
        .with_cause(e))
    })
}

/// Row-streaming linear-light matte flatten for premultiplied ICC inputs.
///
/// Unpremultiplies each row to `RGBAF32` straight within the source ICC space (no CMS),
/// converts `RGBAF32` straight ICC -> `RGBAF32_LINEAR` sRGB via the active CMS, and
/// composites onto `matte` in linear light before encoding `RGB8_SRGB`.
pub(super) fn flatten_premultiplied_icc_onto_srgb_matte(
    src: PixelView<'_>,
    src_fmt: &PixelFormat,
    matte: [u8; 3],
    eff: &mut EffectiveRun,
    report: &mut RouteReport,
) -> EngineResult<PixelBuf> {
    let policy = ConvertPolicy::codec_fit()
        .with_accelerators(crate::DEFAULT_ACCELERATORS)
        .with_source_claims(src.attached_claims())
        .with_color_services(&eff.color_services);
    if let CmsChoice::Use(binding) = eff.color_services.cms_choice() {
        report.cms_id = Some(binding.id().to_string());
        eff.trace_event(SelectionEvent::CmsUsed {
            id: binding.id().to_string(),
            revision: binding.revision().to_string(),
        });
    }

    let straight_icc = PixelFormat::new(
        zenpixels::SampleLayout::RGBAF32,
        src_fmt.color().clone().with_alpha(AlphaMode::Straight),
    )
    .map_err(|e| {
        at!(EngineError::simple(
            Stage::Prepare,
            Failure::UnsupportedEffect,
            "cannot construct straight F32 ICC format for premultiplied matte flatten",
        )
        .with_cause(e))
    })?;

    // Unpremultiply in encoded-sample units (`rgb / alpha`) without applying any transfer
    // curve by viewing the raw samples under a linear tag for the unpremultiply step alone.
    let raw_premul = PixelFormat::new(
        src_fmt.layout(),
        ColorSpace::rgb(
            zenpixels::Primaries::Bt709,
            zenpixels::Transfer::Linear,
            zenpixels::SignalRange::Full,
            AlphaMode::Premultiplied,
            None,
        ),
    )
    .map_err(|e| {
        at!(EngineError::simple(
            Stage::Prepare,
            Failure::UnsupportedEffect,
            "cannot construct linear premultiplied layout for matte flatten",
        )
        .with_cause(e))
    })?;
    let unpremul_plan = RowPlan::build(&raw_premul, &PixelFormat::RGBAF32_LINEAR, &policy, None)
        .map_err(|e| {
            at!(EngineError::simple(
                Stage::Prepare,
                Failure::UnsupportedEffect,
                "unpremultiply row conversion plan could not be built",
            )
            .with_cause(e))
        })?;

    let cms_plan = RowPlan::build(&straight_icc, &PixelFormat::RGBAF32_LINEAR, &policy, None)
        .map_err(|e| {
            let failure = if matches!(eff.color_services.cms_choice(), CmsChoice::StrictNoIcc) {
                Failure::MissingCms
            } else {
                Failure::UnsupportedEffect
            };
            at!(EngineError::simple(
                Stage::Prepare,
                failure,
                "row conversion plan could not be built",
            )
            .with_cause(e))
        })?;

    let (w, h) = (src.width(), src.height());
    let stride = (w as usize).checked_mul(3).ok_or_else(|| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::ResourceLimit,
            "matte flatten stride overflow",
        ))
    })?;
    let total = stride.checked_mul(h as usize).ok_or_else(|| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::ResourceLimit,
            "matte flatten buffer overflow",
        ))
    })?;
    let row_f32_bytes = (w as usize).checked_mul(16).ok_or_else(|| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::ResourceLimit,
            "matte flatten scratch row overflow",
        ))
    })?;

    let mut out = Vec::new();
    out.try_reserve_exact(total).map_err(|_| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::ResourceLimit,
            "matte flatten allocation failed",
        ))
    })?;
    out.resize(total, 0u8);

    let mut straight_row = Vec::new();
    straight_row.try_reserve_exact(row_f32_bytes).map_err(|_| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::ResourceLimit,
            "matte flatten scratch allocation failed",
        ))
    })?;
    straight_row.resize(row_f32_bytes, 0u8);

    let mut linear_row = Vec::new();
    linear_row.try_reserve_exact(row_f32_bytes).map_err(|_| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::ResourceLimit,
            "matte flatten scratch allocation failed",
        ))
    })?;
    linear_row.resize(row_f32_bytes, 0u8);

    let bg_lin = [
        linear_srgb::default::srgb_u8_to_linear(matte[0]),
        linear_srgb::default::srgb_u8_to_linear(matte[1]),
        linear_srgb::default::srgb_u8_to_linear(matte[2]),
    ];

    for y in 0..h {
        if y & 63 == 0 {
            eff.check_stop(Stage::Execute)?;
        }
        unpremul_plan
            .convert_row(src.row(y), &mut straight_row, w)
            .map_err(|e| {
                at!(EngineError::simple(
                    Stage::Execute,
                    Failure::BackendFailure,
                    "unpremultiply row conversion failed",
                )
                .with_cause(e))
            })?;
        cms_plan
            .convert_row(&straight_row, &mut linear_row, w)
            .map_err(|e| {
                at!(EngineError::simple(
                    Stage::Execute,
                    Failure::BackendFailure,
                    "ICC row conversion failed",
                )
                .with_cause(e))
            })?;
        let drow = &mut out[(y as usize) * stride..(y as usize + 1) * stride];
        let pixels = linear_row.as_chunks::<16>().0;
        for (x, px) in pixels.iter().enumerate() {
            let dp = &mut drow[x * 3..x * 3 + 3];
            let af = f32::from_ne_bytes([px[12], px[13], px[14], px[15]]).clamp(0.0, 1.0);
            if af <= 0.0 {
                dp.copy_from_slice(&matte);
            } else {
                let inv_a = 1.0 - af;
                for c in 0..3 {
                    let off = c * 4;
                    let fg = f32::from_ne_bytes([px[off], px[off + 1], px[off + 2], px[off + 3]])
                        .clamp(0.0, 1.0);
                    let lin = fg * af + bg_lin[c] * inv_a;
                    let enc = linear_srgb::default::linear_to_srgb(lin).clamp(0.0, 1.0);
                    dp[c] = (enc * 255.0 + 0.5) as u8;
                }
            }
        }
    }

    PixelBuf::from_bytes(out, w, h, PixelFormat::RGB8_SRGB).map_err(|e| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::BackendFailure,
            "flattened PixelBuf validation failed",
        )
        .with_cause(e))
    })
}

pub(super) fn active_compute_env() -> zencodec::estimate::ComputeEnvironment {
    #[cfg(feature = "std")]
    {
        zencodec::estimate::ComputeEnvironment::host()
    }
    #[cfg(not(feature = "std"))]
    {
        zencodec::estimate::ComputeEnvironment::conservative()
    }
}

/// Derive the expected decoded [`PixelFormat`] from probed [`ImageInfo`] (preserving bit depth
/// and channel count so 16-bit and wide decode buffers are accurately bounded) and any explicit
/// caller-requested `output_format`.
pub(super) fn decode_pixel_format_from_info(
    info: Option<&ImageInfo>,
    requested: Option<&PixelFormat>,
    has_alpha: bool,
) -> PixelFormat {
    if let Some(req) = requested {
        return req.clone();
    }
    let wide = info
        .and_then(|i| i.source_color.bit_depth)
        .is_some_and(|b| b > 8);
    let ch = info.and_then(|i| i.source_color.channel_count);
    let alpha = has_alpha || info.is_some_and(|i| i.has_alpha);
    match (wide, ch, alpha) {
        (true, Some(1), false) => PixelFormat::GRAY16_SRGB,
        (false, Some(1), false) => PixelFormat::GRAY8_SRGB,
        (true, _, true) => PixelFormat::RGBA16_SRGB,
        (true, _, false) => PixelFormat::RGB16_SRGB,
        (false, _, true) => PixelFormat::RGBA8_SRGB,
        (false, _, false) => PixelFormat::RGB8_SRGB,
    }
}

/// Resolve the [`Fidelity`] that [`Coding`] selects for an ordinary still encode.
pub(super) fn fidelity_for_coding(coding: &Coding) -> Option<Fidelity> {
    match coding {
        Coding::Auto | Coding::KeepBytes | Coding::ExactJpegRoundTrip => None,
        Coding::CalibratedQuality(q) => Some(Fidelity::codec_quality(*q)),
        Coding::QualityProfile { level, dpr } => {
            Some(Fidelity::codec_quality(level.calibrated_quality(*dpr)))
        }
        Coding::AimFor(t) | Coding::Verify(t) => {
            Some(Fidelity::codec_quality(calibrated_aim_seed(t)))
        }
        Coding::Lossless => Some(Fidelity::Lossless),
        Coding::LosslessOrKeep => Some(Fidelity::codec_quality(
            QualityLevel::Good.calibrated_quality(1.0),
        )),
    }
}

/// Qualified pure-Rust still decoder workspace bound for the actual decoded [`PixelFormat`]
/// and active host compute environment.
///
/// Only accepts concrete built-in pure-Rust still decoders (verified by `TypeId`) that report
/// a conservative worst-case `peak_memory_bytes_max()` from `estimate_decode_resources`.
/// Never promotes p50 `peak_memory_bytes_est()` or uncalibrated fallback multipliers into
/// `NativeBound::UpperBound`; unqualified / third-party decoders return [`NativeBound::Unknown`],
/// keeping [`WorkspacePolicy::Strict`] strictly honest.
pub(super) fn qualified_still_decode_workspace(
    config: &dyn DynDecoderConfig,
    format: ImageFormat,
    width: u32,
    height: u32,
    pixel_format: &PixelFormat,
) -> NativeBound<u64> {
    if format == ImageFormat::Gif || !is_qualified_builtin_still_decoder(config) {
        return NativeBound::Unknown;
    }
    let chars = zencodec::estimate::ImageCharacteristics::new(
        width.max(1),
        height.max(1),
        pixel_format.clone(),
    );
    let est = config.estimate_decode_resources(&chars, &active_compute_env());
    let bpp = pixel_format.layout().bytes_per_pixel().max(1) as u64;
    let frame_bytes = u64::from(width.max(1))
        .saturating_mul(u64::from(height.max(1)))
        .saturating_mul(bpp);
    match est.peak_memory_bytes_max() {
        Some(peak_max) => NativeBound::UpperBound(peak_max.max(frame_bytes)),
        None => NativeBound::Unknown,
    }
}

/// Provider-specific header-probe workspace upper bound for built-in still decoders whose
/// `probe()` implementation allocates strictly bounded memory without unbounded decompression.
///
/// - `zenjpeg`: JPEG APP/COM markers are uncompressed slices of `encoded_len`, and `probe()` runs
///   with `PreserveConfig::all()`. Every retained APP/COM segment consumes at least 4 encoded
///   bytes (`FF <marker> 00 02`), so `extras.segments: Vec<PreservedSegment>` holds at most
///   `encoded_len / 4` entries. The bound sums:
///   - `Vec<PreservedSegment>` capacity doubling + transient realloc peak:
///     `≤ 3 × (encoded_len / 4) × size_of::<PreservedSegment>()`,
///   - per-segment allocator chunk rounding for tiny non-empty segment payloads:
///     `≤ (encoded_len / 4) × 32`,
///   - raw segment payload copies, parser `icc_profile`, reassembled `icc_cache`/`xmp_cache`
///     (+ transient reassembly buffer), `JpegInfo` clones, and `ImageInfo` `Arc<[u8]>` copies:
///     `≤ 6 × encoded_len`,
///   - fixed parser/Huffman/DQT/scanner tables and initial `Vec` minimum capacity (`512 KiB`).
/// - `zenbitmaps`: fixed BMP header struct (≤ 64 KiB, zero compressed metadata chunks).
/// - `zenpng` (inflates `iCCP` up to 1 MiB and accumulates decompressed `zTXt`/`iTXt` chunks),
///   `zenwebp`, `zengif`, `zenavif`, `zenjxl`, and third-party decoders return
///   [`NativeBound::Unknown`] so [`WorkspacePolicy::Strict`] never admits an unproven probe.
pub(super) fn qualified_still_probe_bound(
    config: &dyn DynDecoderConfig,
    encoded_len: u64,
) -> NativeBound<u64> {
    let any = config.as_any();
    let _ = (any, encoded_len);
    #[cfg(feature = "jpeg")]
    if any.is::<zenjpeg::JpegDecoderConfig>() {
        let max_segments = encoded_len / 4;
        let seg_entry = core::mem::size_of::<zenjpeg::decoder::PreservedSegment>() as u64;
        let segment_table = max_segments.saturating_mul(3).saturating_mul(seg_entry);
        let segment_alloc_overhead = max_segments.saturating_mul(32);
        let metadata_copies = encoded_len.saturating_mul(6);
        return NativeBound::UpperBound(
            segment_table
                .saturating_add(segment_alloc_overhead)
                .saturating_add(metadata_copies)
                .saturating_add(512 * 1024),
        );
    }
    #[cfg(feature = "bitmaps-bmp")]
    if any.is::<zenbitmaps::BmpDecoderConfig>() {
        return NativeBound::UpperBound(64 * 1024);
    }
    NativeBound::Unknown
}

/// Qualified pure-Rust still encoder workspace bound for the actual emitted [`PixelFormat`],
/// quality/fidelity-resolved concrete encoder configuration, and active host compute environment.
///
/// Only accepts concrete built-in pure-Rust encoders (verified by `TypeId`) that report a
/// conservative worst-case `peak_memory_bytes_max()` from `estimate_encode_resources`.
/// Never promotes p50 `peak_memory_bytes_est()` or uncalibrated fallback multipliers into
/// `NativeBound::UpperBound`; unqualified / third-party encoders return [`NativeBound::Unknown`].
pub(super) fn qualified_still_encode_workspace(
    config: &dyn zencodec::encode::DynEncoderConfig,
    _format: ImageFormat,
    width: u32,
    height: u32,
    pixel_format: &PixelFormat,
    fidelity: Option<Fidelity>,
) -> NativeBound<u64> {
    let chars = zencodec::estimate::ImageCharacteristics::new(
        width.max(1),
        height.max(1),
        pixel_format.clone(),
    );
    let compute = active_compute_env();
    let bpp = pixel_format.layout().bytes_per_pixel().max(1) as u64;
    let frame_bytes = u64::from(width.max(1))
        .saturating_mul(u64::from(height.max(1)))
        .saturating_mul(bpp);

    let est = estimate_qualified_builtin_encoder(config, &chars, &compute, fidelity);
    match est.and_then(|e| e.peak_memory_bytes_max()) {
        Some(peak_max) => NativeBound::UpperBound(peak_max.max(frame_bytes)),
        None => NativeBound::Unknown,
    }
}

pub(super) fn estimate_qualified_builtin_encoder(
    config: &dyn zencodec::encode::DynEncoderConfig,
    chars: &zencodec::estimate::ImageCharacteristics,
    compute: &zencodec::estimate::ComputeEnvironment,
    fidelity: Option<Fidelity>,
) -> Option<zencodec::estimate::ResourceEstimate> {
    #[cfg(any(
        feature = "jpeg",
        feature = "png",
        feature = "webp",
        feature = "gif",
        feature = "avif-encode",
        feature = "jxl-encode",
        feature = "bitmaps-bmp"
    ))]
    use zencodec::encode::EncoderConfig as _;
    let any = config.as_any();
    let _ = (any, chars, compute, fidelity);
    #[cfg(feature = "jpeg")]
    if let Some(cfg) = any.downcast_ref::<zenjpeg::JpegEncoderConfig>() {
        let resolved = match fidelity {
            Some(f) => cfg.clone().with_fidelity(f),
            None => cfg.clone(),
        };
        return Some(resolved.estimate_encode_resources(chars, compute));
    }
    #[cfg(feature = "png")]
    if let Some(cfg) = any.downcast_ref::<zenpng::PngEncoderConfig>() {
        let resolved = match fidelity {
            Some(f) => cfg.clone().with_fidelity(f),
            None => cfg.clone(),
        };
        return Some(resolved.estimate_encode_resources(chars, compute));
    }
    #[cfg(feature = "webp")]
    if let Some(cfg) = any.downcast_ref::<zenwebp::zencodec::WebpEncoderConfig>() {
        let resolved = match fidelity {
            Some(f) => cfg.clone().with_fidelity(f),
            None => cfg.clone(),
        };
        return Some(resolved.estimate_encode_resources(chars, compute));
    }
    #[cfg(feature = "gif")]
    if let Some(cfg) = any.downcast_ref::<zengif::GifEncoderConfig>() {
        let resolved = match fidelity {
            Some(f) => cfg.clone().with_fidelity(f),
            None => cfg.clone(),
        };
        return Some(resolved.estimate_encode_resources(chars, compute));
    }
    #[cfg(feature = "avif-encode")]
    if let Some(cfg) = any.downcast_ref::<zenavif::AvifEncoderConfig>() {
        let resolved = match fidelity {
            Some(f) => cfg.clone().with_fidelity(f),
            None => cfg.clone(),
        };
        return Some(resolved.estimate_encode_resources(chars, compute));
    }
    #[cfg(feature = "jxl-encode")]
    if let Some(cfg) = any.downcast_ref::<zenjxl::JxlEncoderConfig>() {
        let resolved = match fidelity {
            Some(f) => cfg.clone().with_fidelity(f),
            None => cfg.clone(),
        };
        return Some(resolved.estimate_encode_resources(chars, compute));
    }
    #[cfg(feature = "bitmaps-bmp")]
    if let Some(cfg) = any.downcast_ref::<zenbitmaps::BmpEncoderConfig>() {
        let resolved = match fidelity {
            Some(f) => cfg.clone().with_fidelity(f),
            None => cfg.clone(),
        };
        return Some(resolved.estimate_encode_resources(chars, compute));
    }
    None
}

pub(super) fn is_qualified_builtin_still_decoder(config: &dyn DynDecoderConfig) -> bool {
    let any = config.as_any();
    let _ = any;
    [
        false,
        #[cfg(feature = "jpeg")]
        any.is::<zenjpeg::JpegDecoderConfig>(),
        #[cfg(feature = "png")]
        any.is::<zenpng::PngDecoderConfig>(),
        #[cfg(feature = "webp")]
        any.is::<zenwebp::zencodec::WebpDecoderConfig>(),
        #[cfg(feature = "avif-decode")]
        any.is::<zenavif::AvifDecoderConfig>(),
        #[cfg(feature = "jxl-decode")]
        any.is::<zenjxl::JxlDecoderConfig>(),
        #[cfg(feature = "bitmaps-bmp")]
        any.is::<zenbitmaps::BmpDecoderConfig>(),
    ]
    .into_iter()
    .any(|qualified| qualified)
}

/// Classify a boxed backend codec error while preserving typed [`StopReason`] (even when
/// backed by a consumed one-shot stop) and [`zencodec::LimitExceeded`] / `ErrorCategory::Resource`.
pub(super) fn classify_backend_error(
    stage: Stage,
    default_failure: Failure,
    msg: &'static str,
    err: Box<dyn core::error::Error + Send + Sync>,
    eff: &EffectiveRun,
    report: Option<&RouteReport>,
) -> At<EngineError> {
    use enough::Stop as _;
    use zencodec::CodecErrorExt;
    let failure = if let Some(zencodec::ErrorCategory::Stopped(reason)) = err.error_category() {
        Failure::Stopped(reason)
    } else if err.limit_exceeded().is_some()
        || matches!(
            err.error_category(),
            Some(zencodec::ErrorCategory::Resource(_))
        )
    {
        Failure::ResourceLimit
    } else if let Err(reason) = eff.resources.pulse().check() {
        Failure::Stopped(reason)
    } else {
        default_failure
    };
    let mut e = EngineError::simple(stage, failure, msg).with_boxed_cause(err);
    if let Some(r) = report {
        e = e.with_diagnostics(r.clone(), eff.trace.clone());
    }
    at!(e)
}

/// Validate that [`Metadata`] does not carry HDR mastering/CLL/DiffuseWhite/CICP or invalid/non-SDR
/// ICC evidence before allowing `Coding::Verify`.
pub(super) fn validate_sdr_verify_metadata(meta: &Metadata, role: &str) -> EngineResult<()> {
    if meta.content_light_level.is_some()
        || meta.mastering_display.is_some()
        || meta.diffuse_white.is_some()
    {
        return Err(at!(EngineError::simple(
            Stage::Admit,
            Failure::UnsupportedEffect,
            alloc::format!(
                "Coding::Verify refuses HDR mastering/CLL/DiffuseWhite metadata on {role}"
            ),
        )));
    }
    if let Some(cicp) = meta.cicp {
        if cicp.transfer_characteristics == 16 || cicp.transfer_characteristics == 18 {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::UnsupportedEffect,
                alloc::format!(
                    "Coding::Verify refuses HDR CICP transfer {} on {role}",
                    cicp.transfer_characteristics
                ),
            )));
        }
        if cicp.transfer_characteristics == 8 {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::UnsupportedEffect,
                alloc::format!("Coding::Verify refuses ambiguous linear CICP transfer on {role}"),
            )));
        }
        if !cicp.full_range {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::UnsupportedEffect,
                alloc::format!("Coding::Verify requires full-range SDR CICP metadata on {role}"),
            )));
        }
    }
    if let Some(icc) = meta.icc_profile.as_deref()
        && !icc.is_empty()
    {
        validate_sdr_icc_bytes(icc, role)?;
    }
    Ok(())
}

/// Validate probed [`zencodec::SourceColor`] before decoding for `Coding::Verify`.
pub(super) fn validate_sdr_verify_source_color(
    sc: &zencodec::SourceColor,
    role: &str,
) -> EngineResult<()> {
    let mut meta = Metadata::none();
    meta.cicp = sc.cicp;
    meta.icc_profile = sc.icc_profile.clone();
    meta.content_light_level = sc.content_light_level;
    meta.mastering_display = sc.mastering_display;
    meta.diffuse_white = sc.diffuse_white;
    validate_sdr_verify_metadata(&meta, role)
}

/// Reconcile an authoritative ICC profile from [`zencodec::SourceColor`] onto a decoded
/// [`PixelFormat`] when the decoder emitted untagged RGB/Gray pixels.
pub(super) fn effective_format_with_source_color(
    fmt: &PixelFormat,
    sc: &zencodec::SourceColor,
) -> EngineResult<PixelFormat> {
    let icc_is_authoritative = sc.color_authority.select(
        sc.icc_profile
            .as_deref()
            .filter(|b| !b.is_empty())
            .map(|_| true),
        sc.cicp.map(|_| false),
    ) == Some(true);
    if icc_is_authoritative && !matches!(fmt.color(), ColorSpace::Icc { .. }) {
        let resolved = zencodec::helpers::pixel_format_for_decoded_pixels(fmt.layout(), sc, None)
            .map_err(|e| {
            at!(EngineError::simple(
                Stage::Admit,
                Failure::InvalidData,
                alloc::format!("failed to reconcile authoritative ICC profile: {e:?}"),
            ))
        })?;
        // Preserve the input view's exact alpha mode (e.g. Premultiplied vs Straight vs Opaque)
        // since `pixel_format_for_decoded_pixels` derives a default Straight mode from layout alone.
        resolved.with_alpha(fmt.color().alpha()).map_err(|error| {
            at!(EngineError::simple(
                Stage::Admit,
                Failure::InvalidData,
                error.to_string()
            ))
        })
    } else {
        Ok(fmt.clone())
    }
}

/// Reconcile an authoritative ICC profile from [`Metadata`] onto `fmt`.
pub(super) fn effective_format_with_metadata(
    fmt: &PixelFormat,
    meta: &Metadata,
) -> EngineResult<PixelFormat> {
    if meta.icc_profile.as_deref().is_some_and(|b| !b.is_empty())
        && !matches!(fmt.color(), ColorSpace::Icc { .. })
    {
        let mut sc = zencodec::SourceColor::default();
        sc.cicp = meta.cicp;
        sc.icc_profile = meta.icc_profile.clone();
        sc.content_light_level = meta.content_light_level;
        sc.mastering_display = meta.mastering_display;
        sc.diffuse_white = meta.diffuse_white;
        effective_format_with_source_color(fmt, &sc)
    } else {
        Ok(fmt.clone())
    }
}

/// Reconcile color-tagging fields on `meta` after pixels are converted to `target_fmt` so stale
/// source ICC/CICP/HDR tags are never passed to an encoder for converted pixels.
pub(super) fn reconcile_converted_metadata(meta: &mut Metadata, target_fmt: &PixelFormat) {
    meta.icc_profile = None;
    meta.content_light_level = None;
    meta.mastering_display = None;
    meta.diffuse_white = None;
    if *target_fmt == PixelFormat::RGB8_SRGB || *target_fmt == PixelFormat::RGBA8_SRGB {
        meta.cicp = Some(zenpixels::Cicp::SRGB);
    } else {
        meta.cicp = None;
    }
}

/// Qualify an encoder quality point and resolve its post-quantization deduplication bucket +
/// effective encoder quality so flat calibration plateaus and integer VP8 quality rounding
/// (e.g. WebP generic q=85.0 and q=85.5 both rounding to VP8 integer quality 86) never spend
/// multiple Verify trials on identical encoder settings.
///
/// Unqualified third-party encoders without a known effective setting mapping are explicitly
/// refused rather than guessed from raw floats.
pub(super) fn resolve_effective_verify_setting(
    config: &dyn zencodec::encode::DynEncoderConfig,
    q: f32,
) -> EngineResult<(u32, f32)> {
    config
        .try_fidelity_job(Fidelity::codec_quality(q))
        .map_err(|e| {
            at!(EngineError::simple(
                Stage::Admit,
                Failure::UnsupportedEffect,
                "encoder refused calibrated quality dial point required by Coding::Verify",
            )
            .with_cause(e))
        })?;
    let any = config.as_any();
    let _ = any;
    #[cfg(feature = "webp")]
    if let Some(webp_cfg) = any.downcast_ref::<zenwebp::zencodec::WebpEncoderConfig>() {
        use zencodec::encode::EncoderConfig as _;
        let resolved = webp_cfg.clone().with_fidelity(Fidelity::codec_quality(q));
        let native_q = match resolved.inner() {
            zenwebp::EncoderConfig::Lossy(cfg) => cfg.quality,
            zenwebp::EncoderConfig::Lossless(cfg) => cfg.quality,
        };
        // Exact match to `zenwebp::LossyConfig::to_params`: VP8 quantizes quality to rounded u8.
        let quantized_u8 = native_q.clamp(0.0, 100.0).round() as u32;
        return Ok((quantized_u8, quantized_u8 as f32));
    }
    #[cfg(feature = "jpeg")]
    if let Some(jpeg_cfg) = any.downcast_ref::<zenjpeg::JpegEncoderConfig>() {
        use zencodec::encode::EncoderConfig as _;
        let resolved = jpeg_cfg.clone().with_fidelity(Fidelity::codec_quality(q));
        if let Some(Fidelity::Lossy(zencodec::encode::LossyTarget::CodecSpecificQuality(eff_q))) =
            resolved.resolved_target_fidelity()
        {
            let clamped = eff_q.clamp(0.0, 100.0);
            let key = (clamped * 100.0).round() as u32;
            return Ok((key, clamped));
        }
    }
    Err(at!(EngineError::simple(
        Stage::Admit,
        Failure::UnsupportedEffect,
        "encoder does not expose a qualified post-quantization quality setting for Coding::Verify",
    )))
}

pub(super) fn intersect_opt_u32(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

pub(super) fn intersect_opt_u64(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

pub(super) fn intersect_limits(parent: &ResourceLimits, child: &ResourceLimits) -> ResourceLimits {
    let mut out = *parent;
    out.max_width = intersect_opt_u32(parent.max_width, child.max_width);
    out.max_height = intersect_opt_u32(parent.max_height, child.max_height);
    out.max_pixels = intersect_opt_u64(parent.max_pixels, child.max_pixels);
    out.max_input_bytes = intersect_opt_u64(parent.max_input_bytes, child.max_input_bytes);
    out.max_output_bytes = intersect_opt_u64(parent.max_output_bytes, child.max_output_bytes);
    out.max_memory_bytes = intersect_opt_u64(parent.max_memory_bytes, child.max_memory_bytes);
    out.max_frames = intersect_opt_u32(parent.max_frames, child.max_frames);
    out
}

pub(super) fn check_dimensions(info: &ImageInfo, limits: &ResourceLimits) -> EngineResult<()> {
    if let Some(mw) = limits.max_width
        && info.width > mw
    {
        return Err(at!(EngineError::simple(
            Stage::Inspect,
            Failure::ResourceLimit,
            "probed image width exceeds max_width",
        )));
    }
    if let Some(mh) = limits.max_height
        && info.height > mh
    {
        return Err(at!(EngineError::simple(
            Stage::Inspect,
            Failure::ResourceLimit,
            "probed image height exceeds max_height",
        )));
    }
    if let Some(mp) = limits.max_pixels {
        let pixels = u64::from(info.width).saturating_mul(u64::from(info.height));
        if pixels > mp {
            return Err(at!(EngineError::simple(
                Stage::Inspect,
                Failure::ResourceLimit,
                "probed image pixel count exceeds max_pixels",
            )));
        }
    }
    Ok(())
}
