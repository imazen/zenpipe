use alloc::boxed::Box;

use crate::Source;
#[allow(unused_imports)]
use whereat::at;

use crate::error::PipeError;
use crate::format::PixelFormat;
use crate::limits::checked_dim_add;
use crate::strip::{Strip, StripBuf};

/// Crops a region from an upstream source without materializing.
///
/// Skips rows before the crop region, extracts the x-range from each
/// row within the region, and stops after the region ends.
pub struct CropSource {
    upstream: Box<dyn Source>,
    x: u32,
    y: u32,
    crop_w: u32,
    crop_h: u32,
    format: PixelFormat,
    strip_height: u32,
    buf: StripBuf,
    out_y: u32,
    /// Tracks the absolute y position of rows consumed from upstream.
    upstream_y: u32,
    /// Cropped rows of the last upstream strip that did not fit the output
    /// strip being filled (`crop_w * bpp` bytes each). The upstream cannot
    /// hand them out again, so they are kept for the next output strip.
    carry: alloc::vec::Vec<u8>,
    carry_rows: u32,
    carry_next: u32,
}

impl CropSource {
    /// Crop a rectangle `(x, y, w, h)` from the upstream source.
    pub fn new(
        upstream: Box<dyn Source>,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
    ) -> crate::PipeResult<Self> {
        let fmt = upstream.format();
        let uw = upstream.width();
        let uh = upstream.height();

        // Reject wrap-around: x+w must fit in u32 and stay within source.
        let x_end = checked_dim_add(x, w).map_err(|_| {
            at!(PipeError::DimensionMismatch(alloc::format!(
                "crop x+w overflow: x={x} w={w}"
            )))
        })?;
        let y_end = checked_dim_add(y, h).map_err(|_| {
            at!(PipeError::DimensionMismatch(alloc::format!(
                "crop y+h overflow: y={y} h={h}"
            )))
        })?;
        if x_end > uw || y_end > uh {
            return Err(at!(PipeError::DimensionMismatch(alloc::format!(
                "crop ({x},{y},{w},{h}) exceeds source ({uw},{uh})"
            ))));
        }

        let sh = 16u32.min(h);
        let buf = StripBuf::try_new(w, sh, fmt.clone())?;
        Ok(Self {
            upstream,
            x,
            y,
            crop_w: w,
            crop_h: h,
            format: fmt,
            strip_height: sh,
            buf,
            out_y: 0,
            upstream_y: 0,
            carry: alloc::vec::Vec::new(),
            carry_rows: 0,
            carry_next: 0,
        })
    }

    /// Extract the x-range from one upstream row.
    fn extract_row_into(row: &[u8], x: u32, crop_w: u32, bpp: usize) -> &[u8] {
        let x_start = x as usize * bpp;
        let x_end = x_start + crop_w as usize * bpp;
        &row[x_start..x_end]
    }
}

impl Source for CropSource {
    fn next(&mut self) -> crate::PipeResult<Option<Strip<'_>>> {
        if self.out_y >= self.crop_h {
            return Ok(None);
        }

        let rows_wanted = self.strip_height.min(self.crop_h - self.out_y);
        self.buf
            .reconfigure(self.crop_w, rows_wanted, self.format.clone());
        self.buf.reset();

        let bpp = self.format.layout().bytes_per_pixel();
        let row_bytes = self.crop_w as usize * bpp;

        // Rows left over from the previous upstream strip come first.
        while self.buf.rows_filled() < rows_wanted && self.carry_next < self.carry_rows {
            let at = self.carry_next as usize * row_bytes;
            self.buf.push_row(&self.carry[at..at + row_bytes]);
            self.carry_next += 1;
        }

