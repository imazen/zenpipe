use super::*;

/// Probe depth for [`Engine::inspect`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum ProbeDepth {
    /// Fast magic and header inspection.
    #[default]
    Header,
    /// Full header interpretation (dimensions, color authority, sequence/track facts).
    Interpretation,
    /// Structural container inventory scan.
    Inventory,
}

/// Request for [`Engine::inspect`].
#[derive(Clone, Debug)]
pub struct Inspect {
    /// Requested depth.
    pub depth: ProbeDepth,
    /// Optional expected format assertion.
    pub expected_format: Option<ImageFormat>,
}

impl Inspect {
    /// Create a new inspection request at `depth`.
    #[must_use]
    pub const fn new(depth: ProbeDepth) -> Self {
        Self {
            depth,
            expected_format: None,
        }
    }

    /// Require detected format to match `format`.
    #[must_use]
    pub const fn with_expected_format(mut self, format: ImageFormat) -> Self {
        self.expected_format = Some(format);
        self
    }
}

/// Media cardinality kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum MediaKind {
    /// Single still image.
    Still,
    /// Timed animation (GIF, APNG, WebP, animated AVIF/JXL).
    Animation,
    /// Multi-page document/collection (PDF, multi-page TIFF).
    Pages,
    /// Video container stream (MP4, WebM, IVF).
    Video,
}

/// Summary of an inspected image or media stream.
#[derive(Clone, Debug)]
pub struct MediaEnvelope {
    /// High-level media cardinality.
    pub kind: MediaKind,
    /// Detected still/animated image format, if applicable.
    pub image_format: Option<ImageFormat>,
    /// Detected video container, if applicable.
    #[cfg(feature = "media")]
    pub container: Option<ContainerId>,
    /// Canvas width in pixels (0 if unknown before full track decode).
    pub width: u32,
    /// Canvas height in pixels (0 if unknown before full track decode).
    pub height: u32,
    /// Whether the media carries alpha.
    pub has_alpha: bool,
    /// Known frame/page count, if established.
    pub frame_count: Option<u32>,
    /// Embedded orientation fact (default `Identity`).
    pub orientation: Orientation,
    /// Whether a gain map is present.
    pub has_gain_map: bool,
    /// Whether non-video tracks (e.g. audio) were discovered.
    pub has_non_video_tracks: bool,
}

impl MediaEnvelope {
    /// Build a [`MediaEnvelope`] from an [`ImageInfo`].
    #[must_use]
    pub fn from_image_info(info: &ImageInfo) -> Self {
        let (kind, frame_count) = match info.sequence {
            zencodec::ImageSequence::Single => (MediaKind::Still, Some(1)),
            zencodec::ImageSequence::Animation { frame_count, .. } => {
                (MediaKind::Animation, frame_count)
            }
            zencodec::ImageSequence::Multi { image_count, .. } => (MediaKind::Pages, image_count),
            _ => (MediaKind::Still, None),
        };
        Self {
            kind,
            image_format: Some(info.format),
            #[cfg(feature = "media")]
            container: None,
            width: info.width,
            height: info.height,
            has_alpha: info.has_alpha,
            frame_count,
            orientation: info.orientation,
            has_gain_map: info.supplements.gain_map,
            has_non_video_tracks: false,
        }
    }
}

/// Result of [`Engine::inspect`].
#[derive(Clone, Debug)]
pub struct Inspection {
    /// High-level media envelope.
    pub envelope: MediaEnvelope,
    /// Image header metadata when the input is an image format.
    pub image_info: Option<ImageInfo>,
    /// Provider registration used for inspection, if a registered backend probed it.
    pub probed_by: Option<RegistrationId>,
}

/// Decode request options.
#[derive(Clone, Debug, Default)]
pub struct DecodeNeeds {
    /// Optional preferred output pixel format.
    pub output_format: Option<PixelFormat>,
    /// Embedded orientation handling.
    pub orientation: DecodeOrientation,
    /// Explicit single-presentation selection from a sequence/collection.
    pub select_primary: bool,
    /// Whether to extract an embedded gain map alongside the base image.
    pub extract_gain_map: bool,
}

impl DecodeNeeds {
    /// Require a single still image (refuses multi-frame animations unless `select_primary` is set).
    #[must_use]
    pub fn still() -> Self {
        Self::default()
    }

    /// Explicitly select the primary presentation from a sequence or collection.
    #[must_use]
    pub fn primary() -> Self {
        Self {
            select_primary: true,
            ..Self::default()
        }
    }

