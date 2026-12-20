//! Command pipeline and decoder negotiation.
//!
//! Two-phase layout planning:
//! 1. [`compute_layout()`] — compute ideal layout from commands + source dimensions → [`IdealLayout`] + [`DecoderRequest`]
//! 2. [`IdealLayout::finalize()`] — given what the decoder actually did ([`DecoderOffer`]), compute remaining work → [`LayoutPlan`]
//!
//! ```text
//!     Commands + Source
//!           │
//!           ▼
//!     ┌──────────────┐     ┌──────────────┐
//!     │compute_layout│────►│DecoderRequest│───► Decoder
//!     └──────────────┘     └──────────────┘        │
//!           │                                      │
//!           ▼                                      ▼
//!     ┌───────────┐       ┌─────────────┐    ┌───────────┐
//!     │IdealLayout│──────►│ finalize()  │◄───│DecoderOffer│
//!     └───────────┘       └─────────────┘    └───────────┘
//!                               │
//!                               ▼
//!                         ┌──────────┐
//!                         │LayoutPlan│ ── final operations
//!                         └──────────┘
//! ```

use crate::constraint::{
    CanvasColor, Constraint, ConstraintMode, Layout, LayoutError, Rect, Size, SourceCrop,
};
#[allow(unused_imports)]
use crate::float_math::Float;
use crate::orientation::{Orientation, OrientationExt};
use whereat::{At, at};

use alloc::vec::Vec;

/// Rotation amount for manual rotation commands.
#[non_exhaustive]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Rotation {
    /// 90 degrees clockwise.
    Rotate90,
    /// 180 degrees.
    Rotate180,
    /// 270 degrees clockwise (90 counter-clockwise).
    Rotate270,
}

/// Axis for manual flip commands.
#[non_exhaustive]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum FlipAxis {
    /// Flip left-right.
    Horizontal,
    /// Flip top-bottom.
    Vertical,
}

/// A coordinate in the region viewport, expressed as a percentage of the
/// source dimension plus a pixel offset.
///
/// Resolved as: `source_dimension * percent + pixels`
///
/// # Examples
///
/// - `RegionCoord::px(0)` — source origin
/// - `RegionCoord::px(-50)` — 50px before source origin (padding area)
/// - `RegionCoord::pct(1.0)` — source far edge
/// - `RegionCoord::pct_px(1.0, 50)` — 50px past source far edge (padding area)
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct RegionCoord {
    /// Fraction of source dimension (0.0 = origin, 1.0 = far edge).
    pub percent: f32,
    /// Additional pixel offset (can be negative).
    pub pixels: i32,
}

impl RegionCoord {
    /// Coordinate at a pixel offset from the source origin.
    pub const fn px(pixels: i32) -> Self {
        Self {
            percent: 0.0,
            pixels,
        }
    }

    /// Coordinate at a percentage of source dimension.
    pub const fn pct(percent: f32) -> Self {
        Self { percent, pixels: 0 }
    }

    /// Coordinate at a percentage plus pixel offset.
    pub const fn pct_px(percent: f32, pixels: i32) -> Self {
        Self { percent, pixels }
    }

    /// Resolve to absolute pixel coordinate given source dimension.
    ///
    /// Saturates instead of overflowing: an extreme `source_dim * percent`
    /// product or `pixels` offset clamps to `i32::MIN..=i32::MAX` rather
    /// than panicking in debug or wrapping in release.
    pub fn resolve(self, source_dim: u32) -> i32 {
        let scaled = (source_dim as f64 * self.percent as f64).round();
        // f64 -> i32 with `as` already saturates to i32::MIN/MAX in Rust 1.45+.
        let scaled_i32 = scaled as i32;
        scaled_i32.saturating_add(self.pixels)
    }
}

/// A viewport rectangle in source coordinates defining a window into an
/// infinite canvas.
///
/// The source image occupies `[0, source_w) × [0, source_h)`. Areas of the
/// viewport outside the source are filled with `color`. Areas of the source
/// outside the viewport are cropped.
///
/// This unifies crop and pad into a single operation:
/// - Viewport smaller than source → crop
/// - Viewport extending beyond source → pad
/// - Viewport entirely outside source → blank canvas
///
/// Coordinates are **edge-based** (left, top, right, bottom), not origin + size.
/// A viewport from `(10, 10, 90, 90)` is 80×80 pixels. This differs from
/// [`SourceCrop::pixels`](crate::SourceCrop::pixels) which uses origin + size:
/// `(10, 10, 80, 80)` for the same region.
#[derive(Copy, Clone, Debug, PartialEq)]
pub struct Region {
    /// Left edge of viewport in source x-coordinates.
    pub left: RegionCoord,
    /// Top edge of viewport in source y-coordinates.
    pub top: RegionCoord,
    /// Right edge of viewport in source x-coordinates.
    pub right: RegionCoord,
    /// Bottom edge of viewport in source y-coordinates.
    pub bottom: RegionCoord,
    /// Fill color for areas outside the source image.
    pub color: CanvasColor,
}

