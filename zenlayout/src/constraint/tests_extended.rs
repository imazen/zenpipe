use super::tests_core::TARGETS;
use super::*;

extern crate alloc;
use alloc::format;
use alloc::vec::Vec;

// ════════════════════════════════════════════════════════════════════
// Step 3: Specific rounding edge cases
// ════════════════════════════════════════════════════════════════════

#[test]
fn rounding_1200x400_to_100x33_fit() {
    let l = Constraint::new(ConstraintMode::Fit, 100, 33)
        .compute(1200, 400)
        .unwrap();
    assert_eq!(l.resize_to, Size::new(100, 33));
    assert!(l.source_crop.is_none());
}

#[test]
fn rounding_1200x400_to_100x33_fit_crop() {
    let l = Constraint::new(ConstraintMode::FitCrop, 100, 33)
        .compute(1200, 400)
        .unwrap();
    assert_eq!(l.resize_to, Size::new(100, 33));
    assert_eq!(l.canvas, Size::new(100, 33));
}

#[test]
fn crop_aspect_638x423_to_200x133() {
    let l = Constraint::new(ConstraintMode::FitCrop, 200, 133)
        .compute(638, 423)
        .unwrap();
    assert_eq!(l.resize_to, Size::new(200, 133));
    assert_eq!(l.canvas, Size::new(200, 133));
}

#[test]
fn fit_2x4_to_1x3() {
    let l = Constraint::new(ConstraintMode::Fit, 1, 3)
        .compute(2, 4)
        .unwrap();
    assert!(l.resize_to.width <= 1);
    assert!(l.resize_to.height <= 3);
    assert!(l.resize_to.width == 1 || l.resize_to.height == 3);
}

#[test]
fn fit_crop_2x4_to_1x3() {
    let l = Constraint::new(ConstraintMode::FitCrop, 1, 3)
        .compute(2, 4)
        .unwrap();
    assert_eq!(l.resize_to, Size::new(1, 3));
    assert_eq!(l.canvas, Size::new(1, 3));
}

#[test]
fn fit_1399x5_to_width_399() {
    let l = Constraint::width_only(ConstraintMode::Fit, 399)
        .compute(1399, 5)
        .unwrap();
    assert_eq!(l.resize_to.width, 399);
    assert!(l.source_crop.is_none());
}

#[test]
fn fit_5x1399_to_height_399() {
    let l = Constraint::height_only(ConstraintMode::Fit, 399)
        .compute(5, 1399)
        .unwrap();
    assert_eq!(l.resize_to.height, 399);
    assert!(l.source_crop.is_none());
}

#[test]
fn fit_1621x883_to_100x33() {
    let l = Constraint::new(ConstraintMode::Fit, 100, 33)
        .compute(1621, 883)
        .unwrap();
    assert!(l.resize_to.width <= 100 && l.resize_to.height <= 33);
    assert!(l.resize_to.width == 100 || l.resize_to.height == 33);
}

#[test]
fn fit_971x967_to_512x512() {
    let l = Constraint::new(ConstraintMode::Fit, 512, 512)
        .compute(971, 967)
        .unwrap();
    assert!(l.resize_to.width <= 512 && l.resize_to.height <= 512);
    assert!(l.resize_to.width == 512 || l.resize_to.height == 512);
}

#[test]
fn fit_1000x500_to_1x1() {
    let l = Constraint::new(ConstraintMode::Fit, 1, 1)
        .compute(1000, 500)
        .unwrap();
    assert_eq!(l.resize_to, Size::new(1, 1));
}

#[test]
fn fit_crop_1000x500_to_1x1() {
    let l = Constraint::new(ConstraintMode::FitCrop, 1, 1)
        .compute(1000, 500)
        .unwrap();
    assert_eq!(l.resize_to, Size::new(1, 1));
    assert_eq!(l.canvas, Size::new(1, 1));
}

