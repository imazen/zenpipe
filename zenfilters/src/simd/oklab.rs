//! Oklab scatter/gather kernels unified across SIMD tiers via `#[archmage::attune]`
//! and domain-checked `magemath::SimdMath::cbrt`.

#![allow(clippy::too_many_arguments)]

use magemath::SimdMath as _;
use zenpixels_convert::gamut::GamutMatrix;
use zenpixels_convert::oklab::{LMS_CBRT_FROM_OKLAB, OKLAB_FROM_LMS_CBRT};

use super::CBRTF_OKLAB_LOWP;

#[inline]
fn fast_cbrt(x: f32) -> f32 {
    if x == 0.0 || !x.is_finite() {
        return x;
    }
    let sign = x.signum();
    let ax = x.abs();
    let (scaled, undo) = if ax < f32::MIN_POSITIVE {
        (ax * 16_777_216.0, 1.0 / 256.0)
    } else {
        (ax, 1.0)
    };
    let mut y = f32::from_bits(scaled.to_bits() / 3 + 709_958_130);
    let y3 = y * y * y;
    y *= (y3 + 2.0 * scaled) / (2.0 * y3 + scaled);
    let y3 = y * y * y;
    y *= (y3 + 2.0 * scaled) / (2.0 * y3 + scaled);
    sign * y * undo
}

#[inline]
pub(super) fn rgb_to_oklab(r: f32, g: f32, b: f32, m1: &GamutMatrix) -> [f32; 3] {
    let m1 = m1.rows();
    let m2 = OKLAB_FROM_LMS_CBRT.rows();
    let l = m1[0][0] * r + m1[0][1] * g + m1[0][2] * b;
    let m = m1[1][0] * r + m1[1][1] * g + m1[1][2] * b;
    let s = m1[2][0] * r + m1[2][1] * g + m1[2][2] * b;
    let l_ = fast_cbrt(l);
    let m_ = fast_cbrt(m);
    let s_ = fast_cbrt(s);
    [
        m2[0][0] * l_ + m2[0][1] * m_ + m2[0][2] * s_,
        m2[1][0] * l_ + m2[1][1] * m_ + m2[1][2] * s_,
        m2[2][0] * l_ + m2[2][1] * m_ + m2[2][2] * s_,
    ]
}

#[inline]
pub(super) fn oklab_to_rgb(l: f32, a: f32, b: f32, m1_inv: &GamutMatrix) -> [f32; 3] {
    let im2 = LMS_CBRT_FROM_OKLAB.rows();
    let im1 = m1_inv.rows();
    let l_ = im2[0][0] * l + im2[0][1] * a + im2[0][2] * b;
    let m_ = im2[1][0] * l + im2[1][1] * a + im2[1][2] * b;
    let s_ = im2[2][0] * l + im2[2][1] * a + im2[2][2] * b;
    let lms_l = l_ * l_ * l_;
    let lms_m = m_ * m_ * m_;
    let lms_s = s_ * s_ * s_;
    [
        im1[0][0] * lms_l + im1[0][1] * lms_m + im1[0][2] * lms_s,
        im1[1][0] * lms_l + im1[1][1] * lms_m + im1[1][2] * lms_s,
        im1[2][0] * lms_l + im1[2][1] * lms_m + im1[2][2] * lms_s,
    ]
}

