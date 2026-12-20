use super::*;

// =============================================================================
// Out-of-line estimation helpers (keep iterative estimator stack frame tiny)
// =============================================================================

#[inline(never)]
pub(super) fn estimate_unary_op(
    op: &NodeOp,
    upstream: SourceInfo,
    est: &mut ResourceEstimate,
) -> crate::PipeResult<SourceInfo> {
    match op {
        NodeOp::Crop { w, h, .. } => {
            est.streaming_bytes += strip_mem(*w, &upstream.format);
            Ok(SourceInfo {
                width: *w,
                height: *h,
                format: upstream.format,
            })
        }

        NodeOp::Resize { w, h, .. } => {
            // Cost-aware: f32 linear sources use ResizeF32Source (no u8 roundtrip).
            let out_fmt = if upstream.format == format::RGBAF32_LINEAR {
                format::RGBAF32_LINEAR
            } else {
                format::RGBA8_SRGB
            };
            let kernel_rows = 16u64;
            est.streaming_bytes += kernel_rows
                * upstream.width as u64
                * upstream.format.layout().bytes_per_pixel() as u64;
            est.streaming_bytes += strip_mem(*w, &out_fmt);
            Ok(SourceInfo {
                width: *w,
                height: *h,
                format: out_fmt,
            })
        }

        NodeOp::Constrain {
            w,
            h,
            mode,
            orientation,
            ..
        } => estimate_constrain(*w, *h, *mode, *orientation, upstream, est),

        NodeOp::Layout { plan, .. } => Ok(estimate_layout(plan, upstream, est)),

        NodeOp::ResizeAdvanced(config) => {
            let out_w = config.total_output_width();
            let out_h = config.total_output_height();
            let kernel_rows = 16u64;
            est.streaming_bytes += kernel_rows
                * upstream.width as u64
                * upstream.format.layout().bytes_per_pixel() as u64;
            est.streaming_bytes += strip_mem(out_w, &format::RGBA8_SRGB);
            Ok(SourceInfo {
                width: out_w,
                height: out_h,
                format: format::RGBA8_SRGB,
            })
        }

        NodeOp::Orient(_) | NodeOp::AutoOrient(_) => {
            let orientation = match op {
                NodeOp::Orient(o) => *o,
                NodeOp::AutoOrient(exif) => zenlayout::Orientation::from_exif(*exif)
                    .unwrap_or(zenlayout::Orientation::Identity),
                _ => unreachable!(),
            };
            let (out_w, out_h) = if orientation.swaps_axes() {
                (upstream.height, upstream.width)
            } else {
                (upstream.width, upstream.height)
            };
            if !orientation.is_identity() {
                est.materializes = true;
                let mat = upstream.width as u64
                    * upstream.height as u64
                    * format::RGBA8_SRGB.layout().bytes_per_pixel() as u64;
                est.materialization_bytes = est.materialization_bytes.max(mat);
            }
            Ok(SourceInfo {
                width: out_w,
                height: out_h,
                format: format::RGBA8_SRGB,
            })
        }

        NodeOp::PixelTransform(_) => {
            est.streaming_bytes += strip_mem(upstream.width, &upstream.format);
            Ok(upstream)
        }

        #[cfg(feature = "std")]
        NodeOp::Filter(pipeline) => {
            let (out_w, out_h) = pipeline.output_dimensions(upstream.width, upstream.height);
            if (out_w, out_h) != (upstream.width, upstream.height) {
                let mat = upstream.width as u64
                    * upstream.height as u64
                    * format::RGBAF32_LINEAR.layout().bytes_per_pixel() as u64;
                est.materialization_bytes = est.materialization_bytes.max(mat);
            } else if pipeline.has_neighborhood_filter() {
                let overlap = pipeline.max_neighborhood_radius(upstream.width, upstream.height);
                let rows = 16u64 + 2 * overlap as u64;
                est.streaming_bytes += rows
                    * upstream.width as u64
                    * format::RGBAF32_LINEAR.layout().bytes_per_pixel() as u64;
            }
            est.streaming_bytes += strip_mem(out_w, &format::RGBAF32_LINEAR);
            Ok(SourceInfo {
                width: out_w,
                height: out_h,
                format: format::RGBAF32_LINEAR,
            })
        }

        #[cfg(feature = "std")]
        NodeOp::IccTransform { .. } => {
            est.streaming_bytes += strip_mem(upstream.width, &upstream.format);
            Ok(upstream)
        }

        #[cfg(all(feature = "std", feature = "tonemap"))]
        NodeOp::ToneMap(render) => {
            let has_alpha = crate::format::format_has_alpha(&upstream.format);
            let layout = if has_alpha {
                zenpixels::SampleLayout::RGBA8
            } else {
                zenpixels::SampleLayout::RGB8
            };
            let alpha = if has_alpha {
                zenpixels::AlphaMode::Straight
            } else {
                zenpixels::AlphaMode::None
            };
            let out_fmt = PixelFormat::new(
                layout,
                zenpixels::ColorSpace::rgb(
                    render.target_primaries,
                    zenpixels::Transfer::Srgb,
                    zenpixels::SignalRange::Full,
                    alpha,
                    None,
                ),
            )
            .unwrap_or(if has_alpha {
                format::RGBA8_SRGB
            } else {
                format::RGB8_SRGB
            });
            est.streaming_bytes += strip_mem(upstream.width, &out_fmt);
            Ok(SourceInfo {
                width: upstream.width,
                height: upstream.height,
                format: out_fmt,
            })
        }

        NodeOp::RemoveAlpha { .. } => {
            let out_fmt = format::RGB8_SRGB;
            if !crate::format::format_has_alpha(&upstream.format) {
                return Ok(SourceInfo {
                    width: upstream.width,
                    height: upstream.height,
                    format: out_fmt,
                });
            }
            est.streaming_bytes += strip_mem(upstream.width, &out_fmt);
            Ok(SourceInfo {
                width: upstream.width,
                height: upstream.height,
                format: out_fmt,
            })
        }

        NodeOp::AddAlpha => {
            let out_fmt = format::RGBA8_SRGB;
            est.streaming_bytes += strip_mem(upstream.width, &out_fmt);
            Ok(SourceInfo {
                width: upstream.width,
                height: upstream.height,
                format: out_fmt,
            })
        }

        NodeOp::Overlay {
            width: ov_w,
            height: ov_h,
            format: ov_fmt,
            ..
        } => {
            let ov_mem = *ov_w as u64 * *ov_h as u64 * ov_fmt.layout().bytes_per_pixel() as u64;
            est.streaming_bytes += ov_mem;
            est.streaming_bytes += strip_mem(upstream.width, &format::RGBAF32_LINEAR_PREMUL);
            Ok(SourceInfo {
                width: upstream.width,
                height: upstream.height,
                format: format::RGBAF32_LINEAR_PREMUL,
            })
        }

        NodeOp::ExpandCanvas {
            left,
            top,
            right,
            bottom,
            ..
        }
        | NodeOp::ExtendCanvas {
            left,
            top,
            right,
            bottom,
            ..
        } => {
            // Use checked_add so an estimate that would wrap u32 is rejected
            // before downstream limit checks see an undercount (audit H7).
            let new_w = upstream
                .width
                .checked_add(*left)
                .and_then(|v| v.checked_add(*right))
                .ok_or_else(|| {
                    at!(PipeError::LimitExceeded(alloc::format!(
                        "ExpandCanvas estimate width overflow: w={} left={left} right={right}",
                        upstream.width
                    )))
                })?;
            let new_h = upstream
                .height
                .checked_add(*top)
                .and_then(|v| v.checked_add(*bottom))
                .ok_or_else(|| {
                    at!(PipeError::LimitExceeded(alloc::format!(
                        "ExpandCanvas estimate height overflow: h={} top={top} bottom={bottom}",
                        upstream.height
                    )))
                })?;
            Ok(SourceInfo {
                width: new_w,
                height: new_h,
                format: upstream.format,
            })
        }

        NodeOp::FillRect { .. }
        | NodeOp::CropWhitespace { .. }
        | NodeOp::Analyze(_)
        | NodeOp::Materialize { .. } => {
            est.materializes = true;
            let mat = upstream.width as u64
                * upstream.height as u64
                * upstream.format.layout().bytes_per_pixel() as u64;
            est.materialization_bytes = est.materialization_bytes.max(mat);
            Ok(upstream)
        }

        NodeOp::Source
        | NodeOp::Output
        | NodeOp::LayoutComposite { .. }
        | NodeOp::Composite { .. } => {
            unreachable!("handled directly in estimate_from_output")
        }
    }
}

