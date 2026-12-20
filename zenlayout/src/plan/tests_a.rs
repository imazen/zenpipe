use super::*;

// ── No commands ──────────────────────────────────────────────────────

#[test]
fn empty_commands_passthrough() {
    let (ideal, req) = compute_layout(&[], 800, 600, None).unwrap();
    assert_eq!(ideal.orientation, Orientation::Identity);
    assert_eq!(ideal.layout.resize_to, Size::new(800, 600));
    assert_eq!(ideal.layout.canvas, Size::new(800, 600));
    assert!(ideal.source_crop.is_none());
    assert!(ideal.padding.is_none());
    assert!(req.crop.is_none());
    assert_eq!(req.target_size, Size::new(800, 600));
}

#[test]
fn zero_source_rejected() {
    assert!(compute_layout(&[], 0, 600, None).is_err());
    assert!(compute_layout(&[], 800, 0, None).is_err());
}

// ── Orientation only ─────────────────────────────────────────────────

#[test]
fn auto_orient_90_swaps_dims() {
    let commands = [Command::AutoOrient(6)]; // EXIF 6 = Rotate90
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    assert_eq!(ideal.orientation, Orientation::Rotate90);
    // Post-orientation: 800×600 rotated 90° → 600×800
    assert_eq!(ideal.layout.resize_to, Size::new(600, 800));
    assert_eq!(ideal.layout.canvas, Size::new(600, 800));
    assert_eq!(req.orientation, Orientation::Rotate90);
}

#[test]
fn auto_orient_180_preserves_dims() {
    let commands = [Command::AutoOrient(3)]; // EXIF 3 = Rotate180
    let (ideal, _) = compute_layout(&commands, 800, 600, None).unwrap();
    assert_eq!(ideal.orientation, Orientation::Rotate180);
    assert_eq!(ideal.layout.resize_to, Size::new(800, 600));
}

#[test]
fn stacked_orientation() {
    // EXIF 6 (Rotate90) + manual Rotate90 = Rotate180
    let commands = [Command::AutoOrient(6), Command::Rotate(Rotation::Rotate90)];
    let (ideal, _) = compute_layout(&commands, 800, 600, None).unwrap();
    assert_eq!(ideal.orientation, Orientation::Rotate180);
    // 180° doesn't swap: still 800×600
    assert_eq!(ideal.layout.resize_to, Size::new(800, 600));
}

#[test]
fn flip_horizontal() {
    let commands = [Command::Flip(FlipAxis::Horizontal)];
    let (ideal, _) = compute_layout(&commands, 800, 600, None).unwrap();
    assert_eq!(ideal.orientation, Orientation::FlipH);
    // FlipH doesn't change dimensions
    assert_eq!(ideal.layout.resize_to, Size::new(800, 600));
}

#[test]
fn invalid_exif_ignored() {
    let commands = [Command::AutoOrient(0), Command::AutoOrient(9)];
    let (ideal, _) = compute_layout(&commands, 800, 600, None).unwrap();
    assert_eq!(ideal.orientation, Orientation::Identity);
}

// ── Crop in oriented space ───────────────────────────────────────────

#[test]
fn crop_in_oriented_space() {
    // Rotate 90°: 800×600 → oriented 600×800
    // Crop 100,100,400,600 in oriented space
    let commands = [
        Command::AutoOrient(6),
        Command::Crop(SourceCrop::pixels(100, 100, 400, 600)),
    ];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();

    // Layout crop is in oriented space
    let layout_crop = ideal.layout.source_crop.unwrap();
    assert_eq!(layout_crop, Rect::new(100, 100, 400, 600));

    // Source crop is transformed back to source coordinates
    let source_crop = ideal.source_crop.unwrap();
    assert_eq!(source_crop, req.crop.unwrap());
    // Verify dimensions make sense — rotated rect should have swapped w/h
    assert_eq!(source_crop.width, 600);
    assert_eq!(source_crop.height, 400);
}

#[test]
fn crop_only_no_constraint() {
    let commands = [Command::Crop(SourceCrop::pixels(10, 20, 100, 200))];
    let (ideal, _) = compute_layout(&commands, 800, 600, None).unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(100, 200));
    assert_eq!(ideal.layout.canvas, Size::new(100, 200));
    let crop = ideal.source_crop.unwrap();
    assert_eq!(crop, Rect::new(10, 20, 100, 200));
}

// ── Constrain after orientation ──────────────────────────────────────

#[test]
fn constrain_after_rotate90() {
    // 800×600 rotated 90° → 600×800 oriented, then fit to 300×300
    let commands = [
        Command::AutoOrient(6),
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 300, 300)),
    ];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    // Fit 600×800 into 300×300 → 225×300
    assert_eq!(ideal.layout.resize_to, Size::new(225, 300));
    assert_eq!(req.target_size, Size::new(225, 300));
}