    /// Request conversion to `format`.
    #[must_use]
    pub fn with_output(mut self, format: PixelFormat) -> Self {
        self.output_format = Some(format);
        self
    }

    /// Configure embedded orientation handling.
    #[must_use]
    pub const fn with_orientation(mut self, orientation: DecodeOrientation) -> Self {
        self.orientation = orientation;
        self
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Errors, traces, route reports, and completion receipts
// ═══════════════════════════════════════════════════════════════════════════

/// Pipeline stage at which an engine operation failed.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Stage {
    /// Request validation and container/format probing.
    Inspect,
    /// Routing permission, capability, and resource bound admission.
    Admit,
    /// Job/session/converter preparation.
    Prepare,
    /// Pixel/packet decoding, conversion, and encoding execution.
    Execute,
    /// Postcondition or perceptual metric verification.
    Verify,
    /// Output staging commit / publication.
    Publish,
}

/// Matchable failure classification for [`EngineError`].
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Failure {
    /// Caller request is internally contradictory or out of domain.
    InvalidRequest,
    /// Input bytes did not match any recognized image or media container format.
    UnrecognizedFormat,
    /// Input or output format is recognized but denied by [`Routing`].
    DeniedFormat(ImageFormat),
    /// Recognized format has no eligible registered backend in [`CodecSet`].
    NoBackend(ImageFormat),
    /// Media container or video codec is denied or has no eligible registered factory.
    NoMediaBackend,
    /// Requested semantic effect (lossless, preserve_bytes, exact timing, HDR, etc.) cannot be satisfied.
    UnsupportedEffect,
    /// Source color/pixel interpretation is unknown and cannot be assumed.
    UnknownInterpretation,
    /// Arbitrary ICC/CMYK transform required, but no eligible CMS backend is bound or `StrictNoIcc` is active.
    MissingCms,
    /// Operation policy or strict-bound admission refused the route.
    PolicyRefusal,
    /// A numeric, pixel, byte, or storage resource ceiling was exceeded.
    ResourceLimit,
    /// Cooperative cancellation or deadline expired.
    Stopped(StopReason),
    /// Input bitstream or container is structurally malformed.
    InvalidData,
    /// Closed-loop [`Coding::Verify`] exhausted its attempt budget without meeting the requested metric target.
    TargetUnmet,
    /// Verified output failed postcondition or structural readback checks.
    CorruptOutput,
    /// Underlying registered backend returned an error.
    BackendFailure,
    /// Transport I/O error.
    Io,
}

/// Why a candidate was filtered or skipped during selection.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RejectReason {
    /// Denied by `Routing` allow/deny/require rule.
    Denied,
    /// Backend lacks a required hard capability.
    MissingCapability,
    /// Candidate cannot satisfy admitted resource bounds (including unknown native workspace under strict mode).
    Limits,
    /// Candidate conflicts with requested semantics (e.g. `PreserveBytes`, `Lossless`, `ExactTiming`).
    Semantics,
    /// Candidate failed reversible preparation before authorization.
    Unbuildable,
    /// Candidate lacks required qualification evidence.
    Unproven,
}

/// Execution route family chosen by the planner.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum RouteKind {
    /// Byte-exact passthrough (`KeepBytes`).
    Passthrough,
    /// Direct encoded-domain transform (e.g. JPEG ↔ JXL reconstruction).
    Encoded,
    /// Streaming row-based pixel route.
    Rows,
    /// Full-raster pixel route.
    Raster,
    /// Timed animation frame route.
    Animation,
    /// Packet/frame media container pipeline (MP4/WebM/IVF).
    Media,
}

/// Structured selection trace event (never copies raw profiles, paths, or source bytes).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum SelectionEvent {
    /// Recognized an image format during probe.
    DetectedImage(ImageFormat),
    /// Recognized a media container during probe.
    #[cfg(feature = "media")]
    DetectedContainer(ContainerId),
    /// Candidate rejected during filtering or reversible preparation.
    Rejected {
        /// Provider ID if associated with a specific registration.
        id: Option<RegistrationId>,
        /// Classification of why the candidate was rejected.
        reason: RejectReason,
    },
    /// Candidate selected for execution.
    Selected {
        /// Selected provider registration ID.
        id: RegistrationId,
        /// Route family chosen.
        route: RouteKind,
    },
    /// Explicit `AssumeSrgb` fallback applied to unspecified input.
    AssumedSrgb,
    /// CMS backend bound for an ICC conversion.
    CmsUsed {
        /// CMS backend identifier.
        id: String,
        /// CMS backend revision.
        revision: String,
    },
    /// Scalar metric score measured during [`Coding::Verify`].
    MetricMeasured {
        /// Requested metric.
        metric: Metric,
        /// Target scalar threshold.
        target: f32,
        /// Measured scalar score.
        observed: f32,
        /// Attempt ordinal (`1..=max_attempts`).
        attempt: u32,
    },
    /// Best-effort admission of an unknown native workspace bound (recorded only under explicit best-effort policy).
    UnknownWorkspaceAdmitted {
        /// Component whose native workspace upper bound is unknown.
        component: String,
    },
}

