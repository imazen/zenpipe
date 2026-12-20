//! Unified canonical `PipelineRuntime` executing validated 10-node [`Graph`](crate::canonical::Graph)s
//! over one `Arc<zencodecs::Engine>` and explicit [`HostServices`].
//!
//! Supports:
//! - Still & animated image DAGs (including Display P3 / BT.2020 `zenfilters::recipe`,
//!   full `zenlayout::Layout` crop + resize + pad execution, W3C Porter-Duff linear
//!   compositing, `Preserve` vs `PreserveBytes`, `Coding::Verify`, and provider swapping
//!   via `Routing`),
//! - Video -> still poster extraction by presentation index or rational presentation timestamp
//!   (MP4, WebM, IVF × AV1, VP8, VP9),
//! - Video -> video streaming transcode (`MediaPump` when pixel-untouched, or per-frame
//!   geometry/filter -> `encode_frames_to_video` when transformed, preserving track & timing
//!   policies),
//! - Encoded & raw Animation -> video (enforcing explicit `LoopPolicy` & `TimingPolicy`),
//! - Video -> animation (enforcing explicit `TrackPolicy`, `LoopPolicy`, `TimingPolicy`, and
//!   workspace admission).

use alloc::borrow::Cow;
use alloc::collections::BTreeMap;
use alloc::format;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::num::NonZeroU32;

use whereat::at;
use zencodec::advanced::{ImageDecodeRole, ImageEncodeRole};
use zencodec::encode::Fidelity;
#[cfg(feature = "media")]
use zencodec::time::Timestamp;
use zencodec::time::{FrameDuration, TimeBase};
use zencodec::{ImageFormat, Metadata, ResourceLimits, SharedPulse};
use zencodecs::Stop;
#[cfg(feature = "media")]
use zencodecs::engine::TargetFormat;
use zencodecs::engine::{
    Coding, DecodeNeeds, Engine, EngineError, LoopCount, LoopPolicy, MediaKind, Metric,
    MetricTarget, QualityLevel, RouteReport, Run, SequencePolicy, TimingPolicy, WorkspacePolicy,
};
use zenlayout::{CanvasColor, Orientation, OrientationExt, Rect, Size};
use zenpixels::{AlphaMode, ColorSpace, PixelBuf, PixelFormat, PixelView, Primaries, SampleLayout};
#[cfg(feature = "std")]
use zenpixels::{DiffuseWhite, SignalRange, Transfer};
use zenpixels_convert::{ColorServices, ConvertPolicy, RowPlan};
use zenresize::{Filter as ResizeFilter, ResizeConfig};

#[cfg(feature = "media")]
use zencodec_media::registry::ContainerId;
#[cfg(feature = "media")]
use zencodec_media::track::{CodecId as MediaCodecId, TrackInfo};
#[cfg(feature = "media")]
use zencodecs::media::pump::{
    encode_frame_stream_to_video, encode_frames_to_video, extract_poster_from_bytes,
    transcode_media_bytes,
};
#[cfg(feature = "media")]
use zencodecs::media::route::validate_track_policy;
#[cfg(feature = "media")]
use zencodecs::media::select::{
    DecodeSelection, PresentationEntry, build_presentation_index, select_presentation_index,
};
#[cfg(feature = "media")]
use zencodecs::media::timeline::quantize_endpoints;

use crate::canonical::graph::{
    BlendKind, CanonicalJob, ColorIngestMode, CompositeOp, DecodeNodeOp, EncodeNodeOp,
    FilterNodeOp, GeometryOp, Graph, ImageOp, OutputOp, ResizeKernel, SlotName,
};
#[cfg(feature = "canonical-json")]
use crate::canonical::json::OutputV2;
use crate::error::{PipeError, PipeResult};

