use super::*;
use alloc::boxed::Box;

pub(super) fn map_frames<'io, F>(
    val: &NodeValue<'io>,
    _engine: &Engine,
    _run: &Run<'_>,
    _limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
    mut f: F,
) -> PipeResult<NodeValue<'io>>
where
    F: FnMut(&PixelBuf, &mut LiveMemBudget) -> PipeResult<PixelBuf>,
{
    match val {
        NodeValue::Still {
            pixels,
            metadata,
            source_format,
            ..
        } => Ok(NodeValue::Still {
            pixels: f(pixels, mem)?,
            metadata: metadata.clone(),
            source_format: *source_format,
            raw_bytes: None,
        }),
        NodeValue::Sequence {
            frames,
            loops,
            metadata,
            source_format,
            #[cfg(feature = "media")]
            source_tracks,
            #[cfg(feature = "media")]
            source_video_track_idx,
        } => {
            let mut out = Vec::with_capacity(frames.len());
            for (buf, dur) in frames {
                out.push((f(buf, mem)?, *dur));
            }
            Ok(NodeValue::Sequence {
                frames: out,
                loops: *loops,
                metadata: metadata.clone(),
                source_format: *source_format,
                #[cfg(feature = "media")]
                source_tracks: source_tracks.clone(),
                #[cfg(feature = "media")]
                source_video_track_idx: *source_video_track_idx,
            })
        }
        #[cfg(feature = "media")]
        NodeValue::VideoStream { bytes, ops, .. } => {
            let (frames, tracks, v_idx, _) =
                decode_all_video_frames(_engine, bytes, None, _run, _limits, mem)?;
            let decoded_bytes: u64 = frames.iter().fold(0u64, |acc, (b, _)| {
                acc.saturating_add(
                    (b.as_view().row_bytes() as u64).saturating_mul(u64::from(b.height())),
                )
            });
            let mut out = Vec::with_capacity(frames.len());
            for (buf, dur) in &frames {
                let prepared = if ops.is_empty() {
                    None
                } else {
                    let sz =
                        (buf.as_view().row_bytes() as u64).saturating_mul(u64::from(buf.height()));
                    mem.charge(sz)?;
                    let cs = _engine.color_services();
                    Some(apply_deferred_video_ops(
                        buf.clone(),
                        ops,
                        cs,
                        _run,
                        _limits,
                        mem,
                    )?)
                };
                let target_ref = prepared.as_ref().unwrap_or(buf);
                let res = f(target_ref, mem)?;
                if let Some(p) = prepared {
                    let psz =
                        (p.as_view().row_bytes() as u64).saturating_mul(u64::from(p.height()));
                    drop(p);
                    mem.release(psz);
                }
                out.push((res, *dur));
            }
            drop(frames);
            mem.release(decoded_bytes);
            Ok(NodeValue::Sequence {
                frames: out,
                loops: LoopCount::once(),
                metadata: Metadata::none(),
                source_format: None,
                source_tracks: Some(tracks),
                source_video_track_idx: Some(v_idx),
            })
        }
    }
}

pub(super) fn convert_pixel_buf(
    src: &PixelBuf,
    dst_fmt: &PixelFormat,
    cs: &ColorServices,
    strict_icc: bool,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
    pulse: &SharedPulse,
) -> PipeResult<PixelBuf> {
    pulse.check().map_err(|r| at!(PipeError::Stopped(r)))?;
    let w = src.width();
    let h = src.height();
    let bpp = dst_fmt.layout().bytes_per_pixel();
    let total = check_canvas_limits(w, h, bpp, limits)?;
    if src.format() == dst_fmt {
        mem.charge(total as u64)?;
        return Ok(src.clone());
    }
    let dst_stride = (w as usize) * bpp;
    let mut dst_raw = alloc_zeroed_checked(total, limits, mem)?;
    let base_policy = if strict_icc {
        ConvertPolicy::default()
    } else {
        ConvertPolicy::permissive()
    };
    let policy = base_policy
        .with_accelerators(crate::format::DEFAULT_ACCELERATORS)
        .with_color_services(cs);
    let plan = RowPlan::build(src.format(), dst_fmt, &policy, None)
        .map_err(|e| at!(PipeError::Op(format!("color conversion plan failed: {e}"))))?;
    let src_view = src.as_view();
    for y in 0..h {
        if y & 63 == 0 {
            pulse.check().map_err(|r| at!(PipeError::Stopped(r)))?;
        }
        let srow = src_view.row(y);
        let d0 = (y as usize) * dst_stride;
        plan.convert_row(srow, &mut dst_raw[d0..d0 + dst_stride], w)
            .map_err(|e| at!(PipeError::Op(format!("row color conversion failed: {e}"))))?;
    }
    pulse.check().map_err(|r| at!(PipeError::Stopped(r)))?;
    PixelBuf::from_bytes(dst_raw, w, h, dst_fmt.clone())
        .map_err(|e| at!(PipeError::Op(e.to_string())))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn exec_color_ingest<'io>(
    src: &NodeValue<'io>,
    mode: ColorIngestMode,
    target: Option<&ColorSpace>,
    strict_invalid_icc: bool,
    cs: &ColorServices,
    engine: &Engine,
    run: &Run<'_>,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
) -> PipeResult<NodeValue<'io>> {
    #[cfg(feature = "media")]
    if let NodeValue::VideoStream {
        bytes,
        container,
        ops,
    } = src
    {
        let mut next_ops = ops.clone();
        next_ops.push(DeferredVideoOp::ColorIngest {
            mode,
            target: target.cloned(),
            strict_invalid_icc,
        });
        return Ok(NodeValue::VideoStream {
            bytes,
            container: container.clone(),
            ops: next_ops,
        });
    }
    // When `strict_invalid_icc` is true and embedded ICC bytes are present on the input,
    // validate ICC structural integrity rather than silently ignoring malformed profiles.
    if strict_invalid_icc
        && let NodeValue::Still { metadata, .. } | NodeValue::Sequence { metadata, .. } = src
        && let Some(icc) = metadata.icc_profile.as_deref().filter(|b| !b.is_empty())
        && let Err(e) = zenpixels::validate_icc_structure(icc)
    {
        return Err(at!(PipeError::Op(format!(
            "color_ingest(strict_invalid_icc=true) rejected invalid embedded ICC profile: {e}"
        ))));
    }

    match mode {
        ColorIngestMode::KeepTagged => clone_node_value(src, mem),
        ColorIngestMode::Assign => {
            let tgt = target.ok_or_else(|| {
                at!(PipeError::Op(
                    "color_ingest.assign requires target".to_string()
                ))
            })?;
            map_frames(src, engine, run, limits, mem, |buf, mem| {
                let new_fmt = PixelFormat::new(buf.format().layout(), tgt.clone())
                    .map_err(|error| at!(PipeError::Op(error.to_string())))?;
                let raw = clone_pixel_view(buf.as_view(), limits, mem)?
                    .into_vec()
                    .map_err(|e| at!(PipeError::Op(e.to_string())))?;
                PixelBuf::from_bytes(raw, buf.width(), buf.height(), new_fmt)
                    .map_err(|e| at!(PipeError::Op(e.to_string())))
            })
        }
        ColorIngestMode::Convert => {
            let tgt = target.ok_or_else(|| {
                at!(PipeError::Op(
                    "color_ingest.convert requires target".to_string()
                ))
            })?;
            map_frames(src, engine, run, limits, mem, |buf, mem| {
                let new_fmt = PixelFormat::new(buf.format().layout(), tgt.clone())
                    .map_err(|error| at!(PipeError::Op(error.to_string())))?;
                convert_pixel_buf(
                    buf,
                    &new_fmt,
                    cs,
                    strict_invalid_icc,
                    limits,
                    mem,
                    run.pulse(),
                )
            })
        }
    }
}

