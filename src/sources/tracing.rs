//! Identity passthrough Source that records pipeline metadata, optionally
//! dumps pixel data, and measures per-node execution timing.

use alloc::boxed::Box;
use alloc::vec::Vec;
#[cfg(feature = "std")]
use std::sync::PoisonError;

use crate::Source;
#[allow(unused_imports)]
use whereat::at;

use crate::format::PixelFormat;
use crate::strip::{Strip, StripBuf};
use crate::trace::TraceEntry;

/// Identity passthrough Source that records metadata at a pipeline node boundary.
///
/// When pixel dump is enabled, accumulates all rows and writes on completion.
/// When timing is enabled, measures cumulative upstream pull duration.
/// The output is always identical to the input — this is a pure observer.
pub struct TracingSource {
    upstream: Box<dyn Source>,
    buf: StripBuf,
    /// Accumulated pixel data for dump (only allocated when dump is active).
    #[cfg(feature = "std")]
    dump_buf: Option<Vec<u8>>,
    #[cfg(feature = "std")]
    dump_path: Option<std::path::PathBuf>,
    /// Shared timing data (populated during execution, readable after).
    #[cfg(feature = "std")]
    timing: Option<alloc::sync::Arc<std::sync::Mutex<crate::trace::NodeTiming>>>,
    /// Record a `StripEvent` per pull into `timing.strips` (zenpipe#8).
    #[cfg(feature = "std")]
    strip_events: bool,
    /// Memory-timeline accounting for this node (zenpipe#8).
    #[cfg(feature = "std")]
    memory: Option<MemoryAccount>,
    format: PixelFormat,
    width: u32,
    height: u32,
}

/// What this node charges to the shared [`MemoryLedger`](crate::trace::MemoryLedger).
#[cfg(feature = "std")]
struct MemoryAccount {
    ledger: alloc::sync::Arc<std::sync::Mutex<crate::trace::MemoryLedger>>,
    /// `[order] Name` label for events.
    label: alloc::string::String,
    /// Full input frame a materializing node holds (0 for streaming nodes).
    materialize_bytes: u64,
    /// `WxH FMT` of the input, for the materialize event text.
    input_desc: alloc::string::String,
    /// Output strip buffer, charged at the first pull (rows × width × bpp).
    strip_bytes: u64,
    charged: bool,
}

impl TracingSource {
    /// Wrap a source with tracing. The `entry` is already recorded in the trace.
    pub fn new(
        upstream: Box<dyn Source>,
        _entry: &TraceEntry,
        #[cfg(feature = "std")] dump_path: Option<std::path::PathBuf>,
    ) -> Self {
        let width = upstream.width();
        let height = upstream.height();
        let format = upstream.format();
        let buf = StripBuf::new(width, 16u32.min(height), format.clone());
        #[cfg(feature = "std")]
        let bpp = format.layout().bytes_per_pixel();

        Self {
            upstream,
            buf,
            #[cfg(feature = "std")]
            dump_buf: if dump_path.is_some() {
                Some(Vec::with_capacity(width as usize * height as usize * bpp))
            } else {
                None
            },
            #[cfg(feature = "std")]
            dump_path,
            #[cfg(feature = "std")]
            timing: None,
            #[cfg(feature = "std")]
            strip_events: false,
            #[cfg(feature = "std")]
            memory: None,
            format,
            width,
            height,
        }
    }

    /// Account this node's buffers on the shared memory ledger (zenpipe#8):
    /// `materialize_bytes` (the full input frame, for materializing nodes)
    /// plus the output strip buffer, charged at the first pull and released
    /// at EOF.
    #[cfg(feature = "std")]
    pub fn with_memory(
        mut self,
        ledger: alloc::sync::Arc<std::sync::Mutex<crate::trace::MemoryLedger>>,
        label: alloc::string::String,
        materialize_bytes: u64,
        input_desc: alloc::string::String,
    ) -> Self {
        self.memory = Some(MemoryAccount {
            ledger,
            label,
            materialize_bytes,
            input_desc,
            strip_bytes: 0,
            charged: false,
        });
        self
    }

    /// Enable timing measurement with a shared timing handle.
    #[cfg(feature = "std")]
    pub fn with_timing(
        mut self,
        timing: alloc::sync::Arc<std::sync::Mutex<crate::trace::NodeTiming>>,
    ) -> Self {
        self.timing = Some(timing);
        self
    }

    /// Record per-strip events into the timing handle (needs `with_timing`).
    #[cfg(feature = "std")]
    pub fn with_strip_events(mut self, enabled: bool) -> Self {
        self.strip_events = enabled;
        self
    }
}

impl Source for TracingSource {
    fn next(&mut self) -> crate::PipeResult<Option<Strip<'_>>> {
        // Measure upstream pull time if timing is enabled.
        #[cfg(feature = "std")]
        let start = self.timing.as_ref().map(|_| std::time::Instant::now());

        let upstream_strip = self.upstream.next()?;

