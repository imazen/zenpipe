//! Canonical codec planner and executor (`Engine`, `Run`, `OutputIntent`, and `RouteReport`).
//!
//! Built around one immutable [`zencodec::CodecSet`] (rejecting pre-stamped operation
//! defaults), one [`Routing`] policy, one frozen [`zenpixels_convert::ColorServices`]
//! binding, and one [`zencodec::JobResources`] budget/cancellation chain.

use alloc::borrow::Cow;
use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec;
use alloc::vec::Vec;
use core::fmt;
use core::num::NonZeroU32;
use core::sync::atomic::{AtomicUsize, Ordering};

static NEXT_ENGINE_ID: AtomicUsize = AtomicUsize::new(1);

use enough::StopReason;
use whereat::{At, at};
use zencodec::advanced::{
    FactoryRole, ImageDecodeRole, ImageEncodeFactory, ImageEncodeRole, MetadataFields,
    RegistrationId,
};
use zencodec::decode::{DecodeOutput, DynDecoderConfig};
use zencodec::encode::{EncodeOutput, Fidelity};
use zencodec::operation::{OperationReport, PolicySet};
use zencodec::source::NativeBound;
use zencodec::storage::StorageBudget;
use zencodec::time::FrameDuration;
use zencodec::{
    CodecSet, ColorEmitPolicy, ImageFormat, ImageInfo, Metadata, ResourceLimits, SharedPulse,
};

#[cfg(feature = "media")]
pub use zencodec_media::resources::JobResources;

/// Shared per-run resource admission for still-only builds (when `media` is disabled).
#[cfg(not(feature = "media"))]
#[derive(Clone, Debug)]
pub struct JobResources {
    limits: ResourceLimits,
    storage: StorageBudget,
    pulse: SharedPulse,
}

#[cfg(not(feature = "media"))]
impl JobResources {
    /// Create a shared resource handle for one run.
    #[must_use]
    pub fn new(limits: ResourceLimits, storage: StorageBudget, pulse: SharedPulse) -> Self {
        Self {
            limits,
            storage,
            pulse,
        }
    }

    /// Resource limits bound to this run.
    #[must_use]
    pub const fn limits(&self) -> &ResourceLimits {
        &self.limits
    }

    /// Storage budget bound to this run.
    #[must_use]
    pub const fn storage(&self) -> &StorageBudget {
        &self.storage
    }

    /// Cancellation / progress pulse bound to this run.
    #[must_use]
    pub const fn pulse(&self) -> &SharedPulse {
        &self.pulse
    }

    /// Check cooperative cancellation.
    pub fn check_stop(&self) -> Result<(), StopReason> {
        use enough::Stop as _;
        self.pulse.check()
    }
}

/// Provider contract for lossless/encoded-domain transforms between `(source_format, target_format)`.
pub trait EncodedTransformFactory: Send + Sync {
    /// Human-readable transform capability summary.
    fn describe(&self) -> &'static str;

    /// Apply a lossless encoded-domain byte transform when supported.
    fn transform_bytes(
        &self,
        input: &[u8],
        pulse: Option<&dyn zencodec::Pulse>,
    ) -> Result<Vec<u8>, zencodec::encode::BoxedError>;
}

/// Typed role for encoded-domain transforms keyed by `(source_format, target_format)`.
pub enum EncodedTransformRole {}
impl FactoryRole for EncodedTransformRole {
    type Key = (ImageFormat, ImageFormat);
    type Factory = dyn EncodedTransformFactory;
}
use zenpixels::{
    AlphaMode, BitPacking, ColorSpace, DiffuseWhite, HlgRendering, Nits, Orientation, PeakSource,
    PixelBuf, PixelFormat, PixelView, Primaries, SampleLayout, SignalRange, Transfer,
};
use zenpixels_convert::{CmsChoice, ColorServices, ConvertPolicy, RowPlan};

#[cfg(feature = "media")]
use zencodec_media::registry::ContainerId;
#[cfg(feature = "media")]
use zencodec_media::track::CodecId as MediaCodecId;

use crate::routing::{Routing, RoutingError, RuleKey};

// ═══════════════════════════════════════════════════════════════════════════
// Canonical portable request & intent vocabulary
// ═══════════════════════════════════════════════════════════════════════════

/// Ordered non-empty list of acceptable target image formats for [`TargetFormat::Auto`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FormatPreferences {
    ordered: Vec<ImageFormat>,
}

impl FormatPreferences {
    /// Construct an ordered format preference list; rejects empty lists.
    pub fn ordered(formats: impl IntoIterator<Item = ImageFormat>) -> EngineResult<Self> {
        let mut out = Vec::new();
        for f in formats {
            if !out.contains(&f) {
                out.push(f);
            }
        }
        if out.is_empty() {
            return Err(at!(EngineError::simple(
                Stage::Inspect,
                Failure::InvalidRequest,
                "FormatPreferences requires at least one format",
            )));
        }
        Ok(Self { ordered: out })
    }

    /// Borrow the ordered format list.
    #[must_use]
    pub fn formats(&self) -> &[ImageFormat] {
        &self.ordered
    }