/// Host-supplied runtime policies and services attached to [`PipelineRuntime`].
#[derive(Clone, Default)]
pub struct HostServices {
    /// Ceiling resource limits (job limits may only tighten these).
    pub limits: Option<ResourceLimits>,
    /// Native workspace accounting policy (defaults to [`WorkspacePolicy::Strict`]).
    pub workspace_policy: WorkspacePolicy,
    /// Optional provider routing policy layered beneath `Engine::routing`.
    pub routing: Option<zencodecs::routing::Routing>,
    /// Optional per-runtime color services override.
    pub color_services: Option<ColorServices>,
    /// Optional bounded route trace capacity.
    pub trace_capacity: Option<NonZeroU32>,
}

impl HostServices {
    /// Construct strict default host services (`WorkspacePolicy::Strict`).
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set ceiling [`ResourceLimits`].
    #[must_use]
    pub fn with_limits(mut self, limits: ResourceLimits) -> Self {
        self.limits = Some(limits);
        self
    }

    /// Set [`WorkspacePolicy`] (`Strict` default; `BestEffort` opts into unknown native bounds).
    #[must_use]
    pub const fn with_workspace_policy(mut self, policy: WorkspacePolicy) -> Self {
        self.workspace_policy = policy;
        self
    }

    /// Set provider [`Routing`](zencodecs::routing::Routing).
    #[must_use]
    pub fn with_routing(mut self, routing: zencodecs::routing::Routing) -> Self {
        self.routing = Some(routing);
        self
    }

    /// Set explicit [`ColorServices`] override.
    #[must_use]
    pub fn with_color_services(mut self, services: ColorServices) -> Self {
        self.color_services = Some(services);
        self
    }

    /// Enable bounded route tracing with `capacity` events.
    #[must_use]
    pub const fn with_trace(mut self, capacity: NonZeroU32) -> Self {
        self.trace_capacity = Some(capacity);
        self
    }

    fn effective_limits(&self, engine: &Engine, job: &CanonicalJob) -> ResourceLimits {
        let mut lim = *engine.limits();
        if let Some(host) = self.limits {
            lim.max_width = min_opt_u32(lim.max_width, host.max_width);
            lim.max_height = min_opt_u32(lim.max_height, host.max_height);
            lim.max_pixels = min_opt_u64(lim.max_pixels, host.max_pixels);
            lim.max_input_bytes = min_opt_u64(lim.max_input_bytes, host.max_input_bytes);
            lim.max_output_bytes = min_opt_u64(lim.max_output_bytes, host.max_output_bytes);
            lim.max_memory_bytes = min_opt_u64(lim.max_memory_bytes, host.max_memory_bytes);
            lim.max_frames = min_opt_u32(lim.max_frames, host.max_frames);
        }
        if let Some(max_out) = job.max_output_bytes {
            lim.max_output_bytes = min_opt_u64(lim.max_output_bytes, Some(max_out));
        }
        if let Some(max_dim) = job.max_dimension {
            lim.max_width = min_opt_u32(lim.max_width, Some(max_dim));
            lim.max_height = min_opt_u32(lim.max_height, Some(max_dim));
        }
        lim
    }

    fn build_run_with_pulse<'a>(
        &'a self,
        engine: &Engine,
        job: &CanonicalJob,
        pulse: SharedPulse,
    ) -> Run<'a> {
        let lim = self.effective_limits(engine, job);
        self.build_run_with_limits_and_pulse(lim, pulse)
    }

    fn build_run_with_limits_and_pulse<'a>(
        &'a self,
        lim: ResourceLimits,
        pulse: SharedPulse,
    ) -> Run<'a> {
        let mut run = Run::new()
            .with_workspace_policy(self.workspace_policy)
            .with_limits(lim)
            .with_pulse(pulse);
        if let Some(ref routing) = self.routing {
            run = run.with_routing(routing);
        }
        if let Some(ref cs) = self.color_services {
            run = run.with_color_services(cs.clone());
        }
        if let Some(cap) = self.trace_capacity {
            run = run.with_trace(cap);
        }
        run
    }
}

