//! Graph-based pipeline compiler.
//!
//! Compiles a DAG of image operations into a pull-based [`Source`] chain.
//! The caller builds a [`PipelineGraph`], adds nodes and edges, then calls
//! [`compile`](PipelineGraph::compile) to produce an executable source.
//!
//! Call [`estimate`](PipelineGraph::estimate) first to check resource usage
//! before committing to compilation (which may decode pixels for content-adaptive
//! nodes like [`CropWhitespace`](NodeOp::CropWhitespace)).
//!
//! # Design
//!
//! - **Delegates to zen crates**: zenresize handles orient + resize. Layout nodes
//!   decompose into streaming steps (crop → orient → resize → canvas) with
//!   materialization only when unavoidable (axis-swapping orientations, canvas expansion).
//! - **Estimate before compile**: [`estimate()`](PipelineGraph::estimate) propagates
//!   worst-case dimensions through the graph without allocating or decoding.
//! - **No expand phase**: zen crates handle internal optimization.
//! - **Automatic format conversion**: inserts [`RowConverterOp`](crate::ops::RowConverterOp)
//!   for any format pair supported by zenpixels-convert (sRGB, P3, BT.2020, PQ, HLG, etc.).
//! - **Op fusion**: adjacent [`PixelTransform`](NodeOp::PixelTransform) nodes are fused into
//!   a single [`TransformSource`](crate::sources::TransformSource).
//!
//! # Example
//!
//! ```ignore
//! use zenresize::{Filter, LayoutPlan, Orientation, Size};
//!
//! let mut g = PipelineGraph::new();
//! let src = g.add_node(NodeOp::Source);
//! // Single node handles crop + orient + resize + canvas via zenresize
//! let layout = g.add_node(NodeOp::Layout {
//!     plan: my_layout_plan,
//!     filter: Filter::Robidoux,
//! });
//! let out = g.add_node(NodeOp::Output);
//!
//! g.add_edge(src, layout, EdgeKind::Input);
//! g.add_edge(layout, out, EdgeKind::Input);
//!
//! let pipeline = g.compile(sources)?;
//! ```

use alloc::boxed::Box;
use alloc::string::ToString;
use alloc::vec::Vec;
#[cfg(feature = "std")]
use std::sync::PoisonError;

use crate::Source;
#[allow(unused_imports)]
use whereat::at;

use crate::error::PipeError;
use crate::format::{self, PixelFormat};
use crate::ops::PixelOp;
#[cfg(not(feature = "std"))]
use crate::ops::RowConverterOp;
#[cfg(feature = "std")]
use crate::sources::FilterSource;
use crate::sources::{
    CanvasFill, CompositeSource, CropSource, EdgeReplicateSource, ExpandCanvasSource,
    MaterializedSource, ResizeSource, TransformSource,
};

/// Zero-copy [`Source`] wrapper that relabels strips to a compatible [`PixelFormat`]
/// with identical byte layout (used to bracket `zenresize` for ICC profiles under
/// `CmsMode::Preserve`).
struct RelabelSource {
    upstream: Box<dyn Source>,
    format: PixelFormat,
}

impl RelabelSource {
    fn new(upstream: Box<dyn Source>, format: PixelFormat) -> Self {
        debug_assert_eq!(
            upstream.format().layout().bytes_per_pixel(),
            format.layout().bytes_per_pixel()
        );
        Self { upstream, format }
    }
}

impl Source for RelabelSource {
    fn next(&mut self) -> crate::PipeResult<Option<crate::Strip<'_>>> {
        use crate::strip::BufferResultExt as _;
        let Some(strip) = self.upstream.next()? else {
            return Ok(None);
        };
        let relabeled = strip.with_format(&self.format).pipe_err()?;
        Ok(Some(relabeled))
    }

    fn width(&self) -> u32 {
        self.upstream.width()
    }
    fn height(&self) -> u32 {
        self.upstream.height()
    }
    fn format(&self) -> PixelFormat {
        self.format.clone()
    }
    fn color_origin(&self) -> Option<zenpixels::ColorOrigin> {
        self.upstream.color_origin()
    }
}

enum ResizeBracket {
    None,
    RelabelBack(PixelFormat),
    #[cfg(feature = "std")]
    ConvertBack(PixelFormat),
}