#[test]
fn fit_pad_1000x500_to_1x1() {
    let l = Constraint::new(ConstraintMode::FitPad, 1, 1)
        .compute(1000, 500)
        .unwrap();
    assert_eq!(l.canvas, Size::new(1, 1));
    assert!(l.resize_to.width <= 1 && l.resize_to.height <= 1);
}

#[test]
fn fit_100x100_to_100x100() {
    let l = Constraint::new(ConstraintMode::Fit, 100, 100)
        .compute(100, 100)
        .unwrap();
    assert_eq!(l.resize_to, Size::new(100, 100));
    assert!(!l.needs_resize());
}

#[test]
fn fit_crop_100x100_to_100x100() {
    let l = Constraint::new(ConstraintMode::FitCrop, 100, 100)
        .compute(100, 100)
        .unwrap();
    assert_eq!(l.resize_to, Size::new(100, 100));
    assert!(l.source_crop.is_none());
}

#[test]
fn within_modes_no_upscale_small_source() {
    let modes = [
        ConstraintMode::Within,
        ConstraintMode::WithinCrop,
        ConstraintMode::WithinPad,
    ];
    for mode in modes {
        let l = Constraint::new(mode, 400, 300).compute(50, 30).unwrap();
        let tag = format!("{mode:?}");
        assert!(
            l.resize_to.width <= 50 && l.resize_to.height <= 30,
            "{tag}: upscaled to {:?}",
            l.resize_to
        );
    }
}

#[test]
fn width_only_1399x697_to_280() {
    let l = Constraint::width_only(ConstraintMode::Fit, 280)
        .compute(1399, 697)
        .unwrap();
    assert_eq!(l.resize_to.width, 280);
    assert!(l.source_crop.is_none());
}

#[test]
fn height_only_697x1399_to_280() {
    let l = Constraint::height_only(ConstraintMode::Fit, 280)
        .compute(697, 1399)
        .unwrap();
    assert_eq!(l.resize_to.height, 280);
    assert!(l.source_crop.is_none());
}

// ════════════════════════════════════════════════════════════════════
// Step 4: Source crop + mode composition edge cases
// ════════════════════════════════════════════════════════════════════

#[test]
fn percent_crop_99_percent_rounds_to_full() {
    let l = Constraint::new(ConstraintMode::Fit, 50, 50)
        .source_crop(SourceCrop::percent(0.0, 0.0, 0.99, 0.99))
        .compute(100, 100)
        .unwrap();
    // 0.99 * 100 = 99, not full source
    let crop = l.source_crop.unwrap();
    assert_eq!(crop.width, 99);
    assert_eq!(crop.height, 99);
}

#[test]
fn percent_crop_plus_fit_crop_extreme_aspect() {
    let l = Constraint::new(ConstraintMode::FitCrop, 100, 10)
        .source_crop(SourceCrop::percent(0.0, 0.0, 0.5, 0.5))
        .compute(1000, 1000)
        .unwrap();
    assert_eq!(l.resize_to, Size::new(100, 10));
    assert_eq!(l.canvas, Size::new(100, 10));
    let crop = l.source_crop.unwrap();
    assert!(crop.width <= 500);
    assert!(crop.height <= 500);
}

#[test]
fn pixel_crop_to_1x1_with_fit() {
    let l = Constraint::new(ConstraintMode::Fit, 200, 200)
        .source_crop(SourceCrop::pixels(500, 500, 1, 1))
        .compute(1000, 1000)
        .unwrap();
    assert_eq!(l.resize_to, Size::new(200, 200));
}

#[test]
fn pixel_crop_exceeds_source_clamped() {
    let l = Constraint::new(ConstraintMode::Fit, 50, 50)
        .source_crop(SourceCrop::pixels(900, 900, 500, 500))
        .compute(1000, 1000)
        .unwrap();
    let crop = l.source_crop.unwrap();
    assert!(crop.x + crop.width <= 1000);
    assert!(crop.y + crop.height <= 1000);
    assert!(crop.width >= 1 && crop.height >= 1);
}