fn min_opt_u32(a: Option<u32>, b: Option<u32>) -> Option<u32> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

fn min_opt_u64(a: Option<u64>, b: Option<u64>) -> Option<u64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.min(y)),
        (Some(x), None) | (None, Some(x)) => Some(x),
        (None, None) => None,
    }
}

/// One bound input slot supplied to [`PipelineRuntime::prepare`].
#[derive(Clone)]
pub enum InputBinding<'io> {
    /// Encoded image, animation, or video container bytes.
    Bytes(&'io [u8]),
    /// Raw decoded still pixel view.
    Pixels(PixelView<'io>),
    /// Sequence of raw frames with exact rational durations and loop count.
    Frames {
        /// Ordered presentation frames.
        frames: Vec<(PixelView<'io>, FrameDuration)>,
        /// Source loop behavior.
        loops: LoopCount,
    },
}

/// Named input slot bindings for one canonical job execution.
#[derive(Clone, Default)]
pub struct Bindings<'io> {
    inputs: BTreeMap<SlotName, InputBinding<'io>>,
}

impl<'io> Bindings<'io> {
    /// Construct empty bindings.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    fn insert_unique(mut self, slot: &str, binding: InputBinding<'io>) -> PipeResult<Self> {
        let key = SlotName::new(slot).map_err(|e| at!(PipeError::Op(e.to_string())))?;
        if self.inputs.contains_key(&key) {
            return Err(at!(PipeError::Op(format!(
                "duplicate input binding for slot '{}'",
                key.as_str()
            ))));
        }
        self.inputs.insert(key, binding);
        Ok(self)
    }

    /// Bind encoded bytes to `slot` (rejects duplicate bindings for the same slot).
    pub fn with_bytes(self, slot: &str, bytes: &'io [u8]) -> PipeResult<Self> {
        self.insert_unique(slot, InputBinding::Bytes(bytes))
    }

    /// Bind raw pixels to `slot` (rejects duplicate bindings for the same slot).
    pub fn with_pixels(self, slot: &str, pixels: PixelView<'io>) -> PipeResult<Self> {
        self.insert_unique(slot, InputBinding::Pixels(pixels))
    }

    /// Bind an in-memory sequence of frames with rational durations to `slot`.
    pub fn with_frames(
        self,
        slot: &str,
        frames: Vec<(PixelView<'io>, FrameDuration)>,
        loops: LoopCount,
    ) -> PipeResult<Self> {
        self.insert_unique(slot, InputBinding::Frames { frames, loops })
    }
}

/// Pre-execution binding and static-limit summary returned by [`PreparedJob::admission`].
///
/// Summarizes graph shape, bound slots, and input footprints validated at [`PipelineRuntime::prepare`].
/// Provider workspace bounds and dynamic pixel/output limits are enforced during [`PreparedJob::run`].
#[derive(Clone, Debug)]
pub struct AdmissionReport {
    /// Total image nodes in the validated graph.
    pub node_count: usize,
    /// Total terminal outputs in the validated graph.
    pub output_count: usize,
    /// Bound input slot names.
    pub input_slots: Vec<SlotName>,
    /// Declared output slot names.
    pub output_slots: Vec<SlotName>,
    /// Conservative input byte footprint.
    pub input_bytes: u64,
    /// Non-fatal planning advisories.
    pub warnings: Vec<String>,
}

/// One completed output artifact produced by [`PreparedJob::run`].
#[derive(Clone, Debug)]
pub struct OutputArtifact {
    /// Output slot name.
    pub slot: SlotName,
    /// Media kind (`"still"`, `"animation"`, `"video"`, `"pixels"`).
    pub kind: &'static str,
    /// MIME type (`"image/jpeg"`, `"video/mp4"`, `"video/webm"`, etc.).
    pub mime: String,
    /// Encoded bytes (empty for `kind == "pixels"`).
    pub bytes: Vec<u8>,
    /// Raw pixels (present when `kind == "pixels"`).
    pub pixels: Option<PixelBuf>,
    /// Output width in pixels.
    pub width: u32,
    /// Output height in pixels.
    pub height: u32,
    /// Frame count if sequence/video.
    pub frames: Option<u64>,
    /// Selected video codec token (`"av1"`, `"vp8"`, `"vp9"`) when `kind == "video"`.
    pub video_codec: Option<String>,
    /// Full provider/color/workspace route report from `zencodecs::Engine`.
    pub report: RouteReport,
}

/// Aggregated outputs and warnings from one canonical job run.
#[derive(Clone, Debug)]
pub struct JobResult {
    /// Completed output artifacts in graph declaration order.
    pub outputs: Vec<OutputArtifact>,
    /// Non-fatal diagnostics.
    pub warnings: Vec<String>,
}

impl JobResult {
    /// Look up one output artifact by slot name.
    #[must_use]
    pub fn artifact(&self, slot: &str) -> Option<&OutputArtifact> {
        self.outputs.iter().find(|a| a.slot.as_str() == slot)
    }

    /// Build the canonical [`OutputV2`] modern wire response shared with `imageflow`.
    #[cfg(feature = "canonical-json")]
    #[must_use]
    pub fn output_v2(&self) -> OutputV2 {
        let outputs = self
            .outputs
            .iter()
            .map(|a| {
                let byte_len = if let Some(ref px) = a.pixels {
                    (px.as_view().row_bytes() as u64).saturating_mul(u64::from(px.height()))
                } else {
                    a.bytes.len() as u64
                };
                OutputV2::artifact_from_report(
                    a.slot.as_str().to_string(),
                    a.kind,
                    a.mime.clone(),
                    byte_len,
                    a.width,
                    a.height,
                    a.frames,
                    a.video_codec.clone(),
                    &a.report,
                )
            })
            .collect();
        OutputV2::new(outputs, self.warnings.clone())
    }
}

/// Authoritative runtime executing canonical 10-node pipelines over one shared `Engine`.
#[derive(Clone)]
pub struct PipelineRuntime {
    engine: Arc<Engine>,
    services: HostServices,
}

impl PipelineRuntime {
    /// Construct a [`PipelineRuntime`] bound to one immutable [`Engine`] and [`HostServices`].
    #[must_use]
    pub fn new(engine: Arc<Engine>, services: HostServices) -> Self {
        Self { engine, services }
    }

    /// Borrow the underlying [`Engine`].
    #[must_use]
    pub const fn engine(&self) -> &Arc<Engine> {
        &self.engine
    }

    /// Borrow the runtime's [`HostServices`].
    #[must_use]
    pub const fn services(&self) -> &HostServices {
        &self.services
    }

    /// Validate bindings and static limits against `job`, compute an [`AdmissionReport`],
    /// and return a [`PreparedJob`].
    pub fn prepare<'io>(
        &self,
        job: &CanonicalJob,
        bindings: Bindings<'io>,
    ) -> PipeResult<PreparedJob<'io>> {
        let graph = job.graph();
        let limits = self.services.effective_limits(&self.engine, job);
        let mut input_bytes = 0u64;
        let mut input_slots = Vec::new();
        for slot in graph.input_slots() {
            let binding = bindings.inputs.get(slot).ok_or_else(|| {
                at!(PipeError::Op(format!(
                    "missing required input binding for slot '{}'",
                    slot.as_str()
                )))
            })?;
            match binding {
                InputBinding::Bytes(b) => {
                    if let Some(max_in) = limits.max_input_bytes
                        && (b.len() as u64) > max_in
                    {
                        return Err(at!(PipeError::LimitExceeded(format!(
                            "input slot '{}' length {} B exceeds max_input_bytes {max_in}",
                            slot.as_str(),
                            b.len()
                        ))));
                    }
                    input_bytes = input_bytes.saturating_add(b.len() as u64);
                }
                InputBinding::Pixels(v) => {
                    check_canvas_limits(
                        v.width(),
                        v.height(),
                        v.format().layout().bytes_per_pixel(),
                        &limits,
                    )?;
                    let sz = (v.row_bytes() as u64).saturating_mul(u64::from(v.height()));
                    input_bytes = input_bytes.saturating_add(sz);
                }
                InputBinding::Frames { frames, .. } => {
                    if let Some(max_f) = limits.max_frames
                        && frames.len() > max_f as usize
                    {
                        return Err(at!(PipeError::LimitExceeded(format!(
                            "input slot '{}' frame count {} exceeds max_frames {max_f}",
                            slot.as_str(),
                            frames.len()
                        ))));
                    }
                    for (v, _) in frames {
                        check_canvas_limits(
                            v.width(),
                            v.height(),
                            v.format().layout().bytes_per_pixel(),
                            &limits,
                        )?;
                        let sz = (v.row_bytes() as u64).saturating_mul(u64::from(v.height()));
                        input_bytes = input_bytes.saturating_add(sz);
                    }
                }
            }
            input_slots.push((*slot).clone());
        }
        let output_slots = graph.output_slots().into_iter().cloned().collect();
        let admission = AdmissionReport {
            node_count: graph.nodes().len(),
            output_count: graph.outputs().len(),
            input_slots,
            output_slots,
            input_bytes,
            warnings: job.diagnostics.clone(),
        };
        Ok(PreparedJob {
            engine: Arc::clone(&self.engine),
            services: self.services.clone(),
            job: job.clone(),
            bindings,
            admission,
        })
    }
}

