//! Sans-I/O demand-driven media pump (`MediaPump` / `PreparedMediaTranscode`),
//! poster extraction, video transcode, and animation ↔ video bridge over one
//! [`Engine`](crate::engine::Engine) + [`JobResources`](zencodec::JobResources) chain.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::sync::atomic::{AtomicUsize, Ordering};

use whereat::{At, at};
use zencodec::decode::{BoxedError, Input, InputRequest};
use zencodec::encode::Fidelity;
use zencodec::plane::{PlanarLayout, PlaneBuf, PlaneView};
use zencodec::source::SourceAccess;
use zencodec::time::{FrameDuration, TimeBase, Timestamp};
use zencodec_media::adapt::{CaptureFrame, RenderFrame};
use zencodec_media::container::{
    DemuxEvent, DynDemuxer, DynMuxer, MuxFinish, MuxHint, PacketWrite,
};
use zencodec_media::frame::{
    ColorClaim, Frame, FrameGeometry, FrameInterpretation, FrameTiming, OwnedPlanes,
};
use zencodec_media::packet::Packet;
use zencodec_media::registry::{
    ContainerId, DemuxNeeds, LocalVideoDecoder, LocalVideoEncoder,
    TimingPolicy as MediaTimingPolicy, VideoDecodeNeeds, VideoEncodeNeeds,
};
use zencodec_media::session::{CodecConfig, Receive, SendStatus};
use zencodec_media::timeline::{TimingEvidence, TrimTreatment};
use zencodec_media::track::{CodecId as MediaCodecId, TrackInfo, TrackKind, VideoTrackInfo};
use zencodec_render::media::{VideoCapturePlan, VideoRenderPlan};
use zenpixels::sample::{ChromaSiting, ChromaSubsampling};
use zenpixels::{
    Cicp, PixelBuf, PixelFormat, PixelView, PixelViewMut, PlaneFormat, SampleType, StorageSample,
};
use zenpixels_convert::PlanarReconstructionOptions;

use crate::engine::{
    Coding, Completion, EffectiveRun, Encoded, Engine, EngineError, EngineResult, Failure,
    LoopCount, LoopPolicy, Metric, MetricTarget, OutputIntent, PublicationMode, QualityLevel,
    RouteKind, RouteReport, Run, SequencePolicy, Stage, TargetFormat, TimingPolicy,
};
use crate::media::publication::{PublicationBuffer, PublishedMedia, VerifiedCheck};
use crate::media::route::{
    select_demuxer, select_muxer, select_video_decoder, select_video_encoder,
    validate_container_codec_tuple, validate_track_policy,
};
use crate::media::select::{
    DecodeSelection, SeekMode, cmp_timestamp_exact, is_strictly_closer_to_target,
};
use crate::media::timeline::{
    MappedPresentation, TimelineBridge, normalize_loop_for_target, quantize_endpoints,
};

#[cfg(test)]
mod repack_tests;

static NEXT_PUMP_ID: AtomicUsize = AtomicUsize::new(1);

/// Opaque pump-scoped ticket tying a [`PumpEvent::NeedInput`] or [`PumpEvent::NeedWriter`]
/// request to its matching [`MediaPump::supply_input`] or [`MediaPump::confirm_written`] reply.
///
/// Tickets encode both the originating [`MediaPump`] identity and a monotonic non-wrapping
/// sequence number so tickets from concurrent pumps never alias.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct IoTicket(u64);

impl IoTicket {
    /// Inspect numeric ticket value (for diagnostics or FFI wire encoding).
    #[must_use]
    pub const fn raw(self) -> u64 {
        self.0
    }

    /// Reconstruct a ticket from a raw FFI wire value.
    #[must_use]
    pub const fn from_raw(raw: u64) -> Self {
        Self(raw)
    }
}

/// Output write offer emitted by [`MediaPump::advance`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteOffer<'a> {
    /// Append bytes sequentially at the current output end.
    Append(&'a [u8]),
    /// Patch bytes at an earlier seekable byte offset (only legal for seekable destinations).
    Patch {
        /// Byte offset from start of output stream.
        offset: u64,
        /// Exact replacement bytes.
        bytes: &'a [u8],
    },
}