#[test]
fn constrain_with_crop() {
    // Crop to 400×400, then fit to 200×200
    let commands = [
        Command::Crop(SourceCrop::pixels(100, 50, 400, 400)),
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 200, 200)),
    ];
    let (ideal, _) = compute_layout(&commands, 800, 600, None).unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(200, 200));
    // Source crop should be present (from the explicit crop)
    assert!(ideal.source_crop.is_some());
}

// ── Pad command ──────────────────────────────────────────────────────

#[test]
fn pad_expands_canvas() {
    let commands = [Command::Pad(Padding::new(
        10,
        20,
        10,
        20,
        CanvasColor::white(),
    ))];
    let (ideal, _) = compute_layout(&commands, 400, 300, None).unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(400, 300));
    assert_eq!(ideal.layout.canvas, Size::new(440, 320));
    assert_eq!(ideal.layout.placement, (20, 10));
    assert!(ideal.padding.is_some());
    let pad = ideal.padding.unwrap();
    assert_eq!(pad.top, 10);
    assert_eq!(pad.left, 20);
}

#[test]
fn pad_after_constrain() {
    let commands = [
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 200, 200)),
        Command::Pad(Padding::uniform(5, CanvasColor::black())),
    ];
    let (ideal, _) = compute_layout(&commands, 800, 400, None).unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(200, 100));
    assert_eq!(ideal.layout.canvas, Size::new(210, 110));
    assert_eq!(ideal.layout.placement, (5, 5));
}

// ── finalize with full_decode ────────────────────────────────────────

#[test]
fn finalize_full_decode_no_orientation() {
    let commands = [Command::Constrain(Constraint::new(
        ConstraintMode::Fit,
        400,
        300,
    ))];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    let offer = DecoderOffer::full_decode(800, 600);
    let plan = finalize(&ideal, &req, &offer);

    assert!(plan.trim.is_none());
    assert_eq!(plan.resize_to, Size::new(400, 300));
    assert_eq!(plan.remaining_orientation, Orientation::Identity);
    assert_eq!(plan.canvas, Size::new(400, 300));
    assert!(!plan.resize_is_identity);
}

#[test]
fn finalize_full_decode_with_orientation() {
    let commands = [
        Command::AutoOrient(6),
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 300, 300)),
    ];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    let offer = DecoderOffer::full_decode(800, 600);
    let plan = finalize(&ideal, &req, &offer);

    assert_eq!(plan.remaining_orientation, Orientation::Rotate90);
    assert!(plan.trim.is_none());
}

#[test]
fn finalize_decoder_handles_orientation() {
    let commands = [
        Command::AutoOrient(6),
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 300, 300)),
    ];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    // Decoder applied the rotation itself
    let offer = DecoderOffer {
        dimensions: Size::new(600, 800),
        crop_applied: None,
        orientation_applied: Orientation::Rotate90,
    };
    let plan = finalize(&ideal, &req, &offer);

    assert_eq!(plan.remaining_orientation, Orientation::Identity);
}

#[test]
fn finalize_decoder_partial_crop() {
    // Request crop of 100,100,200,200, decoder cropped wider (block-aligned)
    let commands = [Command::Crop(SourceCrop::pixels(100, 100, 200, 200))];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();

    assert_eq!(req.crop, Some(Rect::new(100, 100, 200, 200)));

    let offer = DecoderOffer {
        dimensions: Size::new(208, 208),
        crop_applied: Some(Rect::new(96, 96, 208, 208)),
        orientation_applied: Orientation::Identity,
    };
    let plan = finalize(&ideal, &req, &offer);

    // Should trim to get the exact region we wanted
    let trim = plan.trim.unwrap();
    assert_eq!(trim.x, 4); // 100 - 96
    assert_eq!(trim.y, 4); // 100 - 96
    assert_eq!(trim.width, 200);
    assert_eq!(trim.height, 200);
}

#[test]
fn finalize_decoder_no_crop_when_requested() {
    // We asked for crop, decoder gave full image → trim = crop rect
    let commands = [Command::Crop(SourceCrop::pixels(100, 100, 200, 200))];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    let offer = DecoderOffer::full_decode(800, 600);
    let plan = finalize(&ideal, &req, &offer);

    let trim = plan.trim.unwrap();
    assert_eq!(trim, Rect::new(100, 100, 200, 200));
}

// ── resize_is_identity ───────────────────────────────────────────────

#[test]
fn resize_identity_crop_only() {
    let commands = [Command::Crop(SourceCrop::pixels(0, 0, 400, 300))];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    let offer = DecoderOffer {
        dimensions: Size::new(400, 300),
        crop_applied: Some(Rect::new(0, 0, 400, 300)),
        orientation_applied: Orientation::Identity,
    };
    let plan = finalize(&ideal, &req, &offer);
    assert!(plan.resize_is_identity);
}

