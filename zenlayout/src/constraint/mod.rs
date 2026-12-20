//! Layout constraint computation for resize operations.
//!
//! Computes dimensions, crop regions, and padding from a constraint mode,
//! source dimensions, and target dimensions. Pure geometry — no pixel
//! operations, no allocations, `no_std` compatible.
//!
//! # Example
//!
//! ```
//! use zenlayout::{Constraint, ConstraintMode, Size};
//!
//! let layout = Constraint::new(ConstraintMode::FitCrop, 400, 300)
//!     .compute(1000, 500)
//!     .unwrap();
//!
//! // Source cropped to 4:3 aspect ratio, then resized to 400×300
//! assert_eq!(layout.resize_to, Size::new(400, 300));
//! assert!(layout.source_crop.is_some());
//! ```

#[allow(unused_imports)]
use crate::float_math::Float;
use whereat::{At, at};

/// How to fit a source image into target dimensions.
///
/// ```text
///     Source 4:3, Target 1:1 (square):
///
///     Fit           Within         FitCrop       FitPad
///     ┌───┐         ┌───┐          ┌───┐         ┌─────┐
///     │   │         │   │          │ █ │         │     │
///     │   │         │   │          │ █ │         │ ███ │
///     │   │         │   │(smaller) │ █ │         │     │
///     └───┘         └───┘          └───┘         └─────┘
///     exact size    ≤ source       fills+crops    fits+pads
/// ```
#[non_exhaustive]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Hash)]
pub enum ConstraintMode {
    /// Scale to exact target dimensions, distorting aspect ratio.
    Distort,

    /// Scale to fit within target, preserving aspect ratio.
    /// **Will upscale** small images — use [`Within`](Self::Within) to prevent this.
    /// Output may be smaller than target on one axis.
    Fit,

    /// Like [`Fit`](Self::Fit), but **never upscales**.
    /// Images already smaller than target stay their original size.
    Within,

    /// Scale to fill target, crop overflow to exact target dimensions.
    /// Preserves aspect ratio. Upscales or downscales as needed.
    FitCrop,

    /// Like [`FitCrop`](Self::FitCrop), but never upscales.
    WithinCrop,

    /// Scale to fit within target, pad to exact target dimensions.
    /// Preserves aspect ratio. Upscales or downscales as needed.
    FitPad,

    /// Like [`FitPad`](Self::FitPad), but never upscales.
    /// When the source fits within the target on both axes, the image passes
    /// through at its original size (identity — no scaling, no padding, no
    /// canvas expansion). When the source exceeds the target on either axis,
    /// it is downscaled to fit inside the target and centered on the canvas.
    WithinPad,

    /// Like [`WithinPad`](Self::WithinPad), but **always pads to target canvas**.
    ///
    /// Never upscales. Downscales to fit if the source exceeds target on either
    /// axis. The canvas is always the target dimensions, even when the image is
    /// smaller — the image is centered (or gravity-positioned) on the canvas.
    ///
    /// Compare with `WithinPad`, which returns identity (no canvas, no padding)
    /// when the source fits within the target.
    PadWithin,

    /// Crop to target aspect ratio without any scaling.
    AspectCrop,

    /// Ensure the result is at least the given dimensions. Upscale if needed,
    /// never downscale. Images already larger than target pass through unchanged.
    /// Preserves aspect ratio. If only one dimension is specified, behaves like [`Fit`].
    LargerThan,
}

/// Where to position the image when cropping or padding.
#[non_exhaustive]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub enum Gravity {
    /// Center on both axes.
    #[default]
    Center,
    /// Position by percentage. `(0.0, 0.0)` = top-left, `(1.0, 1.0)` = bottom-right.
    Percentage(f32, f32),
}

/// Canvas background color for pad modes.
///
/// `Srgb` is for user-facing colors in standard sRGB. `Linear` is for callers
/// already working in linear light (avoids unnecessary color space round-trips
/// during resize). Both carry alpha.
#[non_exhaustive]
#[derive(Copy, Clone, Debug, Default)]
pub enum CanvasColor {
    /// Transparent black `[0, 0, 0, 0]` (premultiplied-alpha convention:
    /// RGB channels are zero when alpha is zero).
    #[default]
    Transparent,
    /// sRGB color with alpha (8-bit per channel).
    Srgb { r: u8, g: u8, b: u8, a: u8 },
    /// Linear RGB color with alpha (unspecified color space).
    Linear { r: f32, g: f32, b: f32, a: f32 },
}

