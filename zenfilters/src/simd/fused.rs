//! Fused per-pixel adjustment passes (planar and interleaved) unified across SIMD tiers
//! via `#[archmage::attune(_*_t, define(f32x8))]` and `magemath::SimdMath`.

#![allow(clippy::too_many_arguments)]

use magemath::SimdMath as _;
use zenpixels_convert::gamut::GamutMatrix;
use zenpixels_convert::oklab::{LMS_CBRT_FROM_OKLAB, OKLAB_FROM_LMS_CBRT};

use super::oklab::{oklab_to_rgb, rgb_to_oklab};
use super::{CBRTF_OKLAB_LOWP, POWF_NONNEG_LOWP};

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn fused_adjust_tier(
    token: Token,
    l: &mut [f32],
    a: &mut [f32],
    b: &mut [f32],
    bp: f32,
    inv_range: f32,
    wp_exp: f32,
    contrast_exp: f32,
    contrast_scale: f32,
    shadows: f32,
    highlights: f32,
    dehaze_contrast: f32,
    dehaze_chroma: f32,
    exposure_chroma: f32,
    temp_offset: f32,
    tint_offset: f32,
    sat: f32,
    vib_amount: f32,
    vib_protection: f32,
) {
    // L pass
    {
        let bp_v = f32x8::splat_t(token, bp);
        let inv_range_v = f32x8::splat_t(token, inv_range);
        let zero_v = f32x8::zero_t(token);
        let wp_exp_v = f32x8::splat_t(token, wp_exp);
        let cs_v = f32x8::splat_t(token, contrast_scale);
        let shadows_half = f32x8::splat_t(token, shadows * 0.5);
        let highlights_half = f32x8::splat_t(token, highlights * 0.5);
        let one_v = f32x8::splat_t(token, 1.0);
        let two_v = f32x8::splat_t(token, 2.0);
        let half_v = f32x8::splat_t(token, 0.5);
        let dc_v = f32x8::splat_t(token, dehaze_contrast);
        let dc_offset = f32x8::splat_t(token, 0.5 * (1.0 - dehaze_contrast));

        let (chunks, tail) = f32x8::partition_slice_mut_t(token, l);
        for chunk in chunks {
            let mut v = f32x8::load_t(token, &*chunk);
            v = ((v - bp_v) * inv_range_v).max(zero_v);
            v *= wp_exp_v;
            v = v.max(zero_v).powf::<POWF_NONNEG_LOWP>(contrast_exp) * cs_v;
            let sm = (one_v - v * two_v).max(zero_v);
            v = (sm * sm).mul_add_relaxed(shadows_half, v);
            let hm = ((v - half_v) * two_v).max(zero_v).min(one_v);
            v -= hm * hm * highlights_half;
            v = v.mul_add_relaxed(dc_v, dc_offset);
            v.store(chunk);
        }
        for v in tail {
            let mut lv = *v;
            lv = ((lv - bp) * inv_range).max(0.0);
            lv *= wp_exp;
            if lv > 0.0 {
                lv = crate::fast_math::fast_powf(lv, contrast_exp) * contrast_scale;
            }
            let sm = (1.0 - lv * 2.0).max(0.0);
            lv += sm * sm * shadows * 0.5;
            let hm = ((lv - 0.5) * 2.0).clamp(0.0, 1.0);
            lv -= hm * hm * highlights * 0.5;
            lv = lv * dehaze_contrast + 0.5 * (1.0 - dehaze_contrast);
            *v = lv;
        }
    }

    // AB pass
    {
        const MAX_CHROMA: f32 = 0.4;
        let exp_v = f32x8::splat_t(token, exposure_chroma);
        let dc_v = f32x8::splat_t(token, dehaze_chroma);
        let temp_v = f32x8::splat_t(token, temp_offset);
        let tint_v = f32x8::splat_t(token, tint_offset);
        let sat_v = f32x8::splat_t(token, sat);
        let vib_v = f32x8::splat_t(token, vib_amount);
        let inv_mc = f32x8::splat_t(token, 1.0 / MAX_CHROMA);
        let one_v = f32x8::splat_t(token, 1.0);

        let (a_chunks, a_tail) = f32x8::partition_slice_mut_t(token, a);
        let (b_chunks, b_tail) = f32x8::partition_slice_mut_t(token, b);

        for (ac, bc) in a_chunks.iter_mut().zip(b_chunks.iter_mut()) {
            let mut av = f32x8::load_t(token, &*ac);
            let mut bv = f32x8::load_t(token, &*bc);
            av *= exp_v;
            bv *= exp_v;
            av *= dc_v;
            bv *= dc_v;
            bv += temp_v;
            av += tint_v;
            av *= sat_v;
            bv *= sat_v;
            let chroma = (av * av + bv * bv).sqrt();
            let normalized = (chroma * inv_mc).min(one_v);
            let pf = (one_v - normalized).powf::<POWF_NONNEG_LOWP>(vib_protection);
            let scale = vib_v.mul_add_relaxed(pf, one_v);
            (av * scale).store(ac);
            (bv * scale).store(bc);
        }
        for (a_val, b_val) in a_tail.iter_mut().zip(b_tail.iter_mut()) {
            let mut av = *a_val * exposure_chroma;
            let mut bv = *b_val * exposure_chroma;
            av *= dehaze_chroma;
            bv *= dehaze_chroma;
            bv += temp_offset;
            av += tint_offset;
            av *= sat;
            bv *= sat;
            let chroma = (av * av + bv * bv).sqrt();
            let normalized = (chroma / MAX_CHROMA).min(1.0);
            let pf = crate::fast_math::fast_powf(1.0 - normalized, vib_protection);
            let scale = 1.0 + vib_amount * pf;
            *a_val = av * scale;
            *b_val = bv * scale;
        }
    }
}