/// Bounded selection trace attached to [`Completion`] and [`EngineError`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SelectionTrace {
    pub(super) events: Vec<SelectionEvent>,
    pub(super) limit: usize,
    pub(super) omitted: u64,
}

impl SelectionTrace {
    /// Hard upper bound on retained trace events per run.
    pub const MAX_CAP: usize = 256;

    /// Construct a trace collector capped at `min(limit, MAX_CAP)`.
    #[must_use]
    pub fn with_limit(limit: usize) -> Self {
        Self {
            events: Vec::new(),
            limit: limit.min(Self::MAX_CAP),
            omitted: 0,
        }
    }

    /// Record an event, incrementing `omitted` once the cap is reached.
    pub fn push(&mut self, event: SelectionEvent) {
        if self.events.len() < self.limit {
            self.events.push(event);
        } else {
            self.omitted = self.omitted.saturating_add(1);
        }
    }

    /// Recorded events.
    #[must_use]
    pub fn events(&self) -> &[SelectionEvent] {
        &self.events
    }

    /// Number of events omitted due to the trace cap.
    #[must_use]
    pub const fn omitted(&self) -> u64 {
        self.omitted
    }
}

/// Gain-map effect summary.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GainMapEffect {
    /// Input had no gain map.
    #[default]
    Absent,
    /// Gain map preserved alongside base.
    Preserved,
    /// Gain map applied to reconstruct a single rendition.
    Reconstructed,
    /// Fresh gain map synthesized from HDR + SDR renditions.
    Synthesized,
    /// Existing gain map explicitly dropped.
    Dropped,
}

/// Observable execution report (`RouteReport` / `Effects`) returned on every operation.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct RouteReport {
    /// Selected route family.
    pub route: Option<RouteKind>,
    /// Emitted image format, if any.
    pub output_format: Option<ImageFormat>,
    /// Emitted media container, if any.
    #[cfg(feature = "media")]
    pub output_container: Option<ContainerId>,
    /// Emitted video codec, if any.
    #[cfg(feature = "media")]
    pub output_video_codec: Option<MediaCodecId>,
    /// Selected decoder registration ID.
    pub decoder: Option<RegistrationId>,
    /// Selected encoder or transform registration ID.
    pub encoder: Option<RegistrationId>,
    /// Selected demuxer registration ID.
    pub demuxer: Option<RegistrationId>,
    /// Selected muxer registration ID.
    pub muxer: Option<RegistrationId>,
    /// Active CMS provider ID if ICC conversion ran.
    pub cms_id: Option<String>,
    /// Whether primary presentation was explicitly selected from a sequence.
    pub selected_primary: bool,
    /// Whether HDR tone mapping executed.
    pub tone_mapped: bool,
    /// Gain-map disposition.
    pub gain_map: GainMapEffect,
    /// Requested metric when `Coding::Verify` ran.
    pub verified_metric: Option<Metric>,
    /// Effective scorer revision when `Coding::Verify` ran.
    pub verified_revision: Option<String>,
    /// Requested scalar metric target when `Coding::Verify` ran.
    pub verified_target: Option<f32>,
    /// Final measured scalar metric score when `Coding::Verify` ran (f32 compatibility field).
    pub verified_score: Option<f32>,
    /// Final measured native `f64` scalar metric score when `Coding::Verify` ran.
    pub verified_score_f64: Option<f64>,
    /// Selected calibrated quality parameter when `Coding::Verify` converged.
    pub verified_quality: Option<f32>,
    /// Number of verify attempts executed.
    pub verify_attempts: u32,
    /// Requested metric when one-shot `Coding::AimFor` ran.
    pub aim_metric: Option<Metric>,
    /// Requested target threshold when one-shot `Coding::AimFor` ran.
    pub aim_target: Option<f32>,
    /// Calibration heuristic revision when `Coding::AimFor` ran.
    pub aim_revision: Option<String>,
    /// Heuristic estimated quality selected when `Coding::AimFor` ran (unverified).
    pub aim_estimated_quality: Option<f32>,
    /// Components admitted with unknown native workspace bounds (non-empty ONLY under explicit best-effort policy).
    pub unknown_workspace_components: Vec<String>,
    /// Structured advisory warnings (e.g. unsupported advisory codec options).
    pub warnings: Vec<String>,
}