/// Negotiate the cheapest `zenresize 0.4`-native working format without
/// narrowing bit depth (`U16`/`F32`) or wide-gamut primaries (`DisplayP3`,
/// `Bt2020`, matrix+TRC ICC).
fn negotiate_resize_format(
    upstream: Box<dyn Source>,
    reason: &'static str,
    #[cfg(feature = "std")] tracer: &crate::trace::Tracer,
) -> crate::PipeResult<(Box<dyn Source>, ResizeBracket)> {
    let orig = upstream.format();
    if crate::sources::is_zenresize_native(&orig) {
        return Ok((upstream, ResizeBracket::None));
    }

    // Handle embedded ICC profiles (`CmsMode::Preserve`):
    if let zenpixels::ColorSpace::Icc { profile, alpha, .. } = orig.color() {
        let layout = orig.layout();
        let layout_ok = layout.packing().is_full()
            && matches!(
                layout.sample(),
                zenpixels::SampleType::U8 | zenpixels::SampleType::U16 | zenpixels::SampleType::F32
            )
            && matches!(
                layout.order(),
                zenpixels::ChannelOrder::Gray
                    | zenpixels::ChannelOrder::Rgb
                    | zenpixels::ChannelOrder::Bgr
                    | zenpixels::ChannelOrder::Rgba
                    | zenpixels::ChannelOrder::Bgra
                    | zenpixels::ChannelOrder::Rgbx
                    | zenpixels::ChannelOrder::Bgrx
            );
        if layout_ok {
            // 1. Recognized matrix+TRC ICC (sRGB, Display-P3, BT.2020, etc.):
            //    relabel zero-copy to its exact parametric space, resize, relabel back.
            let parametric_color = if zenpixels::icc::IccIdentification::is_common_srgb(profile) {
                Some(if layout.order().is_gray_family() {
                    zenpixels::ColorSpace::gray(
                        zenpixels::Transfer::Srgb,
                        zenpixels::SignalRange::Full,
                        *alpha,
                        None,
                    )
                } else {
                    zenpixels::ColorSpace::rgb(
                        zenpixels::Primaries::Bt709,
                        zenpixels::Transfer::Srgb,
                        zenpixels::SignalRange::Full,
                        *alpha,
                        None,
                    )
                })
            } else if let Some(id) = zenpixels::icc::IccIdentification::from_icc(profile)
                && id.valid_use() == zenpixels::icc::IdentificationUse::MatrixTrcSubstitution
                && (matches!(
                    id.transfer(),
                    zenpixels::Transfer::Linear
                        | zenpixels::Transfer::Srgb
                        | zenpixels::Transfer::Pq
                        | zenpixels::Transfer::Hlg(zenpixels::HlgMode::Scene)
                ) || id.transfer().is_bt709_curve())
            {
                if layout.order().is_gray_family() {
                    Some(zenpixels::ColorSpace::gray(
                        id.transfer(),
                        zenpixels::SignalRange::Full,
                        *alpha,
                        orig.color().diffuse_white(),
                    ))
                } else if id.primaries() != zenpixels::Primaries::Unknown {
                    Some(zenpixels::ColorSpace::rgb(
                        id.primaries(),
                        id.transfer(),
                        zenpixels::SignalRange::Full,
                        *alpha,
                        orig.color().diffuse_white(),
                    ))
                } else {
                    None
                }
            } else {
                None
            };

            if let Some(color) = parametric_color
                && let Ok(para_fmt) = PixelFormat::new(layout, color)
                && crate::sources::is_zenresize_native(&para_fmt)
            {
                return Ok((
                    Box::new(RelabelSource::new(upstream, para_fmt)),
                    ResizeBracket::RelabelBack(orig),
                ));
            }

            // 2. General bidirectional LUT ICC profile via Lcms -> wide-gamut BT.2020 linear F32 -> resize -> ICC.
            //    BT.2020 encloses Display-P3, AdobeRGB, and sRGB without gamut clipping.
            #[cfg(feature = "std")]
            {
                let wide_lin = format::RGBAF32_LINEAR
                    .with_primaries(zenpixels::Primaries::Bt2020)
                    .unwrap();
                let to_lin =
                    crate::ops::RowConverterOp::new(orig.clone(), wide_lin.clone()).is_some();
                let from_lin =
                    crate::ops::RowConverterOp::new(wide_lin.clone(), orig.clone()).is_some();
                if to_lin && from_lin {
                    let converted = ensure_fmt(upstream, wide_lin, reason, tracer)?;
                    return Ok((converted, ResizeBracket::ConvertBack(orig)));
                }
            }

            // 3. Opaque/synthetic ICC profile bytes (not parseable by CMS): preserve
            //    encoded samples by resampling with sRGB (or linear for F32) and relabeling back.
            let fallback_tf = if layout.sample() == zenpixels::SampleType::F32 {
                zenpixels::Transfer::Linear
            } else {
                zenpixels::Transfer::Srgb
            };
            let fallback_color = if layout.order().is_gray_family() {
                zenpixels::ColorSpace::gray(fallback_tf, zenpixels::SignalRange::Full, *alpha, None)
            } else {
                zenpixels::ColorSpace::rgb(
                    zenpixels::Primaries::Bt709,
                    fallback_tf,
                    zenpixels::SignalRange::Full,
                    *alpha,
                    None,
                )
            };
            if let Ok(para_fmt) = PixelFormat::new(layout, fallback_color)
                && crate::sources::is_zenresize_native(&para_fmt)
            {
                return Ok((
                    Box::new(RelabelSource::new(upstream, para_fmt)),
                    ResizeBracket::RelabelBack(orig),
                ));
            }
        }
    }

    // Minimal widening for formats outside zenresize's native domain (e.g. GrayA,
    // F16, narrow range, bit-packed, Transfer::Unknown).
    let sample = match orig.layout().sample() {
        zenpixels::SampleType::U8 => zenpixels::SampleType::U8,
        zenpixels::SampleType::U16 => zenpixels::SampleType::U16,
        _ => zenpixels::SampleType::F32,
    };
    let order = match orig.layout().order() {
        zenpixels::ChannelOrder::Gray => zenpixels::ChannelOrder::Gray,
        zenpixels::ChannelOrder::Rgb | zenpixels::ChannelOrder::Bgr => orig.layout().order(),
        zenpixels::ChannelOrder::Rgba
        | zenpixels::ChannelOrder::Bgra
        | zenpixels::ChannelOrder::Rgbx
        | zenpixels::ChannelOrder::Bgrx => orig.layout().order(),
        _ => zenpixels::ChannelOrder::Rgba,
    };
    let alpha = if order.has_alpha_slot() {
        match orig.color().alpha() {
            zenpixels::AlphaMode::None => zenpixels::AlphaMode::Opaque,
            a => a,
        }
    } else {
        zenpixels::AlphaMode::None
    };
    let transfer = match crate::format::effective_transfer(&orig) {
        t @ (zenpixels::Transfer::Linear
        | zenpixels::Transfer::Srgb
        | zenpixels::Transfer::Pq
        | zenpixels::Transfer::Hlg(zenpixels::HlgMode::Scene)) => t,
        t if t.is_bt709_curve() => t,
        _ => {
            if sample == zenpixels::SampleType::F32 {
                zenpixels::Transfer::Linear
            } else {
                zenpixels::Transfer::Srgb
            }
        }
    };
    let primaries = match crate::format::effective_primaries(&orig) {
        zenpixels::Primaries::Unknown => zenpixels::Primaries::Bt709,
        p => p,
    };
    let target_color = if order.is_gray_family() {
        zenpixels::ColorSpace::gray(
            transfer,
            zenpixels::SignalRange::Full,
            alpha,
            orig.color().diffuse_white(),
        )
    } else {
        zenpixels::ColorSpace::rgb(
            primaries,
            transfer,
            zenpixels::SignalRange::Full,
            alpha,
            orig.color().diffuse_white(),
        )
    };
    let target = PixelFormat::new(zenpixels::SampleLayout::new(sample, order), target_color)
        .unwrap_or(format::RGBA8_SRGB);
    let target = if crate::sources::is_zenresize_native(&target) {
        target
    } else {
        format::RGBA8_SRGB
    };
    let converted = ensure_fmt(
        upstream,
        target,
        reason,
        #[cfg(feature = "std")]
        tracer,
    )?;
    Ok((converted, ResizeBracket::None))
}

fn finish_resize_bracket(
    source: Box<dyn Source>,
    bracket: ResizeBracket,
    #[cfg(feature = "std")] tracer: &crate::trace::Tracer,
) -> crate::PipeResult<Box<dyn Source>> {
    match bracket {
        ResizeBracket::None => Ok(source),
        ResizeBracket::RelabelBack(orig) => Ok(Box::new(RelabelSource::new(source, orig))),
        #[cfg(feature = "std")]
        ResizeBracket::ConvertBack(orig) => ensure_fmt(source, orig, "Resize(ICC restore)", tracer),
    }
}

/// Wrap `upstream` in a streaming [`crate::sources::ResizeSource`] using the
/// full `zenpixels 0.6` format-negotiation bracket (zero-copy matrix+TRC ICC
/// relabel, BT.2020 linear F32 CMS bracket for LUT ICC, or minimal widening).
#[cfg_attr(not(feature = "zennode"), allow(dead_code))]
pub(crate) fn wrap_streaming_resize(
    upstream: Box<dyn Source>,
    mut config: zenresize::ResizeConfig,
    strip_height: u32,
) -> crate::PipeResult<Box<dyn Source>> {
    #[cfg(feature = "std")]
    let tracer = crate::trace::Tracer::inactive();
    let (negotiated, bracket) = negotiate_resize_format(
        upstream,
        "Resize",
        #[cfg(feature = "std")]
        &tracer,
    )?;
    let fmt = negotiated.format();
    config.in_width = negotiated.width();
    config.in_height = negotiated.height();
    config.input = fmt.clone();
    config.output = fmt;
    let resized = Box::new(crate::sources::ResizeSource::new(
        negotiated,
        &config,
        strip_height,
    )?);
    finish_resize_bracket(
        resized,
        bracket,
        #[cfg(feature = "std")]
        &tracer,
    )
}

