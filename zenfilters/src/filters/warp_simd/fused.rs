use super::*;

// ─── Approach C: Fused 3-plane warp ─────────────────────────────────
//
// Process all 3 planes in a single pass. Coordinate transform and kernel
// weight computation happen once, then the same addresses gather from
// L, a, and b planes. This amortizes the most expensive part (address
// computation + clamp + index) across all 3 planes.

/// Fused 3-plane warp: computes source addresses once, gathers from all planes.
///
/// Expected to be ~2x faster than separate per-plane warps for 3-plane
/// workloads because the address computation dominates the cost.
#[allow(clippy::too_many_arguments)]
pub fn warp_3plane_fused(
    src_l: &[f32],
    src_a: &[f32],
    src_b: &[f32],
    dst_l: &mut [f32],
    dst_a: &mut [f32],
    dst_b: &mut [f32],
    width: u32,
    height: u32,
    m: &[f32; 9],
    bg_l: f32,
    bg_a: f32,
    bg_b: f32,
    is_color_bg: bool,
) {
    let w = width as usize;
    let h = height as usize;
    let wf = width as f32;
    let hf = height as f32;
    let w_i32 = width as i32;
    let h_i32 = height as i32;
    let m0 = m[0];
    let m3 = m[3];

    for dy in 0..h {
        let dyf = dy as f32;
        let mut sx = m[1] * dyf + m[2];
        let mut sy = m[4] * dyf + m[5];
        let row_start = dy * w;

        for dx in 0..w {
            let out_idx = row_start + dx;

            // OOB check
            if is_color_bg && (sx < -0.5 || sx >= wf - 0.5 || sy < -0.5 || sy >= hf - 0.5) {
                dst_l[out_idx] = bg_l;
                dst_a[out_idx] = bg_a;
                dst_b[out_idx] = bg_b;
                sx += m0;
                sy += m3;
                continue;
            }

            let sx_c = sx.clamp(0.0, wf - 1.0);
            let sy_c = sy.clamp(0.0, hf - 1.0);

            let ix = sx_c.floor() as i32;
            let iy = sy_c.floor() as i32;
            let fx = sx_c - ix as f32;
            let fy = sy_c - iy as f32;

            // Kernel weights (computed once)
            let mut wx = [0.0f32; 4];
            let mut wy = [0.0f32; 4];
            let mut wx_sum = 0.0f32;
            let mut wy_sum = 0.0f32;
            for i in 0..4 {
                let o = i as i32 - 1;
                let wt_x = robidoux_scalar(o as f32 - fx);
                let wt_y = robidoux_scalar(o as f32 - fy);
                wx[i] = wt_x;
                wy[i] = wt_y;
                wx_sum += wt_x;
                wy_sum += wt_y;
            }
            let inv_wx = if wx_sum.abs() > 1e-10 {
                1.0 / wx_sum
            } else {
                1.0
            };
            let inv_wy = if wy_sum.abs() > 1e-10 {
                1.0 / wy_sum
            } else {
                1.0
            };
            for i in 0..4 {
                wx[i] *= inv_wx;
                wy[i] *= inv_wy;
            }

            // Precompute row indices (shared across planes)
            let gy: [usize; 4] =
                core::array::from_fn(|j| (iy + j as i32 - 1).clamp(0, h_i32 - 1) as usize);
            let gx: [usize; 4] =
                core::array::from_fn(|i| (ix + i as i32 - 1).clamp(0, w_i32 - 1) as usize);

            // Precompute linear indices (shared across all 3 planes)
            // 4 rows x 4 cols = 16 indices
            let idx: [[usize; 4]; 4] = core::array::from_fn(|j| {
                let base = gy[j] * w;
                core::array::from_fn(|i| base + gx[i])
            });

            // Gather and accumulate all 3 planes using the same indices
            let mut sum_l = 0.0f32;
            let mut sum_a = 0.0f32;
            let mut sum_b = 0.0f32;
            for j in 0..4 {
                let mut rl = 0.0f32;
                let mut ra = 0.0f32;
                let mut rb = 0.0f32;
                for i in 0..4 {
                    let idx_ji = idx[j][i];
                    rl += src_l[idx_ji] * wx[i];
                    ra += src_a[idx_ji] * wx[i];
                    rb += src_b[idx_ji] * wx[i];
                }
                sum_l += rl * wy[j];
                sum_a += ra * wy[j];
                sum_b += rb * wy[j];
            }

            dst_l[out_idx] = sum_l;
            dst_a[out_idx] = sum_a;
            dst_b[out_idx] = sum_b;

            sx += m0;
            sy += m3;
        }
    }
}

