use super::*;
use crate::constraint::Gravity;

// ── Flips are self-inverse ───────────────────────────────────────

#[test]
fn decoder_applies_same_flip_twice_is_identity() {
    // User wants FlipH, decoder also applies FlipH → remaining = identity
    let commands = [Command::Flip(FlipAxis::Horizontal)];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();

    let offer = DecoderOffer {
        dimensions: Size::new(800, 600),
        crop_applied: None,
        orientation_applied: Orientation::FlipH,
    };
    let lp = finalize(&ideal, &req, &offer);
    assert_eq!(lp.remaining_orientation, Orientation::Identity);
}

// ── FitPad with decoder prescale ─────────────────────────────────

#[test]
fn fit_pad_with_prescaled_decoder() {
    let commands = [Command::Constrain(
        Constraint::new(ConstraintMode::FitPad, 400, 400).canvas_color(CanvasColor::white()),
    )];
    let (ideal, req) = compute_layout(&commands, 4000, 2000, None).unwrap();
    // Fit 4000×2000 into 400×400 → 400×200, canvas 400×400, placement (0,100)
    assert_eq!(ideal.layout.resize_to, Size::new(400, 200));
    assert_eq!(ideal.layout.canvas, Size::new(400, 400));
    assert_eq!(ideal.layout.placement, (0, 100));

    // Decoder prescales to 1000×500
    let offer = DecoderOffer {
        dimensions: Size::new(1000, 500),
        crop_applied: None,
        orientation_applied: Orientation::Identity,
    };
    let lp = finalize(&ideal, &req, &offer);

    assert_eq!(lp.resize_to, Size::new(400, 200));
    assert_eq!(lp.canvas, Size::new(400, 400));
    assert_eq!(lp.placement, (0, 100));
    assert!(!lp.resize_is_identity);
}

// ════════════════════════════════════════════════════════════════════
// Pipeline builder API
// ════════════════════════════════════════════════════════════════════

#[test]
fn pipeline_basic_fit() {
    let (ideal, _) = Pipeline::new(800, 600).fit(400, 300).plan().unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(400, 300));
}

#[test]
fn pipeline_within() {
    let (ideal, _) = Pipeline::new(200, 100).within(400, 300).plan().unwrap();
    // Source smaller than target → no upscale
    assert_eq!(ideal.layout.resize_to, Size::new(200, 100));
}

#[test]
fn pipeline_orient_then_fit() {
    let (ideal, _) = Pipeline::new(800, 600)
        .auto_orient(6) // Rotate90
        .fit(300, 300)
        .plan()
        .unwrap();
    // 800×600 → oriented 600×800 → fit 300×300 → 225×300
    assert_eq!(ideal.layout.resize_to, Size::new(225, 300));
}

#[test]
fn pipeline_matches_command_api() {
    // Same operation via both APIs should produce identical results
    let commands = [
        Command::AutoOrient(6),
        Command::Crop(SourceCrop::pixels(50, 50, 400, 600)),
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 200, 200)),
    ];
    let (ideal_cmd, req_cmd) = compute_layout(&commands, 800, 600, None).unwrap();

    let (ideal_pipe, req_pipe) = Pipeline::new(800, 600)
        .auto_orient(6)
        .crop_pixels(50, 50, 400, 600)
        .fit(200, 200)
        .plan()
        .unwrap();

    assert_eq!(ideal_cmd.orientation, ideal_pipe.orientation);
    assert_eq!(ideal_cmd.layout, ideal_pipe.layout);
    assert_eq!(ideal_cmd.source_crop, ideal_pipe.source_crop);
    assert_eq!(req_cmd, req_pipe);
}

#[test]
fn pipeline_stacked_rotations() {
    let (ideal, _) = Pipeline::new(800, 600)
        .auto_orient(6) // Rotate90
        .rotate_90() // +90 = 180 total
        .plan()
        .unwrap();
    assert_eq!(ideal.orientation, Orientation::Rotate180);
    assert_eq!(ideal.layout.resize_to, Size::new(800, 600));
}

#[test]
fn pipeline_flip_h_and_v() {
    let (ideal, _) = Pipeline::new(800, 600).flip_h().flip_v().plan().unwrap();
    // FlipH then FlipV = Rotate180
    assert_eq!(ideal.orientation, Orientation::Rotate180);
}

#[test]
fn pipeline_crop_percent() {
    let (ideal, _) = Pipeline::new(1000, 1000)
        .crop_percent(0.1, 0.1, 0.8, 0.8)
        .plan()
        .unwrap();
    let crop = ideal.layout.source_crop.unwrap();
    assert_eq!(crop, Rect::new(100, 100, 800, 800));
}

#[test]
fn pipeline_fit_crop() {
    let (ideal, _) = Pipeline::new(1000, 500).fit_crop(400, 400).plan().unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(400, 400));
    assert!(ideal.layout.source_crop.is_some());
}