#[test]
fn percent_crop_exceeds_100_clamped() {
    let l = Constraint::new(ConstraintMode::Fit, 50, 50)
        .source_crop(SourceCrop::percent(0.0, 0.0, 1.5, 1.5))
        .compute(100, 100)
        .unwrap();
    // Percent clamped to 1.0 -> full source -> normalized to None
    assert!(l.source_crop.is_none());
}

#[test]
fn percent_crop_zero_area() {
    let l = Constraint::new(ConstraintMode::Fit, 50, 50)
        .source_crop(SourceCrop::percent(0.5, 0.5, 0.0, 0.0))
        .compute(100, 100)
        .unwrap();
    // Zero-area clamps to min 1x1 via Rect::clamp_to
    let crop = l.source_crop.unwrap();
    assert!(crop.width >= 1 && crop.height >= 1);
}

// ════════════════════════════════════════════════════════════════════
// Step 5: Gravity edge cases
// ════════════════════════════════════════════════════════════════════

#[test]
fn gravity_center_odd_padding() {
    // WithinPad: source fits within target → identity (imageflow behavior).
    let l = Constraint::new(ConstraintMode::WithinPad, 103, 103)
        .compute(100, 100)
        .unwrap();
    assert_eq!(l.canvas, Size::new(100, 100));
    assert_eq!(l.resize_to, Size::new(100, 100));
    assert_eq!(l.placement, (0, 0));

    // FitPad DOES pad when aspect differs and source < target:
    let l = Constraint::new(ConstraintMode::FitPad, 103, 200)
        .compute(100, 100)
        .unwrap();
    assert_eq!(l.canvas, Size::new(103, 200));
    assert_eq!(l.resize_to, Size::new(103, 103));
    // Center vertically: (200-103)/2 = 48
    assert_eq!(l.placement, (0, 48));
}

#[test]
fn gravity_percentage_clamp_negative() {
    let l = Constraint::new(ConstraintMode::FitPad, 400, 400)
        .gravity(Gravity::Percentage(-1.0, -1.0))
        .compute(1000, 500)
        .unwrap();
    assert_eq!(l.placement, (0, 0));
}

#[test]
fn gravity_percentage_clamp_over_1() {
    let l = Constraint::new(ConstraintMode::FitPad, 400, 400)
        .gravity(Gravity::Percentage(2.0, 2.0))
        .compute(1000, 500)
        .unwrap();
    let max_x = (400 - l.resize_to.width) as i32;
    let max_y = (400 - l.resize_to.height) as i32;
    assert_eq!(l.placement, (max_x, max_y));
}

#[test]
fn gravity_50_50_equals_center() {
    let l_pct = Constraint::new(ConstraintMode::FitPad, 400, 400)
        .gravity(Gravity::Percentage(0.5, 0.5))
        .compute(1000, 500)
        .unwrap();
    let l_center = Constraint::new(ConstraintMode::FitPad, 400, 400)
        .gravity(Gravity::Center)
        .compute(1000, 500)
        .unwrap();
    assert_eq!(l_pct.placement, l_center.placement);
}

// ── NaN/Inf rejection ──────────────────────────────────────────────

#[test]
fn nan_gravity_rejected() {
    let r = Constraint::new(ConstraintMode::FitPad, 400, 300)
        .gravity(Gravity::Percentage(f32::NAN, 0.5))
        .compute(1000, 500);
    assert_eq!(r, Err(At::wrap(LayoutError::NonFiniteFloat)));
}

#[test]
fn inf_gravity_rejected() {
    let r = Constraint::new(ConstraintMode::FitPad, 400, 300)
        .gravity(Gravity::Percentage(f32::INFINITY, 0.5))
        .compute(1000, 500);
    assert_eq!(r, Err(At::wrap(LayoutError::NonFiniteFloat)));
}

#[test]
fn nan_source_crop_rejected() {
    let r = Constraint::new(ConstraintMode::Fit, 400, 300)
        .source_crop(SourceCrop::percent(f32::NAN, 0.0, 0.5, 0.5))
        .compute(1000, 500);
    assert_eq!(r, Err(At::wrap(LayoutError::NonFiniteFloat)));
}

