//! Separable Gaussian blur (FIR + stackblur hybrid) unified across SIMD tiers
//! via `#[archmage::attune(_*_t, define(f32x8))]`.

#![allow(clippy::too_many_arguments)]

use crate::blur::{GaussianKernel, kernel_sigma, should_use_stackblur, sigma_to_stackblur_radius};
use crate::context::FilterContext;
use crate::prelude::*;
use magetypes::simd::backends::{F32x8Backend, F32x8Convert};
use magetypes::simd::generic::f32x8 as GenericF32x8;

#[archmage::attune(_*_t, define(f32x8))]
pub(super) fn gaussian_blur_plane_tier(
    token: Token,
    src: &[f32],
    dst: &mut [f32],
    width: u32,
    height: u32,
    kernel: &GaussianKernel,
    ctx: &mut FilterContext,
) {
    let sigma = kernel_sigma(kernel);
    if should_use_stackblur(sigma) {
        let radius = sigma_to_stackblur_radius(sigma);
        stackblur_plane_generic(token, src, dst, width, height, radius, ctx);
        return;
    }
    gaussian_blur_fir_generic(token, src, dst, width, height, kernel, ctx);
}

#[inline(always)]
fn gaussian_blur_fir_generic<T: F32x8Backend + F32x8Convert + Copy>(
    token: T,
    src: &[f32],
    dst: &mut [f32],
    width: u32,
    height: u32,
    kernel: &GaussianKernel,
    ctx: &mut FilterContext,
) {
    type V<T> = GenericF32x8<T>;

    let w = width as usize;
    let h = height as usize;
    let radius = kernel.radius;

    let mut h_buf = ctx.take_f32(w * h);
    let mut padded = ctx.take_f32(w + 2 * radius);

    // Horizontal pass
    for y in 0..h {
        let row = &src[y * w..(y + 1) * w];
        padded.clear();
        let edge_l = row[0];
        let edge_r = row[w - 1];
        padded.extend(core::iter::repeat_n(edge_l, radius));
        padded.extend_from_slice(row);
        padded.extend(core::iter::repeat_n(edge_r, radius));

        let out_row = &mut h_buf[y * w..(y + 1) * w];
        let (out_chunks, out_tail) = V::<T>::partition_slice_mut_t(token, out_row);

        for (ci, out_chunk) in out_chunks.iter_mut().enumerate() {
            let x = ci * 8;
            let mut acc = V::<T>::zero_t(token);
            for (k, &weight) in kernel.weights().iter().enumerate() {
                let wv = V::<T>::splat_t(token, weight);
                let src_chunk: &[f32; 8] = padded[x + k..x + k + 8].try_into().unwrap();
                let vals = V::<T>::load_t(token, src_chunk);
                acc = vals.mul_add_relaxed(wv, acc);
            }
            acc.store(out_chunk);
        }

        let x_start = out_chunks.len() * 8;
        for (xi, v) in out_tail.iter_mut().enumerate() {
            let x = x_start + xi;
            let mut sum = 0.0f32;
            for (k, &weight) in kernel.weights().iter().enumerate() {
                sum += padded[x + k] * weight;
            }
            *v = sum;
        }
    }

    // Vertical pass
    for y in 0..h {
        let out_row = &mut dst[y * w..(y + 1) * w];
        let (out_chunks, out_tail) = V::<T>::partition_slice_mut_t(token, out_row);

        for (ci, out_chunk) in out_chunks.iter_mut().enumerate() {
            let x = ci * 8;
            let mut acc = V::<T>::zero_t(token);
            for (k, &weight) in kernel.weights().iter().enumerate() {
                let sy = (y + k).saturating_sub(radius).min(h - 1);
                let wv = V::<T>::splat_t(token, weight);
                let src_chunk: &[f32; 8] = h_buf[sy * w + x..sy * w + x + 8].try_into().unwrap();
                acc = V::<T>::load_t(token, src_chunk).mul_add_relaxed(wv, acc);
            }
            acc.store(out_chunk);
        }

        let x_start = out_chunks.len() * 8;
        for (xi, v) in out_tail.iter_mut().enumerate() {
            let x = x_start + xi;
            let mut sum = 0.0f32;
            for (k, &weight) in kernel.weights().iter().enumerate() {
                let sy = (y + k).saturating_sub(radius).min(h - 1);
                sum += h_buf[sy * w + x] * weight;
            }
            *v = sum;
        }
    }

    ctx.return_f32(padded);
    ctx.return_f32(h_buf);
}

