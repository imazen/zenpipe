use super::*;
use zenlayout::{
    CanvasColor, Constraint, ConstraintMode, DecoderOffer, LayoutPlan, Orientation, Pipeline, Rect,
    Size,
};

/// Create a test image where each pixel has a unique value based on position.
fn make_test_image(w: u32, h: u32, ch: usize) -> Vec<u8> {
    let mut img = vec![0u8; w as usize * h as usize * ch];
    for y in 0..h {
        for x in 0..w {
            let off = (y as usize * w as usize + x as usize) * ch;
            let val = ((y * w + x) % 251) as u8; // prime mod to avoid collisions
            for c in 0..ch {
                img[off + c] = val.wrapping_add(c as u8 * 60);
            }
        }
    }
    img
}

/// Get pixel at (x, y) from a tightly-packed buffer.
fn get_pixel(buf: &[u8], w: u32, x: u32, y: u32, ch: usize) -> &[u8] {
    let off = (y as usize * w as usize + x as usize) * ch;
    &buf[off..off + ch]
}

// -----------------------------------------------------------------------
// Test 1: orient_all_8 — 4×3 image with unique pixels, verify all 8
// -----------------------------------------------------------------------
#[test]
fn orient_all_8() {
    let w = 4u32;
    let h = 3u32;
    let ch = 3usize;
    let img = make_test_image(w, h, ch);

    // Identity
    let (out, ow, oh) = orient_image(&img, w, h, Orientation::Identity, ch as u8);
    assert_eq!((ow, oh), (4, 3));
    assert_eq!(out, img);

    // FlipH: (x,y) → (w-1-x, y)
    let (out, ow, oh) = orient_image(&img, w, h, Orientation::FlipH, ch as u8);
    assert_eq!((ow, oh), (4, 3));
    assert_eq!(get_pixel(&out, ow, 3, 0, ch), get_pixel(&img, w, 0, 0, ch));
    assert_eq!(get_pixel(&out, ow, 0, 0, ch), get_pixel(&img, w, 3, 0, ch));

    // FlipV: (x,y) → (x, h-1-y)
    let (out, ow, oh) = orient_image(&img, w, h, Orientation::FlipV, ch as u8);
    assert_eq!((ow, oh), (4, 3));
    assert_eq!(get_pixel(&out, ow, 0, 2, ch), get_pixel(&img, w, 0, 0, ch));
    assert_eq!(get_pixel(&out, ow, 0, 0, ch), get_pixel(&img, w, 0, 2, ch));

    // Rotate90: (x,y) → (h-1-y, x), output is h×w
    let (out, ow, oh) = orient_image(&img, w, h, Orientation::Rotate90, ch as u8);
    assert_eq!((ow, oh), (3, 4)); // swapped
    assert_eq!(get_pixel(&out, ow, 2, 0, ch), get_pixel(&img, w, 0, 0, ch));
    assert_eq!(get_pixel(&out, ow, 0, 0, ch), get_pixel(&img, w, 0, 2, ch));

    // Rotate180: (x,y) → (w-1-x, h-1-y)
    let (out, ow, oh) = orient_image(&img, w, h, Orientation::Rotate180, ch as u8);
    assert_eq!((ow, oh), (4, 3));
    assert_eq!(get_pixel(&out, ow, 3, 2, ch), get_pixel(&img, w, 0, 0, ch));
    assert_eq!(get_pixel(&out, ow, 0, 0, ch), get_pixel(&img, w, 3, 2, ch));

    // Rotate270: (x,y) → (y, w-1-x), output is h×w
    let (out, ow, oh) = orient_image(&img, w, h, Orientation::Rotate270, ch as u8);
    assert_eq!((ow, oh), (3, 4));
    // source (0,0) → dest (0, 3)
    assert_eq!(get_pixel(&out, ow, 0, 3, ch), get_pixel(&img, w, 0, 0, ch));
    // source (0,2) → dest (2, 3)
    assert_eq!(get_pixel(&out, ow, 2, 3, ch), get_pixel(&img, w, 0, 2, ch));

    // Transpose: (x,y) → (y, x), output is h×w
    let (out, ow, oh) = orient_image(&img, w, h, Orientation::Transpose, ch as u8);
    assert_eq!((ow, oh), (3, 4));
    assert_eq!(get_pixel(&out, ow, 0, 0, ch), get_pixel(&img, w, 0, 0, ch));
    assert_eq!(get_pixel(&out, ow, 1, 0, ch), get_pixel(&img, w, 0, 1, ch));
    assert_eq!(get_pixel(&out, ow, 0, 1, ch), get_pixel(&img, w, 1, 0, ch));

    // Transverse: (x,y) → (h-1-y, w-1-x), output is h×w
    let (out, ow, oh) = orient_image(&img, w, h, Orientation::Transverse, ch as u8);
    assert_eq!((ow, oh), (3, 4));
    assert_eq!(get_pixel(&out, ow, 2, 3, ch), get_pixel(&img, w, 0, 0, ch));
}

