//! Streaming ICC profile transform source.
//!
//! Applies an ICC-to-ICC color conversion row-by-row using any
//! [`CmsBackend`] backend (default: lcms via `std` feature).
//!
//! # Usage
//!
//! ```ignore
//! use zenpipe::sources::IccTransformSource;
//! use zenpixels_convert::Lcms;
//! use zenpixels_convert::cms::CmsBackend;
//!
//! let source = IccTransformSource::new(upstream, &src_icc, &dst_icc, &Lcms)?;
//! ```

use alloc::boxed::Box;
use alloc::string::ToString as _;
use alloc::sync::Arc;
use alloc::vec::Vec;

use zenpixels_convert::cms::{CmsBackend, CmsTransform};

use crate::Source;
#[allow(unused_imports)]
use whereat::at;

use crate::error::PipeError;
use crate::format::PixelFormat;
use crate::strip::Strip;

/// Streaming ICC profile transform.
///
/// Applies an ICC-to-ICC color conversion row-by-row using a pre-built
/// [`CmsTransform`]. Pulls strips from upstream, transforms each row,
/// and yields the result.
///
/// The transform is created at construction time — no per-strip overhead
/// beyond the row-level conversion. Works with any [`CmsBackend`]
/// backend (lcms, moxcms, etc.).
///
/// # Format constraints
///
/// The upstream pixel format must be compatible with the ICC transform.
/// The output pixel format is the same as the input — ICC transforms
/// change color values, not pixel layout.
pub struct IccTransformSource {
    upstream: Box<dyn Source>,
    transform: Arc<dyn CmsTransform>,
    /// ICC profile bytes for the output color space (for downstream consumers).
    dst_icc: Arc<[u8]>,
    /// Output buffer for transformed rows.
    buf: Vec<u8>,
    /// Pixel format (same as upstream — ICC doesn't change layout).
    format: PixelFormat,
}

/// Compute the output [`PixelFormat`] after converting pixels into `dst_icc`.
///
/// Recognized standard matrix/TRC profiles (such as sRGB, Display-P3, BT.2020)
/// become parametric `ColorSpace::Rgb` so downstream SIMD/resize/filter stages
/// see the true destination primaries and transfer; unrecognized profiles carry
/// `dst_icc` as `ColorSpace::Icc` rather than retaining the stale source profile.
fn dst_format_for_icc(base: &PixelFormat, dst_icc: &Arc<[u8]>) -> PixelFormat {
    let layout = base.layout();
    let alpha = base.color().alpha();
    if zenpixels::icc::IccIdentification::is_common_srgb(dst_icc) {
        let color = zenpixels::ColorSpace::rgb(
            zenpixels::Primaries::Bt709,
            zenpixels::Transfer::Srgb,
            zenpixels::SignalRange::Full,
            alpha,
            None,
        );
        if let Ok(fmt) = PixelFormat::new(layout, color) {
            return fmt;
        }
    }
    if let Some(id) = zenpixels::icc::IccIdentification::from_icc(dst_icc)
        && id.valid_use() == zenpixels::icc::IdentificationUse::MatrixTrcSubstitution
        && id.primaries() != zenpixels::Primaries::Unknown
        && id.transfer() != zenpixels::Transfer::Unknown
    {
        let color = zenpixels::ColorSpace::rgb(
            id.primaries(),
            id.transfer(),
            zenpixels::SignalRange::Full,
            alpha,
            base.color().diffuse_white(),
        );
        if let Ok(fmt) = PixelFormat::new(layout, color) {
            return fmt;
        }
    }
    base.with_icc(Arc::clone(dst_icc), zenpixels::RenderingIntent::Perceptual)
        .unwrap_or_else(|_| base.clone())
}