/// Error returned by [`Engine`] operations.
///
/// Boxed internally (`size_of::<EngineError>() == size_of::<usize>()`) to keep
/// `EngineResult<T>` small on constrained thread stacks (e.g. 256 KiB IIS workers).
/// Preserves stage, matchable failure classification, committed external bytes,
/// bounded reports/traces, and optional typed `source()` cause without leaking
/// source bytes, ICC profiles, or file paths.
pub struct EngineError(pub(super) Box<EngineErrorInner>);

pub(super) struct EngineErrorInner {
    pub(super) stage: Stage,
    pub(super) failure: Failure,
    pub(super) message: String,
    pub(super) committed_bytes: u64,
    pub(super) decisions: OperationReport,
    pub(super) report: RouteReport,
    pub(super) trace: Option<SelectionTrace>,
    pub(super) cause: Option<Box<dyn core::error::Error + Send + Sync>>,
}

impl EngineError {
    /// Create a structured error without a wrapped backend cause.
    #[must_use]
    pub fn simple(stage: Stage, failure: Failure, message: impl Into<String>) -> Self {
        Self(Box::new(EngineErrorInner {
            stage,
            failure,
            message: message.into(),
            committed_bytes: 0,
            decisions: OperationReport::default(),
            report: RouteReport::default(),
            trace: None,
            cause: None,
        }))
    }

    /// Attach a typed underlying cause.
    #[must_use]
    pub fn with_cause(mut self, cause: impl core::error::Error + Send + Sync + 'static) -> Self {
        self.0.cause = Some(Box::new(cause));
        self
    }

    /// Attach an already-boxed typed cause.
    #[must_use]
    pub fn with_boxed_cause(mut self, cause: Box<dyn core::error::Error + Send + Sync>) -> Self {
        self.0.cause = Some(cause);
        self
    }

    /// Attach committed external bytes count.
    #[must_use]
    pub fn with_committed_bytes(mut self, bytes: u64) -> Self {
        self.0.committed_bytes = bytes;
        self
    }

    /// Attach route report and optional trace.
    #[must_use]
    pub fn with_diagnostics(mut self, report: RouteReport, trace: Option<SelectionTrace>) -> Self {
        self.0.report = report;
        self.0.trace = trace;
        self
    }

    /// Failing pipeline stage.
    #[must_use]
    pub fn stage(&self) -> Stage {
        self.0.stage
    }

    /// Matchable failure classification.
    #[must_use]
    pub fn failure(&self) -> &Failure {
        &self.0.failure
    }

    /// Human-readable bounded error message.
    #[must_use]
    pub fn message(&self) -> &str {
        &self.0.message
    }

    /// Bytes already irreversibly committed to an external incremental writer.
    #[must_use]
    pub fn committed_bytes(&self) -> u64 {
        self.0.committed_bytes
    }

    /// Authorization decisions recorded prior to failure.
    #[must_use]
    pub fn decisions(&self) -> &OperationReport {
        &self.0.decisions
    }

    /// Route report gathered prior to failure.
    #[must_use]
    pub fn route_report(&self) -> &RouteReport {
        &self.0.report
    }

    /// Selection trace if tracing was enabled.
    #[must_use]
    pub fn trace(&self) -> Option<&SelectionTrace> {
        self.0.trace.as_ref()
    }
}

impl fmt::Debug for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EngineError")
            .field("stage", &self.0.stage)
            .field("failure", &self.0.failure)
            .field("message", &self.0.message)
            .field("cause", &self.0.cause)
            .field("committed_bytes", &self.0.committed_bytes)
            .finish_non_exhaustive()
    }
}

impl fmt::Display for EngineError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{:?} ({:?}): {}",
            self.0.stage, self.0.failure, self.0.message
        )?;
        if let Some(ref c) = self.0.cause {
            write!(f, " (cause: {c})")?;
        }
        Ok(())
    }
}

impl core::error::Error for EngineError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        self.0
            .cause
            .as_deref()
            .map(|e| e as &(dyn core::error::Error + 'static))
    }
}

impl From<RoutingError> for EngineError {
    fn from(e: RoutingError) -> Self {
        let msg = e.to_string();
        Self::simple(Stage::Admit, Failure::PolicyRefusal, msg).with_cause(e)
    }
}

/// Standard traced result type for [`Engine`] operations.
pub type EngineResult<T> = core::result::Result<T, At<EngineError>>;

