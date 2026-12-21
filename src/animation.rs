//! Animation support — frame-by-frame decode, process, and encode.
//!
//! Wraps zencodec's `DynAnimationFrameDecoder` / `DynAnimationFrameEncoder` for
//! frame-at-a-time animation processing through zenpipe's streaming pipeline.
//!
//! # Architecture
//!
//! Animation processing decomposes into:
//! 1. **Decode** one composited frame at a time (`FrameSource`)
//! 2. **Process** each frame through a per-frame pipeline (resize, filter, etc.)
//! 3. **Encode** each processed frame into the output animation (`FrameSink`)
//!
//! The [`transcode`] function ties these together for the common case.
//!
//! # Example
//!
//! ```ignore
//! use zenpipe::animation::{FrameSource, FrameSink, transcode};
//!
//! // Decode animated GIF, resize each frame to 200×200, encode as animated WebP
//! transcode(
//!     gif_decoder,
//!     webp_encoder,
//!     |frame_source, frame_index| {
//!         // Build per-frame pipeline
//!         let mut g = PipelineGraph::new();
//!         let src = g.add_node(NodeOp::Source);
//!         let resize = g.add_node(NodeOp::Resize { w: 200, h: 200 });
//!         let out = g.add_node(NodeOp::Output);
//!         g.add_edge(src, resize, EdgeKind::Input);
//!         g.add_edge(resize, out, EdgeKind::Input);
//!         let mut sources = HashMap::new();
//!         sources.insert(src, frame_source);
//!         g.compile(sources)
//!     },
//! )?;
//! ```

use alloc::boxed::Box;
use alloc::string::ToString;
use alloc::vec;
use alloc::vec::Vec;

use zencodec::decode::DynAnimationFrameDecoder;
use zencodec::encode::{DynAnimationFrameEncoder, EncodeOutput};
use zenpixels::PixelView;

use crate::Source;
#[allow(unused_imports)]
use whereat::at;

use crate::error::PipeError;
use crate::format::PixelFormat;
use crate::strip::Strip;

// =========================================================================
// Frame metadata
// =========================================================================

/// Metadata for a single animation frame.
#[derive(Debug, Clone, Copy)]
pub struct FrameInfo {
    /// Frame index (0-based).
    pub index: u32,
    /// Exact frame duration (rational numerator/denominator in seconds).
    pub duration: zencodec::animation::FrameDuration,
}

impl FrameInfo {
    /// Frame duration in integer milliseconds (saturating).
    pub fn duration_ms(&self) -> u32 {
        self.duration
            .ticks_at(1000)
            .unwrap_or(u64::MAX)
            .min(u32::MAX as u64) as u32
    }
}

// =========================================================================
// FrameSource — wraps DynAnimationFrameDecoder
// =========================================================================

/// A [`Source`] that yields one animation frame's pixel data as strips.
///
/// Wraps a [`DynAnimationFrameDecoder`] and renders one frame at a time.
/// Each frame is materialized internally (animation decoders produce
/// full-canvas composited frames), then replayed as strips.
///
/// Call [`advance_frame()`](Self::advance_frame) to move to the next frame.
/// Returns `None` from [`next()`](Source::next) when the current frame is
/// exhausted. Returns `None` from `advance_frame()` when all frames are done.
pub struct FrameSource {
    decoder: Box<dyn DynAnimationFrameDecoder>,
    /// Current frame's pixel data.
    data: Vec<u8>,
    width: u32,
    height: u32,
    format: PixelFormat,
    stride: usize,
    strip_height: u32,
    /// Current y position within the frame.
    y: u32,
    /// Current frame metadata.
    frame_info: Option<FrameInfo>,
    /// Whether the decoder has been exhausted.
    done: bool,
}

impl FrameSource {
    /// Create a frame source from an animation decoder.
    ///
    /// The first frame is automatically loaded. If the animation has zero
    /// frames, `frame_info()` returns `None`.
    pub fn new(decoder: Box<dyn DynAnimationFrameDecoder>) -> crate::PipeResult<Self> {
        Self::new_with_pulse(decoder, None)
    }