        match upstream_strip {
            Some(strip) => {
                let rows = strip.height();
                let stride = strip.as_strided().unwrap().1;
                let data = strip.as_strided().unwrap().0;
                let bpp = self.format.layout().bytes_per_pixel();

                // Record timing.
                #[cfg(feature = "std")]
                if let (Some(timing_arc), Some(start)) = (&self.timing, start) {
                    let elapsed = start.elapsed();
                    let bytes =
                        (u64::from(self.width) * u64::from(rows)).saturating_mul(bpp as u64);
                    let mut t = timing_arc.lock().unwrap_or_else(PoisonError::into_inner);
                    // Commit the event before advancing its counters. Saturation keeps
                    // timing arithmetic from interrupting the update.
                    if self.strip_events {
                        let strip_num = t.strip_count;
                        t.strips.push(crate::trace::StripEvent {
                            strip_num,
                            rows,
                            duration: elapsed,
                            bytes,
                        });
                    }
                    t.total_duration = t.total_duration.saturating_add(elapsed);
                    t.strip_count = t.strip_count.saturating_add(1);
                    t.bytes_processed = t.bytes_processed.saturating_add(bytes);
                }

                // Memory timeline: charge this node's buffers on the first
                // pull (the materialized frame exists by the time the first
                // strip comes back; the strip buffer is sized from it).
                #[cfg(feature = "std")]
                if let Some(acct) = self.memory.as_mut()
                    && !acct.charged
                {
                    let strip_bytes =
                        (u64::from(self.width) * u64::from(rows)).saturating_mul(bpp as u64);
                    let strip =
                        alloc::format!("+strip {} {}x{} rows", acct.label, self.width, rows);
                    let materialize = (acct.materialize_bytes > 0)
                        .then(|| alloc::format!("+materialize {} {}", acct.label, acct.input_desc));
                    let mut ledger = acct.ledger.lock().unwrap_or_else(PoisonError::into_inner);
                    ledger.reserve_snapshots(1 + usize::from(materialize.is_some()));
                    if let Some(event) = materialize {
                        ledger.allocate(acct.materialize_bytes, event);
                    }
                    ledger.allocate(strip_bytes, strip);
                    acct.strip_bytes = strip_bytes;
                    acct.charged = true;
                }

                // Accumulate for dump if active.
                #[cfg(feature = "std")]
                if let Some(ref mut dump) = self.dump_buf {
                    dump.extend_from_slice(data);
                }

                // Copy to our buffer for re-emission (row by row).
                self.buf.reset();
                self.buf.reconfigure(self.width, rows, self.format.clone());
                for r in 0..rows {
                    let row_start = r as usize * stride;
                    let row_end = row_start + self.width as usize * bpp;
                    if row_end <= data.len() {
                        self.buf.push_row(&data[row_start..row_end]);
                    }
                }

                Ok(Some(self.buf.as_strip()))
            }
            None => {
                // Record final timing for the EOF pull.
                #[cfg(feature = "std")]
                if let (Some(timing_arc), Some(start)) = (&self.timing, start) {
                    let mut t = timing_arc.lock().unwrap_or_else(PoisonError::into_inner);
                    t.total_duration = t.total_duration.saturating_add(start.elapsed());
                }

                // Memory timeline: this node's buffers are done.
                #[cfg(feature = "std")]
                self.release_memory();

                // Pipeline exhausted — write dump if active.
                #[cfg(feature = "std")]
                self.write_dump();

                Ok(None)
            }
        }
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

#[cfg(feature = "std")]
impl TracingSource {
    fn write_dump(&mut self) {
        let Some(ref path) = self.dump_path else {
            return;
        };
        let Some(ref data) = self.dump_buf else {
            return;
        };
        if data.is_empty() {
            return;
        }

        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }

        let bpp = self.format.layout().bytes_per_pixel();
        let stride = self.width as usize * bpp;
        let actual_rows = data.len() / stride.max(1);

        let meta = format!(
            "{}x{} {} rows={} format={:?}\n",
            self.width, self.height, bpp, actual_rows, self.format
        );
        let meta_path = path.with_extension("meta.txt");
        let _ = std::fs::write(&meta_path, meta);
        let _ = std::fs::write(path, data);

        eprintln!("[trace] wrote {} bytes to {}", data.len(), path.display());
    }
}

#[cfg(feature = "std")]
impl TracingSource {
    /// Release this node's accounted buffers — at its EOF pull, or when the
    /// pipeline is dropped if the consumer stopped pulling before EOF (a
    /// resize knows its input height and never asks for the strip after
    /// the last row).
    fn release_memory(&mut self) {
        if let Some(acct) = self.memory.as_mut()
            && acct.charged
        {
            let strip = alloc::format!("-strip {}", acct.label);
            let materialize =
                (acct.materialize_bytes > 0).then(|| alloc::format!("-materialize {}", acct.label));
            let mut ledger = acct.ledger.lock().unwrap_or_else(PoisonError::into_inner);
            ledger.reserve_snapshots(1 + usize::from(materialize.is_some()));
            ledger.release(acct.strip_bytes, strip);
            if let Some(event) = materialize {
                ledger.release(acct.materialize_bytes, event);
            }
            acct.charged = false;
        }
    }
}

#[cfg(feature = "std")]
impl Drop for TracingSource {
    fn drop(&mut self) {
        self.write_dump();
        self.release_memory();
    }
}