impl Region {
    /// Viewport from pixel edge coordinates (transparent fill).
    ///
    /// `Region::crop(10, 10, 90, 90)` selects an 80×80 region.
    pub const fn crop(left: i32, top: i32, right: i32, bottom: i32) -> Self {
        Self {
            left: RegionCoord::px(left),
            top: RegionCoord::px(top),
            right: RegionCoord::px(right),
            bottom: RegionCoord::px(bottom),
            color: CanvasColor::Transparent,
        }
    }

    /// Uniform padding around the full source.
    ///
    /// `amount` is clamped to `i32::MAX` so callers passing values up to
    /// `u32::MAX` don't trip `-(i32::MIN)` overflow inside `RegionCoord::px`.
    pub const fn padded(amount: u32, color: CanvasColor) -> Self {
        // Saturating cast: any u32 above i32::MAX is clamped down. Once `a`
        // is in `0..=i32::MAX`, both `-a` and `+a` are representable as i32.
        let a = if amount > i32::MAX as u32 {
            i32::MAX
        } else {
            amount as i32
        };
        Self {
            left: RegionCoord::px(-a),
            top: RegionCoord::px(-a),
            right: RegionCoord::pct_px(1.0, a),
            bottom: RegionCoord::pct_px(1.0, a),
            color,
        }
    }

    /// Blank canvas (viewport entirely outside source).
    ///
    /// Creates a viewport in negative coordinate space with the given
    /// dimensions, guaranteeing zero overlap with the source image.
    ///
    /// `width` and `height` are clamped to `i32::MAX - 1` so adversarial
    /// near-`u32::MAX` inputs don't trigger `-(i32::MIN)` overflow when
    /// computing the negative-space placement.
    pub const fn blank(width: u32, height: u32, color: CanvasColor) -> Self {
        // Place viewport so right edge = -1, bottom edge = -1.
        // Source occupies [0, source_w) × [0, source_h), so a viewport
        // ending at -1 can never overlap regardless of source dimensions.
        // Saturating cast keeps `-w - 1` and `-h - 1` inside i32.
        let cap = i32::MAX - 1;
        let w = if width > cap as u32 {
            cap
        } else {
            width as i32
        };
        let h = if height > cap as u32 {
            cap
        } else {
            height as i32
        };
        Self {
            left: RegionCoord::px(-w - 1),
            top: RegionCoord::px(-h - 1),
            right: RegionCoord::px(-1),
            bottom: RegionCoord::px(-1),
            color,
        }
    }

    /// Resolve all coordinates against source dimensions.
    /// Returns `(left, top, right, bottom)` in absolute pixels.
    fn resolve(self, source_w: u32, source_h: u32) -> (i32, i32, i32, i32) {
        (
            self.left.resolve(source_w),
            self.top.resolve(source_h),
            self.right.resolve(source_w),
            self.bottom.resolve(source_h),
        )
    }
}

impl SourceCrop {
    /// Convert to an equivalent Region (viewport coordinates, transparent fill).
    pub fn to_region(self) -> Region {
        match self {
            Self::Pixels(r) => Region {
                left: RegionCoord::px(r.x as i32),
                top: RegionCoord::px(r.y as i32),
                right: RegionCoord::px((r.x + r.width) as i32),
                bottom: RegionCoord::px((r.y + r.height) as i32),
                color: CanvasColor::Transparent,
            },
            Self::Percent {
                x,
                y,
                width,
                height,
            } => Region {
                left: RegionCoord::pct(x),
                top: RegionCoord::pct(y),
                right: RegionCoord::pct(x + width),
                bottom: RegionCoord::pct(y + height),
                color: CanvasColor::Transparent,
            },
        }
    }
}

