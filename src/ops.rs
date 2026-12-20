//! Pixel operations that can be fused into a [`TransformSource`](crate::sources::TransformSource).
//!
//! Per-pixel ops are stateless and process strips independently — they need
//! no neighborhood context and can be fused into a single pass.
//!
//! # Generic conversion
//!
//! [`RowConverterOp`] wraps a [`zenpixels_convert::RowPlan`] as a
//! [`PixelOp`], supporting any format pair that zenpixels-convert can handle
//! (P3, BT.2020, PQ, HLG, etc.). Use [`RowConverterOp::must`] for common
//! conversions like `RGBA8_SRGB → RGBAF32_LINEAR`.

use crate::PixelFormat;
use crate::format::{self, aligned_stride};

/// A per-pixel operation applied to strip data.
///
/// Operations declare their input and output formats. When input != output,
/// the transform source allocates a separate output buffer. When they match,
/// the operation runs in-place on the same buffer.
pub trait PixelOp: Send {
    /// Apply the operation. `input` and `output` may alias if formats match.
    fn apply(&mut self, input: &[u8], output: &mut [u8], width: u32, height: u32);

    /// Apply the operation to a strip starting at global row `y_offset`.
    ///
    /// Row-position-dependent ops (e.g. ordered dithering in [`RowConverterOp`])
    /// override this so strip boundaries match full-frame processing bit-for-bit.
    fn apply_at(
        &mut self,
        y_offset: u32,
        input: &[u8],
        output: &mut [u8],
        width: u32,
        height: u32,
    ) {
        let _ = y_offset;
        self.apply(input, output, width, height);
    }

    /// Expected input format.
    fn input_format(&self) -> PixelFormat;

    /// Produced output format.
    fn output_format(&self) -> PixelFormat;

    /// If this op is a `RowConverterOp`, return a reference to its inner
    /// `RowPlan` for composition with adjacent converter ops.
    fn as_row_plan(&self) -> Option<&zenpixels_convert::RowPlan> {
        None
    }
}

// =========================================================================
// Generic RowPlan-based op
// =========================================================================

/// A [`PixelOp`] wrapping [`zenpixels_convert::RowPlan`].
///
/// Handles any format conversion that zenpixels-convert supports, including
/// P3, BT.2020, PQ, HLG, depth changes, alpha mode changes, and gamut
/// mapping — all via pre-computed conversion plans with no per-row allocation.
pub struct RowConverterOp {
    plan: zenpixels_convert::RowPlan,
    from: PixelFormat,
    to: PixelFormat,
}

impl RowConverterOp {
    /// Create a conversion op between any two formats using the BT.2408
    /// diffuse-white anchor (203 nits).
    ///
    /// Returns `None` if no conversion path exists.
    pub fn new(from: PixelFormat, to: PixelFormat) -> Option<Self> {
        Self::with_diffuse_white(from, to, zenpixels::DiffuseWhite::BT2408)
    }

    /// Create a conversion op between any two formats with an explicit
    /// HDR/SDR diffuse-white luminance anchor.
    ///
    /// Returns `None` if no conversion path exists.
    pub fn with_diffuse_white(
        from: PixelFormat,
        to: PixelFormat,
        white: zenpixels::DiffuseWhite,
    ) -> Option<Self> {
        #[allow(unused_mut)]
        let mut policy = zenpixels_convert::ConvertPolicy::permissive()
            .with_diffuse_white(white)
            .with_accelerators(crate::format::DEFAULT_ACCELERATORS);
        #[cfg(feature = "std")]
        {
            policy = policy.with_cms(alloc::sync::Arc::new(zenpixels_convert::Lcms));
        }
        let plan = zenpixels_convert::RowPlan::build(&from, &to, &policy, None).ok()?;
        Some(Self { plan, from, to })
    }

    /// Create a conversion op with explicit policy options.
    ///
    /// Validates alpha/depth/luma policies before creating the plan. Returns
    /// `None` if forbidden by policy or no path exists.
    pub fn new_explicit(
        from: PixelFormat,
        to: PixelFormat,
        policy: &zenpixels_convert::ConvertPolicy,
    ) -> Option<Self> {
        let plan = zenpixels_convert::RowPlan::build(&from, &to, policy, None).ok()?;
        Some(Self { plan, from, to })
    }

    /// Create from a pre-built `RowPlan`.
    pub fn from_plan(plan: zenpixels_convert::RowPlan) -> Self {
        let from = plan.source_format().clone();
        let to = plan.destination_format().clone();
        Self { plan, from, to }
    }

    /// Create a conversion op, panicking if no path exists.
    #[track_caller]
    pub fn must(from: PixelFormat, to: PixelFormat) -> Self {
        Self::new(from.clone(), to.clone()).unwrap_or_else(|| {
            panic!("no conversion path from {from:?} to {to:?}");
        })
    }
}