    /// Deterministic encode-candidate order for [`TargetFormat::Auto`] under `intent` and `media`.
    ///
    /// Every preferred format is returned exactly once; the order is the order in which the
    /// engine tries encoders. The policy is a stable partition of the caller's preference list,
    /// so the caller's order still breaks ties inside each group:
    ///
    /// 1. **Requirements.** A format is *compatible* when it can carry what the source needs:
    ///    alpha (`media.has_alpha` under [`AlphaPolicy::Preserve`]), animation
    ///    ([`MediaKind::Animation`] unless [`SequencePolicy::FirstPresentation`]) and
    ///    lossless coding ([`Coding::Lossless`]). Incompatible formats move to the end instead of
    ///    being dropped, so a list that holds no compatible format keeps its previous behavior.
    /// 2. **Effort.** Under [`Effort::Fast`] (latency-bound realtime renders), compatible formats
    ///    whose still encoder is cheap come before compatible slow encoders
    ///    ([`is_slow_still_encoder`]: AVIF, JXL, HEIC). A list that holds only slow formats still
    ///    resolves to a slow format at fast effort; it never fails for lack of a fast one.
    ///    Under [`Effort::Balanced`] and [`Effort::Thorough`] compatible formats keep the caller's
    ///    order, so a list that puts AVIF/JXL first resolves to the high-compression format.
    ///
    /// [`TargetFormat::Exact`] and [`TargetFormat::Keep`] never consult this ordering: an explicit
    /// format is produced at every effort.
    #[must_use]
    pub fn resolve_for(&self, intent: &OutputIntent, media: &MediaEnvelope) -> Vec<ImageFormat> {
        let needs_alpha = media.has_alpha && matches!(intent.alpha, AlphaPolicy::Preserve);
        let needs_animation = matches!(media.kind, MediaKind::Animation)
            && !matches!(intent.sequence, SequencePolicy::FirstPresentation);
        let needs_lossless = matches!(intent.coding, Coding::Lossless);
        let compatible = |f: ImageFormat| {
            (!needs_alpha || f.supports_alpha())
                && (!needs_animation || f.supports_animation())
                && (!needs_lossless || f.supports_lossless())
        };
        let prefer_fast = matches!(intent.effort, Effort::Fast);

        let mut out = Vec::with_capacity(self.ordered.len());
        if prefer_fast {
            out.extend(
                self.ordered
                    .iter()
                    .copied()
                    .filter(|&f| compatible(f) && !is_slow_still_encoder(f)),
            );
            out.extend(
                self.ordered
                    .iter()
                    .copied()
                    .filter(|&f| compatible(f) && is_slow_still_encoder(f)),
            );
        } else {
            out.extend(self.ordered.iter().copied().filter(|&f| compatible(f)));
        }
        out.extend(self.ordered.iter().copied().filter(|&f| !compatible(f)));
        out
    }
}

/// Whether `format`'s still encoder is expensive at delivery quality (AVIF, JXL, HEIC).
///
/// Used by [`FormatPreferences::resolve_for`] to keep [`Effort::Fast`] renders on cheap encoders
/// (JPEG, WebP, PNG, GIF, ...) whenever the caller allows one. This is a policy class, not a
/// timing model: it does not depend on image size or on the codec effort setting.
#[must_use]
pub fn is_slow_still_encoder(format: ImageFormat) -> bool {
    matches!(
        format,
        ImageFormat::Avif | ImageFormat::Jxl | ImageFormat::Heic
    )
}

/// Target format selection for encoding or transcoding.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum TargetFormat {
    /// Encode to this exact still/animated image format.
    Exact(ImageFormat),
    /// Preserve the source's primary-lineage image format.
    Keep,
    /// Select the first admissible format from an explicit non-empty preference list.
    Auto(FormatPreferences),
    /// Encode to a video container + elementary bitstream codec tuple.
    #[cfg(feature = "media")]
    Video {
        /// Output media container (MP4, WebM, IVF, or custom).
        container: ContainerId,
        /// Output video bitstream codec (AV1, VP8, VP9, etc.).
        codec: MediaCodecId,
    },
}

/// Portable encoder compute effort tier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Effort {
    /// Lowest latency / fastest compression.
    Fast,
    /// Balanced speed and compression efficiency.
    #[default]
    Balanced,
    /// Maximum compression efficiency within budget.
    Thorough,
}

/// Portable perceptual quality profile tier.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum QualityLevel {
    /// Aggressive size reduction suitable for thumbnails/previews.
    Low,
    /// Good web delivery quality.
    #[default]
    Good,
    /// High fidelity photographic delivery.
    High,
    /// Near-visually-lossless delivery.
    VisuallyLossless,
}

impl QualityLevel {
    /// Frozen calibrated 0–100 quality mapping for this profile level and DPR.
    #[must_use]
    pub fn calibrated_quality(self, dpr: f32) -> f32 {
        let base: f32 = match self {
            Self::Low => 62.0,
            Self::Good => 82.0,
            Self::High => 90.0,
            Self::VisuallyLossless => 96.0,
        };
        let dpr_adj = if dpr.is_finite() && dpr > 1.0 {
            ((dpr - 1.0).min(2.0)) * 4.0
        } else {
            0.0
        };
        (base - dpr_adj).clamp(5.0, 100.0)
    }
}

/// Supported scalar perceptual quality metrics for [`Coding::AimFor`] and [`Coding::Verify`].
///
/// Score-only scalar APIs only; diagnostic diffmaps/heatmaps are never generated by default.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Metric {
    /// SSIMULACRA2 (higher is better, typical range `<= 100.0`).
    Ssimulacra2,
    /// Butteraugli max distance (lower is better, `>= 0.0`).
    ButteraugliMax,
    /// Zensim Profile A score (higher is better, `<= 100.0`).
    ZensimA,
    /// Zensim Profile B score (higher is better, `<= 100.0`).
    ZensimB,
}

/// Revision token for the one-shot heuristic seed estimate used by [`Coding::AimFor`].
///
/// [`Coding::AimFor`] maps a metric target to a single encoder quality seed without running
/// closed-loop verification. Hosts pinning a revision on `Coding::AimFor` must match this
/// identifier (or use [`Coding::Verify`] for closed-loop measured convergence).
pub const AIM_SEED_REVISION: &str = "zencodecs.aim_seed.v1";