/// Preparation error distinguishing reversible capability refusal (which returns
/// the untouched input/output lease) from terminal failures.
pub enum PrepareError<L> {
    /// Candidate cannot satisfy requested capability; untouched lease returned for fallback.
    Capability {
        /// Traced capability refusal cause.
        cause: At<EngineError>,
        /// Untouched caller lease returned verbatim.
        lease: L,
    },
    /// Terminal failure (malformed input, limit exceeded, stop, policy conflict, or I/O).
    Terminal(At<EngineError>),
}

impl<L> fmt::Debug for PrepareError<L> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Capability { cause, .. } => {
                f.debug_struct("Capability").field("cause", cause).finish()
            }
            Self::Terminal(cause) => f.debug_tuple("Terminal").field(cause).finish(),
        }
    }
}

impl<L> PrepareError<L> {
    /// Convert any preparation error into the underlying traced [`EngineError`].
    #[must_use]
    pub fn into_error(self) -> At<EngineError> {
        match self {
            Self::Capability { cause, .. } | Self::Terminal(cause) => cause,
        }
    }
}

/// Result alias for [`Engine::prepare_decode`] / [`Engine::prepare_encode`] / [`Engine::prepare_transcode`].
pub type PrepareResult<T, L> = core::result::Result<T, PrepareError<L>>;

/// Successful operation output paired with its route report and optional trace.
#[derive(Clone, Debug)]
pub struct Completion<T> {
    /// Operation output value.
    pub output: T,
    /// Authorization report (boxed to keep return values compact on 256 KiB stacks).
    pub decisions: Box<OperationReport>,
    /// Observed route, selected providers, and effects.
    pub report: RouteReport,
    /// Optional bounded selection trace.
    pub trace: Option<SelectionTrace>,
}

/// Encoded image or media byte payload owned by [`Engine`].
#[derive(Clone, Debug)]
pub struct Encoded {
    pub(super) bytes: Vec<u8>,
    pub(super) format: Option<ImageFormat>,
    #[cfg(feature = "media")]
    pub(super) container: Option<ContainerId>,
}

impl Encoded {
    /// Wrap encoded image bytes and their format.
    #[must_use]
    pub fn image(bytes: Vec<u8>, format: ImageFormat) -> Self {
        Self {
            bytes,
            format: Some(format),
            #[cfg(feature = "media")]
            container: None,
        }
    }

    /// Wrap encoded media container bytes.
    #[cfg(feature = "media")]
    #[must_use]
    pub fn container(bytes: Vec<u8>, container: ContainerId) -> Self {
        Self {
            bytes,
            format: None,
            container: Some(container),
        }
    }

    /// Borrow encoded bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// Consume and return owned byte buffer.
    #[must_use]
    pub fn into_vec(self) -> Vec<u8> {
        self.bytes
    }

    /// Image format if this payload is a still or animated image.
    #[must_use]
    pub const fn format(&self) -> Option<ImageFormat> {
        self.format
    }

    /// Container identity if this payload is a video/media container.
    #[cfg(feature = "media")]
    #[must_use]
    pub fn container_id(&self) -> Option<&ContainerId> {
        self.container.as_ref()
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// Per-operation Run binding & Engine
// ═══════════════════════════════════════════════════════════════════════════

/// Policy for handling providers whose native workspace upper bound is unknown.
///
/// Strict enforcement is the default (Decision 4). Unknown native workspaces
/// are admitted ONLY when a host explicitly enables [`WorkspacePolicy::BestEffort`],
/// and every unknown component is recorded in [`RouteReport::unknown_workspace_components`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WorkspacePolicy {
    /// Require proven upper bounds or isolated enforcement; refuse unknown native workspaces.
    #[default]
    Strict,
    /// Explicitly allow providers with unknown native workspace bounds while reporting them.
    BestEffort,
}

/// Per-operation execution binding (resources, policy, tightened routing, frozen color services).
#[derive(Clone)]
pub struct Run<'a> {
    pub(super) pulse: SharedPulse,
    pub(super) limits: Option<ResourceLimits>,
    pub(super) storage: Option<StorageBudget>,
    pub(super) routing: Option<&'a Routing>,
    pub(super) policy: PolicySet,
    pub(super) color_services: Option<ColorServices>,
    pub(super) workspace_policy: WorkspacePolicy,
    pub(super) max_trace_events: usize,
}

impl Default for Run<'_> {
    fn default() -> Self {
        Self::new()
    }
}