#[test]
fn resize_identity_rotate_only() {
    // Just rotate, no resize
    let commands = [Command::AutoOrient(6)];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    let offer = DecoderOffer::full_decode(800, 600);
    let plan = finalize(&ideal, &req, &offer);

    // After orientation (90°): 800×600 → 600×800
    // Target resize_to is (600, 800)
    // Decoder output is 800×600, remaining_orientation is Rotate90
    // After orient: 600×800 == target → identity
    assert!(plan.resize_is_identity);
}

#[test]
fn resize_not_identity_when_scaling() {
    let commands = [Command::Constrain(Constraint::new(
        ConstraintMode::Fit,
        400,
        300,
    ))];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    let offer = DecoderOffer::full_decode(800, 600);
    let plan = finalize(&ideal, &req, &offer);
    assert!(!plan.resize_is_identity);
}

// ── Lossless scenario ────────────────────────────────────────────────

#[test]
fn lossless_rotate_and_crop() {
    // JPEG lossless scenario: rotate 90° + crop, decoder handles both
    let commands = [
        Command::AutoOrient(6),
        Command::Crop(SourceCrop::pixels(0, 0, 300, 400)),
    ];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    // oriented = 600×800, crop 0,0,300,400 in oriented space
    assert_eq!(ideal.layout.resize_to, Size::new(300, 400));

    // Decoder handles orientation and crop
    let offer = DecoderOffer {
        dimensions: Size::new(300, 400),
        crop_applied: req.crop,
        orientation_applied: Orientation::Rotate90,
    };
    let plan = finalize(&ideal, &req, &offer);
    assert!(plan.resize_is_identity);
    assert_eq!(plan.remaining_orientation, Orientation::Identity);
    assert!(plan.trim.is_none());
}

// ── Only first crop/constraint used ──────────────────────────────────

#[test]
fn duplicate_commands_use_first() {
    let commands = [
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 200, 200)),
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 100, 100)),
    ];
    let (ideal, _) = compute_layout(&commands, 800, 600, None).unwrap();
    // First constraint wins: Fit to 200×200
    assert_eq!(ideal.layout.resize_to, Size::new(200, 150));
}

// ════════════════════════════════════════════════════════════════════
// Weird decoder behavior
// ════════════════════════════════════════════════════════════════════

/// Helper: plan + finalize in one step for concise tests.
fn plan_finalize(
    commands: &[Command],
    source_w: u32,
    source_h: u32,
    offer: &DecoderOffer,
) -> (IdealLayout, LayoutPlan) {
    let (ideal, req) = compute_layout(commands, source_w, source_h, None).unwrap();
    let lp = finalize(&ideal, &req, offer);
    (ideal, lp)
}

// ── Decoder prescaling (JPEG 1/2, 1/4, 1/8) ─────────────────────

#[test]
fn decoder_prescale_half() {
    // Request: fit 4000×3000 to 500×500, decoder prescales to 2000×1500
    let commands = [Command::Constrain(Constraint::new(
        ConstraintMode::Fit,
        500,
        500,
    ))];
    let (ideal, req) = compute_layout(&commands, 4000, 3000, None).unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(500, 375));

    let offer = DecoderOffer {
        dimensions: Size::new(2000, 1500),
        crop_applied: None,
        orientation_applied: Orientation::Identity,
    };
    let lp = finalize(&ideal, &req, &offer);

    assert!(lp.trim.is_none());
    assert_eq!(lp.resize_to, Size::new(500, 375));
    // 2000×1500 → 500×375: still needs resize
    assert!(!lp.resize_is_identity);
}

#[test]
fn decoder_prescale_to_exact_target() {
    // JPEG decoder prescales to exactly the target size — no resize needed
    let commands = [Command::Constrain(Constraint::new(
        ConstraintMode::Fit,
        500,
        375,
    ))];
    let (ideal, req) = compute_layout(&commands, 4000, 3000, None).unwrap();
    let offer = DecoderOffer {
        dimensions: Size::new(500, 375),
        crop_applied: None,
        orientation_applied: Orientation::Identity,
    };
    let lp = finalize(&ideal, &req, &offer);
    assert!(lp.resize_is_identity);
}

#[test]
fn decoder_prescale_eighth() {
    // 1/8 prescale: 4000×3000 → 500×375, matches target exactly
    let commands = [Command::Constrain(Constraint::new(
        ConstraintMode::Fit,
        500,
        500,
    ))];
    let (_, req) = compute_layout(&commands, 4000, 3000, None).unwrap();
    // Decoder only managed 1/8 but dimensions don't match target
    let offer = DecoderOffer {
        dimensions: Size::new(500, 375),
        crop_applied: None,
        orientation_applied: Orientation::Identity,
    };
    let (_, lp) = plan_finalize(
        &[Command::Constrain(Constraint::new(
            ConstraintMode::Fit,
            500,
            500,
        ))],
        4000,
        3000,
        &offer,
    );
    // target is 500×375, decoder output is 500×375 → identity
    assert!(lp.resize_is_identity);
    assert_eq!(lp.resize_to, Size::new(500, 375));
    let _ = req; // used above
}

