use alloc::boxed::Box;

use crate::Source;
#[allow(unused_imports)]
use whereat::at;

use crate::format::PixelFormat;
use crate::limits::Limits;
use crate::strip::Strip;

/// Fully materializes an upstream source, then replays it as strips.
///
/// Used as a barrier for operations that can't stream (transpose,
/// rotate90, full-image blur). Pulls all rows from upstream into
/// a contiguous buffer, optionally transforms the buffer, then
/// yields strips from the result.
///
/// This is the one place where full materialization happens.
/// Everything upstream and downstream of a `MaterializedSource`
/// still streams.
pub struct MaterializedSource {
    data: alloc::vec::Vec<u8>,
    width: u32,
    height: u32,
    format: PixelFormat,
    strip_height: u32,
    y: u32,
}

impl MaterializedSource {
    /// Drain all strips from `upstream` into memory, checking resource limits.
    pub fn from_source_checked(
        upstream: Box<dyn Source>,
        limits: &Limits,
    ) -> crate::PipeResult<Self> {
        limits.check(upstream.width(), upstream.height(), upstream.format())?;
        Self::from_source(upstream)
    }

    /// Drain all strips from `upstream` into memory.
    pub fn from_source(upstream: Box<dyn Source>) -> crate::PipeResult<Self> {
        Self::from_source_with_pulse(upstream, None)
    }

    /// Drain upstream with optional cooperative control.
    ///
    /// Checks before allocating the raster, before each pull, and before copying
    /// returned rows. `None` adds no per-call control; upstream retained control
    /// remains active. No progress phases are planned by this barrier.
    /// Returns `PipeError::Stopped` on cancellation/timeout and `LimitExceeded` on
    /// dimension arithmetic overflow.
    pub fn from_source_with_pulse(
        mut upstream: Box<dyn Source>,
        pulse: Option<&dyn zencodec::Pulse>,
    ) -> crate::PipeResult<Self> {
        let control = pulse.unwrap_or(&zencodec::NoPulse);
        control
            .check()
            .map_err(|r| at!(crate::error::PipeError::Stopped(r)))?;
        let width = upstream.width();
        let height = upstream.height();
        let format = upstream.format();
        let row_bytes = crate::format::aligned_stride(&format, width);
        let total = crate::limits::checked_stride_buffer(row_bytes, height)?;
        let mut data = crate::format::try_alloc_bytes(total, "MaterializedSource")?;
        let mut y = 0u32;

        loop {
            control
                .check()
                .map_err(|r| at!(crate::error::PipeError::Stopped(r)))?;
            let strip = upstream.next()?;
            control
                .check()
                .map_err(|r| at!(crate::error::PipeError::Stopped(r)))?;
            let Some(strip) = strip else { break };
            for r in 0..strip.height() {
                let dst_start = (y as usize)
                    .checked_add(r as usize)
                    .and_then(|v| v.checked_mul(row_bytes))
                    .ok_or_else(|| {
                        at!(crate::error::PipeError::LimitExceeded(alloc::format!(
                            "Materialize dst offset overflow: y={y} r={r} row_bytes={row_bytes}"
                        )))
                    })?;
                let src_row = strip.row(r);
                let dst_end = dst_start.checked_add(row_bytes).ok_or_else(|| {
                    at!(crate::error::PipeError::LimitExceeded(alloc::format!(
                        "Materialize dst end overflow: dst_start={dst_start} row_bytes={row_bytes}"
                    )))
                })?;
                if dst_end > data.len() {
                    return Err(at!(crate::error::PipeError::DimensionMismatch(
                        alloc::format!(
                            "Materialize upstream over-produced rows: dst_end={dst_end} buf={}",
                            data.len()
                        )
                    )));
                }
                data[dst_start..dst_end].copy_from_slice(&src_row[..row_bytes]);
            }
            y = y.saturating_add(strip.height());
        }

        Ok(Self {
            data,
            width,
            height,
            format,
            strip_height: 16.min(height),
            y: 0,
        })
    }

    /// Drain upstream, then apply a transformation to the full buffer.
    ///
    /// The transform receives `(data, width, height, format)` and may
    /// modify the data in-place or change dimensions (e.g., transpose).
    pub fn from_source_with_transform(
        upstream: Box<dyn Source>,
        transform: impl FnOnce(&mut alloc::vec::Vec<u8>, &mut u32, &mut u32, &mut PixelFormat),
    ) -> crate::PipeResult<Self> {
        let mut mat = Self::from_source(upstream)?;
        transform(
            &mut mat.data,
            &mut mat.width,
            &mut mat.height,
            &mut mat.format,
        );
        Ok(mat)
    }