/// Linear RGBA F32 working format preserving upstream's RGB primaries and diffuse white.
#[cfg(feature = "std")]
fn linear_f32_for_upstream(fmt: &PixelFormat) -> PixelFormat {
    let primaries = match crate::format::effective_primaries(fmt) {
        zenpixels::Primaries::Unknown => zenpixels::Primaries::Bt709,
        p => p,
    };
    PixelFormat::new(
        zenpixels::SampleLayout::RGBAF32,
        zenpixels::ColorSpace::rgb(
            primaries,
            zenpixels::Transfer::Linear,
            zenpixels::SignalRange::Full,
            zenpixels::AlphaMode::Straight,
            fmt.color().diffuse_white(),
        ),
    )
    .unwrap_or(format::RGBAF32_LINEAR)
}

/// Node identifier (index into the graph's node list).
pub type NodeId = usize;

/// A transform applied to a fully materialized pixel buffer.
pub type MaterializeTransform =
    Box<dyn FnOnce(&mut alloc::vec::Vec<u8>, &mut u32, &mut u32, &mut PixelFormat) + Send>;

/// A closure that analyzes a materialized buffer and returns a new source chain.
///
/// Used by [`NodeOp::Analyze`] for content-adaptive operations (e.g., face
/// detection, image classification) that need full-frame pixel access to
/// decide what downstream operations to apply.
///
/// The optional [`TraceAppender`](crate::trace::TraceAppender) allows the
/// closure to record internal decisions and sub-chain nodes in the trace.
/// When tracing is disabled, the appender is `None`.
#[cfg(feature = "std")]
pub type AnalyzeBuilder = Box<
    dyn FnOnce(
            MaterializedSource,
            Option<crate::trace::TraceAppender>,
        ) -> crate::PipeResult<Box<dyn Source>>
        + Send,
>;

/// A closure that analyzes a materialized buffer and returns a new source chain (no-std).
#[cfg(not(feature = "std"))]
pub type AnalyzeBuilder =
    Box<dyn FnOnce(MaterializedSource) -> crate::PipeResult<Box<dyn Source>> + Send>;

/// Return type of [`PipeGraph::compile_traced`]: the pipeline source plus the shared trace.
#[cfg(feature = "std")]
pub type TracedPipelineResult = crate::PipeResult<(
    Box<dyn Source>,
    alloc::sync::Arc<std::sync::Mutex<crate::trace::PipelineTrace>>,
)>;

/// Build the [`ExpandCanvasSource`] for `ExpandCanvas` / `ExtendCanvas`:
/// checked canvas arithmetic (audit H7) plus the fill mode.
fn extend_canvas_source(
    upstream: Box<dyn Source>,
    left: u32,
    top: u32,
    right: u32,
    bottom: u32,
    fill: CanvasFill,
) -> crate::PipeResult<Box<dyn Source>> {
    let src_w = upstream.width();
    let src_h = upstream.height();
    // Reject u32 wrap on canvas dim arithmetic (audit H7).
    let canvas_w = src_w
        .checked_add(left)
        .and_then(|v| v.checked_add(right))
        .ok_or_else(|| {
            at!(PipeError::LimitExceeded(alloc::format!(
                "ExpandCanvas canvas width overflow: src_w={src_w} left={left} right={right}"
            )))
        })?;
    let canvas_h = src_h
        .checked_add(top)
        .and_then(|v| v.checked_add(bottom))
        .ok_or_else(|| {
            at!(PipeError::LimitExceeded(alloc::format!(
                "ExpandCanvas canvas height overflow: src_h={src_h} top={top} bottom={bottom}"
            )))
        })?;
    let bg = match fill {
        CanvasFill::Solid(px) => px,
        _ => [0, 0, 0, 0],
    };
    let source =
        ExpandCanvasSource::new(upstream, canvas_w, canvas_h, left as i32, top as i32, bg)?;
    Ok(Box::new(source.with_fill(fill)))
}

/// Metadata about a source, used by [`PipelineGraph::estimate`].
///
/// Provide one per [`NodeOp::Source`] node so the estimator can propagate
/// dimensions through the graph without decoding any pixels.
#[derive(Clone, Debug)]
pub struct SourceInfo {
    /// Image width in pixels.
    pub width: u32,
    /// Image height in pixels.
    pub height: u32,
    /// Pixel format.
    pub format: PixelFormat,
}

/// Resource usage estimate for a compiled pipeline.
///
/// All values are worst-case upper bounds. Actual usage may be lower
/// (e.g., `CropWhitespace` may shrink dimensions, reducing downstream memory).
#[derive(Clone, Debug)]
pub struct ResourceEstimate {
    /// Peak memory for strip buffers, resize ring buffers, etc.
    /// Does NOT include materialization buffers (see [`materialization_bytes`]).
    pub streaming_bytes: u64,
    /// Worst-case materialization buffer (largest single full-frame allocation).
    /// Zero if no node materializes.
    pub materialization_bytes: u64,
    /// Whether any node requires full-frame materialization.
    pub materializes: bool,
    /// Output image width (worst-case).
    pub output_width: u32,
    /// Output image height (worst-case).
    pub output_height: u32,
    /// Output pixel format.
    pub output_format: PixelFormat,
}

impl Default for ResourceEstimate {
    fn default() -> Self {
        Self {
            streaming_bytes: 0,
            materialization_bytes: 0,
            materializes: false,
            output_width: 0,
            output_height: 0,
            output_format: format::RGBA8_SRGB,
        }
    }
}

impl ResourceEstimate {
    /// Total worst-case peak memory (streaming + materialization).
    ///
    /// Saturating add — if a pathological graph pushes either accumulator
    /// near `u64::MAX`, we return the saturated value rather than wrapping
    /// (which would silently underflow the > comparison in `check`).
    pub fn peak_memory_bytes(&self) -> u64 {
        self.streaming_bytes
            .saturating_add(self.materialization_bytes)
    }

    /// Saturating add to `streaming_bytes`. Used internally so per-node
    /// accumulators can't overflow u64 over a deep graph (audit M5).
    #[allow(dead_code)] // audit-M5 wiring pending; kept so accumulation stays saturating
    pub(crate) fn add_streaming(&mut self, bytes: u64) {
        self.streaming_bytes = self.streaming_bytes.saturating_add(bytes);
    }

    /// Check this estimate against resource limits.
    pub fn check(&self, limits: &crate::Limits) -> crate::PipeResult<()> {
        limits.check(
            self.output_width,
            self.output_height,
            self.output_format.clone(),
        )?;
        if let Some(max_mem) = limits.max_memory_bytes
            && self.peak_memory_bytes() > max_mem
        {
            return Err(at!(PipeError::LimitExceeded(alloc::format!(
                "estimated peak memory {} bytes exceeds limit {max_mem}",
                self.peak_memory_bytes()
            ))));
        }
        Ok(())
    }
}

/// Edge type connecting two nodes.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum EdgeKind {
    /// Primary pixel data flowing downstream.
    Input,
    /// Background/canvas for compositing (e.g., the background in source-over).
    Canvas,
}

/// An operation that a graph node performs.
pub enum NodeOp {
    // === Sources (leaf nodes — no upstream edges) ===
    /// External source provided by the caller via the `sources` map.
    Source,

