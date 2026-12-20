//! Pixel format descriptor — re-exported from [`zenpixels`].
//!
//! [`PixelFormat`] carries the sample layout (sample type, channel order,
//! bit packing) and color space (primaries, transfer, range, diffuse white,
//! alpha mode, or embedded ICC profile).

pub use zenpixels::{
    AlphaMode, ChannelOrder, ColorOrigin, ColorSpace, HlgMode, PixelFormat, Primaries, RowAlign,
    SampleLayout, SampleType, SignalRange, Transfer,
};

// =========================================================================
// Well-known format constants
// =========================================================================

/// 4 bytes/pixel, sRGB transfer, straight alpha. Standard decode/encode format.
pub const RGBA8_SRGB: PixelFormat = PixelFormat::RGBA8_SRGB;

/// 16 bytes/pixel (4×f32), linear light, premultiplied alpha.
/// Working format for resize and compositing.
pub const RGBAF32_LINEAR_PREMUL: PixelFormat = PixelFormat::new_const(
    SampleLayout::RGBAF32,
    ColorSpace::rgb(
        Primaries::Bt709,
        Transfer::Linear,
        SignalRange::Full,
        AlphaMode::Premultiplied,
        None,
    ),
);

/// 16 bytes/pixel (4×f32), linear light, straight alpha.
pub const RGBAF32_LINEAR: PixelFormat = PixelFormat::RGBAF32_LINEAR;

/// 3 bytes/pixel, sRGB transfer, no alpha. Standard JPEG format.
pub const RGB8_SRGB: PixelFormat = PixelFormat::RGB8_SRGB;

/// 4 bytes/pixel, linear transfer, straight alpha. Working format for
/// sources whose bytes must be resampled in their own encoded domain —
/// gain-map sidecars (zenpipe#41) and genuinely linear-light u8 data.
/// zenresize maps the Linear transfer to raw u8↔f32 (no gamma round-trip).
pub const RGBA8_LINEAR: PixelFormat = PixelFormat::new_const(
    SampleLayout::RGBA8,
    ColorSpace::rgb(
        Primaries::Bt709,
        Transfer::Linear,
        SignalRange::Full,
        AlphaMode::Straight,
        None,
    ),
);

/// 16 bytes/pixel (4×f32), sRGB transfer, straight alpha.
/// Identity mode — no gamma conversion, just normalized to 0..1.
pub const RGBAF32_SRGB: PixelFormat = PixelFormat::new_const(
    SampleLayout::RGBAF32,
    ColorSpace::rgb(
        Primaries::Bt709,
        Transfer::Srgb,
        SignalRange::Full,
        AlphaMode::Straight,
        None,
    ),
);

/// Default SIMD accelerator table attached to `zenpixels_convert::ConvertPolicy`
/// instances built by `zenpipe`.
pub const DEFAULT_ACCELERATORS: zenpixels_convert::accelerators::Accelerators =
    zenpixels_convert::accelerators::Accelerators::ALL;

/// Enable all `zenpixels-convert` SIMD accelerators in the process-wide registry.
///
/// Safe to call repeatedly (e.g. from CLI or binding entrypoints).
pub fn enable_simd_accelerators() {
    zenpixels_convert::accelerators::enable_all();
}

/// Tight byte stride for `width` pixels of `format`, saturating on overflow.
#[inline]
pub(crate) const fn aligned_stride(format: &PixelFormat, width: u32) -> usize {
    (width as usize).saturating_mul(format.layout().bytes_per_pixel())
}

/// Whether `format` carries an active alpha channel (`Straight` or
/// `Premultiplied` — false for `None`, `Opaque`, and padding `Undefined`).
#[inline]
pub(crate) const fn format_has_alpha(format: &PixelFormat) -> bool {
    matches!(
        format.color().alpha(),
        AlphaMode::Straight | AlphaMode::Premultiplied
    )
}