// -----------------------------------------------------------------------
// Test 2: orient_roundtrip — apply then inverse → identity
// -----------------------------------------------------------------------
#[test]
fn orient_roundtrip() {
    let w = 5u32;
    let h = 7u32;
    let ch = 4usize;
    let img = make_test_image(w, h, ch);

    for orient in [
        Orientation::FlipH,
        Orientation::FlipV,
        Orientation::Rotate90,
        Orientation::Rotate180,
        Orientation::Rotate270,
        Orientation::Transpose,
        Orientation::Transverse,
    ] {
        let (fwd, fw, fh) = orient_image(&img, w, h, orient, ch as u8);
        let inv = orient.inverse();
        let (back, bw, bh) = orient_image(&fwd, fw, fh, inv, ch as u8);
        assert_eq!((bw, bh), (w, h), "roundtrip dims for {orient:?}");
        assert_eq!(back, img, "roundtrip pixels for {orient:?}");
    }
}

// -----------------------------------------------------------------------
// Test 3: extract_rect_basic — 10×10 gradient, extract 5×5 sub-rect
// -----------------------------------------------------------------------
#[test]
fn extract_rect_basic() {
    let w = 10u32;
    let ch = 3usize;
    let img = make_test_image(w, 10, ch);

    let sub = extract_rect(&img, w, 2, 3, 5, 5, ch);
    assert_eq!(sub.len(), 5 * 5 * ch);

    // Verify a few pixels
    for dy in 0..5u32 {
        for dx in 0..5u32 {
            let expected = get_pixel(&img, w, 2 + dx, 3 + dy, ch);
            let got = get_pixel(&sub, 5, dx, dy, ch);
            assert_eq!(got, expected, "pixel ({dx},{dy})");
        }
    }
}

// -----------------------------------------------------------------------
// Test 4: canvas_fill_and_place — 5×5 red on 10×10 white at (2,2)
// -----------------------------------------------------------------------
#[test]
fn canvas_fill_and_place() {
    let ch = 4usize;
    let format = PixelFormat::RGBA8_SRGB;
    let white = canvas_color_to_pixel(&CanvasColor::white(), format);
    assert_eq!(white, vec![255, 255, 255, 255]);

    let mut canvas = fill_canvas(10, 10, &white);
    assert_eq!(canvas.len(), 10 * 10 * 4);

    // 5×5 red image
    let red_pixel = [255u8, 0, 0, 255];
    let red_img: Vec<u8> = red_pixel.iter().copied().cycle().take(5 * 5 * 4).collect();

    place_on_canvas(&mut canvas, 10, 10, &red_img, 5, 5, 2, 2, ch);

    // Check a white pixel outside the placed area
    assert_eq!(get_pixel(&canvas, 10, 0, 0, ch), &[255, 255, 255, 255]);
    assert_eq!(get_pixel(&canvas, 10, 1, 1, ch), &[255, 255, 255, 255]);

    // Check a red pixel inside the placed area
    assert_eq!(get_pixel(&canvas, 10, 2, 2, ch), &[255, 0, 0, 255]);
    assert_eq!(get_pixel(&canvas, 10, 6, 6, ch), &[255, 0, 0, 255]);

    // Check boundary
    assert_eq!(get_pixel(&canvas, 10, 7, 2, ch), &[255, 255, 255, 255]);
}

// -----------------------------------------------------------------------
// Test 5: canvas_negative_placement — partial offscreen
// -----------------------------------------------------------------------
#[test]
fn canvas_negative_placement() {
    let ch = 3usize;
    let bg = vec![0u8; ch];
    let mut canvas = fill_canvas(10, 10, &bg);

    // 6×6 image with unique pixels
    let img = make_test_image(6, 6, ch);

    // Place at (-2, -3): only the bottom-right 4×3 of the image is visible
    place_on_canvas(&mut canvas, 10, 10, &img, 6, 6, -2, -3, ch);

    // Canvas pixel (0,0) should be image pixel (2,3)
    assert_eq!(
        get_pixel(&canvas, 10, 0, 0, ch),
        get_pixel(&img, 6, 2, 3, ch)
    );
    // Canvas pixel (3,2) should be image pixel (5,5)
    assert_eq!(
        get_pixel(&canvas, 10, 3, 2, ch),
        get_pixel(&img, 6, 5, 5, ch)
    );
    // Canvas pixel (4,0) should be background (image only 4 wide visible)
    assert_eq!(get_pixel(&canvas, 10, 4, 0, ch), &[0, 0, 0]);
}