impl Metric {
    /// Canonical lowercase wire token shared across `zencodecs`, `zenpipe`, and `imageflow`.
    #[must_use]
    pub const fn as_token(self) -> &'static str {
        match self {
            Self::Ssimulacra2 => "ssimulacra2",
            Self::ButteraugliMax => "butteraugli_max",
            Self::ZensimA => "zensim_a",
            Self::ZensimB => "zensim_b",
        }
    }

    /// Whether higher scalar values indicate better visual fidelity.
    #[must_use]
    pub const fn higher_is_better(self) -> bool {
        match self {
            Self::Ssimulacra2 | Self::ZensimA | Self::ZensimB => true,
            Self::ButteraugliMax => false,
        }
    }

    /// Ideal score for two identical images.
    #[must_use]
    pub const fn perfect_score(self) -> f64 {
        if self.higher_is_better() { 100.0 } else { 0.0 }
    }

    /// Validate that `value` is finite and lies within the metric's mathematical domain.
    pub fn validate_target_value(self, value: f32) -> EngineResult<()> {
        if !value.is_finite() {
            return Err(at!(EngineError::simple(
                Stage::Inspect,
                Failure::InvalidRequest,
                "metric target value must be finite",
            )));
        }
        let valid = match self {
            Self::Ssimulacra2 | Self::ZensimA | Self::ZensimB => value <= 100.0,
            Self::ButteraugliMax => value >= 0.0,
        };
        if !valid {
            return Err(at!(EngineError::simple(
                Stage::Inspect,
                Failure::InvalidRequest,
                "metric target value is outside metric domain",
            )));
        }
        Ok(())
    }

    /// Check whether `observed` satisfies `target` (f32 compatibility helper).
    #[must_use]
    pub fn satisfies(self, observed: f32, target: f32) -> bool {
        self.satisfies_f64(f64::from(observed), f64::from(target))
    }

    /// Check whether native `f64` `observed` satisfies `target` without `f32` rounding drift.
    #[must_use]
    pub fn satisfies_f64(self, observed: f64, target: f64) -> bool {
        if !observed.is_finite() || !target.is_finite() {
            return false;
        }
        if self.higher_is_better() {
            observed >= target
        } else {
            observed <= target
        }
    }
}

/// Validated scalar metric target for calibrated aim or closed-loop verification.
///
/// Target thresholds are stored as `f32` on the portable request struct; closed-loop
/// verification compares native `f64` scorer observations against `f64::from(self.value)`
/// to prevent narrowing false passes.
#[derive(Clone, Debug, PartialEq)]
pub struct MetricTarget {
    /// Metric identifier.
    pub metric: Metric,
    /// Optional pinned scorer or calibration revision string.
    pub revision: Option<String>,
    /// Target scalar value (finite, within metric domain).
    pub value: f32,
}

impl MetricTarget {
    /// Construct a validated metric target.
    pub fn new(metric: Metric, value: f32) -> EngineResult<Self> {
        metric.validate_target_value(value)?;
        Ok(Self {
            metric,
            revision: None,
            value,
        })
    }

    /// Re-validate domain and pinned revision consistency (guards struct literal construction).
    pub fn validate(&self) -> EngineResult<()> {
        self.metric.validate_target_value(self.value)?;
        if let Some(ref rev) = self.revision
            && rev.trim().is_empty()
        {
            return Err(at!(EngineError::simple(
                Stage::Inspect,
                Failure::InvalidRequest,
                "metric target revision pin must not be empty",
            )));
        }
        Ok(())
    }

    /// Pin an exact scorer revision string.
    #[must_use]
    pub fn with_revision(mut self, revision: impl Into<String>) -> Self {
        self.revision = Some(revision.into());
        self
    }
}

/// Stable identity metadata for a registered [`MetricScorer`] (portable mirror of `zenpsy-api`'s `MetricId`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MetricScorerMetadata {
    /// Metric family (e.g. `"zensim"`, `"ssimulacra2"`, `"butteraugli"`).
    pub family: &'static str,
    /// Optional variant within the family (e.g. `Some("zensim-a")`).
    pub variant: Option<&'static str>,
    /// Reproduced reference specification or model weight provenance (empty when unset).
    pub reference: String,
    /// Implementing crate name (`CARGO_PKG_NAME`).
    pub crate_name: &'static str,
    /// Implementing crate version (`CARGO_PKG_VERSION`).
    pub crate_version: &'static str,
    /// Numeric score definition revision (distinct from crate version).
    pub score_revision: u32,
    /// Compute backend label (`"cpu"` or GPU API name).
    pub backend: &'static str,
    /// Optional build identifier.
    pub build: Option<&'static str>,
    /// Sorted score-affecting configuration key/value pairs.
    pub config: Vec<(String, String)>,
}

/// Job-local prepared perceptual metric scorer holding a precomputed reference and reusable
/// scratch across repeated candidate trials in [`Coding::Verify`].
///
/// Strictly score-only; never allocates diagnostic diffmaps.
pub trait PreparedMetricScorer: Send {
    /// Score `candidate` (in the parent scorer's `comparison_format()`) against the
    /// prepared reference, returning the native `f64` scalar score.
    fn score_candidate_f64(
        &mut self,
        candidate: PixelView<'_>,
        resources: &JobResources,
    ) -> EngineResult<f64>;
}

/// Score-only scalar perceptual metric provider for [`Coding::Verify`] and direct comparison.
///
/// Only scalar scores are returned; diffmaps and diagnostic arrays are never produced.
pub trait MetricScorer: Send + Sync {
    /// Metric computed by this scorer.
    fn metric(&self) -> Metric;
    /// Stable revision identifier recorded in reports and cache keys.
    fn revision(&self) -> &'static str;
    /// Pixel format expected for both `reference` and `candidate` rasters.
    fn comparison_format(&self) -> PixelFormat;
    /// Score `candidate` against `reference` (both in `comparison_format()`).
    fn score(
        &self,
        reference: PixelView<'_>,
        candidate: PixelView<'_>,
        resources: &JobResources,
    ) -> EngineResult<f32>;

