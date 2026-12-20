use super::*;

/// Builder for image processing pipelines.
///
/// Provides a fluent API for specifying orientation, crop, constraint, and
/// padding operations. All operations are in post-orientation coordinates
/// (what the user sees after rotation).
///
/// **Last-setter-wins**: calling the same category of method twice replaces
/// the previous value (standard builder pattern). Orientation is the
/// exception — orientation commands always compose algebraically.
///
/// # Example
///
/// ```
/// use zenlayout::{Pipeline, DecoderOffer};
///
/// // EXIF-rotated JPEG, fit to 400×300
/// let (ideal, request) = Pipeline::new(4000, 3000)
///     .auto_orient(6)
///     .fit(400, 300)
///     .plan()
///     .unwrap();
///
/// // Decoder just decoded at full size
/// let plan = ideal.finalize(&request, &DecoderOffer::full_decode(4000, 3000));
/// assert!(!plan.resize_is_identity);
/// ```
#[derive(Clone, Debug)]
pub struct Pipeline {
    source_w: u32,
    source_h: u32,
    commands: Vec<Command>,
    limits: Option<OutputLimits>,
}

impl Pipeline {
    /// Create a pipeline for a source image of the given dimensions.
    pub fn new(source_w: u32, source_h: u32) -> Self {
        Self {
            source_w,
            source_h,
            commands: Vec::new(),
            limits: None,
        }
    }

    /// Apply EXIF orientation correction (value 1-8). Invalid values are ignored.
    pub fn auto_orient(mut self, exif: u8) -> Self {
        self.commands.push(Command::AutoOrient(exif));
        self
    }

    /// Rotate 90 degrees clockwise.
    pub fn rotate_90(mut self) -> Self {
        self.commands.push(Command::Rotate(Rotation::Rotate90));
        self
    }

    /// Rotate 180 degrees.
    pub fn rotate_180(mut self) -> Self {
        self.commands.push(Command::Rotate(Rotation::Rotate180));
        self
    }

    /// Rotate 270 degrees clockwise.
    pub fn rotate_270(mut self) -> Self {
        self.commands.push(Command::Rotate(Rotation::Rotate270));
        self
    }

    /// Flip horizontally.
    pub fn flip_h(mut self) -> Self {
        self.commands.push(Command::Flip(FlipAxis::Horizontal));
        self
    }

    /// Flip vertically.
    pub fn flip_v(mut self) -> Self {
        self.commands.push(Command::Flip(FlipAxis::Vertical));
        self
    }

    /// Rotate by an arbitrary angle in degrees.
    ///
    /// Cardinal angles (0, 90, 180, 270) are composed into the D4 orientation
    /// group — free, no resampling needed. Non-cardinal angles produce a
    /// [`Command::Effect`] with a [`RotateEffect`](crate::RotateEffect).
    ///
    /// The position of this call in the builder chain determines whether the
    /// rotation is applied before or after the resize constraint.
    pub fn rotate_angle(mut self, degrees: f32, mode: crate::dimension::RotateMode) -> Self {
        // Normalize to [0, 360)
        let norm = ((degrees % 360.0) + 360.0) % 360.0;
        let cardinal = if (norm - 0.0).abs() < 0.01 || (norm - 360.0).abs() < 0.01 {
            Some(None) // 0° — no-op
        } else if (norm - 90.0).abs() < 0.01 {
            Some(Some(Rotation::Rotate90))
        } else if (norm - 180.0).abs() < 0.01 {
            Some(Some(Rotation::Rotate180))
        } else if (norm - 270.0).abs() < 0.01 {
            Some(Some(Rotation::Rotate270))
        } else {
            None
        };

        match cardinal {
            Some(Some(r)) => self.commands.push(Command::Rotate(r)),
            Some(None) => {} // 0° — no-op
            None => {
                self.commands.push(Command::Effect(alloc::boxed::Box::new(
                    crate::dimension::RotateEffect::from_degrees(degrees, mode),
                )));
            }
        }
        self
    }

    /// Add a dimension-changing effect at this position in the pipeline.
    ///
    /// Effects before the [`Constrain`](Command::Constrain) step adjust the
    /// effective source dimensions; effects after adjust the output canvas.
    /// The planner resolves concrete dimensions for each effect.
    pub fn effect(mut self, effect: impl crate::dimension::DimensionEffect + 'static) -> Self {
        self.commands
            .push(Command::Effect(alloc::boxed::Box::new(effect)));
        self
    }

    /// Whether any [`Command::Effect`] is an analysis barrier — an effect
    /// whose [`forward`](crate::dimension::DimensionEffect::forward) is
    /// `None` until [`analyze`](crate::dimension::DimensionEffect::analyze)
    /// resolves it on pixels (e.g. [`AutoDeskewEffect`](crate::AutoDeskewEffect)).
    /// A plan computed with a barrier carries the barrier's *input* dims
    /// through, so the engine must re-plan once it is resolved — see
    /// [`resolve_effect`](Self::resolve_effect) and [`LayoutPlan::replan`].
    pub fn has_analysis_barrier(&self) -> bool {
        self.commands.iter().any(|c| match c {
            Command::Effect(e) => e.forward(self.source_w, self.source_h).is_none(),
            _ => false,
        })
    }

    /// Replace the effect at `command_index` (the
    /// [`ResolvedEffect::command_index`] the planner reported) with the
    /// concrete effect analysis resolved it to, so a second
    /// [`plan`](Self::plan) computes the constraint against real dims.
    /// Returns `false` (and changes nothing) when the index is not an
    /// effect command.
    pub fn resolve_effect(
        &mut self,
        command_index: usize,
        concrete: alloc::boxed::Box<dyn crate::dimension::DimensionEffect>,
    ) -> bool {
        match self.commands.get_mut(command_index) {
            Some(slot @ Command::Effect(_)) => {
                *slot = Command::Effect(concrete);
                true
            }
            _ => false,
        }
    }