// -----------------------------------------------------------------------
// Test 6: edge_replicate_basic — 6×6 canvas with 4×4 content
// -----------------------------------------------------------------------
#[test]
fn edge_replicate_basic() {
    let ch = 3usize;
    let cw = 6u32;
    let ch_ = 6u32;
    let content_w = 4u32;
    let content_h = 4u32;
    let img = make_test_image(cw, ch_, ch);
    let mut buf = img.clone();

    replicate_edges(&mut buf, cw, ch_, content_w, content_h, ch);

    // Right extension: pixel (4,0) and (5,0) should match (3,0)
    assert_eq!(get_pixel(&buf, cw, 4, 0, ch), get_pixel(&buf, cw, 3, 0, ch));
    assert_eq!(get_pixel(&buf, cw, 5, 0, ch), get_pixel(&buf, cw, 3, 0, ch));

    // Right extension on row 2
    assert_eq!(get_pixel(&buf, cw, 5, 2, ch), get_pixel(&buf, cw, 3, 2, ch));

    // Bottom extension: row 4 and 5 should match row 3 (after right-extend)
    let stride = cw as usize * ch;
    let row3 = &buf[3 * stride..4 * stride].to_vec();
    assert_eq!(&buf[4 * stride..5 * stride], row3.as_slice());
    assert_eq!(&buf[5 * stride..6 * stride], row3.as_slice());
}

// -----------------------------------------------------------------------
// Test 7: identity_plan_passthrough — no-op plan returns identical pixels
// -----------------------------------------------------------------------
#[test]
fn identity_plan_passthrough() {
    let w = 8u32;
    let h = 6u32;
    let ch = 4usize;
    let format = PixelFormat::RGBA8_SRGB;
    let img = make_test_image(w, h, ch);

    let plan = LayoutPlan::identity(Size::new(w, h));

    let result = execute_layout(&img, w, h, &plan, format, Filter::Lanczos);
    assert_eq!(result, img);
}

// -----------------------------------------------------------------------
// Test 8: full_pipeline_fit_pad — Pipeline FitPad → execute, verify dims + padding
// -----------------------------------------------------------------------
#[test]
fn full_pipeline_fit_pad() {
    let src_w = 100u32;
    let src_h = 50u32;
    let ch = 4usize;
    let format = PixelFormat::RGBA8_SRGB;
    let img = make_test_image(src_w, src_h, ch);

    let (ideal, request) = Pipeline::new(src_w, src_h).fit_pad(80, 80).plan().unwrap();

    let offer = DecoderOffer::full_decode(src_w, src_h);
    let plan = ideal.finalize(&request, &offer);

    // FitPad 100×50 into 80×80: resize to 80×40, pad to 80×80
    assert_eq!(plan.canvas, Size::new(80, 80));
    assert_eq!(plan.resize_to, Size::new(80, 40));

    let result = execute_layout(&img, src_w, src_h, &plan, format, Filter::Lanczos);
    assert_eq!(result.len(), 80 * 80 * ch);

    // The padding area (top rows) should be transparent (default canvas color)
    // Placement should center the 80×40 image vertically: y = (80-40)/2 = 20
    assert_eq!(plan.placement.1, 20);
    // Top-left corner should be transparent
    assert_eq!(get_pixel(&result, 80, 0, 0, ch), &[0, 0, 0, 0]);
    // A pixel in the image area should be non-zero (most likely)
    let mid_pixel = get_pixel(&result, 80, 40, 40, ch);
    assert!(
        mid_pixel.iter().any(|&b| b != 0),
        "center pixel should have content"
    );
}

// -----------------------------------------------------------------------
// Test 9: full_pipeline_orientation — auto_orient + resize
// -----------------------------------------------------------------------
#[test]
fn full_pipeline_orientation() {
    // Source is 60×40 but stored as EXIF 6 (Rotate90), so logical is 40×60
    let stored_w = 60u32;
    let stored_h = 40u32;
    let ch = 4usize;
    let format = PixelFormat::RGBA8_SRGB;
    let img = make_test_image(stored_w, stored_h, ch);

    let (ideal, request) = Pipeline::new(stored_w, stored_h)
        .auto_orient(6) // Rotate90: logical becomes 40×60
        .within(20, 30) // Fit 40×60 within 20×30 → 20×30
        .plan()
        .unwrap();

    let offer = DecoderOffer::full_decode(stored_w, stored_h);
    let plan = ideal.finalize(&request, &offer);

    let result = execute_layout(&img, stored_w, stored_h, &plan, format, Filter::Lanczos);
    assert_eq!(
        result.len(),
        plan.canvas.width as usize * plan.canvas.height as usize * ch
    );
    assert_eq!(plan.canvas, Size::new(20, 30));
}