    /// Score `candidate` against `reference`, returning the native `f64` scalar score.
    ///
    /// Default widens [`Self::score`] to `f64` for compatibility with legacy scorers.
    fn score_f64(
        &self,
        reference: PixelView<'_>,
        candidate: PixelView<'_>,
        resources: &JobResources,
    ) -> EngineResult<f64> {
        self.score(reference, candidate, resources).map(f64::from)
    }

    /// Optionally prepare `reference` once for repeated candidate scoring during [`Coding::Verify`].
    ///
    /// Returning `Ok(None)` falls back to cold per-trial scoring via [`Self::score_f64`].
    fn prepare_reference(
        &self,
        _reference: PixelView<'_>,
        _resources: &JobResources,
    ) -> EngineResult<Option<Box<dyn PreparedMetricScorer>>> {
        Ok(None)
    }

    /// Conservative upper bound on bytes retained by prepared reference state plus scoring scratch.
    fn estimated_scratch_bytes(&self, width: u32, height: u32) -> u64 {
        u64::from(width.max(8))
            .saturating_mul(u64::from(height.max(8)))
            .saturating_mul(16)
    }

    /// Optional structured identity metadata mirroring `zenpsy-api::MetricId`.
    fn metadata(&self) -> Option<MetricScorerMetadata> {
        None
    }
}

/// Portable encoding fidelity / coding mode.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub enum Coding {
    /// Use calibrated balanced quality for lossy formats or registered lossless default.
    #[default]
    Auto,
    /// Calibrated perceptual quality on the canonical `0.0..=100.0` scale.
    CalibratedQuality(f32),
    /// Named perceptual profile adjusted for device pixel ratio (`dpr`).
    QualityProfile {
        /// Quality tier.
        level: QualityLevel,
        /// Target device pixel ratio (e.g. `1.0`, `2.0`).
        dpr: f32,
    },
    /// One-shot heuristic estimate targeting a scalar perceptual metric (no verification loop).
    ///
    /// Uses the pinned clamped seed heuristic (`AIM_SEED_REVISION = "zencodecs.aim_seed.v1"`),
    /// recording requested metric, target, revision, and estimated quality in [`RouteReport`]
    /// without measuring the encoded output. Use [`Coding::Verify`] for closed-loop verification.
    AimFor(MetricTarget),
    /// Closed-loop verified still-SDR encode converging on a scalar metric target.
    Verify(MetricTarget),
    /// Mathematically lossless pixel preservation.
    Lossless,
    /// Lossless when source is known lossless, Good calibrated quality when source is lossy.
    LosslessOrKeep,
    /// Byte-exact passthrough (requires same format and compatible metadata/orientation policy).
    KeepBytes,
    /// Byte-exact JPEG recovery across JPEG ↔ JXL reconstruction routes.
    ExactJpegRoundTrip,
}

/// Chroma subsampling policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ChromaSampling {
    /// 4:4:4 (no chroma subsampling).
    Cs444,
    /// 4:2:2 (horizontal chroma subsampling).
    Cs422,
    /// 4:2:0 (horizontal and vertical chroma subsampling).
    Cs420,
}

/// Chroma handling intent.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ChromaPolicy {
    /// Let the encoder choose based on quality/format.
    #[default]
    Auto,
    /// Preserve known source subsampling where representable.
    Preserve,
    /// Require an exact coded chroma grid.
    Require(ChromaSampling),
}

/// Alpha handling intent at encode time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum AlphaPolicy {
    /// Preserve alpha if present; refuse opaque-only target when alpha is non-opaque.
    #[default]
    Preserve,
    /// Require input to be opaque (refuse non-opaque alpha).
    RequireOpaque,
    /// Composite alpha onto an sRGB matte color in linear light.
    FlattenSrgb([u8; 3]),
}

/// Embedded orientation handling at decode ingress.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DecodeOrientation {
    /// Apply embedded EXIF/container D4 orientation once to upright samples.
    #[default]
    Apply,
    /// Keep stored sample order and retain pending embedded orientation metadata.
    KeepStored,
    /// Ignore embedded orientation metadata.
    Ignore,
}

/// Orientation emission mode at encode egress.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum OrientationMode {
    /// Bake display orientation into upright pixels and emit identity orientation.
    #[default]
    Bake,
    /// Preserve stored sample order and require an orientation carrier tag.
    PreserveStored,
}

/// Metadata retention policy distinguishing semantic `Preserve` from byte-exact `PreserveBytes`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum MetadataPolicy {
    /// Web delivery default: keep display-critical fields and supported rights, drop tracking EXIF.
    #[default]
    Web,
    /// Semantic preservation: keep descriptive metadata and allow required structural rewrites
    /// (for example reconciling EXIF orientation after baking rotation).
    Preserve,
    /// Byte-exact preservation: refuse if ANY rewrite is required (including EXIF orientation
    /// rewrite) or if the target container lacks a faithful carrier.
    PreserveBytes,
    /// Keep only color signaling and orientation metadata.
    ColorAndRotation,
    /// Strip all optional descriptive metadata while keeping truthful color/dimension carriers.
    StripAll,
    /// Explicit per-field retention bitmask.
    Custom(MetadataFields),
}

impl MetadataPolicy {
    /// Lower to `zencodec::MetadataPolicy` for codec-level metadata filtering.
    #[must_use]
    pub fn to_zencodec(self) -> zencodec::MetadataPolicy {
        match self {
            Self::Web => zencodec::MetadataPolicy::Web,
            Self::Preserve | Self::PreserveBytes => zencodec::MetadataPolicy::PreserveExact,
            Self::ColorAndRotation => zencodec::MetadataPolicy::ColorAndRotation,
            Self::StripAll => zencodec::MetadataPolicy::Custom(MetadataFields::DISCARD_ALL),
            Self::Custom(fields) => zencodec::MetadataPolicy::Custom(fields),
        }
    }