#[test]
fn pipeline_fit_pad() {
    let (ideal, _) = Pipeline::new(1000, 500).fit_pad(400, 400).plan().unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(400, 200));
    assert_eq!(ideal.layout.canvas, Size::new(400, 400));
}

#[test]
fn pipeline_distort() {
    let (ideal, _) = Pipeline::new(800, 600).distort(100, 100).plan().unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(100, 100));
}

#[test]
fn pipeline_aspect_crop() {
    let (ideal, _) = Pipeline::new(1000, 500)
        .aspect_crop(400, 400)
        .plan()
        .unwrap();
    // Crop to 1:1 aspect, no scaling
    let crop = ideal.layout.source_crop.unwrap();
    assert_eq!(crop.width, crop.height);
    assert_eq!(ideal.layout.resize_to, Size::new(crop.width, crop.height));
}

#[test]
fn pipeline_pad_uniform() {
    let (ideal, _) = Pipeline::new(400, 300)
        .pad_uniform(10, CanvasColor::white())
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(400, 300));
    assert_eq!(ideal.layout.canvas, Size::new(420, 320));
}

#[test]
fn pipeline_pad_asymmetric() {
    let (ideal, _) = Pipeline::new(400, 300)
        .pad_sides(5, 10, 15, 20, CanvasColor::black())
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(430, 320)); // 400+10+20, 300+5+15
    assert_eq!(ideal.layout.placement, (20, 5));
}

#[test]
fn pipeline_constrain_with_gravity() {
    let (ideal, _) = Pipeline::new(1000, 500)
        .constrain(
            Constraint::new(ConstraintMode::FitPad, 400, 400)
                .gravity(Gravity::Percentage(0.0, 0.0))
                .canvas_color(CanvasColor::white()),
        )
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(400, 200));
    assert_eq!(ideal.layout.canvas, Size::new(400, 400));
    assert_eq!(ideal.layout.placement, (0, 0)); // top-left gravity
}

#[test]
fn pipeline_full_roundtrip() {
    // End-to-end: build pipeline, plan, finalize with full_decode
    let (ideal, req) = Pipeline::new(4000, 3000)
        .auto_orient(6)
        .crop_pixels(100, 100, 2000, 2500)
        .within(800, 800)
        .pad_uniform(5, CanvasColor::black())
        .plan()
        .unwrap();

    let lp = ideal.finalize(&req, &DecoderOffer::full_decode(4000, 3000));
    assert_eq!(lp.remaining_orientation, Orientation::Rotate90);
    assert!(lp.trim.is_some());
    assert!(!lp.resize_is_identity);
    // Canvas should be resize_to + 10 each dim
    assert_eq!(lp.canvas.width, lp.resize_to.width + 10);
    assert_eq!(lp.canvas.height, lp.resize_to.height + 10);
}

#[test]
fn pipeline_zero_source_rejected() {
    assert!(Pipeline::new(0, 600).fit(100, 100).plan().is_err());
    assert!(Pipeline::new(800, 0).fit(100, 100).plan().is_err());
}

#[test]
fn pipeline_last_constraint_wins() {
    let (ideal, _) = Pipeline::new(800, 600)
        .fit(200, 200)
        .within(100, 100) // replaces fit
        .plan()
        .unwrap();
    // Within 100×100 on 800×600: source is larger → downscale to 100×75
    assert_eq!(ideal.layout.resize_to, Size::new(100, 75));
}

#[test]
fn pipeline_last_crop_wins() {
    let (ideal, _) = Pipeline::new(800, 600)
        .crop_pixels(0, 0, 100, 100)
        .crop_pixels(200, 200, 50, 50) // replaces first crop
        .plan()
        .unwrap();
    let crop = ideal.source_crop.unwrap();
    assert_eq!(crop, Rect::new(200, 200, 50, 50));
}

#[test]
fn pipeline_within_crop() {
    let (ideal, _) = Pipeline::new(1000, 500)
        .within_crop(400, 400)
        .plan()
        .unwrap();
    // Source larger → crop to aspect + downscale
    assert_eq!(ideal.layout.resize_to, Size::new(400, 400));
    assert!(ideal.layout.source_crop.is_some());
}

#[test]
fn pipeline_within_pad() {
    let (ideal, _) = Pipeline::new(200, 100).within_pad(400, 300).plan().unwrap();
    // Source fits within target → identity (imageflow behavior)
    assert_eq!(ideal.layout.resize_to, Size::new(200, 100));
    assert_eq!(ideal.layout.canvas, Size::new(200, 100));
}

#[test]
fn pipeline_rotate_270() {
    let (ideal, _) = Pipeline::new(800, 600).rotate_270().plan().unwrap();
    assert_eq!(ideal.orientation, Orientation::Rotate270);
    assert_eq!(ideal.layout.resize_to, Size::new(600, 800));
}

#[test]
fn pipeline_rotate_180() {
    let (ideal, _) = Pipeline::new(800, 600).rotate_180().plan().unwrap();
    assert_eq!(ideal.orientation, Orientation::Rotate180);
    assert_eq!(ideal.layout.resize_to, Size::new(800, 600));
}