#[inline(always)]
fn stackblur_plane_generic<T: F32x8Backend + F32x8Convert + Copy>(
    token: T,
    src: &[f32],
    dst: &mut [f32],
    width: u32,
    height: u32,
    radius: u32,
    ctx: &mut FilterContext,
) {
    use crate::blur::stackblur_row;
    type V<T> = GenericF32x8<T>;

    if radius == 0 {
        dst.copy_from_slice(src);
        return;
    }

    let w = width as usize;
    let h = height as usize;
    let r = radius as usize;
    let n = w * h;
    let stack_size = 2 * r + 1;
    let inv_div = 1.0 / ((r as f32 + 1.0) * (r as f32 + 1.0));
    let inv_div_v = V::<T>::splat_t(token, inv_div);

    let mut h_buf = ctx.take_f32(n);
    let mut stack_scratch = ctx.take_f32(stack_size);

    for y in 0..h {
        let row = &src[y * w..][..w];
        let out = &mut h_buf[y * w..][..w];
        stackblur_row(row, out, w, r, &mut stack_scratch, inv_div);
    }

    ctx.return_f32(stack_scratch);

    let num_tiles = w / 8;
    let mut stack_v: Vec<[f32; 8]> = vec![[0.0; 8]; stack_size];

    for tile in 0..num_tiles {
        let x = tile * 8;

        let mut sum = V::<T>::zero_t(token);
        let mut sum_in = V::<T>::zero_t(token);
        let mut sum_out = V::<T>::zero_t(token);

        let first: &[f32; 8] = h_buf[x..x + 8].try_into().unwrap();
        let first_v = V::<T>::load_t(token, first);
        for sv in stack_v.iter_mut().take(r + 1) {
            *sv = first_v.to_array();
        }

        for (i, sv) in stack_v.iter_mut().enumerate().take(stack_size).skip(r + 1) {
            let offset = i - r;
            let sy = offset.min(h - 1);
            let chunk: &[f32; 8] = h_buf[sy * w + x..sy * w + x + 8].try_into().unwrap();
            *sv = V::<T>::load_t(token, chunk).to_array();
        }

        for (i, sv) in stack_v.iter().enumerate().take(stack_size) {
            let dist = r.abs_diff(i);
            let weight = V::<T>::splat_t(token, (r + 1 - dist) as f32);
            let val = V::<T>::from_array_t(token, *sv);
            sum = val.mul_add_relaxed(weight, sum);
        }

        for sv in stack_v.iter().take(r + 1) {
            sum_out += V::<T>::from_array_t(token, *sv);
        }
        for sv in stack_v.iter().take(stack_size).skip(r + 1) {
            sum_in += V::<T>::from_array_t(token, *sv);
        }

        let mut sp = 0usize;

        for y in 0..h {
            let out: &mut [f32; 8] = (&mut dst[y * w + x..y * w + x + 8]).try_into().unwrap();
            (sum * inv_div_v).store(out);

            sum -= sum_out;
            let old_val = V::<T>::from_array_t(token, stack_v[sp]);
            sum_out -= old_val;

            let new_y = (y + r + 1).min(h - 1);
            let new_chunk: &[f32; 8] = h_buf[new_y * w + x..new_y * w + x + 8].try_into().unwrap();
            let new_val = V::<T>::load_t(token, new_chunk);
            stack_v[sp] = new_val.to_array();
            sum_in += new_val;

            sum += sum_in;

            sp += 1;
            if sp >= stack_size {
                sp = 0;
            }

            let center_idx = if sp + r >= stack_size {
                sp + r - stack_size
            } else {
                sp + r
            };
            let center_val = V::<T>::from_array_t(token, stack_v[center_idx]);
            sum_out += center_val;
            sum_in -= center_val;
        }
    }

    let x_start = num_tiles * 8;
    if x_start < w {
        let mut stack_scalar = ctx.take_f32(stack_size);
        let mut col_buf = ctx.take_f32(h);
        let mut col_out = ctx.take_f32(h);

        for x in x_start..w {
            for y in 0..h {
                col_buf[y] = h_buf[y * w + x];
            }
            crate::blur::stackblur_row(&col_buf, &mut col_out, h, r, &mut stack_scalar, inv_div);
            for y in 0..h {
                dst[y * w + x] = col_out[y];
            }
        }

        ctx.return_f32(col_out);
        ctx.return_f32(col_buf);
        ctx.return_f32(stack_scalar);
    }

    ctx.return_f32(h_buf);
}