/// A single image processing command.
#[non_exhaustive]
#[derive(Clone, Debug)]
pub enum Command {
    /// Apply EXIF orientation correction (value 1-8).
    AutoOrient(u8),
    /// Manual rotation. Composes with all orientation commands into
    /// a single source transform.
    Rotate(Rotation),
    /// Manual flip. Composes with all orientation commands into
    /// a single source transform.
    Flip(FlipAxis),
    /// Crop in post-orientation coordinates.
    Crop(SourceCrop),
    /// Viewport region in post-orientation coordinates. Unifies crop and pad.
    Region(Region),
    /// Constrain dimensions in post-orientation coordinates.
    Constrain(Constraint),
    /// Add padding around the image.
    Pad(Padding),
    /// A dimension-changing geometric effect (arbitrary rotation, etc.)
    ///
    /// Processed in sequence order — can appear before or after [`Constrain`].
    /// Order matters: crop then rotate ≠ rotate then crop.
    /// A dimension-changing spatial effect (arbitrary rotation, padding, etc.)
    ///
    /// Processed in sequence order by [`compute_layout_sequential()`].
    /// Effects before the [`Constrain`](Self::Constrain) command adjust the
    /// effective source dimensions; effects after adjust the output canvas.
    /// The planner resolves concrete input/output dims for each effect and
    /// stores them in [`IdealLayout::effects`].
    Effect(alloc::boxed::Box<dyn crate::dimension::DimensionEffect>),
}

/// An effect with concrete dimensions at input and output.
///
/// Produced by the planner to tell the execution engine exactly what
/// to apply and what dimensions to expect at each stage.
#[derive(Clone, Debug)]
pub struct ResolvedEffect {
    /// The effect to apply.
    pub effect: alloc::boxed::Box<dyn crate::dimension::DimensionEffect>,
    /// Input dimensions for this effect.
    pub input_dims: Size,
    /// Output dimensions after this effect.
    pub output_dims: Size,
    /// Index in the original command sequence.
    pub command_index: usize,
    /// Whether this effect is before the Constrain/resize step.
    pub before_resize: bool,
}

/// Result of the first phase of layout planning.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub struct IdealLayout {
    /// Net orientation to apply.
    pub orientation: Orientation,
    /// Layout computed in post-orientation space.
    pub layout: Layout,
    /// Source crop transformed back to pre-orientation source coordinates.
    pub source_crop: Option<Rect>,
    /// Padding to add around the final image.
    pub padding: Option<Padding>,
    /// If [`Align::Extend`] was used, crop to these dimensions after encoding.
    /// Canvas was extended with replicated edges; this records the real content size.
    pub content_size: Option<Size>,
    /// Resolved dimension effects in pipeline order.
    ///
    /// Empty when no [`Command::Effect`] commands were used.
    /// The execution engine reads these to insert materialization
    /// barriers and spatial transforms.
    /// Resolved dimension effects in pipeline order.
    ///
    /// Empty when no [`Command::Effect`] commands were used.
    /// The execution engine reads these to insert materialization
    /// barriers and spatial transforms.
    pub effects: Vec<ResolvedEffect>,
}

/// Explicit padding specification.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Padding {
    /// Top padding in pixels.
    pub top: u32,
    /// Right padding in pixels.
    pub right: u32,
    /// Bottom padding in pixels.
    pub bottom: u32,
    /// Left padding in pixels.
    pub left: u32,
    /// Padding color.
    pub color: CanvasColor,
}

impl Padding {
    /// Create padding with per-side values (CSS order: top, right, bottom, left).
    pub const fn new(top: u32, right: u32, bottom: u32, left: u32, color: CanvasColor) -> Self {
        Self {
            top,
            right,
            bottom,
            left,
            color,
        }
    }

    /// Create uniform padding on all sides.
    pub const fn uniform(amount: u32, color: CanvasColor) -> Self {
        Self::new(amount, amount, amount, amount, color)
    }
}

/// What the layout engine wants the decoder to do.
///
/// The decoder should apply the requested crop and orientation if possible,
/// then produce output at or near `target_size`. The resize engine handles
/// all quality-sensitive downscaling — decoders should decode at full
/// resolution (or the nearest size their format supports).
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DecoderRequest {
    /// Crop region in pre-orientation source coordinates.
    pub crop: Option<Rect>,
    /// Target dimensions for the resize step.
    ///
    /// This is the size the layout engine will resize to. The decoder
    /// should produce output at or above this size; the resize engine
    /// handles the final downscale at high quality.
    pub target_size: Size,
    /// Orientation the engine would like the decoder to handle.
    pub orientation: Orientation,
}