// -----------------------------------------------------------------------
// Test 10: zero_copy_trim_matches_explicit — stride-based trim == extract + resize
// -----------------------------------------------------------------------
#[test]
fn zero_copy_trim_matches_explicit() {
    let src_w = 20u32;
    let src_h = 20u32;
    let ch = 4usize;
    let format = PixelFormat::RGBA8_SRGB;
    let img = make_test_image(src_w, src_h, ch);

    let trim = Rect::new(5, 5, 10, 10);

    // Method A: explicit extract + resize
    let extracted = extract_rect(&img, src_w, trim.x, trim.y, trim.width, trim.height, ch);
    let config_a = zenresize::ResizeConfig::builder(10, 10, 6, 6)
        .filter(Filter::Lanczos)
        .format(format.clone())
        .build();
    let result_a = Resizer::new(&config_a).resize_u8(&extracted);

    // Method B: via execute_layout with trim (uses zero-copy stride path)
    let target = Size::new(6, 6);
    let plan = LayoutPlan::identity(target)
        .with_trim(trim)
        .with_resize_to(target)
        .with_canvas(target);

    let result_b = execute_layout(&img, src_w, src_h, &plan, format, Filter::Lanczos);

    assert_eq!(result_a.len(), result_b.len());
    assert_eq!(
        result_a, result_b,
        "zero-copy trim must match explicit extract+resize"
    );
}

// -----------------------------------------------------------------------
// Test 11: execute_with_offer — decoder handles orientation
// -----------------------------------------------------------------------
#[test]
fn execute_with_offer_decoder_orients() {
    // Source is 60×40, EXIF 6 (Rotate90). Logical = 40×60.
    let stored_w = 60u32;
    let stored_h = 40u32;
    let ch = 4usize;
    let format = PixelFormat::RGBA8_SRGB;
    let stored_img = make_test_image(stored_w, stored_h, ch);

    let (ideal, request) = Pipeline::new(stored_w, stored_h)
        .auto_orient(6)
        .within(20, 30)
        .plan()
        .unwrap();

    // Simulate decoder applying orientation: output is 40×60 (already rotated)
    let (oriented_img, ow, oh) = orient_image(
        &stored_img,
        stored_w,
        stored_h,
        Orientation::Rotate90,
        ch as u8,
    );
    assert_eq!((ow, oh), (40, 60));

    let offer = DecoderOffer::full_decode(ow, oh).with_orientation_applied(Orientation::Rotate90);

    let result = execute_with_offer(
        &oriented_img,
        &ideal,
        &request,
        &offer,
        format.clone(),
        Filter::Lanczos,
    );
    assert_eq!(result.len(), 20 * 30 * ch);

    // Compare against full_decode path where we orient ourselves
    let offer_full = DecoderOffer::full_decode(stored_w, stored_h);
    let result_full = execute_with_offer(
        &stored_img,
        &ideal,
        &request,
        &offer_full,
        format,
        Filter::Lanczos,
    );
    assert_eq!(result_full.len(), 20 * 30 * ch);

    // Both paths should produce the same output
    assert_eq!(result, result_full);
}

// -----------------------------------------------------------------------
// Test 12: execute_secondary — gain map full decode
// -----------------------------------------------------------------------
#[test]
fn execute_secondary_gain_map() {
    let sdr_w = 400u32;
    let sdr_h = 300u32;
    let gm_w = 100u32; // 1/4 scale gain map
    let gm_h = 75u32;
    let ch = 4usize;
    let format = PixelFormat::RGBA8_SRGB;
    let gm_img = make_test_image(gm_w, gm_h, ch);

    // Primary: auto_orient(6) + fit(200, 200)
    // EXIF 6 = Rotate90, so logical SDR = 300×400, fit → 150×200
    let (sdr_ideal, sdr_req) = Pipeline::new(sdr_w, sdr_h)
        .auto_orient(6)
        .fit(200, 200)
        .plan()
        .unwrap();

    // Full decode convenience path
    let result = execute_secondary(
        &gm_img,
        &sdr_ideal,
        Size::new(sdr_w, sdr_h),
        Size::new(gm_w, gm_h),
        None,
        format,
        Filter::Lanczos,
    );

    let result_pixels = result.len() / ch;
    assert!(result_pixels > 0, "secondary should produce output");

    // Verify orientation matches primary
    let (gm_ideal, gm_req) =
        sdr_ideal.derive_secondary(Size::new(sdr_w, sdr_h), Size::new(gm_w, gm_h), None);
    let gm_offer = DecoderOffer::full_decode(gm_w, gm_h);
    let gm_plan = gm_ideal.finalize(&gm_req, &gm_offer);
    let sdr_offer = DecoderOffer::full_decode(sdr_w, sdr_h);
    let sdr_plan = sdr_ideal.finalize(&sdr_req, &sdr_offer);
    assert_eq!(
        sdr_plan.remaining_orientation, gm_plan.remaining_orientation,
        "secondary must have same orientation as primary"
    );

    assert_eq!(
        result.len(),
        gm_plan.canvas.width as usize * gm_plan.canvas.height as usize * ch
    );
}