    // === Layout: crop + orient + resize + canvas via zenresize ===
    /// Execute a [`LayoutPlan`] — handles crop, orientation, resize, and canvas
    /// placement. A plan that resizes runs in a single streaming pass via
    /// [`crate::execute_layout::streaming_from_plan_batched`]: one
    /// [`StreamingResize`](zenresize::StreamingResize) does crop, resize,
    /// padding and orientation, buffering its whole output for an
    /// orientation other than a horizontal flip.
    ///
    /// A plan that keeps the size (`resize_is_identity`, no post-resize
    /// effects) moves samples exactly instead of resampling them 1:1: trim,
    /// a horizontal flip and placement stream, and any other orientation
    /// materializes the trimmed frame.
    ///
    /// Input must be `Rgba8`. Edge extension (`content_size`) streams through
    /// [`EdgeReplicateSource`].
    Layout {
        plan: zenlayout::LayoutPlan,
        filter: zenresize::Filter,
    },

    /// Execute a [`LayoutPlan`] with background compositing.
    ///
    /// - `Input` edge = foreground image
    /// - `Canvas` edge = background image (composited under the resized foreground)
    ///
    /// Both inputs must be `Rgba8`. Delegates to
    /// [`zenresize::execute_layout_with_background`].
    LayoutComposite {
        plan: zenlayout::LayoutPlan,
        filter: zenresize::Filter,
    },

    // === Streaming geometry ===
    /// Crop to a rectangle. Streamed via [`CropSource`] — no materialization.
    Crop { x: u32, y: u32, w: u32, h: u32 },

    /// Resize to target dimensions. Streamed via [`ResizeSource`].
    /// Input must be `Rgba8` (converted automatically if needed).
    ///
    /// Optional filter (default: Robidoux), sharpen percentage, and
    /// kernel width scale for zero-cost sharpening during resize.
    Resize {
        w: u32,
        h: u32,
        /// Resampling filter (default: Robidoux if None).
        filter: Option<zenresize::Filter>,
        /// Post-resize sharpening percentage (0-100, applied during resize).
        sharpen_percent: Option<f32>,
    },

    /// Constrain to target dimensions using a zenlayout constraint mode.
    ///
    /// Builds a [`LayoutPlan`] internally from the upstream dimensions,
    /// constraint mode, target size, and optional EXIF orientation.
    /// Equivalent to [`Layout`](NodeOp::Layout) but without requiring
    /// manual [`LayoutPlan`] construction.
    Constrain {
        mode: zenlayout::ConstraintMode,
        w: Option<u32>,
        h: Option<u32>,
        /// Optional EXIF orientation (1-8) to apply during layout.
        orientation: Option<u8>,
        /// Resampling filter (default Robidoux if None).
        filter: Option<zenresize::Filter>,
        /// Post-resize unsharp mask percentage (0-100). None = no unsharp mask.
        unsharp_percent: Option<f32>,
        /// Gravity for crop/pad modes (x: 0.0=left..1.0=right, y: 0.0=top..1.0=bottom).
        /// None = center (0.5, 0.5).
        gravity: Option<(f32, f32)>,
        /// Canvas fill color for pad modes. None = transparent.
        canvas_color: Option<zenlayout::CanvasColor>,
        /// Matte color for alpha compositing during resize. None = no matte.
        /// Execution pending zenresize support for matte compositing during resize.
        matte_color: Option<zenlayout::CanvasColor>,
        /// Scaling colorspace: true = linear light, false = sRGB gamma. None = linear (default).
        scaling_linear: Option<bool>,
        /// Kernel width scale factor (>1.0 = softer, <1.0 = sharper). None = 1.0.
        kernel_width_scale: Option<f32>,
        /// Negative-lobe ratio for kernel sharpening (zero-cost). None = filter default.
        kernel_lobe_ratio: Option<f32>,
        /// Post-resize Gaussian blur sigma. None = no blur.
        post_blur: Option<f32>,
        /// Upscale resampling filter. None = use the main `filter` for both directions.
        /// When set, this filter is used for axes where output > input (upscaling),
        /// while the main `filter` is used for downscaling axes.
        up_filter: Option<zenresize::Filter>,
        /// When to resample: None = when size differs (default).
        /// Values: "size_differs", "size_differs_or_sharpening_requested", "always".
        resample_when: Option<alloc::string::String>,
        /// When to sharpen: None = when downscaling (default).
        /// Values: "downscaling", "upscaling", "size_differs", "always".
        sharpen_when: Option<alloc::string::String>,
    },

    /// Advanced resize with a pre-built [`ResizeConfig`](zenresize::ResizeConfig).
    ///
    /// Provides access to all zenresize options: kernel_width_scale,
    /// post_blur, kernel_lobe_ratio, padding, source_region, etc.
    /// The config's `in_width`/`in_height` are overridden from upstream at compile time.
    ResizeAdvanced(zenresize::ResizeConfig),

    /// Apply an orientation transform (any of the 8 EXIF orientations).
    /// Delegates to [`crate::execute_layout::orient_image`]. Materializes.
    Orient(zenlayout::Orientation),

    /// Auto-orient from raw EXIF orientation tag value (1-8).
    ///
    /// Values outside 1-8 are treated as identity (no-op).
    /// Equivalent to `Orient(Orientation::from_exif(value))`.
    AutoOrient(u8),

    // === Per-pixel ops (fusible into TransformSource) ===
    /// A per-pixel operation. Adjacent `PixelTransform` nodes are fused
    /// into a single [`TransformSource`] — one pass, no intermediate buffers.
    PixelTransform(Box<dyn PixelOp>),

    // === Multi-input (streaming) ===
    /// Porter-Duff source-over composite (streaming).
    ///
    /// - `Canvas` edge = background
    /// - `Input` edge = foreground (placed at `fg_x, fg_y`)
    ///
    /// Both inputs are automatically converted to `Rgbaf32LinearPremul`.
    /// Optional blend mode (default: SrcOver if None).
    Composite {
        fg_x: u32,
        fg_y: u32,
        blend_mode: Option<zenblend::BlendMode>,
    },

    // === Filters (zenfilters integration) ===
    /// Apply a [`zenfilters::Pipeline`] of photo filters.
    ///
    /// Input is auto-converted to [`Rgbaf32Linear`](format::RGBAF32_LINEAR).
    /// Per-pixel-only pipelines stream strip-by-strip via [`FilterSource`].
    /// Pipelines with neighborhood filters (blur, clarity, sharpen) use
    /// windowed materialization via [`WindowedFilterSource`] — only
    /// `strip_height + 2 * overlap` rows are buffered at a time instead
    /// of the full image.
    #[cfg(feature = "std")]
    Filter(zenfilters::Pipeline),

    // === ICC color management (requires std for the CMS) ===
    /// Apply an ICC profile transform to the pixel data.
    ///
    /// Converts pixels from the source ICC profile's color space to the
    /// destination ICC profile's color space, row-by-row via lcms.
    /// The pixel format (layout, depth) is preserved — only color values change.
    ///
    /// Provide the raw ICC profile bytes for source and destination.
    /// The transform is built at compile time from the upstream format.
    #[cfg(feature = "std")]
    IccTransform {
        /// Source ICC profile bytes.
        src_icc: alloc::sync::Arc<[u8]>,
        /// Destination ICC profile bytes.
        dst_icc: alloc::sync::Arc<[u8]>,
    },