    /// Crop to pixel coordinates in post-orientation space.
    ///
    /// Uses origin + size: `(x, y)` is the top-left corner, `(width, height)`
    /// is the crop region size.
    pub fn crop_pixels(self, x: u32, y: u32, width: u32, height: u32) -> Self {
        self.crop(SourceCrop::pixels(x, y, width, height))
    }

    /// Crop using percentage coordinates (0.0–1.0) in post-orientation space.
    pub fn crop_percent(self, x: f32, y: f32, width: f32, height: f32) -> Self {
        self.crop(SourceCrop::percent(x, y, width, height))
    }

    /// Crop with a pre-built [`SourceCrop`].
    pub fn crop(mut self, source_crop: SourceCrop) -> Self {
        self.commands.push(Command::Crop(source_crop));
        self
    }

    /// Define a viewport region in source coordinates (post-orientation).
    pub fn region(mut self, region: Region) -> Self {
        self.commands.push(Command::Region(region));
        self
    }

    /// Define a viewport from pixel edge coordinates (left, top, right, bottom).
    ///
    /// Uses edge coordinates, not origin + size. A viewport from
    /// `(10, 10, 90, 90)` is 80x80 pixels.
    pub fn region_viewport(
        self,
        left: i32,
        top: i32,
        right: i32,
        bottom: i32,
        color: CanvasColor,
    ) -> Self {
        self.region(Region {
            left: RegionCoord::px(left),
            top: RegionCoord::px(top),
            right: RegionCoord::px(right),
            bottom: RegionCoord::px(bottom),
            color,
        })
    }

    /// Convenience: uniform padding via region.
    pub fn region_pad(self, amount: u32, color: CanvasColor) -> Self {
        self.region(Region::padded(amount, color))
    }

    /// Convenience: blank canvas (no source content).
    pub fn region_blank(self, width: u32, height: u32, color: CanvasColor) -> Self {
        self.region(Region::blank(width, height, color))
    }

    /// Fit within target dimensions, preserving aspect ratio.
    /// **Will upscale** small images to fill the target. Use
    /// [`within`](Self::within) to prevent upscaling.
    pub fn fit(self, width: u32, height: u32) -> Self {
        self.constrain(Constraint::new(ConstraintMode::Fit, width, height))
    }

    /// Fit within target dimensions, never upscaling.
    pub fn within(self, width: u32, height: u32) -> Self {
        self.constrain(Constraint::new(ConstraintMode::Within, width, height))
    }

    /// Scale to fill target, cropping overflow. Preserves aspect ratio.
    /// Output is exactly `width × height`. May upscale.
    pub fn fit_crop(self, width: u32, height: u32) -> Self {
        self.constrain(Constraint::new(ConstraintMode::FitCrop, width, height))
    }

    /// Like [`fit_crop`](Self::fit_crop), but never upscales.
    pub fn within_crop(self, width: u32, height: u32) -> Self {
        self.constrain(Constraint::new(ConstraintMode::WithinCrop, width, height))
    }

    /// Fit within target, padding to exact target dimensions. May upscale.
    pub fn fit_pad(self, width: u32, height: u32) -> Self {
        self.constrain(Constraint::new(ConstraintMode::FitPad, width, height))
    }

    /// Like [`fit_pad`](Self::fit_pad), but never upscales.
    pub fn within_pad(self, width: u32, height: u32) -> Self {
        self.constrain(Constraint::new(ConstraintMode::WithinPad, width, height))
    }

    /// Scale to exact target dimensions, distorting aspect ratio.
    pub fn distort(self, width: u32, height: u32) -> Self {
        self.constrain(Constraint::new(ConstraintMode::Distort, width, height))
    }

    /// Crop to target aspect ratio without scaling.
    pub fn aspect_crop(self, width: u32, height: u32) -> Self {
        self.constrain(Constraint::new(ConstraintMode::AspectCrop, width, height))
    }

    /// Ensure the image is at least the given dimensions, upscaling if needed.
    /// Never downscales. See [`ConstraintMode::LargerThan`].
    pub fn larger_than(self, width: u32, height: u32) -> Self {
        self.constrain(Constraint::new(ConstraintMode::LargerThan, width, height))
    }

    /// Apply a pre-built [`Constraint`] for advanced cases (gravity, canvas color, single-axis).
    pub fn constrain(mut self, constraint: Constraint) -> Self {
        self.commands.push(Command::Constrain(constraint));
        self
    }

    /// Add padding with a pre-built [`Padding`].
    pub fn pad(mut self, padding: Padding) -> Self {
        self.commands.push(Command::Pad(padding));
        self
    }

    /// Add padding around the image. Values are absolute pixels.
    pub fn pad_sides(
        self,
        top: u32,
        right: u32,
        bottom: u32,
        left: u32,
        color: CanvasColor,
    ) -> Self {
        self.pad(Padding::new(top, right, bottom, left, color))
    }

    /// Add uniform padding on all sides.
    pub fn pad_uniform(self, amount: u32, color: CanvasColor) -> Self {
        self.pad(Padding::uniform(amount, color))
    }

    /// Apply safety limits after layout computation.
    ///
    /// See [`OutputLimits`] for details on max/min/align behavior.
    pub fn output_limits(mut self, limits: OutputLimits) -> Self {
        self.limits = Some(limits);
        self
    }