    /// Whether this policy forbids any rewrite of retained descriptive payloads (including EXIF orientation).
    #[must_use]
    pub const fn requires_byte_exact_payloads(self) -> bool {
        matches!(self, Self::PreserveBytes)
    }
}

/// Animation / video timing exactness policy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum TimingPolicy {
    /// Require exact rational duration representation (refuse quantization).
    #[default]
    Exact,
    /// Quantize cumulative endpoints with ties-toward-positive-infinity, bounded by `max_boundary_error`.
    QuantizeEndpoints {
        /// Maximum allowed timing error at any frame boundary (including total duration).
        max_boundary_error: FrameDuration,
    },
}

/// Normalized loop-count fact or target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LoopCount {
    /// Carrier did not specify a loop count.
    #[default]
    Unspecified,
    /// Loop forever.
    Infinite,
    /// Total play count including the first presentation (`1` = play once, no repeat).
    Plays(NonZeroU32),
}

impl LoopCount {
    /// Play once (single pass — canonical for video containers without repeat metadata).
    #[must_use]
    pub const fn once() -> Self {
        Self::Plays(NonZeroU32::MIN)
    }
}

/// Loop-count handling policy across animation and video transcodes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum LoopPolicy {
    /// Preserve source loop count (refuses when destination container cannot represent it).
    #[default]
    Preserve,
    /// Explicitly override output loop count (e.g. `LoopCount::once()` for animation -> video).
    Set(LoopCount),
}

/// Multi-frame / sequence preservation policy.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SequencePolicy {
    /// Preserve all presentations with the specified timing and loop policies.
    Preserve {
        /// Exact or bounded endpoint quantization timing rule.
        timing: TimingPolicy,
        /// Loop preservation or explicit override.
        loops: LoopPolicy,
    },
    /// Explicitly select only the first presentation (still poster).
    FirstPresentation,
}

impl Default for SequencePolicy {
    fn default() -> Self {
        Self::Preserve {
            timing: TimingPolicy::Exact,
            loops: LoopPolicy::Preserve,
        }
    }
}

/// Non-video track disposition when transcoding media containers.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum TrackPolicy {
    /// Preserve all compatible tracks; refuse if destination cannot carry present audio/side tracks.
    #[default]
    Preserve,
    /// Explicitly select one video track and optional side tracks to stream-copy.
    Select {
        /// Zero-based video track index.
        video: u32,
        /// Additional track indices to copy verbatim.
        copy: Vec<u32>,
    },
    /// Explicitly drop non-video tracks (required when converting audio-bearing video to still/animation/IVF).
    DropNonVideo,
}

/// Custom Blender AgX + ASC CDL display look parameters.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct AgxCustomLook {
    /// Pre-exposure shift in EV stops (`2^exposure_ev`), applied in scene-linear light.
    pub exposure_ev: f32,
    /// Per-channel ASC CDL slope in AgX log-contrast space (`[1.0; 3]` = neutral).
    pub slope: [f32; 3],
    /// Per-channel ASC CDL offset in AgX log-contrast space (`[0.0; 3]` = neutral).
    pub offset: [f32; 3],
    /// Per-channel ASC CDL power in AgX log-contrast space (`[1.0; 3]` = neutral).
    pub power: [f32; 3],
    /// Post-CDL BT.709 luma saturation (`1.0` = neutral, `1.4` = Punchy, `0.0` = monochrome).
    pub saturation: f32,
}

impl Default for AgxCustomLook {
    fn default() -> Self {
        Self::default_agx()
    }
}

impl AgxCustomLook {
    /// Neutral Blender AgX (no CDL look grading).
    #[must_use]
    pub const fn default_agx() -> Self {
        Self {
            exposure_ev: 0.0,
            slope: [1.0, 1.0, 1.0],
            offset: [0.0, 0.0, 0.0],
            power: [1.0, 1.0, 1.0],
            saturation: 1.0,
        }
    }

    /// Blender AgX Punchy look (increased contrast & 1.4x saturation).
    #[must_use]
    pub const fn punchy() -> Self {
        Self {
            exposure_ev: 0.0,
            slope: [1.0, 1.0, 1.0],
            offset: [0.0, 0.0, 0.0],
            power: [1.35, 1.35, 1.35],
            saturation: 1.4,
        }
    }

    /// Blender AgX Golden look (warm highlight roll-off, reduced blue slope).
    #[must_use]
    pub const fn golden() -> Self {
        Self {
            exposure_ev: 0.0,
            slope: [1.0, 0.9, 0.5],
            offset: [0.0, 0.0, 0.0],
            power: [0.8, 0.8, 0.8],
            saturation: 1.3,
        }
    }

    /// Cinema Warm AgX display look (gentle shadow lift, warm highlights, filmic contrast).
    #[must_use]
    pub const fn cinema_warm() -> Self {
        Self {
            exposure_ev: 0.15,
            slope: [1.06, 0.98, 0.84],
            offset: [0.008, 0.002, -0.005],
            power: [1.18, 1.15, 1.12],
            saturation: 1.22,
        }
    }

    /// Neon Cyber AgX display look (crisp contrast, cool shadows, vivid neon saturation).
    #[must_use]
    pub const fn neon_cyber() -> Self {
        Self {
            exposure_ev: 0.25,
            slope: [1.04, 1.02, 1.12],
            offset: [-0.008, 0.0, 0.015],
            power: [1.28, 1.25, 1.18],
            saturation: 1.45,
        }
    }