// -----------------------------------------------------------------------
// Test 12b: secondary negotiation via derive_secondary + execute_with_offer
// -----------------------------------------------------------------------
#[test]
fn secondary_negotiated_decoder_orients() {
    let sdr_w = 400u32;
    let sdr_h = 300u32;
    let gm_w = 100u32;
    let gm_h = 75u32;
    let ch = 4usize;
    let format = PixelFormat::RGBA8_SRGB;
    let gm_stored = make_test_image(gm_w, gm_h, ch);

    let (sdr_ideal, _sdr_req) = Pipeline::new(sdr_w, sdr_h)
        .auto_orient(6) // Rotate90
        .fit(200, 200)
        .plan()
        .unwrap();

    // Step 1: derive secondary → get request hints
    let (gm_ideal, gm_request) =
        sdr_ideal.derive_secondary(Size::new(sdr_w, sdr_h), Size::new(gm_w, gm_h), None);

    // Step 2: decoder applies orientation using the hints
    let (gm_oriented, ow, oh) =
        orient_image(&gm_stored, gm_w, gm_h, Orientation::Rotate90, ch as u8);

    let gm_offer =
        DecoderOffer::full_decode(ow, oh).with_orientation_applied(Orientation::Rotate90);

    // Step 3: execute with offer — same function as primary
    let result_negotiated = execute_with_offer(
        &gm_oriented,
        &gm_ideal,
        &gm_request,
        &gm_offer,
        format.clone(),
        Filter::Lanczos,
    );

    // Compare against full decode convenience path
    let result_full = execute_secondary(
        &gm_stored,
        &sdr_ideal,
        Size::new(sdr_w, sdr_h),
        Size::new(gm_w, gm_h),
        None,
        format,
        Filter::Lanczos,
    );

    assert_eq!(result_negotiated.len(), result_full.len());
    assert_eq!(
        result_negotiated, result_full,
        "negotiated secondary must match full-decode secondary"
    );
}

// -----------------------------------------------------------------------
// Test 13: execute_with_offer matches execute for full decode
// -----------------------------------------------------------------------
#[test]
fn execute_with_offer_full_decode_matches_execute() {
    let w = 80u32;
    let h = 60u32;
    let ch = 4usize;
    let format = PixelFormat::RGBA8_SRGB;
    let img = make_test_image(w, h, ch);

    let (ideal, request) = Pipeline::new(w, h).fit(40, 40).plan().unwrap();

    let result_exec = execute(&img, &ideal, format.clone(), Filter::Lanczos);
    let offer = DecoderOffer::full_decode(w, h);
    let result_offer = execute_with_offer(&img, &ideal, &request, &offer, format, Filter::Lanczos);

    assert_eq!(result_exec, result_offer);
}

// -----------------------------------------------------------------------
// Test 14: execute works for secondary plane directly
// -----------------------------------------------------------------------
#[test]
fn execute_works_for_secondary_ideal() {
    let sdr_w = 400u32;
    let sdr_h = 300u32;
    let gm_w = 100u32;
    let gm_h = 75u32;
    let ch = 4usize;
    let format = PixelFormat::RGBA8_SRGB;
    let gm_img = make_test_image(gm_w, gm_h, ch);

    let (sdr_ideal, _sdr_req) = Pipeline::new(sdr_w, sdr_h)
        .auto_orient(6)
        .fit(200, 200)
        .plan()
        .unwrap();

    // derive_secondary + execute should match execute_secondary
    let (gm_ideal, _gm_req) =
        sdr_ideal.derive_secondary(Size::new(sdr_w, sdr_h), Size::new(gm_w, gm_h), None);

    let result_direct = execute(&gm_img, &gm_ideal, format.clone(), Filter::Lanczos);
    let result_convenience = execute_secondary(
        &gm_img,
        &sdr_ideal,
        Size::new(sdr_w, sdr_h),
        Size::new(gm_w, gm_h),
        None,
        format,
        Filter::Lanczos,
    );

    assert_eq!(result_direct, result_convenience);
}

// -----------------------------------------------------------------------
// Test 15: no background matches execute_layout
// -----------------------------------------------------------------------
#[test]
fn execute_with_no_background_matches_plain() {
    let w = 80u32;
    let h = 60u32;
    let ch = 4usize;
    let format = PixelFormat::RGBA8_SRGB;
    let img = make_test_image(w, h, ch);

    let (ideal, request) = Pipeline::new(w, h).fit(40, 40).plan().unwrap();
    let offer = DecoderOffer::full_decode(w, h);
    let plan = ideal.finalize(&request, &offer);

    let result_plain = execute_layout(&img, w, h, &plan, format.clone(), Filter::Lanczos);
    let result_bg = execute_layout_with_background(
        &img,
        w,
        h,
        &plan,
        format,
        Filter::Lanczos,
        zenresize::NoBackground,
    )
    .unwrap();

    assert_eq!(result_plain, result_bg);
}