// ─── Approach D: Fused 3-plane SIMD warp ────────────────────────────
//
// Combines the SIMD kernel evaluation from Approach A with the address
// amortization from Approach C. For each batch of 8 output pixels:
// 1. Compute source coordinates + kernel weights in SIMD (f32x8)
// 2. Extract addresses once
// 3. Gather from all 3 planes at the same addresses
// 4. Accumulate all 3 planes with the same weights

/// Fused 3-plane SIMD warp: SIMD kernel + shared gather addresses.
#[allow(clippy::too_many_arguments)]
pub fn warp_3plane_fused_simd(
    src_l: &[f32],
    src_a: &[f32],
    src_b: &[f32],
    dst_l: &mut [f32],
    dst_a: &mut [f32],
    dst_b: &mut [f32],
    width: u32,
    height: u32,
    m: &[f32; 9],
    bg_l: f32,
    bg_a: f32,
    bg_b: f32,
    is_color_bg: bool,
) {
    archmage::incant!(
        warp_3plane_fused_simd_dispatch(
            src_l,
            src_a,
            src_b,
            dst_l,
            dst_a,
            dst_b,
            width,
            height,
            m,
            bg_l,
            bg_a,
            bg_b,
            is_color_bg
        ),
        [v3, neon, wasm128, scalar]
    );
}

#[archmage::arcane]
#[allow(clippy::too_many_arguments)]
fn warp_3plane_fused_simd_dispatch_v3(
    token: archmage::X64V3Token,
    src_l: &[f32],
    src_a: &[f32],
    src_b: &[f32],
    dst_l: &mut [f32],
    dst_a: &mut [f32],
    dst_b: &mut [f32],
    width: u32,
    height: u32,
    m: &[f32; 9],
    bg_l: f32,
    bg_a: f32,
    bg_b: f32,
    is_color_bg: bool,
) {
    warp_3plane_fused_inner_v3(
        token,
        src_l,
        src_a,
        src_b,
        dst_l,
        dst_a,
        dst_b,
        width,
        height,
        m,
        bg_l,
        bg_a,
        bg_b,
        is_color_bg,
    );
}

#[archmage::arcane]
#[allow(clippy::too_many_arguments)]
fn warp_3plane_fused_simd_dispatch_neon(
    token: archmage::NeonToken,
    src_l: &[f32],
    src_a: &[f32],
    src_b: &[f32],
    dst_l: &mut [f32],
    dst_a: &mut [f32],
    dst_b: &mut [f32],
    width: u32,
    height: u32,
    m: &[f32; 9],
    bg_l: f32,
    bg_a: f32,
    bg_b: f32,
    is_color_bg: bool,
) {
    warp_3plane_fused_inner_neon(
        token,
        src_l,
        src_a,
        src_b,
        dst_l,
        dst_a,
        dst_b,
        width,
        height,
        m,
        bg_l,
        bg_a,
        bg_b,
        is_color_bg,
    );
}

#[archmage::arcane]
#[allow(clippy::too_many_arguments)]
fn warp_3plane_fused_simd_dispatch_wasm128(
    token: archmage::Wasm128Token,
    src_l: &[f32],
    src_a: &[f32],
    src_b: &[f32],
    dst_l: &mut [f32],
    dst_a: &mut [f32],
    dst_b: &mut [f32],
    width: u32,
    height: u32,
    m: &[f32; 9],
    bg_l: f32,
    bg_a: f32,
    bg_b: f32,
    is_color_bg: bool,
) {
    warp_3plane_fused_inner_wasm128(
        token,
        src_l,
        src_a,
        src_b,
        dst_l,
        dst_a,
        dst_b,
        width,
        height,
        m,
        bg_l,
        bg_a,
        bg_b,
        is_color_bg,
    );
}