// ════════════════════════════════════════════════════════════════════
// Secondary plane / gain map tests
// ════════════════════════════════════════════════════════════════════

#[test]
fn secondary_no_crop_quarter_scale() {
    // SDR: 4000×3000, gain map: 1000×750 (exactly 1/4)
    let (sdr, _) = Pipeline::new(4000, 3000).fit(800, 600).plan().unwrap();
    let (gm, gm_req) = sdr.derive_secondary(Size::new(4000, 3000), Size::new(1000, 750), None);

    assert_eq!(gm.orientation, sdr.orientation);
    assert!(gm.source_crop.is_none()); // no crop → no crop
    assert!(gm_req.crop.is_none());
    // Auto target: 800×600 * 0.25 = 200×150
    assert_eq!(gm.layout.resize_to, Size::new(200, 150));
}

#[test]
fn secondary_no_crop_explicit_target() {
    let (sdr, _) = Pipeline::new(4000, 3000).fit(800, 600).plan().unwrap();
    let (gm, _) = sdr.derive_secondary(
        Size::new(4000, 3000),
        Size::new(1000, 750),
        Some(Size::new(800, 600)),
    );

    // Explicit target: gain map rendered at full SDR size
    assert_eq!(gm.layout.resize_to, Size::new(800, 600));
}

#[test]
fn secondary_crop_scales_to_quarter() {
    // SDR crop (100,100,200,200) → gain map at 1/4 → (25,25,50,50)
    let (sdr, _) = Pipeline::new(4000, 3000)
        .crop_pixels(100, 100, 200, 200)
        .plan()
        .unwrap();

    let (gm, gm_req) = sdr.derive_secondary(Size::new(4000, 3000), Size::new(1000, 750), None);

    let crop = gm_req.crop.unwrap();
    assert_eq!(crop, Rect::new(25, 25, 50, 50));
    assert_eq!(gm.source_crop, gm_req.crop);
}

#[test]
fn secondary_crop_rounds_outward() {
    // SDR crop (103,47,200,200). At 1/4:
    //   x: floor(103*0.25) = floor(25.75) = 25
    //   y: floor(47*0.25) = floor(11.75) = 11
    //   x1: ceil(303*0.25) = ceil(75.75) = 76 → w = 76-25 = 51
    //   y1: ceil(247*0.25) = ceil(61.75) = 62 → h = 62-11 = 51
    let (sdr, _) = Pipeline::new(4000, 3000)
        .crop_pixels(103, 47, 200, 200)
        .plan()
        .unwrap();

    let (_, gm_req) = sdr.derive_secondary(Size::new(4000, 3000), Size::new(1000, 750), None);
    let crop = gm_req.crop.unwrap();

    assert_eq!(crop.x, 25);
    assert_eq!(crop.y, 11);
    assert_eq!(crop.width, 51); // rounds outward
    assert_eq!(crop.height, 51);
}

#[test]
fn secondary_orientation_preserved() {
    let (sdr, _) = Pipeline::new(4000, 3000)
        .auto_orient(6) // Rotate90
        .fit(800, 800)
        .plan()
        .unwrap();

    let (gm, gm_req) = sdr.derive_secondary(Size::new(4000, 3000), Size::new(1000, 750), None);

    assert_eq!(gm.orientation, Orientation::Rotate90);
    assert_eq!(gm_req.orientation, Orientation::Rotate90);
    // Oriented secondary: 750×1000 (rotated)
    assert_eq!(gm.layout.source, Size::new(750, 1000));
}

#[test]
fn secondary_crop_with_orientation() {
    // SDR: 4000×3000, rotate 90° → oriented 3000×4000
    // Crop 100,100,2000,2000 in oriented space
    let (sdr, sdr_req) = Pipeline::new(4000, 3000)
        .auto_orient(6)
        .crop_pixels(100, 100, 2000, 2000)
        .fit(500, 500)
        .plan()
        .unwrap();

    let (_gm, gm_req) = sdr.derive_secondary(Size::new(4000, 3000), Size::new(1000, 750), None);

    // Both should have crops in source (pre-orient) space
    assert!(sdr_req.crop.is_some());
    assert!(gm_req.crop.is_some());

    // The gain map crop should be roughly 1/4 of the SDR crop
    let sdr_crop = sdr_req.crop.unwrap();
    let gm_crop = gm_req.crop.unwrap();

    // Spatial coverage should be at least as large (round-outward)
    let sdr_right = sdr_crop.x + sdr_crop.width;
    let sdr_bottom = sdr_crop.y + sdr_crop.height;
    let gm_right = gm_crop.x + gm_crop.width;
    let gm_bottom = gm_crop.y + gm_crop.height;

    // Gain map crop scaled back up should encompass SDR crop
    assert!(gm_crop.x as f64 * 4.0 <= sdr_crop.x as f64 + 0.01);
    assert!(gm_crop.y as f64 * 4.0 <= sdr_crop.y as f64 + 0.01);
    assert!(gm_right as f64 * 4.0 >= sdr_right as f64 - 0.01);
    assert!(gm_bottom as f64 * 4.0 >= sdr_bottom as f64 - 0.01);
}