/// Prepared, admitted canonical pipeline ready for execution.
pub struct PreparedJob<'io> {
    engine: Arc<Engine>,
    services: HostServices,
    job: CanonicalJob,
    bindings: Bindings<'io>,
    admission: AdmissionReport,
}

/// Cumulative live runtime pixel/workspace memory tracker enforcing `max_memory_bytes`
/// across ALL simultaneously retained node buffers and temporary operation scratch!
#[derive(Clone, Copy, Debug)]
struct LiveMemBudget {
    used: u64,
    limit: Option<u64>,
}

impl LiveMemBudget {
    const fn new(limits: &ResourceLimits) -> Self {
        Self {
            used: 0,
            limit: limits.max_memory_bytes,
        }
    }

    fn charge(&mut self, bytes: u64) -> PipeResult<()> {
        let next = self.used.checked_add(bytes).ok_or_else(|| {
            at!(PipeError::LimitExceeded(
                "cumulative runtime memory counter overflow".to_string()
            ))
        })?;
        if let Some(cap) = self.limit
            && next > cap
        {
            return Err(at!(PipeError::LimitExceeded(format!(
                "cumulative live runtime memory {next} B exceeds max_memory_bytes {cap}"
            ))));
        }
        self.used = next;
        Ok(())
    }

    fn check_transient(&self, extra_bytes: u64) -> PipeResult<()> {
        let peak = self.used.checked_add(extra_bytes).ok_or_else(|| {
            at!(PipeError::LimitExceeded(
                "peak transient runtime memory counter overflow".to_string()
            ))
        })?;
        if let Some(cap) = self.limit
            && peak > cap
        {
            return Err(at!(PipeError::LimitExceeded(format!(
                "peak runtime memory {peak} B exceeds max_memory_bytes {cap}"
            ))));
        }
        Ok(())
    }