impl PixelOp for RowConverterOp {
    fn apply(&mut self, input: &[u8], output: &mut [u8], width: u32, height: u32) {
        self.apply_at(0, input, output, width, height);
    }

    fn apply_at(
        &mut self,
        y_offset: u32,
        input: &[u8],
        output: &mut [u8],
        width: u32,
        height: u32,
    ) {
        let src_stride = aligned_stride(&self.from, width);
        let dst_stride = aligned_stride(&self.to, width);
        for r in 0..height {
            let src_start = r as usize * src_stride;
            let dst_start = r as usize * dst_stride;
            self.plan
                .convert_row_at(
                    y_offset.saturating_add(r),
                    &input[src_start..src_start + src_stride],
                    &mut output[dst_start..dst_start + dst_stride],
                    width,
                )
                .expect("RowPlan::convert_row_at failed");
        }
    }

    fn input_format(&self) -> PixelFormat {
        self.from.clone()
    }
    fn output_format(&self) -> PixelFormat {
        self.to.clone()
    }
    fn as_row_plan(&self) -> Option<&zenpixels_convert::RowPlan> {
        Some(&self.plan)
    }
}

// =========================================================================
// Alpha operations
// =========================================================================

/// Blending domain for [`MatteFlattenOp`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum MatteBlend {
    /// Physically accurate linear-light compositing via `zenpixels-convert`
    /// (`AlphaPolicy::CompositeOnto`). Default.
    #[default]
    Linear,
    /// Legacy sRGB-encoded integer blend (`(src * a + matte * (255 - a) + 127) / 255`),
    /// matching browser CSS/canvas gamma-space compositing.
    Srgb,
}

enum MatteImpl {
    Plan(alloc::boxed::Box<zenpixels_convert::RowPlan>),
    SrgbU8([u8; 3]),
}

/// Composite an alpha-bearing format onto a solid matte color, dropping alpha.
///
/// Defaults to physically accurate linear-light compositing ([`MatteBlend::Linear`])
/// via `zenpixels-convert` SIMD [`RowPlan`](zenpixels_convert::RowPlan) across
/// `U8`, `U16`, and `F32` and arbitrary RGB primaries. Pass [`MatteBlend::Srgb`]
/// via [`with_blend`](Self::with_blend) or [`for_format`](Self::for_format) for
/// legacy sRGB-encoded blending.
pub struct MatteFlattenOp {
    matte: [u8; 3],
    blend: MatteBlend,
    from: PixelFormat,
    to: PixelFormat,
    inner: MatteImpl,
}

fn build_linear_matte_plan(
    from: &PixelFormat,
    to: &PixelFormat,
    matte: [u8; 3],
) -> Option<zenpixels_convert::RowPlan> {
    let color = zenpixels::Color::linear(
        [
            linear_srgb::default::srgb_u8_to_linear(matte[0]),
            linear_srgb::default::srgb_u8_to_linear(matte[1]),
            linear_srgb::default::srgb_u8_to_linear(matte[2]),
        ],
        zenpixels::Primaries::Bt709,
    );
    #[allow(unused_mut)]
    let mut policy = zenpixels_convert::ConvertPolicy::permissive()
        .with_diffuse_white(zenpixels::DiffuseWhite::BT2408)
        .with_alpha(zenpixels_convert::AlphaPolicy::CompositeOnto(color))
        .with_accelerators(crate::format::DEFAULT_ACCELERATORS);
    #[cfg(feature = "std")]
    {
        policy = policy.with_cms(alloc::sync::Arc::new(zenpixels_convert::Lcms));
    }
    zenpixels_convert::RowPlan::build(from, to, &policy, None).ok()
}

/// Choose the opaque RGB destination format matching `from`'s sample depth and color space.
fn opaque_rgb_target_for(from: &PixelFormat) -> Option<PixelFormat> {
    let sample = from.layout().sample();
    let dst_color = from.color().clone().with_alpha(zenpixels::AlphaMode::None);
    PixelFormat::new(
        zenpixels::SampleLayout::new(sample, zenpixels::ChannelOrder::Rgb),
        dst_color,
    )
    .ok()
}

impl MatteFlattenOp {
    /// Composite `RGBA8_SRGB` onto an sRGB matte color in linear light (`MatteBlend::Linear`),
    /// producing `RGB8_SRGB`.
    pub fn new(r: u8, g: u8, b: u8) -> Self {
        let matte = [r, g, b];
        let from = format::RGBA8_SRGB;
        let to = format::RGB8_SRGB;
        let plan = build_linear_matte_plan(&from, &to, matte)
            .expect("RGBA8_SRGB -> RGB8_SRGB linear matte plan must succeed");
        Self {
            matte,
            blend: MatteBlend::Linear,
            from,
            to,
            inner: MatteImpl::Plan(alloc::boxed::Box::new(plan)),
        }
    }

