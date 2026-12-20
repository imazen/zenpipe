use alloc::boxed::Box;
use alloc::format;
use alloc::string::ToString;

use crate::Source;
#[allow(unused_imports)]
use whereat::at;

use crate::error::PipeError;
use crate::format::{
    self, ChannelOrder, ColorSpace, HlgMode, PixelFormat, SampleType, SignalRange, Transfer,
};
use crate::strip::{Strip, StripBuf};

/// Whether `fmt` is natively accepted by [`zenresize::StreamingResize`]
/// (matching `zenresize 0.4.0`'s `ResizeConfig::validate()`).
pub fn is_zenresize_native(fmt: &PixelFormat) -> bool {
    if fmt.validate().is_err() || !fmt.layout().packing().is_full() {
        return false;
    }
    if !matches!(
        fmt.layout().sample(),
        SampleType::U8 | SampleType::U16 | SampleType::F32
    ) {
        return false;
    }
    let supported_order = matches!(
        fmt.layout().order(),
        ChannelOrder::Gray
            | ChannelOrder::Rgb
            | ChannelOrder::Bgr
            | ChannelOrder::Rgba
            | ChannelOrder::Bgra
            | ChannelOrder::Rgbx
            | ChannelOrder::Bgrx
            | ChannelOrder::Cmyk
            | ChannelOrder::CmykInverted
            | ChannelOrder::Xyz
            | ChannelOrder::XyzA
            | ChannelOrder::Generic(1 | 3 | 4)
    );
    if !supported_order {
        return false;
    }
    match fmt.color() {
        ColorSpace::Rgb {
            transfer, range, ..
        }
        | ColorSpace::RgbCustom {
            transfer, range, ..
        }
        | ColorSpace::Gray {
            transfer, range, ..
        } => {
            *range != SignalRange::Narrow
                && (matches!(
                    *transfer,
                    Transfer::Linear
                        | Transfer::Srgb
                        | Transfer::Pq
                        | Transfer::Hlg(HlgMode::Scene)
                ) || transfer.is_bt709_curve())
        }
        ColorSpace::Xyz { .. } | ColorSpace::Cmyk { .. } | ColorSpace::Untagged { .. } => true,
        _ => false,
    }
}

/// Rows of an upstream strip the resizer could not take yet.
///
/// The ring buffer is sized for a 16-row batch, but the [`Source`] contract
/// does not bound upstream strip height (a decoder or a materialized frame may
/// hand over the whole image at once). Rows are pushed one at a time with
/// output drained in between; when the output strip is full while the resizer
/// still holds undrained output, the rest of the upstream strip is copied here
/// and pushed on the next pull.
enum PendingRows {
    U8 {
        data: alloc::vec::Vec<u8>,
        row_len: usize,
        next: usize,
    },
    U16 {
        data: alloc::vec::Vec<u16>,
        row_len: usize,
        next: usize,
    },
    F32 {
        data: alloc::vec::Vec<f32>,
        row_len: usize,
        next: usize,
    },
}

impl PendingRows {
    fn for_sample(sample: SampleType) -> Self {
        match sample {
            SampleType::U16 => Self::U16 {
                data: alloc::vec::Vec::new(),
                row_len: 0,
                next: 0,
            },
            SampleType::F32 => Self::F32 {
                data: alloc::vec::Vec::new(),
                row_len: 0,
                next: 0,
            },
            _ => Self::U8 {
                data: alloc::vec::Vec::new(),
                row_len: 0,
                next: 0,
            },
        }
    }

    fn has_pending(&self) -> bool {
        match self {
            Self::U8 {
                data,
                row_len,
                next,
            } => *row_len > 0 && (*next) * (*row_len) < data.len(),
            Self::U16 {
                data,
                row_len,
                next,
            } => *row_len > 0 && (*next) * (*row_len) < data.len(),
            Self::F32 {
                data,
                row_len,
                next,
            } => *row_len > 0 && (*next) * (*row_len) < data.len(),
        }
    }