    /// Compute the ideal layout and decoder request.
    ///
    /// Commands are processed in the order they were added to the pipeline.
    /// See [`compute_layout_sequential()`] for details on evaluation semantics.
    #[track_caller]
    pub fn plan(self) -> Result<(IdealLayout, DecoderRequest), At<LayoutError>> {
        compute_layout_sequential(
            &self.commands,
            self.source_w,
            self.source_h,
            self.limits.as_ref(),
        )
    }
}

impl IdealLayout {
    /// Finalize layout after decoder reports what it actually did.
    ///
    /// Convenience method for the finalize step of two-phase layout.
    pub fn finalize(&self, request: &DecoderRequest, offer: &DecoderOffer) -> LayoutPlan {
        finalize(self, request, offer)
    }

    /// Derive an `(IdealLayout, DecoderRequest)` for a secondary plane that must
    /// stay spatially locked with the primary plane.
    ///
    /// Use this for gain maps, depth maps, alpha planes, or any auxiliary image
    /// that shares spatial extent with the primary image but lives at a different
    /// resolution and is decoded independently.
    ///
    /// The secondary plane goes through the same two-phase negotiation as the
    /// primary: send the `DecoderRequest` to the secondary decoder, get back a
    /// `DecoderOffer`, and call [`IdealLayout::finalize()`] to compute remaining work.
    /// Each decoder independently handles what it can; finalize compensates.
    ///
    /// # Arguments
    ///
    /// * `primary_source` — Source dimensions of the primary plane (before orientation).
    /// * `secondary_source` — Source dimensions of the secondary plane.
    /// * `secondary_target` — Desired output dimensions for the secondary plane.
    ///   Pass `None` to automatically maintain the source ratio
    ///   (e.g., if gain map is 1/4 of SDR source, output will be 1/4 of SDR output).
    ///
    /// # Coordinate scaling
    ///
    /// Source crop coordinates are scaled from primary to secondary space with
    /// **round-outward** logic: origin floors, extent ceils. This ensures the
    /// secondary plane always covers at least the full spatial extent of the
    /// primary crop. The renderer handles any sub-pixel offset.
    ///
    /// # Example
    ///
    /// ```
    /// use zenlayout::{Pipeline, DecoderOffer, Size};
    ///
    /// // SDR: 4000×3000, gain map: 1000×750 (1/4 scale)
    /// let (sdr_ideal, sdr_req) = Pipeline::new(4000, 3000)
    ///     .auto_orient(6)
    ///     .crop_pixels(100, 100, 2000, 2000)
    ///     .fit(800, 800)
    ///     .plan()
    ///     .unwrap();
    ///
    /// // Derive gain map plan from SDR plan
    /// let (gm_ideal, gm_req) = sdr_ideal.derive_secondary(
    ///     Size::new(4000, 3000),     // primary source
    ///     Size::new(1000, 750),      // gain map source
    ///     None,             // auto: 1/4 of SDR output
    /// );
    ///
    /// // Each decoder independently does its thing
    /// let sdr_plan = sdr_ideal.finalize(&sdr_req, &DecoderOffer::full_decode(4000, 3000));
    /// let gm_plan = gm_ideal.finalize(&gm_req, &DecoderOffer::full_decode(1000, 750));
    ///
    /// // Both plans produce spatially-locked results
    /// assert_eq!(sdr_plan.remaining_orientation, gm_plan.remaining_orientation);
    /// ```
    pub fn derive_secondary(
        &self,
        primary_source: Size,
        secondary_source: Size,
        secondary_target: Option<Size>,
    ) -> (IdealLayout, DecoderRequest) {
        let (ps_w, ps_h) = (primary_source.width, primary_source.height);
        let (ss_w, ss_h) = (secondary_source.width, secondary_source.height);

        // Scale ratios from primary source to secondary source.
        let scale_x = ss_w as f64 / ps_w as f64;
        let scale_y = ss_h as f64 / ps_h as f64;

        // Scale the source crop (in pre-orientation coords) with round-outward.
        let secondary_crop = self
            .source_crop
            .map(|crop| scale_rect_outward(crop, scale_x, scale_y, ss_w, ss_h));

        // Compute the oriented secondary source dimensions.
        let sec_o = self.orientation.transform_dimensions(ss_w, ss_h);
        let (sec_ow, sec_oh) = (sec_o.width, sec_o.height);

        // Scale the layout's source crop (in post-orientation coords) with round-outward.
        // Use the oriented scale factors.
        let orient_scale_x = sec_ow as f64 / self.layout.source.width as f64;
        let orient_scale_y = sec_oh as f64 / self.layout.source.height as f64;

        let secondary_layout_crop = self
            .layout
            .source_crop
            .map(|crop| scale_rect_outward(crop, orient_scale_x, orient_scale_y, sec_ow, sec_oh));

        // Effective source after crop in oriented space.
        let (eff_w, eff_h) = match &secondary_layout_crop {
            Some(r) => (r.width, r.height),
            None => (sec_ow, sec_oh),
        };

        // Compute target dimensions for the secondary plane.
        let (target_w, target_h) = match secondary_target {
            Some(t) => (t.width, t.height),
            None => {
                // Auto: maintain source ratio relative to primary output.
                let (pri_rw, pri_rh) = (self.layout.resize_to.width, self.layout.resize_to.height);
                let tw = (pri_rw as f64 * scale_x).round().max(1.0) as u32;
                let th = (pri_rh as f64 * scale_y).round().max(1.0) as u32;
                (tw, th)
            }
        };

        let sec_layout = Layout {
            source: Size::new(sec_ow, sec_oh),
            source_crop: secondary_layout_crop,
            resize_to: Size::new(target_w, target_h),
            canvas: Size::new(target_w, target_h),
            placement: (0, 0),
            canvas_color: CanvasColor::default(),
        };

        // Effective source is the crop region (or full secondary if no crop).
        // resize_is_identity will be computed by finalize().
        let _ = (eff_w, eff_h);

        let sec_ideal = IdealLayout {
            orientation: self.orientation,
            layout: sec_layout,
            source_crop: secondary_crop,
            padding: None, // secondary planes don't get padded
            content_size: None,
            effects: Vec::new(),
        };

        let sec_request = DecoderRequest {
            crop: secondary_crop,
            target_size: Size::new(target_w, target_h),
            orientation: self.orientation,
        };

        (sec_ideal, sec_request)
    }
}