// -----------------------------------------------------------------------
// Test 16: solid opaque white bg + FitPad → padding is white, content composited
// -----------------------------------------------------------------------
#[test]
fn execute_with_solid_white_bg_fit_pad() {
    let src_w = 100u32;
    let src_h = 50u32;
    let ch = 4usize;
    let format = PixelFormat::RGBA8_SRGB;
    // Semi-transparent RGBA image
    let mut img = vec![0u8; src_w as usize * src_h as usize * ch];
    for pixel in img.chunks_exact_mut(ch) {
        pixel[0] = 200; // R
        pixel[1] = 100; // G
        pixel[2] = 50; // B
        pixel[3] = 128; // A = 50%
    }

    let (ideal, request) = Pipeline::new(src_w, src_h)
        .constrain(
            Constraint::new(ConstraintMode::FitPad, 80, 80).canvas_color(CanvasColor::white()),
        )
        .plan()
        .unwrap();

    let offer = DecoderOffer::full_decode(src_w, src_h);
    let plan = ideal.finalize(&request, &offer);

    // FitPad 100×50 → 80×80: resize to 80×40, pad to 80×80
    assert_eq!(plan.canvas, Size::new(80, 80));
    assert_eq!(plan.resize_to, Size::new(80, 40));
    let py = plan.placement.1; // vertical offset (should be 20)

    let bg = zenresize::SolidBackground::white(format.clone());
    let result =
        execute_layout_with_background(&img, src_w, src_h, &plan, format, Filter::Lanczos, bg)
            .unwrap();

    assert_eq!(result.len(), 80 * 80 * ch);

    // Padding area (top rows before py) should be white (255,255,255,255)
    let top_pixel = get_pixel(&result, 80, 0, 0, ch);
    assert_eq!(top_pixel, &[255, 255, 255, 255], "padding should be white");

    // Bottom padding should also be white
    let bottom_pixel = get_pixel(&result, 80, 0, 79, ch);
    assert_eq!(bottom_pixel, &[255, 255, 255, 255], "bottom padding white");

    // Content area should be fully opaque (composited over white)
    let content_pixel = get_pixel(&result, 80, 40, (py + 20) as u32, ch);
    assert_eq!(content_pixel[3], 255, "composited content should be opaque");

    // Content RGB should be blended (not raw input values)
    // With 50% alpha over white: out ≈ fg * 0.5 + white * 0.5
    // Not testing exact values due to sRGB conversion, just that it's not pure white
    assert!(content_pixel[0] > 200, "red channel should be bright");
    assert!(
        content_pixel[0] < 255,
        "red channel should not be pure white"
    );
}

// -----------------------------------------------------------------------
// Test 17: transparent background matches no background
// -----------------------------------------------------------------------
#[test]
fn execute_transparent_bg_matches_no_bg() {
    let w = 60u32;
    let h = 40u32;
    let ch = 4usize;
    let format = PixelFormat::RGBA8_SRGB;
    let img = make_test_image(w, h, ch);

    let (ideal, request) = Pipeline::new(w, h).fit(30, 30).plan().unwrap();
    let offer = DecoderOffer::full_decode(w, h);
    let plan = ideal.finalize(&request, &offer);

    let result_no_bg = execute_layout_with_background(
        &img,
        w,
        h,
        &plan,
        format.clone(),
        Filter::Lanczos,
        zenresize::NoBackground,
    )
    .unwrap();

    let transparent_bg = zenresize::SolidBackground::transparent(format.clone());
    let result_transparent =
        execute_layout_with_background(&img, w, h, &plan, format, Filter::Lanczos, transparent_bg)
            .unwrap();

    assert_eq!(result_no_bg, result_transparent);
}

// -----------------------------------------------------------------------
// Test 18: rejects premultiplied input
// -----------------------------------------------------------------------
#[test]
fn execute_rejects_premultiplied() {
    let w = 10u32;
    let h = 10u32;
    let ch = 4usize;
    let format = PixelFormat::new(
        PixelFormat::RGBA8_SRGB.layout(),
        PixelFormat::RGBA8_SRGB
            .color()
            .clone()
            .with_alpha(AlphaMode::Premultiplied),
    )
    .unwrap();
    let img = vec![128u8; w as usize * h as usize * ch];

    let (ideal, request) = Pipeline::new(w, h).fit(5, 5).plan().unwrap();
    let offer = DecoderOffer::full_decode(w, h);
    let plan = ideal.finalize(&request, &offer);

    let bg = zenresize::SolidBackground::white(format.clone());
    let result = execute_layout_with_background(&img, w, h, &plan, format, Filter::Lanczos, bg);

    assert!(matches!(
        result.as_ref().map_err(|e| e.error()),
        Err(&CompositeError::PremultipliedInput)
    ));
}

// -----------------------------------------------------------------------
// Test 19: config_from_plan with trim → SourceRegion
// -----------------------------------------------------------------------
#[test]
fn config_from_plan_trim_to_source_region() {
    let src_w = 100u32;
    let src_h = 80u32;
    let format = PixelFormat::RGBA8_SRGB;

    // Trim 20,10,60,50 → resize to 30×25
    let plan = LayoutPlan::identity(Size::new(30, 25))
        .with_trim(Rect::new(20, 10, 60, 50))
        .with_resize_to(Size::new(30, 25))
        .with_canvas(Size::new(30, 25));

    let config = config_from_plan(src_w, src_h, &plan, format, Filter::Lanczos);

    // Source region should match trim
    let region = config
        .source_region
        .as_ref()
        .expect("should have source region");
    assert_eq!(region.x, 20);
    assert_eq!(region.y, 10);
    assert_eq!(region.width, 60);
    assert_eq!(region.height, 50);

    // Resize dimensions
    assert_eq!(config.out_width, 30);
    assert_eq!(config.out_height, 25);

    // No padding (canvas == resize_to)
    assert!(config.padding.is_none());
}