#[archmage::attune(_*_t, define(f32x8))]
#[allow(dead_code)]
pub(super) fn fused_interleaved_adjust_tier(
    token: Token,
    src: &[f32],
    dst: &mut [f32],
    channels: u32,
    m1: &GamutMatrix,
    m1_inv: &GamutMatrix,
    inv_white: f32,
    reference_white: f32,
    bp: f32,
    inv_range: f32,
    wp_exp: f32,
    contrast_exp: f32,
    contrast_scale: f32,
    shadows: f32,
    highlights: f32,
    dehaze_contrast: f32,
    dehaze_chroma: f32,
    exposure_chroma: f32,
    temp_offset: f32,
    tint_offset: f32,
    sat: f32,
    vib_amount: f32,
    vib_protection: f32,
) {
    let ch = channels as usize;
    let n = dst.len() / ch;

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

    let inv_white_v = f32x8::splat_t(token, inv_white);
    let white_v = f32x8::splat_t(token, reference_white);
    let zero_v = f32x8::zero_t(token);

    let bp_v = f32x8::splat_t(token, bp);
    let inv_range_v = f32x8::splat_t(token, inv_range);
    let wp_exp_v = f32x8::splat_t(token, wp_exp);
    let cs_v = f32x8::splat_t(token, contrast_scale);
    let shadows_half = f32x8::splat_t(token, shadows * 0.5);
    let highlights_half = f32x8::splat_t(token, highlights * 0.5);
    let one_v = f32x8::splat_t(token, 1.0);
    let two_v = f32x8::splat_t(token, 2.0);
    let half_v = f32x8::splat_t(token, 0.5);
    let dc_v = f32x8::splat_t(token, dehaze_contrast);
    let dc_offset = f32x8::splat_t(token, 0.5 * (1.0 - dehaze_contrast));

    let exp_chroma_v = f32x8::splat_t(token, exposure_chroma);
    let dc_chroma_v = f32x8::splat_t(token, dehaze_chroma);
    let temp_v = f32x8::splat_t(token, temp_offset);
    let tint_v = f32x8::splat_t(token, tint_offset);
    let sat_v = f32x8::splat_t(token, sat);
    let vib_v = f32x8::splat_t(token, vib_amount);
    let inv_mc = f32x8::splat_t(token, 1.0 / 0.4);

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

        let mut ok_l = m2_00.mul_add_relaxed(l_, m2_01.mul_add_relaxed(m_, m2_02 * s_));
        let mut ok_a = m2_10.mul_add_relaxed(l_, m2_11.mul_add_relaxed(m_, m2_12 * s_));
        let mut ok_b = m2_20.mul_add_relaxed(l_, m2_21.mul_add_relaxed(m_, m2_22 * s_));

        ok_l = ((ok_l - bp_v) * inv_range_v).max(zero_v);
        ok_l *= wp_exp_v;
        ok_l = ok_l.max(zero_v).powf::<POWF_NONNEG_LOWP>(contrast_exp) * cs_v;
        let sm = (one_v - ok_l * two_v).max(zero_v);
        ok_l = (sm * sm).mul_add_relaxed(shadows_half, ok_l);
        let hm = ((ok_l - half_v) * two_v).max(zero_v).min(one_v);
        ok_l -= hm * hm * highlights_half;
        ok_l = ok_l.mul_add_relaxed(dc_v, dc_offset);

        ok_a *= exp_chroma_v;
        ok_b *= exp_chroma_v;
        ok_a *= dc_chroma_v;
        ok_b *= dc_chroma_v;
        ok_b += temp_v;
        ok_a += tint_v;
        ok_a *= sat_v;
        ok_b *= sat_v;
        let chroma = (ok_a * ok_a + ok_b * ok_b).sqrt();
        let normalized = (chroma * inv_mc).min(one_v);
        let pf = (one_v - normalized).powf::<POWF_NONNEG_LOWP>(vib_protection);
        let vib_scale = vib_v.mul_add_relaxed(pf, one_v);
        ok_a *= vib_scale;
        ok_b *= vib_scale;

        let l2 = im2_00.mul_add_relaxed(ok_l, im2_01.mul_add_relaxed(ok_a, im2_02 * ok_b));
        let m2 = im2_10.mul_add_relaxed(ok_l, im2_11.mul_add_relaxed(ok_a, im2_12 * ok_b));
        let s2 = im2_20.mul_add_relaxed(ok_l, im2_21.mul_add_relaxed(ok_a, im2_22 * ok_b));

        let lms_l2 = l2 * l2 * l2;
        let lms_m2 = m2 * m2 * m2;
        let lms_s2 = s2 * s2 * s2;

        let r_out = (im1_00
            .mul_add_relaxed(lms_l2, im1_01.mul_add_relaxed(lms_m2, im1_02 * lms_s2))
            * white_v)
            .max(zero_v);
        let g_out = (im1_10
            .mul_add_relaxed(lms_l2, im1_11.mul_add_relaxed(lms_m2, im1_12 * lms_s2))
            * white_v)
            .max(zero_v);
        let b_out = (im1_20
            .mul_add_relaxed(lms_l2, im1_21.mul_add_relaxed(lms_m2, im1_22 * lms_s2))
            * white_v)
            .max(zero_v);

        let r_a = r_out.to_array();
        let g_a = g_out.to_array();
        let b_a = b_out.to_array();
        for j in 0..8 {
            let base = (i + j) * ch;
            dst[base] = r_a[j];
            dst[base + 1] = g_a[j];
            dst[base + 2] = b_a[j];
        }

        i += 8;
    }

    for idx in i..n {
        let base = idx * ch;
        let r = src[base] * inv_white;
        let g = src[base + 1] * inv_white;
        let bv = src[base + 2] * inv_white;
        let [mut ok_l, mut ok_a, mut ok_b] = rgb_to_oklab(r, g, bv, m1);

        ok_l = ((ok_l - bp) * inv_range).max(0.0);
        ok_l *= wp_exp;
        if ok_l > 0.0 {
            ok_l = crate::fast_math::fast_powf(ok_l, contrast_exp) * contrast_scale;
        }
        let sm = (1.0 - ok_l * 2.0).max(0.0);
        ok_l += sm * sm * shadows * 0.5;
        let hm = ((ok_l - 0.5) * 2.0).clamp(0.0, 1.0);
        ok_l -= hm * hm * highlights * 0.5;
        ok_l = ok_l * dehaze_contrast + 0.5 * (1.0 - dehaze_contrast);

        ok_a *= exposure_chroma * dehaze_chroma;
        ok_b *= exposure_chroma * dehaze_chroma;
        ok_b += temp_offset;
        ok_a += tint_offset;
        ok_a *= sat;
        ok_b *= sat;
        let chroma = (ok_a * ok_a + ok_b * ok_b).sqrt();
        let pf = crate::fast_math::fast_powf(1.0 - (chroma / 0.4).min(1.0), vib_protection);
        let vib_scale = 1.0 + vib_amount * pf;
        ok_a *= vib_scale;
        ok_b *= vib_scale;

        let [r_out, g_out, b_out] = oklab_to_rgb(ok_l, ok_a, ok_b, m1_inv);
        dst[base] = (r_out * reference_white).max(0.0);
        dst[base + 1] = (g_out * reference_white).max(0.0);
        dst[base + 2] = (b_out * reference_white).max(0.0);
    }
}