impl PartialEq for CanvasColor {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Self::Transparent, Self::Transparent) => true,
            (
                Self::Srgb {
                    r: r1,
                    g: g1,
                    b: b1,
                    a: a1,
                },
                Self::Srgb {
                    r: r2,
                    g: g2,
                    b: b2,
                    a: a2,
                },
            ) => r1 == r2 && g1 == g2 && b1 == b2 && a1 == a2,
            (
                Self::Linear {
                    r: r1,
                    g: g1,
                    b: b1,
                    a: a1,
                },
                Self::Linear {
                    r: r2,
                    g: g2,
                    b: b2,
                    a: a2,
                },
            ) => {
                r1.to_bits() == r2.to_bits()
                    && g1.to_bits() == g2.to_bits()
                    && b1.to_bits() == b2.to_bits()
                    && a1.to_bits() == a2.to_bits()
            }
            _ => false,
        }
    }
}

impl Eq for CanvasColor {}

impl core::hash::Hash for CanvasColor {
    fn hash<H: core::hash::Hasher>(&self, state: &mut H) {
        core::mem::discriminant(self).hash(state);
        match self {
            Self::Transparent => {}
            Self::Srgb { r, g, b, a } => {
                r.hash(state);
                g.hash(state);
                b.hash(state);
                a.hash(state);
            }
            Self::Linear { r, g, b, a } => {
                r.to_bits().hash(state);
                g.to_bits().hash(state);
                b.to_bits().hash(state);
                a.to_bits().hash(state);
            }
        }
    }
}

impl CanvasColor {
    /// White, fully opaque.
    pub const fn white() -> Self {
        Self::Srgb {
            r: 255,
            g: 255,
            b: 255,
            a: 255,
        }
    }

    /// Black, fully opaque.
    pub const fn black() -> Self {
        Self::Srgb {
            r: 0,
            g: 0,
            b: 0,
            a: 255,
        }
    }
}

/// Region of source image to use before applying the constraint.
///
/// Either absolute pixel coordinates or percentages of source dimensions.
/// The caller resolves this — for JPEG, the decoder can skip IDCT outside
/// the crop region; for raw pixels, it's sub-buffer addressing.
///
/// Pixel coordinates use **origin + size** convention: `(x, y, width, height)`.
/// This differs from [`Region`](crate::Region) which uses edge coordinates
/// `(left, top, right, bottom)`.
#[non_exhaustive]
#[derive(Copy, Clone, Debug, PartialEq)]
pub enum SourceCrop {
    /// Absolute pixel coordinates.
    Pixels(Rect),
    /// Percentage of source dimensions. All values in `0.0..=1.0`.
    ///
    /// `x=0.1, y=0.1, width=0.8, height=0.8` crops 10% from each edge.
    Percent {
        x: f32,
        y: f32,
        width: f32,
        height: f32,
    },
}

impl SourceCrop {
    /// Create a pixel-based crop region.
    pub fn pixels(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self::Pixels(Rect {
            x,
            y,
            width,
            height,
        })
    }

    /// Create a percentage-based crop region.
    ///
    /// `x` and `y` are the top-left origin (0.0–1.0), `width` and `height`
    /// are the region size as a fraction of source dimensions.
    pub fn percent(x: f32, y: f32, width: f32, height: f32) -> Self {
        Self::Percent {
            x,
            y,
            width,
            height,
        }
    }

    /// Crop equal margins from all edges.
    ///
    /// `margin` is the fraction to remove from each side (0.0–0.5).
    /// `margin_percent(0.1)` removes 10% from each edge, keeping the center 80%.
    pub fn margin_percent(margin: f32) -> Self {
        Self::Percent {
            x: margin,
            y: margin,
            width: (1.0 - 2.0 * margin).max(0.0),
            height: (1.0 - 2.0 * margin).max(0.0),
        }
    }

    /// Crop specific margins from each edge (CSS order: top, right, bottom, left).
    ///
    /// All values are fractions of source dimensions (0.0–1.0).
    pub fn margins_percent(top: f32, right: f32, bottom: f32, left: f32) -> Self {
        Self::Percent {
            x: left,
            y: top,
            width: (1.0 - left - right).max(0.0),
            height: (1.0 - top - bottom).max(0.0),
        }
    }

    /// Resolve to pixel coordinates for a given source size.
    pub fn resolve(&self, source_w: u32, source_h: u32) -> Rect {
        match *self {
            Self::Pixels(r) => r.clamp_to(source_w, source_h),
            Self::Percent {
                x,
                y,
                width,
                height,
            } => {
                let px = (source_w as f64 * x.clamp(0.0, 1.0) as f64).round() as u32;
                let py = (source_h as f64 * y.clamp(0.0, 1.0) as f64).round() as u32;
                let pw = (source_w as f64 * width.clamp(0.0, 1.0) as f64).round() as u32;
                let ph = (source_h as f64 * height.clamp(0.0, 1.0) as f64).round() as u32;
                Rect {
                    x: px,
                    y: py,
                    width: pw,
                    height: ph,
                }
                .clamp_to(source_w, source_h)
            }
        }
    }
}

/// Width × height dimensions in pixels.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Size {
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl Size {
    /// Create a new size.
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }
}

