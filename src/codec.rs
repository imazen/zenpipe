//! Bridge between zencodec's `Dyn*` traits and zenpipe's `Source`/`Sink` model.
//!
//! Provides [`DecoderSource`] (wraps a streaming decoder as a [`Source`]) and
//! [`EncoderSink`] (wraps an encoder as a [`Sink`]).

use alloc::boxed::Box;
use alloc::string::ToString;
use alloc::vec::Vec;

use zencodec::decode::DynStreamingDecoder;
use zencodec::encode::DynEncoder;

use crate::Source;
#[allow(unused_imports)]
use whereat::at;

use crate::error::PipeError;
use crate::format::PixelFormat;
use crate::strip::{Strip, StripBuf};

// =============================================================================
// DecoderSource
// =============================================================================

/// Wraps a zencodec [`DynStreamingDecoder`] as a zenpipe [`Source`].
///
/// Pulls scanline batches from the decoder and yields them as [`Strip`]s.
/// The output pixel format is discovered by eagerly decoding the first batch
/// during construction — `format()` is accurate from the start.
pub struct DecoderSource<'a> {
    decoder: Box<dyn DynStreamingDecoder + 'a>,
    width: u32,
    height: u32,
    format: PixelFormat,
    buf: StripBuf,
    /// First batch, eagerly decoded during `new()` to discover the format.
    /// Served on the first `next()` call, then `None`.
    first_batch: Option<(u32, Vec<u8>, u32)>, // (rows, data, row_bytes)
    y: u32,
}

impl<'a> DecoderSource<'a> {
    /// Create a `DecoderSource` from a streaming decoder.
    ///
    /// Eagerly decodes the first batch to discover the output pixel format.
    /// This ensures `format()`, `width()`, and `height()` are all accurate
    /// before any `next()` call — required by `build_pipeline` which reads
    /// format during graph compilation.
    pub fn new(mut decoder: Box<dyn DynStreamingDecoder + 'a>) -> crate::PipeResult<Self> {
        let info = decoder.info();
        let w = info.width;
        let h = info.height;

        // Eagerly decode first batch to discover output pixel format.
        let first = decoder
            .next_batch()
            .map_err(|e| at!(PipeError::Op(e.to_string())))?;

        let (format, first_batch) = match first {
            Some((_batch_y, pixels)) => {
                let fmt = pixels.format().clone();
                let rows = pixels.height();
                let bpp = fmt.layout().bytes_per_pixel();
                let row_bytes = (w as usize).checked_mul(bpp).ok_or_else(|| {
                    at!(PipeError::LimitExceeded(alloc::format!(
                        "DecoderSource row_bytes overflow: w={w} bpp={bpp}"
                    )))
                })?;
                let cap = (rows as usize).checked_mul(row_bytes).ok_or_else(|| {
                    at!(PipeError::LimitExceeded(alloc::format!(
                        "DecoderSource first_batch capacity overflow: rows={rows} row_bytes={row_bytes}"
                    )))
                })?;

                // Copy first batch data for replay on first next() call.
                let mut data = Vec::with_capacity(cap);
                for r in 0..rows {
                    let row = pixels.row(r);
                    data.extend_from_slice(&row[..row_bytes]);
                }
                let row_bytes_u32 = u32::try_from(row_bytes).map_err(|_| {
                    at!(PipeError::LimitExceeded(alloc::format!(
                        "DecoderSource row_bytes {row_bytes} doesn't fit u32"
                    )))
                })?;
                (fmt, Some((rows, data, row_bytes_u32)))
            }
            None => {
                // Empty image — use a sensible default.
                (crate::format::RGBA8_SRGB, None)
            }
        };

        let sh = 16u32.min(h);
        let buf = StripBuf::try_new(w, sh, format.clone())?;

        Ok(Self {
            decoder,
            width: w,
            height: h,
            format,
            buf,
            first_batch,
            y: 0,
        })
    }

    /// Create a `DecoderSource` with an explicit pixel format (no eager decode).
    ///
    /// Use when you know the decoder's output format ahead of time.
    pub fn with_format(
        decoder: Box<dyn DynStreamingDecoder + 'a>,
        format: PixelFormat,
    ) -> crate::PipeResult<Self> {
        let info = decoder.info();
        let w = info.width;
        let h = info.height;
        let sh = 16u32.min(h);
        let buf = StripBuf::try_new(w, sh, format.clone())?;

        Ok(Self {
            decoder,
            width: w,
            height: h,
            format,
            buf,
            first_batch: None,
            y: 0,
        })
    }
}

