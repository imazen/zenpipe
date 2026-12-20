//! Unified SIMD dispatch for zenfilters via `#[archmage::attune]` / `archmage::attuned!`
//! and domain-checked `magemath 0.1.1`.

use crate::blur::GaussianKernel;
use crate::context::FilterContext;
use zenpixels_convert::gamut::GamutMatrix;

mod blur_sharpen;
mod fused;
mod oklab;
mod plane_ops;

use blur_sharpen::*;
use fused::*;
use oklab::*;
use plane_ops::*;

/// Domain-checked signed cube-root configuration for Oklab LMS conversion.
///
/// `CbrtfDomain::Bounded` covers `(-f32::MAX / 3.0, f32::MAX / 3.0)` (including
/// tiny negative out-of-gamut LMS values), flushes subnormals to signed zero,
/// and stays inline at the caller's SIMD tier (`Execution::Caller`).
pub(crate) const CBRTF_OKLAB_LOWP: u128 = magemath::cbrtf::CbrtfOptions::new()
    .domain(magemath::cbrtf::CbrtfDomain::Bounded)
    .clamp_out_of_bounds()
    .lowp()
    .portability(magemath::Portability::BackendDependent)
    .execution(magemath::Execution::Caller)
    .bits();

/// Domain-checked non-negative power configuration for contrast, sigmoid, and vibrance curves.
pub(crate) const POWF_NONNEG_LOWP: u128 = magemath::powf::PowfOptions::new()
    .domain(magemath::powf::PowfDomain::NonNegative)
    .clamp_out_of_bounds()
    .lowp()
    .portability(magemath::Portability::BackendDependent)
    .execution(magemath::Execution::Caller)
    .bits();