/// Axis-aligned rectangle in pixel coordinates.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Hash)]
pub struct Rect {
    /// Left edge (pixels from origin).
    pub x: u32,
    /// Top edge (pixels from origin).
    pub y: u32,
    /// Width in pixels.
    pub width: u32,
    /// Height in pixels.
    pub height: u32,
}

impl Rect {
    /// Create a new rect.
    pub const fn new(x: u32, y: u32, width: u32, height: u32) -> Self {
        Self {
            x,
            y,
            width,
            height,
        }
    }

    /// Clamp this rect to fit within `(0, 0, max_w, max_h)`.
    /// Width and height are clamped to at least 1.
    pub fn clamp_to(self, max_w: u32, max_h: u32) -> Self {
        let x = self.x.min(max_w.saturating_sub(1));
        let y = self.y.min(max_h.saturating_sub(1));
        let w = self.width.min(max_w.saturating_sub(x)).max(1);
        let h = self.height.min(max_h.saturating_sub(y)).max(1);
        Self {
            x,
            y,
            width: w,
            height: h,
        }
    }

    /// Whether this rect covers the full source (no actual crop).
    pub fn is_full(&self, source_w: u32, source_h: u32) -> bool {
        self.x == 0 && self.y == 0 && self.width == source_w && self.height == source_h
    }

    /// Strict half-open bounds check: returns `true` iff `[x, x + width) ⊆ [0, bounds.width)`
    /// and `[y, y + height) ⊆ [0, bounds.height)` without `u32` overflow.
    #[inline]
    pub const fn checked_within(self, bounds: Size) -> bool {
        match (
            self.x.checked_add(self.width),
            self.y.checked_add(self.height),
        ) {
            (Some(x_end), Some(y_end)) => x_end <= bounds.width && y_end <= bounds.height,
            _ => false,
        }
    }

    /// Strict half-open intersection of two validated rectangles, or `None` if either
    /// overflows `u32` or they do not overlap with positive area.
    pub const fn checked_intersect(self, other: Self) -> Option<Self> {
        let (Some(ax2), Some(ay2), Some(bx2), Some(by2)) = (
            self.x.checked_add(self.width),
            self.y.checked_add(self.height),
            other.x.checked_add(other.width),
            other.y.checked_add(other.height),
        ) else {
            return None;
        };
        let x1 = if self.x > other.x { self.x } else { other.x };
        let y1 = if self.y > other.y { self.y } else { other.y };
        let x2 = if ax2 < bx2 { ax2 } else { bx2 };
        let y2 = if ay2 < by2 { ay2 } else { by2 };
        if x2 <= x1 || y2 <= y1 {
            return None;
        }
        Some(Self::new(x1, y1, x2 - x1, y2 - y1))
    }

    /// Expand an in-bounds half-open rectangle by `(halo_x, halo_y)` pixels on each side,
    /// clamped cleanly to `[0, bounds.width) × [0, bounds.height)`.
    ///
    /// Returns `None` if `self` is not strictly within `bounds` (or overflows `u32`).
    pub const fn checked_expand_halo(self, bounds: Size, halo_x: u32, halo_y: u32) -> Option<Self> {
        if !self.checked_within(bounds) {
            return None;
        }
        let x1 = self.x.saturating_sub(halo_x);
        let y1 = self.y.saturating_sub(halo_y);
        let x2_raw = self.x.saturating_add(self.width).saturating_add(halo_x);
        let y2_raw = self.y.saturating_add(self.height).saturating_add(halo_y);
        let x2 = if x2_raw < bounds.width {
            x2_raw
        } else {
            bounds.width
        };
        let y2 = if y2_raw < bounds.height {
            y2_raw
        } else {
            bounds.height
        };
        Some(Self::new(x1, y1, x2 - x1, y2 - y1))
    }
}

/// Layout constraint specification.
///
/// Describes how to fit a source image into target dimensions,
/// with optional explicit cropping and canvas padding.
///
/// # Example
///
/// ```
/// use zenlayout::{Constraint, ConstraintMode, CanvasColor, Gravity, Size};
///
/// let layout = Constraint::new(ConstraintMode::FitPad, 400, 300)
///     .gravity(Gravity::Center)
///     .canvas_color(CanvasColor::white())
///     .compute(1000, 500)
///     .unwrap();
///
/// assert_eq!(layout.canvas, Size::new(400, 300));
/// assert!(layout.needs_padding());
/// ```
#[non_exhaustive]
#[derive(Clone, Debug, PartialEq)]
pub struct Constraint {
    /// How the image is fitted to the target dimensions.
    pub mode: ConstraintMode,
    /// Target width (pixels). `None` = unconstrained on this axis.
    pub width: Option<u32>,
    /// Target height (pixels). `None` = unconstrained on this axis.
    pub height: Option<u32>,
    /// Anchor point for crop and pad operations.
    pub gravity: Gravity,
    /// Background fill for padding regions.
    pub canvas_color: CanvasColor,
    /// Pre-constraint crop applied to the source image.
    pub source_crop: Option<SourceCrop>,
}