#[inline(never)]
pub(super) fn estimate_constrain(
    w: Option<u32>,
    h: Option<u32>,
    mode: zenlayout::ConstraintMode,
    orientation: Option<u8>,
    upstream: SourceInfo,
    est: &mut ResourceEstimate,
) -> crate::PipeResult<SourceInfo> {
    let (in_w, in_h) = if let Some(exif) = orientation {
        let o = zenlayout::Orientation::from_exif(exif).unwrap_or(zenlayout::Orientation::Identity);
        if o.swaps_axes() {
            (upstream.height, upstream.width)
        } else {
            (upstream.width, upstream.height)
        }
    } else {
        (upstream.width, upstream.height)
    };
    let mut pipeline = zenlayout::Pipeline::new(in_w, in_h);
    if let Some(exif) = orientation {
        pipeline = pipeline.auto_orient(exif);
    }
    pipeline = pipeline.constrain(build_constraint(mode, w, h));
    let (ideal, request) = pipeline
        .plan()
        .map_err(|e| PipeError::Op(alloc::format!("estimate layout plan failed: {e}")))?;
    let offer = zenlayout::DecoderOffer::full_decode(in_w, in_h);
    let plan = ideal.finalize(&request, &offer);
    let out_w = plan.canvas.width;
    let out_h = plan.canvas.height;
    let kernel_rows = 16u64;
    est.streaming_bytes +=
        kernel_rows * upstream.width as u64 * upstream.format.layout().bytes_per_pixel() as u64;
    est.streaming_bytes += strip_mem(out_w, &format::RGBA8_SRGB);
    if let Some(exif) = orientation {
        let o = zenlayout::Orientation::from_exif(exif).unwrap_or(zenlayout::Orientation::Identity);
        if o.swaps_axes() {
            est.materializes = true;
            let mat = upstream.width as u64
                * upstream.height as u64
                * upstream.format.layout().bytes_per_pixel() as u64;
            est.materialization_bytes = est.materialization_bytes.max(mat);
        }
    }
    Ok(SourceInfo {
        width: out_w,
        height: out_h,
        format: format::RGBA8_SRGB,
    })
}