// -----------------------------------------------------------------------
// Test 20: config_from_plan with FitPad → Padding
// -----------------------------------------------------------------------
#[test]
fn config_from_plan_fit_pad_to_padding() {
    let src_w = 100u32;
    let src_h = 50u32;
    let format = PixelFormat::RGBA8_SRGB;

    let (ideal, request) = Pipeline::new(src_w, src_h)
        .constrain(
            Constraint::new(ConstraintMode::FitPad, 80, 80).canvas_color(CanvasColor::white()),
        )
        .plan()
        .unwrap();

    let offer = DecoderOffer::full_decode(src_w, src_h);
    let plan = ideal.finalize(&request, &offer);

    // FitPad 100×50 into 80×80: resize to 80×40, pad to 80×80
    assert_eq!(plan.resize_to, Size::new(80, 40));
    assert_eq!(plan.canvas, Size::new(80, 80));

    let config = config_from_plan(src_w, src_h, &plan, format, Filter::Lanczos);

    // Resize target
    assert_eq!(config.out_width, 80);
    assert_eq!(config.out_height, 40);

    // Padding: centered vertically → 20px top, 20px bottom
    let padding = config.padding.as_ref().expect("should have padding");
    assert_eq!(padding.top, 20);
    assert_eq!(padding.bottom, 20);
    assert_eq!(padding.left, 0);
    assert_eq!(padding.right, 0);

    // Canvas color is white sRGB → [1.0, 1.0, 1.0, 1.0]
    assert_eq!(padding.color, [1.0, 1.0, 1.0, 1.0]);

    // Total output dimensions
    assert_eq!(config.total_output_width(), 80);
    assert_eq!(config.total_output_height(), 80);
}

// -----------------------------------------------------------------------
// Test 21: config_from_plan pre-inverts dimensions for rotation
// -----------------------------------------------------------------------
#[test]
fn config_from_plan_swaps_dims_for_rotation() {
    let format = PixelFormat::RGBA8_SRGB;
    // Plan says resize_to = 20x10 (post-orient), orientation = Rotate90 (swaps axes)
    // So the resize config should target 10x20 (pre-orient)
    let plan =
        LayoutPlan::identity(Size::new(20, 10)).with_remaining_orientation(Orientation::Rotate90);

    let config = config_from_plan(30, 30, &plan, format, Filter::Lanczos);
    assert_eq!(config.out_width, 10); // swapped
    assert_eq!(config.out_height, 20); // swapped
}

// -----------------------------------------------------------------------
// Test 22: streaming_from_plan matches execute_layout for identity plans
// -----------------------------------------------------------------------
#[test]
fn streaming_from_plan_matches_execute_layout() {
    let src_w = 100u32;
    let src_h = 50u32;
    let ch = 4usize;
    let format = PixelFormat::RGBA8_SRGB;
    let img = make_test_image(src_w, src_h, ch);

    let (ideal, request) = Pipeline::new(src_w, src_h)
        .constrain(
            Constraint::new(ConstraintMode::FitPad, 80, 80).canvas_color(CanvasColor::white()),
        )
        .plan()
        .unwrap();

    let offer = DecoderOffer::full_decode(src_w, src_h);
    let plan = ideal.finalize(&request, &offer);

    // Fullframe path
    let result_fullframe =
        execute_layout(&img, src_w, src_h, &plan, format.clone(), Filter::Lanczos);

    // Streaming path
    let mut stream = streaming_from_plan(src_w, src_h, &plan, format, Filter::Lanczos);

    let row_len = src_w as usize * ch;
    let mut output_rows: Vec<Vec<u8>> = Vec::new();

    for y in 0..src_h {
        let row = &img[y as usize * row_len..(y as usize + 1) * row_len];
        stream.push_row(row).unwrap();
        while let Some(out) = stream.next_output_row() {
            output_rows.push(out.to_vec());
        }
    }
    stream.finish();
    while let Some(out) = stream.next_output_row() {
        output_rows.push(out.to_vec());
    }

    let streaming_result: Vec<u8> = output_rows.into_iter().flatten().collect();
    assert_eq!(streaming_result.len(), result_fullframe.len());

    // The fullframe and streaming paths use different pipeline order (H-first vs V-first)
    // and different internal precision, so exact match isn't expected. But dimensions and
    // padding area should match.
    let out_w = plan.canvas.width as usize;
    let out_h = plan.canvas.height as usize;
    assert_eq!(streaming_result.len(), out_w * out_h * ch);
    assert_eq!(result_fullframe.len(), out_w * out_h * ch);

    // Padding rows (top 20) should be white in both
    let py = plan.placement.1 as usize;
    for y in 0..py {
        for x in 0..out_w {
            let off = (y * out_w + x) * ch;
            let sf = &streaming_result[off..off + ch];
            let ff = &result_fullframe[off..off + ch];
            assert_eq!(sf, ff, "padding pixel ({x},{y}) should match");
        }
    }
}