pub(super) fn exec_color_space<'io>(
    src: &NodeValue<'io>,
    to: &PixelFormat,
    cs: &ColorServices,
    engine: &Engine,
    run: &Run<'_>,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
) -> PipeResult<NodeValue<'io>> {
    #[cfg(feature = "media")]
    if let NodeValue::VideoStream {
        bytes,
        container,
        ops,
    } = src
    {
        let mut next_ops = ops.clone();
        next_ops.push(DeferredVideoOp::ColorSpace(to.clone()));
        return Ok(NodeValue::VideoStream {
            bytes,
            container: container.clone(),
            ops: next_ops,
        });
    }
    map_frames(src, engine, run, limits, mem, |buf, mem| {
        convert_pixel_buf(buf, to, cs, false, limits, mem, run.pulse())
    })
}

pub(super) fn apply_tone_map_buf(
    buf: &PixelBuf,
    render: &zencodecs::engine::ToneMap,
    cs: &ColorServices,
    run: &Run<'_>,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
) -> PipeResult<PixelBuf> {
    run.pulse()
        .check()
        .map_err(|r| at!(PipeError::Stopped(r)))?;
    #[cfg(feature = "tonemap")]
    {
        let bpp = if buf.format().layout().order().has_alpha_slot() {
            4
        } else {
            3
        };
        let out_bytes = check_canvas_limits(buf.width(), buf.height(), bpp, limits)?;
        mem.charge(out_bytes as u64)?;
        let out = zencodecs::tonemap_agx::render_view_with_tonemap(buf.as_view(), render, cs)
            .map_err(|e| {
                mem.release(out_bytes as u64);
                at!(PipeError::Op(format!("tone_map execution failed: {e}")))
            })?;
        run.pulse()
            .check()
            .map_err(|r| at!(PipeError::Stopped(r)))?;
        Ok(out)
    }
    #[cfg(not(feature = "tonemap"))]
    {
        if buf.format().color().is_hdr() {
            return Err(at!(PipeError::Op(format!(
                "HDR tone_map execution ({:?}) requires the 'tonemap' feature",
                render.method
            ))));
        }
        let target_cs = match render.target_primaries {
            Primaries::Bt709 => ColorSpace::SRGB,
            Primaries::DisplayP3 => ColorSpace::DISPLAY_P3,
            other => {
                return Err(at!(PipeError::Op(format!(
                    "tone_map target primaries {other:?} is not supported on SDR pass-through"
                ))));
            }
        };
        let target_fmt = PixelFormat::new(buf.format().layout(), target_cs)
            .map_err(|error| at!(PipeError::Op(error.to_string())))?;
        convert_pixel_buf(buf, &target_fmt, cs, false, limits, mem, run.pulse())
    }
}

pub(super) fn exec_tone_map<'io>(
    src: &NodeValue<'io>,
    render: &zencodecs::engine::ToneMap,
    cs: &ColorServices,
    engine: &Engine,
    run: &Run<'_>,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
) -> PipeResult<NodeValue<'io>> {
    #[cfg(feature = "media")]
    if let NodeValue::VideoStream {
        bytes,
        container,
        ops,
    } = src
    {
        let mut next_ops = ops.clone();
        next_ops.push(DeferredVideoOp::ToneMap(*render));
        return Ok(NodeValue::VideoStream {
            bytes,
            container: container.clone(),
            ops: next_ops,
        });
    }
    let mut out = map_frames(src, engine, run, limits, mem, |buf, mem| {
        apply_tone_map_buf(buf, render, cs, run, limits, mem)
    })?;
    // Clear stale HDR CICP/CLL/mastering tags from metadata once tone-mapped to SDR.
    let strip_hdr_meta = |meta: &mut Metadata| {
        meta.cicp = None;
        meta.content_light_level = None;
        meta.mastering_display = None;
    };
    match &mut out {
        NodeValue::Still { metadata, .. } | NodeValue::Sequence { metadata, .. } => {
            strip_hdr_meta(metadata);
        }
        #[cfg(feature = "media")]
        NodeValue::VideoStream { .. } => {}
    }
    Ok(out)
}

pub(super) fn geometry_src(g: &GeometryOp) -> crate::canonical::ImageId {
    match g {
        GeometryOp::Orient { src, .. }
        | GeometryOp::Crop { src, .. }
        | GeometryOp::Resize { src, .. }
        | GeometryOp::Constrain { src, .. }
        | GeometryOp::ExtendCanvas { src, .. } => *src,
    }
}

pub(super) fn filter_src(f: &FilterNodeOp) -> crate::canonical::ImageId {
    match f {
        FilterNodeOp::Exposure { src, .. }
        | FilterNodeOp::Contrast { src, .. }
        | FilterNodeOp::Saturation { src, .. }
        | FilterNodeOp::Vibrance { src, .. }
        | FilterNodeOp::Blur { src, .. }
        | FilterNodeOp::Sharpen { src, .. }
        | FilterNodeOp::Grayscale { src }
        | FilterNodeOp::Sepia { src, .. } => *src,
        #[cfg(feature = "zennode")]
        FilterNodeOp::Zennode { src, .. } => *src,
    }
}