/// Scale a rect from one coordinate space to another, rounding outward.
///
/// Round `v` to the nearest multiple of `n`. Ties round up.
pub(super) fn round_to_nearest(v: u32, n: u32) -> u32 {
    ((v + n / 2) / n).max(1) * n
}

/// Origin (x, y) is floored, far edge (x+w, y+h) is ceiled, then clamped
/// to the target dimensions. This ensures the scaled rect always covers
/// at least the full spatial extent of the original.
fn scale_rect_outward(rect: Rect, scale_x: f64, scale_y: f64, max_w: u32, max_h: u32) -> Rect {
    let x0 = (rect.x as f64 * scale_x).floor() as u32;
    let y0 = (rect.y as f64 * scale_y).floor() as u32;
    let x1 = ((rect.x + rect.width) as f64 * scale_x)
        .ceil()
        .min(max_w as f64) as u32;
    let y1 = ((rect.y + rect.height) as f64 * scale_y)
        .ceil()
        .min(max_h as f64) as u32;
    Rect::new(x0, y0, (x1 - x0).max(1), (y1 - y0).max(1))
}

/// Compute ideal layout from commands and source image dimensions.
///
/// Orientation commands (AutoOrient, Rotate, Flip) are composed into a single
/// net orientation. Crop and Constrain operate in post-orientation coordinates
/// (what the user sees after rotation). The resulting source crop is transformed
/// back to pre-orientation source coordinates for the decoder.
///
/// First-wins: only the first `Crop`/`Region`, `Constrain`, and `Pad` are used;
/// later duplicates are ignored.
///
/// For a friendlier API, see [`Pipeline`].
#[track_caller]
pub fn compute_layout(
    commands: &[Command],
    source_w: u32,
    source_h: u32,
    limits: Option<&OutputLimits>,
) -> Result<(IdealLayout, DecoderRequest), At<LayoutError>> {
    let mut orientation = Orientation::Identity;
    let mut crop: Option<&SourceCrop> = None;
    let mut region: Option<Region> = None;
    let mut constraint: Option<&Constraint> = None;
    let mut padding: Option<Padding> = None;

    for cmd in commands {
        match cmd {
            Command::AutoOrient(exif) => {
                if let Some(o) = Orientation::from_exif(*exif) {
                    orientation = orientation.compose(o);
                }
            }
            Command::Rotate(r) => {
                let o = match r {
                    Rotation::Rotate90 => Orientation::Rotate90,
                    Rotation::Rotate180 => Orientation::Rotate180,
                    Rotation::Rotate270 => Orientation::Rotate270,
                };
                orientation = orientation.compose(o);
            }
            Command::Flip(axis) => {
                let o = match axis {
                    FlipAxis::Horizontal => Orientation::FlipH,
                    FlipAxis::Vertical => Orientation::FlipV,
                };
                orientation = orientation.compose(o);
            }
            Command::Crop(c) => {
                if crop.is_none() && region.is_none() {
                    crop = Some(c);
                }
            }
            Command::Region(r) => {
                if crop.is_none() && region.is_none() {
                    region = Some(*r);
                }
            }
            Command::Constrain(c) => {
                if constraint.is_none() {
                    constraint = Some(c);
                }
            }
            Command::Pad(p) => {
                if padding.is_none() {
                    padding = Some(*p);
                }
            }
            Command::Effect(_) => {
                // Effects are handled by compute_layout_sequential.
                // In first-wins mode (compute_layout), effects are ignored
                // because there's no defined ordering.
            }
        }
    }

    plan_from_parts(
        source_w,
        source_h,
        orientation,
        crop,
        region,
        constraint,
        padding,
        limits,
    )
}