    fn release(&mut self, bytes: u64) {
        self.used = self.used.saturating_sub(bytes);
    }

    fn remaining(&self) -> Option<u64> {
        self.limit.map(|cap| cap.saturating_sub(self.used))
    }

    fn limits_with_remaining(&self, base: &ResourceLimits) -> ResourceLimits {
        let mut lim = *base;
        if let Some(rem) = self.remaining() {
            lim.max_memory_bytes = Some(rem);
        }
        lim
    }
}

#[cfg(feature = "media")]
#[derive(Clone)]
enum DeferredVideoOp {
    ColorIngest {
        mode: ColorIngestMode,
        target: Option<ColorSpace>,
        strict_invalid_icc: bool,
    },
    ColorSpace(PixelFormat),
    ToneMap(zencodecs::engine::ToneMap),
    Geometry(GeometryOp),
    Filter(FilterNodeOp),
}

enum NodeValue<'io> {
    Still {
        pixels: PixelBuf,
        metadata: Metadata,
        source_format: Option<ImageFormat>,
        raw_bytes: Option<&'io [u8]>,
    },
    Sequence {
        frames: Vec<(PixelBuf, Option<FrameDuration>)>,
        loops: LoopCount,
        metadata: Metadata,
        source_format: Option<ImageFormat>,
        #[cfg(feature = "media")]
        source_tracks: Option<Vec<TrackInfo>>,
        #[cfg(feature = "media")]
        source_video_track_idx: Option<usize>,
    },
    #[cfg(feature = "media")]
    VideoStream {
        bytes: &'io [u8],
        #[allow(dead_code)]
        container: ContainerId,
        ops: Vec<DeferredVideoOp>,
    },
}