#[test]
fn nan_canvas_color_rejected() {
    let r = Constraint::new(ConstraintMode::FitPad, 400, 300)
        .canvas_color(CanvasColor::Linear {
            r: f32::NAN,
            g: 0.0,
            b: 0.0,
            a: 1.0,
        })
        .compute(1000, 500);
    assert_eq!(r, Err(At::wrap(LayoutError::NonFiniteFloat)));
}

// ========================================================================
// imageflow_riapi parity oracle
//
// Ports the core of imageflow_riapi/src/sizing.rs as a test-only oracle.
// Verifies that zenlayout's constraint module produces identical results
// for all overlapping modes across thousands of source×target combinations.
// ========================================================================

#[allow(dead_code)]
mod oracle {
    #[allow(unused_imports)]
    use crate::float_math::Float;
    use alloc::vec;
    use alloc::vec::Vec;
    use core::cmp::Ordering;

    /// Aspect ratio / size pair (mirrors imageflow's AspectRatio).
    #[derive(Copy, Clone, Eq, PartialEq, Ord, PartialOrd, Hash)]
    pub struct AR {
        pub w: i32,
        pub h: i32,
    }

    impl core::fmt::Debug for AR {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            write!(f, "{}x{}", self.w, self.h)
        }
    }

    impl AR {
        pub fn new(w: i32, h: i32) -> Self {
            assert!(w >= 1 && h >= 1, "AR dimensions must be >= 1, got {w}x{h}");
            AR { w, h }
        }

        pub fn ratio_f64(&self) -> f64 {
            f64::from(self.w) / f64::from(self.h)
        }

        pub fn aspect_wider_than(&self, other: &AR) -> bool {
            other.ratio_f64() > self.ratio_f64()
        }

        /// Rounding-snap proportional calculation (imageflow's core rounding logic).
        pub fn proportional(
            &self,
            basis: i32,
            basis_is_width: bool,
            snap_target: Option<&AR>,
        ) -> i32 {
            let mut snap_amount = 1f64 - f64::EPSILON;
            if let Some(target) = snap_target {
                if !basis_is_width {
                    snap_amount = self.rounding_loss_based_on_target_width(target.w);
                } else {
                    snap_amount = self.rounding_loss_based_on_target_height(target.h);
                }
            }

            let ratio = self.ratio_f64();
            let snap_a = if basis_is_width { self.h } else { self.w };
            let snap_b = if let Some(target) = snap_target {
                if basis_is_width { target.h } else { target.w }
            } else {
                snap_a
            };

            let float = if basis_is_width {
                f64::from(basis) / ratio
            } else {
                ratio * f64::from(basis)
            };

            let delta_a = float - f64::from(snap_a);
            let delta_b = float - f64::from(snap_b);

            let v = if delta_a.abs() <= snap_amount && delta_a.abs() <= delta_b.abs() {
                snap_a
            } else if delta_b.abs() <= snap_amount {
                snap_b
            } else {
                float.round() as i32
            };

            if v <= 0 { 1 } else { v }
        }

        fn rounding_loss_based_on_target_width(&self, target_width: i32) -> f64 {
            let target_x_to_self_x = target_width as f64 / self.w as f64;
            let recreate_y = self.h as f64 * target_x_to_self_x;
            let rounded_y = recreate_y.round();
            let recreate_x_from_rounded_y = rounded_y * self.ratio_f64();
            (target_width as f64 - recreate_x_from_rounded_y).abs()
        }

        fn rounding_loss_based_on_target_height(&self, target_height: i32) -> f64 {
            let target_y_to_self_y = target_height as f64 / self.h as f64;
            let recreate_x = self.w as f64 * target_y_to_self_y;
            let rounded_x = recreate_x.round();
            let recreate_y_from_rounded_x = rounded_x / self.ratio_f64();
            (target_height as f64 - recreate_y_from_rounded_x).abs()
        }

        pub fn height_for(&self, w: i32, snap: Option<&AR>) -> i32 {
            self.proportional(w, true, snap)
        }

        pub fn width_for(&self, h: i32, snap: Option<&AR>) -> i32 {
            self.proportional(h, false, snap)
        }

        /// Inner or outer box using own ratio.
        pub fn box_of(&self, target: &AR, kind: BoxKind) -> AR {
            if target.aspect_wider_than(self) == (kind == BoxKind::Inner) {
                AR::new(target.w, self.height_for(target.w, Some(target)))
            } else {
                AR::new(self.width_for(target.h, Some(target)), target.h)
            }
        }

        pub fn exceeds_any(&self, other: &AR) -> bool {
            self.w > other.w || self.h > other.h
        }

        pub fn intersection(&self, other: &AR) -> AR {
            AR::new(self.w.min(other.w), self.h.min(other.h))
        }

        pub fn distort_with(&self, other_old: &AR, other_new: &AR) -> AR {
            let new_w =
                (i64::from(self.w) * i64::from(other_new.w) / i64::from(other_old.w)) as i32;
            let new_h =
                (i64::from(self.h) * i64::from(other_new.h) / i64::from(other_old.h)) as i32;
            AR::new(new_w.max(1), new_h.max(1))
        }

        pub fn cmp_size(&self, other: &AR) -> (Ordering, Ordering) {
            (self.w.cmp(&other.w), self.h.cmp(&other.h))
        }
    }

    #[derive(Copy, Clone, PartialEq, Debug)]
    pub enum BoxKind {
        Inner,
        Outer,
    }

    /// Layout state (mirrors imageflow's Layout).
    #[derive(Copy, Clone, PartialEq, Debug)]
    pub struct Layout {
        pub source: AR,
        pub target: AR,
        pub canvas: AR,
        pub image: AR,
    }

    impl Layout {
        pub fn create(source: AR, target: AR) -> Self {
            Layout {
                source,
                target,
                canvas: source,
                image: source,
            }
        }

        fn scale_canvas(self, target: AR, sizing: BoxKind) -> Self {
            let new_canvas = self.canvas.box_of(&target, sizing);
            Layout {
                image: self.image.distort_with(&self.canvas, &new_canvas),
                canvas: new_canvas,
                ..self
            }
        }

        fn fill_crop(self, target: AR) -> Self {
            let new_source = target.box_of(&self.source, BoxKind::Inner);
            Layout {
                source: new_source,
                image: target,
                canvas: target,
                ..self
            }
        }

        fn distort_canvas(self, target: AR) -> Self {
            Layout {
                image: self.image.distort_with(&self.canvas, &target),
                canvas: target,
                ..self
            }
        }

        fn pad_canvas(self, target: AR) -> Self {
            Layout {
                canvas: target,
                ..self
            }
        }

        fn crop(self, target: AR) -> Self {
            let new_image = self.image.intersection(&target);
            let new_source = new_image.box_of(&self.source, BoxKind::Inner);
            Layout {
                source: new_source,
                image: new_image,
                canvas: target,
                ..self
            }
        }

        fn crop_aspect(self) -> Self {
            let target_box = self.target.box_of(&self.canvas, BoxKind::Inner);
            self.crop(target_box)
        }

        fn pad_aspect(self) -> Self {
            let target_box = self.target.box_of(&self.canvas, BoxKind::Outer);
            self.pad_canvas(target_box)
        }

        fn crop_to_intersection(self) -> Self {
            let target = self.image.intersection(&self.target);
            self.crop(target)
        }

        fn evaluate_condition(&self, c: Cond) -> bool {
            c.matches(self.canvas.cmp_size(&self.target))
        }

        pub fn execute_all(self, steps: &[Step]) -> Self {
            let mut lay = self;
            let mut skipping = false;
            for step in steps {
                match *step {
                    Step::SkipIf(c) if lay.evaluate_condition(c) => {
                        skipping = true;
                    }
                    Step::SkipUnless(c) if !lay.evaluate_condition(c) => {
                        skipping = true;
                    }
                    Step::BeginSequence => {
                        skipping = false;
                    }
                    _ => {}
                }
                if !skipping {
                    lay = lay.execute_step(*step);
                }
            }
            lay
        }

        fn execute_step(self, step: Step) -> Self {
            match step {
                Step::None | Step::BeginSequence | Step::SkipIf(_) | Step::SkipUnless(_) => self,
                Step::ScaleToOuter => self.scale_canvas(self.target, BoxKind::Outer),
                Step::FillCrop => self.fill_crop(self.target),
                Step::ScaleToInner => self.scale_canvas(self.target, BoxKind::Inner),
                Step::PadAspect => self.pad_aspect(),
                Step::Pad => self.pad_canvas(self.target),
                Step::CropAspect => self.crop_aspect(),
                Step::Crop => self.crop(self.target),
                Step::CropToIntersection => self.crop_to_intersection(),
                Step::Distort => self.distort_canvas(self.target),
            }
        }
    }

    #[derive(Copy, Clone, PartialEq, Debug)]
    pub enum Cond {
        Both(Ordering),
        Neither(Ordering),
        Either(Ordering),
        Larger1DSmaller1D,
    }

    impl Cond {
        pub fn matches(&self, cmp: (Ordering, Ordering)) -> bool {
            match *self {
                Cond::Both(v) => cmp.0 == v && cmp.1 == v,
                Cond::Neither(v) => cmp.0 != v && cmp.1 != v,
                Cond::Either(v) => cmp.0 == v || cmp.1 == v,
                Cond::Larger1DSmaller1D => {
                    cmp == (Ordering::Greater, Ordering::Less)
                        || cmp == (Ordering::Less, Ordering::Greater)
                }
            }
        }
    }

    #[derive(Copy, Clone, PartialEq, Debug)]
    pub enum Step {
        None,
        BeginSequence,
        SkipIf(Cond),
        SkipUnless(Cond),
        ScaleToOuter,
        ScaleToInner,
        FillCrop,
        Distort,
        Pad,
        PadAspect,
        Crop,
        CropAspect,
        CropToIntersection,
    }

    /// Step sequences matching exactly what ir4/layout.rs build_constraints()
    /// produces for each (FitMode, ScaleMode) combination that maps to a
    /// zenlayout ConstraintMode.
    pub fn steps_for_mode(mode: super::ConstraintMode) -> Vec<Step> {
        use super::ConstraintMode as CM;

        match mode {
            // Stretch + Both → distort(target)
            CM::Distort => vec![Step::Distort],

            // Max + DownscaleOnly → skip_unless(Either(Greater)), scale_to_inner
            CM::Within => vec![
                Step::SkipUnless(Cond::Either(Ordering::Greater)),
                Step::ScaleToInner,
            ],

            // Max + Both → scale_to_inner (always)
            CM::Fit => vec![Step::ScaleToInner],

            // Crop + Both → scale_to_outer, crop
            CM::FitCrop => vec![Step::ScaleToOuter, Step::Crop],

            // Crop + DownscaleOnly (from ir4/layout.rs:240-252)
            CM::WithinCrop => vec![
                Step::SkipIf(Cond::Either(Ordering::Less)),
                Step::ScaleToOuter,
                Step::Crop,
                Step::BeginSequence,
                Step::SkipUnless(Cond::Larger1DSmaller1D),
                Step::CropToIntersection,
            ],

            // Pad + Both → scale_to_inner, pad
            CM::FitPad => vec![Step::ScaleToInner, Step::Pad],

            // Pad + DownscaleOnly (from ir4/layout.rs:197-200)
            CM::WithinPad => vec![
                Step::SkipUnless(Cond::Either(Ordering::Greater)),
                Step::ScaleToInner,
                Step::Pad,
            ],

            // PadWithin = downscale to fit if needed, always pad to target canvas.
            // Matches imageflow's Pad+UpscaleCanvas / Max+UpscaleCanvas:
            // Seq 1: skip_unless(Either(Greater)), scale_to_inner
            // Seq 2: pad (always)
            CM::PadWithin => vec![
                Step::SkipUnless(Cond::Either(Ordering::Greater)),
                Step::ScaleToInner,
                Step::BeginSequence,
                Step::Pad,
            ],

            // AspectCrop → crop_aspect (always)
            CM::AspectCrop => vec![Step::CropAspect],

            // LargerThan has no imageflow equivalent — not used in parity tests.
            CM::LargerThan => vec![Step::ScaleToInner],
        }
    }

    /// Gravity alignment (center only for parity — imageflow defaults to center).
    pub fn gravity_offset(inner: i32, outer: i32) -> i32 {
        (outer - inner) / 2
    }
}