// -----------------------------------------------------------------------
// Test 23: streaming_from_plan with trim+pad combined
// -----------------------------------------------------------------------
#[test]
fn streaming_from_plan_trim_and_pad() {
    let src_w = 80u32;
    let src_h = 60u32;
    let ch = 4usize;
    let format = PixelFormat::RGBA8_SRGB;
    let img = make_test_image(src_w, src_h, ch);

    // Trim center 40×30, resize to 20×15, place on 30×30 canvas with white bg
    let plan = LayoutPlan::identity(Size::new(20, 15))
        .with_trim(Rect::new(20, 15, 40, 30))
        .with_resize_to(Size::new(20, 15))
        .with_canvas(Size::new(30, 30))
        .with_placement(5, 7)
        .with_canvas_color(CanvasColor::white());

    let mut stream = streaming_from_plan(src_w, src_h, &plan, format, Filter::Lanczos);

    let row_len = src_w as usize * ch;
    let mut output_rows: Vec<Vec<u8>> = Vec::new();

    for y in 0..src_h {
        let row = &img[y as usize * row_len..(y as usize + 1) * row_len];
        stream.push_row(row).unwrap();
        while let Some(out) = stream.next_output_row() {
            output_rows.push(out.to_vec());
        }
    }
    stream.finish();
    while let Some(out) = stream.next_output_row() {
        output_rows.push(out.to_vec());
    }

    // Total output: 30×30
    assert_eq!(output_rows.len(), 30);
    assert_eq!(output_rows[0].len(), 30 * ch);

    // Top 7 rows should be white padding
    for (y, row) in output_rows.iter().enumerate().take(7) {
        for x in 0..30 {
            let px = &row[x * ch..(x + 1) * ch];
            assert_eq!(px, &[255, 255, 255, 255], "top pad row {y}, col {x}");
        }
    }

    // Bottom 8 rows (30 - 7 - 15 = 8) should be white padding
    for (y, row) in output_rows.iter().enumerate().take(30).skip(22) {
        for x in 0..30 {
            let px = &row[x * ch..(x + 1) * ch];
            assert_eq!(px, &[255, 255, 255, 255], "bottom pad row {y}, col {x}");
        }
    }

    // Left padding (cols 0..5) in content rows should be white
    for (y, row) in output_rows.iter().enumerate().take(22).skip(7) {
        for x in 0..5 {
            let px = &row[x * ch..(x + 1) * ch];
            assert_eq!(px, &[255, 255, 255, 255], "left pad row {y}, col {x}");
        }
    }

    // Right padding (cols 25..30) in content rows should be white
    for (y, row) in output_rows.iter().enumerate().take(22).skip(7) {
        for x in 25..30 {
            let px = &row[x * ch..(x + 1) * ch];
            assert_eq!(px, &[255, 255, 255, 255], "right pad row {y}, col {x}");
        }
    }
}

// -----------------------------------------------------------------------
// Test 24: canvas_color_to_f32 conversion
// -----------------------------------------------------------------------
#[test]
fn canvas_color_to_f32_conversions() {
    let srgb_format = PixelFormat::RGBA8_SRGB;
    let linear_format = PixelFormat::RGBAF32_LINEAR;

    // Transparent → [0, 0, 0, 0]
    assert_eq!(
        canvas_color_to_f32(&CanvasColor::Transparent, srgb_format.clone()),
        [0.0, 0.0, 0.0, 0.0]
    );

    // White sRGB → [1.0, 1.0, 1.0, 1.0]
    assert_eq!(
        canvas_color_to_f32(&CanvasColor::white(), srgb_format.clone()),
        [1.0, 1.0, 1.0, 1.0]
    );

    // Black sRGB → [0.0, 0.0, 0.0, 1.0]
    let black = CanvasColor::Srgb {
        r: 0,
        g: 0,
        b: 0,
        a: 255,
    };
    assert_eq!(
        canvas_color_to_f32(&black, srgb_format.clone()),
        [0.0, 0.0, 0.0, 1.0]
    );

    // Linear white on linear format → passthrough
    let linear_white = CanvasColor::Linear {
        r: 1.0,
        g: 1.0,
        b: 1.0,
        a: 1.0,
    };
    assert_eq!(
        canvas_color_to_f32(&linear_white, linear_format),
        [1.0, 1.0, 1.0, 1.0]
    );

    // Linear white on sRGB format → converted to sRGB
    let result = canvas_color_to_f32(&linear_white, srgb_format);
    assert_eq!(result, [1.0, 1.0, 1.0, 1.0]); // 1.0 linear → 255 sRGB → 1.0
}