/// Compute layout from command sequence with sequential evaluation.
///
/// Unlike [`compute_layout()`] which uses fixed-pipeline semantics (first-wins),
/// this processes commands in order:
/// - Orientations always fuse (compose algebraically) regardless of position
/// - Crop/region commands before the first constraint compose sequentially
/// - Last constraint wins
/// - Post-constraint crop/region/pad adjusts the output canvas
/// - Limits are applied once at the end
///
/// For a friendlier builder API, see [`Pipeline`].
#[track_caller]
pub fn compute_layout_sequential(
    commands: &[Command],
    source_w: u32,
    source_h: u32,
    limits: Option<&OutputLimits>,
) -> Result<(IdealLayout, DecoderRequest), At<LayoutError>> {
    use crate::dimension::DimensionEffect;

    // Phase 1: Partition commands into pre-constrain and post-constrain groups.
    let mut orientation = Orientation::Identity;
    let mut pre_regions: Vec<Region> = Vec::new();
    let mut constraint: Option<&Constraint> = None;
    let mut post_ops: Vec<(usize, &Command)> = Vec::new();
    let mut saw_constrain = false;
    let mut pre_effects: Vec<(usize, &dyn DimensionEffect)> = Vec::new();

    let mut post_orientation = Orientation::Identity;

    for (cmd_idx, cmd) in commands.iter().enumerate() {
        match cmd {
            Command::AutoOrient(exif) => {
                if let Some(o) = Orientation::from_exif(*exif) {
                    if saw_constrain {
                        post_orientation = post_orientation.compose(o);
                    } else {
                        orientation = orientation.compose(o);
                    }
                }
            }
            Command::Rotate(r) => {
                let o = match r {
                    Rotation::Rotate90 => Orientation::Rotate90,
                    Rotation::Rotate180 => Orientation::Rotate180,
                    Rotation::Rotate270 => Orientation::Rotate270,
                };
                if saw_constrain {
                    post_orientation = post_orientation.compose(o);
                } else {
                    orientation = orientation.compose(o);
                }
            }
            Command::Flip(axis) => {
                let o = match axis {
                    FlipAxis::Horizontal => Orientation::FlipH,
                    FlipAxis::Vertical => Orientation::FlipV,
                };
                if saw_constrain {
                    post_orientation = post_orientation.compose(o);
                } else {
                    orientation = orientation.compose(o);
                }
            }
            Command::Crop(sc) => {
                if saw_constrain {
                    post_ops.push((cmd_idx, cmd));
                } else {
                    pre_regions.push(sc.to_region());
                }
            }
            Command::Region(r) => {
                if saw_constrain {
                    post_ops.push((cmd_idx, cmd));
                } else {
                    pre_regions.push(*r);
                }
            }
            Command::Constrain(c) => {
                // Absorb any accumulated post_orientation into pre_orientation
                // since a new constrain resets the post-constrain context.
                orientation = orientation.compose(post_orientation);
                post_orientation = Orientation::Identity;
                constraint = Some(c); // last wins
                saw_constrain = true;
                post_ops.clear(); // reset post-ops on each new constrain
                // Pre-constrain effects are NOT cleared: they transform the
                // source before any constraint sees it, so they stay part of
                // the plan however many constrains follow. (Clearing them
                // here dropped every `rotate_angle` / auto-deskew placed
                // before a resize from the plan — zenpipe#27.)
            }
            Command::Pad(p) => {
                if saw_constrain || !pre_regions.is_empty() {
                    post_ops.push((cmd_idx, cmd));
                } else {
                    // Saturate u32 -> i32 so adversarial pad amounts above
                    // i32::MAX don't trip `-(i32::MIN)` overflow.
                    let sat = |v: u32| -> i32 {
                        if v > i32::MAX as u32 {
                            i32::MAX
                        } else {
                            v as i32
                        }
                    };
                    let pl = sat(p.left);
                    let pt = sat(p.top);
                    let pr = sat(p.right);
                    let pb = sat(p.bottom);
                    pre_regions.push(Region {
                        left: RegionCoord::px(-pl),
                        top: RegionCoord::px(-pt),
                        right: RegionCoord::pct_px(1.0, pr),
                        bottom: RegionCoord::pct_px(1.0, pb),
                        color: p.color,
                    });
                }
            }
            Command::Effect(e) => {
                if saw_constrain {
                    post_ops.push((cmd_idx, cmd));
                } else {
                    pre_effects.push((cmd_idx, e.as_ref()));
                }
            }
        }
    }

    // If post_orientation swaps axes, swap the constraint's target dimensions
    // so the output matches: constrain→rotate90 = "resize then rotate."
    let swapped_constraint;
    if post_orientation.swaps_axes()
        && let Some(c) = constraint
    {
        swapped_constraint = Constraint {
            mode: c.mode,
            width: c.height,
            height: c.width,
            gravity: c.gravity,
            canvas_color: c.canvas_color,
            source_crop: c.source_crop,
        };
        constraint = Some(&swapped_constraint);
    }
    // Fuse post-orientation into pre-orientation (for source transform).
    orientation = orientation.compose(post_orientation);

    if source_w == 0 || source_h == 0 {
        return Err(at!(LayoutError::ZeroSourceDimension));
    }

    // Phase 2: Compose pre-constrain regions into a single effective region.
    let oriented = orientation.transform_dimensions(source_w, source_h);
    let (ow, oh) = (oriented.width, oriented.height);

    let effective_region = if pre_regions.is_empty() {
        None
    } else {
        // Compose regions sequentially: each region operates on the effective
        // source from the previous step. The first region operates on the
        // full oriented source. Subsequent regions treat the previous region's
        // viewport as their source coordinate system.
        let mut composed = pre_regions[0];
        for next in &pre_regions[1..] {
            composed = compose_regions(composed, *next, ow, oh);
        }
        Some(composed)
    };

    // Phase 2b: Apply pre-constrain effects to the effective source dims.
    // Effects change the dimensions the constraint sees. For example, a
    // pre-constrain inscribed-crop rotation shrinks the source, so the
    // constraint computes a resize target relative to the smaller canvas.
    let (eff_w, eff_h) = {
        let mut cw = ow;
        let mut ch = oh;
        for &(_, effect) in &pre_effects {
            if let Some((nw, nh)) = effect.forward(cw, ch) {
                cw = nw;
                ch = nh;
            }
            // Analysis barriers don't change tracked dims.
        }
        (cw, ch)
    };

    // Phase 3: Compute layout from effective region + constraint.
    // The constraint sees post-effect dimensions (eff_w, eff_h).
    let layout = if let Some(reg) = effective_region {
        resolve_region(reg, eff_w, eff_h, constraint)?
    } else if let Some(c) = constraint {
        c.clone().compute(eff_w, eff_h)?
    } else {
        Layout {
            source: Size::new(eff_w, eff_h),
            source_crop: None,
            resize_to: Size::new(eff_w, eff_h),
            canvas: Size::new(eff_w, eff_h),
            placement: (0, 0),
            canvas_color: CanvasColor::default(),
        }
    };

    // Phase 4: Apply post-constrain ops to the canvas and resolve effects.
    let mut layout = layout;
    let mut pad_applied = false;
    let mut resolved_effects: Vec<ResolvedEffect> = Vec::new();

    // Resolve pre-constrain effects with concrete dims from the forward
    // walk we already did in Phase 2b.
    {
        let mut current = Size::new(ow, oh);
        for &(idx, effect) in &pre_effects {
            let input_dims = current;
            if let Some((out_w, out_h)) = effect.forward(current.width, current.height) {
                let output_dims = Size::new(out_w, out_h);
                resolved_effects.push(ResolvedEffect {
                    effect: effect.clone_boxed(),
                    input_dims,
                    output_dims,
                    command_index: idx,
                    before_resize: true,
                });
                current = output_dims;
            } else {
                // Analysis barrier: record with input=output placeholder.
                resolved_effects.push(ResolvedEffect {
                    effect: effect.clone_boxed(),
                    input_dims,
                    output_dims: input_dims,
                    command_index: idx,
                    before_resize: true,
                });
            }
        }
    }

    // Now apply post-constrain ops.
    for &(op_idx, op) in &post_ops {
        match op {
            Command::Crop(sc) => {
                let canvas_crop = sc.resolve(layout.canvas.width, layout.canvas.height);
                layout.placement.0 -= canvas_crop.x as i32;
                layout.placement.1 -= canvas_crop.y as i32;
                layout.canvas = Size::new(canvas_crop.width, canvas_crop.height);
            }
            Command::Region(r) => {
                let (left, top, right, bottom) =
                    r.resolve(layout.canvas.width, layout.canvas.height);
                let new_cw = right - left;
                let new_ch = bottom - top;
                if new_cw > 0 && new_ch > 0 {
                    layout.placement.0 -= left;
                    layout.placement.1 -= top;
                    layout.canvas = Size::new(new_cw as u32, new_ch as u32);
                    layout.canvas_color = r.color;
                }
            }
            Command::Pad(p) => {
                let new_w = layout
                    .canvas
                    .width
                    .checked_add(p.left)
                    .and_then(|v| v.checked_add(p.right))
                    .ok_or_else(|| at!(LayoutError::DimensionOverflow))?;
                let new_h = layout
                    .canvas
                    .height
                    .checked_add(p.top)
                    .and_then(|v| v.checked_add(p.bottom))
                    .ok_or_else(|| at!(LayoutError::DimensionOverflow))?;
                layout.canvas = Size::new(new_w, new_h);
                layout.placement.0 += p.left as i32;
                layout.placement.1 += p.top as i32;
                layout.canvas_color = p.color;
                pad_applied = true;
            }
            Command::Effect(e) => {
                // Post-constrain effect: apply to canvas dimensions.
                let input_dims = layout.canvas;
                if let Some((out_w, out_h)) = e.forward(input_dims.width, input_dims.height) {
                    let output_dims = Size::new(out_w, out_h);
                    resolved_effects.push(ResolvedEffect {
                        effect: e.clone_boxed(),
                        input_dims,
                        output_dims,
                        command_index: op_idx,
                        before_resize: false,
                    });
                    layout.canvas = output_dims;
                } else {
                    // Analysis barrier — record but can't plan past it.
                    resolved_effects.push(ResolvedEffect {
                        effect: e.clone_boxed(),
                        input_dims,
                        output_dims: input_dims,
                        command_index: op_idx,
                        before_resize: false,
                    });
                }
            }
            _ => {} // orient commands already handled
        }
    }

    // Build padding record for IdealLayout
    let padding = if pad_applied {
        post_ops.iter().rev().find_map(|(_, op)| match op {
            Command::Pad(p) => Some(*p),
            _ => None,
        })
    } else {
        None
    };

    // Note: No separate post-orientation transform of the layout is needed.
    // The constraint target swap (for axis-swapping orientations) + fusion
    // into pre-orientation already produces the correct output geometry.
    // Non-axis-swapping orientations (flip, rot180) are handled entirely
    // by the pre-orientation source transform.

    // Phase 5: Apply limits.
    let (layout, content_size) = if let Some(mc) = limits {
        mc.apply(layout)
    } else {
        (layout, None)
    };

    // Phase 6: Transform source crop back to pre-orientation source coordinates.
    let source_crop_in_source = layout
        .source_crop
        .map(|r| orientation.transform_rect_to_source(r, source_w, source_h));

    let ideal = IdealLayout {
        orientation,
        layout: layout.clone(),
        source_crop: source_crop_in_source,
        padding,
        content_size,
        effects: resolved_effects,
    };

    let request = DecoderRequest {
        crop: source_crop_in_source,
        target_size: layout.resize_to,
        orientation,
    };

    Ok((ideal, request))
}