impl DecoderRequest {
    /// Create a new decoder request.
    pub fn new(target_size: Size, orientation: Orientation) -> Self {
        Self {
            crop: None,
            target_size,
            orientation,
        }
    }

    /// Add a crop region.
    pub fn with_crop(mut self, crop: Rect) -> Self {
        self.crop = Some(crop);
        self
    }
}

/// What the decoder actually did.
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct DecoderOffer {
    /// Dimensions of the decoded output.
    pub dimensions: Size,
    /// Crop the decoder applied (in source coordinates).
    pub crop_applied: Option<Rect>,
    /// Orientation the decoder applied.
    pub orientation_applied: Orientation,
}

impl DecoderOffer {
    /// Default offer: decoder did nothing special, just decoded at full size.
    pub fn full_decode(w: u32, h: u32) -> Self {
        Self {
            dimensions: Size::new(w, h),
            crop_applied: None,
            orientation_applied: Orientation::Identity,
        }
    }

    /// Set the orientation the decoder applied.
    pub fn with_orientation_applied(mut self, orientation: Orientation) -> Self {
        self.orientation_applied = orientation;
        self
    }

    /// Set the crop the decoder applied.
    pub fn with_crop_applied(mut self, crop: Rect) -> Self {
        self.crop_applied = Some(crop);
        self
    }
}

/// Final layout plan after decoder negotiation.
#[non_exhaustive]
#[derive(Clone, Debug)]
pub struct LayoutPlan {
    /// What was requested of the decoder.
    pub decoder_request: DecoderRequest,
    /// Trim rect to apply to decoder output (for block-aligned overshoot).
    pub trim: Option<Rect>,
    /// Dimensions to resize to.
    pub resize_to: Size,
    /// Orientation remaining after decoder's contribution.
    pub remaining_orientation: Orientation,
    /// Final canvas dimensions (may be extended for alignment).
    pub canvas: Size,
    /// Placement offset on canvas (negative = content extends past top-left edge).
    pub placement: (i32, i32),
    /// Canvas background color.
    pub canvas_color: CanvasColor,
    /// True when no resize is needed (enables lossless path).
    pub resize_is_identity: bool,
    /// If [`Align::Extend`] was used, crop to these dimensions after encoding.
    /// Renderer should replicate edge pixels into the extension area.
    pub content_size: Option<Size>,
    /// Resolved dimension effects (non-cardinal rotations, warps, content-adaptive trims).
    ///
    /// Copied from [`IdealLayout::effects`] during [`IdealLayout::finalize`].
    /// Empty for the common case of cardinal rotations and axis-aligned transforms —
    /// those are absorbed into `remaining_orientation`, `trim`, and `placement`.
    ///
    /// Effects with `before_resize = true` run on the source buffer before the resize;
    /// effects with `before_resize = false` run on the resize output before canvas placement.
    /// The execution engine must materialize upstream before each effect that cannot stream.
    pub effects: Vec<ResolvedEffect>,
    /// The command pipeline this plan came from, kept only when it holds an
    /// analysis barrier ([`Pipeline::has_analysis_barrier`]). After the
    /// engine resolves the barrier on pixels it calls
    /// [`Pipeline::resolve_effect`] on a clone and re-plans, so the
    /// constraint sees the real post-effect dimensions instead of the
    /// placeholder the first plan carried. `None` for every fixed plan.
    /// Ignored by `PartialEq` / `Hash`.
    pub replan: Option<Pipeline>,
}

// `ResolvedEffect` contains `Box<dyn DimensionEffect>` which can't derive
// PartialEq/Eq/Hash. We implement those manually on LayoutPlan by ignoring
// `effects` — plans that differ only in attached effects compare equal. This
// matches existing test expectations (tests don't exercise non-cardinal effects
// for equality) while still allowing the field to carry data for execution.
impl PartialEq for LayoutPlan {
    fn eq(&self, other: &Self) -> bool {
        self.decoder_request == other.decoder_request
            && self.trim == other.trim
            && self.resize_to == other.resize_to
            && self.remaining_orientation == other.remaining_orientation
            && self.canvas == other.canvas
            && self.placement == other.placement
            && self.canvas_color == other.canvas_color
            && self.resize_is_identity == other.resize_is_identity
            && self.content_size == other.content_size
        // `effects` intentionally excluded (see comment above).
    }
}
impl Eq for LayoutPlan {}
impl core::hash::Hash for LayoutPlan {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        self.decoder_request.hash(state);
        self.trim.hash(state);
        self.resize_to.hash(state);
        self.remaining_orientation.hash(state);
        self.canvas.hash(state);
        self.placement.hash(state);
        self.canvas_color.hash(state);
        self.resize_is_identity.hash(state);
        self.content_size.hash(state);
        // `effects` intentionally excluded.
    }
}

