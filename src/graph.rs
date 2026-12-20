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

// =============================================================================
// Out-of-line estimation helpers (keep iterative estimator stack frame tiny)
// =============================================================================

#[inline(never)]
fn estimate_unary_op(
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
            if pipeline.has_neighborhood_filter() {
                let overlap = pipeline.max_neighborhood_radius(upstream.width, upstream.height);
                let rows = 16u64 + 2 * overlap as u64;
                est.streaming_bytes += rows
                    * upstream.width as u64
                    * format::RGBAF32_LINEAR.layout().bytes_per_pixel() as u64;
            }
            est.streaming_bytes += strip_mem(upstream.width, &format::RGBAF32_LINEAR);
            Ok(SourceInfo {
                width: upstream.width,
                height: upstream.height,
                format: format::RGBAF32_LINEAR,
            })
        }

        #[cfg(feature = "std")]
        NodeOp::IccTransform { .. } => {
            est.streaming_bytes += strip_mem(upstream.width, &upstream.format);
            Ok(upstream)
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
fn estimate_constrain(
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
fn estimate_layout(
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
fn estimate_binary_op(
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

// =============================================================================
// Out-of-line compilation helpers (each leaf `#[inline(never)]` so debug stack
// usage stays O(1) and never merges all NodeOp locals into one giant frame)
// =============================================================================

enum UnaryCompileOp {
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

enum BinaryCompileOp {
    Op(Box<NodeOp>),
}

#[cfg(feature = "std")]
#[inline(never)]
fn wrap_traced_node(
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

fn capture_meta(source: &dyn Source) -> Option<UpstreamMeta> {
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

fn ensure_fmt(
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
fn apply_unary_op(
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
            NodeOp::RemoveAlpha { matte } => compile_remove_alpha(
                upstream,
                matte,
                #[cfg(feature = "std")]
                tracer,
            ),
            NodeOp::AddAlpha => {
                let meta = capture_meta(upstream.as_ref());
                Ok((
                    ensure_fmt(
                        upstream,
                        format::RGBA8_SRGB,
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
fn apply_binary_op(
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
fn compile_layout(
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
fn compile_layout_composite(
    mut fg: Box<dyn Source>,
    bg: Box<dyn Source>,
    mut plan: zenlayout::LayoutPlan,
    filter: zenresize::Filter,
    #[cfg(feature = "std")] tracer: &crate::trace::Tracer,
) -> crate::PipeResult<(Box<dyn Source>, Option<UpstreamMeta>)> {
    plan.canvas_color = zenlayout::CanvasColor::Transparent;
    let meta = capture_meta(fg.as_ref());
    fg = ensure_fmt(
        fg,
        format::RGBA8_SRGB,
        "LayoutComposite",
        #[cfg(feature = "std")]
        tracer,
    )?;
    let fg_w = fg.width();
    let fg_h = fg.height();
    let resizer = crate::execute_layout::streaming_from_plan_batched(
        fg_w,
        fg_h,
        &plan,
        zenresize::PixelFormat::RGBA8_SRGB,
        filter,
        16,
    );
    fg = Box::new(ResizeSource::from_streaming(fg, resizer, 16)?);

    let fg = ensure_fmt(
        fg,
        format::RGBAF32_LINEAR_PREMUL,
        "LayoutComposite",
        #[cfg(feature = "std")]
        tracer,
    )?;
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
fn compile_resize(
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
fn compile_constrain(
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
fn compile_resize_advanced(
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
fn compile_orient_source(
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
fn compile_composite(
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
#[inline(never)]
fn compile_filter_source(
    upstream: Box<dyn Source>,
    pipeline: zenfilters::Pipeline,
    tracer: &crate::trace::Tracer,
) -> crate::PipeResult<(Box<dyn Source>, Option<UpstreamMeta>)> {
    let meta = capture_meta(upstream.as_ref());
    let target = linear_f32_for_upstream(&upstream.format());
    let upstream = ensure_fmt(upstream, target, "Filter", tracer)?;
    let result: Box<dyn Source> = if pipeline.has_neighborhood_filter() {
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
fn compile_fused_resize_filter(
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
    let result: Box<dyn Source> = if pipeline.has_neighborhood_filter() {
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
fn compile_remove_alpha(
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
fn compile_overlay(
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
fn compile_crop_whitespace(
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
fn compile_fill_rect(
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
fn exact_identity_layout(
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
fn ensure_format(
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
fn build_constraint(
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
fn strip_mem(width: u32, fmt: &PixelFormat) -> u64 {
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
fn detect_content_bounds(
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