impl IccTransformSource {
    /// Create a streaming ICC transform using any CMS backend.
    ///
    /// Parses both ICC profiles and builds a format-aware transform via the
    /// provided CMS. The transform runs at the native bit depth (u8, u16, or
    /// f32) of the upstream pixel format.
    ///
    /// # Errors
    ///
    /// Returns `PipeError::Op` if the ICC profiles can't be parsed or the
    /// CMS can't create a transform between them.
    pub fn new<C: CmsBackend>(
        upstream: Box<dyn Source>,
        src_icc: &[u8],
        dst_icc: &[u8],
        cms: &C,
    ) -> crate::PipeResult<Self> {
        let upstream_fmt = upstream.format();
        let src_icc_arc: Arc<[u8]> = Arc::from(src_icc);
        let dst_icc_arc: Arc<[u8]> = Arc::from(dst_icc);
        let src_fmt = upstream_fmt
            .with_icc(src_icc_arc, zenpixels::RenderingIntent::Perceptual)
            .map_err(|error| at!(PipeError::Op(error.to_string())))?;
        let dst_fmt = upstream_fmt
            .with_icc(
                Arc::clone(&dst_icc_arc),
                zenpixels::RenderingIntent::Perceptual,
            )
            .map_err(|error| at!(PipeError::Op(error.to_string())))?;

        let transform = cms
            .build_transform(&src_fmt, &dst_fmt, None)
            .map_err(|e| at!(PipeError::Op(alloc::format!("ICC transform failed: {e:?}"))))?;
        let out_format = dst_format_for_icc(&upstream_fmt, &dst_icc_arc);

        Ok(Self {
            upstream,
            transform,
            dst_icc: dst_icc_arc,
            buf: Vec::new(),
            format: out_format,
        })
    }

    /// Create from a pre-built [`CmsTransform`].
    ///
    /// Use this when you've already created the transform (e.g., from a
    /// cached CMS instance) and want to avoid re-parsing ICC profiles.
    pub fn from_transform(
        upstream: Box<dyn Source>,
        transform: Arc<dyn CmsTransform>,
        dst_icc: Arc<[u8]>,
    ) -> Self {
        let out_format = dst_format_for_icc(&upstream.format(), &dst_icc);
        Self {
            upstream,
            transform,
            dst_icc,
            buf: Vec::new(),
            format: out_format,
        }
    }

    /// The destination ICC profile bytes.
    pub fn dst_icc(&self) -> &Arc<[u8]> {
        &self.dst_icc
    }
}

impl Source for IccTransformSource {
    fn next(&mut self) -> crate::PipeResult<Option<Strip<'_>>> {
        use crate::strip::BufferResultExt as _;
        let strip = self.upstream.next()?;
        let Some(strip) = strip else {
            return Ok(None);
        };

        let width = strip.width();
        let height = strip.height();
        let dst_stride = crate::format::aligned_stride(&self.format, width);
        let total_bytes = crate::limits::checked_stride_buffer(dst_stride, height)?;

        crate::format::try_resize_zeroed(&mut self.buf, total_bytes, "IccTransformSource")?;

        for r in 0..height {
            let src_row = strip.row(r);
            let row_bytes = dst_stride.min(src_row.len());
            let dst_start = (r as usize).checked_mul(dst_stride).ok_or_else(|| {
                at!(PipeError::LimitExceeded(alloc::format!(
                    "icc dst offset overflow: r={r} dst_stride={dst_stride}"
                )))
            })?;
            self.transform
                .transform_row(
                    &src_row[..row_bytes],
                    &mut self.buf[dst_start..dst_start + row_bytes],
                    width,
                )
                .map_err(|e| {
                    at!(PipeError::Op(alloc::format!(
                        "ICC row transform failed: {e:?}"
                    )))
                })?;
        }

        Ok(Some(
            Strip::new(&self.buf, width, height, dst_stride, &self.format).pipe_err()?,
        ))
    }

    fn width(&self) -> u32 {
        self.upstream.width()
    }

    fn height(&self) -> u32 {
        self.upstream.height()
    }

    fn format(&self) -> PixelFormat {
        self.format.clone()
    }
}