// ── Block-aligned crop overshoot ─────────────────────────────────

#[test]
fn decoder_crop_mcu_aligned_16x16() {
    // JPEG MCU is 16×16. Request crop at (103,47,200,200).
    // Decoder aligns to (96,32,224,224).
    let commands = [Command::Crop(SourceCrop::pixels(103, 47, 200, 200))];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    assert_eq!(req.crop.unwrap(), Rect::new(103, 47, 200, 200));

    let offer = DecoderOffer {
        dimensions: Size::new(224, 224),
        crop_applied: Some(Rect::new(96, 32, 224, 224)),
        orientation_applied: Orientation::Identity,
    };
    let lp = finalize(&ideal, &req, &offer);

    let trim = lp.trim.unwrap();
    assert_eq!(trim.x, 7); // 103 - 96
    assert_eq!(trim.y, 15); // 47 - 32
    assert_eq!(trim.width, 200);
    assert_eq!(trim.height, 200);
    assert!(lp.resize_is_identity); // crop-only = no resize
}

#[test]
fn decoder_crop_mcu_aligned_8x8() {
    // 8×8 MCU alignment: request (50,50,100,100), decoder gives (48,48,104,104)
    let commands = [Command::Crop(SourceCrop::pixels(50, 50, 100, 100))];
    let (ideal, req) = compute_layout(&commands, 400, 300, None).unwrap();

    let offer = DecoderOffer {
        dimensions: Size::new(104, 104),
        crop_applied: Some(Rect::new(48, 48, 104, 104)),
        orientation_applied: Orientation::Identity,
    };
    let lp = finalize(&ideal, &req, &offer);

    let trim = lp.trim.unwrap();
    assert_eq!(trim, Rect::new(2, 2, 100, 100));
    assert!(lp.resize_is_identity);
}

#[test]
fn decoder_crop_at_image_edge_truncated() {
    // Request crop near edge: (700,500,200,200) in 800×600.
    // Decoder crops (696,496,104,104) — truncated at image boundary.
    let commands = [Command::Crop(SourceCrop::pixels(700, 500, 100, 100))];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();

    let offer = DecoderOffer {
        dimensions: Size::new(104, 104),
        crop_applied: Some(Rect::new(696, 496, 104, 104)),
        orientation_applied: Orientation::Identity,
    };
    let lp = finalize(&ideal, &req, &offer);

    let trim = lp.trim.unwrap();
    assert_eq!(trim.x, 4); // 700 - 696
    assert_eq!(trim.y, 4); // 500 - 496
    assert_eq!(trim.width, 100);
    assert_eq!(trim.height, 100);
}

// ── Decoder applies wrong orientation ────────────────────────────

#[test]
fn decoder_applies_wrong_orientation() {
    // We want Rotate90 (EXIF 6), decoder applied Rotate180 instead
    let commands = [Command::AutoOrient(6)];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    assert_eq!(ideal.orientation, Orientation::Rotate90);

    let offer = DecoderOffer {
        dimensions: Size::new(800, 600), // 180° doesn't swap
        crop_applied: None,
        orientation_applied: Orientation::Rotate180,
    };
    let lp = finalize(&ideal, &req, &offer);

    // remaining = inverse(180°) ∘ 90° = 180° ∘ 90° = 270°
    assert_eq!(lp.remaining_orientation, Orientation::Rotate270);
    // After remaining 270° on 800×600 → 600×800
    // Target was 600×800 (from 90° of 800×600)
    assert_eq!(lp.resize_to, Size::new(600, 800));
    assert!(lp.resize_is_identity);
}

#[test]
fn decoder_applies_flip_instead_of_rotate() {
    // We want Rotate90, decoder applied FlipH
    let commands = [Command::AutoOrient(6)];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();

    let offer = DecoderOffer {
        dimensions: Size::new(800, 600), // FlipH doesn't swap
        crop_applied: None,
        orientation_applied: Orientation::FlipH,
    };
    let lp = finalize(&ideal, &req, &offer);

    // remaining = inverse(FlipH) ∘ Rotate90 = FlipH ∘ Rotate90 = Transverse
    assert_eq!(lp.remaining_orientation, Orientation::Transverse);
    // Transpose swaps axes: 800×600 → 600×800 = target
    assert!(lp.resize_is_identity);
}

// ── Decoder applies partial orientation ──────────────────────────

#[test]
fn decoder_partial_orientation_flip_only() {
    // We want Transverse (EXIF 7 = rot270 + flip), decoder only flipped
    let commands = [Command::AutoOrient(7)];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    assert_eq!(ideal.orientation, Orientation::Transverse);

    let offer = DecoderOffer {
        dimensions: Size::new(800, 600),
        crop_applied: None,
        orientation_applied: Orientation::FlipH,
    };
    let lp = finalize(&ideal, &req, &offer);

    // remaining = inverse(FlipH) ∘ Transverse = FlipH ∘ Transverse
    let expected = Orientation::FlipH.compose(Orientation::Transverse);
    assert_eq!(lp.remaining_orientation, expected);
}