impl Constraint {
    /// Create a constraint with both target dimensions.
    pub fn new(mode: ConstraintMode, width: u32, height: u32) -> Self {
        Self {
            mode,
            width: Some(width),
            height: Some(height),
            gravity: Gravity::Center,
            canvas_color: CanvasColor::Transparent,
            source_crop: None,
        }
    }

    /// Constrain only width (height derived from source aspect ratio).
    pub fn width_only(mode: ConstraintMode, width: u32) -> Self {
        Self {
            mode,
            width: Some(width),
            height: None,
            gravity: Gravity::Center,
            canvas_color: CanvasColor::Transparent,
            source_crop: None,
        }
    }

    /// Constrain only height (width derived from source aspect ratio).
    pub fn height_only(mode: ConstraintMode, height: u32) -> Self {
        Self {
            mode,
            width: None,
            height: Some(height),
            gravity: Gravity::Center,
            canvas_color: CanvasColor::Transparent,
            source_crop: None,
        }
    }

    /// Set gravity for crop/pad positioning.
    pub fn gravity(mut self, gravity: Gravity) -> Self {
        self.gravity = gravity;
        self
    }

    /// Set canvas background color (for pad modes).
    pub fn canvas_color(mut self, color: CanvasColor) -> Self {
        self.canvas_color = color;
        self
    }

    /// Set explicit source crop (pixel or percentage).
    ///
    /// Applied before the constraint mode. When used inside a
    /// [`Pipeline`](crate::Pipeline), this crop composes with (nests inside)
    /// any pipeline-level crop or region — it does not replace it.
    ///
    /// For JPEG decode pipelines, the caller can pass the resolved crop
    /// to the decoder to skip IDCT outside the region.
    pub fn source_crop(mut self, crop: SourceCrop) -> Self {
        self.source_crop = Some(crop);
        self
    }

    /// Check all float parameters for NaN/Inf.
    #[track_caller]
    fn validate_floats(&self) -> Result<(), At<LayoutError>> {
        if let Gravity::Percentage(x, y) = self.gravity
            && (!x.is_finite() || !y.is_finite())
        {
            return Err(at!(LayoutError::NonFiniteFloat));
        }
        if let CanvasColor::Linear { r, g, b, a } = self.canvas_color
            && (!r.is_finite() || !g.is_finite() || !b.is_finite() || !a.is_finite())
        {
            return Err(at!(LayoutError::NonFiniteFloat));
        }
        if let Some(SourceCrop::Percent {
            x,
            y,
            width,
            height,
        }) = self.source_crop
            && (!x.is_finite() || !y.is_finite() || !width.is_finite() || !height.is_finite())
        {
            return Err(at!(LayoutError::NonFiniteFloat));
        }
        Ok(())
    }