    /// Select the blending domain (`MatteBlend::Linear` or `MatteBlend::Srgb`).
    pub fn with_blend(self, blend: MatteBlend) -> Self {
        if blend == self.blend {
            return self;
        }
        Self::for_format(self.from, self.matte, blend).unwrap_or(Self {
            matte: self.matte,
            blend: MatteBlend::Srgb,
            from: format::RGBA8_SRGB,
            to: format::RGB8_SRGB,
            inner: MatteImpl::SrgbU8(self.matte),
        })
    }

    /// Build a matte-flatten op preserving `from`'s native bit depth (`U8`/`U16`/`F32`)
    /// and color space (including Display-P3, BT.2020, and ICC) when possible.
    pub fn for_format(from: PixelFormat, matte: [u8; 3], blend: MatteBlend) -> Option<Self> {
        match blend {
            MatteBlend::Srgb => {
                if from == format::RGBA8_SRGB {
                    Some(Self {
                        matte,
                        blend,
                        from,
                        to: format::RGB8_SRGB,
                        inner: MatteImpl::SrgbU8(matte),
                    })
                } else {
                    None
                }
            }
            MatteBlend::Linear => {
                let to = opaque_rgb_target_for(&from).unwrap_or(format::RGB8_SRGB);
                if let Some(plan) = build_linear_matte_plan(&from, &to, matte) {
                    return Some(Self {
                        matte,
                        blend,
                        from,
                        to,
                        inner: MatteImpl::Plan(alloc::boxed::Box::new(plan)),
                    });
                }
                let fallback_to = format::RGB8_SRGB;
                let plan = build_linear_matte_plan(&from, &fallback_to, matte)?;
                Some(Self {
                    matte,
                    blend,
                    from,
                    to: fallback_to,
                    inner: MatteImpl::Plan(alloc::boxed::Box::new(plan)),
                })
            }
        }
    }
}

impl PixelOp for MatteFlattenOp {
    fn apply(&mut self, input: &[u8], output: &mut [u8], width: u32, height: u32) {
        self.apply_at(0, input, output, width, height);
    }

    fn apply_at(
        &mut self,
        y_offset: u32,
        input: &[u8],
        output: &mut [u8],
        width: u32,
        height: u32,
    ) {
        match &self.inner {
            MatteImpl::Plan(plan) => {
                let src_stride = aligned_stride(&self.from, width);
                let dst_stride = aligned_stride(&self.to, width);
                for r in 0..height {
                    let src_start = r as usize * src_stride;
                    let dst_start = r as usize * dst_stride;
                    plan.convert_row_at(
                        y_offset.saturating_add(r),
                        &input[src_start..src_start + src_stride],
                        &mut output[dst_start..dst_start + dst_stride],
                        width,
                    )
                    .expect("MatteFlattenOp RowPlan::convert_row_at failed");
                }
            }
            MatteImpl::SrgbU8(matte) => {
                let inputs = input.as_chunks::<4>().0.iter();
                let outputs = output.as_chunks_mut::<3>().0.iter_mut();
                for (p, o) in inputs.zip(outputs) {
                    let a = p[3] as u32;
                    let inv = 255 - a;
                    for c in 0..3 {
                        o[c] = ((p[c] as u32 * a + matte[c] as u32 * inv + 127) / 255) as u8;
                    }
                }
            }
        }
    }

    fn input_format(&self) -> PixelFormat {
        self.from.clone()
    }
    fn output_format(&self) -> PixelFormat {
        self.to.clone()
    }
}

// =========================================================================
// ScaleAlphaOp
// =========================================================================

/// Scale all channels (including alpha) by a factor in premultiplied linear space.
///
/// Used for opacity control on overlay/watermark sources.
///
/// Format: `RGBAF32_LINEAR_PREMUL` (in-place).
pub struct ScaleAlphaOp {
    opacity: f32,
}

impl ScaleAlphaOp {
    pub fn new(opacity: f32) -> Self {
        Self {
            opacity: opacity.clamp(0.0, 1.0),
        }
    }
}

impl PixelOp for ScaleAlphaOp {
    fn apply(&mut self, input: &[u8], output: &mut [u8], _width: u32, _height: u32) {
        // Bound by slice lengths (audit M7) — width*height*4 wraps on
        // 32-bit for large dims, and bytemuck::cast_slice already returns
        // a slice whose length matches the byte buffer.
        let in_f32: &[f32] = bytemuck::cast_slice(input);
        let out_f32: &mut [f32] = bytemuck::cast_slice_mut(output);
        let len = in_f32.len().min(out_f32.len());
        for i in 0..len {
            out_f32[i] = in_f32[i] * self.opacity;
        }
    }