// ── Decoder crops AND orients simultaneously ─────────────────────

#[test]
fn decoder_crop_and_orient_simultaneously() {
    // Rotate90 + crop in oriented space → decoder handles both
    let commands = [
        Command::AutoOrient(6),
        Command::Crop(SourceCrop::pixels(50, 50, 200, 300)),
    ];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();

    // Decoder did everything: oriented + cropped
    let offer = DecoderOffer {
        dimensions: Size::new(200, 300),
        crop_applied: req.crop,
        orientation_applied: Orientation::Rotate90,
    };
    let lp = finalize(&ideal, &req, &offer);

    assert!(lp.trim.is_none());
    assert_eq!(lp.remaining_orientation, Orientation::Identity);
    assert!(lp.resize_is_identity);
    assert_eq!(lp.resize_to, Size::new(200, 300));
}

#[test]
fn decoder_orients_but_not_crops() {
    // Rotate90 + crop. Decoder handles rotation but ignores crop.
    let commands = [
        Command::AutoOrient(6),
        Command::Crop(SourceCrop::pixels(50, 50, 200, 300)),
    ];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();

    // Decoder rotated (swapped dims) but didn't crop
    let offer = DecoderOffer {
        dimensions: Size::new(600, 800),
        crop_applied: None,
        orientation_applied: Orientation::Rotate90,
    };
    let lp = finalize(&ideal, &req, &offer);

    assert_eq!(lp.remaining_orientation, Orientation::Identity);
    // Should still have a trim for the requested crop (now in source coords)
    assert!(lp.trim.is_some());
    let trim = lp.trim.unwrap();
    let rc = req.crop.unwrap();
    assert_eq!((trim.width, trim.height), (rc.width, rc.height));
}

#[test]
fn decoder_crops_but_not_orients() {
    // Rotate90 + crop. Decoder crops (in source coords) but doesn't rotate.
    let commands = [
        Command::AutoOrient(6),
        Command::Crop(SourceCrop::pixels(50, 50, 200, 300)),
    ];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    let source_crop = req.crop.unwrap();

    // Decoder cropped exactly in source coords but didn't orient
    let offer = DecoderOffer {
        dimensions: Size::new(source_crop.width, source_crop.height),
        crop_applied: Some(source_crop),
        orientation_applied: Orientation::Identity,
    };
    let lp = finalize(&ideal, &req, &offer);

    assert!(lp.trim.is_none()); // crop was exact
    assert_eq!(lp.remaining_orientation, Orientation::Rotate90);
    // After remaining 90° on cropped dims → should match target
    let after = lp
        .remaining_orientation
        .transform_dimensions(source_crop.width, source_crop.height);
    assert_eq!(after, lp.resize_to);
    assert!(lp.resize_is_identity);
}

// ── Decoder ignores everything ───────────────────────────────────

#[test]
fn decoder_ignores_everything_complex_pipeline() {
    // Full pipeline: EXIF 5 (Transpose) + crop + constrain + pad
    // Decoder does nothing.
    let commands = [
        Command::AutoOrient(5),
        Command::Crop(SourceCrop::pixels(10, 10, 200, 300)),
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 100, 100)),
        Command::Pad(Padding::uniform(5, CanvasColor::black())),
    ];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    let offer = DecoderOffer::full_decode(800, 600);
    let lp = finalize(&ideal, &req, &offer);

    // Full orientation remains
    assert_eq!(lp.remaining_orientation, Orientation::Transpose);
    // Decoder output is full 800×600, needs crop → trim present
    assert!(lp.trim.is_some());
    assert!(!lp.resize_is_identity);
    // Canvas includes padding
    assert!(lp.canvas.width > lp.resize_to.width);
    assert!(lp.canvas.height > lp.resize_to.height);
}

// ── All 8 EXIF orientations: decoder handles vs doesn't ──────────

#[test]
fn all_8_orientations_decoder_handles() {
    for exif in 1..=8u8 {
        let orientation = Orientation::from_exif(exif).unwrap();
        let commands = [
            Command::AutoOrient(exif),
            Command::Constrain(Constraint::new(ConstraintMode::Fit, 300, 300)),
        ];
        let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();

        // Decoder applied the orientation
        let dims = orientation.transform_dimensions(800, 600);
        let offer = DecoderOffer {
            dimensions: dims,
            crop_applied: None,
            orientation_applied: orientation,
        };
        let lp = finalize(&ideal, &req, &offer);

        assert_eq!(
            lp.remaining_orientation,
            Orientation::Identity,
            "EXIF {exif}: remaining should be identity when decoder handled it"
        );
        assert!(lp.trim.is_none());
    }
}

