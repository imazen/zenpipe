//! Streaming filter source wrapping [`zenfilters::Pipeline`].
//!
//! Applies a zenfilters pipeline to each strip pulled from upstream.
//! Only supports per-pixel filter pipelines (no neighborhood filters).
//! For pipelines containing neighborhood filters, use
//! [`MaterializedSource`](super::MaterializedSource) to materialize first.

use alloc::boxed::Box;
use alloc::vec::Vec;

use crate::Source;
#[allow(unused_imports)]
use whereat::at;

use crate::error::PipeError;
use crate::format::{self, PixelFormat};
use crate::strip::Strip;

/// Applies a [`zenfilters::Pipeline`] strip-by-strip.
///
/// Input and output format is [`Rgbaf32Linear`](format::RGBAF32_LINEAR)
/// (interleaved RGBA f32, straight alpha, linear light). The graph compiler
/// inserts format conversions automatically.
///
/// # Panics
///
/// Construction panics if the pipeline contains neighborhood filters
/// (use materialized path instead).
pub struct FilterSource {
    upstream: Box<dyn Source>,
    pipeline: zenfilters::Pipeline,
    ctx: zenfilters::FilterContext,
    /// Output buffer for pipeline.apply().
    dst_buf: Vec<f32>,
    format: PixelFormat,
    width: u32,
    height: u32,
}

impl FilterSource {
    /// Wrap an upstream source with a per-pixel filter pipeline.
    ///
    /// Upstream must produce linear `RGBAF32` (any supported RGB primaries).
    /// The pipeline's scatter/gather primaries are updated to match upstream
    /// and the output strips retain the upstream's exact [`PixelFormat`].
    pub fn new(
        upstream: Box<dyn Source>,
        mut pipeline: zenfilters::Pipeline,
    ) -> crate::PipeResult<Self> {
        let fmt = upstream.format();
        if fmt.layout() != format::RGBAF32_LINEAR.layout()
            || format::format_transfer(&fmt) != format::Transfer::Linear
        {
            return Err(at!(PipeError::FormatMismatch {
                expected: Box::new(format::RGBAF32_LINEAR),
                got: Box::new(fmt),
            }));
        }
        let primaries = match format::effective_primaries(&fmt) {
            format::Primaries::Unknown => format::Primaries::Bt709,
            p => p,
        };
        pipeline
            .set_primaries(primaries)
            .map_err(|e| at!(PipeError::Op(e.to_string())))?;
        assert!(
            !pipeline.has_neighborhood_filter(),
            "FilterSource only supports per-pixel pipelines; \
             use MaterializedSource for neighborhood filters"
        );
        let w = upstream.width();
        let h = upstream.height();
        Ok(Self {
            upstream,
            pipeline,
            ctx: zenfilters::FilterContext::new(),
            dst_buf: Vec::new(),
            format: fmt,
            width: w,
            height: h,
        })
    }
}

impl Source for FilterSource {
    fn next(&mut self) -> crate::PipeResult<Option<Strip<'_>>> {
        use crate::strip::BufferResultExt as _;
        let strip = self.upstream.next()?;
        let Some(strip) = strip else {
            return Ok(None);
        };

        let w = strip.width();
        let h = strip.height();
        let pixels = w as usize * h as usize;

        // Apply filter pipeline directly from upstream strip data (zero-copy when tight).
        let in_bytes = strip.to_contiguous_bytes().pipe_err()?;
        let in_f32: &[f32] = bytemuck::cast_slice(&in_bytes);
        let needed_f32 = pixels.checked_mul(4).ok_or_else(|| {
            at!(PipeError::LimitExceeded(alloc::format!(
                "FilterSource f32 buffer overflow: {w}x{h}"
            )))
        })?;
        crate::format::try_resize_zeroed(&mut self.dst_buf, needed_f32, "FilterSource")?;
        self.pipeline
            .apply(in_f32, &mut self.dst_buf, w, h, 4, &mut self.ctx)
            .map_err(|e| at!(PipeError::Op(e.to_string())))?;

        let stride = crate::format::aligned_stride(&self.format, w);
        let data: &[u8] = bytemuck::cast_slice(&self.dst_buf);

        Ok(Some(
            Strip::new(data, w, h, stride, &self.format).pipe_err()?,
        ))
    }

    fn width(&self) -> u32 {
        self.width
    }
    fn height(&self) -> u32 {
        self.height
    }
    fn format(&self) -> PixelFormat {
        self.format.clone()
    }
    fn color_origin(&self) -> Option<zenpixels::ColorOrigin> {
        self.upstream.color_origin()
    }
}