impl Source for DecoderSource<'_> {
    fn next(&mut self) -> crate::PipeResult<Option<Strip<'_>>> {
        if self.y >= self.height {
            return Ok(None);
        }

        // Serve the eagerly-decoded first batch if available.
        if let Some((rows, data, row_bytes)) = self.first_batch.take() {
            self.buf.reconfigure(self.width, rows, self.format.clone());
            self.buf.reset();
            let rb = row_bytes as usize;
            for r in 0..rows as usize {
                self.buf.push_row(&data[r * rb..(r + 1) * rb]);
            }
            self.y += rows;
            return Ok(Some(self.buf.as_strip()));
        }

        // Pull subsequent batches from the decoder.
        let batch = self
            .decoder
            .next_batch()
            .map_err(|e| at!(PipeError::Op(e.to_string())))?;

        let Some((_batch_y, pixels)) = batch else {
            return Ok(None);
        };

        let rows = pixels.height();
        let bpp = self.format.layout().bytes_per_pixel();
        let row_bytes = self.width as usize * bpp;

        self.buf.reconfigure(self.width, rows, self.format.clone());
        self.buf.reset();

        for r in 0..rows {
            let src_row = pixels.row(r);
            self.buf.push_row(&src_row[..row_bytes]);
        }

        self.y += rows;
        Ok(Some(self.buf.as_strip()))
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

// =============================================================================
// EncoderSink
// =============================================================================

/// Wraps a zencodec [`DynEncoder`] as a zenpipe [`Sink`].
///
/// Receives pixel strips, converts them to [`PixelView`]s, and pushes
/// rows into the encoder. Call [`take_output()`](EncoderSink::take_output)
/// after [`finish()`](crate::Sink::finish) to retrieve the encoded bytes.
///
/// To send bytes while the pipeline runs (an HTTP response, a socket, a
/// multipart upload), call [`begin`](Self::begin) with the image size before
/// the first strip and either attach a writer with
/// [`with_writer`](Self::with_writer), which receives every byte as soon as
/// the encoder has it, or drain [`pending_output`](Self::pending_output)
/// yourself. `begin` returns the encoder's
/// [`OutputTiming`](zencodec::encode::OutputTiming): whether its bytes stream
/// at all with this configuration, and how many rows it holds back.
///
/// If an encoder or writer fails after output has started, abort the response
/// or upload and discard any partial file. The sink releases its encoder and
/// writer on failure and refuses further rows or successful completion. A
/// writer that borrows a transport leaves aborting that transport to its owner.
pub struct EncoderSink<'a> {
    encoder: Option<Box<dyn DynEncoder + Send + 'a>>,
    output: Option<zencodec::encode::EncodeOutput>,
    format: PixelFormat,
    writer: Option<Writer<'a>>,
    timing: Option<zencodec::encode::OutputTiming>,
    rows_started: bool,
}

/// Receives encoded bytes as they become available.
type Writer<'a> = Box<dyn FnMut(&[u8]) -> crate::PipeResult<()> + Send + 'a>;

impl<'a> EncoderSink<'a> {
    /// Create an `EncoderSink` from a dyn encoder.
    ///
    /// `format` specifies the pixel format that will be pushed into the encoder.
    /// The caller must ensure strips match this format.
    pub fn new(encoder: Box<dyn DynEncoder + Send + 'a>, format: PixelFormat) -> Self {
        Self {
            encoder: Some(encoder),
            output: None,
            format,
            writer: None,
            timing: None,
            rows_started: false,
        }
    }

    /// Send encoded bytes to `writer` as soon as the encoder has them: after
    /// every strip and, at [`finish`](crate::Sink::finish), the rest (then
    /// [`take_output`](Self::take_output) returns an empty output). Without
    /// [`begin`](Self::begin), or with an encoder whose timing is
    /// [`AT_FINISH`](zencodec::encode::OutputTiming::AT_FINISH), everything
    /// arrives at `finish`.
    pub fn with_writer(
        mut self,
        writer: impl FnMut(&[u8]) -> crate::PipeResult<()> + Send + 'a,
    ) -> Self {
        self.writer = Some(Box::new(writer));
        self
    }