pub(super) fn map_resize_kernel(k: ResizeKernel) -> ResizeFilter {
    match k {
        ResizeKernel::Robidoux => ResizeFilter::Robidoux,
        ResizeKernel::Lanczos3 => ResizeFilter::Lanczos,
        ResizeKernel::CatmullRom => ResizeFilter::CatmullRom,
        ResizeKernel::Linear => ResizeFilter::Linear,
        ResizeKernel::Nearest => ResizeFilter::Box,
    }
}

pub(super) fn canvas_color_to_rgba8(c: CanvasColor) -> [u8; 4] {
    match c {
        CanvasColor::Transparent => [0, 0, 0, 0],
        CanvasColor::Srgb { r, g, b, a } => [r, g, b, a],
        CanvasColor::Linear { r, g, b, a } => {
            let enc = |v: f32| -> u8 {
                let c = v.clamp(0.0, 1.0);
                let s = if c <= 0.003_130_8 {
                    c * 12.92
                } else {
                    1.055 * c.powf(1.0 / 2.4) - 0.055
                };
                (s * 255.0 + 0.5).clamp(0.0, 255.0) as u8
            };
            [
                enc(r),
                enc(g),
                enc(b),
                (a.clamp(0.0, 1.0) * 255.0 + 0.5).clamp(0.0, 255.0) as u8,
            ]
        }
        _ => [0, 0, 0, 0],
    }
}

/// Drain a streaming `zenpipe::Source` into a budget-checked `PixelBuf`,
/// polling cooperative cancellation on every strip.
pub(super) fn drain_source_to_pixel_buf(
    mut source: Box<dyn crate::Source>,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
    pulse: &SharedPulse,
) -> PipeResult<PixelBuf> {
    pulse.check().map_err(|r| at!(PipeError::Stopped(r)))?;
    let w = source.width();
    let h = source.height();
    let fmt = source.format();
    let bpp = fmt.layout().bytes_per_pixel();
    let total = check_canvas_limits(w, h, bpp, limits)?;
    mem.charge(total as u64)?;
    let row_bytes = (w as usize) * bpp;
    let mut dst = Vec::new();
    dst.try_reserve_exact(total).map_err(|_| {
        at!(PipeError::LimitExceeded(
            "streaming output buffer allocation failed".to_string()
        ))
    })?;
    while let Some(strip) = source.next()? {
        pulse.check().map_err(|r| at!(PipeError::Stopped(r)))?;
        for y in 0..strip.height() {
            dst.extend_from_slice(&strip.row(y)[..row_bytes]);
        }
    }
    pulse.check().map_err(|r| at!(PipeError::Stopped(r)))?;
    PixelBuf::from_bytes(dst, w, h, fmt).map_err(|e| at!(PipeError::Op(e.to_string())))
}

pub(super) fn apply_geometry_buf(
    buf: &PixelBuf,
    op: &GeometryOp,
    cs: &ColorServices,
    run: &Run<'_>,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
) -> PipeResult<PixelBuf> {
    match op {
        GeometryOp::Orient { orientation, .. } => {
            apply_orient(buf, *orientation, limits, mem, run.pulse())
        }
        GeometryOp::Crop { rect, .. } => apply_crop(buf, *rect, limits, mem, run.pulse()),
        GeometryOp::Resize {
            width,
            height,
            kernel,
            linear_light,
            ..
        } => {
            let (sw, sh) = (buf.width(), buf.height());
            let (tw, th) = match (*width, *height) {
                (Some(w), Some(h)) => (w, h),
                (Some(w), None) => {
                    let h_u128 = ((2u128 * u128::from(sh) * u128::from(w) + u128::from(sw))
                        / (2u128 * u128::from(sw)))
                    .max(1);
                    let h = u32::try_from(h_u128).map_err(|_| {
                        at!(PipeError::LimitExceeded(
                            "computed resize height exceeded u32::MAX".to_string()
                        ))
                    })?;
                    (w, h)
                }
                (None, Some(h)) => {
                    let w_u128 = ((2u128 * u128::from(sw) * u128::from(h) + u128::from(sh))
                        / (2u128 * u128::from(sh)))
                    .max(1);
                    let w = u32::try_from(w_u128).map_err(|_| {
                        at!(PipeError::LimitExceeded(
                            "computed resize width exceeded u32::MAX".to_string()
                        ))
                    })?;
                    (w, h)
                }
                (None, None) => (sw, sh),
            };
            apply_resize(
                buf,
                tw,
                th,
                *kernel,
                *linear_light,
                limits,
                mem,
                run.pulse(),
            )
        }
        GeometryOp::Constrain {
            constraint,
            kernel,
            linear_light,
            ..
        } => {
            let layout = constraint
                .compute(buf.width(), buf.height())
                .map_err(|e| at!(PipeError::Op(format!("layout constraint failed: {e}"))))?;
            // Execute the COMPLETE planned layout: source_crop -> resize_to -> canvas + placement!
            let (cropped, cropped_owned) = if let Some(crop_rect) = layout.source_crop {
                (apply_crop(buf, crop_rect, limits, mem, run.pulse())?, true)
            } else {
                let sz = (buf.as_view().row_bytes() as u64).saturating_mul(u64::from(buf.height()));
                mem.charge(sz)?;
                (buf.clone(), true)
            };
            let resized = if layout.resize_to.width != cropped.width()
                || layout.resize_to.height != cropped.height()
            {
                let old_sz = (cropped.as_view().row_bytes() as u64)
                    .saturating_mul(u64::from(cropped.height()));
                let r = apply_resize(
                    &cropped,
                    layout.resize_to.width,
                    layout.resize_to.height,
                    *kernel,
                    *linear_light,
                    limits,
                    mem,
                    run.pulse(),
                )?;
                if cropped_owned {
                    drop(cropped);
                    mem.release(old_sz);
                }
                r
            } else {
                cropped
            };
            if layout.needs_padding() || layout.placement != (0, 0) {
                let old_sz = (resized.as_view().row_bytes() as u64)
                    .saturating_mul(u64::from(resized.height()));
                let fill = canvas_color_to_rgba8(layout.canvas_color);
                let extended = apply_extend_canvas(
                    &resized,
                    layout.canvas,
                    layout.placement.0,
                    layout.placement.1,
                    fill,
                    cs,
                    limits,
                    mem,
                    run.pulse(),
                )?;
                drop(resized);
                mem.release(old_sz);
                Ok(extended)
            } else {
                Ok(resized)
            }
        }
        GeometryOp::ExtendCanvas {
            canvas,
            offset_x,
            offset_y,
            fill_rgba,
            ..
        } => apply_extend_canvas(
            buf,
            *canvas,
            *offset_x,
            *offset_y,
            *fill_rgba,
            cs,
            limits,
            mem,
            run.pulse(),
        ),
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn exec_geometry<'io>(
    src: &NodeValue<'io>,
    op: &GeometryOp,
    cs: &ColorServices,
    engine: &Engine,
    run: &Run<'_>,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
) -> PipeResult<NodeValue<'io>> {
    #[cfg(feature = "media")]
    if let NodeValue::VideoStream {
        bytes,
        container,
        ops,
    } = src
    {
        let mut next_ops = ops.clone();
        next_ops.push(DeferredVideoOp::Geometry(op.clone()));
        return Ok(NodeValue::VideoStream {
            bytes,
            container: container.clone(),
            ops: next_ops,
        });
    }
    map_frames(src, engine, run, limits, mem, |buf, mem| {
        apply_geometry_buf(buf, op, cs, run, limits, mem)
    })
}