    fn stash_strip(&mut self, strip: &Strip<'_>, from_row: u32, row_bytes: usize) {
        match self {
            Self::U8 {
                data,
                row_len,
                next,
            } => {
                data.clear();
                *next = 0;
                *row_len = row_bytes;
                for r in from_row..strip.height() {
                    data.extend_from_slice(&strip.row(r)[..row_bytes]);
                }
            }
            Self::U16 {
                data,
                row_len,
                next,
            } => {
                data.clear();
                *next = 0;
                *row_len = row_bytes / 2;
                for r in from_row..strip.height() {
                    let row = &strip.row(r)[..row_bytes];
                    if let Ok(typed) = bytemuck::try_cast_slice::<u8, u16>(row) {
                        data.extend_from_slice(typed);
                    } else {
                        for c in row.chunks_exact(2) {
                            data.push(u16::from_ne_bytes([c[0], c[1]]));
                        }
                    }
                }
            }
            Self::F32 {
                data,
                row_len,
                next,
            } => {
                data.clear();
                *next = 0;
                *row_len = row_bytes / 4;
                for r in from_row..strip.height() {
                    let row = &strip.row(r)[..row_bytes];
                    if let Ok(typed) = bytemuck::try_cast_slice::<u8, f32>(row) {
                        data.extend_from_slice(typed);
                    } else {
                        for c in row.chunks_exact(4) {
                            data.push(f32::from_ne_bytes([c[0], c[1], c[2], c[3]]));
                        }
                    }
                }
            }
        }
    }
}

/// Drain ready output rows into `buf`; returns `true` when the resizer holds
/// no undrained output, so the next input row cannot overflow its ring.
fn drain_rows(
    resizer: &mut zenresize::StreamingResize,
    sample: SampleType,
    buf: &mut StripBuf,
    strip_height: u32,
) -> bool {
    match sample {
        SampleType::U8 => {
            while buf.rows_filled() < strip_height {
                if !buf.push_row_with(|dst| resizer.next_output_row_into(dst)) {
                    break;
                }
            }
        }
        SampleType::U16 => {
            while buf.rows_filled() < strip_height {
                let pushed = buf.push_row_with(|dst| {
                    if let Ok(typed) = bytemuck::try_cast_slice_mut::<u8, u16>(dst) {
                        resizer.next_output_row_u16_into(typed)
                    } else if let Some(row) = resizer.next_output_row_u16() {
                        let bytes: &[u8] = bytemuck::cast_slice(row);
                        dst[..bytes.len()].copy_from_slice(bytes);
                        true
                    } else {
                        false
                    }
                });
                if !pushed {
                    break;
                }
            }
        }
        SampleType::F32 => {
            while buf.rows_filled() < strip_height {
                match resizer.next_output_row_f32() {
                    Some(row) => {
                        buf.push_row(bytemuck::cast_slice(row));
                    }
                    None => break,
                }
            }
        }
        _ => {}
    }
    resizer.output_rows_available() == 0
}

fn push_byte_row(
    resizer: &mut zenresize::StreamingResize,
    sample: SampleType,
    row: &[u8],
    scratch_u16: &mut alloc::vec::Vec<u16>,
    scratch_f32: &mut alloc::vec::Vec<f32>,
) -> crate::PipeResult<()> {
    match sample {
        SampleType::U8 => resizer
            .push_row(row)
            .map_err(|e| at!(PipeError::Resize(e.to_string()))),
        SampleType::U16 => {
            if let Ok(typed) = bytemuck::try_cast_slice::<u8, u16>(row) {
                resizer
                    .push_row_u16(typed)
                    .map_err(|e| at!(PipeError::Resize(e.to_string())))
            } else {
                scratch_u16.clear();
                scratch_u16.extend(
                    row.chunks_exact(2)
                        .map(|c| u16::from_ne_bytes([c[0], c[1]])),
                );
                resizer
                    .push_row_u16(scratch_u16)
                    .map_err(|e| at!(PipeError::Resize(e.to_string())))
            }
        }
        SampleType::F32 => {
            if let Ok(typed) = bytemuck::try_cast_slice::<u8, f32>(row) {
                resizer
                    .push_row_f32(typed)
                    .map_err(|e| at!(PipeError::Resize(e.to_string())))
            } else {
                scratch_f32.clear();
                scratch_f32.extend(
                    row.chunks_exact(4)
                        .map(|c| f32::from_ne_bytes([c[0], c[1], c[2], c[3]])),
                );
                resizer
                    .push_row_f32(scratch_f32)
                    .map_err(|e| at!(PipeError::Resize(e.to_string())))
            }
        }
        other => Err(at!(PipeError::Resize(format!(
            "unsupported resize sample type: {other:?}"
        )))),
    }
}