/// Compose two regions: `outer` defines a viewport, `inner` is relative to
/// that viewport's coordinate system. Result is in the original source coords.
fn compose_regions(outer: Region, inner: Region, source_w: u32, source_h: u32) -> Region {
    // Resolve outer to absolute coordinates
    let (ol, ot, or_, ob) = outer.resolve(source_w, source_h);
    let ow = (or_ - ol).max(1) as u32;
    let oh = (ob - ot).max(1) as u32;

    // Resolve inner relative to the outer viewport dimensions
    let (il, it, ir, ib) = inner.resolve(ow, oh);

    // Transform inner coords back to source space
    Region {
        left: RegionCoord::px(ol + il),
        top: RegionCoord::px(ot + it),
        right: RegionCoord::px(ol + ir),
        bottom: RegionCoord::px(ot + ib),
        color: inner.color,
    }
}

/// Core layout computation shared by [`compute_layout()`] and [`Pipeline::plan()`].
#[allow(clippy::too_many_arguments)]
#[track_caller]
fn plan_from_parts(
    source_w: u32,
    source_h: u32,
    orientation: Orientation,
    crop: Option<&SourceCrop>,
    region: Option<Region>,
    constraint: Option<&Constraint>,
    padding: Option<Padding>,
    limits: Option<&OutputLimits>,
) -> Result<(IdealLayout, DecoderRequest), At<LayoutError>> {
    if source_w == 0 || source_h == 0 {
        return Err(at!(LayoutError::ZeroSourceDimension));
    }

    // 1. Transform source dimensions to post-orientation space.
    let oriented = orientation.transform_dimensions(source_w, source_h);
    let (ow, oh) = (oriented.width, oriented.height);

    // Convert crop to region if present (region is the canonical form).
    let effective_region = if let Some(sc) = crop {
        Some(sc.to_region())
    } else {
        region
    };

    // 2. Compute layout in post-orientation space.
    let layout = if let Some(reg) = effective_region {
        resolve_region(reg, ow, oh, constraint)?
    } else if let Some(c) = constraint {
        c.clone().compute(ow, oh)?
    } else {
        Layout {
            source: Size::new(ow, oh),
            source_crop: None,
            resize_to: Size::new(ow, oh),
            canvas: Size::new(ow, oh),
            placement: (0, 0),
            canvas_color: CanvasColor::default(),
        }
    };

    // 3. Apply explicit padding if present (additive on existing canvas).
    let layout = if let Some(pad) = &padding {
        let new_w = layout
            .canvas
            .width
            .checked_add(pad.left)
            .and_then(|v| v.checked_add(pad.right))
            .ok_or_else(|| at!(LayoutError::DimensionOverflow))?;
        let new_h = layout
            .canvas
            .height
            .checked_add(pad.top)
            .and_then(|v| v.checked_add(pad.bottom))
            .ok_or_else(|| at!(LayoutError::DimensionOverflow))?;
        Layout {
            canvas: Size::new(new_w, new_h),
            placement: (
                layout.placement.0 + pad.left as i32,
                layout.placement.1 + pad.top as i32,
            ),
            canvas_color: pad.color,
            ..layout
        }
    } else {
        layout
    };

    // 4. Apply mandatory constraints (max/min/align).
    let (layout, content_size) = if let Some(mc) = limits {
        mc.apply(layout)
    } else {
        (layout, None)
    };

    // 5. Transform source crop back to pre-orientation source coordinates.
    let source_crop_in_source = layout
        .source_crop
        .map(|r| orientation.transform_rect_to_source(r, source_w, source_h));

    let ideal = IdealLayout {
        orientation,
        layout: layout.clone(),
        source_crop: source_crop_in_source,
        padding,
        content_size,
        effects: Vec::new(),
    };

    let request = DecoderRequest {
        crop: source_crop_in_source,
        target_size: layout.resize_to,
        orientation,
    };

    Ok((ideal, request))
}