fn check_canvas_limits(w: u32, h: u32, bpp: usize, limits: &ResourceLimits) -> PipeResult<usize> {
    if w == 0 || h == 0 {
        return Err(at!(PipeError::DimensionMismatch(
            "image dimensions must be non-zero".to_string()
        )));
    }
    if let Some(mw) = limits.max_width
        && w > mw
    {
        return Err(at!(PipeError::LimitExceeded(format!(
            "width {w} exceeds max_width {mw}"
        ))));
    }
    if let Some(mh) = limits.max_height
        && h > mh
    {
        return Err(at!(PipeError::LimitExceeded(format!(
            "height {h} exceeds max_height {mh}"
        ))));
    }
    let pixels = u64::from(w).saturating_mul(u64::from(h));
    if let Some(mp) = limits.max_pixels
        && pixels > mp
    {
        return Err(at!(PipeError::LimitExceeded(format!(
            "pixel count {pixels} exceeds max_pixels {mp}"
        ))));
    }
    let stride = (w as usize).checked_mul(bpp).ok_or_else(|| {
        at!(PipeError::LimitExceeded(
            "row byte stride overflow".to_string()
        ))
    })?;
    let total = stride.checked_mul(h as usize).ok_or_else(|| {
        at!(PipeError::LimitExceeded(
            "pixel buffer byte size overflow".to_string()
        ))
    })?;
    if let Some(max_mem) = limits.max_memory_bytes
        && (total as u64) > max_mem
    {
        return Err(at!(PipeError::LimitExceeded(format!(
            "buffer allocation {total} B exceeds max_memory_bytes {max_mem}"
        ))));
    }
    Ok(total)
}

fn alloc_zeroed_checked(
    total: usize,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
) -> PipeResult<Vec<u8>> {
    if let Some(max_mem) = limits.max_memory_bytes
        && (total as u64) > max_mem
    {
        return Err(at!(PipeError::LimitExceeded(format!(
            "allocation {total} B exceeds max_memory_bytes {max_mem}"
        ))));
    }
    mem.charge(total as u64)?;
    let mut buf = Vec::new();
    buf.try_reserve_exact(total).map_err(|_| {
        at!(PipeError::LimitExceeded(
            "fallible buffer allocation failed".to_string()
        ))
    })?;
    buf.resize(total, 0u8);
    Ok(buf)
}

mod exec;
mod media_stream;
mod ops;
use media_stream::*;
use ops::*;