    /// Compute the layout for a source image of the given dimensions.
    #[track_caller]
    pub fn compute(&self, source_w: u32, source_h: u32) -> Result<Layout, At<LayoutError>> {
        if source_w == 0 || source_h == 0 {
            return Err(at!(LayoutError::ZeroSourceDimension));
        }

        // Validate float parameters.
        self.validate_floats()?;

        // Step 1: Apply explicit source crop.
        let (user_crop, sw, sh) = match &self.source_crop {
            Some(crop) => {
                let r = crop.resolve(source_w, source_h);
                (Some(r), r.width, r.height)
            }
            None => (None, source_w, source_h),
        };

        // Step 2: Resolve target dimensions (fill in missing axis from aspect ratio).
        let (tw, th) = self.resolve_target(sw, sh)?;

        // Step 2b: Single-axis shortcut.
        // When only one dimension is specified, the derived dimension already
        // preserves aspect ratio. Calling fit_inside or crop_to_aspect with
        // the rounded derived dimension can cause cascading rounding errors
        // (the wrong axis constrains). All modes degenerate: no crop/pad
        // is needed because source and target aspect ratios match (within
        // rounding).
        use ConstraintMode::*;
        let single_axis = self.width.is_none() || self.height.is_none();
        if single_axis {
            let no_upscale = matches!(self.mode, Within | WithinCrop | WithinPad | PadWithin);
            let (rw, rh) = if self.mode == AspectCrop {
                // AspectCrop = crop only, no scaling. Single-axis means
                // source and target aspect ratios match → no crop → use source.
                (sw, sh)
            } else if no_upscale && sw <= tw && sh <= th {
                (sw, sh)
            } else {
                (tw, th)
            };
            let (canvas, placement) = match self.mode {
                // WithinPad is identity when the source fits (documented:
                // "no scaling, no padding, no canvas expansion") — only
                // FitPad (always scales to target) and PadWithin (always
                // pads) force the target canvas in the single-axis case.
                // Matches imageflow Pad+DownscaleOnly, which skips the whole
                // step (padding included) unless the source is larger.
                WithinPad if sw <= tw && sh <= th => ((rw, rh), (0, 0)),
                FitPad | WithinPad | PadWithin => {
                    let (px, py) = gravity_offset(tw, th, rw, rh, &self.gravity);
                    ((tw, th), (px, py))
                }
                _ => ((rw, rh), (0, 0)),
            };
            return Ok(Layout {
                source: Size::new(source_w, source_h),
                source_crop: user_crop,
                resize_to: Size::new(rw, rh),
                canvas: Size::new(canvas.0, canvas.1),
                placement,
                canvas_color: self.canvas_color,
            }
            .normalize());
        }

        // Step 3: Compute layout based on mode.
        let layout = match self.mode {
            Distort => Layout {
                source: Size::new(source_w, source_h),
                source_crop: user_crop,
                resize_to: Size::new(tw, th),
                canvas: Size::new(tw, th),
                placement: (0, 0),
                canvas_color: self.canvas_color,
            },

            Fit => {
                let (rw, rh) = fit_inside(sw, sh, tw, th);
                Layout {
                    source: Size::new(source_w, source_h),
                    source_crop: user_crop,
                    resize_to: Size::new(rw, rh),
                    canvas: Size::new(rw, rh),
                    placement: (0, 0),
                    canvas_color: self.canvas_color,
                }
            }

            Within => {
                let (rw, rh) = if sw <= tw && sh <= th {
                    (sw, sh)
                } else {
                    fit_inside(sw, sh, tw, th)
                };
                Layout {
                    source: Size::new(source_w, source_h),
                    source_crop: user_crop,
                    resize_to: Size::new(rw, rh),
                    canvas: Size::new(rw, rh),
                    placement: (0, 0),
                    canvas_color: self.canvas_color,
                }
            }

            FitCrop => {
                let aspect_crop = crop_to_aspect(sw, sh, tw, th, &self.gravity);
                let combined = combine_crops(user_crop, aspect_crop);
                Layout {
                    source: Size::new(source_w, source_h),
                    source_crop: Some(combined),
                    resize_to: Size::new(tw, th),
                    canvas: Size::new(tw, th),
                    placement: (0, 0),
                    canvas_color: self.canvas_color,
                }
            }

            WithinCrop => {
                // Matches imageflow's Crop+DownscaleOnly:
                // Seq 1: skip_if(Either(Less)) → scale_to_outer, crop
                // Seq 2: skip_unless(Larger1DSmaller1D) → crop_to_intersection
                if sw <= tw && sh <= th {
                    // Source fits within target — no action (identity).
                    Layout {
                        source: Size::new(source_w, source_h),
                        source_crop: user_crop,
                        resize_to: Size::new(sw, sh),
                        canvas: Size::new(sw, sh),
                        placement: (0, 0),
                        canvas_color: self.canvas_color,
                    }
                } else if sw >= tw && sh >= th {
                    // Source exceeds target on both dims — crop to aspect + downscale.
                    let aspect_crop = crop_to_aspect(sw, sh, tw, th, &self.gravity);
                    let combined = combine_crops(user_crop, aspect_crop);
                    Layout {
                        source: Size::new(source_w, source_h),
                        source_crop: Some(combined),
                        resize_to: Size::new(tw, th),
                        canvas: Size::new(tw, th),
                        placement: (0, 0),
                        canvas_color: self.canvas_color,
                    }
                } else {
                    // Mixed: one dim larger, one smaller → crop to intersection.
                    let rw = sw.min(tw);
                    let rh = sh.min(th);
                    let crop = if rw < sw || rh < sh {
                        let x = if rw < sw {
                            gravity_offset_1d(sw - rw, &self.gravity, true)
                        } else {
                            0
                        };
                        let y = if rh < sh {
                            gravity_offset_1d(sh - rh, &self.gravity, false)
                        } else {
                            0
                        };
                        let r = Rect::new(x, y, rw, rh);
                        Some(combine_crops(user_crop, r))
                    } else {
                        user_crop
                    };
                    Layout {
                        source: Size::new(source_w, source_h),
                        source_crop: crop,
                        resize_to: Size::new(rw, rh),
                        canvas: Size::new(rw, rh),
                        placement: (0, 0),
                        canvas_color: self.canvas_color,
                    }
                }
            }

            FitPad => {
                let (rw, rh) = fit_inside(sw, sh, tw, th);
                let (px, py) = gravity_offset(tw, th, rw, rh, &self.gravity);
                Layout {
                    source: Size::new(source_w, source_h),
                    source_crop: user_crop,
                    resize_to: Size::new(rw, rh),
                    canvas: Size::new(tw, th),
                    placement: (px, py),
                    canvas_color: self.canvas_color,
                }
            }

            WithinPad => {
                // Matches imageflow's Pad+DownscaleOnly:
                // skip_unless(Either(Greater)) → scale_to_inner, pad
                // When source fits within target on both dims, skip everything
                // (no resize, no pad — identity).
                if sw <= tw && sh <= th {
                    Layout {
                        source: Size::new(source_w, source_h),
                        source_crop: user_crop,
                        resize_to: Size::new(sw, sh),
                        canvas: Size::new(sw, sh),
                        placement: (0, 0),
                        canvas_color: self.canvas_color,
                    }
                } else {
                    let (rw, rh) = fit_inside(sw, sh, tw, th);
                    let (px, py) = gravity_offset(tw, th, rw, rh, &self.gravity);
                    Layout {
                        source: Size::new(source_w, source_h),
                        source_crop: user_crop,
                        resize_to: Size::new(rw, rh),
                        canvas: Size::new(tw, th),
                        placement: (px, py),
                        canvas_color: self.canvas_color,
                    }
                }
            }

            PadWithin => {
                // Like WithinPad, but always pads to target canvas.
                // Used by UpscaleCanvas scale mode.
                let (rw, rh) = if sw <= tw && sh <= th {
                    (sw, sh) // No upscale
                } else {
                    fit_inside(sw, sh, tw, th) // Downscale to fit
                };
                let (px, py) = gravity_offset(tw, th, rw, rh, &self.gravity);
                Layout {
                    source: Size::new(source_w, source_h),
                    source_crop: user_crop,
                    resize_to: Size::new(rw, rh),
                    canvas: Size::new(tw, th),
                    placement: (px, py),
                    canvas_color: self.canvas_color,
                }
            }

            AspectCrop => {
                let aspect_crop = crop_to_aspect(sw, sh, tw, th, &self.gravity);
                let combined = combine_crops(user_crop, aspect_crop);
                Layout {
                    source: Size::new(source_w, source_h),
                    source_crop: Some(combined),
                    resize_to: Size::new(combined.width, combined.height),
                    canvas: Size::new(combined.width, combined.height),
                    placement: (0, 0),
                    canvas_color: self.canvas_color,
                }
            }

            LargerThan => {
                // Upscale if source is smaller than target on both axes.
                // If source already meets or exceeds target on either axis,
                // pass through unchanged.
                if sw < tw && sh < th {
                    let (rw, rh) = fit_inside(sw, sh, tw, th);
                    Layout {
                        source: Size::new(source_w, source_h),
                        source_crop: user_crop,
                        resize_to: Size::new(rw, rh),
                        canvas: Size::new(rw, rh),
                        placement: (0, 0),
                        canvas_color: self.canvas_color,
                    }
                } else {
                    Layout {
                        source: Size::new(source_w, source_h),
                        source_crop: user_crop,
                        resize_to: Size::new(sw, sh),
                        canvas: Size::new(sw, sh),
                        placement: (0, 0),
                        canvas_color: self.canvas_color,
                    }
                }
            }
        };

        // Normalize: if source_crop covers the full source, set to None.
        Ok(layout.normalize())
    }