    /// Declare the image to the encoder before the first strip
    /// ([`DynEncoder::begin`]) and return when its bytes will arrive.
    pub fn begin(
        &mut self,
        width: u32,
        height: u32,
    ) -> crate::PipeResult<zencodec::encode::OutputTiming> {
        if self.timing.is_some() || self.rows_started {
            return Err(at!(PipeError::Op(
                "begin after an earlier declaration or rows".to_string()
            )));
        }
        let encoder = self
            .encoder
            .as_mut()
            .ok_or_else(|| at!(PipeError::Op("encoder already finished".to_string())))?;
        let timing = encoder
            .begin(width, height, self.format.clone())
            .map_err(|e| at!(PipeError::Op(e.to_string())))?;
        self.timing = Some(timing);
        self.drain()?;
        Ok(timing)
    }

    /// What [`begin`](Self::begin) reported, if it was called.
    pub fn output_timing(&self) -> Option<zencodec::encode::OutputTiming> {
        self.timing
    }

    /// Encoded bytes ready to send (see [`DynEncoder::pending_output`]);
    /// always empty with a writer attached, which takes them at once.
    pub fn pending_output(&self) -> &[u8] {
        self.encoder.as_ref().map_or(&[], |e| e.pending_output())
    }

    /// Mark the first `n` pending bytes as sent.
    pub fn consume_output(&mut self, n: usize) {
        if let Some(e) = self.encoder.as_mut() {
            e.consume_output(n);
        }
    }

    /// Append every pending byte to `into` and mark it sent (see
    /// [`DynEncoder::take_output`]): with `into` empty, encoders that keep
    /// their output in an `OutputBuffer` hand over the buffer itself.
    pub fn take_pending_output(&mut self, into: &mut Vec<u8>) {
        if let Some(e) = self.encoder.as_mut() {
            e.take_output(into);
        }
    }

    /// Hand every pending byte to the writer, if there is one.
    fn drain(&mut self) -> crate::PipeResult<()> {
        let result =
            if let (Some(writer), Some(encoder)) = (self.writer.as_mut(), self.encoder.as_mut()) {
                let pending = encoder.pending_output();
                if !pending.is_empty() {
                    let n = pending.len();
                    writer(pending).map(|()| encoder.consume_output(n))
                } else {
                    Ok(())
                }
            } else {
                Ok(())
            };
        if result.is_err() {
            self.abort();
        }
        result
    }

    fn abort(&mut self) {
        self.encoder = None;
        self.writer = None;
    }

    /// Take the encoded output after [`finish()`](crate::Sink::finish).
    ///
    /// Returns `None` if `finish()` hasn't been called or if the output
    /// was already taken.
    pub fn take_output(&mut self) -> Option<zencodec::encode::EncodeOutput> {
        self.output.take()
    }

    /// Suggested strip height for the encoder (e.g., JPEG MCU height).
    pub fn preferred_strip_height(&self) -> u32 {
        self.encoder
            .as_ref()
            .map_or(0, |e| e.preferred_strip_height())
    }
}

impl crate::Sink for EncoderSink<'_> {
    fn consume(&mut self, strip: &Strip<'_>) -> crate::PipeResult<()> {
        let encoder = self
            .encoder
            .as_mut()
            .ok_or_else(|| at!(PipeError::Op("encoder already finished".to_string())))?;

        let pixels = match zenpixels::PixelView::new(
            strip.as_strided_bytes(),
            strip.width(),
            strip.height(),
            strip.stride_bytes(),
            &self.format,
        ) {
            Ok(pixels) => pixels,
            Err(e) => {
                self.abort();
                return Err(at!(PipeError::Op(alloc::format!(
                    "PixelView construction failed: {e}"
                ))));
            }
        };

        self.rows_started = true;
        if let Err(e) = encoder.push_rows(pixels) {
            let error = at!(PipeError::Op(e.to_string()));
            self.abort();
            return Err(error);
        }
        self.drain()
    }

    fn finish(&mut self) -> crate::PipeResult<()> {
        let encoder = self
            .encoder
            .take()
            .ok_or_else(|| at!(PipeError::Op("encoder already finished".to_string())))?;

        let mut output = match encoder.finish() {
            Ok(output) => output,
            Err(e) => {
                self.abort();
                return Err(at!(PipeError::Op(e.to_string())));
            }
        };

        if let Some(writer) = self.writer.as_mut() {
            if let Err(error) = writer(output.data()) {
                self.abort();
                return Err(error);
            }
            // The bytes went to the writer; keep what describes them.
            output = zencodec::encode::EncodeOutput::new(Vec::new(), output.format())
                .with_mime_type(output.mime_type())
                .with_extension(output.extension());
        }
        self.output = Some(output);
        Ok(())
    }
}