#[inline(never)]
pub(super) fn estimate_layout(
    plan: &zenlayout::LayoutPlan,
    upstream: SourceInfo,
    est: &mut ResourceEstimate,
) -> SourceInfo {
    let out_w = plan.canvas.width;
    let out_h = plan.canvas.height;
    let kernel_rows = 16u64;
    est.streaming_bytes +=
        kernel_rows * upstream.width as u64 * upstream.format.layout().bytes_per_pixel() as u64;
    est.streaming_bytes += strip_mem(out_w, &format::RGBA8_SRGB);
    let o = plan.remaining_orientation;
    if plan.resize_is_identity
        && plan.effects.iter().all(|e| e.before_resize)
        && !o.is_identity()
        && o != zenlayout::Orientation::FlipH
    {
        let input = plan
            .effects
            .iter()
            .rev()
            .find(|e| e.before_resize)
            .map_or((upstream.width, upstream.height), |e| {
                (e.output_dims.width, e.output_dims.height)
            });
        let (tw, th) = plan.trim.map_or(input, |t| (t.width, t.height));
        let frame = tw as u64 * th as u64 * format::RGBA8_SRGB.layout().bytes_per_pixel() as u64;
        est.materializes = true;
        est.materialization_bytes = est.materialization_bytes.max(frame.saturating_mul(2));
    }
    if !plan.effects.is_empty() {
        let (mut mw, mut mh) = (upstream.width, upstream.height);
        for e in &plan.effects {
            mw = mw.max(e.output_dims.width).max(e.input_dims.width);
            mh = mh.max(e.output_dims.height).max(e.input_dims.height);
        }
        let frame = mw as u64 * mh as u64 * format::RGBA8_SRGB.layout().bytes_per_pixel() as u64;
        est.materializes = true;
        est.materialization_bytes = est.materialization_bytes.max(frame.saturating_mul(2));
    }
    SourceInfo {
        width: out_w,
        height: out_h,
        format: format::RGBA8_SRGB,
    }
}

#[inline(never)]
pub(super) fn estimate_binary_op(
    op: &NodeOp,
    first: SourceInfo,
    second: SourceInfo,
    est: &mut ResourceEstimate,
) -> SourceInfo {
    match op {
        NodeOp::LayoutComposite { plan, .. } => {
            let (fg, bg) = (first, second);
            let out_w = plan.canvas.width.max(bg.width);
            let out_h = plan.canvas.height.max(bg.height);
            let kernel_rows = 16u64;
            est.streaming_bytes +=
                kernel_rows * fg.width as u64 * fg.format.layout().bytes_per_pixel() as u64;
            est.streaming_bytes += strip_mem(out_w, &format::RGBAF32_LINEAR_PREMUL);
            SourceInfo {
                width: out_w,
                height: out_h,
                format: format::RGBAF32_LINEAR_PREMUL,
            }
        }
        NodeOp::Composite { .. } => {
            let (bg, _fg) = (first, second);
            est.streaming_bytes += strip_mem(bg.width, &format::RGBAF32_LINEAR_PREMUL);
            SourceInfo {
                width: bg.width,
                height: bg.height,
                format: format::RGBAF32_LINEAR_PREMUL,
            }
        }
        _ => unreachable!("non-binary op in estimate_binary_op"),
    }
}