impl<'a> Run<'a> {
    /// Create a default run binding: inherits engine CMS/limits/routing, strict workspace bounds.
    #[must_use]
    pub fn new() -> Self {
        Self {
            pulse: SharedPulse::default(),
            limits: None,
            storage: None,
            routing: None,
            policy: PolicySet::new(),
            color_services: None,
            workspace_policy: WorkspacePolicy::Strict,
            max_trace_events: 0,
        }
    }

    /// Attach a cooperative cancellation/progress pulse.
    #[must_use]
    pub fn with_pulse(mut self, pulse: SharedPulse) -> Self {
        self.pulse = pulse;
        self
    }

    /// Tighten numeric resource limits (intersected with engine ceilings).
    #[must_use]
    pub fn with_limits(mut self, limits: ResourceLimits) -> Self {
        self.limits = Some(limits);
        self
    }

    /// Attach an explicit shared [`StorageBudget`] (must not exceed engine storage ceiling).
    #[must_use]
    pub fn with_storage(mut self, budget: StorageBudget) -> Self {
        self.storage = Some(budget);
        self
    }

    /// Tighten routing permissions and preferences under the engine's ceiling.
    #[must_use]
    pub const fn with_routing(mut self, routing: &'a Routing) -> Self {
        self.routing = Some(routing);
        self
    }

    /// Attach an authorization [`PolicySet`].
    #[must_use]
    pub const fn with_policy_set(mut self, policy: PolicySet) -> Self {
        self.policy = policy;
        self
    }

    /// Override CMS / tone-mapper services for this run (`Inherit`, `StrictNoIcc`, or `Use(binding)`).
    #[must_use]
    pub fn with_color_services(mut self, services: ColorServices) -> Self {
        self.color_services = Some(services);
        self
    }

    /// Explicitly opt into [`WorkspacePolicy::BestEffort`] for providers with unknown native
    /// workspace upper bounds. Every admitted unknown component is recorded in [`RouteReport`].
    #[must_use]
    pub const fn with_workspace_policy(mut self, policy: WorkspacePolicy) -> Self {
        self.workspace_policy = policy;
        self
    }

    /// Enable bounded selection tracing (capped at [`SelectionTrace::MAX_CAP`] = 256).
    #[must_use]
    pub fn with_trace(mut self, max_events: NonZeroU32) -> Self {
        self.max_trace_events = (max_events.get() as usize).min(SelectionTrace::MAX_CAP);
        self
    }

    /// Effective workspace bound enforcement policy.
    #[must_use]
    pub const fn workspace_policy(&self) -> WorkspacePolicy {
        self.workspace_policy
    }

    /// Borrow the cooperative stop/progress pulse bound to this run.
    #[must_use]
    pub const fn pulse(&self) -> &SharedPulse {
        &self.pulse
    }
}

/// Frozen effective execution state resolved from [`Engine`] + [`Run`].
pub struct EffectiveRun {
    /// Merged routing rules.
    pub routing: Routing,
    /// Shared resource budget, intersected limits, and pulse.
    pub resources: JobResources,
    /// Frozen color services (never `CmsChoice::Inherit`).
    pub color_services: ColorServices,
    /// Workspace enforcement policy.
    pub workspace_policy: WorkspacePolicy,
    /// Operation policy set.
    pub policy: PolicySet,
    /// Cumulative known native workspace bytes admitted across all live components in this run.
    pub admitted_workspace_bytes: u64,
    /// Optional bounded selection trace collector.
    pub trace: Option<SelectionTrace>,
}

impl EffectiveRun {
    /// Record an event if tracing is enabled.
    pub fn trace_event(&mut self, event: SelectionEvent) {
        if let Some(t) = &mut self.trace {
            t.push(event);
        }
    }

    /// Check cooperative cancellation.
    pub fn check_stop(&self, stage: Stage) -> EngineResult<()> {
        self.resources.check_stop().map_err(|reason| {
            at!(EngineError::simple(
                stage,
                Failure::Stopped(reason),
                "operation cancelled or deadline exceeded",
            ))
        })
    }