#[inline(always)]
fn srgb_u8_to_linear_x8(srgb: [u8; 8]) -> [f32; 8] {
    [
        linear_srgb::default::srgb_u8_to_linear(srgb[0]),
        linear_srgb::default::srgb_u8_to_linear(srgb[1]),
        linear_srgb::default::srgb_u8_to_linear(srgb[2]),
        linear_srgb::default::srgb_u8_to_linear(srgb[3]),
        linear_srgb::default::srgb_u8_to_linear(srgb[4]),
        linear_srgb::default::srgb_u8_to_linear(srgb[5]),
        linear_srgb::default::srgb_u8_to_linear(srgb[6]),
        linear_srgb::default::srgb_u8_to_linear(srgb[7]),
    ]
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn scatter_oklab_tier(
    token: Token,
    src: &[f32],
    l_out: &mut [f32],
    a_out: &mut [f32],
    b_out: &mut [f32],
    channels: u32,
    m1: &GamutMatrix,
    inv_white: f32,
) {
    let n = l_out.len();
    let ch = channels as usize;

    let m1r = m1.rows();
    let m1_00 = f32x8::splat_t(token, m1r[0][0]);
    let m1_01 = f32x8::splat_t(token, m1r[0][1]);
    let m1_02 = f32x8::splat_t(token, m1r[0][2]);
    let m1_10 = f32x8::splat_t(token, m1r[1][0]);
    let m1_11 = f32x8::splat_t(token, m1r[1][1]);
    let m1_12 = f32x8::splat_t(token, m1r[1][2]);
    let m1_20 = f32x8::splat_t(token, m1r[2][0]);
    let m1_21 = f32x8::splat_t(token, m1r[2][1]);
    let m1_22 = f32x8::splat_t(token, m1r[2][2]);

    let m2r = OKLAB_FROM_LMS_CBRT.rows();
    let m2_00 = f32x8::splat_t(token, m2r[0][0]);
    let m2_01 = f32x8::splat_t(token, m2r[0][1]);
    let m2_02 = f32x8::splat_t(token, m2r[0][2]);
    let m2_10 = f32x8::splat_t(token, m2r[1][0]);
    let m2_11 = f32x8::splat_t(token, m2r[1][1]);
    let m2_12 = f32x8::splat_t(token, m2r[1][2]);
    let m2_20 = f32x8::splat_t(token, m2r[2][0]);
    let m2_21 = f32x8::splat_t(token, m2r[2][1]);
    let m2_22 = f32x8::splat_t(token, m2r[2][2]);

    let inv_white_v = f32x8::splat_t(token, inv_white);

    let mut i = 0;
    while i + 8 <= n {
        let mut r_arr = [0.0f32; 8];
        let mut g_arr = [0.0f32; 8];
        let mut b_arr = [0.0f32; 8];
        for j in 0..8 {
            let base = (i + j) * ch;
            r_arr[j] = src[base];
            g_arr[j] = src[base + 1];
            b_arr[j] = src[base + 2];
        }

        let r = f32x8::from_array_t(token, r_arr) * inv_white_v;
        let g = f32x8::from_array_t(token, g_arr) * inv_white_v;
        let b = f32x8::from_array_t(token, b_arr) * inv_white_v;

        let lms_l = m1_00.mul_add_relaxed(r, m1_01.mul_add_relaxed(g, m1_02 * b));
        let lms_m = m1_10.mul_add_relaxed(r, m1_11.mul_add_relaxed(g, m1_12 * b));
        let lms_s = m1_20.mul_add_relaxed(r, m1_21.mul_add_relaxed(g, m1_22 * b));

        let l_ = lms_l.cbrt::<CBRTF_OKLAB_LOWP>();
        let m_ = lms_m.cbrt::<CBRTF_OKLAB_LOWP>();
        let s_ = lms_s.cbrt::<CBRTF_OKLAB_LOWP>();

        let ok_l = m2_00.mul_add_relaxed(l_, m2_01.mul_add_relaxed(m_, m2_02 * s_));
        let ok_a = m2_10.mul_add_relaxed(l_, m2_11.mul_add_relaxed(m_, m2_12 * s_));
        let ok_b = m2_20.mul_add_relaxed(l_, m2_21.mul_add_relaxed(m_, m2_22 * s_));

        let l_chunk: &mut [f32; 8] = (&mut l_out[i..i + 8]).try_into().unwrap();
        let a_chunk: &mut [f32; 8] = (&mut a_out[i..i + 8]).try_into().unwrap();
        let b_chunk: &mut [f32; 8] = (&mut b_out[i..i + 8]).try_into().unwrap();
        ok_l.store(l_chunk);
        ok_a.store(a_chunk);
        ok_b.store(b_chunk);

        i += 8;
    }

    for idx in i..n {
        let base = idx * ch;
        let r = src[base] * inv_white;
        let g = src[base + 1] * inv_white;
        let bv = src[base + 2] * inv_white;
        let [ol, oa, ob] = rgb_to_oklab(r, g, bv, m1);
        l_out[idx] = ol;
        a_out[idx] = oa;
        b_out[idx] = ob;
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn gather_oklab_tier(
    token: Token,
    l_in: &[f32],
    a_in: &[f32],
    b_in: &[f32],
    dst: &mut [f32],
    channels: u32,
    m1_inv: &GamutMatrix,
    reference_white: f32,
) {
    let n = l_in.len();
    let ch = channels as usize;

    let im2 = LMS_CBRT_FROM_OKLAB.rows();
    let im2_00 = f32x8::splat_t(token, im2[0][0]);
    let im2_01 = f32x8::splat_t(token, im2[0][1]);
    let im2_02 = f32x8::splat_t(token, im2[0][2]);
    let im2_10 = f32x8::splat_t(token, im2[1][0]);
    let im2_11 = f32x8::splat_t(token, im2[1][1]);
    let im2_12 = f32x8::splat_t(token, im2[1][2]);
    let im2_20 = f32x8::splat_t(token, im2[2][0]);
    let im2_21 = f32x8::splat_t(token, im2[2][1]);
    let im2_22 = f32x8::splat_t(token, im2[2][2]);

    let im1 = m1_inv.rows();
    let im1_00 = f32x8::splat_t(token, im1[0][0]);
    let im1_01 = f32x8::splat_t(token, im1[0][1]);
    let im1_02 = f32x8::splat_t(token, im1[0][2]);
    let im1_10 = f32x8::splat_t(token, im1[1][0]);
    let im1_11 = f32x8::splat_t(token, im1[1][1]);
    let im1_12 = f32x8::splat_t(token, im1[1][2]);
    let im1_20 = f32x8::splat_t(token, im1[2][0]);
    let im1_21 = f32x8::splat_t(token, im1[2][1]);
    let im1_22 = f32x8::splat_t(token, im1[2][2]);

    let white_v = f32x8::splat_t(token, reference_white);
    let zero_v = f32x8::zero_t(token);

    let mut i = 0;
    while i + 8 <= n {
        let l_chunk: &[f32; 8] = l_in[i..i + 8].try_into().unwrap();
        let a_chunk: &[f32; 8] = a_in[i..i + 8].try_into().unwrap();
        let b_chunk: &[f32; 8] = b_in[i..i + 8].try_into().unwrap();
        let lv = f32x8::load_t(token, l_chunk);
        let av = f32x8::load_t(token, a_chunk);
        let bv = f32x8::load_t(token, b_chunk);

        let l_ = im2_00.mul_add_relaxed(lv, im2_01.mul_add_relaxed(av, im2_02 * bv));
        let m_ = im2_10.mul_add_relaxed(lv, im2_11.mul_add_relaxed(av, im2_12 * bv));
        let s_ = im2_20.mul_add_relaxed(lv, im2_21.mul_add_relaxed(av, im2_22 * bv));

        let lms_l = l_ * l_ * l_;
        let lms_m = m_ * m_ * m_;
        let lms_s = s_ * s_ * s_;

        let r = im1_00.mul_add_relaxed(lms_l, im1_01.mul_add_relaxed(lms_m, im1_02 * lms_s));
        let g = im1_10.mul_add_relaxed(lms_l, im1_11.mul_add_relaxed(lms_m, im1_12 * lms_s));
        let b = im1_20.mul_add_relaxed(lms_l, im1_21.mul_add_relaxed(lms_m, im1_22 * lms_s));

        let r_arr = (r * white_v).max(zero_v).to_array();
        let g_arr = (g * white_v).max(zero_v).to_array();
        let b_arr = (b * white_v).max(zero_v).to_array();
        for j in 0..8 {
            let base = (i + j) * ch;
            dst[base] = r_arr[j];
            dst[base + 1] = g_arr[j];
            dst[base + 2] = b_arr[j];
        }

        i += 8;
    }

    for idx in i..n {
        let [r, g, bv] = oklab_to_rgb(l_in[idx], a_in[idx], b_in[idx], m1_inv);
        let base = idx * ch;
        dst[base] = (r * reference_white).max(0.0);
        dst[base + 1] = (g * reference_white).max(0.0);
        dst[base + 2] = (bv * reference_white).max(0.0);
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn scatter_srgb_u8_to_oklab_tier(
    token: Token,
    src: &[u8],
    l_out: &mut [f32],
    a_out: &mut [f32],
    b_out: &mut [f32],
    channels: u32,
    m1: &GamutMatrix,
) {
    let n = l_out.len();
    let ch = channels as usize;

    let m1r = m1.rows();
    let m1_00 = f32x8::splat_t(token, m1r[0][0]);
    let m1_01 = f32x8::splat_t(token, m1r[0][1]);
    let m1_02 = f32x8::splat_t(token, m1r[0][2]);
    let m1_10 = f32x8::splat_t(token, m1r[1][0]);
    let m1_11 = f32x8::splat_t(token, m1r[1][1]);
    let m1_12 = f32x8::splat_t(token, m1r[1][2]);
    let m1_20 = f32x8::splat_t(token, m1r[2][0]);
    let m1_21 = f32x8::splat_t(token, m1r[2][1]);
    let m1_22 = f32x8::splat_t(token, m1r[2][2]);

    let m2r = OKLAB_FROM_LMS_CBRT.rows();
    let m2_00 = f32x8::splat_t(token, m2r[0][0]);
    let m2_01 = f32x8::splat_t(token, m2r[0][1]);
    let m2_02 = f32x8::splat_t(token, m2r[0][2]);
    let m2_10 = f32x8::splat_t(token, m2r[1][0]);
    let m2_11 = f32x8::splat_t(token, m2r[1][1]);
    let m2_12 = f32x8::splat_t(token, m2r[1][2]);
    let m2_20 = f32x8::splat_t(token, m2r[2][0]);
    let m2_21 = f32x8::splat_t(token, m2r[2][1]);
    let m2_22 = f32x8::splat_t(token, m2r[2][2]);

    let mut i = 0;
    while i + 8 <= n {
        let mut r_u8 = [0u8; 8];
        let mut g_u8 = [0u8; 8];
        let mut b_u8 = [0u8; 8];
        for j in 0..8 {
            let base = (i + j) * ch;
            r_u8[j] = src[base];
            g_u8[j] = src[base + 1];
            b_u8[j] = src[base + 2];
        }

        let r = f32x8::from_array_t(token, srgb_u8_to_linear_x8(r_u8));
        let g = f32x8::from_array_t(token, srgb_u8_to_linear_x8(g_u8));
        let b = f32x8::from_array_t(token, srgb_u8_to_linear_x8(b_u8));

        let lms_l = m1_00.mul_add_relaxed(r, m1_01.mul_add_relaxed(g, m1_02 * b));
        let lms_m = m1_10.mul_add_relaxed(r, m1_11.mul_add_relaxed(g, m1_12 * b));
        let lms_s = m1_20.mul_add_relaxed(r, m1_21.mul_add_relaxed(g, m1_22 * b));

        let l_ = lms_l.cbrt::<CBRTF_OKLAB_LOWP>();
        let m_ = lms_m.cbrt::<CBRTF_OKLAB_LOWP>();
        let s_ = lms_s.cbrt::<CBRTF_OKLAB_LOWP>();

        let ok_l = m2_00.mul_add_relaxed(l_, m2_01.mul_add_relaxed(m_, m2_02 * s_));
        let ok_a = m2_10.mul_add_relaxed(l_, m2_11.mul_add_relaxed(m_, m2_12 * s_));
        let ok_b = m2_20.mul_add_relaxed(l_, m2_21.mul_add_relaxed(m_, m2_22 * s_));

        let l_chunk: &mut [f32; 8] = (&mut l_out[i..i + 8]).try_into().unwrap();
        let a_chunk: &mut [f32; 8] = (&mut a_out[i..i + 8]).try_into().unwrap();
        let b_chunk: &mut [f32; 8] = (&mut b_out[i..i + 8]).try_into().unwrap();
        ok_l.store(l_chunk);
        ok_a.store(a_chunk);
        ok_b.store(b_chunk);

        i += 8;
    }

    for idx in i..n {
        let base = idx * ch;
        let r = linear_srgb::default::srgb_u8_to_linear(src[base]);
        let g = linear_srgb::default::srgb_u8_to_linear(src[base + 1]);
        let bv = linear_srgb::default::srgb_u8_to_linear(src[base + 2]);
        let [ol, oa, ob] = rgb_to_oklab(r, g, bv, m1);
        l_out[idx] = ol;
        a_out[idx] = oa;
        b_out[idx] = ob;
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn gather_oklab_to_srgb_u8_tier(
    token: Token,
    l_in: &[f32],
    a_in: &[f32],
    b_in: &[f32],
    dst: &mut [u8],
    channels: u32,
    m1_inv: &GamutMatrix,
) {
    let n = l_in.len();
    let ch = channels as usize;

    let im2 = LMS_CBRT_FROM_OKLAB.rows();
    let im2_00 = f32x8::splat_t(token, im2[0][0]);
    let im2_01 = f32x8::splat_t(token, im2[0][1]);
    let im2_02 = f32x8::splat_t(token, im2[0][2]);
    let im2_10 = f32x8::splat_t(token, im2[1][0]);
    let im2_11 = f32x8::splat_t(token, im2[1][1]);
    let im2_12 = f32x8::splat_t(token, im2[1][2]);
    let im2_20 = f32x8::splat_t(token, im2[2][0]);
    let im2_21 = f32x8::splat_t(token, im2[2][1]);
    let im2_22 = f32x8::splat_t(token, im2[2][2]);

    let im1 = m1_inv.rows();
    let im1_00 = f32x8::splat_t(token, im1[0][0]);
    let im1_01 = f32x8::splat_t(token, im1[0][1]);
    let im1_02 = f32x8::splat_t(token, im1[0][2]);
    let im1_10 = f32x8::splat_t(token, im1[1][0]);
    let im1_11 = f32x8::splat_t(token, im1[1][1]);
    let im1_12 = f32x8::splat_t(token, im1[1][2]);
    let im1_20 = f32x8::splat_t(token, im1[2][0]);
    let im1_21 = f32x8::splat_t(token, im1[2][1]);
    let im1_22 = f32x8::splat_t(token, im1[2][2]);

    let mut i = 0;
    while i + 8 <= n {
        let l_chunk: &[f32; 8] = l_in[i..i + 8].try_into().unwrap();
        let a_chunk: &[f32; 8] = a_in[i..i + 8].try_into().unwrap();
        let b_chunk: &[f32; 8] = b_in[i..i + 8].try_into().unwrap();
        let lv = f32x8::load_t(token, l_chunk);
        let av = f32x8::load_t(token, a_chunk);
        let bv = f32x8::load_t(token, b_chunk);

        let l_ = im2_00.mul_add_relaxed(lv, im2_01.mul_add_relaxed(av, im2_02 * bv));
        let m_ = im2_10.mul_add_relaxed(lv, im2_11.mul_add_relaxed(av, im2_12 * bv));
        let s_ = im2_20.mul_add_relaxed(lv, im2_21.mul_add_relaxed(av, im2_22 * bv));

        let lms_l = l_ * l_ * l_;
        let lms_m = m_ * m_ * m_;
        let lms_s = s_ * s_ * s_;

        let r = im1_00.mul_add_relaxed(lms_l, im1_01.mul_add_relaxed(lms_m, im1_02 * lms_s));
        let g = im1_10.mul_add_relaxed(lms_l, im1_11.mul_add_relaxed(lms_m, im1_12 * lms_s));
        let b = im1_20.mul_add_relaxed(lms_l, im1_21.mul_add_relaxed(lms_m, im1_22 * lms_s));

        let r_arr = r.to_array();
        let g_arr = g.to_array();
        let b_arr = b.to_array();
        for j in 0..8 {
            let base = (i + j) * ch;
            dst[base] = linear_srgb::default::linear_to_srgb_u8(r_arr[j]);
            dst[base + 1] = linear_srgb::default::linear_to_srgb_u8(g_arr[j]);
            dst[base + 2] = linear_srgb::default::linear_to_srgb_u8(b_arr[j]);
        }

        i += 8;
    }

    for idx in i..n {
        let [r, g, bv] = oklab_to_rgb(l_in[idx], a_in[idx], b_in[idx], m1_inv);
        let base = idx * ch;
        dst[base] = linear_srgb::default::linear_to_srgb_u8(r);
        dst[base + 1] = linear_srgb::default::linear_to_srgb_u8(g);
        dst[base + 2] = linear_srgb::default::linear_to_srgb_u8(bv);
    }
}