impl LayoutPlan {
    /// Create a no-op identity plan (no resize, no trim, no orientation).
    pub fn identity(size: Size) -> Self {
        Self {
            decoder_request: DecoderRequest {
                crop: None,
                target_size: size,
                orientation: Orientation::Identity,
            },
            trim: None,
            resize_to: size,
            remaining_orientation: Orientation::Identity,
            canvas: size,
            placement: (0, 0),
            canvas_color: CanvasColor::Transparent,
            resize_is_identity: true,
            content_size: None,
            effects: Vec::new(),
            replan: None,
        }
    }

    /// Set the decoder request.
    pub fn with_decoder_request(mut self, request: DecoderRequest) -> Self {
        self.decoder_request = request;
        self
    }

    /// Set a trim rect to apply to decoder output.
    pub fn with_trim(mut self, trim: Rect) -> Self {
        self.trim = Some(trim);
        self
    }

    /// Set the resize target dimensions.
    pub fn with_resize_to(mut self, size: Size) -> Self {
        self.resize_to = size;
        self.resize_is_identity = false;
        self
    }

    /// Set the remaining orientation after decoder contribution.
    pub fn with_remaining_orientation(mut self, orientation: Orientation) -> Self {
        self.remaining_orientation = orientation;
        self
    }

    /// Set the canvas dimensions.
    pub fn with_canvas(mut self, size: Size) -> Self {
        self.canvas = size;
        self
    }

    /// Set the placement offset on canvas.
    pub fn with_placement(mut self, x: i32, y: i32) -> Self {
        self.placement = (x, y);
        self
    }

    /// Set the canvas background color.
    pub fn with_canvas_color(mut self, color: CanvasColor) -> Self {
        self.canvas_color = color;
        self
    }

    /// Set the content size (for extend alignment).
    pub fn with_content_size(mut self, size: Size) -> Self {
        self.content_size = Some(size);
        self
    }
}

/// How to align output dimensions to codec-required multiples.
///
/// All variants take `(x_align, y_align)` for per-axis alignment.
/// Use [`Subsampling::mcu_align()`] for JPEG MCU-aligned extend.
///
/// ```text
///     Source: 801x601, align to mod-16
///
///     Crop:     800x592  --  round down, lose edge pixels
///     Extend:   816x608  --  round up, replicate edges, content_size=(801,601)
///     Distort:  800x608  --  round to nearest, slight stretch
/// ```
#[non_exhaustive]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Align {
    /// Round canvas down to nearest multiple per axis. Loses up to `n-1`
    /// edge pixels per axis. Simple, lossy.
    Crop(u32, u32),
    /// Extend canvas up to nearest multiple per axis. **Resets placement
    /// to `(0, 0)`** — renderer replicates edge pixels into the extension
    /// area at the bottom-right. Original content dimensions stored in
    /// [`IdealLayout::content_size`] / [`LayoutPlan::content_size`].
    /// No content loss. This is how JPEG MCU padding works.
    Extend(u32, u32),
    /// Round `resize_to` to nearest multiple per axis, stretching content
    /// slightly to fit. Minimal distortion, no pixel loss, no padding.
    /// Canvas follows `resize_to` in non-pad modes; in pad modes the image
    /// is recentered within the existing canvas.
    Distort(u32, u32),
}

impl Align {
    /// Uniform crop alignment (same for both axes).
    pub const fn uniform_crop(n: u32) -> Self {
        Self::Crop(n, n)
    }

    /// Uniform extend alignment (same for both axes).
    pub const fn uniform_extend(n: u32) -> Self {
        Self::Extend(n, n)
    }

    /// Uniform distort alignment (same for both axes).
    pub const fn uniform_distort(n: u32) -> Self {
        Self::Distort(n, n)
    }
}

/// Chroma subsampling scheme.
///
/// Describes the relationship between luma and chroma plane dimensions.
/// Use [`Subsampling::mcu_align()`] to get the [`Align`] needed for JPEG encoding.
#[non_exhaustive]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum Subsampling {
    /// 4:4:4 — no subsampling. Chroma same size as luma. MCU = 8×8.
    S444,
    /// 4:2:2 — chroma half width, full height. MCU = 16×8.
    S422,
    /// 4:2:0 — chroma half width and height. MCU = 16×16.
    S420,
}