    /// Resolve target dimensions, filling in the missing axis from source aspect ratio.
    ///
    /// When only one dimension is specified, crop/pad modes become equivalent
    /// to fit — the derived dimension matches the source aspect ratio exactly.
    #[track_caller]
    fn resolve_target(&self, sw: u32, sh: u32) -> Result<(u32, u32), At<LayoutError>> {
        match (self.width, self.height) {
            (Some(w), Some(h)) if w == 0 || h == 0 => Err(at!(LayoutError::ZeroTargetDimension)),
            (Some(w), Some(h)) => Ok((w, h)),
            (Some(0), None) => Err(at!(LayoutError::ZeroTargetDimension)),
            (Some(w), None) => {
                // Exact u128 half-away-from-zero rounding: floor((sh * w / sw) + 0.5)
                // avoids f64 mantissa loss near u32::MAX.
                let num = 2u128 * u128::from(sh) * u128::from(w) + u128::from(sw);
                let den = 2u128 * u128::from(sw);
                let rounded = (num / den).max(1);
                let h = u32::try_from(rounded).map_err(|_| at!(LayoutError::DimensionOverflow))?;
                Ok((w, h))
            }
            (None, Some(0)) => Err(at!(LayoutError::ZeroTargetDimension)),
            (None, Some(h)) => {
                let num = 2u128 * u128::from(sw) * u128::from(h) + u128::from(sh);
                let den = 2u128 * u128::from(sh);
                let rounded = (num / den).max(1);
                let w = u32::try_from(rounded).map_err(|_| at!(LayoutError::DimensionOverflow))?;
                Ok((w, h))
            }
            (None, None) => Ok((sw, sh)),
        }
    }
}