/// Single step outcome from [`MediaPump::advance`].
#[derive(Debug)]
pub enum PumpEvent<'a> {
    /// Pump requires input bytes satisfying one of `requests` via [`MediaPump::supply_input`].
    NeedInput {
        /// Ticket that must be echoed back to `supply_input`.
        ticket: IoTicket,
        /// Byte span alternatives requested by the demuxer.
        requests: &'a [InputRequest],
    },
    /// Pump has encoded container bytes ready to write via [`MediaPump::confirm_written`].
    NeedWriter {
        /// Ticket that must be echoed back to `confirm_written`.
        ticket: IoTicket,
        /// Append chunk or seek-back patch offer.
        write: WriteOffer<'a>,
    },
    /// One frame/packet made measurable internal progress (caller may continue advancing).
    Presented,
    /// Pipeline drained cleanly and all container bytes/patches have been confirmed written.
    Finished,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PendingTicket {
    None,
    Input(IoTicket),
    WriteMuxAppend {
        ticket: IoTicket,
        offered_len: usize,
    },
    WriteTailAppend {
        ticket: IoTicket,
        offered_len: usize,
    },
    WriteVerifiedAppend {
        ticket: IoTicket,
        offered_len: usize,
    },
    WritePatch {
        ticket: IoTicket,
        offered_len: usize,
    },
}

/// Type alias matching the canonical architecture name.
pub type PreparedMediaTranscode = MediaPump;

/// Sans-I/O demand-driven media pump orchestrating `Demux -> VideoDecode -> Timeline ->
/// VideoEncode -> BoundedMux` with pump-scoped non-wrapping tickets, exact `Range` request
/// preservation, downstream-first backpressure, staged-before-emit `Verified` publication,
/// and terminal fault fusing (zero extra native calls after any fault or stop).
pub struct MediaPump {
    pump_id: u32,
    engine: Engine,
    effective: EffectiveRun,
    intent: OutputIntent,
    target_container: ContainerId,
    target_codec: MediaCodecId,
    demuxer: Box<dyn DynDemuxer>,
    video_track_idx: Option<usize>,
    decoder: Option<Box<LocalVideoDecoder>>,
    timeline: Option<TimelineBridge>,
    encoder: Option<Box<LocalVideoEncoder>>,
    muxer: Option<Box<dyn DynMuxer>>,
    mux_begun: bool,
    pending_packet_for_dec: Option<Packet>,
    pending_frames_for_enc: VecDeque<Frame>,
    frames_accepted: u64,
    pending_packet_for_mux: Option<Packet>,
    pending_tail: Vec<u8>,
    pending_tail_offset: usize,
    pending_patches: VecDeque<(u64, Vec<u8>)>,
    /// Private staging buffer used exclusively under [`PublicationMode::Verified`].
    /// Zero bytes are emitted via [`PumpEvent::NeedWriter`] until mux finish, patches,
    /// and complete container structural readback succeed.
    staged_pub: Option<PublicationBuffer>,
    /// Verified complete output ready to stream out via [`PumpEvent::NeedWriter`], together with
    /// its live [`StorageBudget`] reservation held until writer acknowledgement or handoff.
    verified_payload: Option<Vec<u8>>,
    verified_hold: Option<zencodec::storage::PreparedStorage<u8>>,
    verified_offset: usize,
    verified_check: Option<VerifiedCheck>,
    demux_done: bool,
    dec_ended: bool,
    dec_done: bool,
    enc_ended: bool,
    enc_done: bool,
    mux_finished: bool,
    input_buf: Vec<u8>,
    input_offset: u64,
    input_total_len: Option<u64>,
    pending_requests: Vec<InputRequest>,
    stalled_at_eof: bool,
    next_seq: u32,
    pending_ticket: PendingTicket,
    committed_bytes: u64,
    mux_committed_clock: Option<TimeBase>,
    pending_unknown_end: bool,
    faulted: bool,
    report: RouteReport,
}

mod driver;
mod poster;
mod video_encode;
use poster::*;
pub use poster::{drive_pump_in_memory, extract_poster_from_bytes};
pub use video_encode::{
    encode_frame_stream_to_video, encode_frames_to_video, render_frame_to_pixel_buf,
    transcode_media_bytes,
};