impl Subsampling {
    /// Horizontal and vertical subsampling factors.
    ///
    /// Returns `(h, v)` where chroma dimensions = luma dimensions / factor.
    pub const fn factors(self) -> (u32, u32) {
        match self {
            Self::S444 => (1, 1),
            Self::S422 => (2, 1),
            Self::S420 => (2, 2),
        }
    }

    /// MCU dimensions in luma pixels for this subsampling scheme.
    pub const fn mcu_size(self) -> Size {
        let (h, v) = self.factors();
        Size::new(8 * h, 8 * v)
    }

    /// [`Align::Extend`] for JPEG MCU alignment with this subsampling.
    ///
    /// Use with [`OutputLimits::align`] to extend the canvas to
    /// MCU boundaries with edge replication.
    pub const fn mcu_align(self) -> Align {
        let mcu = self.mcu_size();
        Align::Extend(mcu.width, mcu.height)
    }
}

/// Geometry for a single image plane (luma or chroma).
///
/// All dimensions in pixels. Block size is always 8×8 (DCT block).
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct PlaneLayout {
    /// Content dimensions in pixels.
    pub content: Size,
    /// Allocated/encoded dimensions (extended to block boundary).
    pub extended: Size,
    /// Number of 8×8 blocks per row.
    pub blocks_w: u32,
    /// Number of 8×8 blocks per column.
    pub blocks_h: u32,
}

/// Codec-ready geometry for a YCbCr image.
///
/// Computed from canvas dimensions + subsampling scheme. Provides everything
/// a JPEG or video encoder needs for direct streaming without buffering:
/// per-plane dimensions, block/MCU grid, and row group size.
///
/// # Example
///
/// ```
/// use zenlayout::{Pipeline, Subsampling, CodecLayout, OutputLimits, Size};
///
/// let (ideal, _) = Pipeline::new(4000, 3000)
///     .fit(800, 600)
///     .output_limits(OutputLimits::default().with_align(Subsampling::S420.mcu_align()))
///     .plan()
///     .unwrap();
///
/// let codec = CodecLayout::new(ideal.layout.canvas, Subsampling::S420);
/// assert_eq!(codec.mcu_size, Size::new(16, 16));
/// assert_eq!(codec.luma.extended, ideal.layout.canvas);
/// assert_eq!(codec.chroma.extended, Size::new(400, 304));
/// // Feed resize output in chunks of codec.luma_rows_per_mcu rows
/// assert_eq!(codec.luma_rows_per_mcu, 16);
/// ```
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct CodecLayout {
    /// Luma (Y) plane layout.
    pub luma: PlaneLayout,
    /// Chroma (Cb, Cr) plane layout — both chroma planes share this geometry.
    pub chroma: PlaneLayout,
    /// Subsampling scheme.
    pub subsampling: Subsampling,
    /// MCU dimensions in luma pixels.
    pub mcu_size: Size,
    /// MCUs per row.
    pub mcu_cols: u32,
    /// MCU rows.
    pub mcu_rows: u32,
    /// Luma rows per MCU row — feed this many rows at a time from the
    /// resize engine to the encoder to avoid intermediate buffering.
    pub luma_rows_per_mcu: u32,
}

impl CodecLayout {
    /// Compute codec geometry from canvas dimensions and subsampling.
    ///
    /// Canvas should already be aligned (use [`Subsampling::mcu_align()`] with
    /// [`OutputLimits`]). If not aligned, dimensions are rounded up
    /// internally.
    pub fn new(canvas: Size, subsampling: Subsampling) -> Self {
        let (w, h) = (canvas.width, canvas.height);
        let (h_factor, v_factor) = subsampling.factors();
        let mcu = subsampling.mcu_size();

        // Extend to MCU boundary (should already be aligned if using mcu_align).
        // Saturate the round-up multiplication: w.div_ceil(16) * 16 wraps to
        // 0 when w > u32::MAX - 15. Cap the extended dim at the largest
        // multiple of mcu.{width,height} that still fits in u32 so callers
        // get a well-defined (clamped) layout rather than a division-by-zero
        // panic downstream.
        let ext_w = w
            .div_ceil(mcu.width)
            .checked_mul(mcu.width)
            .unwrap_or_else(|| u32::MAX - (u32::MAX % mcu.width));
        let ext_h = h
            .div_ceil(mcu.height)
            .checked_mul(mcu.height)
            .unwrap_or_else(|| u32::MAX - (u32::MAX % mcu.height));

        let mcu_cols = ext_w / mcu.width;
        let mcu_rows = ext_h / mcu.height;

        let luma = PlaneLayout {
            content: Size::new(w, h),
            extended: Size::new(ext_w, ext_h),
            blocks_w: ext_w / 8,
            blocks_h: ext_h / 8,
        };

        let chroma_content_w = w.div_ceil(h_factor);
        let chroma_content_h = h.div_ceil(v_factor);
        let chroma_ext_w = ext_w / h_factor;
        let chroma_ext_h = ext_h / v_factor;

        let chroma = PlaneLayout {
            content: Size::new(chroma_content_w, chroma_content_h),
            extended: Size::new(chroma_ext_w, chroma_ext_h),
            blocks_w: chroma_ext_w / 8,
            blocks_h: chroma_ext_h / 8,
        };

        Self {
            luma,
            chroma,
            subsampling,
            mcu_size: mcu,
            mcu_cols,
            mcu_rows,
            luma_rows_per_mcu: mcu.height,
        }
    }
}