        // Pre-compute end-of-region; constructor verified y+crop_h fits.
        let region_end = self.y.saturating_add(self.crop_h);
        while self.buf.rows_filled() < rows_wanted && self.upstream_y < region_end {
            let strip = self.upstream.next()?;
            let Some(strip) = strip else { break };
            let first_y = self.upstream_y;
            self.upstream_y = self.upstream_y.saturating_add(strip.height());
            // The carry was drained above (the buffer is not full yet).
            self.carry.clear();
            self.carry_rows = 0;
            self.carry_next = 0;
            for r in 0..strip.height() {
                let abs_y = first_y.saturating_add(r);
                // Skip rows before the crop region; stop after it.
                if abs_y < self.y {
                    continue;
                }
                if abs_y >= region_end {
                    break;
                }
                let cropped = Self::extract_row_into(strip.row(r), self.x, self.crop_w, bpp);
                if self.buf.rows_filled() < rows_wanted {
                    self.buf.push_row(cropped);
                } else {
                    self.carry.extend_from_slice(cropped);
                    self.carry_rows += 1;
                }
            }
        }

        if self.buf.rows_filled() == 0 {
            return Ok(None);
        }

        self.out_y += self.buf.rows_filled();
        Ok(Some(self.buf.as_strip()))
    }

    fn width(&self) -> u32 {
        self.crop_w
    }
    fn height(&self) -> u32 {
        self.crop_h
    }
    fn format(&self) -> PixelFormat {
        self.format.clone()
    }
    fn color_origin(&self) -> Option<zenpixels::ColorOrigin> {
        self.upstream.color_origin()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::format::RGBA8_SRGB;
    use crate::sources::materialize::MaterializedSource;
    #[cfg(not(feature = "std"))]
    use alloc::vec;
    #[cfg(not(feature = "std"))]
    use alloc::vec::Vec;

    /// Helper: collect all pixel rows from a Source.
    fn drain_rows(src: &mut dyn Source) -> Vec<Vec<u8>> {
        let bpp = src.format().layout().bytes_per_pixel();
        let w = src.width() as usize;
        let mut rows = Vec::new();
        while let Some(strip) = src.next().unwrap() {
            for r in 0..strip.height() {
                rows.push(strip.row(r)[..w * bpp].to_vec());
            }
        }
        rows
    }

    #[test]
    fn crop_center_2x2_from_4x4() {
        let w = 4u32;
        let h = 4u32;
        let fmt = RGBA8_SRGB;
        let stride = crate::format::aligned_stride(&fmt, w); // 16

        // Build a 4x4 image where each pixel is (x, y, 0, 255).
        let mut data = vec![0u8; stride * h as usize];
        for y in 0..h {
            for x in 0..w {
                let off = y as usize * stride + x as usize * 4;
                data[off] = x as u8;
                data[off + 1] = y as u8;
                data[off + 2] = 0;
                data[off + 3] = 255;
            }
        }

        let upstream = MaterializedSource::from_data(data, w, h, fmt).with_strip_height(1);

        // Crop center 2x2: x=1, y=1, w=2, h=2.
        let mut crop = CropSource::new(Box::new(upstream), 1, 1, 2, 2).unwrap();
        assert_eq!(crop.width(), 2);
        assert_eq!(crop.height(), 2);

        let rows = drain_rows(&mut crop);
        assert_eq!(rows.len(), 2);

        // Row 0 of crop = original row 1, pixels x=1..3.
        assert_eq!(rows[0], vec![1, 1, 0, 255, 2, 1, 0, 255]);
        // Row 1 of crop = original row 2, pixels x=1..3.
        assert_eq!(rows[1], vec![1, 2, 0, 255, 2, 2, 0, 255]);
    }

    #[test]
    fn crop_full_image_is_identity() {
        let w = 3u32;
        let h = 2u32;
        let fmt = RGBA8_SRGB;
        let stride = crate::format::aligned_stride(&fmt, w); // 12

        let data: Vec<u8> = (0..stride * h as usize).map(|i| i as u8).collect();
        let data_copy = data.clone();

        let upstream = MaterializedSource::from_data(data, w, h, fmt).with_strip_height(1);

        // Crop the entire image.
        let mut crop = CropSource::new(Box::new(upstream), 0, 0, w, h).unwrap();
        assert_eq!(crop.width(), w);
        assert_eq!(crop.height(), h);

        let rows = drain_rows(&mut crop);
        assert_eq!(rows.len(), h as usize);

        // Each row should match the original data.
        for y in 0..h as usize {
            let expected = &data_copy[y * stride..(y + 1) * stride];
            assert_eq!(rows[y], expected, "row {y} mismatch");
        }
    }
}