pub(super) fn apply_orient(
    buf: &PixelBuf,
    orientation: Orientation,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
    pulse: &SharedPulse,
) -> PipeResult<PixelBuf> {
    pulse.check().map_err(|r| at!(PipeError::Stopped(r)))?;
    let (sw, sh) = (buf.width(), buf.height());
    let bpp = buf.format().layout().bytes_per_pixel();
    if orientation == Orientation::Identity {
        let total = check_canvas_limits(sw, sh, bpp, limits)?;
        mem.charge(total as u64)?;
        return Ok(buf.clone());
    }
    let out_size = orientation.transform_dimensions(sw, sh);
    let out_total = check_canvas_limits(out_size.width, out_size.height, bpp, limits)?;
    mem.check_transient(out_total as u64)?;
    let mat = crate::sources::MaterializedSource::from_pixel_buf(buf.clone())?;
    let oriented = crate::sources::render_orientation_graph(Box::new(mat), orientation, 16)?;
    drain_source_to_pixel_buf(oriented, limits, mem, pulse)
}

pub(super) fn apply_crop(
    buf: &PixelBuf,
    rect: Rect,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
    pulse: &SharedPulse,
) -> PipeResult<PixelBuf> {
    let x_end = rect
        .x
        .checked_add(rect.width)
        .ok_or_else(|| at!(PipeError::DimensionMismatch("crop x overflow".to_string())))?;
    let y_end = rect
        .y
        .checked_add(rect.height)
        .ok_or_else(|| at!(PipeError::DimensionMismatch("crop y overflow".to_string())))?;
    if x_end > buf.width() || y_end > buf.height() {
        return Err(at!(PipeError::DimensionMismatch(format!(
            "crop rect ({},{},{}x{}) exceeds source {}x{}",
            rect.x,
            rect.y,
            rect.width,
            rect.height,
            buf.width(),
            buf.height()
        ))));
    }
    let mat = crate::sources::MaterializedSource::from_pixel_buf(buf.clone())?;
    let cropped =
        crate::sources::CropSource::new(Box::new(mat), rect.x, rect.y, rect.width, rect.height)?;
    drain_source_to_pixel_buf(Box::new(cropped), limits, mem, pulse)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_resize(
    buf: &PixelBuf,
    tw: u32,
    th: u32,
    kernel: ResizeKernel,
    linear_light: bool,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
    pulse: &SharedPulse,
) -> PipeResult<PixelBuf> {
    let bpp = buf.format().layout().bytes_per_pixel();
    let dst_total = check_canvas_limits(tw, th, bpp, limits)?;
    if tw == buf.width() && th == buf.height() {
        mem.charge(dst_total as u64)?;
        return Ok(buf.clone());
    }
    // Streaming resize holds only kernel-height strip rings + destination buffer.
    let strip_est = (tw.max(buf.width()) as u64)
        .saturating_mul(16)
        .saturating_mul(bpp as u64);
    mem.check_transient((dst_total as u64).saturating_add(strip_est))?;
    let mut cfg = ResizeConfig::builder(buf.width(), buf.height(), tw, th)
        .filter(map_resize_kernel(kernel))
        .format(buf.format().clone())
        .build();
    cfg.linear = linear_light;
    let mat = crate::sources::MaterializedSource::from_pixel_buf(buf.clone())?;
    let source = crate::graph::wrap_streaming_resize(Box::new(mat), cfg, 16)?;
    drain_source_to_pixel_buf(source, limits, mem, pulse)
}

pub(super) fn make_solid_canvas(
    size: Size,
    fill_rgba: [u8; 4],
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
) -> PipeResult<PixelBuf> {
    let total = check_canvas_limits(size.width, size.height, 4, limits)?;
    mem.charge(total as u64)?;
    let px = (size.width as usize) * (size.height as usize);
    let mut raw = Vec::new();
    raw.try_reserve_exact(total).map_err(|_| {
        at!(PipeError::LimitExceeded(
            "canvas allocation failed".to_string()
        ))
    })?;
    for _ in 0..px {
        raw.extend_from_slice(&fill_rgba);
    }
    PixelBuf::from_bytes(raw, size.width, size.height, PixelFormat::RGBA8_SRGB)
        .map_err(|e| at!(PipeError::Op(e.to_string())))
}

pub(super) fn alpha_capable_layout(layout: SampleLayout) -> PipeResult<SampleLayout> {
    use zenpixels::{BitPacking, ChannelOrder};
    let order = match layout.order() {
        ChannelOrder::Rgb | ChannelOrder::Rgbx | ChannelOrder::Rgba => ChannelOrder::Rgba,
        ChannelOrder::Bgr | ChannelOrder::Bgrx | ChannelOrder::Bgra => ChannelOrder::Bgra,
        ChannelOrder::Gray | ChannelOrder::GrayAlpha => ChannelOrder::GrayAlpha,
        ChannelOrder::Xyz | ChannelOrder::XyzA => ChannelOrder::XyzA,
        ChannelOrder::Oklab | ChannelOrder::OklabA => ChannelOrder::OklabA,
        ChannelOrder::Cmyk | ChannelOrder::Cmyka => ChannelOrder::Cmyka,
        ChannelOrder::CmykInverted | ChannelOrder::CmykaInverted => ChannelOrder::CmykaInverted,
        _ => ChannelOrder::Rgba,
    };
    if layout.packing() != BitPacking::Full {
        return Err(at!(PipeError::Op(
            "cannot add alpha channel to bit-packed pixel layout without altering source sample grid; convert explicitly before translucent extend_canvas"
                .to_string(),
        )));
    }
    Ok(SampleLayout::new(layout.sample(), order))
}

#[allow(clippy::too_many_arguments)]
pub(super) fn apply_extend_canvas(
    buf: &PixelBuf,
    canvas: Size,
    offset_x: i32,
    offset_y: i32,
    fill_rgba: [u8; 4],
    cs: &ColorServices,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
    pulse: &SharedPulse,
) -> PipeResult<PixelBuf> {
    let orig_fmt = buf.format().clone();
    // Keep existing source samples in their exact original color space and bit depth!
    // Only add an alpha slot in the SAME primaries/transfer/sample-type when the fill
    // is translucent and the source has no alpha channel yet.
    let dst_fmt = if fill_rgba[3] == 255
        || (orig_fmt.layout().order().has_alpha_slot()
            && orig_fmt.color().alpha() != AlphaMode::None)
    {
        orig_fmt.clone()
    } else {
        PixelFormat::new(
            alpha_capable_layout(orig_fmt.layout())?,
            orig_fmt.color().clone().with_alpha(AlphaMode::Straight),
        )
        .map_err(|error| at!(PipeError::Op(error.to_string())))?
    };

    let dst_bpp = dst_fmt.layout().bytes_per_pixel();
    let dst_total = check_canvas_limits(canvas.width, canvas.height, dst_bpp, limits)?;

    // Convert ONLY the 1-pixel sRGB fill color into dst_fmt using host ColorServices.
    let mut fill_px = vec![0u8; dst_bpp];
    if dst_fmt == PixelFormat::RGBA8_SRGB {
        fill_px.copy_from_slice(&fill_rgba);
    } else {
        let policy = ConvertPolicy::permissive()
            .with_accelerators(crate::format::DEFAULT_ACCELERATORS)
            .with_color_services(cs);
        let fill_plan = RowPlan::build(&PixelFormat::RGBA8_SRGB, &dst_fmt, &policy, None)
            .map_err(|e| at!(PipeError::Op(format!("canvas fill conversion failed: {e}"))))?;
        fill_plan
            .convert_row(&fill_rgba, &mut fill_px, 1)
            .map_err(|e| at!(PipeError::Op(format!("canvas fill conversion failed: {e}"))))?;
    }

    // If an alpha channel had to be appended to an opaque source, convert source within its
    // own color space (no primaries/transfer/gamut change). Otherwise blit source bytes verbatim.
    let promoted_src = if dst_fmt == orig_fmt {
        None
    } else {
        Some(convert_pixel_buf(
            buf, &dst_fmt, cs, false, limits, mem, pulse,
        )?)
    };
    let promoted_bytes = promoted_src.as_ref().map_or(0u64, |b| {
        (b.as_view().row_bytes() as u64).saturating_mul(u64::from(b.height()))
    });

    mem.charge(dst_total as u64)?;
    let px_count = (canvas.width as usize) * (canvas.height as usize);
    let mut raw = Vec::new();
    raw.try_reserve_exact(dst_total).map_err(|_| {
        at!(PipeError::LimitExceeded(
            "extend canvas allocation failed".to_string()
        ))
    })?;
    for _ in 0..px_count {
        raw.extend_from_slice(&fill_px);
    }
    let mut out = PixelBuf::from_bytes(raw, canvas.width, canvas.height, dst_fmt)
        .map_err(|e| at!(PipeError::Op(e.to_string())))?;

    let src_ref = promoted_src.as_ref().unwrap_or(buf);
    let cw = canvas.width as i64;
    let ch = canvas.height as i64;
    let sw = src_ref.width() as i64;
    let sh = src_ref.height() as i64;
    let sx_start = (-i64::from(offset_x)).max(0).min(sw);
    let sx_end = (cw - i64::from(offset_x)).max(0).min(sw);
    let copy_cols = (sx_end - sx_start).max(0) as usize;
    if copy_cols > 0 {
        let sview = src_ref.as_view();
        let mut dview = out.as_view_mut();
        let dx_start = (sx_start + i64::from(offset_x)) as usize;
        let s_off = (sx_start as usize) * dst_bpp;
        let d_off = dx_start * dst_bpp;
        let copy_len = copy_cols * dst_bpp;
        for sy in 0..sh {
            let dy = sy + i64::from(offset_y);
            if dy < 0 || dy >= ch {
                continue;
            }
            let srow = sview.row(sy as u32);
            let drow = dview.row_mut(dy as u32);
            drow[d_off..d_off + copy_len].copy_from_slice(&srow[s_off..s_off + copy_len]);
        }
    }

    if promoted_src.is_some() {
        drop(promoted_src);
        mem.release(promoted_bytes);
    }
    Ok(out)
}

pub(super) fn apply_filter_buf(
    buf: &PixelBuf,
    op: &FilterNodeOp,
    cs: &ColorServices,
    run: &Run<'_>,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
) -> PipeResult<PixelBuf> {
    #[cfg(not(feature = "std"))]
    {
        let _ = (buf, op, cs, run, limits, mem);
        Err(at!(PipeError::Op(
            "canonical filter node requires the 'std' feature (zenfilters)".to_string(),
        )))
    }
    #[cfg(feature = "std")]
    {
        use zenfilters::recipe::{FilterOp as FOp, FilterRecipe};

        #[cfg(feature = "zennode")]
        if let FilterNodeOp::Zennode {
            schema_id, params, ..
        } = op
        {
            #[cfg(not(feature = "nodes-filters"))]
            {
                let _ = (schema_id, params);
                return Err(at!(PipeError::Op(
                    "FilterNodeOp::Zennode requires the 'nodes-filters' feature".to_string(),
                )));
            }
            #[cfg(feature = "nodes-filters")]
            {
                let registry = crate::full_registry();
                let def = registry.get(schema_id).ok_or_else(|| {
                    at!(PipeError::Op(format!(
                        "unknown zennode filter schema '{schema_id}'"
                    )))
                })?;
                // Coerce JSON scalar numbers/strings to the schema's declared param type.
                let schema = def.schema();
                let mut coerced = zennode::ParamMap::new();
                for (k, v) in params.iter() {
                    let target_ty = schema
                        .params
                        .iter()
                        .find(|p| p.name == k.as_str())
                        .map(|p| &p.kind);
                    let val = match (target_ty, v) {
                        (Some(zennode::ParamKind::Float { .. }), zennode::ParamValue::I32(i)) => {
                            zennode::ParamValue::F32(*i as f32)
                        }
                        (Some(zennode::ParamKind::Float { .. }), zennode::ParamValue::U32(u)) => {
                            zennode::ParamValue::F32(*u as f32)
                        }
                        (Some(zennode::ParamKind::U32 { .. }), zennode::ParamValue::I32(i))
                            if *i >= 0 =>
                        {
                            zennode::ParamValue::U32(*i as u32)
                        }
                        (Some(zennode::ParamKind::Enum { .. }), zennode::ParamValue::Str(s)) => {
                            zennode::ParamValue::Enum(s.clone())
                        }
                        _ => v.clone(),
                    };
                    coerced.insert(k.clone(), val);
                }
                let instance = registry.create(schema_id, &coerced).map_err(|e| {
                    at!(PipeError::Op(format!(
                        "invalid zennode filter '{schema_id}': {e}"
                    )))
                })?;
                let filter = zenfilters::zennode_defs::node_to_filter(instance.as_ref())
                    .ok_or_else(|| {
                        at!(PipeError::Op(format!(
                            "zennode '{schema_id}' is not a supported zenfilters filter"
                        )))
                    })?;

                let src_fmt = buf.format().clone();
                let (primaries, white) = match *src_fmt.color() {
                    ColorSpace::Rgb {
                        primaries,
                        diffuse_white,
                        ..
                    } => (primaries, diffuse_white.unwrap_or(DiffuseWhite::BT2408)),
                    _ => (Primaries::Bt709, DiffuseWhite::BT2408),
                };
                let linear_fmt = PixelFormat::new(
                    SampleLayout::RGBAF32,
                    ColorSpace::rgb(
                        primaries,
                        Transfer::Linear,
                        SignalRange::Full,
                        AlphaMode::Straight,
                        Some(white),
                    ),
                )
                .map_err(|error| at!(PipeError::Op(error.to_string())))?;
                let lin_buf =
                    convert_pixel_buf(buf, &linear_fmt, cs, false, limits, mem, run.pulse())?;
                let lin_size = (lin_buf.as_view().row_bytes() as u64)
                    .saturating_mul(u64::from(lin_buf.height()));
                let lin_bytes = lin_buf
                    .as_view()
                    .to_contiguous_bytes()
                    .map_err(|e| at!(PipeError::Op(e.to_string())))?;
                let src_f32: &[f32] = bytemuck::cast_slice(&lin_bytes);
                let f32_bytes = (src_f32.len() as u64).saturating_mul(4);
                mem.check_transient(f32_bytes.saturating_mul(2))?;
                let mut dst_f32 = Vec::new();
                dst_f32.try_reserve_exact(src_f32.len()).map_err(|_| {
                    at!(PipeError::LimitExceeded(
                        "zennode filter destination buffer allocation failed".to_string()
                    ))
                })?;
                dst_f32.resize(src_f32.len(), 0.0f32);

                let cfg = zenfilters::PipelineConfig::new(zenfilters::WorkingSpace::Oklab)
                    .with_primaries(primaries);
                let mut pipeline = zenfilters::Pipeline::new(cfg).map_err(|e| {
                    at!(PipeError::Op(format!("filter pipeline config failed: {e}")))
                })?;
                pipeline.push(filter);
                let mut ctx = zenfilters::FilterContext::new();
                run.pulse()
                    .check()
                    .map_err(|r| at!(PipeError::Stopped(r)))?;
                pipeline
                    .apply_with_pulse(
                        src_f32,
                        &mut dst_f32,
                        buf.width(),
                        buf.height(),
                        4,
                        &mut ctx,
                        Some(run.pulse()),
                    )
                    .map_err(|e| match e.error() {
                        zenfilters::PipelineError::Cancelled(r) => at!(PipeError::Stopped(*r)),
                        _ => at!(PipeError::Op(format!(
                            "zennode filter '{schema_id}' failed: {e}"
                        ))),
                    })?;
                drop(ctx);
                drop(lin_bytes);
                drop(lin_buf);
                mem.release(lin_size);
                mem.charge(f32_bytes)?;
                let mut out_bytes = Vec::new();
                out_bytes
                    .try_reserve_exact(dst_f32.len() * 4)
                    .map_err(|_| {
                        at!(PipeError::LimitExceeded(
                            "zennode filter output buffer allocation failed".to_string()
                        ))
                    })?;
                out_bytes.extend_from_slice(bytemuck::cast_slice(&dst_f32));
                drop(dst_f32);
                let filtered_lin =
                    PixelBuf::from_bytes(out_bytes, buf.width(), buf.height(), linear_fmt)
                        .map_err(|e| at!(PipeError::Op(e.to_string())))?;
                let result = convert_pixel_buf(
                    &filtered_lin,
                    &src_fmt,
                    cs,
                    false,
                    limits,
                    mem,
                    run.pulse(),
                )?;
                drop(filtered_lin);
                mem.release(f32_bytes);
                return Ok(result);
            }
        }

        let fop = match *op {
            FilterNodeOp::Exposure { stops, .. } => FOp::exposure(stops),
            FilterNodeOp::Contrast { amount, .. } => FOp::contrast(amount),
            FilterNodeOp::Saturation { amount, .. } => FOp::saturation((1.0 + amount).max(0.0)),
            FilterNodeOp::Vibrance { amount, .. } => FOp::vibrance(amount, 0.5),
            FilterNodeOp::Blur { sigma, .. } => FOp::blur(sigma),
            FilterNodeOp::Sharpen { amount, radius, .. } => FOp::sharpen(radius, amount),
            FilterNodeOp::Grayscale { .. } => Ok(FOp::Grayscale),
            FilterNodeOp::Sepia { amount, .. } => FOp::sepia(amount),
            #[cfg(feature = "zennode")]
            FilterNodeOp::Zennode { .. } => unreachable!("handled above"),
        }
        .map_err(|e| at!(PipeError::Op(format!("invalid filter parameter: {e}"))))?;

        let recipe = FilterRecipe::new()
            .with_op(fop)
            .map_err(|e| at!(PipeError::Op(e.to_string())))?;

        let src_fmt = buf.format().clone();
        let (primaries, white, has_alpha) = match *src_fmt.color() {
            ColorSpace::Rgb {
                primaries,
                diffuse_white: white,
                alpha,
                ..
            } => (
                primaries,
                white.unwrap_or(DiffuseWhite::BT2408),
                matches!(alpha, AlphaMode::Straight | AlphaMode::Premultiplied),
            ),
            _ => (Primaries::Bt709, DiffuseWhite::BT2408, false),
        };
        let linear_layout = if has_alpha {
            SampleLayout::RGBAF32
        } else {
            SampleLayout::RGBF32
        };
        let linear_fmt = PixelFormat::new(
            linear_layout,
            ColorSpace::rgb(
                primaries,
                Transfer::Linear,
                SignalRange::Full,
                if has_alpha {
                    AlphaMode::Straight
                } else {
                    AlphaMode::None
                },
                Some(white),
            ),
        )
        .map_err(|error| at!(PipeError::Op(error.to_string())))?;
        let lin_buf = convert_pixel_buf(buf, &linear_fmt, cs, false, limits, mem, run.pulse())?;
        let lin_size =
            (lin_buf.as_view().row_bytes() as u64).saturating_mul(u64::from(lin_buf.height()));
        let prepared = recipe
            .prepare(primaries, white, buf.width(), buf.height(), has_alpha)
            .map_err(|e| at!(PipeError::Op(format!("filter prepare failed: {e}"))))?;
        let lin_bytes = lin_buf
            .as_view()
            .to_contiguous_bytes()
            .map_err(|e| at!(PipeError::Op(e.to_string())))?;
        let src_f32: &[f32] = bytemuck::cast_slice(&lin_bytes);
        let f32_bytes = (src_f32.len() as u64).saturating_mul(4);
        let scratch_bytes = prepared.total_workspace_bytes();
        mem.check_transient(f32_bytes.saturating_add(scratch_bytes))?;
        let mut dst_f32 = Vec::new();
        dst_f32.try_reserve_exact(src_f32.len()).map_err(|_| {
            at!(PipeError::LimitExceeded(
                "filter destination buffer allocation failed".to_string()
            ))
        })?;
        dst_f32.resize(src_f32.len(), 0.0f32);
        let mut ctx = zenfilters::FilterContext::new();
        run.pulse()
            .check()
            .map_err(|r| at!(PipeError::Stopped(r)))?;
        prepared
            .apply_with_pulse(src_f32, &mut dst_f32, &mut ctx, Some(run.pulse()))
            .map_err(|e| match e.error() {
                zenfilters::PipelineError::Cancelled(r) => at!(PipeError::Stopped(*r)),
                _ => at!(PipeError::Op(format!("filter execution failed: {e}"))),
            })?;
        run.pulse()
            .check()
            .map_err(|r| at!(PipeError::Stopped(r)))?;
        drop(ctx);
        drop(lin_bytes);
        drop(lin_buf);
        mem.release(lin_size);
        mem.check_transient(f32_bytes.saturating_mul(2))?;
        mem.charge(f32_bytes)?;
        let mut out_bytes = Vec::new();
        out_bytes
            .try_reserve_exact(dst_f32.len() * 4)
            .map_err(|_| {
                at!(PipeError::LimitExceeded(
                    "filter output byte buffer allocation failed".to_string()
                ))
            })?;
        out_bytes.extend_from_slice(bytemuck::cast_slice(&dst_f32));
        drop(dst_f32);
        let filtered_lin = PixelBuf::from_bytes(out_bytes, buf.width(), buf.height(), linear_fmt)
            .map_err(|e| at!(PipeError::Op(e.to_string())))?;
        let result =
            convert_pixel_buf(&filtered_lin, &src_fmt, cs, false, limits, mem, run.pulse())?;
        drop(filtered_lin);
        mem.release(f32_bytes);
        Ok(result)
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn exec_filter<'io>(
    src: &NodeValue<'io>,
    op: &FilterNodeOp,
    cs: &ColorServices,
    engine: &Engine,
    run: &Run<'_>,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
) -> PipeResult<NodeValue<'io>> {
    #[cfg(feature = "media")]
    if let NodeValue::VideoStream {
        bytes,
        container,
        ops,
    } = src
    {
        let mut next_ops = ops.clone();
        next_ops.push(DeferredVideoOp::Filter(op.clone()));
        return Ok(NodeValue::VideoStream {
            bytes,
            container: container.clone(),
            ops: next_ops,
        });
    }
    map_frames(src, engine, run, limits, mem, |buf, mem| {
        apply_filter_buf(buf, op, cs, run, limits, mem)
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn exec_composite<'io>(
    canvas_val: &NodeValue<'io>,
    fg_val: &NodeValue<'io>,
    comp: &CompositeOp,
    cs: &ColorServices,
    engine: &Engine,
    run: &Run<'_>,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
) -> PipeResult<NodeValue<'io>> {
    let fg_buf = materialize_first_still(fg_val, cs, engine, run, limits, mem)?;
    let fg_buf_sz =
        (fg_buf.as_view().row_bytes() as u64).saturating_mul(u64::from(fg_buf.height()));
    let lin_fmt = PixelFormat::RGBAF32_LINEAR;
    let fg_lin = convert_pixel_buf(&fg_buf, &lin_fmt, cs, false, limits, mem, run.pulse())?;
    drop(fg_buf);
    mem.release(fg_buf_sz);
    let fg_lin_sz =
        (fg_lin.as_view().row_bytes() as u64).saturating_mul(u64::from(fg_lin.height()));
    let fw = fg_lin.width() as i64;
    let fh = fg_lin.height() as i64;
    let fg_bytes = fg_lin
        .as_view()
        .to_contiguous_bytes()
        .map_err(|e| at!(PipeError::Op(e.to_string())))?;
    let fg_f32: &[f32] = bytemuck::cast_slice(&fg_bytes);

    let out_val = map_frames(canvas_val, engine, run, limits, mem, |canvas_buf, mem| {
        let orig_fmt = canvas_buf.format().clone();
        let mut dst_lin =
            convert_pixel_buf(canvas_buf, &lin_fmt, cs, false, limits, mem, run.pulse())?;
        let dst_lin_sz =
            (dst_lin.as_view().row_bytes() as u64).saturating_mul(u64::from(dst_lin.height()));
        let cw = dst_lin.width() as i64;
        let ch = dst_lin.height() as i64;
        {
            let mut dst_view = dst_lin.as_view_mut();
            let dst_raw = dst_view.as_contiguous_bytes_mut().ok_or_else(|| {
                at!(PipeError::Op(
                    "composite destination not contiguous".to_string()
                ))
            })?;
            let dst_f32: &mut [f32] = bytemuck::cast_slice_mut(dst_raw);

            for sy in 0..fh {
                let dy = sy + i64::from(comp.y);
                if dy < 0 || dy >= ch {
                    continue;
                }
                for sx in 0..fw {
                    let dx = sx + i64::from(comp.x);
                    if dx < 0 || dx >= cw {
                        continue;
                    }
                    let s0 = ((sy * fw + sx) as usize) * 4;
                    let d0 = ((dy * cw + dx) as usize) * 4;
                    let sr = fg_f32[s0];
                    let sg = fg_f32[s0 + 1];
                    let sb = fg_f32[s0 + 2];
                    let sa = (fg_f32[s0 + 3] * comp.opacity).clamp(0.0, 1.0);

                    let dr = dst_f32[d0];
                    let dg = dst_f32[d0 + 1];
                    let db = dst_f32[d0 + 2];
                    let da = dst_f32[d0 + 3];

                    if comp.blend == BlendKind::Copy {
                        dst_f32[d0] = sr;
                        dst_f32[d0 + 1] = sg;
                        dst_f32[d0 + 2] = sb;
                        dst_f32[d0 + 3] = sa;
                    } else {
                        // Exact W3C Compositing & Blending Level 1 formula:
                        //   C_out_premul = sa*(1-da)*Cs + da*(1-sa)*Cd + sa*da*B(Cs, Cd)
                        //   out_a        = sa + da*(1-sa)
                        // Preserve every positive float alpha (including 2^-24) and handle
                        // exactly-zero alpha explicitly.
                        let (br, bg, bb) = match comp.blend {
                            BlendKind::SourceOver | BlendKind::Copy => (sr, sg, sb),
                            BlendKind::Multiply => (sr * dr, sg * dg, sb * db),
                            BlendKind::Screen => (
                                1.0 - (1.0 - sr) * (1.0 - dr),
                                1.0 - (1.0 - sg) * (1.0 - dg),
                                1.0 - (1.0 - sb) * (1.0 - db),
                            ),
                        };
                        let out_a64 = f64::from(sa) + f64::from(da) * (1.0 - f64::from(sa));
                        let out_a = out_a64 as f32;
                        if out_a64 > 0.0 && out_a > 0.0 {
                            // Divide in f64 so even subnormal positive f32 alphas (e.g. 2^-129,
                            // 2^-149) normalize cleanly without overflowing a 1/out_a reciprocal.
                            let sa64 = f64::from(sa);
                            let da64 = f64::from(da);
                            let w_src = sa64 * (1.0 - da64);
                            let w_dst = da64 * (1.0 - sa64);
                            let w_blend = sa64 * da64;
                            dst_f32[d0] = ((w_src * f64::from(sr)
                                + w_dst * f64::from(dr)
                                + w_blend * f64::from(br))
                                / out_a64) as f32;
                            dst_f32[d0 + 1] = ((w_src * f64::from(sg)
                                + w_dst * f64::from(dg)
                                + w_blend * f64::from(bg))
                                / out_a64) as f32;
                            dst_f32[d0 + 2] = ((w_src * f64::from(sb)
                                + w_dst * f64::from(db)
                                + w_blend * f64::from(bb))
                                / out_a64) as f32;
                            dst_f32[d0 + 3] = out_a;
                        } else {
                            dst_f32[d0] = 0.0;
                            dst_f32[d0 + 1] = 0.0;
                            dst_f32[d0 + 2] = 0.0;
                            dst_f32[d0 + 3] = 0.0;
                        }
                    }
                }
            }
        }
        let converted =
            convert_pixel_buf(&dst_lin, &orig_fmt, cs, false, limits, mem, run.pulse())?;
        drop(dst_lin);
        mem.release(dst_lin_sz);
        Ok(converted)
    });
    drop(fg_bytes);
    drop(fg_lin);
    mem.release(fg_lin_sz);
    out_val
}

#[cfg(all(test, feature = "std"))]
mod stop_reason_tests {
    use super::*;
    use crate::canonical::graph::{GraphBuilder, SlotName};
    use core::sync::atomic::{AtomicUsize, Ordering};
    use enough::StopReason;
    use zenlayout::Size;

    struct CountdownReasonStop {
        allow_checks: usize,
        checks: Arc<AtomicUsize>,
        reason: StopReason,
    }

    impl enough::Stop for CountdownReasonStop {
        fn check(&self) -> Result<(), StopReason> {
            let n = self.checks.fetch_add(1, Ordering::SeqCst);
            if n >= self.allow_checks {
                Err(self.reason)
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn canonical_filter_mid_execution_preserves_stop_reason() {
        let mut builder = GraphBuilder::new();
        let canvas = builder
            .image(ImageOp::Canvas {
                size: Size {
                    width: 128,
                    height: 128,
                },
                fill_rgba: [80, 140, 210, 255],
            })
            .unwrap();
        let blurred = builder
            .image(ImageOp::Filter(FilterNodeOp::Blur {
                src: canvas,
                sigma: 2.0,
            }))
            .unwrap();
        builder
            .output(OutputOp::Pixels {
                src: blurred,
                slot: SlotName::new("out").unwrap(),
                format: None,
            })
            .unwrap();
        let job = CanonicalJob::from_graph(builder.finish().unwrap());
        let rt = PipelineRuntime::new(
            Arc::new(Engine::new(zencodec::CodecSet::new()).unwrap()),
            HostServices::new(),
        );

        for reason in [StopReason::TimedOut, StopReason::Cancelled] {
            let baseline_checks = Arc::new(AtomicUsize::new(0));
            let baseline_pulse =
                SharedPulse::new(zencodec::how_far::StopOnly::new(CountdownReasonStop {
                    allow_checks: usize::MAX,
                    checks: Arc::clone(&baseline_checks),
                    reason,
                }));
            let _ = rt
                .prepare(&job, Bindings::new())
                .unwrap()
                .run_with_pulse(baseline_pulse)
                .unwrap();
            let total = baseline_checks.load(Ordering::SeqCst);
            assert!(
                total >= 6,
                "expected filter pipeline to poll pulse inside apply_with_pulse, saw {total}"
            );

            let filter_checks = Arc::new(AtomicUsize::new(0));
            let filter_pulse =
                SharedPulse::new(zencodec::how_far::StopOnly::new(CountdownReasonStop {
                    allow_checks: total / 2,
                    checks: Arc::clone(&filter_checks),
                    reason,
                }));
            let err = rt
                .prepare(&job, Bindings::new())
                .unwrap()
                .run_with_pulse(filter_pulse)
                .unwrap_err();
            assert!(
                matches!(err.error(), PipeError::Stopped(r) if *r == reason),
                "expected PipeError::Stopped({reason:?}) mid-filter, got: {err:?}"
            );
        }
    }
}