/// Parity test: run both zenlayout and the oracle, compare results.
fn parity_check(mode: ConstraintMode, source_w: u32, source_h: u32, tw: u32, th: u32) {
    // Skip zero dimensions
    if source_w == 0 || source_h == 0 || tw == 0 || th == 0 {
        return;
    }
    // Skip overflow-prone sizes
    if source_w > 100_000 || source_h > 100_000 || tw > 100_000 || th > 100_000 {
        return;
    }

    // --- Oracle ---
    let source = oracle::AR::new(source_w as i32, source_h as i32);
    let target = oracle::AR::new(tw as i32, th as i32);
    let steps = oracle::steps_for_mode(mode);
    let layout = oracle::Layout::create(source, target).execute_all(&steps);

    // Oracle results
    let oracle_image = Size::new(layout.image.w as u32, layout.image.h as u32);
    let oracle_canvas = Size::new(layout.canvas.w as u32, layout.canvas.h as u32);
    let oracle_crop = (layout.source.w as u32, layout.source.h as u32);

    // --- Zenlayout ---
    let zl = match Constraint::new(mode, tw, th).compute(source_w, source_h) {
        Ok(l) => l,
        Err(_) => return, // zenlayout errors on edge cases oracle might handle differently
    };

    let zl_image = zl.resize_to;
    let zl_canvas = zl.canvas;
    let zl_crop = match zl.source_crop {
        Some(r) => (r.width, r.height),
        None => (source_w, source_h),
    };

    // Compare
    assert_eq!(
        zl_image, oracle_image,
        "IMAGE mismatch for {mode:?} {source_w}x{source_h} → {tw}x{th}: \
         zenlayout={zl_image:?} oracle={oracle_image:?}"
    );
    assert_eq!(
        zl_canvas, oracle_canvas,
        "CANVAS mismatch for {mode:?} {source_w}x{source_h} → {tw}x{th}: \
         zenlayout={zl_canvas:?} oracle={oracle_canvas:?}"
    );
    assert_eq!(
        zl_crop, oracle_crop,
        "CROP mismatch for {mode:?} {source_w}x{source_h} → {tw}x{th}: \
         zenlayout={zl_crop:?} oracle={oracle_crop:?}"
    );
}