    /// Returns `true` when all parameters are finite and within valid physical bounds.
    #[must_use]
    pub fn validate(&self) -> bool {
        self.exposure_ev.is_finite()
            && self.exposure_ev.abs() <= 16.0
            && self.slope.iter().all(|v| v.is_finite() && *v >= 0.0)
            && self.offset.iter().all(|v| v.is_finite() && v.abs() <= 2.0)
            && self.power.iter().all(|v| v.is_finite() && *v > 0.0)
            && self.saturation.is_finite()
            && self.saturation >= 0.0
    }
}

/// Tone-mapping operator choice.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ToneMapMethod {
    /// ITU-R BT.2408 EETF.
    #[default]
    Bt2408,
    /// ITU-R BT.2446 Method A.
    Bt2446A,
    /// ITU-R BT.2446 Method B.
    Bt2446B,
    /// ITU-R BT.2446 Method C.
    Bt2446C,
    /// Display-referred Möbius curve (`zentone::Mobius`).
    Mobius,
    /// Filmic rational spline (`zentone::FilmicSpline`).
    FilmicSpline,
    /// Blender AgX default look (`zentone::ToneMapCurve::Agx(AgxLook::Default)`).
    AgxDefault,
    /// Blender AgX Punchy look (`zentone::ToneMapCurve::Agx(AgxLook::Punchy)`).
    AgxPunchy,
    /// Blender AgX Golden look (`zentone::ToneMapCurve::Agx(AgxLook::Golden)`).
    AgxGolden,
    /// Custom AgX + ASC CDL display transform (`ToneMap::agx_custom`).
    AgxCustom,
    /// ACES AP1 RRT+ODT fit (`zentone::ToneMapCurve::AcesAp1`).
    AcesAp1,
    /// Hable filmic curve (`zentone::ToneMapCurve::HableFilmic`).
    HableFilmic,
    /// Narkowicz filmic curve (`zentone::ToneMapCurve::Narkowicz`).
    Narkowicz,
    /// Hard linear clamp to `[0, 1]` (reference baseline for visual comparison).
    Clamp,
}

/// Gamut mapping mode during tone mapping or color conversion.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GamutMode {
    /// Preserve source gamut primaries where representable.
    #[default]
    Preserve,
    /// Hard clip out-of-gamut values to destination gamut.
    Clip,
    /// Soft perceptual gamut compression.
    Compress,
}

/// Complete HDR-to-SDR (or display-referred) tone-map render specification.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ToneMap {
    /// Tone-mapping method.
    pub method: ToneMapMethod,
    /// Target primaries.
    pub target_primaries: Primaries,
    /// Source peak acquisition mode.
    pub source_peak: PeakSource,
    /// Reference diffuse white in cd/m².
    pub white: DiffuseWhite,
    /// Target display peak luminance in cd/m².
    pub target_peak: Nits,
    /// Optional HLG display rendering parameters.
    pub hlg: Option<HlgRendering>,
    /// Gamut handling.
    pub gamut: GamutMode,
    /// Optional custom AgX + ASC CDL look parameters (used by [`ToneMapMethod::AgxCustom`]).
    pub agx_custom: Option<AgxCustomLook>,
}

impl ToneMap {
    /// Construct a validated SDR render specification.
    pub fn sdr(
        method: ToneMapMethod,
        source_peak: PeakSource,
        white: DiffuseWhite,
        target_peak: Nits,
    ) -> EngineResult<Self> {
        if !target_peak.nits().is_finite()
            || target_peak.nits() <= 0.0
            || white.nits() > target_peak.nits()
        {
            return Err(at!(EngineError::simple(
                Stage::Inspect,
                Failure::InvalidRequest,
                "tone-map target_peak must be positive finite and >= diffuse white",
            )));
        }
        Ok(Self {
            method,
            target_primaries: Primaries::Bt709,
            source_peak,
            white,
            target_peak,
            hlg: None,
            gamut: GamutMode::Preserve,
            agx_custom: None,
        })
    }

    /// Set target primaries.
    #[must_use]
    pub const fn with_target_primaries(mut self, primaries: Primaries) -> Self {
        self.target_primaries = primaries;
        self
    }

    /// Set HLG display rendering parameters.
    #[must_use]
    pub const fn with_hlg(mut self, hlg: HlgRendering) -> Self {
        self.hlg = Some(hlg);
        self
    }

    /// Set gamut mapping mode.
    #[must_use]
    pub const fn with_gamut(mut self, gamut: GamutMode) -> Self {
        self.gamut = gamut;
        self
    }

    /// Attach custom AgX + ASC CDL display parameters.
    #[must_use]
    pub const fn with_agx_custom(mut self, look: AgxCustomLook) -> Self {
        self.agx_custom = Some(look);
        self
    }
}

/// Tone-mapping authorization at encode time.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub enum ToneMapPolicy {
    /// Require an HDR-capable destination for HDR input (no implicit SDR flattening).
    #[default]
    RequireCompatible,
    /// Explicitly authorize tone mapping to SDR using the supplied render specification.
    MapToSdr(ToneMap),
}

/// Target rendition when reconstructing from a gain map.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum GainMapRendition {
    /// Base rendition (no gain applied).
    Base,
    /// Alternate endpoint rendition.
    Alternate,
    /// Target display headroom in stops (`log2(peak / white)`).
    DisplayHeadroomStops(f32),
}

/// Spatial registration fidelity when carrying a gain map through transforms.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GainMapFidelity {
    /// Allow only exact registration (identity, D4, or phase-exact lattice crop).
    #[default]
    ExactRegistration,
    /// Explicitly permit resampling the gain map to match output geometry.
    Resample,
}