    /// Create from pre-existing data.
    pub fn from_data(
        data: alloc::vec::Vec<u8>,
        width: u32,
        height: u32,
        format: PixelFormat,
    ) -> Self {
        Self {
            data,
            width,
            height,
            format,
            strip_height: 16.min(height),
            y: 0,
        }
    }

    /// Create from an owned [`zenpixels::PixelBuf`], handling strided and
    /// banded buffers without copying row padding or panicking.
    ///
    /// Zero-copy when `buf` is already a tight single-slab byte buffer.
    pub fn from_pixel_buf(buf: zenpixels::PixelBuf) -> crate::PipeResult<Self> {
        let width = buf.width();
        let height = buf.height();
        let format = buf.format().clone();
        let data = buf.into_vec::<u8>().map_err(|e| {
            at!(crate::error::PipeError::Op(alloc::format!(
                "MaterializedSource::from_pixel_buf: {e}"
            )))
        })?;
        Ok(Self::from_data(data, width, height, format))
    }

    /// Set output strip height.
    pub fn with_strip_height(mut self, h: u32) -> Self {
        self.strip_height = h.min(self.height);
        self
    }

    /// Raw pixel data (row-major, `stride × height` bytes).
    pub fn data(&self) -> &[u8] {
        &self.data
    }

    /// Mutable raw pixel data (row-major, `stride × height` bytes).
    pub fn data_mut(&mut self) -> &mut [u8] {
        &mut self.data
    }

    /// Consume and return the owned pixel buffer.
    ///
    /// Used by [`CachedPixels`](crate::cache::CachedPixels) to move pixel
    /// data into an `Arc` without copying.
    pub fn into_data(self) -> alloc::vec::Vec<u8> {
        self.data
    }

    /// Stride (bytes per row, may include padding).
    pub fn stride(&self) -> usize {
        crate::format::aligned_stride(&self.format, self.width)
    }

    /// Read a single row by index.
    pub fn row(&self, y: u32) -> &[u8] {
        let stride = self.stride();
        let start = y as usize * stride;
        &self.data[start..start + stride]
    }
}

impl Clone for MaterializedSource {
    fn clone(&self) -> Self {
        Self {
            data: self.data.clone(),
            width: self.width,
            height: self.height,
            format: self.format.clone(),
            strip_height: self.strip_height,
            y: 0, // Reset cursor — clone starts from the beginning.
        }
    }
}

impl Source for MaterializedSource {
    fn next(&mut self) -> crate::PipeResult<Option<Strip<'_>>> {
        use crate::strip::BufferResultExt as _;
        if self.y >= self.height {
            return Ok(None);
        }

        let rows = self.strip_height.min(self.height - self.y);
        let stride = crate::format::aligned_stride(&self.format, self.width);
        let start = self.y as usize * stride;
        let end = start + rows as usize * stride;

        self.y += rows;