/// Streaming resize source wrapping [`zenresize::StreamingResize`].
///
/// Pulls strips from upstream, feeds rows into the resizer's ring buffer,
/// and accumulates output rows into output strips. The resize kernel's
/// ring buffer means only ~21 input rows (Lanczos3 worst case) are held
/// in memory at any time.
///
/// # Format support (`zenpixels 0.6` / `zenresize 0.4`)
///
/// Accepts every format passing [`is_zenresize_native`]: `U8`, `U16`, or `F32`
/// across `Gray`, `Rgb`, `Bgr`, `Rgba`, `Bgra`, `Rgbx`, `Bgrx`, `Cmyk`, `Xyz`,
/// and `Generic(1|3|4)` with `Linear`, `Srgb`, `Bt709`, `Pq`, or `Hlg(Scene)`
/// transfer functions and any primaries (`Bt709`, `DisplayP3`, `Bt2020`,
/// `RgbCustom`). Output carries the same format as the input.
pub struct ResizeSource {
    upstream: Box<dyn Source>,
    resizer: zenresize::StreamingResize,
    out_width: u32,
    out_height: u32,
    strip_height: u32,
    buf: StripBuf,
    format: PixelFormat,
    sample: SampleType,
    in_row_bytes: usize,
    y: u32,
    pending: PendingRows,
    scratch_u16: alloc::vec::Vec<u16>,
    scratch_f32: alloc::vec::Vec<f32>,
    input_exhausted: bool,
    finished: bool,
}

impl ResizeSource {
    /// Create a streaming resize source.
    ///
    /// `config` must have matching `in_width`/`in_height` to the upstream source.
    /// `strip_height` controls the output strip batch size.
    pub fn new(
        upstream: Box<dyn Source>,
        config: &zenresize::ResizeConfig,
        strip_height: u32,
    ) -> crate::PipeResult<Self> {
        let fmt = upstream.format();
        if !is_zenresize_native(&fmt) {
            return Err(at!(PipeError::FormatMismatch {
                expected: Box::new(format::RGBA8_SRGB),
                got: Box::new(fmt),
            }));
        }
        if upstream.width() != config.in_width || upstream.height() != config.in_height {
            return Err(at!(PipeError::DimensionMismatch(format!(
                "upstream {}x{} != config {}x{}",
                upstream.width(),
                upstream.height(),
                config.in_width,
                config.in_height,
            ))));
        }

        let out_w = config.total_output_width();
        let out_h = config.total_output_height();
        let sh = strip_height.min(out_h);
        let sample = fmt.layout().sample();
        let in_row_bytes = format::aligned_stride(&fmt, upstream.width());
        let resizer = zenresize::StreamingResize::with_batch_hint(config, strip_height);

        let buf = StripBuf::try_new(out_w, sh, fmt.clone())?;
        Ok(Self {
            upstream,
            resizer,
            out_width: out_w,
            out_height: out_h,
            strip_height: sh,
            buf,
            format: fmt,
            sample,
            in_row_bytes,
            y: 0,
            pending: PendingRows::for_sample(sample),
            scratch_u16: alloc::vec::Vec::new(),
            scratch_f32: alloc::vec::Vec::new(),
            input_exhausted: false,
            finished: false,
        })
    }