    /// Admit a provider workspace bound against [`WorkspacePolicy`], [`PolicySet`], and
    /// cumulative live native memory caps (`admitted_workspace_bytes`).
    pub fn admit_workspace(
        &mut self,
        component: &str,
        bound: NativeBound<u64>,
        report: &mut RouteReport,
    ) -> EngineResult<()> {
        match bound {
            NativeBound::Exact(bytes) | NativeBound::UpperBound(bytes) => {
                let cumulative = self
                    .admitted_workspace_bytes
                    .checked_add(bytes)
                    .ok_or_else(|| {
                        at!(EngineError::simple(
                            Stage::Admit,
                            Failure::ResourceLimit,
                            alloc::format!("{component} cumulative native workspace overflow"),
                        ))
                    })?;
                if let Some(max_mem) = self.resources.limits().max_memory_bytes
                    && cumulative > max_mem
                {
                    return Err(at!(EngineError::simple(
                        Stage::Admit,
                        Failure::ResourceLimit,
                        alloc::format!(
                            "{component} cumulative native workspace ({cumulative} B) exceeds limit ({max_mem} B)"
                        ),
                    )));
                }
                if self.policy.check_workspace(Some(cumulative)).is_err() {
                    return Err(at!(EngineError::simple(
                        Stage::Admit,
                        Failure::PolicyRefusal,
                        alloc::format!(
                            "{component} cumulative native workspace ({cumulative} B) refused by PolicySet"
                        ),
                    )));
                }
                self.admitted_workspace_bytes = cumulative;
                Ok(())
            }
            NativeBound::Unknown => {
                if self.policy.check_workspace(None).is_err() {
                    return Err(at!(EngineError::simple(
                        Stage::Admit,
                        Failure::PolicyRefusal,
                        alloc::format!("{component} unknown native workspace refused by PolicySet"),
                    )));
                }
                match self.workspace_policy {
                    WorkspacePolicy::Strict => Err(at!(EngineError::simple(
                        Stage::Admit,
                        Failure::PolicyRefusal,
                        alloc::format!(
                            "{component} has unknown native workspace bound (refused under Strict workspace policy)"
                        ),
                    ))),
                    WorkspacePolicy::BestEffort => {
                        report
                            .unknown_workspace_components
                            .push(component.to_string());
                        self.trace_event(SelectionEvent::UnknownWorkspaceAdmitted {
                            component: component.to_string(),
                        });
                        Ok(())
                    }
                }
            }
            _ => Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::PolicyRefusal,
                alloc::format!("{component} reported unrecognized native bound variant"),
            ))),
        }
    }
}

/// Registered score-only metric scorer paired with its finite attempt cap.
#[derive(Clone)]
pub(super) struct RegisteredScorer {
    pub(super) scorer: Arc<dyn MetricScorer>,
    pub(super) max_attempts: NonZeroU32,
}

/// Borrowed descriptor for one registered score-only [`MetricScorer`] on an [`Engine`].
#[derive(Clone, Copy)]
pub struct RegisteredMetricInfo<'a> {
    /// Registered metric enum variant.
    pub metric: Metric,
    /// Bound score-only scorer implementation.
    pub scorer: &'a Arc<dyn MetricScorer>,
    /// Per-job attempt cap enforced for [`Coding::Verify`].
    pub max_attempts: NonZeroU32,
}

/// Immutable codec engine holding one [`CodecSet`], routing ceiling, resource ceilings,
/// default [`ColorServices`], and optional score-only [`MetricScorer`] bindings.
#[derive(Clone)]
pub struct Engine {
    pub(super) engine_id: usize,
    pub(super) codecs: CodecSet,
    pub(super) routing: Routing,
    pub(super) limits: ResourceLimits,
    pub(super) storage_max_bytes: usize,
    pub(super) storage_max_objects: usize,
    pub(super) color_services: ColorServices,
    pub(super) scorers: BTreeMap<Metric, RegisteredScorer>,
}

/// Default conservative engine limits suitable for untrusted inputs.
#[must_use]
pub fn default_engine_limits() -> ResourceLimits {
    let mut lim = ResourceLimits::for_untrusted_input();
    lim.max_width = Some(8_192);
    lim.max_height = Some(8_192);
    lim.max_pixels = Some(32_000_000);
    lim.max_input_bytes = Some(32 * 1024 * 1024);
    lim.max_output_bytes = Some(32 * 1024 * 1024);
    lim.max_memory_bytes = Some(256 * 1024 * 1024);
    lim.max_frames = Some(512);
    lim
}

/// Ranked candidate offer for decoding an image format, immutably bound to its originating
/// [`Engine`], provider identity, and native workspace bound.
#[derive(Clone)]
pub struct DecodeOffer {
    pub(super) engine_id: usize,
    pub(super) id: RegistrationId,
    pub(super) revision: &'static str,
    pub(super) format: ImageFormat,
    pub(super) config: Arc<dyn DynDecoderConfig>,
    pub(super) workspace: NativeBound<u64>,
}

impl DecodeOffer {
    /// Registered provider ID.
    #[must_use]
    pub const fn id(&self) -> &RegistrationId {
        &self.id
    }