/// Transfer function carried by `format`'s color space, if parametric.
///
/// Only genuinely linear spaces (`Xyz`, or explicit `Transfer::Linear`) report
/// `Transfer::Linear`. `Cmyk`, `Untagged`, and `Icc` return `Transfer::Unknown`
/// here — use [`effective_transfer`] when ICC identification should be consulted.
#[inline]
pub(crate) const fn format_transfer(format: &PixelFormat) -> Transfer {
    match *format.color() {
        ColorSpace::Rgb { transfer, .. }
        | ColorSpace::RgbCustom { transfer, .. }
        | ColorSpace::Gray { transfer, .. } => transfer,
        ColorSpace::Xyz { .. } => Transfer::Linear,
        _ => Transfer::Unknown,
    }
}

/// Transfer function of `format`, consulting [`zenpixels::icc::IccIdentification`]
/// when `format` carries an ICC profile.
#[allow(dead_code)]
#[inline]
pub(crate) fn effective_transfer(format: &PixelFormat) -> Transfer {
    match format.color() {
        ColorSpace::Icc { profile, .. } => {
            if zenpixels::icc::IccIdentification::is_common_srgb(profile) {
                return Transfer::Srgb;
            }
            zenpixels::icc::IccIdentification::from_icc(profile)
                .map(|id| id.transfer())
                .unwrap_or(Transfer::Unknown)
        }
        _ => format_transfer(format),
    }
}

/// Primaries of `format`, consulting [`zenpixels::icc::IccIdentification`]
/// when `format` carries an ICC profile.
#[allow(dead_code)]
#[inline]
pub(crate) fn effective_primaries(format: &PixelFormat) -> Primaries {
    match format.color() {
        ColorSpace::Rgb { primaries, .. } => *primaries,
        ColorSpace::Icc { profile, .. } => {
            if zenpixels::icc::IccIdentification::is_common_srgb(profile) {
                return Primaries::Bt709;
            }
            zenpixels::icc::IccIdentification::from_icc(profile)
                .map(|id| id.primaries())
                .unwrap_or(Primaries::Unknown)
        }
        _ => Primaries::Unknown,
    }
}

/// Whether `format` uses linear light.
#[allow(dead_code)]
#[inline]
pub(crate) const fn format_is_linear(format: &PixelFormat) -> bool {
    matches!(format_transfer(format), Transfer::Linear)
}

/// Fallibly allocate a zeroed `Vec<u8>` of length `len`, returning
/// `PipeError::LimitExceeded` on allocation failure instead of aborting.
#[inline]
pub(crate) fn try_alloc_bytes(len: usize, label: &str) -> crate::PipeResult<alloc::vec::Vec<u8>> {
    bytemuck::allocation::try_zeroed_vec(len).map_err(|_| {
        whereat::at!(crate::error::PipeError::LimitExceeded(alloc::format!(
            "{label}: failed to allocate {len} bytes"
        )))
    })
}

/// Fallibly allocate a zeroed `Vec<f32>` of length `len`, returning
/// `PipeError::LimitExceeded` on allocation failure instead of aborting.
#[allow(dead_code)]
#[inline]
pub(crate) fn try_alloc_f32(len: usize, label: &str) -> crate::PipeResult<alloc::vec::Vec<f32>> {
    bytemuck::allocation::try_zeroed_vec(len).map_err(|_| {
        whereat::at!(crate::error::PipeError::LimitExceeded(alloc::format!(
            "{label}: failed to allocate {len} f32 elements"
        )))
    })
}

/// Fallibly grow `buf` to at least `len` zeroed elements without aborting on OOM.
#[inline]
pub(crate) fn try_resize_zeroed<T: Copy + Default>(
    buf: &mut alloc::vec::Vec<T>,
    len: usize,
    label: &str,
) -> crate::PipeResult<()> {
    if buf.len() < len {
        buf.try_reserve(len - buf.len()).map_err(|_| {
            whereat::at!(crate::error::PipeError::LimitExceeded(alloc::format!(
                "{label}: failed to reserve {len} elements"
            )))
        })?;
        buf.resize(len, T::default());
    } else {
        buf.truncate(len);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_has_alpha_excludes_opaque_alpha_channel() {
        assert!(!format_has_alpha(&RGB8_SRGB));
        assert!(format_has_alpha(&RGBA8_SRGB));
        assert!(format_has_alpha(
            &RGBA8_SRGB.with_alpha(AlphaMode::Premultiplied).unwrap()
        ));
        assert!(!format_has_alpha(
            &RGBA8_SRGB.with_alpha(AlphaMode::Opaque).unwrap()
        ));
    }
}