    /// Load the first frame, forwarding an optional borrowed control to the decoder.
    /// The borrowed control is not retained for subsequent frame operations.
    pub fn new_with_pulse(
        decoder: Box<dyn DynAnimationFrameDecoder>,
        pulse: Option<&dyn zencodec::Pulse>,
    ) -> crate::PipeResult<Self> {
        check_pulse(pulse)?;
        let info = decoder.info().clone();
        let w = info.width;
        let h = info.height;
        let format = PixelFormat::RGBA8_SRGB; // animation decoders typically produce RGBA8
        let stride = crate::format::aligned_stride(&format, w);

        let mut source = Self {
            decoder,
            data: Vec::new(),
            width: w,
            height: h,
            format,
            stride,
            strip_height: 16.min(h),
            y: 0,
            frame_info: None,
            done: false,
        };

        // Load the first frame.
        source.load_next_frame(pulse)?;

        Ok(source)
    }

    /// Current frame metadata, or `None` if no frame is loaded.
    pub fn frame_info(&self) -> Option<FrameInfo> {
        self.frame_info
    }

    /// Animation loop count from the container.
    ///
    /// `Some(0)` = loop forever, `Some(n)` = play n times, `None` = unknown.
    pub fn loop_count(&self) -> Option<u32> {
        self.decoder.loop_count()
    }

    /// Total number of frames, if known without decoding all of them.
    pub fn frame_count(&self) -> Option<u32> {
        self.decoder.frame_count()
    }

    /// Advance to the next frame. Returns `true` if a new frame was loaded,
    /// `false` if the animation is finished.
    ///
    /// After calling this, [`next()`](Source::next) yields strips from the
    /// new frame. Resets the y position to 0.
    pub fn advance_frame(&mut self) -> crate::PipeResult<bool> {
        self.advance_frame_with_pulse(None)
    }

    /// Load the next frame with an optional control; retained decoder controls remain active.
    pub fn advance_frame_with_pulse(
        &mut self,
        pulse: Option<&dyn zencodec::Pulse>,
    ) -> crate::PipeResult<bool> {
        check_pulse(pulse)?;
        if self.done {
            return Ok(false);
        }
        self.load_next_frame(pulse)?;
        Ok(self.frame_info.is_some())
    }

    fn load_next_frame(&mut self, pulse: Option<&dyn zencodec::Pulse>) -> crate::PipeResult<()> {
        let frame = self
            .decoder
            .render_next_frame_owned(pulse)
            .map_err(codec_failure)?;

        match frame {
            Some(owned) => {
                let pixels = owned.pixels();
                let w = pixels.width();
                let h = pixels.height();
                let fmt = pixels.format().clone();

                self.width = w;
                self.height = h;
                self.stride = crate::format::aligned_stride(&fmt, w);
                self.format = fmt;
                self.strip_height = 16.min(h);

                // Copy frame data into our buffer. Decoders may yield tightly
                // packed rows (shorter than SIMD-aligned stride on odd widths),
                // so copy only the valid row bytes and zero any trailing padding.
                let total = self.stride * h as usize;
                self.data.resize(total, 0);
                for r in 0..h {
                    let src_row = pixels.row(r);
                    let dst_start = r as usize * self.stride;
                    let row_bytes = src_row.len().min(self.stride);
                    self.data[dst_start..dst_start + row_bytes]
                        .copy_from_slice(&src_row[..row_bytes]);
                    if row_bytes < self.stride {
                        self.data[dst_start + row_bytes..dst_start + self.stride].fill(0);
                    }
                }

                self.y = 0;
                self.frame_info = Some(FrameInfo {
                    index: owned.frame_index(),
                    duration: owned.duration(),
                });
            }
            None => {
                self.done = true;
                self.frame_info = None;
                self.data.clear();
            }
        }

        Ok(())
    }
}

impl Source for FrameSource {
    fn next(&mut self) -> crate::PipeResult<Option<Strip<'_>>> {
        use crate::strip::BufferResultExt as _;
        if self.frame_info.is_none() || self.y >= self.height {
            return Ok(None);
        }