/// Computed layout from applying a [`Constraint`] to source dimensions.
///
/// Contains everything needed to execute the resize:
/// - Which region of the source to read
/// - What dimensions to resize to
/// - Final canvas size and image placement (for padding)
///
/// # Layout geometry
///
/// ```text
///     ┌─────────────── canvas ───────────────┐
///     │                                       │
///     │    placement ──┐                      │
///     │    (x offset)  │                      │
///     │                ▼                      │
///     │         ┌── resize_to ──┐             │
///     │         │               │             │
///     │         │    image      │             │
///     │         │               │             │
///     │         └───────────────┘             │
///     │                                       │
///     └───────────────────────────────────────┘
///
///     source_crop ──► resize_to ──► placed on canvas
/// ```
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub struct Layout {
    /// Original source dimensions.
    pub source: Size,
    /// Region of source to use. `None` = full source.
    pub source_crop: Option<Rect>,
    /// Dimensions to resize the (cropped) source to.
    pub resize_to: Size,
    /// Final output canvas dimensions (≥ `resize_to`).
    pub canvas: Size,
    /// Top-left offset where the resized image sits on the canvas.
    pub placement: (i32, i32),
    /// Canvas background color (for padding areas).
    pub canvas_color: CanvasColor,
}

impl Layout {
    /// Whether resampling is needed (dimensions change).
    pub fn needs_resize(&self) -> bool {
        let eff = self.effective_source();
        self.resize_to != eff
    }

    /// Whether padding is needed (canvas larger than resized image).
    pub fn needs_padding(&self) -> bool {
        self.canvas != self.resize_to
    }

    /// Whether a source crop is applied (excludes full-source no-ops).
    pub fn needs_crop(&self) -> bool {
        self.source_crop.is_some()
    }

    /// Effective source dimensions after crop.
    pub fn effective_source(&self) -> Size {
        match &self.source_crop {
            Some(r) => Size::new(r.width, r.height),
            None => self.source,
        }
    }

    /// Normalize: clear source_crop if it covers the full source.
    fn normalize(mut self) -> Self {
        if let Some(r) = &self.source_crop
            && r.is_full(self.source.width, self.source.height)
        {
            self.source_crop = None;
        }
        self
    }
}

/// Layout computation error.
#[non_exhaustive]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum LayoutError {
    /// Source image has zero width or height.
    ZeroSourceDimension,
    /// Target width or height is zero.
    ZeroTargetDimension,
    /// Region viewport has zero or negative width or height.
    ZeroRegionDimension,
    /// A float parameter contains NaN or infinity.
    NonFiniteFloat,
    /// Computed dimension would exceed `u32::MAX` (e.g. canvas + padding).
    DimensionOverflow,
}

impl core::fmt::Display for LayoutError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            Self::ZeroSourceDimension => f.write_str("source image has zero width or height"),
            Self::ZeroTargetDimension => f.write_str("target width or height is zero"),
            Self::ZeroRegionDimension => {
                f.write_str("region viewport has zero or negative width or height")
            }
            Self::NonFiniteFloat => f.write_str("a float parameter contains NaN or infinity"),
            Self::DimensionOverflow => f.write_str("computed dimension would exceed u32::MAX"),
        }
    }
}

#[cfg(feature = "std")]
impl std::error::Error for LayoutError {}

// ============================================================================
// Internal geometry
// ============================================================================

/// Compute dimensions that fit inside the target box, preserving aspect ratio.
/// One dimension matches the target; the other is ≤ target.
fn fit_inside(sw: u32, sh: u32, tw: u32, th: u32) -> (u32, u32) {
    let ratio_w = tw as f64 / sw as f64;
    let ratio_h = th as f64 / sh as f64;
    if ratio_w <= ratio_h {
        // Width constrains — compute height.
        let h = proportional(sw, sh, tw, true, tw, th);
        (tw, h)
    } else {
        // Height constrains — compute width.
        let w = proportional(sw, sh, th, false, tw, th);
        (w, th)
    }
}

/// Crop source to match target aspect ratio.
fn crop_to_aspect(sw: u32, sh: u32, tw: u32, th: u32, gravity: &Gravity) -> Rect {
    // Use cross-multiplication to avoid floating-point comparison for exact matches.
    let cross_s = sw as u64 * th as u64;
    let cross_t = sh as u64 * tw as u64;
    if cross_s == cross_t {
        return Rect {
            x: 0,
            y: 0,
            width: sw,
            height: sh,
        };
    }

    let target_ratio = tw as f64 / th as f64;
    let source_ratio = sw as f64 / sh as f64;

    if source_ratio > target_ratio {
        // Source is wider — crop width, keep full height.
        // We need the width that gives target aspect ratio at source height.
        // Using target ratio tw/th: new_w = sh * tw / th
        let new_w = proportional(tw, th, sh, false, sw, sh);
        if new_w >= sw {
            return Rect {
                x: 0,
                y: 0,
                width: sw,
                height: sh,
            };
        }
        let x = gravity_offset_1d(sw - new_w, gravity, true);
        Rect {
            x,
            y: 0,
            width: new_w,
            height: sh,
        }
    } else {
        // Source is taller — crop height, keep full width.
        // new_h = sw * th / tw
        let new_h = proportional(tw, th, sw, true, sw, sh);
        if new_h >= sh {
            return Rect {
                x: 0,
                y: 0,
                width: sw,
                height: sh,
            };
        }
        let y = gravity_offset_1d(sh - new_h, gravity, false);
        Rect {
            x: 0,
            y,
            width: sw,
            height: new_h,
        }
    }
}