    // === HDR / scene-referred -> SDR display tone mapping ===
    /// Apply a streaming HDR/scene-referred -> SDR [`zencodecs::engine::ToneMap`]
    /// (`BT.2408`, `BT.2446A/B/C`, `Mobius`, `FilmicSpline`, `AgX`, `AgX Custom CDL`,
    /// `ACES AP1`, `Hable`, `Narkowicz`, `Clamp`) without full-frame materialization.
    #[cfg(all(feature = "std", feature = "tonemap"))]
    ToneMap(zencodecs::engine::ToneMap),

    // === Alpha operations ===
    /// Remove alpha channel by compositing onto a solid matte color.
    ///
    /// Produces RGB output (3 bytes/pixel) suitable for JPEG encoding.
    /// Alpha blending is in sRGB space (matching browser behavior).
    RemoveAlpha {
        /// Matte color [R, G, B] in sRGB.
        matte: [u8; 3],
    },

    /// Add an opaque alpha channel to an RGB source.
    ///
    /// RGB → RGBA with A=255. No-op if upstream is already RGBA.
    AddAlpha,

    // === Overlay / watermark ===
    /// Overlay a small image on top of the pipeline output.
    ///
    /// The overlay image is provided as raw pixel data and composited
    /// via Porter-Duff source-over at the given position with opacity.
    /// Both the upstream and overlay are auto-converted to premultiplied
    /// linear f32 for correct blending.
    Overlay {
        /// Raw pixel data of the overlay image (row-major, tightly packed).
        image_data: alloc::vec::Vec<u8>,
        /// Overlay image width.
        width: u32,
        /// Overlay image height.
        height: u32,
        /// Pixel format of the overlay data.
        format: PixelFormat,
        /// X position on the background (clamped to ≥0).
        x: i32,
        /// Y position on the background (clamped to ≥0).
        y: i32,
        /// Opacity factor (0.0 = invisible, 1.0 = full).
        opacity: f32,
        /// Blend mode (default: SrcOver if None).
        blend_mode: Option<zenblend::BlendMode>,
    },

    // === Content-adaptive (materialize + analyze) ===
    /// Analyze materialized pixels, then build a downstream source chain.
    ///
    /// The closure receives the fully materialized upstream image and must
    /// return a [`Source`] to continue the pipeline. This is the low-level
    /// primitive for content-adaptive operations — face detection, image
    /// classification, or any analysis that needs full-frame pixel access
    /// before deciding what operations to apply.
    ///
    /// Not representable in JSON — use named variants like [`CropWhitespace`]
    /// for declarative pipelines.
    ///
    /// During [`estimate()`](PipelineGraph::estimate), treated as worst-case
    /// pass-through (upstream dimensions unchanged).
    Analyze(AnalyzeBuilder),

    /// Detect and crop uniform borders (whitespace trimming).
    ///
    /// Materializes the upstream image, scans inward from each edge to find
    /// where pixel values diverge from the border color by more than
    /// `threshold`, then crops to the content bounds plus `percent_padding`.
    ///
    /// During [`estimate()`](PipelineGraph::estimate), treated as worst-case
    /// no-op (dimensions unchanged — actual crop can only be smaller).
    CropWhitespace {
        /// Color distance threshold (0–255). Pixels within this distance
        /// of the border color are considered "whitespace".
        threshold: u8,
        /// Padding to add around detected content, as a percentage of the
        /// content dimensions (0.0 = tight crop, 0.05 = 5% padding).
        percent_padding: f32,
    },

    // === Canvas ===
    /// Expand the canvas by adding padding around the content.
    ///
    /// Streaming — no materialization. Uses [`ExpandCanvasSource`] internally.
    /// Background color is RGBA [u8; 4].
    ExpandCanvas {
        left: u32,
        top: u32,
        right: u32,
        bottom: u32,
        /// Background color as RGBA bytes.
        bg_color: [u8; 4],
    },

    /// Expand the canvas with a [`CanvasFill`] mode (zenpipe#23) —
    /// solid / edge-replicate / mirror / repeat. [`ExpandCanvas`](Self::ExpandCanvas)
    /// is the `CanvasFill::Solid` special case. Streaming; the non-solid
    /// modes buffer only the rows the vertical padding needs (see
    /// [`ExpandCanvasSource::with_fill`]).
    ExtendCanvas {
        left: u32,
        top: u32,
        right: u32,
        bottom: u32,
        fill: CanvasFill,
    },

    /// Fill a rectangle on the image with a solid color.
    ///
    /// Materializes the upstream, draws the rectangle, re-streams.
    FillRect {
        x1: u32,
        y1: u32,
        x2: u32,
        y2: u32,
        /// Fill color as RGBA bytes.
        color: [u8; 4],
    },

    // === Barriers ===
    /// Custom materialization barrier — drain upstream, transform, re-stream.
    ///
    /// The closure receives `(data, width, height, format)` and may mutate all.
    /// The label is shown in pipeline traces (e.g., "watermark_overlay", "white_balance").
    Materialize {
        label: &'static str,
        transform: MaterializeTransform,
    },

    /// Terminal output node. `compile()` returns the Source feeding this node.
    Output,
}

struct GraphNode {
    op: Option<Box<NodeOp>>,
}

struct Edge {
    from: NodeId,
    to: NodeId,
    kind: EdgeKind,
}

/// Maximum recursion depth for graph compilation/estimation.
/// Prevents stack overflow from cycles or pathologically deep graphs.
const MAX_GRAPH_DEPTH: usize = 256;

// Re-export UpstreamMeta from trace module when std is available.
#[cfg(feature = "std")]
use crate::trace::UpstreamMeta;

// Minimal UpstreamMeta for no_std builds — fields captured for API parity but not consumed.
#[cfg(not(feature = "std"))]
#[allow(dead_code)]
struct UpstreamMeta {
    format: PixelFormat,
    width: u32,
    height: u32,
}

/// A directed acyclic graph of image operations.
///
/// Build the graph by adding nodes and edges, then call [`compile`](Self::compile)
/// to produce an executable [`Source`] chain.
pub struct PipelineGraph {
    nodes: Vec<GraphNode>,
    edges: Vec<Edge>,
    /// Trace facade — inactive by default, zero-cost no-ops.
    #[cfg(feature = "std")]
    tracer: crate::trace::Tracer,
}

impl PipelineGraph {
    pub fn new() -> Self {
        Self {
            nodes: Vec::new(),
            edges: Vec::new(),
            #[cfg(feature = "std")]
            tracer: crate::trace::Tracer::inactive(),
        }
    }

    /// Add a node and return its ID.
    pub fn add_node(&mut self, op: NodeOp) -> NodeId {
        let id = self.nodes.len();
        self.nodes.push(GraphNode {
            op: Some(Box::new(op)),
        });
        id
    }

    /// Connect `from` → `to` with the given edge kind.
    pub fn add_edge(&mut self, from: NodeId, to: NodeId, kind: EdgeKind) {
        self.edges.push(Edge { from, to, kind });
    }