#[test]
fn all_8_orientations_decoder_ignores() {
    for exif in 1..=8u8 {
        let orientation = Orientation::from_exif(exif).unwrap();
        let commands = [Command::AutoOrient(exif)];
        let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();

        // Decoder did nothing
        let offer = DecoderOffer::full_decode(800, 600);
        let lp = finalize(&ideal, &req, &offer);

        assert_eq!(
            lp.remaining_orientation, orientation,
            "EXIF {exif}: remaining should be the full orientation"
        );
        // For orient-only, after remaining orient the dims should match
        let after = lp.remaining_orientation.transform_dimensions(800, 600);
        assert_eq!(
            after, lp.resize_to,
            "EXIF {exif}: post-orient dims should match resize target"
        );
        assert!(
            lp.resize_is_identity,
            "EXIF {exif}: orient-only is identity"
        );
    }
}

// ── 1×1 pixel edge cases ─────────────────────────────────────────

#[test]
fn one_pixel_image_passthrough() {
    let (_, lp) = plan_finalize(&[], 1, 1, &DecoderOffer::full_decode(1, 1));
    assert!(lp.resize_is_identity);
    assert_eq!(lp.resize_to, Size::new(1, 1));
    assert_eq!(lp.canvas, Size::new(1, 1));
}

#[test]
fn one_pixel_image_with_rotation() {
    let commands = [Command::AutoOrient(6)]; // Rotate90
    let (_, lp) = plan_finalize(&commands, 1, 1, &DecoderOffer::full_decode(1, 1));
    // 1×1 rotated is still 1×1
    assert!(lp.resize_is_identity);
    assert_eq!(lp.resize_to, Size::new(1, 1));
}

#[test]
fn one_pixel_image_with_fit() {
    // Fit upscales: 1×1 → 100×100
    let commands = [Command::Constrain(Constraint::new(
        ConstraintMode::Fit,
        100,
        100,
    ))];
    let (_, lp) = plan_finalize(&commands, 1, 1, &DecoderOffer::full_decode(1, 1));
    assert_eq!(lp.resize_to, Size::new(100, 100));
    assert!(!lp.resize_is_identity);
}

#[test]
fn one_pixel_image_with_within() {
    // Within never upscales: 1×1 stays 1×1
    let commands = [Command::Constrain(Constraint::new(
        ConstraintMode::Within,
        100,
        100,
    ))];
    let (_, lp) = plan_finalize(&commands, 1, 1, &DecoderOffer::full_decode(1, 1));
    assert_eq!(lp.resize_to, Size::new(1, 1));
    assert!(lp.resize_is_identity);
}

// ── Decoder prescales with orientation ────────────────────────────

#[test]
fn decoder_prescale_with_orientation_handled() {
    // 4000×3000, EXIF 6 (Rotate90), fit to 500×500
    // Decoder prescales 1/4 AND handles rotation → delivers 750×1000
    let commands = [
        Command::AutoOrient(6),
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 500, 500)),
    ];
    let (ideal, req) = compute_layout(&commands, 4000, 3000, None).unwrap();
    // Oriented: 3000×4000, fit to 500×500 → 375×500
    assert_eq!(ideal.layout.resize_to, Size::new(375, 500));

    let offer = DecoderOffer {
        dimensions: Size::new(750, 1000), // 1/4 prescale + rotation
        crop_applied: None,
        orientation_applied: Orientation::Rotate90,
    };
    let lp = finalize(&ideal, &req, &offer);

    assert_eq!(lp.remaining_orientation, Orientation::Identity);
    assert_eq!(lp.resize_to, Size::new(375, 500));
    assert!(!lp.resize_is_identity); // 750×1000 → 375×500
}

#[test]
fn decoder_prescale_without_orientation() {
    // 4000×3000, EXIF 6 (Rotate90), fit to 500×500
    // Decoder prescales 1/4 but doesn't rotate → delivers 1000×750
    let commands = [
        Command::AutoOrient(6),
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 500, 500)),
    ];
    let (ideal, req) = compute_layout(&commands, 4000, 3000, None).unwrap();

    let offer = DecoderOffer {
        dimensions: Size::new(1000, 750), // 1/4 prescale, no rotation
        crop_applied: None,
        orientation_applied: Orientation::Identity,
    };
    let lp = finalize(&ideal, &req, &offer);

    assert_eq!(lp.remaining_orientation, Orientation::Rotate90);
    // After 90° on 1000×750 → 750×1000
    // Target is 375×500 → not identity
    assert!(!lp.resize_is_identity);
}

// ── Decoder crop + prescale combo ────────────────────────────────

