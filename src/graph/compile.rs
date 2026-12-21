use super::*;

// =============================================================================
// Out-of-line compilation helpers (each leaf `#[inline(never)]` so debug stack
// usage stays O(1) and never merges all NodeOp locals into one giant frame)
// =============================================================================

pub(super) enum UnaryCompileOp {
    Op(Box<NodeOp>),
    PixelChain(Vec<Box<dyn PixelOp>>),
    #[cfg(feature = "std")]
    Filter(Box<zenfilters::Pipeline>),
    #[cfg(feature = "std")]
    FusedResizeFilter {
        w: u32,
        h: u32,
        pipeline: Box<zenfilters::Pipeline>,
    },
}

pub(super) enum BinaryCompileOp {
    Op(Box<NodeOp>),
}

#[cfg(feature = "std")]
#[inline(never)]
pub(super) fn wrap_traced_node(
    tracer: &crate::trace::Tracer,
    node_id: NodeId,
    source: Box<dyn Source>,
    trace_meta: Option<(&'static str, alloc::string::String, bool)>,
    upstream_meta: Option<&UpstreamMeta>,
) -> Box<dyn Source> {
    if let Some((name, description, materializes)) = trace_meta {
        tracer.wrap_compiled_node(
            source,
            node_id,
            name,
            || description,
            materializes,
            upstream_meta,
        )
    } else {
        source
    }
}

pub(super) fn capture_meta(source: &dyn Source) -> Option<UpstreamMeta> {
    #[cfg(feature = "std")]
    {
        Some(UpstreamMeta::from_source(source))
    }
    #[cfg(not(feature = "std"))]
    {
        Some(UpstreamMeta {
            format: source.format(),
            width: source.width(),
            height: source.height(),
        })
    }
}

pub(super) fn ensure_fmt(
    source: Box<dyn Source>,
    target: PixelFormat,
    _reason: &'static str,
    #[cfg(feature = "std")] tracer: &crate::trace::Tracer,
) -> crate::PipeResult<Box<dyn Source>> {
    #[cfg(feature = "std")]
    {
        tracer.ensure_format(source, target, _reason)
    }
    #[cfg(not(feature = "std"))]
    {
        ensure_format(source, target)
    }
}

#[inline(never)]
pub(super) fn apply_unary_op(
    action: UnaryCompileOp,
    upstream: Box<dyn Source>,
    #[cfg(feature = "std")] tracer: &crate::trace::Tracer,
) -> crate::PipeResult<(Box<dyn Source>, Option<UpstreamMeta>)> {
    match action {
        UnaryCompileOp::PixelChain(ops) => {
            let meta = capture_meta(upstream.as_ref());
            let mut transform = TransformSource::new(upstream);
            for op in ops {
                transform = transform.push_boxed(op);
            }
            Ok((Box::new(transform), meta))
        }
        #[cfg(feature = "std")]
        UnaryCompileOp::Filter(pipeline) => compile_filter_source(upstream, *pipeline, tracer),
        #[cfg(feature = "std")]
        UnaryCompileOp::FusedResizeFilter { w, h, pipeline } => {
            compile_fused_resize_filter(upstream, w, h, *pipeline, tracer)
        }
        UnaryCompileOp::Op(op) => match *op {
            NodeOp::Output => {
                let meta = capture_meta(upstream.as_ref());
                Ok((upstream, meta))
            }
            NodeOp::Layout { plan, filter } => compile_layout(
                upstream,
                plan,
                filter,
                #[cfg(feature = "std")]
                tracer,
            ),
            NodeOp::Crop { x, y, w, h } => {
                let meta = capture_meta(upstream.as_ref());
                Ok((Box::new(CropSource::new(upstream, x, y, w, h)?), meta))
            }
            NodeOp::Resize {
                w,
                h,
                filter,
                sharpen_percent,
            } => compile_resize(
                upstream,
                w,
                h,
                filter,
                sharpen_percent,
                #[cfg(feature = "std")]
                tracer,
            ),
            NodeOp::Constrain { .. } => compile_constrain(
                upstream,
                op,
                #[cfg(feature = "std")]
                tracer,
            ),
            NodeOp::ResizeAdvanced(config) => compile_resize_advanced(
                upstream,
                config,
                #[cfg(feature = "std")]
                tracer,
            ),
            NodeOp::Orient(orientation) => compile_orient_source(
                upstream,
                orientation,
                #[cfg(feature = "std")]
                tracer,
            ),
            NodeOp::AutoOrient(exif) => {
                let orientation = zenlayout::Orientation::from_exif(exif)
                    .unwrap_or(zenlayout::Orientation::Identity);
                compile_orient_source(
                    upstream,
                    orientation,
                    #[cfg(feature = "std")]
                    tracer,
                )
            }
            #[cfg(feature = "std")]
            NodeOp::IccTransform { src_icc, dst_icc } => {
                let meta = capture_meta(upstream.as_ref());
                Ok((
                    Box::new(crate::sources::IccTransformSource::new(
                        upstream,
                        &src_icc,
                        &dst_icc,
                        &zenpixels_convert::Lcms,
                    )?),
                    meta,
                ))
            }
            #[cfg(all(feature = "std", feature = "tonemap"))]
            NodeOp::ToneMap(render) => {
                let meta = capture_meta(upstream.as_ref());
                Ok((
                    Box::new(crate::sources::ToneMapSource::new(upstream, render)?),
                    meta,
                ))
            }
            NodeOp::RemoveAlpha { matte } => compile_remove_alpha(
                upstream,
                matte,
                #[cfg(feature = "std")]
                tracer,
            ),
            NodeOp::AddAlpha => {
                let meta = capture_meta(upstream.as_ref());
                let src_fmt = upstream.format();
                if crate::format::format_has_alpha(&src_fmt) {
                    return Ok((upstream, meta));
                }
                let color = match src_fmt.color().clone() {
                    zenpixels::ColorSpace::Gray {
                        transfer,
                        range,
                        diffuse_white,
                        ..
                    } => zenpixels::ColorSpace::rgb(
                        zenpixels::Primaries::Bt709,
                        transfer,
                        range,
                        zenpixels::AlphaMode::Straight,
                        diffuse_white,
                    ),
                    other => other.with_alpha(zenpixels::AlphaMode::Straight),
                };
                let target = PixelFormat::new(
                    zenpixels::SampleLayout::new(
                        src_fmt.layout().sample(),
                        zenpixels::ChannelOrder::Rgba,
                    ),
                    color,
                )
                .unwrap_or(format::RGBA8_SRGB);
                Ok((
                    ensure_fmt(
                        upstream,
                        target,
                        "AddAlpha",
                        #[cfg(feature = "std")]
                        tracer,
                    )?,
                    meta,
                ))
            }
            NodeOp::Overlay { .. } => compile_overlay(
                upstream,
                op,
                #[cfg(feature = "std")]
                tracer,
            ),
            NodeOp::Analyze(builder) => {
                let meta = capture_meta(upstream.as_ref());
                let mat = MaterializedSource::from_source(upstream)?;
                #[cfg(feature = "std")]
                {
                    Ok((builder(mat, tracer.appender())?, meta))
                }
                #[cfg(not(feature = "std"))]
                Ok((builder(mat)?, meta))
            }
            NodeOp::CropWhitespace {
                threshold,
                percent_padding,
            } => compile_crop_whitespace(
                upstream,
                threshold,
                percent_padding,
                #[cfg(feature = "std")]
                tracer,
            ),
            NodeOp::ExpandCanvas {
                left,
                top,
                right,
                bottom,
                bg_color,
            } => {
                let meta = capture_meta(upstream.as_ref());
                let source = extend_canvas_source(
                    upstream,
                    left,
                    top,
                    right,
                    bottom,
                    CanvasFill::Solid(bg_color),
                )?;
                Ok((source, meta))
            }
            NodeOp::ExtendCanvas {
                left,
                top,
                right,
                bottom,
                fill,
            } => {
                let meta = capture_meta(upstream.as_ref());
                let source = extend_canvas_source(upstream, left, top, right, bottom, fill)?;
                Ok((source, meta))
            }
            NodeOp::FillRect {
                x1,
                y1,
                x2,
                y2,
                color,
            } => compile_fill_rect(upstream, x1, y1, x2, y2, color),
            NodeOp::Materialize { transform, .. } => {
                let meta = capture_meta(upstream.as_ref());
                Ok((
                    Box::new(MaterializedSource::from_source_with_transform(
                        upstream, transform,
                    )?),
                    meta,
                ))
            }
            NodeOp::Source
            | NodeOp::LayoutComposite { .. }
            | NodeOp::Composite { .. }
            | NodeOp::PixelTransform(_) => {
                unreachable!("handled directly in compile_from_output")
            }
            #[cfg(feature = "std")]
            NodeOp::Filter(_) => unreachable!("handled directly in compile_from_output"),
        },
    }
}

#[inline(never)]
pub(super) fn apply_binary_op(
    action: BinaryCompileOp,
    first: Box<dyn Source>,
    second: Box<dyn Source>,
    #[cfg(feature = "std")] tracer: &crate::trace::Tracer,
) -> crate::PipeResult<(Box<dyn Source>, Option<UpstreamMeta>)> {
    let BinaryCompileOp::Op(op) = action;
    match *op {
        NodeOp::LayoutComposite { plan, filter } => compile_layout_composite(
            first,
            second,
            plan,
            filter,
            #[cfg(feature = "std")]
            tracer,
        ),
        NodeOp::Composite {
            fg_x,
            fg_y,
            blend_mode,
        } => compile_composite(
            first,
            second,
            fg_x,
            fg_y,
            blend_mode,
            #[cfg(feature = "std")]
            tracer,
        ),
        _ => unreachable!("non-binary op in apply_binary_op"),
    }
}

#[inline(never)]
pub(super) fn compile_layout(
    mut source: Box<dyn Source>,
    mut plan: zenlayout::LayoutPlan,
    filter: zenresize::Filter,
    #[cfg(feature = "std")] tracer: &crate::trace::Tracer,
) -> crate::PipeResult<(Box<dyn Source>, Option<UpstreamMeta>)> {
    let meta = capture_meta(source.as_ref());
    // Split effects by where they run relative to the resize step.
    let (before_resize, mut after_resize): (Vec<_>, Vec<_>) =
        plan.effects.iter().cloned().partition(|e| e.before_resize);
    let has_effects = !before_resize.is_empty() || !after_resize.is_empty();

    let (negotiated, bracket) = if has_effects {
        // EffectSource currently operates on 8-bit RGBA sRGB.
        let s = ensure_fmt(
            source,
            format::RGBA8_SRGB,
            "Layout(effects)",
            #[cfg(feature = "std")]
            tracer,
        )?;
        (s, ResizeBracket::None)
    } else if plan.resize_is_identity {
        // Exact identity layout (crop/orient/expand_canvas) is layout-polymorphic
        // and needs no format conversion at all.
        (source, ResizeBracket::None)
    } else {
        negotiate_resize_format(
            source,
            "Layout",
            #[cfg(feature = "std")]
            tracer,
        )?
    };
    source = negotiated;
    let working = source.format();

    // Apply pre-resize effects (e.g. deskew at native resolution).
    if !before_resize.is_empty() {
        let (src_w, src_h) = (source.width(), source.height());
        let effected = crate::sources::EffectSource::new(
            source,
            &before_resize,
            &crate::limits::Limits::default(),
        )?;
        if let Some(pipe) = plan.replan.as_ref()
            && before_resize.iter().any(|e| {
                e.effect
                    .forward(e.input_dims.width, e.input_dims.height)
                    .is_none()
            })
        {
            let mut pipe = pipe.clone();
            for r in effected.effects() {
                pipe.resolve_effect(r.command_index, r.effect.clone());
            }
            let (ideal, request) = pipe.plan().map_err(|e| {
                at!(PipeError::Op(alloc::format!(
                    "re-plan after analysis barrier failed: {e}"
                )))
            })?;
            let offer = zenlayout::DecoderOffer::full_decode(src_w, src_h);
            let mut replanned = ideal.finalize(&request, &offer);
            replanned.replan = None;
            after_resize = replanned
                .effects
                .iter()
                .filter(|e| !e.before_resize)
                .cloned()
                .collect();
            plan = replanned;
        }
        source = Box::new(effected);
    }
    let content_size = plan.content_size;

    if plan.resize_is_identity && after_resize.is_empty() {
        source = exact_identity_layout(source, &plan, working)?;
    } else {
        let in_w = source.width();
        let in_h = source.height();
        let post_orient = plan.remaining_orientation;
        // zenresize's internal orient_buf is u8-only; for U16/F32 delegate post-resize
        // orientation to our layout-polymorphic render_orientation_graph.
        let external_orient =
            working.layout().sample() != zenpixels::SampleType::U8 && !post_orient.is_identity();
        if external_orient {
            let mut resize_plan = plan.clone();
            resize_plan.remaining_orientation = zenlayout::Orientation::Identity;
            let config = crate::execute_layout::config_from_plan(
                in_w,
                in_h,
                &resize_plan,
                working.clone(),
                filter,
            );
            let resizer = zenresize::StreamingResize::with_batch_hint(&config, 16);
            source = Box::new(ResizeSource::from_streaming(source, resizer, 16)?);
            source = crate::sources::render_orientation_graph(source, post_orient, 16)?;
        } else {
            let resizer = crate::execute_layout::streaming_from_plan_batched(
                in_w,
                in_h,
                &plan,
                working.clone(),
                filter,
                16,
            );
            source = Box::new(ResizeSource::from_streaming(source, resizer, 16)?);
        }

        if !after_resize.is_empty() {
            source = Box::new(crate::sources::EffectSource::new(
                source,
                &after_resize,
                &crate::limits::Limits::default(),
            )?);
        }
    }

    if let Some(cs) = content_size {
        let out_w = source.width();
        let out_h = source.height();
        if cs.width < out_w || cs.height < out_h {
            source = Box::new(EdgeReplicateSource::new(
                source, cs.width, cs.height, out_w, out_h,
            )?);
        }
    }

    source = finish_resize_bracket(
        source,
        bracket,
        #[cfg(feature = "std")]
        tracer,
    )?;

    Ok((source, meta))
}

#[inline(never)]
pub(super) fn compile_layout_composite(
    mut fg: Box<dyn Source>,
    bg: Box<dyn Source>,
    mut plan: zenlayout::LayoutPlan,
    filter: zenresize::Filter,
    #[cfg(feature = "std")] tracer: &crate::trace::Tracer,
) -> crate::PipeResult<(Box<dyn Source>, Option<UpstreamMeta>)> {
    plan.canvas_color = zenlayout::CanvasColor::Transparent;
    let meta = capture_meta(fg.as_ref());
    // Keep foreground in linear premultiplied f32 through resize and orientation
    // so HDR (> 1.0), 16-bit, and wide-gamut values are never clamped to RGBA8_SRGB.
    let working = format::RGBAF32_LINEAR_PREMUL;
    fg = ensure_fmt(
        fg,
        working.clone(),
        "LayoutComposite",
        #[cfg(feature = "std")]
        tracer,
    )?;
    let fg_w = fg.width();
    let fg_h = fg.height();
    let post_orient = plan.remaining_orientation;
    if !post_orient.is_identity() {
        let mut resize_plan = plan.clone();
        resize_plan.remaining_orientation = zenlayout::Orientation::Identity;
        let config =
            crate::execute_layout::config_from_plan(fg_w, fg_h, &resize_plan, working, filter);
        let resizer = zenresize::StreamingResize::with_batch_hint(&config, 16);
        fg = Box::new(ResizeSource::from_streaming(fg, resizer, 16)?);
        fg = crate::sources::render_orientation_graph(fg, post_orient, 16)?;
    } else {
        let resizer = crate::execute_layout::streaming_from_plan_batched(
            fg_w, fg_h, &plan, working, filter, 16,
        );
        fg = Box::new(ResizeSource::from_streaming(fg, resizer, 16)?);
    }

    let bg = ensure_fmt(
        bg,
        format::RGBAF32_LINEAR_PREMUL,
        "LayoutComposite",
        #[cfg(feature = "std")]
        tracer,
    )?;

    Ok((Box::new(CompositeSource::over_at(bg, fg, 0, 0)?), meta))
}

#[inline(never)]
pub(super) fn compile_resize(
    upstream: Box<dyn Source>,
    w: u32,
    h: u32,
    filter: Option<zenresize::Filter>,
    sharpen_percent: Option<f32>,
    #[cfg(feature = "std")] tracer: &crate::trace::Tracer,
) -> crate::PipeResult<(Box<dyn Source>, Option<UpstreamMeta>)> {
    let meta = capture_meta(upstream.as_ref());
    if upstream.width() == w && upstream.height() == h && sharpen_percent.is_none() {
        return Ok((upstream, meta));
    }

    let (upstream, bracket) = negotiate_resize_format(
        upstream,
        "Resize",
        #[cfg(feature = "std")]
        tracer,
    )?;
    let working = upstream.format();

    let mut builder =
        zenresize::ResizeConfig::builder(upstream.width(), upstream.height(), w, h).format(working);
    if let Some(f) = filter {
        builder = builder.filter(f);
    }
    if let Some(pct) = sharpen_percent {
        builder = builder.resize_sharpen(pct);
    }
    let config = builder.build();
    let resized: Box<dyn Source> = Box::new(ResizeSource::new(upstream, &config, 16)?);
    let result = finish_resize_bracket(
        resized,
        bracket,
        #[cfg(feature = "std")]
        tracer,
    )?;
    Ok((result, meta))
}

#[inline(never)]
pub(super) fn compile_constrain(
    upstream: Box<dyn Source>,
    op: Box<NodeOp>,
    #[cfg(feature = "std")] tracer: &crate::trace::Tracer,
) -> crate::PipeResult<(Box<dyn Source>, Option<UpstreamMeta>)> {
    let NodeOp::Constrain {
        mode,
        w,
        h,
        orientation,
        filter,
        unsharp_percent,
        gravity,
        canvas_color,
        matte_color: _,
        scaling_linear,
        kernel_width_scale,
        kernel_lobe_ratio,
        post_blur,
        up_filter,
        resample_when,
        sharpen_when,
    } = *op
    else {
        unreachable!()
    };

    let meta = capture_meta(upstream.as_ref());
    let in_w = upstream.width();
    let in_h = upstream.height();

    let mut pipeline = zenlayout::Pipeline::new(in_w, in_h);
    if let Some(exif) = orientation {
        pipeline = pipeline.auto_orient(exif);
    }

    if w.is_some() || h.is_some() {
        let mut constraint = build_constraint(mode, w, h);
        if let Some((gx, gy)) = gravity {
            constraint = constraint.gravity(zenlayout::Gravity::Percentage(gx, gy));
        }
        if let Some(cc) = canvas_color {
            constraint = constraint.canvas_color(cc);
        }
        pipeline = pipeline.constrain(constraint);
    }

    let (ideal, request) = pipeline
        .plan()
        .map_err(|e| at!(PipeError::Op(alloc::format!("layout plan failed: {e}"))))?;
    let offer = zenlayout::DecoderOffer::full_decode(in_w, in_h);
    let plan = ideal.finalize(&request, &offer);
    let f = filter.unwrap_or(zenresize::Filter::Robidoux);

    let plan_out_w = plan.canvas.width;
    let plan_out_h = plan.canvas.height;
    let size_differs = plan_out_w != in_w || plan_out_h != in_h;
    let has_padding =
        plan.content_size.is_some() || plan.placement != (0, 0) || plan.trim.is_some();
    let should_resample = match resample_when.as_deref() {
        Some("always") => true,
        Some("size_differs_or_sharpening_requested") => {
            size_differs || unsharp_percent.filter(|&v| v > 0.0).is_some()
        }
        _ => size_differs,
    };

    if !should_resample && !has_padding && plan.remaining_orientation.is_identity() {
        return Ok((upstream, meta));
    }

    let (upstream, bracket) = negotiate_resize_format(
        upstream,
        "Constrain",
        #[cfg(feature = "std")]
        tracer,
    )?;
    let working = upstream.format();

    let is_downscaling = (plan_out_w as u64 * plan_out_h as u64) < (in_w as u64 * in_h as u64);
    let is_upscaling = (plan_out_w as u64 * plan_out_h as u64) > (in_w as u64 * in_h as u64);
    let effective_sharpen = unsharp_percent.and_then(|pct| {
        if pct <= 0.0 {
            return None;
        }
        let should_sharpen = match sharpen_when.as_deref() {
            Some("upscaling") => is_upscaling,
            Some("size_differs") => size_differs,
            Some("always") => true,
            _ => is_downscaling,
        };
        if should_sharpen { Some(pct) } else { None }
    });

    let has_advanced = effective_sharpen.is_some()
        || scaling_linear.is_some()
        || kernel_width_scale.is_some()
        || kernel_lobe_ratio.is_some()
        || post_blur.is_some()
        || up_filter.is_some();

    let post_orient = plan.remaining_orientation;
    let external_orient =
        working.layout().sample() != zenpixels::SampleType::U8 && !post_orient.is_identity();

    let mut source: Box<dyn Source> = if has_advanced {
        let mut config =
            crate::execute_layout::config_from_plan(in_w, in_h, &plan, working.clone(), f);
        if let Some(pct) = effective_sharpen {
            config.post_sharpen = pct;
        }
        if let Some(false) = scaling_linear {
            config.linear = false;
        }
        if let Some(kws) = kernel_width_scale {
            config.kernel_width_scale = Some(kws as f64);
        }
        if let Some(lr) = kernel_lobe_ratio {
            config.lobe_ratio = zenresize::LobeRatio::Exact(lr);
        }
        if let Some(blur) = post_blur {
            config.post_blur_sigma = blur;
        }
        if let Some(uf) = up_filter {
            config.up_filter = Some(uf);
        }
        let mut s: Box<dyn Source> = Box::new(ResizeSource::new(upstream, &config, 16)?);
        if !post_orient.is_identity() {
            s = crate::sources::render_orientation_graph(s, post_orient, 16)?;
        }
        s
    } else if external_orient {
        let mut resize_plan = plan.clone();
        resize_plan.remaining_orientation = zenlayout::Orientation::Identity;
        let config =
            crate::execute_layout::config_from_plan(in_w, in_h, &resize_plan, working.clone(), f);
        let resizer = zenresize::StreamingResize::with_batch_hint(&config, 16);
        let s: Box<dyn Source> = Box::new(ResizeSource::from_streaming(upstream, resizer, 16)?);
        crate::sources::render_orientation_graph(s, post_orient, 16)?
    } else {
        let resizer =
            crate::execute_layout::streaming_from_plan_batched(in_w, in_h, &plan, working, f, 16);
        Box::new(ResizeSource::from_streaming(upstream, resizer, 16)?)
    };

    if let Some(cs) = plan.content_size {
        let out_w = source.width();
        let out_h = source.height();
        if cs.width < out_w || cs.height < out_h {
            source = Box::new(EdgeReplicateSource::new(
                source, cs.width, cs.height, out_w, out_h,
            )?);
        }
    }

    source = finish_resize_bracket(
        source,
        bracket,
        #[cfg(feature = "std")]
        tracer,
    )?;

    Ok((source, meta))
}

#[inline(never)]
pub(super) fn compile_resize_advanced(
    upstream: Box<dyn Source>,
    mut config: zenresize::ResizeConfig,
    #[cfg(feature = "std")] tracer: &crate::trace::Tracer,
) -> crate::PipeResult<(Box<dyn Source>, Option<UpstreamMeta>)> {
    let meta = capture_meta(upstream.as_ref());
    let (upstream, bracket) = negotiate_resize_format(
        upstream,
        "ResizeAdvanced",
        #[cfg(feature = "std")]
        tracer,
    )?;
    config.in_width = upstream.width();
    config.in_height = upstream.height();
    config.input = upstream.format();
    config.output = upstream.format();
    let resized: Box<dyn Source> = Box::new(ResizeSource::new(upstream, &config, 16)?);
    let result = finish_resize_bracket(
        resized,
        bracket,
        #[cfg(feature = "std")]
        tracer,
    )?;
    Ok((result, meta))
}

/// Compile an orientation transform (shared by Orient and AutoOrient).
///
/// Layout-polymorphic: runs at the upstream's native [`PixelFormat`] (U8, U16,
/// F32, wide gamut, HDR, ICC) using 1 stored raster + 1 output strip (or 0 held
/// rows for `FlipH`), never coercing to `RGBA8_SRGB`.
#[inline(never)]
pub(super) fn compile_orient_source(
    upstream: Box<dyn Source>,
    orientation: zenlayout::Orientation,
    #[cfg(feature = "std")] _tracer: &crate::trace::Tracer,
) -> crate::PipeResult<(Box<dyn Source>, Option<UpstreamMeta>)> {
    let meta = capture_meta(upstream.as_ref());
    if orientation.is_identity() {
        return Ok((upstream, meta));
    }
    Ok((
        crate::sources::render_orientation_graph(upstream, orientation, 16)?,
        meta,
    ))
}

#[inline(never)]
pub(super) fn compile_composite(
    bg: Box<dyn Source>,
    fg: Box<dyn Source>,
    fg_x: u32,
    fg_y: u32,
    blend_mode: Option<zenblend::BlendMode>,
    #[cfg(feature = "std")] tracer: &crate::trace::Tracer,
) -> crate::PipeResult<(Box<dyn Source>, Option<UpstreamMeta>)> {
    let meta = capture_meta(fg.as_ref());
    let bg = ensure_fmt(
        bg,
        format::RGBAF32_LINEAR_PREMUL,
        "Composite",
        #[cfg(feature = "std")]
        tracer,
    )?;
    let fg = ensure_fmt(
        fg,
        format::RGBAF32_LINEAR_PREMUL,
        "Composite",
        #[cfg(feature = "std")]
        tracer,
    )?;
    let mut comp = CompositeSource::over_at(bg, fg, fg_x, fg_y)?;
    if let Some(mode) = blend_mode {
        comp = comp.with_blend_mode(mode);
    }
    Ok((Box::new(comp), meta))
}

#[cfg(feature = "std")]
fn run_resizing_filter_pipeline(
    upstream: Box<dyn Source>,
    mut pipeline: zenfilters::Pipeline,
) -> crate::PipeResult<Box<dyn Source>> {
    let fmt = upstream.format();
    let primaries = match format::effective_primaries(&fmt) {
        format::Primaries::Unknown => format::Primaries::Bt709,
        p => p,
    };
    pipeline
        .set_primaries(primaries)
        .map_err(|e| at!(PipeError::Op(e.to_string())))?;
    let mat = MaterializedSource::from_source(upstream)?;
    let w = mat.width();
    let h = mat.height();
    let row_bytes = (w as usize) * 16;
    let tight: Vec<u8> = if mat.stride() == row_bytes {
        mat.data()[..row_bytes * h as usize].to_vec()
    } else {
        let mut buf = Vec::with_capacity(row_bytes * h as usize);
        for y in 0..h as usize {
            let start = y * mat.stride();
            buf.extend_from_slice(&mat.data()[start..start + row_bytes]);
        }
        buf
    };
    let src_f32: &[f32] = bytemuck::cast_slice(&tight);
    let mut ctx = zenfilters::FilterContext::new();
    let (out_f32, out_w, out_h) = pipeline
        .apply_resizing(src_f32, w, h, 4, &mut ctx, None)
        .map_err(|e| at!(PipeError::Op(e.to_string())))?;
    let out_bytes: Vec<u8> = bytemuck::cast_slice(&out_f32).to_vec();
    Ok(Box::new(MaterializedSource::from_data(
        out_bytes, out_w, out_h, fmt,
    )))
}

#[cfg(feature = "std")]
#[inline(never)]
pub(super) fn compile_filter_source(
    upstream: Box<dyn Source>,
    pipeline: zenfilters::Pipeline,
    tracer: &crate::trace::Tracer,
) -> crate::PipeResult<(Box<dyn Source>, Option<UpstreamMeta>)> {
    let meta = capture_meta(upstream.as_ref());
    let target = linear_f32_for_upstream(&upstream.format());
    let upstream = ensure_fmt(upstream, target, "Filter", tracer)?;
    let result: Box<dyn Source> =
        if pipeline.changes_dimensions(upstream.width(), upstream.height()) {
            run_resizing_filter_pipeline(upstream, pipeline)?
        } else if pipeline.has_neighborhood_filter() {
            let overlap = pipeline.max_neighborhood_radius(upstream.width(), upstream.height());
            Box::new(crate::sources::WindowedFilterSource::new(
                upstream, pipeline, overlap,
            )?)
        } else {
            Box::new(FilterSource::new(upstream, pipeline)?)
        };
    Ok((result, meta))
}

#[cfg(feature = "std")]
#[inline(never)]
pub(super) fn compile_fused_resize_filter(
    resize_upstream: Box<dyn Source>,
    w: u32,
    h: u32,
    pipeline: zenfilters::Pipeline,
    tracer: &crate::trace::Tracer,
) -> crate::PipeResult<(Box<dyn Source>, Option<UpstreamMeta>)> {
    let meta = capture_meta(resize_upstream.as_ref());
    let target = linear_f32_for_upstream(&resize_upstream.format());
    let resize_upstream = ensure_fmt(resize_upstream, target.clone(), "Filter+Resize", tracer)?;
    let config =
        zenresize::ResizeConfig::builder(resize_upstream.width(), resize_upstream.height(), w, h)
            .format(target)
            .build();
    let upstream: Box<dyn Source> = Box::new(crate::sources::ResizeF32Source::new(
        resize_upstream,
        &config,
        16,
    )?);
    let result: Box<dyn Source> =
        if pipeline.changes_dimensions(upstream.width(), upstream.height()) {
            run_resizing_filter_pipeline(upstream, pipeline)?
        } else if pipeline.has_neighborhood_filter() {
            let overlap = pipeline.max_neighborhood_radius(upstream.width(), upstream.height());
            Box::new(crate::sources::WindowedFilterSource::new(
                upstream, pipeline, overlap,
            )?)
        } else {
            Box::new(FilterSource::new(upstream, pipeline)?)
        };
    Ok((result, meta))
}

#[inline(never)]
pub(super) fn compile_remove_alpha(
    upstream: Box<dyn Source>,
    matte: [u8; 3],
    #[cfg(feature = "std")] tracer: &crate::trace::Tracer,
) -> crate::PipeResult<(Box<dyn Source>, Option<UpstreamMeta>)> {
    let meta = capture_meta(upstream.as_ref());
    let src_fmt = upstream.format();
    if !crate::format::format_has_alpha(&src_fmt) {
        let target = PixelFormat::new(
            zenpixels::SampleLayout::new(src_fmt.layout().sample(), zenpixels::ChannelOrder::Rgb),
            src_fmt
                .color()
                .clone()
                .with_alpha(zenpixels::AlphaMode::None),
        )
        .unwrap_or(format::RGB8_SRGB);
        let upstream = ensure_fmt(
            upstream,
            target,
            "RemoveAlpha",
            #[cfg(feature = "std")]
            tracer,
        )?;
        return Ok((upstream, meta));
    }
    if let Some(op) =
        crate::ops::MatteFlattenOp::for_format(src_fmt, matte, crate::ops::MatteBlend::Linear)
    {
        return Ok((Box::new(TransformSource::new(upstream).push(op)), meta));
    }
    let upstream = ensure_fmt(
        upstream,
        format::RGBA8_SRGB,
        "RemoveAlpha",
        #[cfg(feature = "std")]
        tracer,
    )?;
    let op = crate::ops::MatteFlattenOp::new(matte[0], matte[1], matte[2]);
    Ok((Box::new(TransformSource::new(upstream).push(op)), meta))
}

#[inline(never)]
pub(super) fn compile_overlay(
    bg: Box<dyn Source>,
    op: Box<NodeOp>,
    #[cfg(feature = "std")] tracer: &crate::trace::Tracer,
) -> crate::PipeResult<(Box<dyn Source>, Option<UpstreamMeta>)> {
    let NodeOp::Overlay {
        image_data,
        width: ov_w,
        height: ov_h,
        format: ov_fmt,
        x,
        y,
        opacity,
        blend_mode,
    } = *op
    else {
        unreachable!()
    };

    let meta = capture_meta(bg.as_ref());
    let bg = ensure_fmt(
        bg,
        format::RGBAF32_LINEAR_PREMUL,
        "Overlay",
        #[cfg(feature = "std")]
        tracer,
    )?;

    let mut fg: Box<dyn Source> = Box::new(MaterializedSource::from_data(
        image_data, ov_w, ov_h, ov_fmt,
    ));
    fg = ensure_fmt(
        fg,
        format::RGBAF32_LINEAR_PREMUL,
        "Overlay",
        #[cfg(feature = "std")]
        tracer,
    )?;

    if opacity < 1.0 {
        fg = Box::new(TransformSource::new(fg).push(crate::ops::ScaleAlphaOp::new(opacity)));
    }

    let fg_x = x.max(0) as u32;
    let fg_y = y.max(0) as u32;
    let mut comp = CompositeSource::over_at(bg, fg, fg_x, fg_y)?;
    if let Some(mode) = blend_mode {
        comp = comp.with_blend_mode(mode);
    }
    Ok((Box::new(comp), meta))
}

#[inline(never)]
pub(super) fn compile_crop_whitespace(
    upstream: Box<dyn Source>,
    threshold: u8,
    percent_padding: f32,
    #[cfg(feature = "std")] tracer: &crate::trace::Tracer,
) -> crate::PipeResult<(Box<dyn Source>, Option<UpstreamMeta>)> {
    let meta = capture_meta(upstream.as_ref());
    let upstream = ensure_fmt(
        upstream,
        format::RGBA8_SRGB,
        "CropWhitespace",
        #[cfg(feature = "std")]
        tracer,
    )?;
    let mat = MaterializedSource::from_source(upstream)?;
    let orig_w = mat.width();
    let orig_h = mat.height();
    let (x, y, w, h) = detect_content_bounds(&mat, threshold, percent_padding);

    #[cfg(feature = "std")]
    {
        let desc = if w == orig_w && h == orig_h && x == 0 && y == 0 {
            alloc::format!(
                "no whitespace detected ({}x{}, threshold={})",
                orig_w,
                orig_h,
                threshold
            )
        } else {
            alloc::format!(
                "detected content at ({},{}) {}x{} from {}x{} (borders: L={} T={} R={} B={})",
                x,
                y,
                w,
                h,
                orig_w,
                orig_h,
                x,
                y,
                orig_w - w - x,
                orig_h - h - y
            )
        };
        tracer.note_implicit(
            "WhitespaceDetect",
            desc,
            "CropWhitespace detection result",
            format::RGBA8_SRGB,
            orig_w,
            orig_h,
            w,
            h,
            true,
        );
    }

    if w == orig_w && h == orig_h && x == 0 && y == 0 {
        return Ok((Box::new(mat), meta));
    }
    Ok((Box::new(CropSource::new(Box::new(mat), x, y, w, h)?), meta))
}

#[inline(never)]
pub(super) fn compile_fill_rect(
    upstream: Box<dyn Source>,
    x1: u32,
    y1: u32,
    x2: u32,
    y2: u32,
    color: [u8; 4],
) -> crate::PipeResult<(Box<dyn Source>, Option<UpstreamMeta>)> {
    let meta = capture_meta(upstream.as_ref());
    let mut mat = MaterializedSource::from_source(upstream)?;
    let w = mat.width();
    let h = mat.height();
    let bpp = mat.format().layout().bytes_per_pixel();
    let data = mat.data_mut();
    let x1 = (x1 as usize).min(w as usize);
    let x2 = (x2 as usize).min(w as usize);
    let y1 = (y1 as usize).min(h as usize);
    let y2 = (y2 as usize).min(h as usize);
    let stride = w as usize * bpp;
    for y in y1..y2 {
        for x in x1..x2 {
            let off = y * stride + x * bpp;
            if off + bpp <= data.len() {
                let n = bpp.min(4);
                data[off..off + n].copy_from_slice(&color[..n]);
            }
        }
    }
    Ok((Box::new(mat), meta))
}

/// Run a layout plan that keeps the size exactly, in the order the plan
/// defines (trim, orientation, placement): no kernel touches a sample. Trim,
/// a horizontal flip and placement stream; any other orientation needs the
/// whole trimmed raster, as it does in the resizer and in `Orient`.
pub(super) fn exact_identity_layout(
    mut source: Box<dyn Source>,
    plan: &zenlayout::LayoutPlan,
    working: PixelFormat,
) -> crate::PipeResult<Box<dyn Source>> {
    if let Some(t) = plan.trim
        && (t.x, t.y, t.width, t.height) != (0, 0, source.width(), source.height())
    {
        source = Box::new(CropSource::new(source, t.x, t.y, t.width, t.height)?);
    }
    let orientation = plan.remaining_orientation;
    if !orientation.is_identity() {
        source = crate::sources::render_orientation_graph(source, orientation, 16)?;
    }
    let (canvas_w, canvas_h) = (plan.canvas.width, plan.canvas.height);
    if (canvas_w, canvas_h) != (source.width(), source.height()) || plan.placement != (0, 0) {
        // The bytes the resizer's padding writes for this canvas color.
        let bg = crate::execute_layout::canvas_color_to_f32(&plan.canvas_color, working)
            .map(|v| (v * 255.0 + 0.5) as u8);
        let (x, y) = plan.placement;
        source = Box::new(ExpandCanvasSource::new(
            source, canvas_w, canvas_h, x, y, bg,
        )?);
    }
    Ok(source)
}

/// Insert a format conversion source if needed (no-std path).
#[cfg(not(feature = "std"))]
pub(super) fn ensure_format(
    source: Box<dyn Source>,
    target: PixelFormat,
) -> crate::PipeResult<Box<dyn Source>> {
    let current = source.format();
    if current == target {
        return Ok(source);
    }
    let op = RowConverterOp::new(current.clone(), target.clone()).ok_or_else(|| {
        PipeError::Op(alloc::format!(
            "no conversion path from {current:?} to {target:?}"
        ))
    })?;
    Ok(Box::new(TransformSource::new(source).push(op)))
}

// ensure_format_traced is now Tracer::ensure_format — see trace.rs

// =============================================================================
// Estimation helper
// =============================================================================

/// Build a `Constraint` from optional width/height.
///
/// Supports width-only (`--resize 800`) and height-only constraints,
/// not just both-dimensions.
pub(super) fn build_constraint(
    mode: zenlayout::ConstraintMode,
    w: Option<u32>,
    h: Option<u32>,
) -> zenlayout::Constraint {
    match (w, h) {
        (Some(w), Some(h)) => zenlayout::Constraint::new(mode, w, h),
        (Some(w), None) => zenlayout::Constraint::width_only(mode, w),
        (None, Some(h)) => zenlayout::Constraint::height_only(mode, h),
        // Both None = identity (no constraint). Use 0x0 which zenlayout treats as no-op.
        (None, None) => zenlayout::Constraint::new(mode, 0, 0),
    }
}

/// Estimate memory for one strip buffer (16 rows at the given width and format).
pub(super) fn strip_mem(width: u32, fmt: &PixelFormat) -> u64 {
    16 * width as u64 * fmt.layout().bytes_per_pixel() as u64
}

// =============================================================================
// Whitespace detection (used by CropWhitespace)
// =============================================================================

/// Scan a materialized RGBA8 image for uniform borders and return content bounds.
///
/// Scans inward from each edge. A row/column is "whitespace" if every pixel
/// is within `threshold` per-channel distance of the top-left corner pixel.
/// Returns `(x, y, w, h)` with `percent_padding` applied.
pub(super) fn detect_content_bounds(
    mat: &MaterializedSource,
    threshold: u8,
    percent_padding: f32,
) -> (u32, u32, u32, u32) {
    let w = mat.width();
    let h = mat.height();
    if w == 0 || h == 0 {
        return (0, 0, w, h);
    }

    let bpp = mat.format().layout().bytes_per_pixel();

    // Reference color: top-left pixel
    let row0 = mat.row(0);
    let ref_color: &[u8] = &row0[..bpp];
    let thresh = threshold as i16;

    let pixel_matches = |row: &[u8], x: u32| -> bool {
        let start = x as usize * bpp;
        // Compare each channel independently (skip alpha for 4-channel)
        let channels = bpp.min(3);
        for c in 0..channels {
            let diff = (row[start + c] as i16 - ref_color[c] as i16).abs();
            if diff > thresh {
                return false;
            }
        }
        true
    };

    let row_is_whitespace = |y: u32| -> bool {
        let row = mat.row(y);
        (0..w).all(|x| pixel_matches(row, x))
    };

    let col_is_whitespace = |x: u32| -> bool { (0..h).all(|y| pixel_matches(mat.row(y), x)) };

    // Scan from each edge
    let mut top = 0u32;
    while top < h && row_is_whitespace(top) {
        top += 1;
    }

    let mut bottom = h;
    while bottom > top && row_is_whitespace(bottom - 1) {
        bottom -= 1;
    }

    let mut left = 0u32;
    while left < w && col_is_whitespace(left) {
        left += 1;
    }

    let mut right = w;
    while right > left && col_is_whitespace(right - 1) {
        right -= 1;
    }

    // Handle fully uniform image
    if top >= bottom || left >= right {
        return (0, 0, w, h);
    }

    let content_w = right - left;
    let content_h = bottom - top;

    // Apply padding.
    // percent_padding is in percentage units (0.5 = 0.5%), matching imageflow v2's
    // RIAPI trim.percentpadding parameter. V2 divides by 100 and uses the average
    // of content dimensions as the base: padding = (pct/100) * (w+h)/2.
    // Padding is uniform (same for all sides).
    if percent_padding > 0.0 {
        let avg_dim = (content_w + content_h) as f32 / 2.0;
        let pad = (percent_padding / 100.0 * avg_dim).ceil() as u32;
        let x = left.saturating_sub(pad);
        let y = top.saturating_sub(pad);
        let r = (right + pad).min(w);
        let b = (bottom + pad).min(h);
        (x, y, r - x, b - y)
    } else {
        (left, top, content_w, content_h)
    }
}
