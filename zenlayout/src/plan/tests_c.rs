use super::*;

// ── Per-axis alignment ──────────────────────────────────────────────

#[test]
fn align_per_axis_extend_422() {
    // 4:2:2: MCU is 16×8. 801×601 → extend to 816×608
    let (ideal, _) = Pipeline::new(801, 601)
        .fit(801, 601)
        .output_limits(OutputLimits {
            align: Some(Align::Extend(16, 8)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(816, 608));
    assert_eq!(ideal.content_size, Some(Size::new(801, 601)));
}

#[test]
fn align_per_axis_extend_420() {
    // 4:2:0: MCU is 16×16. 801×601 → extend to 816×608 (y mod-16: 608)
    // Wait, 601 div_ceil 16 = 38, 38*16 = 608. So 816×608.
    // Hmm no: for 4:2:0, MCU is 16×16. 601/16 = 37.5625, ceil = 38, 38*16 = 608.
    let (ideal, _) = Pipeline::new(801, 601)
        .fit(801, 601)
        .output_limits(OutputLimits {
            align: Some(Subsampling::S420.mcu_align()),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(816, 608));
    assert_eq!(ideal.layout.canvas.width % 16, 0);
    assert_eq!(ideal.layout.canvas.height % 16, 0);
}

#[test]
fn align_per_axis_rounddown_different() {
    // Round down: x mod-16, y mod-8. 801×601 → 800×600
    let (ideal, _) = Pipeline::new(801, 601)
        .fit(801, 601)
        .output_limits(OutputLimits {
            align: Some(Align::Crop(16, 8)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas.width % 16, 0);
    assert_eq!(ideal.layout.canvas.height % 8, 0);
    assert_eq!(ideal.layout.canvas, Size::new(800, 600));
}

#[test]
fn subsampling_mcu_align_444() {
    // 4:4:4: MCU is 8×8
    let align = Subsampling::S444.mcu_align();
    assert_eq!(align, Align::Extend(8, 8));
}

#[test]
fn subsampling_mcu_align_422() {
    let align = Subsampling::S422.mcu_align();
    assert_eq!(align, Align::Extend(16, 8));
}

#[test]
fn subsampling_mcu_align_420() {
    let align = Subsampling::S420.mcu_align();
    assert_eq!(align, Align::Extend(16, 16));
}

// ── Align::Distort ─────────────────────────────────────────────────

#[test]
fn align_distort_rounds_to_nearest() {
    // 801×601, distort mod-16 → resize_to rounds to nearest:
    // 801 → 800 (801+8=809, 809/16=50, 50*16=800)
    // 601 → 608 (601+8=609, 609/16=38, 38*16=608)
    let (ideal, _) = Pipeline::new(801, 601)
        .fit(801, 601)
        .output_limits(OutputLimits {
            align: Some(Align::Distort(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(800, 608));
    assert_eq!(ideal.layout.canvas, Size::new(800, 608));
    assert_eq!(ideal.content_size, None); // no content_size for distort
}

#[test]
fn align_distort_already_aligned_noop() {
    let (ideal, _) = Pipeline::new(800, 640)
        .fit(800, 640)
        .output_limits(OutputLimits {
            align: Some(Align::Distort(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(800, 640));
    assert_eq!(ideal.layout.canvas, Size::new(800, 640));
}

#[test]
fn align_distort_mod2() {
    // 801×601, distort mod-2 → 802×602
    let (ideal, _) = Pipeline::new(801, 601)
        .fit(801, 601)
        .output_limits(OutputLimits {
            align: Some(Align::Distort(2, 2)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(802, 602));
    assert_eq!(ideal.layout.canvas, Size::new(802, 602));
}

#[test]
fn align_distort_with_pad_recenters() {
    // FitPad(401, 401) on 800×600 → resize_to=(401,301), canvas=(401,401)
    // Distort mod-16: resize_to → round(401,16)=400, round(301,16)=304
    // Canvas 401 > 400 → placement recentered. 401 > 304 → placement recentered.
    let (ideal, _) = Pipeline::new(800, 600)
        .fit_pad(401, 401)
        .output_limits(OutputLimits {
            align: Some(Align::Distort(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to.width % 16, 0);
    assert_eq!(ideal.layout.resize_to.height % 16, 0);
    // Canvas stays >= resize_to in padded mode
    assert!(ideal.layout.canvas.width >= ideal.layout.resize_to.width);
    assert!(ideal.layout.canvas.height >= ideal.layout.resize_to.height);
}

#[test]
fn align_distort_non_pad_canvas_tracks() {
    // Fit(801, 601) → resize=801×601, canvas=801×601 (no pad)
    // Distort mod-8: 801→800, 601→600
    // Canvas ≤ resize → canvas follows
    let (ideal, _) = Pipeline::new(801, 601)
        .fit(801, 601)
        .output_limits(OutputLimits {
            align: Some(Align::Distort(8, 8)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(800, 600));
    assert_eq!(ideal.layout.canvas, Size::new(800, 600));
    assert_eq!(ideal.layout.placement, (0, 0));
}

#[test]
fn align_distort_per_axis() {
    // Distort: x mod-16, y mod-8. 801×601 → 800×600
    let (ideal, _) = Pipeline::new(801, 601)
        .fit(801, 601)
        .output_limits(OutputLimits {
            align: Some(Align::Distort(16, 8)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to.width % 16, 0);
    assert_eq!(ideal.layout.resize_to.height % 8, 0);
    assert_eq!(ideal.layout.resize_to, Size::new(800, 600));
}

// ── CodecLayout ─────────────────────────────────────────────────────

#[test]
fn codec_layout_420_aligned() {
    // 800×608, already MCU-aligned for 4:2:0
    let cl = CodecLayout::new(Size::new(800, 608), Subsampling::S420);
    assert_eq!(cl.mcu_size, Size::new(16, 16));
    assert_eq!(cl.luma.extended, Size::new(800, 608));
    assert_eq!(cl.luma.content, Size::new(800, 608));
    assert_eq!(cl.chroma.extended, Size::new(400, 304));
    assert_eq!(cl.chroma.content, Size::new(400, 304));
    assert_eq!(cl.mcu_cols, 50);
    assert_eq!(cl.mcu_rows, 38);
    assert_eq!(cl.luma_rows_per_mcu, 16);
    assert_eq!(cl.luma.blocks_w, 100);
    assert_eq!(cl.luma.blocks_h, 76);
    assert_eq!(cl.chroma.blocks_w, 50);
    assert_eq!(cl.chroma.blocks_h, 38);
}

#[test]
fn codec_layout_422() {
    let cl = CodecLayout::new(Size::new(800, 600), Subsampling::S422);
    assert_eq!(cl.mcu_size, Size::new(16, 8));
    assert_eq!(cl.luma.extended, Size::new(800, 600));
    assert_eq!(cl.chroma.extended, Size::new(400, 600));
    assert_eq!(cl.luma_rows_per_mcu, 8);
    assert_eq!(cl.mcu_cols, 50);
    assert_eq!(cl.mcu_rows, 75);
}

#[test]
fn codec_layout_444() {
    let cl = CodecLayout::new(Size::new(800, 600), Subsampling::S444);
    assert_eq!(cl.mcu_size, Size::new(8, 8));
    assert_eq!(cl.luma.extended, Size::new(800, 600));
    assert_eq!(cl.chroma.extended, Size::new(800, 600)); // same as luma
    assert_eq!(cl.luma_rows_per_mcu, 8);
}

#[test]
fn codec_layout_unaligned_extends_internally() {
    // 801×601 with 4:2:0 — CodecLayout rounds up internally
    let cl = CodecLayout::new(Size::new(801, 601), Subsampling::S420);
    assert_eq!(cl.luma.content, Size::new(801, 601));
    assert_eq!(cl.luma.extended, Size::new(816, 608));
    assert_eq!(cl.chroma.content, Size::new(401, 301));
    assert_eq!(cl.chroma.extended, Size::new(408, 304));
}

#[test]
fn codec_layout_pipeline_integration() {
    // Full pipeline: resize → align → codec layout
    let (ideal, _) = Pipeline::new(4000, 3000)
        .auto_orient(6) // 90° → 3000×4000
        .fit(600, 800)
        .output_limits(OutputLimits {
            align: Some(Subsampling::S420.mcu_align()),
            ..Default::default()
        })
        .plan()
        .unwrap();

    let cl = CodecLayout::new(ideal.layout.canvas, Subsampling::S420);

    // Canvas is MCU-aligned
    assert_eq!(ideal.layout.canvas.width % 16, 0);
    assert_eq!(ideal.layout.canvas.height % 16, 0);

    // CodecLayout agrees with canvas
    assert_eq!(cl.luma.extended, ideal.layout.canvas);

    // Chroma is exactly half
    assert_eq!(cl.chroma.extended.width, cl.luma.extended.width / 2);
    assert_eq!(cl.chroma.extended.height, cl.luma.extended.height / 2);

    // Streaming: feed 16 rows at a time
    assert_eq!(cl.luma_rows_per_mcu, 16);
}

#[test]
fn codec_layout_1x1() {
    // Tiny image: 1×1 with 4:2:0 → MCU 16×16
    let cl = CodecLayout::new(Size::new(1, 1), Subsampling::S420);
    assert_eq!(cl.luma.extended, Size::new(16, 16));
    assert_eq!(cl.chroma.extended, Size::new(8, 8));
    assert_eq!(cl.mcu_cols, 1);
    assert_eq!(cl.mcu_rows, 1);
}

// ════════════════════════════════════════════════════════════════════
// Constraint interaction tests (min/max/align combinations)
// ════════════════════════════════════════════════════════════════════

// ── min + align interactions ────────────────────────────────────────

#[test]
fn limits_min_then_extend() {
    // 100×50 within(100, 50) → resize=100×50, canvas=100×50
    // min(200, 200) → scale = max(200/100, 200/50) = 4.0 → 400×200
    // extend mod-16: 400 mod 16 = 0 (ok), 200 mod 16 = 8 → 400×208
    // content_size = (400, 200)
    let (ideal, _) = Pipeline::new(100, 50)
        .within(100, 50)
        .output_limits(OutputLimits {
            min: Some(Size::new(200, 200)),
            align: Some(Align::Extend(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(400, 208));
    assert_eq!(ideal.content_size, Some(Size::new(400, 200)));
    assert_eq!(ideal.layout.resize_to, Size::new(400, 200));
}

#[test]
fn limits_min_then_crop_can_undo() {
    // 100×50 within(100, 50) → canvas=100×50
    // min(200, 200) → scale 4.0 → canvas=400×200
    // crop mod-16: 400/16=25*16=400, 200/16=12*16=192
    // Canvas drops to 400×192, which is below min_h=200.
    // This is by design: align is applied AFTER min, may slightly violate.
    let (ideal, _) = Pipeline::new(100, 50)
        .within(100, 50)
        .output_limits(OutputLimits {
            min: Some(Size::new(200, 200)),
            align: Some(Align::Crop(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(400, 192));
    assert!(ideal.layout.canvas.height < 200); // crop undid min on y axis
}

#[test]
fn limits_min_then_distort_can_drop() {
    // 100×50 within(100, 50) → canvas=100×50
    // min(200, 200) → scale 4.0 → resize=400×200, canvas=400×200
    // distort mod-16: round_nearest(400,16)=400, round_nearest(200,16)=192 (200+8=208, 208/16=13, 13*16=208 — wait...)
    // round_to_nearest(v, n) = ((v + n/2) / n).max(1) * n
    // round_to_nearest(200, 16) = ((200 + 8) / 16).max(1) * 16 = (208/16)*16 = 13*16 = 208
    // So resize_to = 400×208, canvas = 400×208
    let (ideal, _) = Pipeline::new(100, 50)
        .within(100, 50)
        .output_limits(OutputLimits {
            min: Some(Size::new(200, 200)),
            align: Some(Align::Distort(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(400, 208));
    assert_eq!(ideal.layout.canvas, Size::new(400, 208));
}

// ── max + align interactions ────────────────────────────────────────

#[test]
fn limits_max_then_crop() {
    // 1000×1000 fit(1000, 1000) → canvas=1000×1000
    // max(500, 500) → scale 0.5 → 500×500
    // crop mod-16: 500/16=31*16=496, 500/16=31*16=496
    // Crop only reduces: 496 < 500 ✓
    let (ideal, _) = Pipeline::new(1000, 1000)
        .fit(1000, 1000)
        .output_limits(OutputLimits {
            max: Some(Size::new(500, 500)),
            align: Some(Align::Crop(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(496, 496));
    assert!(ideal.layout.canvas.width <= 500);
    assert!(ideal.layout.canvas.height <= 500);
}

#[test]
fn limits_max_then_distort_can_exceed() {
    // 1000×1000 fit(1000, 1000) → canvas=1000×1000
    // max(500, 500) → 500×500
    // distort mod-16: round_nearest(500, 16) = ((500+8)/16)*16 = (508/16)*16 = 31*16 = 496
    // Actually, 508/16 = 31.75, truncated to 31, 31*16 = 496. So 496×496.
    let (ideal, _) = Pipeline::new(1000, 1000)
        .fit(1000, 1000)
        .output_limits(OutputLimits {
            max: Some(Size::new(500, 500)),
            align: Some(Align::Distort(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to.width % 16, 0);
    assert_eq!(ideal.layout.resize_to.height % 16, 0);
    // In this case distort rounds DOWN from 500 to 496
    assert_eq!(ideal.layout.resize_to, Size::new(496, 496));
}

// ── three-way interactions ──────────────────────────────────────────

#[test]
fn limits_min_max_extend() {
    // 100×50 within(100, 50) → canvas=100×50
    // max(500, 500), min(200, 200) → min scale=4.0 → 400×200. Both within max ✓
    // extend mod-16: 400 ok, 200→208. canvas=400×208
    // content_size=(400, 200). Canvas exceeds max? 400<500, 208<500 → no.
    let (ideal, _) = Pipeline::new(100, 50)
        .within(100, 50)
        .output_limits(OutputLimits {
            max: Some(Size::new(500, 500)),
            min: Some(Size::new(200, 200)),
            align: Some(Align::Extend(16, 16)),
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(400, 208));
    assert_eq!(ideal.content_size, Some(Size::new(400, 200)));
    // Canvas extended past 200 on height, but content_size is within max
    assert!(ideal.content_size.unwrap().width <= 500);
    assert!(ideal.content_size.unwrap().height <= 500);
}

#[test]
fn limits_min_max_distort() {
    // 100×50 within(100, 50) → canvas=100×50
    // max(300, 300), min(200, 200) → min: scale=4.0→400×200
    //   max re-apply: 400>300, scale=300/400=0.75 → 300×150
    //   But 150<200 — max wins, min is violated.
    // distort mod-16: round_nearest(300,16)=304, round_nearest(150,16)=144
    //   ((300+8)/16)=19*16=304, ((150+8)/16)=9*16=144
    let (ideal, _) = Pipeline::new(100, 50)
        .within(100, 50)
        .output_limits(OutputLimits {
            max: Some(Size::new(300, 300)),
            min: Some(Size::new(200, 200)),
            align: Some(Align::Distort(16, 16)),
        })
        .plan()
        .unwrap();
    // Max won: ≤300. Distort may slightly exceed.
    assert_eq!(ideal.layout.resize_to, Size::new(304, 144));
    // 304 > 300: distort rounded UP past max (documented behavior)
    assert!(ideal.layout.resize_to.width > 300);
}

// ── max == min ──────────────────────────────────────────────────────

#[test]
fn limits_max_equals_min_matching() {
    // 100×100 within(100, 100) → canvas=100×100
    // max=min=(200, 200) → min scale=2.0 → 200×200. Exactly at max too.
    let (ideal, _) = Pipeline::new(100, 100)
        .within(100, 100)
        .output_limits(OutputLimits {
            max: Some(Size::new(200, 200)),
            min: Some(Size::new(200, 200)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(200, 200));
}

#[test]
fn limits_max_equals_min_mismatch() {
    // 100×50 within(100, 50) → canvas=100×50
    // max=min=(200, 200):
    //   min: scale=max(200/100, 200/50)=4.0 → 400×200
    //   max re-apply: 400>200, scale=min(200/400, 200/200)=0.5 → 200×100
    //   Max wins: 200×100 (min violated on height)
    let (ideal, _) = Pipeline::new(100, 50)
        .within(100, 50)
        .output_limits(OutputLimits {
            max: Some(Size::new(200, 200)),
            min: Some(Size::new(200, 200)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(200, 100));
    // Max wins: canvas fits within max
    assert!(ideal.layout.canvas.width <= 200);
    assert!(ideal.layout.canvas.height <= 200);
}

// ── tiny image edge cases ──────────────────────────────────────────

#[test]
fn limits_1x1_distort_large_align() {
    // 1×1 fit(1, 1) → resize=1×1, canvas=1×1
    // distort mod-16: round_nearest(1, 16) = ((1+8)/16).max(1)*16 = 1*16 = 16
    let (ideal, _) = Pipeline::new(1, 1)
        .fit(1, 1)
        .output_limits(OutputLimits {
            align: Some(Align::Distort(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(16, 16));
    assert_eq!(ideal.layout.canvas, Size::new(16, 16));
}

#[test]
fn limits_1x1_extend() {
    // 1×1 fit(1, 1) → resize=1×1, canvas=1×1
    // extend mod-16: canvas→16×16, content_size=(1, 1)
    let (ideal, _) = Pipeline::new(1, 1)
        .fit(1, 1)
        .output_limits(OutputLimits {
            align: Some(Align::Extend(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(16, 16));
    assert_eq!(ideal.content_size, Some(Size::new(1, 1)));
    assert_eq!(ideal.layout.resize_to, Size::new(1, 1));
}

// ── other edge cases ───────────────────────────────────────────────

#[test]
fn limits_distort_padded_axis_detection() {
    // FitPad where one axis is padded and one isn't.
    // 800×200 fit_pad(400, 400) → resize=(400,100), canvas=(400,400)
    // distort mod-16:
    //   resize_to: round_nearest(400,16)=400 (already aligned), round_nearest(100,16)=96
    //   Width: canvas.width==old_resize.width (400==400) → canvas follows → 400
    //   Height: canvas.height(400) != old_resize.height(100) → pad mode → recenter
    //     placement.1 = (400-96)/2 = 152
    let (ideal, _) = Pipeline::new(800, 200)
        .fit_pad(400, 400)
        .output_limits(OutputLimits {
            align: Some(Align::Distort(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(400, 96));
    assert_eq!(ideal.layout.canvas.width, 400); // width: non-pad, tracks resize
    assert_eq!(ideal.layout.canvas.height, 400); // height: pad mode, stays
    assert_eq!(ideal.layout.placement.1, 152); // recentered: (400-96)/2
}

#[test]
fn limits_crop_align_larger_than_canvas() {
    // 3×3 fit(3, 3) → resize=3×3, canvas=3×3
    // crop mod-16: (3/16).max(1)*16 = 1*16 = 16
    // Crop with align > canvas rounds UP to 16 (by design, prevents zero)
    let (ideal, _) = Pipeline::new(3, 3)
        .fit(3, 3)
        .output_limits(OutputLimits {
            align: Some(Align::Crop(16, 16)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(16, 16));
    // resize_to clamped to canvas
    assert_eq!(ideal.layout.resize_to, Size::new(3, 3));
}

// ── RegionCoord ────────────────────────────────────────────────────

#[test]
fn region_coord_px() {
    let c = RegionCoord::px(100);
    assert_eq!(c.resolve(1000), 100);
}

#[test]
fn region_coord_px_negative() {
    let c = RegionCoord::px(-50);
    assert_eq!(c.resolve(1000), -50);
}

#[test]
fn region_coord_pct() {
    let c = RegionCoord::pct(0.5);
    assert_eq!(c.resolve(1000), 500);
}

#[test]
fn region_coord_pct_px() {
    let c = RegionCoord::pct_px(1.0, 50);
    assert_eq!(c.resolve(1000), 1050);
}

#[test]
fn region_coord_pct_px_negative() {
    let c = RegionCoord::pct_px(0.0, -100);
    assert_eq!(c.resolve(500), -100);
}

// ── Region: pure crop ──────────────────────────────────────────────

#[test]
fn region_pure_crop() {
    // Viewport inside source: pure crop
    let (ideal, _) = Pipeline::new(800, 600)
        .region(Region::crop(100, 50, 500, 350))
        .plan()
        .unwrap();
    // Viewport is 400×300
    assert_eq!(ideal.layout.canvas, Size::new(400, 300));
    assert_eq!(ideal.layout.resize_to, Size::new(400, 300));
    assert_eq!(ideal.layout.placement, (0, 0));
    // Source crop should be set
    assert!(ideal.layout.source_crop.is_some());
    let crop = ideal.layout.source_crop.unwrap();
    assert_eq!(crop, Rect::new(100, 50, 400, 300));
}

#[test]
fn region_full_source() {
    // Viewport exactly matches source: no crop, no pad
    let (ideal, _) = Pipeline::new(800, 600)
        .region(Region::crop(0, 0, 800, 600))
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(800, 600));
    assert_eq!(ideal.layout.resize_to, Size::new(800, 600));
    assert!(ideal.layout.source_crop.is_none());
    assert_eq!(ideal.layout.placement, (0, 0));
}

// ── Region: pure padding ───────────────────────────────────────────

#[test]
fn region_pure_padding() {
    // Viewport extends beyond source on all sides
    let (ideal, _) = Pipeline::new(800, 600)
        .region(Region::padded(50, CanvasColor::white()))
        .plan()
        .unwrap();
    // Canvas = source + 2*50 on each side
    assert_eq!(ideal.layout.canvas, Size::new(900, 700));
    // Content is the full source
    assert_eq!(ideal.layout.resize_to, Size::new(800, 600));
    // Source content placed at (50, 50)
    assert_eq!(ideal.layout.placement, (50, 50));
    // No crop needed (full source visible)
    assert!(ideal.layout.source_crop.is_none());
}

// ── Region: mixed crop + pad ───────────────────────────────────────

#[test]
fn region_mixed_crop_pad() {
    // Viewport extends left and crops right:
    // left=-50, top=0, right=600, bottom=600
    // On 800×600 source:
    //   overlap: [0,800) ∩ [-50,600) = [0,600), [0,600) ∩ [0,600) = [0,600)
    //   So overlap x=[0..600), y=[0..600)
    //   viewport width = 650, height = 600
    //   place_x = 0 - (-50) = 50, place_y = 0
    let (ideal, _) = Pipeline::new(800, 600)
        .region_viewport(-50, 0, 600, 600, CanvasColor::black())
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(650, 600));
    assert_eq!(ideal.layout.resize_to, Size::new(600, 600));
    assert_eq!(ideal.layout.placement, (50, 0));
    let crop = ideal.layout.source_crop.unwrap();
    assert_eq!(crop, Rect::new(0, 0, 600, 600));
}

// ── Region: blank canvas ───────────────────────────────────────────

#[test]
fn region_blank_canvas() {
    let (ideal, _) = Pipeline::new(800, 600)
        .region_blank(400, 300, CanvasColor::white())
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(400, 300));
    assert_eq!(ideal.layout.resize_to, Size::new(400, 300));
    // No source crop (blank canvas, no overlap)
    assert!(ideal.layout.source_crop.is_none());
}

// ── Region + constraint ────────────────────────────────────────────

#[test]
fn region_crop_with_constraint() {
    // Region crops to 400×300, then Fit to 200×150
    let (ideal, _) = Pipeline::new(800, 600)
        .region(Region::crop(100, 50, 500, 350))
        .fit(200, 150)
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(200, 150));
    assert_eq!(ideal.layout.canvas, Size::new(200, 150));
}

#[test]
fn region_pad_with_constraint() {
    // Region pads 50px around 800×600 source → viewport 900×700
    // Then Fit to 450×350: constraint targets viewport 900×700.
    // Fit 900×700 into 450×350 → 450×350 (scale = 450/900 = 0.5)
    // Wait: 900/700 = 1.286, 450/350 = 1.286. Same aspect → exact fit.
    // scale_x = 450/900 = 0.5, scale_y = 350/700 = 0.5
    // Content 800×600 resizes by 0.5 → 400×300.
    // Placement = 50 * 0.5 = 25px on each side.
    let (ideal, _) = Pipeline::new(800, 600)
        .region(Region::padded(50, CanvasColor::white()))
        .fit(450, 350)
        .plan()
        .unwrap();
    // Constraint targets viewport 900×700, fit to 450×350 → 450×350
    assert_eq!(ideal.layout.canvas, Size::new(450, 350));
    // Content = 800 * 0.5 × 600 * 0.5 = 400×300
    assert_eq!(ideal.layout.resize_to, Size::new(400, 300));
    // Placement = 50 * 0.5 = 25
    assert_eq!(ideal.layout.placement, (25, 25));
}

// ── Region with percentages ────────────────────────────────────────

#[test]
fn region_percentage_coords() {
    // 10% crop from each edge on 1000×500
    let reg = Region {
        left: RegionCoord::pct(0.1),
        top: RegionCoord::pct(0.1),
        right: RegionCoord::pct(0.9),
        bottom: RegionCoord::pct(0.9),
        color: CanvasColor::Transparent,
    };
    let (ideal, _) = Pipeline::new(1000, 500).region(reg).plan().unwrap();
    // 10% of 1000 = 100, 10% of 500 = 50
    // Viewport: 100..900 × 50..450 = 800×400
    assert_eq!(ideal.layout.canvas, Size::new(800, 400));
    assert_eq!(ideal.layout.resize_to, Size::new(800, 400));
    let crop = ideal.layout.source_crop.unwrap();
    assert_eq!(crop, Rect::new(100, 50, 800, 400));
}

// ── Region with pct_px ─────────────────────────────────────────────

#[test]
fn region_pct_px_coords() {
    // right = 100% + 20px, bottom = 100% + 20px (20px padding on right/bottom)
    let reg = Region {
        left: RegionCoord::px(0),
        top: RegionCoord::px(0),
        right: RegionCoord::pct_px(1.0, 20),
        bottom: RegionCoord::pct_px(1.0, 20),
        color: CanvasColor::black(),
    };
    let (ideal, _) = Pipeline::new(400, 300).region(reg).plan().unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(420, 320));
    assert_eq!(ideal.layout.resize_to, Size::new(400, 300));
    assert_eq!(ideal.layout.placement, (0, 0));
}

// ── Region + limits ────────────────────────────────────────────────

#[test]
fn region_with_max_limits() {
    // Region pads to 1000×800, limit max to 500×400
    let (ideal, _) = Pipeline::new(800, 600)
        .region(Region::padded(100, CanvasColor::white()))
        .output_limits(OutputLimits {
            max: Some(Size::new(500, 400)),
            ..Default::default()
        })
        .plan()
        .unwrap();
    // Canvas should be within 500×400
    assert!(ideal.layout.canvas.width <= 500);
    assert!(ideal.layout.canvas.height <= 400);
}

// ── Region mutually exclusive with Crop ─────────────────────────

#[test]
fn region_first_wins_over_crop() {
    // Region set first, crop ignored
    let commands = [
        Command::Region(Region::crop(0, 0, 400, 300)),
        Command::Crop(SourceCrop::pixels(100, 100, 200, 200)),
    ];
    let (ideal, _) = compute_layout(&commands, 800, 600, None).unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(400, 300));
}

#[test]
fn crop_first_wins_over_region() {
    // Crop set first, region ignored
    let commands = [
        Command::Crop(SourceCrop::pixels(100, 100, 200, 200)),
        Command::Region(Region::crop(0, 0, 800, 600)),
    ];
    let (ideal, _) = compute_layout(&commands, 800, 600, None).unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(200, 200));
}

// ── SourceCrop::to_region equivalence ──────────────────────────────

#[test]
fn source_crop_to_region_pixels() {
    let crop = SourceCrop::pixels(100, 50, 400, 300);
    let region = crop.to_region();
    // Region from crop should produce same layout as crop directly
    let (crop_layout, _) = Pipeline::new(800, 600).crop(crop).plan().unwrap();
    let (region_layout, _) = Pipeline::new(800, 600).region(region).plan().unwrap();
    assert_eq!(crop_layout.layout.canvas, region_layout.layout.canvas);
    assert_eq!(crop_layout.layout.resize_to, region_layout.layout.resize_to);
    assert_eq!(
        crop_layout.layout.source_crop,
        region_layout.layout.source_crop
    );
}

#[test]
fn source_crop_to_region_percent() {
    let crop = SourceCrop::percent(0.1, 0.1, 0.8, 0.8);
    let region = crop.to_region();
    let (crop_layout, _) = Pipeline::new(1000, 500).crop(crop).plan().unwrap();
    let (region_layout, _) = Pipeline::new(1000, 500).region(region).plan().unwrap();
    assert_eq!(crop_layout.layout.canvas, region_layout.layout.canvas);
    assert_eq!(crop_layout.layout.resize_to, region_layout.layout.resize_to);
}

// ── Region zero dimension rejected ─────────────────────────────────

#[test]
fn region_zero_width_rejected() {
    let result = Pipeline::new(800, 600)
        .region(Region::crop(100, 0, 100, 600))
        .plan();
    assert!(result.is_err());
}

#[test]
fn region_negative_dimension_rejected() {
    let result = Pipeline::new(800, 600)
        .region(Region::crop(500, 0, 100, 600))
        .plan();
    assert!(result.is_err());
}

// ── Pipeline region convenience methods ─────────────────────────────

#[test]
fn pipeline_region_viewport() {
    let (ideal, _) = Pipeline::new(800, 600)
        .region_viewport(100, 100, 700, 500, CanvasColor::Transparent)
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(600, 400));
}

#[test]
fn pipeline_region_pad() {
    let (ideal, _) = Pipeline::new(800, 600)
        .region_pad(30, CanvasColor::white())
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(860, 660));
    assert_eq!(ideal.layout.placement, (30, 30));
}

#[test]
fn pipeline_region_blank() {
    let (ideal, _) = Pipeline::new(800, 600)
        .region_blank(200, 100, CanvasColor::black())
        .plan()
        .unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(200, 100));
    assert!(ideal.layout.source_crop.is_none());
}

// ── Sequential mode ────────────────────────────────────────────────

#[test]
fn sequential_orient_fuses() {
    // Orient commands compose regardless of position
    let commands = [
        Command::AutoOrient(6), // Rotate90
        Command::Crop(SourceCrop::pixels(0, 0, 600, 800)),
        Command::Rotate(Rotation::Rotate90), // + Rotate90 = Rotate180
    ];
    let (ideal, _) = compute_layout_sequential(&commands, 800, 600, None).unwrap();
    assert_eq!(ideal.orientation, Orientation::Rotate180);
}

#[test]
fn sequential_matches_fixed_canonical_order() {
    // When commands are in canonical order with no duplicates,
    // sequential should match fixed mode
    let fixed = Pipeline::new(800, 600)
        .auto_orient(6)
        .crop_pixels(50, 50, 500, 700)
        .fit(300, 300)
        .plan()
        .unwrap();

    let commands = [
        Command::AutoOrient(6),
        Command::Crop(SourceCrop::pixels(50, 50, 500, 700)),
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 300, 300)),
    ];
    let sequential = compute_layout_sequential(&commands, 800, 600, None).unwrap();

    assert_eq!(fixed.0.layout.resize_to, sequential.0.layout.resize_to);
    assert_eq!(fixed.0.layout.canvas, sequential.0.layout.canvas);
    assert_eq!(fixed.0.orientation, sequential.0.orientation);
}

#[test]
fn sequential_multiple_crops_compose() {
    // Second crop refines the first in sequential mode
    let commands = [
        Command::Crop(SourceCrop::pixels(100, 100, 600, 400)), // crop to 600×400
        Command::Crop(SourceCrop::pixels(50, 50, 500, 300)),   // refine: 50,50 within 600×400
    ];
    let (ideal, _) = compute_layout_sequential(&commands, 800, 600, None).unwrap();
    // Second crop is relative to first's viewport (600×400)
    // Position in source: first starts at (100,100), second at (50,50) within that
    // → source position (150, 150), size 500×300
    assert_eq!(ideal.layout.canvas, Size::new(500, 300));
    let crop = ideal.layout.source_crop.unwrap();
    assert_eq!(crop.x, 150);
    assert_eq!(crop.y, 150);
    assert_eq!(crop.width, 500);
    assert_eq!(crop.height, 300);
}

#[test]
fn sequential_last_constrain_wins() {
    // In sequential mode, the last constraint wins
    let commands = [
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 100, 100)),
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 500, 500)),
    ];
    let (ideal, _) = compute_layout_sequential(&commands, 800, 600, None).unwrap();
    // Last constraint (500×500) wins: fit 800×600 into 500×500 → 500×375
    assert_eq!(ideal.layout.resize_to, Size::new(500, 375));
}

#[test]
fn sequential_post_constrain_pad() {
    // Pad after constrain expands the canvas
    let commands = [
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 400, 300)),
        Command::Pad(Padding::uniform(10, CanvasColor::white())),
    ];
    let (ideal, _) = compute_layout_sequential(&commands, 800, 600, None).unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(400, 300));
    assert_eq!(ideal.layout.canvas, Size::new(420, 320));
    assert_eq!(ideal.layout.placement, (10, 10));
}

#[test]
fn sequential_post_constrain_crop() {
    // Crop after constrain trims the canvas
    let commands = [
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 400, 300)),
        Command::Crop(SourceCrop::pixels(50, 50, 300, 200)),
    ];
    let (ideal, _) = compute_layout_sequential(&commands, 800, 600, None).unwrap();
    assert_eq!(ideal.layout.resize_to, Size::new(400, 300));
    assert_eq!(ideal.layout.canvas, Size::new(300, 200));
}

#[test]
fn sequential_crop_constrain_pad_crop() {
    // crop → constrain → pad → crop (post-constrain trim)
    let commands = [
        Command::Crop(SourceCrop::pixels(0, 0, 400, 300)),
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 200, 150)),
        Command::Pad(Padding::uniform(20, CanvasColor::black())),
        Command::Crop(SourceCrop::pixels(10, 10, 220, 170)),
    ];
    let (ideal, _) = compute_layout_sequential(&commands, 800, 600, None).unwrap();
    // Crop to 400×300, fit to 200×150, pad 20 all sides → 240×190
    // Post-constrain crop: 10,10,220,170 → canvas=220×170
    assert_eq!(ideal.layout.canvas, Size::new(220, 170));
}

#[test]
fn sequential_with_limits() {
    let commands = [Command::Constrain(Constraint::new(
        ConstraintMode::Fit,
        2000,
        2000,
    ))];
    let limits = OutputLimits {
        max: Some(Size::new(500, 500)),
        ..Default::default()
    };
    let (ideal, _) = compute_layout_sequential(&commands, 800, 600, Some(&limits)).unwrap();
    assert!(ideal.layout.canvas.width <= 500);
    assert!(ideal.layout.canvas.height <= 500);
}

#[test]
fn sequential_empty_commands() {
    let (ideal, _) = compute_layout_sequential(&[], 800, 600, None).unwrap();
    assert_eq!(ideal.layout.canvas, Size::new(800, 600));
    assert_eq!(ideal.layout.resize_to, Size::new(800, 600));
    assert_eq!(ideal.orientation, Orientation::Identity);
}

#[test]
fn sequential_via_free_function() {
    let commands = [
        Command::AutoOrient(6),
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 300, 300)),
    ];
    let (ideal, _) = compute_layout_sequential(&commands, 800, 600, None).unwrap();
    assert_eq!(ideal.orientation, Orientation::Rotate90);
    // 600×800 oriented, fit 300×300 → 225×300
    assert_eq!(ideal.layout.resize_to, Size::new(225, 300));
}

#[test]
fn sequential_post_constrain_region() {
    // Region after constrain redefines the canvas viewport
    let commands = [
        Command::Constrain(Constraint::new(ConstraintMode::Fit, 400, 300)),
        Command::Region(Region {
            left: RegionCoord::px(-20),
            top: RegionCoord::px(-20),
            right: RegionCoord::pct_px(1.0, 20),
            bottom: RegionCoord::pct_px(1.0, 20),
            color: CanvasColor::white(),
        }),
    ];
    let (ideal, _) = compute_layout_sequential(&commands, 800, 600, None).unwrap();
    // Canvas should be expanded by 40 in each direction
    assert_eq!(ideal.layout.canvas, Size::new(440, 340));
}

// ---- Regression: u32 -> i32 cast + negate must not panic on
//      adversarial inputs ----

#[test]
fn region_padded_no_overflow_on_max_amount() {
    // amount = u32::MAX would previously cast to i32::MIN and
    // `-(i32::MIN)` panics in debug, wraps in release.
    let r = Region::padded(u32::MAX, CanvasColor::Transparent);
    // Saturating cast keeps the offset representable.
    assert_eq!(r.left.pixels, -i32::MAX);
    assert_eq!(r.top.pixels, -i32::MAX);
    assert_eq!(r.right.pixels, i32::MAX);
    assert_eq!(r.bottom.pixels, i32::MAX);
}

#[test]
fn region_blank_no_overflow_on_max_dims() {
    // width/height near u32::MAX would previously cast to i32::MIN
    // and `-w - 1` panic. Saturating cap keeps it safe.
    let r = Region::blank(u32::MAX, u32::MAX, CanvasColor::Transparent);
    // -((i32::MAX - 1)) - 1 == -i32::MAX
    assert_eq!(r.left.pixels, -i32::MAX);
    assert_eq!(r.top.pixels, -i32::MAX);
    assert_eq!(r.right.pixels, -1);
    assert_eq!(r.bottom.pixels, -1);
}

#[test]
fn codec_layout_new_no_overflow_on_max_canvas() {
    // u32::MAX.div_ceil(16) * 16 = 2^32 (overflow). Verify the
    // saturating fallback produces a valid (clamped) layout instead
    // of panicking or wrapping to zero.
    let cl = CodecLayout::new(Size::new(u32::MAX, u32::MAX), Subsampling::S420);
    // Extended dims fit in u32 and are divisible by mcu dims.
    assert_eq!(cl.luma.extended.width % cl.mcu_size.width, 0);
    assert_eq!(cl.luma.extended.height % cl.mcu_size.height, 0);
    assert!(cl.luma.extended.width >= u32::MAX - cl.mcu_size.width);
    assert!(cl.luma.extended.height >= u32::MAX - cl.mcu_size.height);
}

#[test]
fn pre_region_pad_no_overflow_on_max_amount() {
    // The pre-constrain pad-as-region path also did `-(p.left as i32)`.
    let commands = [Command::Pad(Padding::new(
        u32::MAX,
        u32::MAX,
        u32::MAX,
        u32::MAX,
        CanvasColor::Transparent,
    ))];
    // Should not panic even with adversarial padding values.
    let _ = compute_layout_sequential(&commands, 100, 100, None);
}