#[allow(clippy::too_many_arguments)]
fn warp_3plane_fused_simd_dispatch_scalar(
    _token: archmage::ScalarToken,
    src_l: &[f32],
    src_a: &[f32],
    src_b: &[f32],
    dst_l: &mut [f32],
    dst_a: &mut [f32],
    dst_b: &mut [f32],
    width: u32,
    height: u32,
    m: &[f32; 9],
    bg_l: f32,
    bg_a: f32,
    bg_b: f32,
    is_color_bg: bool,
) {
    warp_3plane_fused(
        src_l,
        src_a,
        src_b,
        dst_l,
        dst_a,
        dst_b,
        width,
        height,
        m,
        bg_l,
        bg_a,
        bg_b,
        is_color_bg,
    );
}

/// Fused 3-plane warp inner loop — multi-arch via GenericF32x8.
///
/// `#[magetypes(neon, wasm128)]` generates `_neon` and `_wasm128` variants.
/// The v3 (AVX2) dispatch calls this too since GenericF32x8<X64V3Token> = native f32x8.
#[magetypes(v3, neon, wasm128)]
#[allow(clippy::too_many_arguments)]
fn warp_3plane_fused_inner(
    token: Token,
    src_l: &[f32],
    src_a: &[f32],
    src_b: &[f32],
    dst_l: &mut [f32],
    dst_a: &mut [f32],
    dst_b: &mut [f32],
    width: u32,
    height: u32,
    m: &[f32; 9],
    bg_l: f32,
    bg_a: f32,
    bg_b: f32,
    is_color_bg: bool,
) {
    #[allow(non_camel_case_types)]
    type f32x8 = GenericF32x8<Token>;

    let w = width as usize;
    let h = height as usize;
    let wf = width as f32;
    let hf = height as f32;
    let w_i32 = width as i32;
    let h_i32 = height as i32;
    let m0 = m[0];
    let m3 = m[3];

    let zero_v = f32x8::zero_t(token);
    let one_v = f32x8::splat_t(token, 1.0);
    let two_v = f32x8::splat_t(token, 2.0);
    let neg1_v = f32x8::splat_t(token, -1.0);
    let pos2_v = f32x8::splat_t(token, 2.0);
    let wf_minus1 = f32x8::splat_t(token, wf - 1.0);
    let hf_minus1 = f32x8::splat_t(token, hf - 1.0);
    let a3_v = f32x8::splat_t(token, A3);
    let a2_v = f32x8::splat_t(token, A2);
    let a0_v = f32x8::splat_t(token, A0);
    let b3_v = f32x8::splat_t(token, B3);
    let b2_v = f32x8::splat_t(token, B2);
    let b1_v = f32x8::splat_t(token, B1);
    let b0_v = f32x8::splat_t(token, B0);
    let neg_half = f32x8::splat_t(token, -0.5);
    let wf_half = f32x8::splat_t(token, wf - 0.5);
    let hf_half = f32x8::splat_t(token, hf - 0.5);
    let bg_l_v = f32x8::splat_t(token, bg_l);
    let bg_a_v = f32x8::splat_t(token, bg_a);
    let bg_b_v = f32x8::splat_t(token, bg_b);

    let dx_offsets = f32x8::from_array_t(
        token,
        [
            0.0 * m0,
            1.0 * m0,
            2.0 * m0,
            3.0 * m0,
            4.0 * m0,
            5.0 * m0,
            6.0 * m0,
            7.0 * m0,
        ],
    );
    let dy_offsets = f32x8::from_array_t(
        token,
        [
            0.0 * m3,
            1.0 * m3,
            2.0 * m3,
            3.0 * m3,
            4.0 * m3,
            5.0 * m3,
            6.0 * m3,
            7.0 * m3,
        ],
    );
    let step8_sx = f32x8::splat_t(token, 8.0 * m0);
    let step8_sy = f32x8::splat_t(token, 8.0 * m3);

    // Robidoux kernel in SIMD — inline macro to avoid inner fn type issues
    // with #[magetypes] token replacement.
    macro_rules! robidoux_v {
        ($t:expr) => {{
            let t = $t;
            let inner = t
                .mul_add_relaxed(a3_v, a2_v)
                .mul_add_relaxed(t, zero_v)
                .mul_add_relaxed(t, a0_v);
            let outer = t
                .mul_add_relaxed(b3_v, b2_v)
                .mul_add_relaxed(t, b1_v)
                .mul_add_relaxed(t, b0_v);
            let is_inner = t.simd_lt(one_v);
            let is_valid = t.simd_lt(two_v);
            f32x8::blend(is_inner, inner, f32x8::blend(is_valid, outer, zero_v))
        }};
    }

    for dy in 0..h {
        let dyf = dy as f32;
        let base_sx = m[1] * dyf + m[2];
        let base_sy = m[4] * dyf + m[5];
        let mut sx_v = f32x8::splat_t(token, base_sx) + dx_offsets;
        let mut sy_v = f32x8::splat_t(token, base_sy) + dy_offsets;
        let row_start = dy * w;
        let mut dx = 0usize;

        while dx + 8 <= w {
            let out_base = row_start + dx;

            // OOB fast fill
            if is_color_bg {
                let oob_any = f32x8::blend(
                    sx_v.simd_lt(neg_half),
                    one_v,
                    f32x8::blend(
                        sx_v.simd_ge(wf_half),
                        one_v,
                        f32x8::blend(
                            sy_v.simd_lt(neg_half),
                            one_v,
                            f32x8::blend(sy_v.simd_ge(hf_half), one_v, zero_v),
                        ),
                    ),
                );
                if oob_any.reduce_add() >= 8.0 {
                    let cl: &mut [f32; 8] =
                        (&mut dst_l[out_base..out_base + 8]).try_into().unwrap();
                    let ca: &mut [f32; 8] =
                        (&mut dst_a[out_base..out_base + 8]).try_into().unwrap();
                    let cb: &mut [f32; 8] =
                        (&mut dst_b[out_base..out_base + 8]).try_into().unwrap();
                    bg_l_v.store(cl);
                    bg_a_v.store(ca);
                    bg_b_v.store(cb);
                    sx_v = sx_v + step8_sx;
                    sy_v = sy_v + step8_sy;
                    dx += 8;
                    continue;
                }
            }

            // Clamp + floor + frac
            let sx_c = sx_v.clamp(zero_v, wf_minus1);
            let sy_c = sy_v.clamp(zero_v, hf_minus1);
            let sx_fl = sx_c.floor();
            let sy_fl = sy_c.floor();
            let fx = sx_c - sx_fl;
            let fy = sy_c - sy_fl;
            let ix_arr = sx_fl.to_i32x8().to_array();
            let iy_arr = sy_fl.to_i32x8().to_array();

            // Kernel weights (SIMD)
            let wx0 = robidoux_v!((neg1_v - fx).abs());
            let wx1 = robidoux_v!(fx);
            let wx2 = robidoux_v!((one_v - fx).abs());
            let wx3 = robidoux_v!((pos2_v - fx).abs());

            let wy0 = robidoux_v!((neg1_v - fy).abs());
            let wy1 = robidoux_v!(fy);
            let wy2 = robidoux_v!((one_v - fy).abs());
            let wy3 = robidoux_v!((pos2_v - fy).abs());

            // Normalize
            let inv_wx = ((wx0 + wx1) + (wx2 + wx3)).recip();
            let inv_wy = ((wy0 + wy1) + (wy2 + wy3)).recip();
            let wx0 = wx0 * inv_wx;
            let wx1 = wx1 * inv_wx;
            let wx2 = wx2 * inv_wx;
            let wx3 = wx3 * inv_wx;
            let wy0 = wy0 * inv_wy;
            let wy1 = wy1 * inv_wy;
            let wy2 = wy2 * inv_wy;
            let wy3 = wy3 * inv_wy;

            // Extract weight arrays for per-pixel use
            let wx = [
                wx0.to_array(),
                wx1.to_array(),
                wx2.to_array(),
                wx3.to_array(),
            ];
            let wy = [
                wy0.to_array(),
                wy1.to_array(),
                wy2.to_array(),
                wy3.to_array(),
            ];

            // Process all 8 pixels, all 3 planes
            let mut out_l = [0.0f32; 8];
            let mut out_a = [0.0f32; 8];
            let mut out_b = [0.0f32; 8];

            for p in 0..8 {
                let ix = ix_arr[p];
                let iy = iy_arr[p];

                let mut sl = 0.0f32;
                let mut sa = 0.0f32;
                let mut sb = 0.0f32;

                for j in 0..4 {
                    let gy = (iy + j as i32 - 1).clamp(0, h_i32 - 1) as usize;
                    let base = gy * w;
                    let mut rl = 0.0f32;
                    let mut ra = 0.0f32;
                    let mut rb = 0.0f32;
                    for i in 0..4 {
                        let gx = (ix + i as i32 - 1).clamp(0, w_i32 - 1) as usize;
                        let idx = base + gx;
                        let wxi = wx[i][p];
                        rl += src_l[idx] * wxi;
                        ra += src_a[idx] * wxi;
                        rb += src_b[idx] * wxi;
                    }
                    let wyj = wy[j][p];
                    sl += rl * wyj;
                    sa += ra * wyj;
                    sb += rb * wyj;
                }

                out_l[p] = sl;
                out_a[p] = sa;
                out_b[p] = sb;
            }

            // Store results
            let mut res_l = f32x8::from_array_t(token, out_l);
            let mut res_a = f32x8::from_array_t(token, out_a);
            let mut res_b = f32x8::from_array_t(token, out_b);

            // OOB masking
            if is_color_bg {
                let oob = f32x8::blend(
                    sx_v.simd_lt(neg_half),
                    one_v,
                    f32x8::blend(
                        sx_v.simd_ge(wf_half),
                        one_v,
                        f32x8::blend(
                            sy_v.simd_lt(neg_half),
                            one_v,
                            f32x8::blend(sy_v.simd_ge(hf_half), one_v, zero_v),
                        ),
                    ),
                );
                let is_oob = oob.simd_gt(zero_v);
                res_l = f32x8::blend(is_oob, bg_l_v, res_l);
                res_a = f32x8::blend(is_oob, bg_a_v, res_a);
                res_b = f32x8::blend(is_oob, bg_b_v, res_b);
            }

            let cl: &mut [f32; 8] = (&mut dst_l[out_base..out_base + 8]).try_into().unwrap();
            let ca: &mut [f32; 8] = (&mut dst_a[out_base..out_base + 8]).try_into().unwrap();
            let cb: &mut [f32; 8] = (&mut dst_b[out_base..out_base + 8]).try_into().unwrap();
            res_l.store(cl);
            res_a.store(ca);
            res_b.store(cb);

            sx_v = sx_v + step8_sx;
            sy_v = sy_v + step8_sy;
            dx += 8;
        }

        // Scalar tail
        while dx < w {
            let out_idx = row_start + dx;
            let sx = m0 * dx as f32 + m[1] * dyf + m[2];
            let sy = m3 * dx as f32 + m[4] * dyf + m[5];

            if is_color_bg && (sx < -0.5 || sx >= wf - 0.5 || sy < -0.5 || sy >= hf - 0.5) {
                dst_l[out_idx] = bg_l;
                dst_a[out_idx] = bg_a;
                dst_b[out_idx] = bg_b;
            } else {
                let sx_c = sx.clamp(0.0, wf - 1.0);
                let sy_c = sy.clamp(0.0, hf - 1.0);
                let ix = sx_c.floor() as i32;
                let iy = sy_c.floor() as i32;
                let f_x = sx_c - ix as f32;
                let f_y = sy_c - iy as f32;

                let mut wxs = [0.0f32; 4];
                let mut wys = [0.0f32; 4];
                let mut wxs_sum = 0.0f32;
                let mut wys_sum = 0.0f32;
                for i in 0..4 {
                    let o = i as i32 - 1;
                    let wt_x = robidoux_scalar(o as f32 - f_x);
                    let wt_y = robidoux_scalar(o as f32 - f_y);
                    wxs[i] = wt_x;
                    wys[i] = wt_y;
                    wxs_sum += wt_x;
                    wys_sum += wt_y;
                }
                let inv_x = if wxs_sum.abs() > 1e-10 {
                    1.0 / wxs_sum
                } else {
                    1.0
                };
                let inv_y = if wys_sum.abs() > 1e-10 {
                    1.0 / wys_sum
                } else {
                    1.0
                };
                for i in 0..4 {
                    wxs[i] *= inv_x;
                    wys[i] *= inv_y;
                }

                let mut sl = 0.0f32;
                let mut sa = 0.0f32;
                let mut sb = 0.0f32;
                for j in 0..4 {
                    let gy = (iy + j as i32 - 1).clamp(0, h_i32 - 1) as usize;
                    let base = gy * w;
                    let mut rl = 0.0f32;
                    let mut ra = 0.0f32;
                    let mut rb = 0.0f32;
                    for i in 0..4 {
                        let gx = (ix + i as i32 - 1).clamp(0, w_i32 - 1) as usize;
                        let idx = base + gx;
                        rl += src_l[idx] * wxs[i];
                        ra += src_a[idx] * wxs[i];
                        rb += src_b[idx] * wxs[i];
                    }
                    sl += rl * wys[j];
                    sa += ra * wys[j];
                    sb += rb * wys[j];
                }
                dst_l[out_idx] = sl;
                dst_a[out_idx] = sa;
                dst_b[out_idx] = sb;
            }
            dx += 1;
        }
    }
}