#[test]
fn secondary_finalize_both_full_decode() {
    // Both decoders do nothing — both finalize independently
    let (sdr, sdr_req) = Pipeline::new(4000, 3000)
        .auto_orient(6)
        .crop_pixels(100, 100, 2000, 2000)
        .fit(500, 500)
        .plan()
        .unwrap();

    let (gm, gm_req) = sdr.derive_secondary(Size::new(4000, 3000), Size::new(1000, 750), None);

    let sdr_plan = sdr.finalize(&sdr_req, &DecoderOffer::full_decode(4000, 3000));
    let gm_plan = gm.finalize(&gm_req, &DecoderOffer::full_decode(1000, 750));

    // Both should need the same remaining orientation
    assert_eq!(sdr_plan.remaining_orientation, Orientation::Rotate90);
    assert_eq!(gm_plan.remaining_orientation, Orientation::Rotate90);

    // Both need trim (decoder didn't crop)
    assert!(sdr_plan.trim.is_some());
    assert!(gm_plan.trim.is_some());

    // Neither is identity (both need resize)
    assert!(!sdr_plan.resize_is_identity);
    assert!(!gm_plan.resize_is_identity);
}

#[test]
fn secondary_finalize_decoders_differ() {
    // SDR decoder: handles orientation + crop
    // Gain map decoder: does nothing (full decode)
    let (sdr, sdr_req) = Pipeline::new(4000, 3000)
        .auto_orient(6)
        .crop_pixels(100, 100, 2000, 2000)
        .fit(500, 500)
        .plan()
        .unwrap();

    let (gm, gm_req) = sdr.derive_secondary(Size::new(4000, 3000), Size::new(1000, 750), None);

    // SDR decoder handles everything
    let sdr_offer = DecoderOffer {
        dimensions: Size::new(2000, 2000),
        crop_applied: sdr_req.crop,
        orientation_applied: Orientation::Rotate90,
    };
    let sdr_plan = sdr.finalize(&sdr_req, &sdr_offer);

    // Gain map decoder does nothing
    let gm_offer = DecoderOffer::full_decode(1000, 750);
    let gm_plan = gm.finalize(&gm_req, &gm_offer);

    // SDR: decoder did everything → no trim, no remaining orient
    assert!(sdr_plan.trim.is_none());
    assert_eq!(sdr_plan.remaining_orientation, Orientation::Identity);

    // Gain map: decoder did nothing → trim + orient remain
    assert!(gm_plan.trim.is_some());
    assert_eq!(gm_plan.remaining_orientation, Orientation::Rotate90);

    // But both produce spatially-locked output (same orientation effect)
}

#[test]
fn secondary_finalize_gain_map_has_own_mcu_grid() {
    // SDR crop (100,100,200,200), gain map at 1/4 scale
    // SDR decoder: MCU-aligns to (96,96,208,208) → output 208×208
    // GM decoder: MCU-aligns to (24,24,56,56) → output 56×56
    // (GM crop was (25,25,50,50) but decoder aligned differently)
    let (sdr, sdr_req) = Pipeline::new(800, 600)
        .crop_pixels(100, 100, 200, 200)
        .plan()
        .unwrap();

    let (gm, gm_req) = sdr.derive_secondary(Size::new(800, 600), Size::new(200, 150), None);
    let gm_crop_requested = gm_req.crop.unwrap();

    // SDR decoder: MCU-aligned
    let sdr_offer = DecoderOffer {
        dimensions: Size::new(208, 208),
        crop_applied: Some(Rect::new(96, 96, 208, 208)),
        orientation_applied: Orientation::Identity,
    };
    let sdr_plan = sdr.finalize(&sdr_req, &sdr_offer);

    // GM decoder: different MCU alignment
    let gm_offer = DecoderOffer {
        dimensions: Size::new(56, 56),
        crop_applied: Some(Rect::new(24, 24, 56, 56)),
        orientation_applied: Orientation::Identity,
    };
    let gm_plan = gm.finalize(&gm_req, &gm_offer);

    // SDR trim: offset within decoder output
    let sdr_trim = sdr_plan.trim.unwrap();
    assert_eq!(sdr_trim.x, 4); // 100 - 96
    assert_eq!(sdr_trim.y, 4);
    assert_eq!(sdr_trim.width, 200);
    assert_eq!(sdr_trim.height, 200);

    // GM trim: offset within its decoder output
    let gm_trim = gm_plan.trim.unwrap();
    let expected_dx = gm_crop_requested.x - 24; // requested.x - applied.x
    let expected_dy = gm_crop_requested.y - 24;
    assert_eq!(gm_trim.x, expected_dx);
    assert_eq!(gm_trim.y, expected_dy);
    assert_eq!(gm_trim.width, gm_crop_requested.width);
    assert_eq!(gm_trim.height, gm_crop_requested.height);

    // Both independently correct despite different MCU grids
    assert!(sdr_plan.resize_is_identity);
    assert!(gm_plan.resize_is_identity);
}