        Ok(Some(
            Strip::new(
                &self.data[start..end],
                self.width,
                rows,
                stride,
                &self.format,
            )
            .pipe_err()?,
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
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::{RGB8_SRGB, RGBA8_SRGB};
    #[cfg(not(feature = "std"))]
    use alloc::vec;
    #[cfg(not(feature = "std"))]
    use alloc::vec::Vec;

    /// Helper: collect all rows from a Source into a flat Vec.
    fn drain_all_rows(src: &mut dyn Source) -> Vec<Vec<u8>> {
        let mut rows = Vec::new();
        let bpp = src.format().layout().bytes_per_pixel();
        let w = src.width() as usize;
        while let Some(strip) = src.next().unwrap() {
            for r in 0..strip.height() {
                let row = strip.row(r);
                rows.push(row[..w * bpp].to_vec());
            }
        }
        rows
    }

    #[test]
    fn from_data_dimensions() {
        let w = 3u32;
        let h = 2u32;
        let fmt = RGBA8_SRGB;
        let stride = crate::format::aligned_stride(&fmt, w); // 12
        let data = vec![0u8; stride * h as usize];
        let src = MaterializedSource::from_data(data, w, h, fmt.clone());

        assert_eq!(src.width(), w);
        assert_eq!(src.height(), h);
        assert_eq!(src.format(), fmt);
    }

    #[test]
    fn from_data_iterate_rows() {
        let w = 2u32;
        let h = 3u32;
        let fmt = RGBA8_SRGB;
        let stride = crate::format::aligned_stride(&fmt, w); // 8

        // Fill with distinct per-row patterns.
        let mut data = vec![0u8; stride * h as usize];
        for y in 0..h as usize {
            for x in 0..stride {
                data[y * stride + x] = (y * 10 + x) as u8;
            }
        }

        let mut src = MaterializedSource::from_data(data.clone(), w, h, fmt).with_strip_height(1); // one row per strip

        let rows = drain_all_rows(&mut src);
        assert_eq!(rows.len(), h as usize);

        for (y, row) in rows.iter().enumerate() {
            let expected: Vec<u8> = (0..stride).map(|x| (y * 10 + x) as u8).collect();
            assert_eq!(row, &expected, "row {y} mismatch");
        }
    }

    #[test]
    fn data_returns_full_buffer() {
        let w = 4u32;
        let h = 2u32;
        let fmt = RGB8_SRGB;
        let stride = crate::format::aligned_stride(&fmt, w); // 12
        let data: Vec<u8> = (0..stride * h as usize).map(|i| i as u8).collect();
        let src = MaterializedSource::from_data(data.clone(), w, h, fmt);

        assert_eq!(src.data(), &data[..]);
    }

    #[test]
    fn stride_correct() {
        let w = 5u32;
        let h = 1u32;
        let fmt = RGBA8_SRGB;
        let stride = crate::format::aligned_stride(&fmt, w);
        let src = MaterializedSource::from_data(vec![0u8; stride], w, h, fmt);

        assert_eq!(src.stride(), w as usize * 4); // RGBA8 = 4 bpp
    }

    #[test]
    fn with_strip_height_changes_strip_size() {
        let w = 2u32;
        let h = 8u32;
        let fmt = RGBA8_SRGB;
        let stride = crate::format::aligned_stride(&fmt, w);
        let data = vec![0u8; stride * h as usize];

        let mut src = MaterializedSource::from_data(data, w, h, fmt).with_strip_height(3);

        // Should get strips of 3, 3, 2 rows.
        let s1 = src.next().unwrap().unwrap();
        assert_eq!(s1.height(), 3);

        let s2 = src.next().unwrap().unwrap();
        assert_eq!(s2.height(), 3);

        let s3 = src.next().unwrap().unwrap();
        assert_eq!(s3.height(), 2);

        assert!(src.next().unwrap().is_none());
    }

    use zenpixels::{BandSizing, PixelBuf, RowAlign};

    #[test]
    fn from_pixel_buf_handles_strided_and_banded_inputs() {
        let width = 13u32;
        let height = 11u32;
        let fmt = crate::format::RGB8_SRGB;
        let row_bytes = width as usize * 3;
        let mut expected = alloc::vec::Vec::with_capacity(row_bytes * height as usize);
        for y in 0..height {
            for x in 0..width {
                expected.push((y * 17 + x * 3) as u8);
                expected.push((y * 7 + x * 11 + 5) as u8);
                expected.push((y * 23 + x * 5 + 9) as u8);
            }
        }

        // 1. Strided single-slab buffer (64-byte row alignment -> 64 > 39 row_bytes)
        let mut strided = PixelBuf::new_aligned(width, height, fmt.clone(), RowAlign::Cache64)
            .expect("aligned buf");
        assert!(strided.as_view().as_strided().unwrap().1 > row_bytes);
        {
            let mut v = strided.as_view_mut();
            for y in 0..height {
                let start = y as usize * row_bytes;
                v.row_mut(y)
                    .copy_from_slice(&expected[start..start + row_bytes]);
            }
        }
        let mut mat_strided = MaterializedSource::from_pixel_buf(strided)
            .expect("from_pixel_buf strided")
            .with_strip_height(4);
        let mut out_strided = alloc::vec::Vec::new();
        while let Some(strip) = mat_strided.next().expect("strip") {
            for r in 0..strip.height() {
                out_strided.extend_from_slice(strip.row(r));
            }
        }
        assert_eq!(out_strided, expected);

        // 2. Banded multi-slab buffer (3 rows per band -> 4 bands)
        let mut banded = PixelBuf::new_banded(width, height, fmt, BandSizing::RowsPerBand(3))
            .expect("banded buf");
        assert!(banded.as_view().as_strided().is_none());
        {
            let mut v = banded.as_view_mut();
            for y in 0..height {
                let start = y as usize * row_bytes;
                v.row_mut(y)
                    .copy_from_slice(&expected[start..start + row_bytes]);
            }
        }
        let mut mat_banded = MaterializedSource::from_pixel_buf(banded)
            .expect("from_pixel_buf banded")
            .with_strip_height(5);
        let mut out_banded = alloc::vec::Vec::new();
        while let Some(strip) = mat_banded.next().expect("strip") {
            for r in 0..strip.height() {
                out_banded.extend_from_slice(strip.row(r));
            }
        }
        assert_eq!(out_banded, expected);
    }
}