        let rows = self.strip_height.min(self.height - self.y);
        let start = self.y as usize * self.stride;
        let end = start + rows as usize * self.stride;

        self.y += rows;

        Ok(Some(
            Strip::new(
                &self.data[start..end],
                self.width,
                rows,
                self.stride,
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

// =========================================================================
// FrameSink — wraps DynAnimationFrameEncoder
// =========================================================================

/// A [`Sink`](crate::Sink) that accumulates one frame's strips, then pushes
/// the complete frame to a [`DynAnimationFrameEncoder`].
///
/// Call [`finish_frame()`](Self::finish_frame) after pipeline execution to
/// push the accumulated frame with its duration. Call [`finish()`](Self::finish_animation)
/// after all frames to finalize the encoded output.
pub struct FrameSink {
    encoder: Option<Box<dyn DynAnimationFrameEncoder>>,
    output: Option<EncodeOutput>,
    /// Accumulated pixel data for the current frame.
    frame_buf: Vec<u8>,
    /// Expected frame dimensions.
    width: u32,
    height: u32,
    /// Rows accumulated so far.
    rows_accumulated: u32,
    /// Pixel format of the current frame.
    format: PixelFormat,
}

impl FrameSink {
    /// Create a frame sink wrapping an animation encoder.
    ///
    /// `width` and `height` are the canvas dimensions for the animation.
    /// `format` is the pixel format that strips will arrive in (typically RGBA8_SRGB).
    pub fn new(
        encoder: Box<dyn DynAnimationFrameEncoder>,
        width: u32,
        height: u32,
        format: PixelFormat,
    ) -> Self {
        let stride = crate::format::aligned_stride(&format, width);
        // Saturating fallback for the infallible-`new` ABI: try checked,
        // and on overflow fall through to a zero-length buffer that the
        // first frame copy will explicitly reject. New code should prefer
        // the fallible variant.
        let total = crate::limits::checked_stride_buffer(stride, height).unwrap_or(0);
        Self {
            encoder: Some(encoder),
            output: None,
            frame_buf: vec![0u8; total],
            width,
            height,
            rows_accumulated: 0,
            format,
        }
    }

    /// Reset for a new frame (clears accumulated pixel data).
    pub fn begin_frame(&mut self) {
        self.rows_accumulated = 0;
    }

    /// Push the accumulated frame to the encoder with the given duration.
    ///
    /// Must be called after all strips for one frame have been consumed
    /// via the `Sink` trait.
    pub fn finish_frame(
        &mut self,
        duration: zencodec::animation::FrameDuration,
    ) -> crate::PipeResult<()> {
        self.finish_frame_with_pulse(duration, None)
    }

    /// Encode the accumulated frame with an optional borrowed control.
    /// An error can follow native encoder effects; it is not a retry guarantee.
    pub fn finish_frame_with_pulse(
        &mut self,
        duration: zencodec::animation::FrameDuration,
        pulse: Option<&dyn zencodec::Pulse>,
    ) -> crate::PipeResult<()> {
        check_pulse(pulse)?;
        let encoder = self
            .encoder
            .as_mut()
            .ok_or_else(|| at!(PipeError::Op("encoder already finished".to_string())))?;

        let stride = crate::format::aligned_stride(&self.format, self.width);
        let total = stride * self.rows_accumulated as usize;

        let pixels = PixelView::new(
            &self.frame_buf[..total],
            self.width,
            self.rows_accumulated,
            stride,
            &self.format,
        )
        .map_err(|e| {
            at!(PipeError::Op(alloc::format!(
                "PixelView construction failed: {e}"
            )))
        })?;

        let _ = encoder
            .push_frame(pixels, duration, pulse)
            .map_err(codec_failure)?;

        self.rows_accumulated = 0;
        Ok(())
    }

    /// Finalize the animation and return the encoded output.
    pub fn finish_animation(self) -> crate::PipeResult<EncodeOutput> {
        self.finish_animation_with_pulse(None)
    }

    /// Finish the native encoder with an optional borrowed control.
    pub fn finish_animation_with_pulse(
        mut self,
        pulse: Option<&dyn zencodec::Pulse>,
    ) -> crate::PipeResult<EncodeOutput> {
        check_pulse(pulse)?;
        let encoder = self
            .encoder
            .take()
            .ok_or_else(|| at!(PipeError::Op("encoder already finished".to_string())))?;

        encoder.finish(pulse).map_err(codec_failure)
    }

    /// Take the encoded output (if finish_animation was called via trait).
    pub fn take_output(&mut self) -> Option<EncodeOutput> {
        self.output.take()
    }
}

impl crate::Sink for FrameSink {
    fn consume(&mut self, strip: &Strip<'_>) -> crate::PipeResult<()> {
        if *strip.format() != self.format {
            return Err(at!(PipeError::FormatMismatch {
                expected: Box::new(self.format.clone()),
                got: Box::new(strip.format().clone()),
            }));
        }
        if strip.width() != self.width {
            return Err(at!(PipeError::DimensionMismatch(alloc::format!(
                "frame sink is {} pixels wide, strip is {}",
                self.width,
                strip.width()
            ))));
        }
        let stride = crate::format::aligned_stride(&self.format, self.width);
        for r in 0..strip.height() {
            if self.rows_accumulated >= self.height {
                return Err(at!(PipeError::DimensionMismatch(alloc::format!(
                    "frame sink received more than {} rows",
                    self.height
                ))));
            }
            let src_row = strip.row(r);
            let dst_start = self.rows_accumulated as usize * stride;
            let row_bytes = src_row.len().min(stride);
            self.frame_buf[dst_start..dst_start + row_bytes].copy_from_slice(&src_row[..row_bytes]);
            if row_bytes < stride {
                self.frame_buf[dst_start + row_bytes..dst_start + stride].fill(0);
            }
            self.rows_accumulated += 1;
        }
        Ok(())
    }

    fn finish(&mut self) -> crate::PipeResult<()> {
        // No-op: frame completion is handled by finish_frame().
        // Animation finalization is handled by finish_animation().
        Ok(())
    }
}

// =========================================================================
// transcode() — high-level animation transcoding
// =========================================================================

/// Transcode an animation: decode each frame, process it through a
/// caller-built pipeline, and encode into the output format.
///
/// `build_pipeline` is called once per frame with:
/// - `Box<dyn Source>` — the decoded frame as a source of strips
/// - `u32` — the frame index (0-based)
///
/// It must return a `Box<dyn Source>` that will be drained into the encoder.
///
/// # Example
///
/// ```ignore
/// let output = transcode(
///     gif_decoder,
///     webp_encoder,
///     200, 200,          // output canvas dimensions
///     format::RGBA8_SRGB,
///     |frame_src, _idx| {
///         // Resize each frame to 200×200
///         let mut g = PipelineGraph::new();
///         // ... build graph ...
///         g.compile(sources)
///     },
/// )?;
/// ```
pub fn transcode(
    decoder: Box<dyn DynAnimationFrameDecoder>,
    encoder: Box<dyn DynAnimationFrameEncoder>,
    out_width: u32,
    out_height: u32,
    out_format: PixelFormat,
    build_pipeline: impl FnMut(Box<dyn Source>, u32) -> crate::PipeResult<Box<dyn Source>>,
) -> crate::PipeResult<EncodeOutput> {
    transcode_with_pulse_and_limits(
        decoder,
        encoder,
        out_width,
        out_height,
        out_format,
        build_pipeline,
        None,
        None,
    )
}

/// Like [`transcode`], forwarding an optional Pulse into native frame operations
/// and the per-frame pipeline. No control is converted to a cancellation-only view.
/// `None` adds no per-call control; decoder/encoder job controls remain active.
pub fn transcode_with_pulse(
    decoder: Box<dyn DynAnimationFrameDecoder>,
    encoder: Box<dyn DynAnimationFrameEncoder>,
    out_width: u32,
    out_height: u32,
    out_format: PixelFormat,
    build_pipeline: impl FnMut(Box<dyn Source>, u32) -> crate::PipeResult<Box<dyn Source>>,
    pulse: Option<&dyn zencodec::Pulse>,
) -> crate::PipeResult<EncodeOutput> {
    transcode_with_pulse_and_limits(
        decoder,
        encoder,
        out_width,
        out_height,
        out_format,
        build_pipeline,
        pulse,
        None,
    )
}

/// A frame's pipeline delivering the sink's pixel format. Decoders may render
/// frames in another layout (zenwebp renders an opaque animation as RGB8), so a
/// differing format is converted, or refused when no conversion exists.
fn in_format(pipeline: Box<dyn Source>, format: PixelFormat) -> crate::PipeResult<Box<dyn Source>> {
    let from = pipeline.format();
    if from == format {
        return Ok(pipeline);
    }
    let convert =
        crate::ops::RowConverterOp::new(from.clone(), format.clone()).ok_or_else(|| {
            at!(PipeError::FormatMismatch {
                expected: Box::new(format),
                got: Box::new(from),
            })
        })?;
    Ok(Box::new(
        crate::sources::TransformSource::new(pipeline).push(convert),
    ))
}

/// A frame codec's failure: its stop as [`PipeError::Stopped`], limit
/// exceedance as [`PipeError::LimitExceeded`], anything else as [`PipeError::Op`].
fn codec_failure(e: zencodec::decode::BoxedError) -> whereat::At<PipeError> {
    if let Some(reason) = crate::error::codec_stop_reason(&*e) {
        at!(PipeError::Stopped(reason))
    } else if zencodec::find_cause::<zencodec::LimitExceeded>(&*e).is_some() {
        at!(PipeError::LimitExceeded(e.to_string()))
    } else {
        at!(PipeError::Op(e.to_string()))
    }
}

/// Full transcode entry point with cancellation and per-iteration frame-
/// count enforcement (audit H8: decoders that lazily report `frame_count`
/// can otherwise bypass the up-front `Limits::max_frames` check).
#[allow(clippy::too_many_arguments)] // public API; regrouping params is a break
pub fn transcode_with_pulse_and_limits(
    decoder: Box<dyn DynAnimationFrameDecoder>,
    encoder: Box<dyn DynAnimationFrameEncoder>,
    out_width: u32,
    out_height: u32,
    out_format: PixelFormat,
    mut build_pipeline: impl FnMut(Box<dyn Source>, u32) -> crate::PipeResult<Box<dyn Source>>,
    pulse: Option<&dyn zencodec::Pulse>,
    max_frames: Option<u32>,
) -> crate::PipeResult<EncodeOutput> {
    check_pulse(pulse)?;
    let mut frame_source = FrameSource::new_with_pulse(decoder, pulse)?;
    let mut frame_sink = FrameSink::new(encoder, out_width, out_height, out_format.clone());

    let mut frames_seen: u32 = 0;
    while let Some(info) = frame_source.frame_info() {
        check_pulse(pulse)?;

        // Per-iteration max_frames check — covers the case where the
        // decoder's `frame_count()` returned `None` so the up-front check
        // in `job::run` was skipped.
        if let Some(max) = max_frames
            && frames_seen >= max
        {
            return Err(at!(PipeError::LimitExceeded(alloc::format!(
                "animation frame count exceeds max {max}"
            ))));
        }
        frames_seen = frames_seen.saturating_add(1);

        // Build per-frame pipeline.
        // We need to give the pipeline a Source. Since FrameSource holds the
        // current frame data, we create a MemSource from its current state.
        let frame_data = frame_source.data.clone();
        let w = frame_source.width;
        let h = frame_source.height;
        let fmt = frame_source.format.clone();
        let mem = crate::sources::MaterializedSource::from_data(frame_data, w, h, fmt);

        let mut pipeline = in_format(
            build_pipeline(Box::new(mem), info.index)?,
            out_format.clone(),
        )?;

        // Drain pipeline into frame sink.
        frame_sink.begin_frame();
        crate::execute_with_pulse(pipeline.as_mut(), &mut frame_sink, pulse)?;
        frame_sink.finish_frame_with_pulse(info.duration, pulse)?;

        // Advance to next frame.
        if !frame_source.advance_frame_with_pulse(pulse)? {
            break;
        }
    }

    frame_sink.finish_animation_with_pulse(pulse)
}

fn check_pulse(pulse: Option<&dyn zencodec::Pulse>) -> crate::PipeResult<()> {
    pulse
        .unwrap_or(&zencodec::NoPulse)
        .check()
        .map_err(|r| at!(PipeError::Stopped(r)))
}

#[cfg(test)]
mod tests {
    use super::*;
    use zencodec::decode::{AnimationFrame, OwnedAnimationFrame};
    use zenpixels::PixelBuf;

    struct TightFrameDecoder {
        info: zencodec::ImageInfo,
        frames: Vec<(PixelBuf, u32)>,
        index: usize,
    }

    impl DynAnimationFrameDecoder for TightFrameDecoder {
        fn as_any(&self) -> &dyn core::any::Any {
            self
        }
        fn as_any_mut(&mut self) -> &mut dyn core::any::Any {
            self
        }
        fn into_any(self: Box<Self>) -> Box<dyn core::any::Any> {
            self
        }
        fn info(&self) -> &zencodec::ImageInfo {
            &self.info
        }
        fn frame_count(&self) -> Option<u32> {
            Some(self.frames.len() as u32)
        }
        fn loop_count(&self) -> Option<u32> {
            Some(0)
        }
        fn render_next_frame(
            &mut self,
            _pulse: Option<&dyn zencodec::Pulse>,
        ) -> Result<Option<AnimationFrame<'_>>, zencodec::decode::BoxedError> {
            Ok(None)
        }
        fn render_next_frame_owned(
            &mut self,
            _pulse: Option<&dyn zencodec::Pulse>,
        ) -> Result<Option<OwnedAnimationFrame>, zencodec::decode::BoxedError> {
            if self.index >= self.frames.len() {
                return Ok(None);
            }
            let idx = self.index as u32;
            self.index += 1;
            let (buf, dur) = self.frames[idx as usize].clone();
            Ok(Some(OwnedAnimationFrame::new(buf, dur, idx)))
        }
        fn render_next_frame_to_sink(
            &mut self,
            _pulse: Option<&dyn zencodec::Pulse>,
            _sink: &mut dyn zencodec::decode::DecodeRowSink,
        ) -> Result<Option<zencodec::decode::OutputInfo>, zencodec::decode::BoxedError> {
            Ok(None)
        }
    }

    #[test]
    fn frame_source_handles_odd_width_tight_rows_without_panicking() {
        let formats = [
            PixelFormat::RGB8_SRGB,
            PixelFormat::RGB16_SRGB,
            PixelFormat::GRAY8_SRGB,
        ];
        for fmt in formats {
            let (w, h) = (19u32, 23u32);
            let bpp = fmt.layout().bytes_per_pixel();
            let row_bytes = w as usize * bpp;
            let mut bytes = vec![0u8; row_bytes * h as usize];
            for (i, b) in bytes.iter_mut().enumerate() {
                *b = ((i * 31 + 7) % 251) as u8;
            }
            let buf = PixelBuf::from_bytes(bytes.clone(), w, h, fmt.clone()).unwrap();
            let info = zencodec::ImageInfo::new(w, h, zencodec::ImageFormat::Gif);
            let dec = TightFrameDecoder {
                info,
                frames: vec![(buf, 40)],
                index: 0,
            };
            let mut src = FrameSource::new(Box::new(dec)).unwrap();
            assert_eq!(src.width(), w);
            assert_eq!(src.height(), h);
            assert_eq!(src.format(), fmt);
            let mut collected = Vec::new();
            while let Some(strip) = src.next().unwrap() {
                for r in 0..strip.height() {
                    collected.extend_from_slice(&strip.row(r)[..row_bytes]);
                }
            }
            assert_eq!(collected, bytes, "pixel mismatch for {fmt:?}");
        }
    }
}