impl Default for CodecLayout {
    fn default() -> Self {
        Self::new(Size::default(), Subsampling::S444)
    }
}

/// Post-computation safety limits applied after all layout computation.
///
/// All limits target the **canvas** (the encoded output dimensions):
/// - `max`: prevents absurdly large outputs (security). Proportional downscale.
/// - `min`: prevents degenerate tiny outputs. Proportional upscale.
/// - `align`: snaps canvas to codec-required multiples.
///
/// If `max` and `min` conflict, `max` wins (security trumps aesthetics).
///
/// Applied to the [`Layout`] after constraint + padding computation, before
/// source crop is transformed back to source coordinates.
///
/// ```text
///     Layout from constraint
///           │
///           ▼
///     ┌─── max ───┐   Scale down proportionally if canvas > max
///     │            │
///     ▼            │
///     ┌─── min ───┐   Scale up proportionally if canvas < min
///     │            │   (re-applies max if min overshot -- max wins)
///     ▼            │
///     ┌── align ──┐   Snap to codec multiples (Crop/Extend/Distort)
///     │            │   NOTE: may slightly exceed max or drop below min
///     ▼
///     Final Layout
/// ```
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct OutputLimits {
    /// Maximum canvas dimensions. If exceeded, everything scales down proportionally.
    pub max: Option<Size>,
    /// Minimum canvas dimensions. If below, everything scales up proportionally.
    pub min: Option<Size>,
    /// Snap canvas to multiples. See [`Align`] for round-down vs extend modes.
    pub align: Option<Align>,
}

impl OutputLimits {
    /// Set maximum canvas dimensions.
    pub fn with_max(mut self, max: Size) -> Self {
        self.max = Some(max);
        self
    }

    /// Set minimum canvas dimensions.
    pub fn with_min(mut self, min: Size) -> Self {
        self.min = Some(min);
        self
    }

    /// Set alignment constraint.
    pub fn with_align(mut self, align: Align) -> Self {
        self.align = Some(align);
        self
    }