#[test]
fn decoder_crop_then_prescale() {
    // Request crop 200×200, decoder crops to 208×208 (MCU) then prescales 1/2 → 104×104
    let commands = [
        Command::Crop(SourceCrop::pixels(100, 100, 200, 200)),
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 100, 100)),
    ];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(100, 100));

    let offer = DecoderOffer {
        dimensions: Size::new(104, 104), // MCU-aligned crop, then 1/2 prescale
        crop_applied: Some(Rect::new(96, 96, 208, 208)),
        orientation_applied: Orientation::Identity,
    };
    let lp = finalize(&ideal, &req, &offer);

    // Trim needed: within the 104×104 output, offset (4/2, 4/2) for 100×100?
    // Actually, the trim is computed from requested vs applied crop in source coords,
    // not accounting for prescale. The trim rect is in decoder-output coords.
    let trim = lp.trim.unwrap();
    assert_eq!(trim.x, 4); // 100 - 96 in source coords
    assert_eq!(trim.y, 4);
    // Width/height capped at decoder_w - dx
    assert_eq!(trim.width, 100); // min(200, 104-4) = 100
    assert_eq!(trim.height, 100);
}

// ── Canvas / placement preserved through finalize ────────────────

#[test]
fn finalize_preserves_canvas_from_fit_pad() {
    let commands = [Command::Constrain(
        Constraint::new(ConstraintMode::FitPad, 400, 400).canvas_color(CanvasColor::white()),
    )];
    let (ideal, req) = compute_layout(&commands, 1000, 500, None).unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(400, 400));
    assert_eq!(ideal.layout.resize_to, Size::new(400, 200));
    assert_eq!(ideal.layout.placement, (0, 100));

    let offer = DecoderOffer::full_decode(1000, 500);
    let lp = finalize(&ideal, &req, &offer);

    assert_eq!(lp.canvas, Size::new(400, 400));
    assert_eq!(lp.placement, (0, 100));
    assert_eq!(lp.canvas_color, CanvasColor::white());
}

#[test]
fn finalize_preserves_canvas_from_fit_crop() {
    let commands = [Command::Constrain(Constraint::new(
        ConstraintMode::FitCrop,
        400,
        400,
    ))];
    let (ideal, req) = compute_layout(&commands, 1000, 500, None).unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(400, 400));
    assert_eq!(ideal.layout.resize_to, Size::new(400, 400));

    let offer = DecoderOffer::full_decode(1000, 500);
    let lp = finalize(&ideal, &req, &offer);

    assert_eq!(lp.canvas, Size::new(400, 400));
    assert_eq!(lp.resize_to, Size::new(400, 400));
}

// ── Decoder applies unrequested crop ─────────────────────────────

#[test]
fn decoder_crops_unrequested() {
    // No crop in commands, but decoder crops anyway (weird but possible)
    let commands = [Command::Constrain(Constraint::new(
        ConstraintMode::Fit,
        400,
        300,
    ))];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    assert!(req.crop.is_none());

    // Decoder randomly crops to 700×500
    let offer = DecoderOffer {
        dimensions: Size::new(700, 500),
        crop_applied: Some(Rect::new(50, 50, 700, 500)),
        orientation_applied: Orientation::Identity,
    };
    let lp = finalize(&ideal, &req, &offer);

    // No trim (we didn't request a crop, so no trim logic fires)
    assert!(lp.trim.is_none());
    // Resize target is still what the layout computed
    assert_eq!(lp.resize_to, Size::new(400, 300));
    // But resize_is_identity will be false (700×500 ≠ 400×300)
    assert!(!lp.resize_is_identity);
}

// ── Orientation composition edge cases with finalize ─────────────

#[test]
fn decoder_applies_inverse_of_requested() {
    // We want Rotate90, decoder applies Rotate270 (the inverse)
    let commands = [Command::AutoOrient(6)]; // Rotate90
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();

    let offer = DecoderOffer {
        dimensions: Size::new(600, 800), // 270° swaps
        crop_applied: None,
        orientation_applied: Orientation::Rotate270,
    };
    let lp = finalize(&ideal, &req, &offer);

    // remaining = inverse(270°) ∘ 90° = 90° ∘ 90° = 180°
    assert_eq!(lp.remaining_orientation, Orientation::Rotate180);
    // After 180° on 600×800 → 600×800 = target
    assert!(lp.resize_is_identity);
}

#[test]
fn decoder_double_applies_orientation() {
    // We want Rotate90, decoder applies Rotate90 twice (=180°)
    // This is a weird edge case: decoder composed with itself
    let commands = [Command::AutoOrient(6)]; // Rotate90
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();

    let offer = DecoderOffer {
        dimensions: Size::new(800, 600), // 180° doesn't swap
        crop_applied: None,
        orientation_applied: Orientation::Rotate180,
    };
    let lp = finalize(&ideal, &req, &offer);

    // remaining = inverse(180°) ∘ 90° = 180° ∘ 90° = 270°
    assert_eq!(lp.remaining_orientation, Orientation::Rotate270);
    // 270° on 800×600 → 600×800 = target
    assert!(lp.resize_is_identity);
}

// ── Asymmetric images with orientation ────────────────────────────