    /// Validate graph structure: no cycles, valid node references, exactly one output.
    ///
    /// Called automatically by [`estimate()`](Self::estimate) and [`compile()`](Self::compile).
    pub fn validate(&self) -> crate::PipeResult<()> {
        // Must have at least one node
        if self.nodes.is_empty() {
            return Err(at!(PipeError::Op("graph has no nodes".to_string())));
        }

        // Exactly one Output node
        let output_count = self
            .nodes
            .iter()
            .filter(|n| matches!(n.op.as_deref(), Some(NodeOp::Output)))
            .count();
        if output_count == 0 {
            return Err(at!(PipeError::Op("graph has no Output node".to_string())));
        }
        if output_count > 1 {
            return Err(at!(PipeError::Op(alloc::format!(
                "graph has {output_count} Output nodes, expected 1"
            ))));
        }

        // All edge references must be valid node indices
        for (i, e) in self.edges.iter().enumerate() {
            if e.from >= self.nodes.len() {
                return Err(at!(PipeError::Op(alloc::format!(
                    "edge {i}: source node {} out of range (graph has {} nodes)",
                    e.from,
                    self.nodes.len()
                ))));
            }
            if e.to >= self.nodes.len() {
                return Err(at!(PipeError::Op(alloc::format!(
                    "edge {i}: target node {} out of range (graph has {} nodes)",
                    e.to,
                    self.nodes.len()
                ))));
            }
            if e.from == e.to {
                return Err(at!(PipeError::Op(alloc::format!(
                    "edge {i}: self-loop on node {}",
                    e.from
                ))));
            }
        }

        // Cycle detection via iterative DFS with coloring (white/gray/black).
        // 0=white (unvisited), 1=gray (in progress), 2=black (done).
        //
        // Iterative — recursive DFS would blow the stack on a deep linear
        // DAG (no MAX_GRAPH_DEPTH guard fires before the OS stack does on
        // ~30k–100k linearly-chained nodes).
        let mut color = alloc::vec![0u8; self.nodes.len()];
        for start in 0..self.nodes.len() {
            if color[start] == 0 {
                self.dfs_cycle_check_iter(start, &mut color)?;
            }
        }

        Ok(())
    }

    /// Iterative DFS cycle detection. Traverses edges in reverse (to→from is
    /// our direction). Uses an explicit work stack so the OS call stack stays
    /// bounded regardless of graph depth.
    fn dfs_cycle_check_iter(&self, start: usize, color: &mut [u8]) -> crate::PipeResult<()> {
        // Each frame: (node, index_of_next_edge_to_examine).
        // On first push, color[node] is set to 1 (gray); when the frame's
        // edge-iteration completes, we pop and set color[node] = 2 (black).
        let mut stack: alloc::vec::Vec<(usize, usize)> = alloc::vec::Vec::new();
        color[start] = 1;
        stack.push((start, 0));

        while let Some((node, mut edge_idx)) = stack.pop() {
            let mut advanced = false;
            while edge_idx < self.edges.len() {
                let e = &self.edges[edge_idx];
                edge_idx += 1;
                if e.to != node {
                    continue;
                }
                let upstream = e.from;
                match color[upstream] {
                    1 => {
                        return Err(at!(PipeError::Op(alloc::format!(
                            "cycle detected: node {upstream} → node {node}"
                        ))));
                    }
                    0 => {
                        // Save resumption point on this frame, then descend.
                        stack.push((node, edge_idx));
                        color[upstream] = 1;
                        stack.push((upstream, 0));
                        advanced = true;
                        break;
                    }
                    _ => { /* black — already fully explored */ }
                }
            }
            if !advanced {
                // All edges exhausted — mark this node black.
                color[node] = 2;
            }
        }
        Ok(())
    }

    /// Estimate resource usage without decoding any pixels.
    ///
    /// Propagates worst-case dimensions through the graph and computes
    /// peak memory estimates. Call this before [`compile()`](Self::compile)
    /// to reject oversized requests cheaply.
    ///
    /// `source_info` maps [`NodeOp::Source`] node IDs to their dimensions
    /// (typically from decoder header probes).
    ///
    /// Content-adaptive nodes ([`CropWhitespace`](NodeOp::CropWhitespace),
    /// [`Analyze`](NodeOp::Analyze)) estimate worst-case (upstream dimensions
    /// unchanged), since their actual output can only be smaller.
    pub fn estimate(
        &self,
        source_info: &hashbrown::HashMap<NodeId, SourceInfo>,
    ) -> crate::PipeResult<ResourceEstimate> {
        self.validate()?;
        let output_id = self
            .nodes
            .iter()
            .position(|n| matches!(n.op.as_deref(), Some(NodeOp::Output)))
            .unwrap(); // safe: validate() ensures exactly one Output

        let mut estimate = ResourceEstimate::default();
        let dims = self.estimate_from_output(output_id, source_info, &mut estimate)?;
        estimate.output_width = dims.width;
        estimate.output_height = dims.height;
        estimate.output_format = dims.format;
        Ok(estimate)
    }

    /// Iteratively estimate resource usage from `output_id` backward through the DAG.
    ///
    /// Uses an explicit heap work stack instead of call-stack recursion so deep
    /// graphs consume O(1) stack space even in unoptimized debug builds.
    fn estimate_from_output(
        &self,
        output_id: NodeId,
        source_info: &hashbrown::HashMap<NodeId, SourceInfo>,
        est: &mut ResourceEstimate,
    ) -> crate::PipeResult<SourceInfo> {
        enum EstTask {
            Enter(NodeId, usize),
            Finish1(NodeId),
            Finish2(NodeId),
        }

        let mut stack = alloc::vec![EstTask::Enter(output_id, 0)];
        let mut results: Vec<SourceInfo> = Vec::new();

        while let Some(task) = stack.pop() {
            match task {
                EstTask::Enter(node_id, depth) => {
                    if depth > MAX_GRAPH_DEPTH {
                        return Err(at!(PipeError::Op(alloc::format!(
                            "graph depth exceeds {MAX_GRAPH_DEPTH} at node {node_id}"
                        ))));
                    }
                    let op = self
                        .nodes
                        .get(node_id)
                        .and_then(|n| n.op.as_deref())
                        .ok_or_else(|| {
                            at!(PipeError::Op(alloc::format!("node {node_id} has no op")))
                        })?;

                    match op {
                        NodeOp::Source => {
                            let info = source_info.get(&node_id).cloned().ok_or_else(|| {
                                at!(PipeError::Op(alloc::format!(
                                    "no source info for node {node_id}"
                                )))
                            })?;
                            results.push(info);
                        }
                        NodeOp::Output => {
                            let input_id = self.find_input(node_id, EdgeKind::Input)?;
                            stack.push(EstTask::Enter(input_id, depth + 1));
                        }
                        NodeOp::LayoutComposite { .. } => {
                            let fg_id = self.find_input(node_id, EdgeKind::Input)?;
                            let bg_id = self.find_input(node_id, EdgeKind::Canvas)?;
                            stack.push(EstTask::Finish2(node_id));
                            stack.push(EstTask::Enter(bg_id, depth + 1));
                            stack.push(EstTask::Enter(fg_id, depth + 1));
                        }
                        NodeOp::Composite { .. } => {
                            let bg_id = self.find_input(node_id, EdgeKind::Canvas)?;
                            let fg_id = self.find_input(node_id, EdgeKind::Input)?;
                            stack.push(EstTask::Finish2(node_id));
                            stack.push(EstTask::Enter(fg_id, depth + 1));
                            stack.push(EstTask::Enter(bg_id, depth + 1));
                        }
                        _ => {
                            let input_id = self.find_input(node_id, EdgeKind::Input)?;
                            stack.push(EstTask::Finish1(node_id));
                            stack.push(EstTask::Enter(input_id, depth + 1));
                        }
                    }
                }
                EstTask::Finish1(node_id) => {
                    let upstream = results.pop().ok_or_else(|| {
                        at!(PipeError::Op(alloc::format!(
                            "missing upstream estimate for node {node_id}"
                        )))
                    })?;
                    let op = self
                        .nodes
                        .get(node_id)
                        .and_then(|n| n.op.as_deref())
                        .ok_or_else(|| {
                            at!(PipeError::Op(alloc::format!("node {node_id} has no op")))
                        })?;
                    results.push(estimate_unary_op(op, upstream, est)?);
                }
                EstTask::Finish2(node_id) => {
                    let second = results.pop().ok_or_else(|| {
                        at!(PipeError::Op(alloc::format!(
                            "missing second estimate for node {node_id}"
                        )))
                    })?;
                    let first = results.pop().ok_or_else(|| {
                        at!(PipeError::Op(alloc::format!(
                            "missing first estimate for node {node_id}"
                        )))
                    })?;
                    let op = self
                        .nodes
                        .get(node_id)
                        .and_then(|n| n.op.as_deref())
                        .ok_or_else(|| {
                            at!(PipeError::Op(alloc::format!("node {node_id} has no op")))
                        })?;
                    results.push(estimate_binary_op(op, first, second, est));
                }
            }
        }

        results.pop().ok_or_else(|| {
            at!(PipeError::Op(
                "graph estimation produced no output".to_string()
            ))
        })
    }