/// Dispatch: scale every element of a plane by a constant factor.
pub(crate) fn scale_plane(plane: &mut [f32], factor: f32) {
    archmage::attuned!(
        scale_plane_tier(plane, factor),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: FUSED `p = p * factor + offset` over a plane, one pass (not FMA).
pub(crate) fn scale_offset_plane(plane: &mut [f32], factor: f32, offset: f32) {
    archmage::attuned!(
        scale_offset_plane_tier(plane, factor, offset),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: FUSED `p = clamp(p * factor + offset, lo, hi)`, one pass (NaN-preserving).
pub(crate) fn scale_offset_clamp_plane(
    plane: &mut [f32],
    factor: f32,
    offset: f32,
    lo: f32,
    hi: f32,
) {
    archmage::attuned!(
        scale_offset_clamp_plane_tier(plane, factor, offset, lo, hi),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: add a constant to every element of a plane.
pub(crate) fn offset_plane(plane: &mut [f32], offset: f32) {
    archmage::attuned!(
        offset_plane_tier(plane, offset),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: power-curve contrast on a plane: `v = v^exp * scale` (v > 0).
pub(crate) fn power_contrast_plane(plane: &mut [f32], exp: f32, scale: f32) {
    archmage::attuned!(
        power_contrast_plane_tier(plane, exp, scale),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: sigmoid tone map on L plane.
pub(crate) fn sigmoid_tone_map_plane(plane: &mut [f32], contrast: f32, bias_a: f32) {
    archmage::attuned!(
        sigmoid_tone_map_plane_tier(plane, contrast, bias_a),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: unsharp mask fuse: dst[i] = (src[i] + (src[i] - blurred[i]) * amount).max(0)
pub(crate) fn unsharp_fuse(src: &[f32], blurred: &[f32], dst: &mut [f32], amount: f32) {
    archmage::attuned!(
        unsharp_fuse_tier(src, blurred, dst, amount),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: separable Gaussian blur on a single f32 plane.
pub(crate) fn gaussian_blur_plane_dispatch(
    src: &[f32],
    dst: &mut [f32],
    width: u32,
    height: u32,
    kernel: &GaussianKernel,
    ctx: &mut FilterContext,
) {
    archmage::attuned!(
        gaussian_blur_plane_tier(src, dst, width, height, kernel, ctx),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: brilliance apply: adaptive local contrast correction.
pub(crate) fn brilliance_apply(
    src_l: &[f32],
    avg_l: &[f32],
    dst_l: &mut [f32],
    amount: f32,
    shadow_strength: f32,
    highlight_strength: f32,
) {
    archmage::attuned!(
        brilliance_apply_tier(
            src_l,
            avg_l,
            dst_l,
            amount,
            shadow_strength,
            highlight_strength
        ),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: scatter interleaved linear RGB f32 to planar Oklab.
pub(crate) fn scatter_oklab(
    src: &[f32],
    l: &mut [f32],
    a: &mut [f32],
    b: &mut [f32],
    channels: u32,
    m1: &GamutMatrix,
    inv_white: f32,
) {
    archmage::attuned!(
        scatter_oklab_tier(src, l, a, b, channels, m1, inv_white),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: gather planar Oklab to interleaved linear RGB f32.
pub(crate) fn gather_oklab(
    l: &[f32],
    a: &[f32],
    b: &[f32],
    dst: &mut [f32],
    channels: u32,
    m1_inv: &GamutMatrix,
    reference_white: f32,
) {
    archmage::attuned!(
        gather_oklab_tier(l, a, b, dst, channels, m1_inv, reference_white),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: scatter interleaved sRGB u8 to planar Oklab (fused path).
pub(crate) fn scatter_srgb_u8_to_oklab(
    src: &[u8],
    l: &mut [f32],
    a: &mut [f32],
    b: &mut [f32],
    channels: u32,
    m1: &GamutMatrix,
) {
    archmage::attuned!(
        scatter_srgb_u8_to_oklab_tier(src, l, a, b, channels, m1),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: gather planar Oklab to interleaved sRGB u8 (fused path).
pub(crate) fn gather_oklab_to_srgb_u8(
    l: &[f32],
    a: &[f32],
    b: &[f32],
    dst: &mut [u8],
    channels: u32,
    m1_inv: &GamutMatrix,
) {
    archmage::attuned!(
        gather_oklab_to_srgb_u8_tier(l, a, b, dst, channels, m1_inv),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: black point remap on a single plane.
pub(crate) fn black_point_plane(plane: &mut [f32], bp: f32, inv_range: f32) {
    archmage::attuned!(
        black_point_plane_tier(plane, bp, inv_range),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: 2D hue rotation on a/b planes.
pub(crate) fn hue_rotate(a: &mut [f32], b: &mut [f32], cos_r: f32, sin_r: f32) {
    archmage::attuned!(
        hue_rotate_tier(a, b, cos_r, sin_r),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: highlights and shadows recovery on L plane.
pub(crate) fn highlights_shadows(plane: &mut [f32], shadows: f32, highlights: f32) {
    archmage::attuned!(
        highlights_shadows_tier(plane, shadows, highlights),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: vibrance (smart saturation) on a/b planes.
pub(crate) fn vibrance(a: &mut [f32], b: &mut [f32], amount: f32, protection: f32) {
    archmage::attuned!(
        vibrance_tier(a, b, amount, protection),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: subtract two planes. dst[i] = a[i] - b[i]
pub(crate) fn subtract_planes(a: &[f32], b: &[f32], dst: &mut [f32]) {
    archmage::attuned!(
        subtract_planes_tier(a, b, dst),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: square a plane. dst[i] = src[i] * src[i]
pub(crate) fn square_plane(src: &[f32], dst: &mut [f32]) {
    archmage::attuned!(square_plane_tier(src, dst), [_v3, _neon, _wasm128, _scalar]);
}

/// Dispatch: wavelet soft-threshold and accumulate.
pub(crate) fn wavelet_threshold_accumulate(
    current: &[f32],
    smooth: &[f32],
    result: &mut [f32],
    threshold: f32,
) {
    archmage::attuned!(
        wavelet_threshold_accumulate_tier(current, smooth, result, threshold),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: add two planes with clamping to zero.
pub(crate) fn add_clamped(a: &[f32], b: &[f32], dst: &mut [f32]) {
    archmage::attuned!(add_clamped_tier(a, b, dst), [_v3, _neon, _wasm128, _scalar]);
}

/// Dispatch: adaptive sharpen per-pixel (detail extraction + energy gating).
pub(crate) fn adaptive_sharpen_apply(
    l: &[f32],
    detail: &[f32],
    energy: &[f32],
    dst: &mut [f32],
    amount: f32,
    noise_floor: f32,
    masking_threshold: f32,
) {
    archmage::attuned!(
        adaptive_sharpen_apply_tier(
            l,
            detail,
            energy,
            dst,
            amount,
            noise_floor,
            masking_threshold
        ),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: fused per-pixel adjustment (L pass + AB pass).
pub(crate) fn fused_adjust(
    l: &mut [f32],
    a: &mut [f32],
    b: &mut [f32],
    p: &crate::fused_params::FusedAdjustParams,
) {
    archmage::attuned!(
        fused_adjust_tier(
            l,
            a,
            b,
            p.bp,
            p.inv_range,
            p.wp_exp,
            p.contrast_exp,
            p.contrast_scale,
            p.shadows,
            p.highlights,
            p.dehaze_contrast,
            p.dehaze_chroma,
            p.exposure_chroma,
            p.temp_offset,
            p.tint_offset,
            p.sat,
            p.vib_amount,
            p.vib_protection
        ),
        [_v3, _neon, _wasm128, _scalar]
    );
}

/// Dispatch: fused interleaved per-pixel adjustment (RGB→Oklab→adjust→RGB in one pass).
#[allow(dead_code, clippy::too_many_arguments)]
pub(crate) fn fused_interleaved_adjust(
    src: &[f32],
    dst: &mut [f32],
    channels: u32,
    m1: &GamutMatrix,
    m1_inv: &GamutMatrix,
    inv_white: f32,
    reference_white: f32,
    p: &crate::fused_params::FusedAdjustParams,
) {
    archmage::attuned!(
        fused_interleaved_adjust_tier(
            src,
            dst,
            channels,
            m1,
            m1_inv,
            inv_white,
            reference_white,
            p.bp,
            p.inv_range,
            p.wp_exp,
            p.contrast_exp,
            p.contrast_scale,
            p.shadows,
            p.highlights,
            p.dehaze_contrast,
            p.dehaze_chroma,
            p.exposure_chroma,
            p.temp_offset,
            p.tint_offset,
            p.sat,
            p.vib_amount,
            p.vib_protection
        ),
        [_v3, _neon, _wasm128, _scalar]
    );
}

#[cfg(test)]
mod scale_offset_fusion_gate {
    use alloc::vec::Vec;

    #[test]
    fn fused_scale_offset_clamp_matches_two_passes() {
        let mut s = 0xC0FF_EE11u32;
        for n in [0usize, 1, 7, 8, 9, 17, 64, 1000] {
            let base: Vec<f32> = (0..n)
                .map(|i| {
                    s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    match i % 7 {
                        0 => f32::NAN,
                        1 => f32::INFINITY,
                        2 => f32::NEG_INFINITY,
                        3 => -0.0,
                        _ => ((s >> 8) as f32 / 4_194_304.0) - 2.0,
                    }
                })
                .collect();
            for &(f, o, lo, hi) in &[
                (1.0f32, 0.0f32, 0.0f32, 1.0f32),
                (0.5, 0.25, 0.1, 0.9),
                (-1.0, 1.0, 0.0, 1.0),
                (3.0, 0.1, -1.0, 2.0),
            ] {
                let mut fused = base.clone();
                super::scale_offset_clamp_plane(&mut fused, f, o, lo, hi);

                let mut seq = base.clone();
                super::scale_offset_plane(&mut seq, f, o);
                for v in seq.iter_mut() {
                    *v = v.clamp(lo, hi);
                }

                let a: Vec<u32> = fused.iter().map(|v| v.to_bits()).collect();
                let b: Vec<u32> = seq.iter().map(|v| v.to_bits()).collect();
                assert_eq!(
                    a, b,
                    "clamp fusion diverges at n={n} f={f} o={o} lo={lo} hi={hi}"
                );
            }
        }
    }

    #[test]
    fn fused_scale_offset_matches_two_passes() {
        let mut s = 0x5EED_1234u32;
        for n in [0usize, 1, 3, 7, 8, 9, 15, 16, 17, 31, 64, 1000] {
            let base: Vec<f32> = (0..n)
                .map(|i| {
                    s = s.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                    match i % 6 {
                        0 => 0.0,
                        1 => -0.0,
                        2 => f32::MIN_POSITIVE,
                        _ => ((s >> 8) as f32 / 4_194_304.0) - 2.0,
                    }
                })
                .collect();
            for &(f, o) in &[
                (1.0f32, 0.0f32),
                (-1.0, 1.0),
                (0.5, 0.25),
                (1.3, -0.15),
                (1e-20, 1e20),
                (3.0, 0.1),
            ] {
                let mut fused = base.clone();
                super::scale_offset_plane(&mut fused, f, o);

                let mut seq = base.clone();
                super::scale_plane(&mut seq, f);
                super::offset_plane(&mut seq, o);

                let a: Vec<u32> = fused.iter().map(|v| v.to_bits()).collect();
                let b: Vec<u32> = seq.iter().map(|v| v.to_bits()).collect();
                assert_eq!(a, b, "fused scale+offset diverges at n={n} f={f} o={o}");
            }
        }
    }

    #[test]
    fn oklab_scatter_handles_negative_out_of_gamut_lms() {
        // Out-of-gamut negative linear RGB values produce negative LMS components;
        // verify magemath CbrtfDomain::Bounded handles them cleanly with no NaN.
        let src: Vec<f32> = [-0.25, 0.5, 1.2, -0.05, 0.0, 0.0, 0.0, 1.0, 0.0]
            .into_iter()
            .cycle()
            .take(16 * 3)
            .collect();
        let mut l = alloc::vec![0.0f32; 16];
        let mut a = alloc::vec![0.0f32; 16];
        let mut b = alloc::vec![0.0f32; 16];
        let space =
            zenpixels_convert::oklab::OklabSpace::for_primaries(zenpixels::Primaries::Bt709)
                .unwrap();
        let m1 = *space.rgb_to_lms();
        super::scatter_oklab(&src, &mut l, &mut a, &mut b, 3, &m1, 1.0);
        assert!(l.iter().all(|v| v.is_finite()));
        assert!(a.iter().all(|v| v.is_finite()));
        assert!(b.iter().all(|v| v.is_finite()));
    }
}