/// Gain-map processing action.
#[derive(Clone, Copy, Debug, PartialEq)]
#[non_exhaustive]
pub enum GainMapAction {
    /// Keep only the base rendition and drop the auxiliary gain map.
    BaseOnly,
    /// Reconstruct a single rendition from base + gain map.
    Reconstruct {
        /// Desired output rendition / headroom.
        rendition: GainMapRendition,
    },
    /// Carry the base + gain map pair together.
    Carry {
        /// Registration fidelity requirement.
        fidelity: GainMapFidelity,
    },
}

/// Gain-map policy at encode time.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GainMapEncodePolicy {
    /// Preserve a valid gain map if present and representable; refuse silent drop.
    #[default]
    Preserve,
    /// Require a gain map to be present and encoded.
    Require,
    /// Explicitly drop any gain map (keep base only).
    Drop,
}

/// Enforcement strictness for format-level [`CodecOptions`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum OptionMode {
    /// Warn on unsupported keys without failing selection.
    #[default]
    Advisory,
    /// Exclude candidates that cannot honor all declared options.
    Strict,
}

/// Typed scalar option value inside versioned format [`CodecOptions`].
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum OptionValue {
    /// Boolean option (e.g. `progressive: true`).
    Bool(bool),
    /// Signed 64-bit integer option.
    Int(i64),
    /// Finite floating-point option.
    Float(f64),
    /// Short string token option.
    Text(String),
}

/// Versioned format-level bitstream options (never backend crate types).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct CodecOptions {
    /// Enforcement strictness (`Advisory` default).
    pub mode: OptionMode,
    /// Key-value options keyed by versioned format namespace (e.g. `"org.imazen.jpeg/v1"`).
    pub namespaces: BTreeMap<String, BTreeMap<String, OptionValue>>,
}

impl CodecOptions {
    /// Create empty advisory options.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Set strictness mode.
    #[must_use]
    pub const fn with_mode(mut self, mode: OptionMode) -> Self {
        self.mode = mode;
        self
    }

    /// Insert a typed option in a versioned namespace.
    pub fn set(
        mut self,
        namespace: impl Into<String>,
        key: impl Into<String>,
        value: OptionValue,
    ) -> Self {
        self.namespaces
            .entry(namespace.into())
            .or_default()
            .insert(key.into(), value);
        self
    }
}

/// Output publication schedule.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum PublicationMode {
    /// Stage complete output privately, verify postconditions, then publish.
    #[default]
    Verified,
    /// Stream verified byte chunks incrementally before EOF (forbids post-EOF verification).
    Incremental,
}

/// Target pixel color policy.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ColorTarget {
    /// Preserve active pixel color space where representable.
    #[default]
    Preserve,
    /// Convert to the specified pixel format before encoding.
    ConvertTo(PixelFormat),
}

/// Handling of inputs with genuinely unspecified color space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum UnspecifiedColor {
    /// Refuse unspecified color if conversion requires a known space.
    #[default]
    Refuse,
    /// Assume sRGB for genuinely unspecified RGB/gray samples (recorded in trace).
    AssumeSrgb,
}

/// Complete portable encode/transcode intent.
#[derive(Clone, Debug, PartialEq)]
pub struct OutputIntent {
    /// Target format or video container+codec tuple.
    pub target: TargetFormat,
    /// Quality / lossless / metric / passthrough mode.
    pub coding: Coding,
    /// Compute effort tier.
    pub effort: Effort,
    /// Chroma subsampling intent.
    pub chroma: ChromaPolicy,
    /// Alpha handling intent.
    pub alpha: AlphaPolicy,
    /// Orientation mode at egress.
    pub orientation: OrientationMode,
    /// Target pixel color space.
    pub color: ColorTarget,
    /// Handling of genuinely unspecified source color.
    pub unspecified_color: UnspecifiedColor,
    /// Color carrier emission policy.
    pub color_emit: ColorEmitPolicy,
    /// HDR tone-mapping authorization.
    pub tone_map: ToneMapPolicy,
    /// Gain-map policy.
    pub gain_map: GainMapEncodePolicy,
    /// Metadata retention policy (`Preserve` vs `PreserveBytes` vs `Web` etc.).
    pub metadata: MetadataPolicy,
    /// Sequence / timing / loop preservation policy.
    pub sequence: SequencePolicy,
    /// Non-video track disposition (audio/subtitles/side tracks).
    pub tracks: TrackPolicy,
    /// Publication schedule (`Verified` vs `Incremental`).
    pub publication: PublicationMode,
    /// Versioned format-level bitstream options.
    pub codec_options: CodecOptions,
}

impl OutputIntent {
    /// Construct an [`OutputIntent`] with conservative, truthful defaults:
    /// `Auto` coding, `Balanced` effort, `Preserve` alpha/color/HDR/gain-map/sequence,
    /// `Bake` orientation, `MetadataPolicy::Web`, `PublicationMode::Verified`.
    #[must_use]
    pub fn new(target: TargetFormat) -> Self {
        Self {
            target,
            coding: Coding::Auto,
            effort: Effort::Balanced,
            chroma: ChromaPolicy::Auto,
            alpha: AlphaPolicy::Preserve,
            orientation: OrientationMode::Bake,
            color: ColorTarget::Preserve,
            unspecified_color: UnspecifiedColor::Refuse,
            color_emit: ColorEmitPolicy::Balanced,
            tone_map: ToneMapPolicy::RequireCompatible,
            gain_map: GainMapEncodePolicy::Preserve,
            metadata: MetadataPolicy::Web,
            sequence: SequencePolicy::default(),
            tracks: TrackPolicy::Preserve,
            publication: PublicationMode::Verified,
            codec_options: CodecOptions::new(),
        }
    }

    /// Convenience constructor targeting an exact image format.
    #[must_use]
    pub fn format(format: ImageFormat) -> Self {
        Self::new(TargetFormat::Exact(format))
    }

