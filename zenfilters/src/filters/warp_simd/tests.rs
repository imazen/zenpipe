use super::*;

fn make_gradient_plane(w: u32, h: u32) -> Vec<f32> {
    let mut plane = Vec::with_capacity((w * h) as usize);
    for y in 0..h {
        for x in 0..w {
            plane.push((x as f32 + y as f32 * 0.1) / w as f32);
        }
    }
    plane
}

/// Verify that the SIMD planar warp matches the scalar reference for a 5deg rotation.
#[test]
fn simd_planar_matches_scalar() {
    let w = 64u32;
    let h = 64u32;
    let n = (w * h) as usize;
    let src = make_gradient_plane(w, h);

    // Rotation matrix for 5 degrees
    let angle_deg = 5.0f32;
    let angle_rad = angle_deg * core::f32::consts::PI / 180.0;
    let cos_a = angle_rad.cos();
    let sin_a = angle_rad.sin();
    let cx = (w as f32 - 1.0) * 0.5;
    let cy = (h as f32 - 1.0) * 0.5;
    let m = [
        cos_a,
        sin_a,
        cx - cx * cos_a - cy * sin_a,
        -sin_a,
        cos_a,
        cy + cx * sin_a - cy * cos_a,
        0.0,
        0.0,
        1.0,
    ];

    let mut dst_scalar = vec![0.0f32; n];
    let mut dst_simd = vec![0.0f32; n];

    warp_plane_scalar_inner(&src, &mut dst_scalar, w, h, &m, WarpBackground::Clamp);
    warp_plane_simd_planar(
        &src,
        &mut dst_simd,
        w,
        h,
        &m,
        WarpBackground::Clamp,
        WarpInterpolation::Robidoux,
    );

    let mut max_diff = 0.0f32;
    for i in 0..n {
        let diff = (dst_scalar[i] - dst_simd[i]).abs();
        max_diff = max_diff.max(diff);
    }

    // Allow small floating-point differences from mul_add vs separate mul+add
    assert!(
        max_diff < 1e-4,
        "SIMD planar vs scalar max diff: {max_diff} (should be < 1e-4)"
    );
}

/// Verify that the row-gather approach matches the scalar reference.
#[test]
fn rowgather_matches_scalar() {
    let w = 64u32;
    let h = 64u32;
    let n = (w * h) as usize;
    let src = make_gradient_plane(w, h);

    let angle_deg = 5.0f32;
    let angle_rad = angle_deg * core::f32::consts::PI / 180.0;
    let cos_a = angle_rad.cos();
    let sin_a = angle_rad.sin();
    let cx = (w as f32 - 1.0) * 0.5;
    let cy = (h as f32 - 1.0) * 0.5;
    let m = [
        cos_a,
        sin_a,
        cx - cx * cos_a - cy * sin_a,
        -sin_a,
        cos_a,
        cy + cx * sin_a - cy * cos_a,
        0.0,
        0.0,
        1.0,
    ];

    let mut dst_scalar = vec![0.0f32; n];
    let mut dst_rowgather = vec![0.0f32; n];

    warp_plane_scalar_inner(&src, &mut dst_scalar, w, h, &m, WarpBackground::Clamp);
    warp_plane_simd_rowgather(
        &src,
        &mut dst_rowgather,
        w,
        h,
        &m,
        WarpBackground::Clamp,
        WarpInterpolation::Robidoux,
    );

    let mut max_diff = 0.0f32;
    for i in 0..n {
        let diff = (dst_scalar[i] - dst_rowgather[i]).abs();
        max_diff = max_diff.max(diff);
    }

    assert!(
        max_diff < 1e-4,
        "Row-gather vs scalar max diff: {max_diff} (should be < 1e-4)"
    );
}

/// Test with color background mode.
#[test]
fn simd_color_background() {
    let w = 32u32;
    let h = 32u32;
    let n = (w * h) as usize;
    let src = make_gradient_plane(w, h);

    // Large rotation to get OOB pixels
    let angle_deg = 30.0f32;
    let angle_rad = angle_deg * core::f32::consts::PI / 180.0;
    let cos_a = angle_rad.cos();
    let sin_a = angle_rad.sin();
    let cx = (w as f32 - 1.0) * 0.5;
    let cy = (h as f32 - 1.0) * 0.5;
    let m = [
        cos_a,
        sin_a,
        cx - cx * cos_a - cy * sin_a,
        -sin_a,
        cos_a,
        cy + cx * sin_a - cy * cos_a,
        0.0,
        0.0,
        1.0,
    ];

    let bg = WarpBackground::Color {
        l: 0.5,
        a: 0.0,
        b: 0.0,
        alpha: 1.0,
    };

    let mut dst_scalar = vec![0.0f32; n];
    let mut dst_simd = vec![0.0f32; n];

    warp_plane_scalar_inner(&src, &mut dst_scalar, w, h, &m, bg);
    warp_plane_simd_planar(
        &src,
        &mut dst_simd,
        w,
        h,
        &m,
        bg,
        WarpInterpolation::Robidoux,
    );

    let mut max_diff = 0.0f32;
    for i in 0..n {
        let diff = (dst_scalar[i] - dst_simd[i]).abs();
        max_diff = max_diff.max(diff);
    }

    assert!(
        max_diff < 1e-4,
        "SIMD color bg vs scalar max diff: {max_diff} (should be < 1e-4)"
    );
}
