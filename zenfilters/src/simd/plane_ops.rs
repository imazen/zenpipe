//! Portable `f32x8` plane kernels unified across x86-64 AVX2+FMA (`_v3`),
//! AArch64 NEON (`_neon`), WASM SIMD128 (`_wasm128`), and scalar (`_scalar`)
//! via `#[archmage::attune(_*_t, define(f32x8))]` and `magemath::SimdMath`.

#![allow(clippy::too_many_arguments)]

use magemath::SimdMath as _;

use super::POWF_NONNEG_LOWP;

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn scale_plane_tier(token: Token, plane: &mut [f32], factor: f32) {
    let factor_v = f32x8::splat_t(token, factor);
    let (chunks, tail) = f32x8::partition_slice_mut_t(token, plane);
    for chunk in chunks {
        let v = f32x8::load_t(token, chunk);
        (v * factor_v).store(chunk);
    }
    for v in tail {
        *v *= factor;
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn scale_offset_plane_tier(token: Token, plane: &mut [f32], factor: f32, offset: f32) {
    let factor_v = f32x8::splat_t(token, factor);
    let offset_v = f32x8::splat_t(token, offset);
    let (chunks, tail) = f32x8::partition_slice_mut_t(token, plane);
    for chunk in chunks {
        let v = f32x8::load_t(token, chunk);
        // Deliberately NOT an FMA: two roundings match `scale_plane` then `offset_plane` bit-for-bit.
        ((v * factor_v) + offset_v).store(chunk);
    }
    for v in tail {
        *v = (*v * factor) + offset;
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn scale_offset_clamp_plane_tier(
    token: Token,
    plane: &mut [f32],
    factor: f32,
    offset: f32,
    lo: f32,
    hi: f32,
) {
    let factor_v = f32x8::splat_t(token, factor);
    let offset_v = f32x8::splat_t(token, offset);
    let lo_v = f32x8::splat_t(token, lo);
    let hi_v = f32x8::splat_t(token, hi);
    let (chunks, tail) = f32x8::partition_slice_mut_t(token, plane);
    for chunk in chunks {
        let v = f32x8::load_t(token, chunk);
        let t = (v * factor_v) + offset_v;
        let clamped = f32x8::blend(
            t.simd_lt(lo_v),
            lo_v,
            f32x8::blend(t.simd_gt(hi_v), hi_v, t),
        );
        clamped.store(chunk);
    }
    for v in tail {
        *v = ((*v * factor) + offset).clamp(lo, hi);
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn offset_plane_tier(token: Token, plane: &mut [f32], offset: f32) {
    let offset_v = f32x8::splat_t(token, offset);
    let (chunks, tail) = f32x8::partition_slice_mut_t(token, plane);
    for chunk in chunks {
        let v = f32x8::load_t(token, chunk);
        (v + offset_v).store(chunk);
    }
    for v in tail {
        *v += offset;
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn power_contrast_plane_tier(token: Token, plane: &mut [f32], exp: f32, scale: f32) {
    let scale_v = f32x8::splat_t(token, scale);
    let zero_v = f32x8::zero_t(token);
    let (chunks, tail) = f32x8::partition_slice_mut_t(token, plane);
    for chunk in chunks {
        let v = f32x8::load_t(token, &*chunk);
        let powered = v.max(zero_v).powf::<POWF_NONNEG_LOWP>(exp);
        (powered * scale_v).store(chunk);
    }
    for v in tail {
        if *v > 0.0 {
            *v = crate::fast_math::fast_powf(*v, exp) * scale;
        }
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn sigmoid_tone_map_plane_tier(
    token: Token,
    plane: &mut [f32],
    contrast: f32,
    bias_a: f32,
) {
    let one_v = f32x8::splat_t(token, 1.0);
    let zero_v = f32x8::zero_t(token);
    let bias_a_v = f32x8::splat_t(token, bias_a);
    let eps_v = f32x8::splat_t(token, 1e-7);
    let has_bias = bias_a.abs() > 1e-6;

    let (chunks, tail) = f32x8::partition_slice_mut_t(token, plane);
    for chunk in chunks {
        let mut x = f32x8::load_t(token, &*chunk).max(zero_v).min(one_v);
        if has_bias {
            let denom = (one_v - x).mul_add_relaxed(bias_a_v, one_v);
            x = (x / denom).max(zero_v).min(one_v);
        }
        let x_safe = x.max(eps_v);
        let ratio = (one_v - x_safe) / x_safe;
        let powered = ratio.powf::<POWF_NONNEG_LOWP>(contrast);
        let result = one_v / (one_v + powered);

        let is_zero = x.simd_le(zero_v);
        let is_one = x.simd_ge(one_v);
        let r = f32x8::blend(is_zero, zero_v, result);
        let r = f32x8::blend(is_one, one_v, r);
        r.store(chunk);
    }
    for v in tail {
        let mut x = v.clamp(0.0, 1.0);
        if has_bias {
            x = (x / (bias_a * (1.0 - x) + 1.0)).clamp(0.0, 1.0);
        }
        *v = if x <= 0.0 {
            0.0
        } else if x >= 1.0 {
            1.0
        } else {
            let ratio = crate::fast_math::fast_powf((1.0 - x) / x, contrast);
            1.0 / (1.0 + ratio)
        };
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn unsharp_fuse_tier(
    token: Token,
    src: &[f32],
    blurred: &[f32],
    dst: &mut [f32],
    amount: f32,
) {
    let amount_v = f32x8::splat_t(token, amount);
    let zero_v = f32x8::zero_t(token);

    let (src_chunks, _) = f32x8::partition_slice_t(token, src);
    let (blur_chunks, _) = f32x8::partition_slice_t(token, blurred);
    let (dst_chunks, dst_tail) = f32x8::partition_slice_mut_t(token, dst);

    for ((sc, bc), dc) in src_chunks
        .iter()
        .zip(blur_chunks.iter())
        .zip(dst_chunks.iter_mut())
    {
        let orig = f32x8::load_t(token, sc);
        let blur = f32x8::load_t(token, bc);
        let hp = orig - blur;
        hp.mul_add_relaxed(amount_v, orig).max(zero_v).store(dc);
    }

    let done = src_chunks.len() * 8;
    for (i, v) in dst_tail.iter_mut().enumerate() {
        let idx = done + i;
        *v = (src[idx] + (src[idx] - blurred[idx]) * amount).max(0.0);
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn brilliance_apply_tier(
    token: Token,
    src_l: &[f32],
    avg_l: &[f32],
    dst_l: &mut [f32],
    amount: f32,
    shadow_str: f32,
    highlight_str: f32,
) {
    let one = f32x8::splat_t(token, 1.0);
    let two = f32x8::splat_t(token, 2.0);
    let three = f32x8::splat_t(token, 3.0);
    let min_avg = f32x8::splat_t(token, 0.001);
    let zero = f32x8::zero_t(token);
    let sa = f32x8::splat_t(token, shadow_str * amount);
    let ha = f32x8::splat_t(token, highlight_str * amount);

    let (src_chunks, _) = f32x8::partition_slice_t(token, src_l);
    let (avg_chunks, _) = f32x8::partition_slice_t(token, avg_l);
    let (dst_chunks, dst_tail) = f32x8::partition_slice_mut_t(token, dst_l);

    for ((sc, ac), dc) in src_chunks
        .iter()
        .zip(avg_chunks.iter())
        .zip(dst_chunks.iter_mut())
    {
        let l = f32x8::load_t(token, sc);
        let avg = f32x8::load_t(token, ac).max(min_avg);
        let ratio = l / avg;

        let st = (one - ratio).max(zero).min(one);
        let shadow_curve = st * st * (three - two * st);
        let shadow_corr = shadow_curve.mul_add_relaxed(sa, one);

        let ht = (ratio - one).max(zero).min(one);
        let highlight_curve = ht * ht * (three - two * ht);
        let highlight_corr = one - highlight_curve * ha;

        let is_shadow = ratio.simd_lt(one);
        let correction = f32x8::blend(is_shadow, shadow_corr, highlight_corr);
        (l * correction).store(dc);
    }

    let done = src_chunks.len() * 8;
    for (i, v) in dst_tail.iter_mut().enumerate() {
        let idx = done + i;
        let l = src_l[idx];
        let avg = avg_l[idx].max(0.001);
        let ratio = l / avg;
        let c = if ratio < 1.0 {
            let t = (1.0 - ratio).clamp(0.0, 1.0);
            1.0 + t * t * (3.0 - 2.0 * t) * shadow_str * amount
        } else {
            let t = (ratio - 1.0).clamp(0.0, 1.0);
            1.0 - t * t * (3.0 - 2.0 * t) * highlight_str * amount
        };
        *v = l * c;
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn black_point_plane_tier(token: Token, plane: &mut [f32], bp: f32, inv_range: f32) {
    let bp_v = f32x8::splat_t(token, bp);
    let inv_range_v = f32x8::splat_t(token, inv_range);
    let zero_v = f32x8::zero_t(token);
    let (chunks, tail) = f32x8::partition_slice_mut_t(token, plane);
    for chunk in chunks {
        let v = f32x8::load_t(token, &*chunk);
        ((v - bp_v) * inv_range_v).max(zero_v).store(chunk);
    }
    for v in tail {
        *v = ((*v - bp) * inv_range).max(0.0);
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn hue_rotate_tier(token: Token, a: &mut [f32], b: &mut [f32], cos_r: f32, sin_r: f32) {
    let cos_v = f32x8::splat_t(token, cos_r);
    let sin_v = f32x8::splat_t(token, sin_r);
    let neg_sin_v = f32x8::splat_t(token, -sin_r);

    let (a_chunks, a_tail) = f32x8::partition_slice_mut_t(token, a);
    let (b_chunks, b_tail) = f32x8::partition_slice_mut_t(token, b);

    for (ac, bc) in a_chunks.iter_mut().zip(b_chunks.iter_mut()) {
        let av = f32x8::load_t(token, &*ac);
        let bv = f32x8::load_t(token, &*bc);
        cos_v.mul_add_relaxed(av, neg_sin_v * bv).store(ac);
        sin_v.mul_add_relaxed(av, cos_v * bv).store(bc);
    }
    for (a_val, b_val) in a_tail.iter_mut().zip(b_tail.iter_mut()) {
        let a_orig = *a_val;
        let b_orig = *b_val;
        *a_val = a_orig * cos_r - b_orig * sin_r;
        *b_val = a_orig * sin_r + b_orig * cos_r;
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn highlights_shadows_tier(
    token: Token,
    plane: &mut [f32],
    shadows: f32,
    highlights: f32,
) {
    let shadows_half = f32x8::splat_t(token, shadows * 0.5);
    let highlights_half = f32x8::splat_t(token, highlights * 0.5);
    let one_v = f32x8::splat_t(token, 1.0);
    let two_v = f32x8::splat_t(token, 2.0);
    let half_v = f32x8::splat_t(token, 0.5);
    let zero_v = f32x8::zero_t(token);

    let (chunks, tail) = f32x8::partition_slice_mut_t(token, plane);
    for chunk in chunks {
        let mut l = f32x8::load_t(token, &*chunk);
        let sm = (one_v - l * two_v).max(zero_v);
        l = (sm * sm).mul_add_relaxed(shadows_half, l);
        let hm = ((l - half_v) * two_v).max(zero_v).min(one_v);
        l -= hm * hm * highlights_half;
        l.store(chunk);
    }
    for v in tail {
        let l = *v;
        let sm = (1.0 - l * 2.0).max(0.0);
        let mut l_new = l + sm * sm * shadows * 0.5;
        let hm = ((l_new - 0.5) * 2.0).clamp(0.0, 1.0);
        l_new -= hm * hm * highlights * 0.5;
        *v = l_new;
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn vibrance_tier(
    token: Token,
    a: &mut [f32],
    b: &mut [f32],
    amount: f32,
    protection: f32,
) {
    const MAX_CHROMA: f32 = 0.4;
    let amount_v = f32x8::splat_t(token, amount);
    let inv_max_chroma_v = f32x8::splat_t(token, 1.0 / MAX_CHROMA);
    let one_v = f32x8::splat_t(token, 1.0);

    let (a_chunks, a_tail) = f32x8::partition_slice_mut_t(token, a);
    let (b_chunks, b_tail) = f32x8::partition_slice_mut_t(token, b);

    for (ac, bc) in a_chunks.iter_mut().zip(b_chunks.iter_mut()) {
        let av = f32x8::load_t(token, &*ac);
        let bv = f32x8::load_t(token, &*bc);
        let chroma = (av * av + bv * bv).sqrt();
        let normalized = (chroma * inv_max_chroma_v).min(one_v);
        let pf = (one_v - normalized).powf::<POWF_NONNEG_LOWP>(protection);
        let scale = amount_v.mul_add_relaxed(pf, one_v);
        (av * scale).store(ac);
        (bv * scale).store(bc);
    }
    for (a_val, b_val) in a_tail.iter_mut().zip(b_tail.iter_mut()) {
        let av = *a_val;
        let bv = *b_val;
        let chroma = (av * av + bv * bv).sqrt();
        let normalized = (chroma / MAX_CHROMA).min(1.0);
        let pf = crate::fast_math::fast_powf(1.0 - normalized, protection);
        let scale = 1.0 + amount * pf;
        *a_val = av * scale;
        *b_val = bv * scale;
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn subtract_planes_tier(token: Token, a: &[f32], b: &[f32], dst: &mut [f32]) {
    let n = dst.len();
    let mut i = 0;
    while i + 8 <= n {
        let av: &[f32; 8] = a[i..i + 8].try_into().unwrap();
        let bv: &[f32; 8] = b[i..i + 8].try_into().unwrap();
        let out: &mut [f32; 8] = (&mut dst[i..i + 8]).try_into().unwrap();
        (f32x8::load_t(token, av) - f32x8::load_t(token, bv)).store(out);
        i += 8;
    }
    for idx in i..n {
        dst[idx] = a[idx] - b[idx];
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn square_plane_tier(token: Token, src: &[f32], dst: &mut [f32]) {
    let n = dst.len();
    let mut i = 0;
    while i + 8 <= n {
        let sv: &[f32; 8] = src[i..i + 8].try_into().unwrap();
        let out: &mut [f32; 8] = (&mut dst[i..i + 8]).try_into().unwrap();
        let v = f32x8::load_t(token, sv);
        (v * v).store(out);
        i += 8;
    }
    for idx in i..n {
        dst[idx] = src[idx] * src[idx];
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn wavelet_threshold_accumulate_tier(
    token: Token,
    current: &[f32],
    smooth: &[f32],
    result: &mut [f32],
    threshold: f32,
) {
    let thresh_v = f32x8::splat_t(token, threshold);
    let neg_thresh_v = f32x8::splat_t(token, -threshold);
    let zero_v = f32x8::zero_t(token);
    let n = result.len();
    let mut i = 0;
    while i + 8 <= n {
        let c: &[f32; 8] = current[i..i + 8].try_into().unwrap();
        let s: &[f32; 8] = smooth[i..i + 8].try_into().unwrap();
        let r: &mut [f32; 8] = (&mut result[i..i + 8]).try_into().unwrap();
        let detail = f32x8::load_t(token, c) - f32x8::load_t(token, s);
        let pos = (detail - thresh_v).max(zero_v);
        let neg = (detail + thresh_v).min(zero_v);
        let is_pos = detail.simd_gt(thresh_v);
        let is_neg = detail.simd_lt(neg_thresh_v);
        let thresholded = f32x8::blend(is_pos, pos, f32x8::blend(is_neg, neg, zero_v));
        (f32x8::load_t(token, &*r) + thresholded).store(r);
        i += 8;
    }
    for idx in i..n {
        let detail = current[idx] - smooth[idx];
        result[idx] += if detail > threshold {
            detail - threshold
        } else if detail < -threshold {
            detail + threshold
        } else {
            0.0
        };
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn add_clamped_tier(token: Token, a: &[f32], b: &[f32], dst: &mut [f32]) {
    let zero_v = f32x8::zero_t(token);
    let n = dst.len();
    let mut i = 0;
    while i + 8 <= n {
        let av: &[f32; 8] = a[i..i + 8].try_into().unwrap();
        let bv: &[f32; 8] = b[i..i + 8].try_into().unwrap();
        let out: &mut [f32; 8] = (&mut dst[i..i + 8]).try_into().unwrap();
        (f32x8::load_t(token, av) + f32x8::load_t(token, bv))
            .max(zero_v)
            .store(out);
        i += 8;
    }
    for idx in i..n {
        dst[idx] = (a[idx] + b[idx]).max(0.0);
    }
}

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn adaptive_sharpen_apply_tier(
    token: Token,
    l: &[f32],
    detail: &[f32],
    energy: &[f32],
    dst: &mut [f32],
    amount: f32,
    noise_floor: f32,
    masking_threshold: f32,
) {
    let amount_v = f32x8::splat_t(token, amount);
    let nf_v = f32x8::splat_t(token, noise_floor);
    let mt_v = f32x8::splat_t(token, masking_threshold);
    let zero_v = f32x8::zero_t(token);
    let one_v = f32x8::splat_t(token, 1.0);
    let has_masking = masking_threshold > 1e-8;
    let n = dst.len();

    let mut i = 0;
    while i + 8 <= n {
        let lv: &[f32; 8] = l[i..i + 8].try_into().unwrap();
        let dv: &[f32; 8] = detail[i..i + 8].try_into().unwrap();
        let ev: &[f32; 8] = energy[i..i + 8].try_into().unwrap();
        let out: &mut [f32; 8] = (&mut dst[i..i + 8]).try_into().unwrap();

        let l_val = f32x8::load_t(token, lv);
        let d_val = f32x8::load_t(token, dv);
        let e_val = f32x8::load_t(token, ev).max(zero_v).sqrt();

        let gate = e_val / (e_val + nf_v);
        let mask = if has_masking {
            e_val / (e_val + mt_v)
        } else {
            one_v
        };
        (l_val + amount_v * d_val * gate * mask)
            .max(zero_v)
            .store(out);
        i += 8;
    }
    for idx in i..n {
        let e = energy[idx].max(0.0).sqrt();
        let gate = e / (e + noise_floor);
        let mask = if has_masking {
            e / (e + masking_threshold)
        } else {
            1.0
        };
        dst[idx] = (l[idx] + amount * detail[idx] * gate * mask).max(0.0);
    }
}