#[test]
fn secondary_no_padding() {
    let (sdr, _) = Pipeline::new(800, 600)
        .fit_pad(400, 400)
        .pad_uniform(10, CanvasColor::white())
        .plan()
        .unwrap();

    // SDR has padding
    assert!(sdr.padding.is_some());
    assert_eq!(sdr.layout.canvas, Size::new(420, 420)); // 400+20 from explicit pad

    let (gm, _) = sdr.derive_secondary(Size::new(800, 600), Size::new(200, 150), None);

    // Gain map: no padding
    assert!(gm.padding.is_none());
    assert_eq!(gm.layout.canvas, gm.layout.resize_to);
}

#[test]
fn secondary_non_integer_scale() {
    // SDR: 1920×1080, gain map: 480×270 (exactly 1/4)
    // Crop at (100,50,500,300): y0=floor(50*0.25)=12, y1=ceil(350*0.25)=88 → h=76
    // Round-outward because 50/4=12.5 doesn't divide cleanly
    let (sdr, _) = Pipeline::new(1920, 1080)
        .crop_pixels(100, 50, 500, 300)
        .plan()
        .unwrap();

    let (_, gm_req) = sdr.derive_secondary(Size::new(1920, 1080), Size::new(480, 270), None);
    let crop = gm_req.crop.unwrap();
    assert_eq!(crop, Rect::new(25, 12, 125, 76));
}

#[test]
fn secondary_odd_ratio() {
    // SDR: 1000×1000, gain map: 333×333 (1/3.003 — not clean)
    // Crop (100,100,600,600) → scaled: floor(33.3)=33, ceil(233.1)=234 → w=201
    let (sdr, _) = Pipeline::new(1000, 1000)
        .crop_pixels(100, 100, 600, 600)
        .plan()
        .unwrap();

    let (_, gm_req) = sdr.derive_secondary(Size::new(1000, 1000), Size::new(333, 333), None);
    let crop = gm_req.crop.unwrap();

    // Round outward: origin floors, far edge ceils
    let scale: f64 = 333.0 / 1000.0;
    let x0 = (100.0_f64 * scale).floor() as u32;
    let y0 = (100.0_f64 * scale).floor() as u32;
    let x1 = (700.0_f64 * scale).ceil() as u32;
    let y1 = (700.0_f64 * scale).ceil() as u32;
    assert_eq!(crop.x, x0);
    assert_eq!(crop.y, y0);
    assert_eq!(crop.width, x1 - x0);
    assert_eq!(crop.height, y1 - y0);

    // Verify outward: scaled back up should encompass original
    assert!(crop.x as f64 / scale <= 100.0 + 0.01);
    assert!((crop.x + crop.width) as f64 / scale >= 700.0 - 0.01);
}

#[test]
fn secondary_crop_at_edge_clamped() {
    // SDR crop near right edge: (3800,2800,200,200) in 4000×3000
    // GM at 1/4: (950,700,50,50) — right at the edge of 1000×750
    let (sdr, _) = Pipeline::new(4000, 3000)
        .crop_pixels(3800, 2800, 200, 200)
        .plan()
        .unwrap();

    let (_, gm_req) = sdr.derive_secondary(Size::new(4000, 3000), Size::new(1000, 750), None);
    let crop = gm_req.crop.unwrap();

    // Should be clamped to gain map bounds
    assert!(crop.x + crop.width <= 1000);
    assert!(crop.y + crop.height <= 750);
}

#[test]
fn secondary_passthrough_no_commands() {
    let (sdr, _) = Pipeline::new(800, 600).plan().unwrap();
    let (gm, gm_req) = sdr.derive_secondary(Size::new(800, 600), Size::new(200, 150), None);

    assert!(gm.source_crop.is_none());
    assert!(gm_req.crop.is_none());
    assert_eq!(gm.orientation, Orientation::Identity);
    assert_eq!(gm.layout.resize_to, Size::new(200, 150));
    assert_eq!(gm.layout.source, Size::new(200, 150));
}

#[test]
fn secondary_lossless_path() {
    // Both SDR and gain map do rotate+crop, both decoders handle it
    let (sdr, sdr_req) = Pipeline::new(4000, 3000)
        .auto_orient(6)
        .crop_pixels(0, 0, 1000, 1500)
        .plan()
        .unwrap();

    let (gm, gm_req) = sdr.derive_secondary(Size::new(4000, 3000), Size::new(1000, 750), None);

    // SDR decoder handles everything
    let sdr_offer = DecoderOffer {
        dimensions: Size::new(1000, 1500),
        crop_applied: sdr_req.crop,
        orientation_applied: Orientation::Rotate90,
    };
    let sdr_plan = sdr.finalize(&sdr_req, &sdr_offer);
    assert!(sdr_plan.resize_is_identity);
    assert_eq!(sdr_plan.remaining_orientation, Orientation::Identity);

    // GM decoder handles everything too
    let gm_offer = DecoderOffer {
        dimensions: Size::new(gm.layout.resize_to.width, gm.layout.resize_to.height),
        crop_applied: gm_req.crop,
        orientation_applied: Orientation::Rotate90,
    };
    let gm_plan = gm.finalize(&gm_req, &gm_offer);
    assert!(gm_plan.resize_is_identity);
    assert_eq!(gm_plan.remaining_orientation, Orientation::Identity);
}