/// Resolve a Region into a Layout.
///
/// The region defines a viewport in source coordinates. We compute:
/// 1. Viewport dimensions from resolved coordinates
/// 2. Overlap between viewport and source image
/// 3. Source crop (the overlap rect)
/// 4. Placement (where source content sits within the viewport)
/// 5. If a constraint is present, it operates on the overlap (effective source)
#[track_caller]
fn resolve_region(
    reg: Region,
    source_w: u32,
    source_h: u32,
    constraint: Option<&Constraint>,
) -> Result<Layout, At<LayoutError>> {
    // Validate region coords for NaN/Inf.
    if !reg.left.percent.is_finite()
        || !reg.top.percent.is_finite()
        || !reg.right.percent.is_finite()
        || !reg.bottom.percent.is_finite()
    {
        return Err(at!(LayoutError::NonFiniteFloat));
    }
    let (left, top, right, bottom) = reg.resolve(source_w, source_h);

    // Use i64 to avoid i32 overflow when adversarial inputs span the full
    // i32 range (e.g. left = -i32::MAX, right = +i32::MAX).
    let vw = right as i64 - left as i64;
    let vh = bottom as i64 - top as i64;
    if vw <= 0 || vh <= 0 {
        return Err(at!(LayoutError::ZeroRegionDimension));
    }
    // Cap at u32::MAX so the canvas stays representable.
    let vw = vw.min(u32::MAX as i64) as u32;
    let vh = vh.min(u32::MAX as i64) as u32;

    // Compute overlap with source [0, source_w) × [0, source_h)
    let ol = left.max(0);
    let ot = top.max(0);
    let or_ = right.min(source_w as i32);
    let ob = bottom.min(source_h as i32);

    let has_overlap = ol < or_ && ot < ob;

    if !has_overlap {
        // Blank canvas — no source content visible
        let layout = Layout {
            source: Size::new(source_w, source_h),
            source_crop: None,
            resize_to: Size::new(vw, vh),
            canvas: Size::new(vw, vh),
            placement: (0, 0),
            canvas_color: reg.color,
        };
        return Ok(layout);
    }

    let overlap_x = ol as u32;
    let overlap_y = ot as u32;
    let overlap_w = (or_ - ol) as u32;
    let overlap_h = (ob - ot) as u32;

    // Where the overlap sits within the viewport
    let place_x = (ol - left) as u32;
    let place_y = (ot - top) as u32;

    // Is the overlap the full source? If so, no crop needed.
    let source_crop =
        if overlap_x == 0 && overlap_y == 0 && overlap_w == source_w && overlap_h == source_h {
            None
        } else {
            Some(Rect::new(overlap_x, overlap_y, overlap_w, overlap_h))
        };

    // Is the viewport exactly the overlap? (pure crop, no padding)
    let is_pure_crop = place_x == 0 && place_y == 0 && vw == overlap_w && vh == overlap_h;

    if let Some(c) = constraint {
        if is_pure_crop {
            // Pure crop: constraint operates on the overlap (cropped source).
            let mut builder = c.clone();
            if let Some(sc) = &source_crop {
                builder = builder.source_crop(SourceCrop::Pixels(*sc));
            }
            builder.compute(source_w, source_h)
        } else {
            // Viewport has padding: constraint targets the viewport dimensions
            // (the full padded area the user sees), then we back-derive content
            // dimensions from the scale factor. This matches immediate mode where
            // the user would resize the entire padded image.
            let viewport_layout = c.clone().compute(vw, vh)?;
            let scale_x = viewport_layout.resize_to.width as f64 / vw as f64;
            let scale_y = viewport_layout.resize_to.height as f64 / vh as f64;

            // Content dimensions scaled by the same factor as the viewport.
            let content_w = (overlap_w as f64 * scale_x).round().max(1.0) as u32;
            let content_h = (overlap_h as f64 * scale_y).round().max(1.0) as u32;
            let content_place_x = (place_x as f64 * scale_x).round() as i32;
            let content_place_y = (place_y as f64 * scale_y).round() as i32;

            // Use the constraint's canvas (which may include its own padding
            // for FitPad/WithinPad), adjusted for the viewport placement.
            let canvas = viewport_layout.canvas;
            let (vp_px, vp_py) = viewport_layout.placement;

            Ok(Layout {
                source: Size::new(source_w, source_h),
                source_crop,
                resize_to: Size::new(content_w, content_h),
                canvas,
                placement: (vp_px + content_place_x, vp_py + content_place_y),
                canvas_color: if reg.color != CanvasColor::Transparent {
                    reg.color
                } else {
                    viewport_layout.canvas_color
                },
            })
        }
    } else {
        Ok(Layout {
            source: Size::new(source_w, source_h),
            source_crop,
            resize_to: Size::new(overlap_w, overlap_h),
            canvas: Size::new(vw, vh),
            placement: (place_x as i32, place_y as i32),
            canvas_color: reg.color,
        })
    }
}