    /// Provider revision string.
    #[must_use]
    pub const fn revision(&self) -> &'static str {
        self.revision
    }

    /// Format handled by this offer.
    #[must_use]
    pub const fn format(&self) -> ImageFormat {
        self.format
    }

    /// Native workspace bound reported by this decoder (`Unknown` unless proven).
    #[must_use]
    pub const fn workspace(&self) -> NativeBound<u64> {
        self.workspace
    }
}

impl fmt::Debug for DecodeOffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("DecodeOffer")
            .field("id", &self.id)
            .field("revision", &self.revision)
            .field("format", &self.format)
            .field("workspace", &self.workspace)
            .finish()
    }
}

/// Ranked candidate offer for encoding an image format, immutably bound to its provider identity
/// and native workspace bound.
#[derive(Clone)]
pub struct EncodeOffer {
    pub(super) id: RegistrationId,
    pub(super) revision: &'static str,
    pub(super) format: ImageFormat,
    pub(super) factory: Arc<dyn ImageEncodeFactory>,
    pub(super) workspace: NativeBound<u64>,
}

impl EncodeOffer {
    /// Registered provider ID.
    #[must_use]
    pub const fn id(&self) -> &RegistrationId {
        &self.id
    }

    /// Provider revision string.
    #[must_use]
    pub const fn revision(&self) -> &'static str {
        self.revision
    }

    /// Target image format.
    #[must_use]
    pub const fn format(&self) -> ImageFormat {
        self.format
    }

    /// Native workspace bound reported by the adapter (`Unknown` unless proven).
    #[must_use]
    pub const fn workspace(&self) -> NativeBound<u64> {
        self.workspace
    }
}

impl fmt::Debug for EncodeOffer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("EncodeOffer")
            .field("id", &self.id)
            .field("revision", &self.revision)
            .field("format", &self.format)
            .field("workspace", &self.workspace)
            .finish()
    }
}

/// Probed input lease holding the original source bytes and boxed probed facts.
pub struct ProbedInput<'io> {
    pub(super) bytes: &'io [u8],
    pub(super) inspection: Box<Inspection>,
}

impl<'io> ProbedInput<'io> {
    /// Borrow the underlying input bytes.
    #[must_use]
    pub const fn bytes(&self) -> &'io [u8] {
        self.bytes
    }

    /// Borrow probed inspection facts.
    #[must_use]
    pub fn inspection(&self) -> &Inspection {
        &self.inspection
    }
}

/// Prepared decode session bound to one exact selected offer and untouched input lease.
pub struct PreparedDecode<'io> {
    pub(super) offer: DecodeOffer,
    pub(super) input: ProbedInput<'io>,
    pub(super) needs: DecodeNeeds,
    pub(super) effective: EffectiveRun,
    pub(super) report: RouteReport,
}

impl<'io> PreparedDecode<'io> {
    /// Selected provider ID.
    #[must_use]
    pub fn provider_id(&self) -> &RegistrationId {
        &self.offer.id
    }

    /// Execute the prepared decode and return pixels + route report.
    pub fn run(mut self) -> EngineResult<Completion<DecodeOutput>> {
        self.effective.check_stop(Stage::Execute)?;
        let mut job = self.offer.config.dyn_job();
        job.set_limits(*self.effective.resources.limits());
        job.set_pulse(self.effective.resources.pulse().clone());
        let hint = match self.needs.orientation {
            DecodeOrientation::Apply => zencodec::OrientationHint::Correct,
            DecodeOrientation::KeepStored | DecodeOrientation::Ignore => {
                zencodec::OrientationHint::Preserve
            }
        };
        job.set_orientation(hint);

        let preferred: Vec<PixelFormat> = self.needs.output_format.into_iter().collect();
        let decoder = job
            .into_decoder(Cow::Borrowed(self.input.bytes), &preferred)
            .map_err(|e| {
                classify_backend_error(
                    Stage::Execute,
                    Failure::BackendFailure,
                    "decoder construction failed",
                    e,
                    &self.effective,
                    Some(&self.report),
                )
            })?;
        self.effective.check_stop(Stage::Execute)?;
        let decoded = decoder.decode().map_err(|e| {
            classify_backend_error(
                Stage::Execute,
                Failure::BackendFailure,
                "decode execution failed",
                e,
                &self.effective,
                Some(&self.report),
            )
        })?;
        self.effective.check_stop(Stage::Execute)?;

        self.report.route = Some(RouteKind::Raster);
        self.report.decoder = Some(self.offer.id.clone());
        Ok(Completion {
            output: decoded,
            decisions: Box::new(OperationReport::default()),
            report: self.report,
            trace: self.effective.trace,
        })
    }
}