    /// Compile the graph into a single output [`Source`].
    ///
    /// `sources` maps [`Source`](NodeOp::Source) node IDs to their concrete sources
    /// (e.g., decoder outputs). Each source is consumed exactly once.
    ///
    /// The graph must have exactly one [`Output`](NodeOp::Output) node.
    pub fn compile(
        mut self,
        mut sources: hashbrown::HashMap<NodeId, Box<dyn Source>>,
    ) -> crate::PipeResult<Box<dyn Source>> {
        self.validate()?;
        let output_id = self
            .nodes
            .iter()
            .position(|n| matches!(n.op.as_deref(), Some(NodeOp::Output)))
            .unwrap();

        self.compile_from_output(output_id, &mut sources)
    }

    /// Compile with tracing enabled. Returns the pipeline source and collected trace.
    ///
    /// Every node boundary gets a `TracingSource` wrapper that records format,
    /// dimensions, and alpha changes. The trace is collected in a shared
    /// `PipelineTrace` accessible after the pipeline is drained.
    #[cfg(feature = "std")]
    pub fn compile_traced(
        mut self,
        mut sources: hashbrown::HashMap<NodeId, Box<dyn Source>>,
        config: &crate::trace::TraceConfig,
    ) -> TracedPipelineResult {
        let compile_start = std::time::Instant::now();
        self.validate()?;
        let trace =
            alloc::sync::Arc::new(std::sync::Mutex::new(crate::trace::PipelineTrace::new()));
        if config.memory_timeline {
            // The ledger's clock starts here so analysis-time
            // materializations share the execution axis (zenpipe#8).
            trace.lock().unwrap_or_else(PoisonError::into_inner).memory = Some(
                alloc::sync::Arc::new(std::sync::Mutex::new(crate::trace::MemoryLedger::new())),
            );
        }

        // Capture graph edges into the trace.
        {
            let edge_traces: Vec<crate::trace::DagSnapshotEdge> = self
                .edges
                .iter()
                .map(|e| crate::trace::DagSnapshotEdge {
                    from: e.from as u32,
                    to: e.to as u32,
                    kind: match e.kind {
                        EdgeKind::Input => alloc::string::String::from("input"),
                        EdgeKind::Canvas => alloc::string::String::from("canvas"),
                    },
                })
                .collect();
            trace.lock().unwrap_or_else(PoisonError::into_inner).edges = edge_traces;
        }

        self.tracer = crate::trace::Tracer::active(trace.clone(), config.timing)
            .with_strip_events(config.strip_events);

        let output_id = self
            .nodes
            .iter()
            .position(|n| matches!(n.op.as_deref(), Some(NodeOp::Output)))
            .unwrap();

        let source = self.compile_from_output(output_id, &mut sources)?;
        trace
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .compile_duration = Some(compile_start.elapsed());
        Ok((source, trace))
    }

    fn find_input(&self, node_id: NodeId, kind: EdgeKind) -> crate::PipeResult<NodeId> {
        // Return an error if there are *multiple* edges of the same kind
        // into this node (audit M4). validate() does not enforce per-kind
        // cardinality, so a job that accidentally declared two Input edges
        // would have silently dropped one in the previous code.
        let mut found: Option<NodeId> = None;
        for e in &self.edges {
            if e.to == node_id && e.kind == kind {
                if let Some(prev) = found {
                    return Err(at!(PipeError::Op(alloc::format!(
                        "node {node_id} has multiple {kind:?} input edges (from {prev} and {})",
                        e.from
                    ))));
                }
                found = Some(e.from);
            }
        }
        found.ok_or_else(|| {
            at!(PipeError::Op(alloc::format!(
                "node {node_id} has no {kind:?} input edge"
            )))
        })
    }

    fn output_count(&self, node_id: NodeId) -> usize {
        self.edges.iter().filter(|e| e.from == node_id).count()
    }

    fn peek_op(&self, id: NodeId) -> Option<&NodeOp> {
        self.nodes[id].op.as_deref()
    }

    fn take_op(&mut self, id: NodeId) -> crate::PipeResult<Box<NodeOp>> {
        self.nodes[id]
            .op
            .take()
            .ok_or_else(|| at!(PipeError::Op(alloc::format!("node {id} already compiled"))))
    }