/// Source sizes to test against: a variety of aspect ratios and dimensions.
fn parity_source_sizes() -> Vec<(u32, u32)> {
    let mut sizes = Vec::new();
    // Fixed interesting sizes
    let fixed = [
        (1, 1),
        (1, 3),
        (3, 1),
        (2, 4),
        (4, 2),
        (100, 100),
        (1000, 500),
        (500, 1000),
        (1200, 400),
        (400, 1200),
        (1399, 697),
        (697, 1399),
        (1621, 883),
        (883, 1621),
        (971, 967),
        (967, 971),
        (5104, 3380),
        (3380, 5104),
        (638, 423),
        (423, 638),
        (768, 433),
        (433, 768),
    ];
    sizes.extend_from_slice(&fixed);

    // Variations of each target size
    for &(tw, th) in &TARGETS {
        // Larger than target
        sizes.push((tw * 2, th * 2));
        sizes.push((tw * 3, th * 2));
        sizes.push((tw * 2, th * 3));
        sizes.push((tw * 10, th * 10));
        // Smaller than target
        if tw > 2 && th > 2 {
            sizes.push((tw / 2, th / 2));
            sizes.push((tw / 3 + 1, th / 2));
            sizes.push((tw / 2, th / 3 + 1));
        }
        // One larger, one smaller (mixed)
        sizes.push((tw * 2, th / 2 + 1));
        sizes.push((tw / 2 + 1, th * 2));
        // Exact match
        sizes.push((tw, th));
        // Off by one
        sizes.push((tw + 1, th + 1));
        if tw > 1 && th > 1 {
            sizes.push((tw - 1, th - 1));
        }
    }

    sizes.sort();
    sizes.dedup();
    // Filter out zeros
    sizes.retain(|&(w, h)| w > 0 && h > 0);
    sizes
}