    /// Create from a pre-built [`StreamingResize`](zenresize::StreamingResize).
    ///
    /// Used by the Layout node to leverage zenresize's built-in crop,
    /// padding, and orientation — all in one streaming pass.
    pub fn from_streaming(
        upstream: Box<dyn Source>,
        resizer: zenresize::StreamingResize,
        strip_height: u32,
    ) -> crate::PipeResult<Self> {
        let fmt = upstream.format();
        if !is_zenresize_native(&fmt) {
            return Err(at!(PipeError::FormatMismatch {
                expected: Box::new(format::RGBA8_SRGB),
                got: Box::new(fmt),
            }));
        }
        // `output_row_len()` returns elements (`out_width * channels`), NOT bytes.
        let channels = fmt.layout().channels().max(1);
        let out_w = (resizer.output_row_len() / channels) as u32;
        let out_h = resizer.total_output_height();
        let sh = strip_height.min(out_h);
        let sample = fmt.layout().sample();
        let in_row_bytes = format::aligned_stride(&fmt, upstream.width());
        let buf = StripBuf::try_new(out_w, sh, fmt.clone())?;
        Ok(Self {
            upstream,
            resizer,
            out_width: out_w,
            out_height: out_h,
            strip_height: sh,
            buf,
            format: fmt,
            sample,
            in_row_bytes,
            y: 0,
            pending: PendingRows::for_sample(sample),
            scratch_u16: alloc::vec::Vec::new(),
            scratch_f32: alloc::vec::Vec::new(),
            input_exhausted: false,
            finished: false,
        })
    }

    fn drain_pending(&mut self) -> crate::PipeResult<()> {
        match &mut self.pending {
            PendingRows::U8 {
                data,
                row_len,
                next,
            } => {
                while *row_len > 0 && (*next) * (*row_len) < data.len() {
                    if !drain_rows(
                        &mut self.resizer,
                        self.sample,
                        &mut self.buf,
                        self.strip_height,
                    ) {
                        break;
                    }
                    let start = (*next) * (*row_len);
                    self.resizer
                        .push_row(&data[start..start + *row_len])
                        .map_err(|e| at!(PipeError::Resize(e.to_string())))?;
                    *next += 1;
                }
                if *row_len > 0 && (*next) * (*row_len) >= data.len() {
                    data.clear();
                    *next = 0;
                }
            }
            PendingRows::U16 {
                data,
                row_len,
                next,
            } => {
                while *row_len > 0 && (*next) * (*row_len) < data.len() {
                    if !drain_rows(
                        &mut self.resizer,
                        self.sample,
                        &mut self.buf,
                        self.strip_height,
                    ) {
                        break;
                    }
                    let start = (*next) * (*row_len);
                    self.resizer
                        .push_row_u16(&data[start..start + *row_len])
                        .map_err(|e| at!(PipeError::Resize(e.to_string())))?;
                    *next += 1;
                }
                if *row_len > 0 && (*next) * (*row_len) >= data.len() {
                    data.clear();
                    *next = 0;
                }
            }
            PendingRows::F32 {
                data,
                row_len,
                next,
            } => {
                while *row_len > 0 && (*next) * (*row_len) < data.len() {
                    if !drain_rows(
                        &mut self.resizer,
                        self.sample,
                        &mut self.buf,
                        self.strip_height,
                    ) {
                        break;
                    }
                    let start = (*next) * (*row_len);
                    self.resizer
                        .push_row_f32(&data[start..start + *row_len])
                        .map_err(|e| at!(PipeError::Resize(e.to_string())))?;
                    *next += 1;
                }
                if *row_len > 0 && (*next) * (*row_len) >= data.len() {
                    data.clear();
                    *next = 0;
                }
            }
        }
        Ok(())
    }