/// Finalize layout after decoder reports what it actually did.
///
/// Given the ideal layout from [`compute_layout()`] and the decoder's [`DecoderOffer`],
/// compute the remaining work: trim, resize, orientation, and canvas placement.
///
/// Prefer [`IdealLayout::finalize()`] which wraps this function.
pub(crate) fn finalize(
    ideal: &IdealLayout,
    request: &DecoderRequest,
    offer: &DecoderOffer,
) -> LayoutPlan {
    // 1. Remaining orientation = undo what decoder did, then apply full orientation.
    let remaining_orientation = offer
        .orientation_applied
        .inverse()
        .compose(ideal.orientation);

    // 2. Compute trim rect if decoder didn't crop exactly what we asked.
    let (decoder_w, decoder_h) = (offer.dimensions.width, offer.dimensions.height);
    let trim = compute_trim(&request.crop, &offer.crop_applied, decoder_w, decoder_h);

    // 3. Dimensions after trimming.
    let (after_trim_w, after_trim_h) = match &trim {
        Some(r) => (r.width, r.height),
        None => (decoder_w, decoder_h),
    };

    // 4. Dimensions after remaining orientation.
    let after_orient = remaining_orientation.transform_dimensions(after_trim_w, after_trim_h);
    let (after_orient_w, after_orient_h) = (after_orient.width, after_orient.height);

    // 5. Target resize dimensions from the ideal layout.
    let (target_w, target_h) = (ideal.layout.resize_to.width, ideal.layout.resize_to.height);

    // 6. Determine if resize is identity.
    let resize_is_identity = after_orient_w == target_w && after_orient_h == target_h;

    LayoutPlan {
        decoder_request: request.clone(),
        trim,
        resize_to: Size::new(target_w, target_h),
        remaining_orientation,
        canvas: ideal.layout.canvas,
        placement: ideal.layout.placement,
        canvas_color: ideal.layout.canvas_color,
        resize_is_identity,
        content_size: ideal.content_size,
        effects: ideal.effects.clone(),
        replan: None,
    }
}

/// Compute trim rect when decoder crop doesn't exactly match request.
fn compute_trim(
    requested_crop: &Option<Rect>,
    applied_crop: &Option<Rect>,
    decoder_w: u32,
    decoder_h: u32,
) -> Option<Rect> {
    match (requested_crop, applied_crop) {
        // We asked for crop, decoder did nothing → trim the full decode to the requested region.
        (Some(req_crop), None) => Some(*req_crop),
        // We asked for crop, decoder cropped but not exactly → compute offset within decoder output.
        (Some(req_crop), Some(applied)) => {
            if req_crop == applied {
                // Exact match — no trim needed.
                None
            } else {
                // Decoder cropped a superset (e.g., block-aligned).
                // Trim within the decoder's output to get just the region we wanted.
                let dx = req_crop.x.saturating_sub(applied.x);
                let dy = req_crop.y.saturating_sub(applied.y);
                let tw = req_crop.width.min(decoder_w.saturating_sub(dx));
                let th = req_crop.height.min(decoder_h.saturating_sub(dy));
                if dx == 0 && dy == 0 && tw == decoder_w && th == decoder_h {
                    None
                } else {
                    Some(Rect::new(dx, dy, tw, th))
                }
            }
        }
        // No crop requested — no trim needed.
        _ => None,
    }
}