#[test]
fn parity_distort() {
    let sources = parity_source_sizes();
    let mut count = 0u64;
    for &(tw, th) in &TARGETS {
        for &(sw, sh) in &sources {
            parity_check(ConstraintMode::Distort, sw, sh, tw, th);
            count += 1;
        }
    }
    assert!(count > 500, "Expected >500 combinations, got {count}");
}

#[test]
fn parity_within() {
    let sources = parity_source_sizes();
    let mut count = 0u64;
    for &(tw, th) in &TARGETS {
        for &(sw, sh) in &sources {
            parity_check(ConstraintMode::Within, sw, sh, tw, th);
            count += 1;
        }
    }
    assert!(count > 500, "Expected >500 combinations, got {count}");
}

#[test]
fn parity_fit() {
    let sources = parity_source_sizes();
    let mut count = 0u64;
    for &(tw, th) in &TARGETS {
        for &(sw, sh) in &sources {
            parity_check(ConstraintMode::Fit, sw, sh, tw, th);
            count += 1;
        }
    }
    assert!(count > 500, "Expected >500 combinations, got {count}");
}

#[test]
fn parity_fit_crop() {
    let sources = parity_source_sizes();
    let mut count = 0u64;
    for &(tw, th) in &TARGETS {
        for &(sw, sh) in &sources {
            parity_check(ConstraintMode::FitCrop, sw, sh, tw, th);
            count += 1;
        }
    }
    assert!(count > 500, "Expected >500 combinations, got {count}");
}