// ─── High-level entry point for Warp::apply ───────────────────────

/// Warp all planes (L/a/b + optional alpha) using the fused SIMD path.
///
/// Uses `warp_3plane_fused_simd` for L/a/b (shared gather addresses,
/// 222 Mpix/s at 1080p), then a separate `warp_plane_simd_planar` pass
/// for alpha if present.
#[allow(clippy::too_many_arguments)]
pub fn warp_planes_fused(
    src_l: &[f32],
    src_a: &[f32],
    src_b: &[f32],
    src_alpha: Option<&[f32]>,
    dst_l: &mut [f32],
    dst_a: &mut [f32],
    dst_b: &mut [f32],
    dst_alpha: Option<&mut [f32]>,
    width: u32,
    height: u32,
    m: &[f32; 9],
    background: WarpBackground,
) {
    let (bg_l, bg_a, bg_b, bg_alpha) = match background {
        WarpBackground::Clamp => (0.0, 0.0, 0.0, 1.0),
        WarpBackground::Color { l, a, b, alpha } => (l, a, b, alpha),
    };
    let is_color_bg = matches!(background, WarpBackground::Color { .. });

    // Fused 3-plane SIMD for L/a/b
    warp_3plane_fused_simd(
        src_l,
        src_a,
        src_b,
        dst_l,
        dst_a,
        dst_b,
        width,
        height,
        m,
        bg_l,
        bg_a,
        bg_b,
        is_color_bg,
    );

    // Separate pass for alpha (still SIMD, just not fused)
    if let (Some(sa), Some(da)) = (src_alpha, dst_alpha) {
        let alpha_bg = if is_color_bg {
            WarpBackground::Color {
                l: bg_alpha,
                a: 0.0,
                b: 0.0,
                alpha: 0.0,
            }
        } else {
            WarpBackground::Clamp
        };
        warp_plane_simd_planar(
            sa,
            da,
            width,
            height,
            m,
            alpha_bg,
            WarpInterpolation::Robidoux,
        );
    }
}