#[test]
fn secondary_all_8_orientations() {
    for exif in 1..=8u8 {
        let (sdr, _) = Pipeline::new(800, 600).auto_orient(exif).plan().unwrap();
        let (gm, gm_req) = sdr.derive_secondary(Size::new(800, 600), Size::new(200, 150), None);

        assert_eq!(
            gm.orientation,
            Orientation::from_exif(exif).unwrap(),
            "EXIF {exif}"
        );
        assert_eq!(gm_req.orientation, gm.orientation);

        // Oriented dims should match
        let expected = Orientation::from_exif(exif)
            .unwrap()
            .transform_dimensions(200, 150);
        assert_eq!(gm.layout.source, expected, "EXIF {exif} oriented dims");
    }
}

// ── OutputLimits ────────────────────────────────────────────

#[test]
fn limits_max_caps_canvas() {
    // Fit 100×100 into 2000×2000 → resize_to=2000×2000
    // Max 500×500 should cap to 500×500
    let (ideal, _) = Pipeline::new(100, 100)
        .fit(2000, 2000)
        .output_limits(OutputLimits {
            max: Some(Size::new(500, 500)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert!(ideal.layout.resize_to.width <= 500);
    assert!(ideal.layout.resize_to.height <= 500);
    assert!(ideal.layout.canvas.width <= 500);
    assert!(ideal.layout.canvas.height <= 500);
}

#[test]
fn limits_max_preserves_aspect() {
    // 1000×500 fit to 2000×1000 → resize_to=2000×1000
    // Max 600×600 → should scale to 600×300 (2:1 aspect preserved)
    let (ideal, _) = Pipeline::new(1000, 500)
        .fit(2000, 1000)
        .output_limits(OutputLimits {
            max: Some(Size::new(600, 600)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(600, 300));
    assert_eq!(ideal.layout.canvas, Size::new(600, 300));
}

#[test]
fn limits_max_scales_padded_canvas() {
    // FitPad(400, 400) on 800×600 → resize_to=(400,300), canvas=(400,400)
    // Max 200×200 → scale by 0.5 → resize_to=(200,150), canvas=(200,200)
    let (ideal, _) = Pipeline::new(800, 600)
        .fit_pad(400, 400)
        .output_limits(OutputLimits {
            max: Some(Size::new(200, 200)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert!(ideal.layout.canvas.width <= 200);
    assert!(ideal.layout.canvas.height <= 200);
    assert_eq!(ideal.layout.resize_to, Size::new(200, 150));
    assert_eq!(ideal.layout.canvas, Size::new(200, 200));
}

#[test]
fn limits_max_noop_when_within() {
    // Already within max → no change
    let (ideal, _) = Pipeline::new(800, 600)
        .fit(400, 300)
        .output_limits(OutputLimits {
            max: Some(Size::new(1000, 1000)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(400, 300));
}

#[test]
fn limits_min_scales_up() {
    // 1000×1000 within 50×50 → resize_to=50×50 (no upscale)
    // Wait, Within doesn't upscale. Use Within so we get small output.
    let (ideal, _) = Pipeline::new(100, 100)
        .within(50, 50)
        .output_limits(OutputLimits {
            min: Some(Size::new(200, 200)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    // Min should push resize_to up to at least 200 on the smaller axis
    assert!(ideal.layout.resize_to.width >= 200);
    assert!(ideal.layout.resize_to.height >= 200);
}

#[test]
fn limits_min_preserves_aspect() {
    // 1000×500 within 100×50 → resize_to=100×50
    // Min (200, 200) → scale = max(200/100, 200/50) = 4 → 400×200
    let (ideal, _) = Pipeline::new(1000, 500)
        .within(100, 50)
        .output_limits(OutputLimits {
            min: Some(Size::new(200, 200)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(400, 200));
}

#[test]
fn limits_max_wins_over_min() {
    // min=500×500, max=200×200 → max wins
    let (ideal, _) = Pipeline::new(1000, 1000)
        .within(100, 100)
        .output_limits(OutputLimits {
            max: Some(Size::new(200, 200)),
            min: Some(Size::new(500, 500)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert!(ideal.layout.resize_to.width <= 200);
    assert!(ideal.layout.resize_to.height <= 200);
    assert!(ideal.layout.canvas.width <= 200);
    assert!(ideal.layout.canvas.height <= 200);
}

#[test]
fn limits_align_snaps_down() {
    // 1000×667 fit to 1000×667 → resize_to=1000×667
    // Align 16 → 992×656
    let (ideal, _) = Pipeline::new(1000, 667)
        .fit(1000, 667)
        .output_limits(OutputLimits {
            align: Some(Align::Crop(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to.width % 16, 0);
    assert_eq!(ideal.layout.resize_to.height % 16, 0);
    assert_eq!(ideal.layout.resize_to, Size::new(992, 656));
}

#[test]
fn limits_align_mod2_for_video() {
    // 801×601 → align 2 → 800×600
    let (ideal, _) = Pipeline::new(801, 601)
        .fit(801, 601)
        .output_limits(OutputLimits {
            align: Some(Align::Crop(2, 2)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(800, 600));
}

#[test]
fn limits_align_preserves_padded_canvas() {
    // FitPad(400, 400) on 800×600 → resize_to=(400,300), canvas=(400,400)
    // Align 16: canvas already 400×400 (mod 16). No change.
    let (ideal, _) = Pipeline::new(800, 600)
        .fit_pad(400, 400)
        .output_limits(OutputLimits {
            align: Some(Align::Crop(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas.width % 16, 0);
    assert_eq!(ideal.layout.canvas.height % 16, 0);
    assert_eq!(ideal.layout.canvas, Size::new(400, 400));
    assert_eq!(ideal.layout.resize_to, Size::new(400, 300)); // unchanged
}

#[test]
fn limits_align_snaps_padded_canvas() {
    // FitPad(401, 401) on 800×600 → resize_to=(401,301), canvas=(401,401)
    // Align 16: canvas → 400×400, resize_to stays 401→clamped to 400, 301 stays
    let (ideal, _) = Pipeline::new(800, 600)
        .fit_pad(401, 401)
        .output_limits(OutputLimits {
            align: Some(Align::Crop(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas.width % 16, 0);
    assert_eq!(ideal.layout.canvas.height % 16, 0);
    // resize_to clamped to canvas
    assert!(ideal.layout.resize_to.width <= ideal.layout.canvas.width);
    assert!(ideal.layout.resize_to.height <= ideal.layout.canvas.height);
}

#[test]
fn limits_align_1_is_noop() {
    let (ideal, _) = Pipeline::new(801, 601)
        .fit(801, 601)
        .output_limits(OutputLimits {
            align: Some(Align::Crop(1, 1)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(801, 601));
}

#[test]
fn limits_all_three_combined() {
    // Start big: 100×100 fit to 10000×10000
    // Max 1920×1080, min 100×100, align 8
    let (ideal, _) = Pipeline::new(100, 100)
        .fit(10000, 10000)
        .output_limits(OutputLimits {
            max: Some(Size::new(1920, 1080)),
            min: Some(Size::new(100, 100)),
            align: Some(Align::Crop(8, 8)),
        })
        .plan()
        .unwrap();
    // Max caps to 1080×1080 (square, height constrains)
    assert!(ideal.layout.canvas.width <= 1920);
    assert!(ideal.layout.canvas.height <= 1080);
    // Align snaps canvas
    assert_eq!(ideal.layout.canvas.width % 8, 0);
    assert_eq!(ideal.layout.canvas.height % 8, 0);
    // Min satisfied (1080 > 100)
    assert!(ideal.layout.canvas.width >= 100);
}

#[test]
fn limits_max_with_explicit_pad() {
    // Fit(200, 200) on 400×400 + pad 50 all → resize=200×200, canvas=300×300
    // Max 250×250 → scale by 250/300 ≈ 0.833
    let (ideal, _) = Pipeline::new(400, 400)
        .fit(200, 200)
        .pad_uniform(50, CanvasColor::white())
        .output_limits(OutputLimits {
            max: Some(Size::new(250, 250)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert!(ideal.layout.canvas.width <= 250);
    assert!(ideal.layout.canvas.height <= 250);
}

#[test]
fn limits_default_is_noop() {
    // Default OutputLimits (all None) should be identity
    let (a, _) = Pipeline::new(800, 600).fit(400, 300).plan().unwrap();
    let (b, _) = Pipeline::new(800, 600)
        .fit(400, 300)
        .output_limits(OutputLimits::default())
        .plan()
        .unwrap();
    assert_eq!(a.layout, b.layout);
}

#[test]
fn limits_tiny_image_align_doesnt_zero() {
    // 3×3 image, align 16 → canvas snaps to 16×16, resize_to stays 3×3
    let (ideal, _) = Pipeline::new(3, 3)
        .fit(3, 3)
        .output_limits(OutputLimits {
            align: Some(Align::Crop(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(16, 16));
    assert_eq!(ideal.layout.resize_to, Size::new(3, 3));
}

// ── CanvasColor::Linear ─────────────────────────────────────────────

#[test]
fn canvas_color_linear_equality() {
    let a = CanvasColor::Linear {
        r: 1.0,
        g: 0.5,
        b: 0.0,
        a: 1.0,
    };
    let b = CanvasColor::Linear {
        r: 1.0,
        g: 0.5,
        b: 0.0,
        a: 1.0,
    };
    assert_eq!(a, b);
}

#[test]
fn canvas_color_linear_ne_srgb() {
    let linear = CanvasColor::Linear {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };
    let srgb = CanvasColor::white();
    assert_ne!(linear, srgb);
}

#[test]
fn canvas_color_linear_in_pipeline() {
    let (ideal, _) = Pipeline::new(800, 600)
        .fit_pad(400, 400)
        .pad_uniform(
            10,
            CanvasColor::Linear {
                r: 0.5,
                g: 0.5,
                b: 0.5,
                a: 1.0,
            },
        )
        .plan()
        .unwrap();
    assert!(matches!(
        ideal.layout.canvas_color,
        CanvasColor::Linear { .. }
    ));
}

// ── Align::Extend ───────────────────────────────────────────────────

#[test]
fn align_extend_rounds_up() {
    // 801×601, align extend 16 → canvas 816×608, content_size = (801, 601)
    let (ideal, _) = Pipeline::new(801, 601)
        .fit(801, 601)
        .output_limits(OutputLimits {
            align: Some(Align::Extend(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(816, 608));
    assert_eq!(ideal.content_size, Some(Size::new(801, 601)));
    assert_eq!(ideal.layout.placement, (0, 0));
    assert_eq!(ideal.layout.resize_to, Size::new(801, 601));
}

#[test]
fn align_extend_already_aligned_noop() {
    // 800×640, already mod-16 → no extension
    let (ideal, _) = Pipeline::new(800, 640)
        .fit(800, 640)
        .output_limits(OutputLimits {
            align: Some(Align::Extend(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(800, 640));
    assert_eq!(ideal.content_size, None);
}

#[test]
fn align_extend_mod2() {
    // 801×601, mod-2 → 802×602
    let (ideal, _) = Pipeline::new(801, 601)
        .fit(801, 601)
        .output_limits(OutputLimits {
            align: Some(Align::Extend(2, 2)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(802, 602));
    assert_eq!(ideal.content_size, Some(Size::new(801, 601)));
}

#[test]
fn align_extend_mcu_8() {
    // 100×100, MCU-8 → 104×104
    let (ideal, _) = Pipeline::new(100, 100)
        .fit(100, 100)
        .output_limits(OutputLimits {
            align: Some(Align::Extend(8, 8)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(104, 104));
    assert_eq!(ideal.content_size, Some(Size::new(100, 100)));
    assert_eq!(ideal.layout.resize_to, Size::new(100, 100));
}

#[test]
fn align_extend_with_pad() {
    // FitPad(400, 400) on 800×600 → canvas=400×400 (already mod-16)
    let (ideal, _) = Pipeline::new(800, 600)
        .fit_pad(400, 400)
        .output_limits(OutputLimits {
            align: Some(Align::Extend(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    // 400 is mod-16, so no extension
    assert_eq!(ideal.layout.canvas, Size::new(400, 400));
    assert_eq!(ideal.content_size, None);
}

#[test]
fn align_extend_with_unaligned_pad() {
    // FitPad(401, 401) → canvas=401×401, extend to 416×416
    let (ideal, _) = Pipeline::new(800, 600)
        .fit_pad(401, 401)
        .output_limits(OutputLimits {
            align: Some(Align::Extend(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(416, 416));
    assert_eq!(ideal.content_size, Some(Size::new(401, 401)));
    assert_eq!(ideal.layout.placement, (0, 0)); // moved to origin
}

#[test]
fn align_extend_finalize_carries_through() {
    // content_size passes through finalize
    let (ideal, req) = Pipeline::new(801, 601)
        .fit(801, 601)
        .output_limits(OutputLimits {
            align: Some(Align::Extend(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    let offer = DecoderOffer::full_decode(801, 601);
    let lp = ideal.finalize(&req, &offer);
    assert_eq!(lp.canvas, Size::new(816, 608));
    assert_eq!(lp.content_size, Some(Size::new(801, 601)));
}

#[test]
fn align_extend_max_then_extend() {
    // 4000×3000 fit to 4000×3000, max 1920×1080 → 1440×1080
    // Then extend mod-16: 1440 is mod-16, 1080 is not → 1440×1088
    let (ideal, _) = Pipeline::new(4000, 3000)
        .fit(4000, 3000)
        .output_limits(OutputLimits {
            max: Some(Size::new(1920, 1080)),
            align: Some(Align::Extend(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert!(ideal.layout.canvas.width % 16 == 0);
    assert!(ideal.layout.canvas.height % 16 == 0);
    // Max applied first, then extend only adds a few pixels
    assert!(ideal.layout.canvas.width <= 1920 + 15);
    assert!(ideal.layout.canvas.height <= 1080 + 15);
    if let Some(Size {
        width: cw,
        height: ch,
    }) = ideal.content_size
    {
        assert!(cw <= 1920);
        assert!(ch <= 1080);
    }
}