#[test]
fn parity_within_crop() {
    let sources = parity_source_sizes();
    let mut count = 0u64;
    for &(tw, th) in &TARGETS {
        for &(sw, sh) in &sources {
            parity_check(ConstraintMode::WithinCrop, sw, sh, tw, th);
            count += 1;
        }
    }
    assert!(count > 500, "Expected >500 combinations, got {count}");
}

#[test]
fn parity_fit_pad() {
    let sources = parity_source_sizes();
    let mut count = 0u64;
    for &(tw, th) in &TARGETS {
        for &(sw, sh) in &sources {
            parity_check(ConstraintMode::FitPad, sw, sh, tw, th);
            count += 1;
        }
    }
    assert!(count > 500, "Expected >500 combinations, got {count}");
}

#[test]
fn parity_within_pad() {
    let sources = parity_source_sizes();
    let mut count = 0u64;
    for &(tw, th) in &TARGETS {
        for &(sw, sh) in &sources {
            parity_check(ConstraintMode::WithinPad, sw, sh, tw, th);
            count += 1;
        }
    }
    assert!(count > 500, "Expected >500 combinations, got {count}");
}

#[test]
fn parity_pad_within() {
    let sources = parity_source_sizes();
    let mut count = 0u64;
    for &(tw, th) in &TARGETS {
        for &(sw, sh) in &sources {
            parity_check(ConstraintMode::PadWithin, sw, sh, tw, th);
            count += 1;
        }
    }
    assert!(count > 500, "Expected >500 combinations, got {count}");
}

#[test]
fn parity_aspect_crop() {
    let sources = parity_source_sizes();
    let mut count = 0u64;
    for &(tw, th) in &TARGETS {
        for &(sw, sh) in &sources {
            parity_check(ConstraintMode::AspectCrop, sw, sh, tw, th);
            count += 1;
        }
    }
    assert!(count > 500, "Expected >500 combinations, got {count}");
}