/// Combine an explicit user crop with a constraint-computed crop.
/// The constraint crop is in post-user-crop coordinates.
fn combine_crops(user_crop: Option<Rect>, constraint_crop: Rect) -> Rect {
    match user_crop {
        None => constraint_crop,
        Some(uc) => Rect {
            x: uc.x + constraint_crop.x,
            y: uc.y + constraint_crop.y,
            width: constraint_crop
                .width
                .min(uc.width.saturating_sub(constraint_crop.x)),
            height: constraint_crop
                .height
                .min(uc.height.saturating_sub(constraint_crop.y)),
        },
    }
}

/// Compute placement offset for a resized image within a canvas.
fn gravity_offset(cw: u32, ch: u32, iw: u32, ih: u32, gravity: &Gravity) -> (i32, i32) {
    let x = gravity_offset_1d(cw.saturating_sub(iw), gravity, true);
    let y = gravity_offset_1d(ch.saturating_sub(ih), gravity, false);
    (x as i32, y as i32)
}

fn gravity_offset_1d(space: u32, gravity: &Gravity, horizontal: bool) -> u32 {
    if space == 0 {
        return 0;
    }
    match gravity {
        Gravity::Center => space / 2,
        Gravity::Percentage(x, y) => {
            let pct = if horizontal { *x } else { *y };
            (space as f64 * pct.clamp(0.0, 1.0) as f64).round() as u32
        }
    }
}

/// Compute the free dimension proportionally, with snap-aware rounding.
///
/// Ports imageflow_riapi's `AspectRatio::proportional()` rounding logic.
/// Given a ratio source (`ratio_w`×`ratio_h`), a fixed dimension (`basis`,
/// `basis_is_width`), and a snap target (`target_w`×`target_h`), compute
/// the free dimension with rounding-loss-based snapping.
///
/// This prevents cascading rounding errors (e.g., 1200×400 → 100×33 producing
/// 99 instead of 100) by snapping to whichever candidate (source or target
/// dimension) has less rounding error.
fn proportional(
    ratio_w: u32,
    ratio_h: u32,
    basis: u32,
    basis_is_width: bool,
    target_w: u32,
    target_h: u32,
) -> u32 {
    let ratio = ratio_w as f64 / ratio_h as f64;

    // Compute rounding loss to determine snap tolerance.
    let snap_amount = if basis_is_width {
        rounding_loss_height(ratio_w, ratio_h, target_h)
    } else {
        rounding_loss_width(ratio_w, ratio_h, target_w)
    };

    // snap_a = source dimension on the free axis
    let snap_a = if basis_is_width { ratio_h } else { ratio_w };
    // snap_b = target dimension on the free axis
    let snap_b = if basis_is_width { target_h } else { target_w };

    // Compute the proportional value
    let float = if basis_is_width {
        basis as f64 / ratio
    } else {
        ratio * basis as f64
    };

    let delta_a = (float - snap_a as f64).abs();
    let delta_b = (float - snap_b as f64).abs();

    let v = if delta_a <= snap_amount && delta_a <= delta_b {
        snap_a
    } else if delta_b <= snap_amount {
        snap_b
    } else {
        float.round() as u32
    };

    if v == 0 { 1 } else { v }
}

/// Rounding loss when target width is used as basis.
/// Matches imageflow's `rounding_loss_based_on_target_width`.
fn rounding_loss_width(ratio_w: u32, ratio_h: u32, target_width: u32) -> f64 {
    let ratio = ratio_w as f64 / ratio_h as f64;
    let target_x_to_self_x = target_width as f64 / ratio_w as f64;
    let recreate_y = ratio_h as f64 * target_x_to_self_x;
    let rounded_y = recreate_y.round();
    let recreate_x_from_rounded_y = rounded_y * ratio;
    (target_width as f64 - recreate_x_from_rounded_y).abs()
}

/// Rounding loss when target height is used as basis.
/// Matches imageflow's `rounding_loss_based_on_target_height`.
fn rounding_loss_height(ratio_w: u32, ratio_h: u32, target_height: u32) -> f64 {
    let ratio = ratio_w as f64 / ratio_h as f64;
    let target_y_to_self_y = target_height as f64 / ratio_h as f64;
    let recreate_x = ratio_w as f64 * target_y_to_self_y;
    let rounded_x = recreate_x.round();
    let recreate_y_from_rounded_x = rounded_x / ratio;
    (target_height as f64 - recreate_y_from_rounded_x).abs()
}

#[cfg(test)]
mod tests_core;
#[cfg(test)]
mod tests_extended;