    fn push_upstream_strip(&mut self) -> crate::PipeResult<bool> {
        if self.pending.has_pending() {
            self.drain_pending()?;
            return Ok(true);
        }
        if self.input_exhausted {
            return Ok(false);
        }

        let strip = self.upstream.next()?;
        let Some(strip) = strip else {
            self.input_exhausted = true;
            return Ok(false);
        };

        let row_bytes = self.in_row_bytes;
        for r in 0..strip.height() {
            if !drain_rows(
                &mut self.resizer,
                self.sample,
                &mut self.buf,
                self.strip_height,
            ) {
                self.pending.stash_strip(&strip, r, row_bytes);
                break;
            }
            push_byte_row(
                &mut self.resizer,
                self.sample,
                &strip.row(r)[..row_bytes],
                &mut self.scratch_u16,
                &mut self.scratch_f32,
            )?;
        }

        Ok(true)
    }

    fn drain_output(&mut self) {
        drain_rows(
            &mut self.resizer,
            self.sample,
            &mut self.buf,
            self.strip_height,
        );
    }
}

impl Source for ResizeSource {
    fn next(&mut self) -> crate::PipeResult<Option<Strip<'_>>> {
        if self.y >= self.out_height {
            return Ok(None);
        }

        let rows_wanted = self.strip_height.min(self.out_height - self.y);
        self.buf
            .try_reconfigure(self.out_width, rows_wanted, self.format.clone())?;
        self.buf.reset();

        loop {
            self.drain_output();
            if self.buf.rows_filled() >= rows_wanted {
                break;
            }

            if self.input_exhausted && !self.finished {
                self.resizer.finish();
                self.finished = true;
                self.drain_output();
                break;
            }

            if self.finished {
                break;
            }

            let pushed = self.push_upstream_strip()?;
            if !pushed {
                self.resizer.finish();
                self.finished = true;
                self.drain_output();
                break;
            }
        }

        if self.buf.rows_filled() == 0 {
            return Ok(None);
        }

        self.y += self.buf.rows_filled();
        Ok(Some(self.buf.as_strip()))
    }

    fn width(&self) -> u32 {
        self.out_width
    }
    fn height(&self) -> u32 {
        self.out_height
    }
    fn format(&self) -> PixelFormat {
        self.format.clone()
    }
    fn color_origin(&self) -> Option<zenpixels::ColorOrigin> {
        self.upstream.color_origin()
    }
}

// =============================================================================
// ResizeF32Source — thin compatibility wrapper over unified ResizeSource
// =============================================================================

/// Streaming resize in f32 linear space — thin wrapper over [`ResizeSource`].
///
/// Accepts `RGBAF32_LINEAR` (any RGB primaries) and delegates directly to
/// [`ResizeSource`]'s native `f32` path.
pub struct ResizeF32Source {
    inner: ResizeSource,
}

impl ResizeF32Source {
    /// Create a streaming f32 resize source.
    ///
    /// Upstream must produce linear `RGBAF32` (any primaries).
    pub fn new(
        upstream: Box<dyn Source>,
        config: &zenresize::ResizeConfig,
        strip_height: u32,
    ) -> crate::PipeResult<Self> {
        let fmt = upstream.format();
        if fmt.layout() != format::RGBAF32_LINEAR.layout()
            || format::format_transfer(&fmt) != Transfer::Linear
        {
            return Err(at!(PipeError::FormatMismatch {
                expected: Box::new(format::RGBAF32_LINEAR),
                got: Box::new(fmt),
            }));
        }
        Ok(Self {
            inner: ResizeSource::new(upstream, config, strip_height)?,
        })
    }
}

impl Source for ResizeF32Source {
    fn next(&mut self) -> crate::PipeResult<Option<Strip<'_>>> {
        self.inner.next()
    }

    fn width(&self) -> u32 {
        self.inner.width()
    }
    fn height(&self) -> u32 {
        self.inner.height()
    }
    fn format(&self) -> PixelFormat {
        self.inner.format()
    }
    fn color_origin(&self) -> Option<zenpixels::ColorOrigin> {
        self.inner.color_origin()
    }
}