    fn input_format(&self) -> PixelFormat {
        format::RGBAF32_LINEAR_PREMUL
    }
    fn output_format(&self) -> PixelFormat {
        format::RGBAF32_LINEAR_PREMUL
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::{RGB8_SRGB, RGBA8_SRGB, RGBAF32_LINEAR_PREMUL};

    // ── RowConverterOp::new ─────────────────────────────────────────────

    #[test]
    fn row_converter_rgba8_to_rgb8_returns_some() {
        let op = RowConverterOp::new(RGBA8_SRGB, RGB8_SRGB);
        assert!(op.is_some(), "RGBA8 → RGB8 conversion should be supported");
        let op = op.unwrap();
        assert_eq!(op.input_format(), RGBA8_SRGB);
        assert_eq!(op.output_format(), RGB8_SRGB);
    }

    #[test]
    fn row_converter_same_format_returns_identity() {
        // Same-to-same produces an identity RowConverter (ConvertStep::Identity),
        // so RowConverterOp::new returns Some — not None.
        let op = RowConverterOp::new(RGBA8_SRGB, RGBA8_SRGB);
        assert!(op.is_some(), "same-format conversion yields identity op");
        let op = op.unwrap();
        assert_eq!(op.input_format(), RGBA8_SRGB);
        assert_eq!(op.output_format(), RGBA8_SRGB);
    }

    // ── RowConverterOp::must ────────────────────────────────────────────

    #[test]
    fn row_converter_must_does_not_panic_for_valid_conversion() {
        let op = RowConverterOp::must(RGBA8_SRGB, RGB8_SRGB);
        assert_eq!(op.input_format(), RGBA8_SRGB);
        assert_eq!(op.output_format(), RGB8_SRGB);
    }

    // ── RowConverterOp::as_row_plan ─────────────────────────────────────

    #[test]
    fn row_converter_as_row_plan_returns_some() {
        let op = RowConverterOp::must(RGBA8_SRGB, RGB8_SRGB);
        assert!(op.as_row_plan().is_some());
    }

    // ── RowConverterOp::apply ───────────────────────────────────────────

    #[test]
    fn row_converter_apply_rgba8_to_rgb8_one_pixel() {
        let mut op = RowConverterOp::must(RGBA8_SRGB, RGB8_SRGB);

        // 1 pixel RGBA8: R=10, G=20, B=30, A=255
        let input: [u8; 4] = [10, 20, 30, 255];
        let mut output: [u8; 3] = [0; 3];

        op.apply(&input, &mut output, 1, 1);

        assert_eq!(
            output,
            [10, 20, 30],
            "RGB channels should be copied, alpha dropped"
        );
    }

    // ── ScaleAlphaOp::new — clamping ────────────────────────────────────

    #[test]
    fn scale_alpha_clamps_opacity() {
        let op_low = ScaleAlphaOp::new(-0.5);
        assert_eq!(op_low.opacity, 0.0);

        let op_high = ScaleAlphaOp::new(1.5);
        assert_eq!(op_high.opacity, 1.0);

        let op_mid = ScaleAlphaOp::new(0.75);
        assert!((op_mid.opacity - 0.75).abs() < f32::EPSILON);
    }

    // ── ScaleAlphaOp format ─────────────────────────────────────────────

    #[test]
    fn scale_alpha_format_is_premul() {
        let op = ScaleAlphaOp::new(0.5);
        assert_eq!(op.input_format(), RGBAF32_LINEAR_PREMUL);
        assert_eq!(op.output_format(), RGBAF32_LINEAR_PREMUL);
    }

    // ── ScaleAlphaOp::apply ─────────────────────────────────────────────

    #[test]
    fn scale_alpha_apply_one_pixel() {
        let mut op = ScaleAlphaOp::new(0.5);

        // 1 pixel RGBAF32_LINEAR_PREMUL: R=0.8, G=0.4, B=0.2, A=1.0
        let pixel: [f32; 4] = [0.8, 0.4, 0.2, 1.0];
        let input: &[u8] = bytemuck::cast_slice(&pixel);
        let mut output_f32: [f32; 4] = [0.0; 4];
        let output: &mut [u8] = bytemuck::cast_slice_mut(&mut output_f32);

        op.apply(input, output, 1, 1);

        let result: &[f32] = bytemuck::cast_slice(output);
        let expected: [f32; 4] = [0.4, 0.2, 0.1, 0.5];
        for (i, (&got, &exp)) in result.iter().zip(expected.iter()).enumerate() {
            assert!(
                (got - exp).abs() < f32::EPSILON,
                "channel {i}: expected {exp}, got {got}"
            );
        }
    }
}