    /// Convenience constructor targeting a video container and codec tuple.
    #[cfg(feature = "media")]
    #[must_use]
    pub fn video(container: ContainerId, codec: MediaCodecId) -> Self {
        Self::new(TargetFormat::Video { container, codec })
    }

    /// Set coding mode.
    #[must_use]
    pub fn with_coding(mut self, coding: Coding) -> Self {
        self.coding = coding;
        self
    }

    /// Set compute effort tier.
    #[must_use]
    pub const fn with_effort(mut self, effort: Effort) -> Self {
        self.effort = effort;
        self
    }

    /// Set chroma handling policy.
    #[must_use]
    pub const fn with_chroma(mut self, chroma: ChromaPolicy) -> Self {
        self.chroma = chroma;
        self
    }

    /// Set alpha handling policy.
    #[must_use]
    pub const fn with_alpha(mut self, alpha: AlphaPolicy) -> Self {
        self.alpha = alpha;
        self
    }

    /// Set output orientation mode.
    #[must_use]
    pub const fn with_orientation(mut self, orientation: OrientationMode) -> Self {
        self.orientation = orientation;
        self
    }

    /// Set target pixel color space.
    #[must_use]
    pub fn with_color(mut self, color: ColorTarget) -> Self {
        self.color = color;
        self
    }

    /// Set unspecified-color handling.
    #[must_use]
    pub const fn with_unspecified_color(mut self, mode: UnspecifiedColor) -> Self {
        self.unspecified_color = mode;
        self
    }

    /// Set color carrier emission policy.
    #[must_use]
    pub const fn with_color_emit(mut self, emit: ColorEmitPolicy) -> Self {
        self.color_emit = emit;
        self
    }

    /// Set HDR tone-map policy.
    #[must_use]
    pub const fn with_tone_map(mut self, tone_map: ToneMapPolicy) -> Self {
        self.tone_map = tone_map;
        self
    }

    /// Set gain-map encode policy.
    #[must_use]
    pub const fn with_gain_map(mut self, gain_map: GainMapEncodePolicy) -> Self {
        self.gain_map = gain_map;
        self
    }

    /// Set metadata retention policy.
    #[must_use]
    pub const fn with_metadata(mut self, metadata: MetadataPolicy) -> Self {
        self.metadata = metadata;
        self
    }

    /// Set sequence / timing / loop preservation policy.
    #[must_use]
    pub const fn with_sequence(mut self, sequence: SequencePolicy) -> Self {
        self.sequence = sequence;
        self
    }

    /// Set non-video track policy.
    #[must_use]
    pub fn with_tracks(mut self, tracks: TrackPolicy) -> Self {
        self.tracks = tracks;
        self
    }

    /// Set publication schedule (`Verified` vs `Incremental`).
    #[must_use]
    pub const fn with_publication(mut self, publication: PublicationMode) -> Self {
        self.publication = publication;
        self
    }

    /// Set versioned format-level codec options.
    #[must_use]
    pub fn with_codec_options(mut self, options: CodecOptions) -> Self {
        self.codec_options = options;
        self
    }

    /// Validate internal semantic consistency before touching any input bytes.
    pub fn validate(&self) -> EngineResult<()> {
        match &self.coding {
            Coding::CalibratedQuality(q) => {
                if !q.is_finite() || !(0.0..=100.0).contains(q) {
                    return Err(at!(EngineError::simple(
                        Stage::Inspect,
                        Failure::InvalidRequest,
                        "calibrated_quality must be finite in 0..=100",
                    )));
                }
            }
            Coding::QualityProfile { dpr, .. } => {
                if !dpr.is_finite() || *dpr <= 0.0 {
                    return Err(at!(EngineError::simple(
                        Stage::Inspect,
                        Failure::InvalidRequest,
                        "quality_profile dpr must be positive finite",
                    )));
                }
            }
            Coding::Lossless => {
                if matches!(self.alpha, AlphaPolicy::FlattenSrgb(_)) {
                    return Err(at!(EngineError::simple(
                        Stage::Inspect,
                        Failure::InvalidRequest,
                        "Lossless conflicts with alpha matte flattening",
                    )));
                }
                if matches!(self.tone_map, ToneMapPolicy::MapToSdr(_)) {
                    return Err(at!(EngineError::simple(
                        Stage::Inspect,
                        Failure::InvalidRequest,
                        "Lossless conflicts with HDR tone mapping",
                    )));
                }
                if matches!(
                    self.chroma,
                    ChromaPolicy::Require(ChromaSampling::Cs420 | ChromaSampling::Cs422)
                ) {
                    return Err(at!(EngineError::simple(
                        Stage::Inspect,
                        Failure::InvalidRequest,
                        "Lossless conflicts with subsampled chroma requirement",
                    )));
                }
            }
            Coding::AimFor(target) => {
                target.validate()?;
            }
            Coding::Verify(target) => {
                target.validate()?;
                if matches!(self.publication, PublicationMode::Incremental) {
                    return Err(at!(EngineError::simple(
                        Stage::Inspect,
                        Failure::InvalidRequest,
                        "Verify requires PublicationMode::Verified (cannot stream before scoring)",
                    )));
                }
            }
            Coding::ExactJpegRoundTrip => {
                if matches!(self.publication, PublicationMode::Incremental) {
                    return Err(at!(EngineError::simple(
                        Stage::Inspect,
                        Failure::InvalidRequest,
                        "ExactJpegRoundTrip requires PublicationMode::Verified",
                    )));
                }
            }
            _ => {}
        }
        Ok(())
    }
}

mod helpers;
mod ops;
mod transcode;
mod types;
use helpers::*;
pub use types::*;

#[cfg(test)]
mod tests;