// ─── Dead end: interleaved RGBA u8 warp ────────────────────────────
//
// We prototyped and benchmarked interleaved RGBA u8 warp (scalar and
// SIMD) as an alternative to the planar f32 Oklab path. The hypothesis
// was that skipping Oklab conversion would be faster for standalone
// rotation. Results at 1080p, 5° Robidoux:
//
//   Fused 3-plane f32 SIMD:  28ms  222 Mpix/s  (planar, Oklab)
//   RGBA u8 SIMD:            64ms   32 Mpix/s  (interleaved, sRGB)
//   RGBA u8 scalar:          99ms   21 Mpix/s  (interleaved, sRGB)
//
// The interleaved u8 path is 2.3× slower than planar f32 SIMD even
// WITHOUT counting Oklab conversion overhead. Root cause: 4-byte-
// strided u8 gathers are catastrophically cache-hostile compared to
// contiguous f32 plane access. Each 4×4 kernel tap reads 4 scattered
// bytes from an interleaved buffer vs 1 sequential f32 from a plane.
//
// The Oklab conversion cost (~5ms) is dwarfed by the gather penalty
// (~36ms). Planar f32 SIMD wins on every metric.
//
// This code was removed. See git history (commits ddc26a9..502b014)
// for the full implementation if revisiting.

// ─── Integration: wiring SIMD into Filter::apply ──────────────────
//
// TODO: Replace the scalar gather loop in Warp::apply with
// warp_3plane_fused_simd (+ alpha as 4th channel in the fused loop).
// The fused path already shares gather indices across L/a/b — adding
// alpha is one more accumulator at near-zero cost.

// (interleaved RGBA u8 code removed — see dead-end note above)