    /// Iteratively compile the graph from `output_id` backward through the DAG.
    ///
    /// Uses an explicit heap work stack and `#[inline(never)]` per-operation leaf
    /// helpers so compilation stack usage stays O(1) and well under the 1 MiB
    /// Windows main-thread stack even in unoptimized debug builds (zenpipe#104).
    fn compile_from_output(
        &mut self,
        output_id: NodeId,
        sources: &mut hashbrown::HashMap<NodeId, Box<dyn Source>>,
    ) -> crate::PipeResult<Box<dyn Source>> {
        #[cfg(feature = "std")]
        type TraceMeta = (&'static str, alloc::string::String, bool);

        enum CompileTask {
            Enter {
                node_id: NodeId,
                depth: usize,
            },
            Finish1 {
                node_id: NodeId,
                #[cfg(feature = "std")]
                trace_meta: Option<TraceMeta>,
                action: UnaryCompileOp,
            },
            Finish2 {
                node_id: NodeId,
                #[cfg(feature = "std")]
                trace_meta: Option<TraceMeta>,
                action: BinaryCompileOp,
            },
        }

        let mut stack = alloc::vec![CompileTask::Enter {
            node_id: output_id,
            depth: 0,
        }];
        let mut values: Vec<Box<dyn Source>> = Vec::new();

        while let Some(task) = stack.pop() {
            match task {
                CompileTask::Enter { node_id, depth } => {
                    if depth > MAX_GRAPH_DEPTH {
                        return Err(at!(PipeError::Op(alloc::format!(
                            "graph depth exceeds {MAX_GRAPH_DEPTH} at node {node_id}"
                        ))));
                    }

                    // Capture op metadata before it's consumed — only when tracer is active.
                    // Description is computed eagerly here (before take_op consumes it),
                    // but only when tracing is on — zero alloc when inactive.
                    #[cfg(feature = "std")]
                    let trace_meta = if self.tracer.is_active() {
                        self.peek_op(node_id).map(|op| {
                            (
                                crate::trace::node_op_name(op),
                                crate::trace::node_op_description(op),
                                crate::trace::node_op_materializes(op),
                            )
                        })
                    } else {
                        None
                    };

                    let op = self.take_op(node_id)?;
                    match *op {
                        NodeOp::Source => {
                            let source = sources.remove(&node_id).ok_or_else(|| {
                                PipeError::Op(alloc::format!(
                                    "no source provided for node {node_id}"
                                ))
                            })?;
                            #[cfg(feature = "std")]
                            let source =
                                wrap_traced_node(&self.tracer, node_id, source, trace_meta, None);
                            values.push(source);
                        }
                        NodeOp::LayoutComposite { .. } => {
                            let fg_id = self.find_input(node_id, EdgeKind::Input)?;
                            let bg_id = self.find_input(node_id, EdgeKind::Canvas)?;
                            stack.push(CompileTask::Finish2 {
                                node_id,
                                #[cfg(feature = "std")]
                                trace_meta,
                                action: BinaryCompileOp::Op(op),
                            });
                            stack.push(CompileTask::Enter {
                                node_id: bg_id,
                                depth: depth + 1,
                            });
                            stack.push(CompileTask::Enter {
                                node_id: fg_id,
                                depth: depth + 1,
                            });
                        }
                        NodeOp::Composite { .. } => {
                            let bg_id = self.find_input(node_id, EdgeKind::Canvas)?;
                            let fg_id = self.find_input(node_id, EdgeKind::Input)?;
                            stack.push(CompileTask::Finish2 {
                                node_id,
                                #[cfg(feature = "std")]
                                trace_meta,
                                action: BinaryCompileOp::Op(op),
                            });
                            stack.push(CompileTask::Enter {
                                node_id: fg_id,
                                depth: depth + 1,
                            });
                            stack.push(CompileTask::Enter {
                                node_id: bg_id,
                                depth: depth + 1,
                            });
                        }
                        NodeOp::PixelTransform(pixel_op) => {
                            let input_id = self.find_input(node_id, EdgeKind::Input)?;
                            let (upstream_id, mut ops) = self.collect_pixel_op_chain(input_id);
                            ops.push(pixel_op);
                            stack.push(CompileTask::Finish1 {
                                node_id,
                                #[cfg(feature = "std")]
                                trace_meta,
                                action: UnaryCompileOp::PixelChain(ops),
                            });
                            stack.push(CompileTask::Enter {
                                node_id: upstream_id,
                                depth: depth + 1,
                            });
                        }
                        #[cfg(feature = "std")]
                        NodeOp::Filter(pipeline) => {
                            let input_id = self.find_input(node_id, EdgeKind::Input)?;
                            // Fuse resize→filter: if upstream is Resize, use f32 path
                            // to avoid sRGB encode→decode roundtrip (~15% savings).
                            if matches!(self.peek_op(input_id), Some(NodeOp::Resize { .. }))
                                && self.output_count(input_id) <= 1
                            {
                                let resize_op = self.take_op(input_id)?;
                                let NodeOp::Resize { w, h, .. } = *resize_op else {
                                    unreachable!()
                                };
                                let resize_input_id = self.find_input(input_id, EdgeKind::Input)?;
                                stack.push(CompileTask::Finish1 {
                                    node_id,
                                    trace_meta,
                                    action: UnaryCompileOp::FusedResizeFilter {
                                        w,
                                        h,
                                        pipeline: Box::new(pipeline),
                                    },
                                });
                                stack.push(CompileTask::Enter {
                                    node_id: resize_input_id,
                                    depth: depth + 1,
                                });
                            } else {
                                stack.push(CompileTask::Finish1 {
                                    node_id,
                                    trace_meta,
                                    action: UnaryCompileOp::Filter(Box::new(pipeline)),
                                });
                                stack.push(CompileTask::Enter {
                                    node_id: input_id,
                                    depth: depth + 1,
                                });
                            }
                        }
                        _ => {
                            let input_id = self.find_input(node_id, EdgeKind::Input)?;
                            stack.push(CompileTask::Finish1 {
                                node_id,
                                #[cfg(feature = "std")]
                                trace_meta,
                                action: UnaryCompileOp::Op(op),
                            });
                            stack.push(CompileTask::Enter {
                                node_id: input_id,
                                depth: depth + 1,
                            });
                        }
                    }
                }
                CompileTask::Finish1 {
                    node_id,
                    #[cfg(feature = "std")]
                    trace_meta,
                    action,
                } => {
                    let upstream = values.pop().ok_or_else(|| {
                        at!(PipeError::Op(alloc::format!(
                            "missing upstream source for node {node_id}"
                        )))
                    })?;
                    let (source, _meta) = apply_unary_op(
                        action,
                        upstream,
                        #[cfg(feature = "std")]
                        &self.tracer,
                    )?;
                    #[cfg(feature = "std")]
                    let source =
                        wrap_traced_node(&self.tracer, node_id, source, trace_meta, _meta.as_ref());
                    values.push(source);
                }
                CompileTask::Finish2 {
                    node_id,
                    #[cfg(feature = "std")]
                    trace_meta,
                    action,
                } => {
                    let second = values.pop().ok_or_else(|| {
                        at!(PipeError::Op(alloc::format!(
                            "missing second source for node {node_id}"
                        )))
                    })?;
                    let first = values.pop().ok_or_else(|| {
                        at!(PipeError::Op(alloc::format!(
                            "missing first source for node {node_id}"
                        )))
                    })?;
                    let (source, _meta) = apply_binary_op(
                        action,
                        first,
                        second,
                        #[cfg(feature = "std")]
                        &self.tracer,
                    )?;
                    #[cfg(feature = "std")]
                    let source =
                        wrap_traced_node(&self.tracer, node_id, source, trace_meta, _meta.as_ref());
                    values.push(source);
                }
            }
        }

        values.pop().ok_or_else(|| {
            at!(PipeError::Op(
                "graph compilation produced no output".to_string()
            ))
        })
    }

    /// Walk backward through consecutive PixelTransform nodes with single outputs,
    /// collecting their ops in upstream-first order.
    fn collect_pixel_op_chain(&mut self, mut node_id: NodeId) -> (NodeId, Vec<Box<dyn PixelOp>>) {
        let mut ops = Vec::new();
        while matches!(self.peek_op(node_id), Some(NodeOp::PixelTransform(_)))
            && self.output_count(node_id) <= 1
        {
            let op = self.take_op(node_id).unwrap();
            let NodeOp::PixelTransform(pixel_op) = *op else {
                unreachable!()
            };
            ops.push(pixel_op);
            node_id = self.find_input(node_id, EdgeKind::Input).unwrap();
        }
        ops.reverse();
        (node_id, ops)
    }
}

impl Default for PipelineGraph {
    fn default() -> Self {
        Self::new()
    }
}

mod compile;
mod estimate;
use compile::*;
use estimate::*;