    /// Apply limits to a computed layout.
    ///
    /// Returns the modified layout and an optional content_size. If [`Align::Extend`]
    /// was used, `content_size` contains the original content dimensions — the
    /// renderer should replicate edge pixels into the extension area, and the
    /// encoder should record these as the real image dimensions.
    ///
    /// Order: max (cap canvas) → min (floor canvas) → align (snap canvas).
    /// Max wins if min conflicts.
    pub fn apply(&self, layout: Layout) -> (Layout, Option<Size>) {
        let mut layout = layout;

        // 1. Max: if canvas exceeds max, scale everything down proportionally.
        if let Some(max_sz) = self.max {
            let (max_w, max_h) = (max_sz.width, max_sz.height);
            if max_w > 0
                && max_h > 0
                && (layout.canvas.width > max_w || layout.canvas.height > max_h)
            {
                let scale = f64::min(
                    max_w as f64 / layout.canvas.width as f64,
                    max_h as f64 / layout.canvas.height as f64,
                );
                Self::scale_layout(&mut layout, scale);
            }
        }

        // 2. Min: if canvas is below min, scale everything up proportionally.
        if let Some(min_sz) = self.min {
            let (min_w, min_h) = (min_sz.width, min_sz.height);
            if min_w > 0
                && min_h > 0
                && (layout.canvas.width < min_w || layout.canvas.height < min_h)
            {
                let scale = f64::max(
                    min_w as f64 / layout.canvas.width as f64,
                    min_h as f64 / layout.canvas.height as f64,
                );
                Self::scale_layout(&mut layout, scale);

                // Re-apply max if min pushed us past it (max wins).
                if let Some(max_sz) = self.max {
                    let (max_w, max_h) = (max_sz.width, max_sz.height);
                    if max_w > 0
                        && max_h > 0
                        && (layout.canvas.width > max_w || layout.canvas.height > max_h)
                    {
                        let clamp = f64::min(
                            max_w as f64 / layout.canvas.width as f64,
                            max_h as f64 / layout.canvas.height as f64,
                        );
                        Self::scale_layout(&mut layout, clamp);
                    }
                }
            }
        }

        // 3. Align dimensions (per-axis).
        let content_size = match self.align {
            Some(Align::Crop(nx, ny)) if nx > 1 || ny > 1 => {
                let cw = if nx > 1 {
                    (layout.canvas.width / nx).max(1) * nx
                } else {
                    layout.canvas.width
                };
                let ch = if ny > 1 {
                    (layout.canvas.height / ny).max(1) * ny
                } else {
                    layout.canvas.height
                };
                layout.canvas = Size::new(cw, ch);

                // resize_to can't exceed canvas.
                layout.resize_to = Size::new(
                    layout.resize_to.width.min(cw),
                    layout.resize_to.height.min(ch),
                );

                // Clamp placement so image fits within canvas.
                layout.placement = (
                    layout
                        .placement
                        .0
                        .min((cw.saturating_sub(layout.resize_to.width)) as i32),
                    layout
                        .placement
                        .1
                        .min((ch.saturating_sub(layout.resize_to.height)) as i32),
                );
                None
            }
            Some(Align::Extend(nx, ny)) if nx > 1 || ny > 1 => {
                let (ow, oh) = (layout.canvas.width, layout.canvas.height);
                let cw = if nx > 1 { ow.div_ceil(nx) * nx } else { ow };
                let ch = if ny > 1 { oh.div_ceil(ny) * ny } else { oh };

                if cw != ow || ch != oh {
                    layout.placement = (0i32, 0i32);
                    layout.canvas = Size::new(cw, ch);
                    Some(Size::new(ow, oh))
                } else {
                    None // already aligned
                }
            }
            Some(Align::Distort(nx, ny)) if nx > 1 || ny > 1 => {
                let old_resize = layout.resize_to;
                let rw = if nx > 1 {
                    round_to_nearest(old_resize.width, nx)
                } else {
                    old_resize.width
                };
                let rh = if ny > 1 {
                    round_to_nearest(old_resize.height, ny)
                } else {
                    old_resize.height
                };
                layout.resize_to = Size::new(rw, rh);

                // Non-pad (canvas == old resize): canvas follows resize_to.
                // Pad (canvas > old resize): keep canvas, recenter image.
                if layout.canvas.width == old_resize.width {
                    layout.canvas.width = rw;
                    layout.placement.0 = 0;
                } else {
                    layout.placement.0 = (layout.canvas.width.saturating_sub(rw) / 2) as i32;
                }
                if layout.canvas.height == old_resize.height {
                    layout.canvas.height = rh;
                    layout.placement.1 = 0;
                } else {
                    layout.placement.1 = (layout.canvas.height.saturating_sub(rh) / 2) as i32;
                }
                None
            }
            _ => None,
        };

        (layout, content_size)
    }

    /// Scale all layout dimensions by a factor.
    fn scale_layout(layout: &mut Layout, scale: f64) {
        layout.resize_to = Size::new(
            (layout.resize_to.width as f64 * scale).round().max(1.0) as u32,
            (layout.resize_to.height as f64 * scale).round().max(1.0) as u32,
        );
        layout.canvas = Size::new(
            (layout.canvas.width as f64 * scale).round().max(1.0) as u32,
            (layout.canvas.height as f64 * scale).round().max(1.0) as u32,
        );
        layout.placement = (
            (layout.placement.0 as f64 * scale).round() as i32,
            (layout.placement.1 as f64 * scale).round() as i32,
        );
    }
}

mod compute;
#[cfg(test)]
pub(crate) use compute::finalize;
use compute::round_to_nearest;
pub use compute::{Pipeline, compute_layout, compute_layout_sequential};

#[cfg(test)]
mod tests_a;
#[cfg(test)]
mod tests_b;
#[cfg(test)]
mod tests_c;