#[test]
fn tall_image_rotate90_decoder_handles() {
    // 100×1000 (very tall), rotate 90° → 1000×100, fit to 500×500
    let commands = [
        Command::AutoOrient(6),
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 500, 500)),
    ];
    let (ideal, req) = compute_layout(&commands, 100, 1000, None).unwrap();
    // oriented: 1000×100, fit to 500×500 → 500×50
    assert_eq!(ideal.layout.resize_to, Size::new(500, 50));

    let offer = DecoderOffer {
        dimensions: Size::new(1000, 100),
        crop_applied: None,
        orientation_applied: Orientation::Rotate90,
    };
    let lp = finalize(&ideal, &req, &offer);

    assert_eq!(lp.remaining_orientation, Orientation::Identity);
    assert!(!lp.resize_is_identity);
    assert_eq!(lp.resize_to, Size::new(500, 50));
}

#[test]
fn square_image_all_orientations_are_identity() {
    // Square image: all orientations produce same dimensions
    for exif in 1..=8u8 {
        let commands = [Command::AutoOrient(exif)];
        let (_, lp) = plan_finalize(&commands, 500, 500, &DecoderOffer::full_decode(500, 500));
        assert_eq!(lp.resize_to, Size::new(500, 500), "EXIF {exif}");
        assert!(lp.resize_is_identity, "EXIF {exif}");
    }
}

// ── Crop + constraint + orient + decoder partial ─────────────────

#[test]
fn full_pipeline_decoder_handles_only_orient() {
    // EXIF 8 (Rotate270) + crop + fit
    // 800×600 → oriented 600×800 → crop(50,50,400,600) → fit(200,200) → 150×200
    let commands = [
        Command::AutoOrient(8),
        Command::Crop(SourceCrop::pixels(50, 50, 400, 600)),
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 200, 200)),
    ];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();

    // Decoder handles rotation but not crop
    let offer = DecoderOffer {
        dimensions: Size::new(600, 800), // 270° swaps
        crop_applied: None,
        orientation_applied: Orientation::Rotate270,
    };
    let lp = finalize(&ideal, &req, &offer);

    assert_eq!(lp.remaining_orientation, Orientation::Identity);
    // Crop was in source coords; decoder didn't crop → trim = source crop
    assert!(lp.trim.is_some());
    assert!(!lp.resize_is_identity);
}

#[test]
fn full_pipeline_decoder_handles_nothing() {
    // Same pipeline, decoder does absolutely nothing
    let commands = [
        Command::AutoOrient(8),
        Command::Crop(SourceCrop::pixels(50, 50, 400, 600)),
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 200, 200)),
    ];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    let offer = DecoderOffer::full_decode(800, 600);
    let lp = finalize(&ideal, &req, &offer);

    assert_eq!(lp.remaining_orientation, Orientation::Rotate270);
    assert!(lp.trim.is_some()); // crop not handled
    assert!(!lp.resize_is_identity);
}

#[test]
fn full_pipeline_decoder_handles_everything() {
    // Decoder handles orient + crop + prescale to exact target
    let commands = [
        Command::AutoOrient(8),
        Command::Crop(SourceCrop::pixels(50, 50, 400, 600)),
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 200, 200)),
    ];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();
    let target = ideal.layout.resize_to;

    let offer = DecoderOffer {
        dimensions: target,
        crop_applied: req.crop,
        orientation_applied: Orientation::Rotate270,
    };
    let lp = finalize(&ideal, &req, &offer);

    assert_eq!(lp.remaining_orientation, Orientation::Identity);
    assert!(lp.trim.is_none());
    assert!(lp.resize_is_identity);
}

// ── Narrow / extreme aspect ratios ───────────────────────────────

#[test]
fn extreme_aspect_ratio_1x10000() {
    let commands = [Command::Constrain(Constraint::new(
        ConstraintMode::Fit,
        100,
        100,
    ))];
    let (ideal, req) = compute_layout(&commands, 1, 10000, None).unwrap();
    // Fit 1×10000 into 100×100 → 1×100
    assert_eq!(ideal.layout.resize_to, Size::new(1, 100));

    let offer = DecoderOffer::full_decode(1, 10000);
    let lp = finalize(&ideal, &req, &offer);
    assert!(!lp.resize_is_identity);
    assert_eq!(lp.resize_to, Size::new(1, 100));
}

#[test]
fn extreme_aspect_ratio_10000x1() {
    let commands = [Command::Constrain(Constraint::new(
        ConstraintMode::Fit,
        100,
        100,
    ))];
    let (ideal, _) = compute_layout(&commands, 10000, 1, None).unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(100, 1));
}

// ── Exact match decoder behavior ─────────────────────────────────

#[test]
fn decoder_exact_crop_no_trim() {
    let commands = [Command::Crop(SourceCrop::pixels(100, 100, 200, 200))];
    let (ideal, req) = compute_layout(&commands, 800, 600, None).unwrap();

    let offer = DecoderOffer {
        dimensions: Size::new(200, 200),
        crop_applied: Some(Rect::new(100, 100, 200, 200)),
        orientation_applied: Orientation::Identity,
    };
    let lp = finalize(&ideal, &req, &offer);

    assert!(lp.trim.is_none());
    assert!(lp.resize_is_identity);
}
