//! High-level bytes-in → bytes-out image processing job.
//!
//! [`ImageJob`] is the primary consumer-facing API for processing images.
//! It handles the full pipeline: **probe → decode → CMS → pipeline → encode**,
//! so consumers only need to provide input bytes, processing nodes, and
//! encoding intent.
//!
//! # Multi-IO support
//!
//! Jobs support multiple named I/O slots via integer `io_id` keys. Each slot
//! can be an input (image bytes) or an output (receives encoded bytes).
//! Non-image I/O slots (JSON metadata, watermark images, etc.) are also
//! supported.
//!
//! # Example
//!
//! ```ignore
//! use zenpipe::job::{ImageJob, IoSlot};
//! use zencodecs::CodecIntent;
//!
//! let result = ImageJob::new()
//!     .add_input(0, image_bytes)
//!     .add_output(1)
//!     .with_nodes(&nodes)
//!     .with_intent(CodecIntent::default())
//!     .run()?;
//!
//! let encoded = result.get_output(1).unwrap();
//! ```

use alloc::boxed::Box;
use alloc::string::{String, ToString};
use alloc::vec::Vec;

use hashbrown::HashMap;

use crate::Source;
use crate::bridge::NodeConverter;
use whereat::ResultAtExt as _;
#[allow(unused_imports)]
use whereat::at;
#[allow(unused_imports)]
use whereat::at_crate;

use crate::error::PipeError;
use crate::limits::Limits;
pub use crate::orchestrate::OrientationMode;

// ─── I/O slot model ───

/// An I/O slot in the job. Each slot is identified by an `io_id` (i32).
#[derive(Clone)]
pub enum IoSlot {
    /// Input bytes (image data, watermark, metadata, etc.).
    Input(Vec<u8>),
    /// Output placeholder — will be filled with encoded bytes after the job runs.
    Output,
}

/// Result of a single encode operation within a job.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct EncodeResult {
    /// The I/O ID this output was written to.
    pub io_id: i32,
    /// Encoded image bytes.
    pub bytes: Vec<u8>,
    /// Output width in pixels.
    pub width: u32,
    /// Output height in pixels.
    pub height: u32,
    /// Output image format.
    pub format: zencodecs::ImageFormat,
    /// MIME type of the encoded output (e.g., `"image/jpeg"`).
    pub mime_type: String,
    /// File extension (e.g., `"jpg"`).
    pub extension: String,
}

/// Information about a decoded input source.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct DecodeInfo {
    /// The I/O ID of the input.
    pub io_id: i32,
    /// Width of the source image.
    pub width: u32,
    /// Height of the source image.
    pub height: u32,
    /// Detected image format.
    pub format: zencodec::ImageFormat,
    /// Whether the source has meaningful alpha.
    pub has_alpha: bool,
    /// Whether the source is animated.
    pub has_animation: bool,
    /// Preferred MIME type.
    pub mime_type: String,
}

impl DecodeInfo {
    /// Human-readable format name (e.g., "JPEG", "PNG", "WebP").
    pub fn format_name(&self) -> &'static str {
        match self.format {
            zencodec::ImageFormat::Jpeg => "JPEG",
            zencodec::ImageFormat::Png => "PNG",
            zencodec::ImageFormat::WebP => "WebP",
            zencodec::ImageFormat::Gif => "GIF",
            zencodec::ImageFormat::Avif => "AVIF",
            zencodec::ImageFormat::Jxl => "JPEG XL",
            zencodec::ImageFormat::Heic => "HEIC",
            zencodec::ImageFormat::Bmp => "BMP",
            zencodec::ImageFormat::Tiff => "TIFF",
            _ => "Unknown",
        }
    }

    /// Bits per pixel (file size relative to pixel count).
    pub fn bits_per_pixel(&self, file_size: usize) -> f64 {
        let pixels = self.width as f64 * self.height as f64;
        if pixels == 0.0 {
            0.0
        } else {
            (file_size as f64 * 8.0) / pixels
        }
    }
}

/// Internal decoded pixel buffer for [`compare`].
struct RawDecodedPixels {
    data: Vec<u8>,
    width: u32,
    height: u32,
}

/// Result of comparing two images.
#[derive(Clone, Debug)]
pub struct CompareResult {
    /// Peak signal-to-noise ratio in dB. `f64::INFINITY` if identical.
    pub psnr: f64,
    /// Width of image A.
    pub width_a: u32,
    /// Height of image A.
    pub height_a: u32,
    /// Width of image B.
    pub width_b: u32,
    /// Height of image B.
    pub height_b: u32,
    /// Whether dimensions differ.
    pub dimensions_differ: bool,
}

/// Compare two images by decoding both and computing PSNR.
///
/// Both images are decoded to RGBA8. If dimensions differ, comparison
/// uses the overlapping region and `dimensions_differ` is set.
pub fn compare(a: &[u8], b: &[u8]) -> crate::PipeResult<CompareResult> {
    let dec_a = decode_pixels_raw(a)?;
    let dec_b = decode_pixels_raw(b)?;
    let dimensions_differ = dec_a.width != dec_b.width || dec_a.height != dec_b.height;

    let min_len = dec_a.data.len().min(dec_b.data.len());
    let psnr = if min_len == 0 {
        0.0
    } else {
        let mse: f64 = dec_a.data[..min_len]
            .iter()
            .zip(&dec_b.data[..min_len])
            .map(|(&a, &b)| {
                let diff = a as f64 - b as f64;
                diff * diff
            })
            .sum::<f64>()
            / min_len as f64;

        if mse == 0.0 {
            f64::INFINITY
        } else {
            10.0 * (255.0_f64 * 255.0 / mse).log10()
        }
    };

    Ok(CompareResult {
        psnr,
        width_a: dec_a.width,
        height_a: dec_a.height,
        width_b: dec_b.width,
        height_b: dec_b.height,
        dimensions_differ,
    })
}

/// Decode raw bytes to pixels (internal helper).
fn decode_pixels_raw(data: &[u8]) -> crate::PipeResult<RawDecodedPixels> {
    let decoded = at_crate!(zencodecs::DecodeRequest::new(data).decode_full_frame())
        .map_err_at(codec_err_to_pipe)?;

    let w = decoded.width();
    let h = decoded.height();
    let pixel_data = decoded.into_buffer().into_vec::<u8>().map_err(|e| {
        at!(crate::error::PipeError::Op(alloc::format!(
            "decode_pixels_raw: {e}"
        )))
    })?;

    Ok(RawDecodedPixels {
        data: pixel_data,
        width: w,
        height: h,
    })
}

/// Result of a completed image processing job.
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct JobResult {
    /// Encoded outputs, keyed by io_id.
    pub encode_results: Vec<EncodeResult>,
    /// Decode metadata for each input, keyed by io_id.
    pub decode_infos: Vec<DecodeInfo>,
    /// Format/codec selection audit trail from `zencodecs::select_format_from_intent`.
    pub selection: Option<zencodecs::SelectionTrace>,
    /// The pipeline trace when [`ImageJob::with_trace`] was set, with the
    /// execution layer finalized after the encode drained the pipeline
    /// (`to_text()` / `to_json()` / `memory_timeline()` ready). `None`
    /// without a trace config, and on paths that never compile a pixel
    /// graph (the lossless-JPEG orient fast path).
    pub trace: Option<crate::trace::FullPipelineTrace>,
}

// ─── CMS mode ───

/// Color management mode for the job.
///
/// Controls how ICC profiles and color spaces are handled.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CmsMode {
    /// Preserve the source color space (default for v3).
    ///
    /// Wide gamut content (Display P3, Rec. 2020) passes through
    /// the pipeline without gamut mapping. The ICC profile is embedded
    /// in the output for correct display.
    ///
    /// Unknown/vendor ICC profiles are still converted to sRGB (via
    /// structural sRGB detection) to avoid color shifts from
    /// unrecognized profiles.
    #[default]
    Preserve,
    /// Convert to sRGB after decode using loose sRGB detection.
    /// Matches legacy imageflow v2 behavior. Vendor profiles with
    /// "sRGB" in the description are treated as sRGB (skipped).
    SrgbCompat,
    /// Convert to sRGB after decode using strict structural sRGB detection.
    /// Only skips transform if profile primaries + TRC match sRGB exactly.
    SceneReferred,
    /// No CMS — no ICC transforms at all. Source pixels pass through
    /// byte-for-byte. Use when you know the source is already in the
    /// desired color space.
    None,
}

// ─── Metadata policy ───

pub use zencodecs::MetadataPolicy;

/// Lift a `zencodecs::CodecError` into `PipeError`, preserving cooperative
/// cancellation/timeout reasons as `PipeError::Stopped`.
fn codec_err_to_pipe(e: zencodecs::CodecError) -> PipeError {
    if let Some(reason) = crate::error::codec_stop_reason(&e) {
        PipeError::Stopped(reason)
    } else {
        PipeError::Codec(Box::new(e))
    }
}

/// Pulse adapter combining a caller-supplied [`zencodecs::SharedPulse`] with a
/// job-level [`crate::limits::Deadline`]. Checks both on every poll and
/// forwards progress reporting and phase planning to the caller's pulse.
#[cfg(feature = "std")]
struct CombinedPulse {
    pulse: zencodecs::SharedPulse,
    deadline: crate::limits::Deadline,
}

#[cfg(feature = "std")]
impl enough::Stop for CombinedPulse {
    fn check(&self) -> Result<(), enough::StopReason> {
        self.pulse.check()?;
        self.deadline.check()
    }
}

#[cfg(feature = "std")]
impl zencodec::how_far::Report for CombinedPulse {
    fn advance(&self, completed: u64) {
        self.pulse.advance(completed);
    }
}

#[cfg(feature = "std")]
impl zencodec::Pulse for CombinedPulse {
    fn split(
        &self,
        execution: zencodec::how_far::Execution,
        parts: &[zencodec::how_far::PhaseSpec<'_>],
    ) -> Result<Vec<zencodec::how_far::Child<'_>>, zencodec::how_far::PlanError> {
        self.pulse.split(execution, parts)
    }
}

// ─── Gain map mode ───

/// How to handle gain maps (UltraHDR / ISO 21496-1) during processing.
///
/// Gain maps enable HDR display from SDR base images. They're supported
/// by JPEG (UltraHDR/MPF), AVIF (tmap), and JXL (jhgm).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GainMapMode {
    /// Preserve the gain map through the pipeline (default).
    ///
    /// Extracts during decode, tracks geometry proportionally through
    /// resize/crop/orientation, re-embeds during encode. The gain map
    /// is automatically transcoded between formats (JPEG MPF → AVIF tmap → JXL jhgm).
    ///
    /// If the output format doesn't support gain maps (PNG, WebP, GIF),
    /// the gain map is silently dropped.
    #[default]
    Preserve,

    /// Discard the gain map. Output is SDR only.
    Discard,

    /// Reconstruct full-range HDR pixels by applying the embedded gain map
    /// at decode time (producing extended linear float or PQ HDR pixels).
    ///
    /// Use [`ImageJob::with_gain_map_headroom`] to clamp the target display
    /// headroom in stops (`None` = full alternate HDR headroom).
    Reconstruct,
}

// ─── Defaults presets ───

/// Pre-configured behavior presets for common use cases.
///
/// Sets CMS, gain map, and metadata policies in one call. Individual
/// settings can be overridden after applying a preset.
///
/// Used by the v3 JSON API via `"defaults": "v2"` in the request body.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DefaultsPreset {
    /// Modern web-optimized defaults (default).
    ///
    /// - CMS: Preserve wide gamut (P3, Rec.2020 pass through)
    /// - Gain maps: Preserve (automatic round-trip)
    /// - Metadata: [`MetadataPolicy::Web`] (strip GPS/camera/XMP, keep non-sRGB ICC/CICP/HDR/rights)
    #[default]
    Web,

    /// Legacy imageflow v2 behavior.
    ///
    /// - CMS: SrgbCompat (convert everything to sRGB)
    /// - Gain maps: Discard (v2 never had them)
    /// - Metadata: [`MetadataPolicy::ColorAndRotation`] (strip descriptive metadata)
    V2Compat,

    /// Archival — preserve everything from the source.
    ///
    /// - CMS: Preserve wide gamut
    /// - Gain maps: Preserve
    /// - Metadata: [`MetadataPolicy::PreserveExact`] (ICC, EXIF, XMP, C2PA, CICP, HDR)
    Archival,

    /// Minimal — strip everything, smallest output.
    ///
    /// - CMS: None (no transforms)
    /// - Gain maps: Discard
    /// - Metadata: [`MetadataPolicy::ColorAndRotation`]
    Minimal,
}

// ─── Job builder ───

/// A high-level image processing job.
///
/// Combines zencodecs (probe/decode/encode) with zenpipe (pipeline execution)
/// into a single bytes-in → bytes-out operation.
///
/// Default behavior (`DefaultsPreset::Web`): wide gamut preserved, gain maps
/// round-trip automatically, EXIF/XMP stripped for privacy. Use
/// `with_defaults(DefaultsPreset::V2Compat)` for legacy behavior.
pub struct ImageJob<'a> {
    /// I/O slots keyed by io_id.
    io: HashMap<i32, IoSlot>,
    /// Processing nodes (pipeline definition).
    nodes: &'a [Box<dyn zennode::NodeInstance>],
    /// Extension converters for crate-specific nodes.
    converters: &'a [&'a dyn NodeConverter],
    /// Codec intent for format/quality selection.
    intent: zencodecs::CodecIntent,
    /// Per-request codec filtering/selection policy.
    policy: zencodecs::CodecPolicy,
    /// Color management mode.
    cms_mode: CmsMode,
    /// Gain map handling mode.
    gain_map_mode: GainMapMode,
    /// Optional target headroom (in stops) for [`GainMapMode::Reconstruct`].
    gain_map_headroom: Option<f32>,
    /// Orientation handling mode (`Bake` default, or `PreserveCarrier`).
    orientation_mode: OrientationMode,
    /// Metadata retention policy.
    metadata_policy: MetadataPolicy,
    /// Resource limits.
    limits: Option<Limits>,
    /// Caller-supplied cancellation/progress pulse.
    pulse: Option<zencodecs::SharedPulse>,
    /// One shared control (composing `pulse` + `limits.max_duration` deadline)
    /// established at `run()` entry and threaded through every stage.
    run_control: Option<zencodecs::SharedPulse>,
    /// Codec registry (which formats are enabled).
    registry: zencodecs::AllowedFormats,
    /// Codec config overrides.
    codec_config: Option<zencodecs::config::CodecConfig>,
    /// Pipeline trace config.
    trace_config: Option<&'a crate::trace::TraceConfig>,
    /// Primary decode io_id (which input to decode as the main image).
    decode_io_id: i32,
    /// Primary encode io_id (which output slot to write encoded result).
    encode_io_id: i32,
    /// Planned row encoding under this output policy (see `with_output_policy`).
    #[cfg(feature = "io")]
    output_policy: Option<zencodec::operation::PolicySet>,
}

impl<'a> ImageJob<'a> {
    /// Create a new empty job with default settings.
    // A `Default` impl would be a public-API addition; deferred to the
    // pre-0.1 public-API sweep rather than growing the surface for a lint.
    #[allow(clippy::new_without_default)]
    pub fn new() -> Self {
        Self {
            io: HashMap::new(),
            nodes: &[],
            converters: &[],
            intent: zencodecs::CodecIntent::default(),
            policy: zencodecs::CodecPolicy::default(),
            cms_mode: CmsMode::default(),
            gain_map_mode: GainMapMode::default(),
            gain_map_headroom: None,
            orientation_mode: OrientationMode::default(),
            metadata_policy: MetadataPolicy::Web,
            limits: None,
            pulse: None,
            run_control: None,
            registry: zencodecs::AllowedFormats::all(),
            codec_config: None,
            trace_config: None,
            decode_io_id: 0,
            encode_io_id: 1,
            #[cfg(feature = "io")]
            output_policy: None,
        }
    }

    /// Add an input I/O slot.
    pub fn add_input(mut self, io_id: i32, data: Vec<u8>) -> Self {
        self.io.insert(io_id, IoSlot::Input(data));
        self
    }

    /// Add an input I/O slot by reference (clones the data).
    pub fn add_input_ref(mut self, io_id: i32, data: &[u8]) -> Self {
        self.io.insert(io_id, IoSlot::Input(data.to_vec()));
        self
    }

    /// Add an output I/O slot.
    pub fn add_output(mut self, io_id: i32) -> Self {
        self.io.insert(io_id, IoSlot::Output);
        self
    }

    /// Set the primary decode I/O id (default: 0).
    pub fn with_decode_io(mut self, io_id: i32) -> Self {
        self.decode_io_id = io_id;
        self
    }

    /// Set the primary encode I/O id (default: 1).
    pub fn with_encode_io(mut self, io_id: i32) -> Self {
        self.encode_io_id = io_id;
        self
    }

    /// Set the processing nodes.
    pub fn with_nodes(mut self, nodes: &'a [Box<dyn zennode::NodeInstance>]) -> Self {
        self.nodes = nodes;
        self
    }

    /// Set extension converters.
    pub fn with_converters(mut self, converters: &'a [&'a dyn NodeConverter]) -> Self {
        self.converters = converters;
        self
    }

    /// Set the codec intent (format/quality selection).
    pub fn with_intent(mut self, intent: zencodecs::CodecIntent) -> Self {
        self.intent = intent;
        self
    }

    /// Set the codec selection policy (killbits, allowlists, format restrictions).
    pub fn with_policy(mut self, policy: zencodecs::CodecPolicy) -> Self {
        self.policy = policy;
        self
    }

    /// Attach a cooperative cancellation/progress pulse to every stage of the job
    /// (decode, pixel pipeline, animation, and encode). Composes with
    /// [`Limits::max_duration`] when both are set.
    pub fn with_pulse(mut self, pulse: zencodecs::SharedPulse) -> Self {
        self.pulse = Some(pulse);
        self
    }

    /// Attach a cancellation-only [`enough::Stop`] token to every stage of the job
    /// (wrapped via [`zencodec::how_far::StopOnly`]). Composes with
    /// [`Limits::max_duration`] when both are set.
    pub fn with_stop(self, stop: impl enough::Stop + 'static) -> Self {
        self.with_pulse(zencodecs::SharedPulse::new(
            zencodec::how_far::StopOnly::new(stop),
        ))
    }

    /// Apply a defaults preset (sets CMS, gain map, and metadata policies).
    ///
    /// Individual settings can be overridden after this call.
    /// ```ignore
    /// ImageJob::new()
    ///     .with_defaults(DefaultsPreset::V2Compat)
    ///     .with_metadata_policy(MetadataPolicy::Web)  // override just metadata
    /// ```
    pub fn with_defaults(mut self, preset: DefaultsPreset) -> Self {
        match preset {
            DefaultsPreset::Web => {
                self.cms_mode = CmsMode::Preserve;
                self.gain_map_mode = GainMapMode::Preserve;
                self.metadata_policy = MetadataPolicy::Web;
            }
            DefaultsPreset::V2Compat => {
                self.cms_mode = CmsMode::SrgbCompat;
                self.gain_map_mode = GainMapMode::Discard;
                self.metadata_policy = MetadataPolicy::ColorAndRotation;
            }
            DefaultsPreset::Archival => {
                self.cms_mode = CmsMode::Preserve;
                self.gain_map_mode = GainMapMode::Preserve;
                self.metadata_policy = MetadataPolicy::PreserveExact;
            }
            DefaultsPreset::Minimal => {
                self.cms_mode = CmsMode::None;
                self.gain_map_mode = GainMapMode::Discard;
                self.metadata_policy = MetadataPolicy::ColorAndRotation;
            }
        }
        self
    }

    /// Set the CMS mode.
    pub fn with_cms(mut self, mode: CmsMode) -> Self {
        self.cms_mode = mode;
        self
    }

    /// Set the gain map handling mode.
    ///
    /// Default: [`GainMapMode::Preserve`] — gain maps round-trip automatically.
    /// Use [`GainMapMode::Discard`] to strip gain maps from the output, or
    /// [`GainMapMode::Reconstruct`] to apply the gain map and output HDR pixels.
    pub fn with_gain_map_mode(mut self, mode: GainMapMode) -> Self {
        self.gain_map_mode = mode;
        self
    }

    /// Set the target display headroom (in stops) for [`GainMapMode::Reconstruct`].
    ///
    /// `None` (default) reconstructs at the gain map's full alternate HDR headroom.
    pub fn with_gain_map_headroom(mut self, headroom_stops: f32) -> Self {
        self.gain_map_headroom = Some(headroom_stops);
        self
    }

    /// Set how EXIF/container orientation is handled.
    ///
    /// Default: [`OrientationMode::Bake`] — orient pixels upright.
    /// [`OrientationMode::PreserveCarrier`] keeps stored row order and carries
    /// the orientation tag on carrier-capable targets (`JPEG`, `PNG`, `WebP`,
    /// `AVIF`, `JXL`, `TIFF`), avoiding full-frame rotation materialization
    /// when all operations transpose cleanly.
    pub fn with_orientation_mode(mut self, mode: OrientationMode) -> Self {
        self.orientation_mode = mode;
        self
    }

    /// Set the metadata retention policy.
    ///
    /// Default: [`MetadataPolicy::Web`] — strips GPS/camera/timestamps/XMP,
    /// keeps non-sRGB ICC/CICP/HDR/orientation/rights.
    pub fn with_metadata_policy(mut self, policy: MetadataPolicy) -> Self {
        self.metadata_policy = policy;
        self
    }

    /// Encode through the planned row driver under `policy`.
    ///
    /// The configured encoder job is planned for the pipeline's actual rows
    /// and the output schedule is resolved under `policy` before any row is
    /// read or byte produced (`zencodec_io::row_encode::encode_job`). A format
    /// or configuration that cannot encode one ordered row pass refuses, as
    /// does a gain-map sidecar; nothing falls back to a whole-image encode.
    /// Without this, the job pushes rows into a streaming encoder and falls back
    /// to a one-shot encode of the materialized image when that fails.
    #[cfg(feature = "io")]
    pub fn with_output_policy(mut self, policy: zencodec::operation::PolicySet) -> Self {
        self.output_policy = Some(policy);
        self
    }

    /// Set resource limits.
    ///
    /// Animated jobs with a memory limit need a known frame count. Set
    /// [`Limits::with_max_frames`] for sources that discover it during decode.
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = Some(limits);
        self
    }

    /// Set the codec registry (enabled formats).
    pub fn with_registry(mut self, registry: zencodecs::AllowedFormats) -> Self {
        self.registry = registry;
        self
    }

    /// Set codec config overrides.
    pub fn with_codec_config(mut self, config: zencodecs::config::CodecConfig) -> Self {
        self.codec_config = Some(config);
        self
    }

    /// Set trace config for pipeline debugging.
    pub fn with_trace(mut self, config: &'a crate::trace::TraceConfig) -> Self {
        self.trace_config = Some(config);
        self
    }

    /// Set the output format from a file extension (e.g., "webp", "jpg", "png").
    ///
    /// Looks up the extension in the common format registry and sets
    /// `CodecIntent::format` to `FormatChoice::Specific(...)`. Returns
    /// the builder unchanged if the extension is not recognized.
    pub fn with_output_extension(mut self, ext: &str) -> Self {
        if let Some(fmt) = zencodec::ImageFormatRegistry::common().from_extension(ext) {
            self.intent.format = Some(zencodecs::FormatChoice::Specific(fmt));
        }
        self
    }

    /// Set the output quality (0-100). Maps to the appropriate codec-native
    /// quality via zencodecs calibration tables.
    pub fn with_quality(mut self, quality: f32) -> Self {
        self.intent.quality_fallback = Some(quality);
        self
    }

    /// Force lossless (`true`) or lossy (`false`) encoding.
    pub fn with_lossless(mut self, lossless: bool) -> Self {
        self.intent.lossless = Some(if lossless {
            zencodecs::BoolKeep::True
        } else {
            zencodecs::BoolKeep::False
        });
        self
    }

    /// Set a codec hint by key for all codecs (e.g., "effort", "speed").
    ///
    /// The key is inserted into every per-codec hint map. Use
    /// `with_codec_hint_for(format_prefix, key, value)` for codec-specific hints.
    pub fn with_codec_hint(mut self, key: &str, value: &str) -> Self {
        let v = String::from(value);
        self.intent.hints.jpeg.insert(String::from(key), v.clone());
        self.intent.hints.png.insert(String::from(key), v.clone());
        self.intent.hints.webp.insert(String::from(key), v.clone());
        self.intent.hints.avif.insert(String::from(key), v.clone());
        self.intent.hints.jxl.insert(String::from(key), v.clone());
        self.intent.hints.gif.insert(String::from(key), v);
        self
    }

    /// Set a codec hint for a specific format (e.g., "jpeg", "progressive", "true").
    pub fn with_codec_hint_for(mut self, format: &str, key: &str, value: &str) -> Self {
        let map = match format {
            "jpeg" | "jpg" => &mut self.intent.hints.jpeg,
            "png" => &mut self.intent.hints.png,
            "webp" => &mut self.intent.hints.webp,
            "avif" => &mut self.intent.hints.avif,
            "jxl" => &mut self.intent.hints.jxl,
            "gif" => &mut self.intent.hints.gif,
            _ => return self,
        };
        map.insert(String::from(key), String::from(value));
        self
    }

    /// Probe the primary input without decoding or encoding.
    ///
    /// Returns metadata (dimensions, format, alpha, animation, gain map).
    /// No pixels are decoded — this is a fast header-only operation.
    pub fn probe(&self) -> crate::PipeResult<DecodeInfo> {
        let input_bytes = match self.io.get(&self.decode_io_id) {
            Some(IoSlot::Input(data)) => data,
            _ => {
                return Err(at!(PipeError::Op(alloc::format!(
                    "no input data for io_id {}",
                    self.decode_io_id
                ))));
            }
        };

        let image_info = self.probe_input(input_bytes)?;

        Ok(DecodeInfo {
            io_id: self.decode_io_id,
            width: image_info.width,
            height: image_info.height,
            format: image_info.format,
            has_alpha: image_info.has_alpha,
            has_animation: image_info.is_animation(),
            mime_type: image_info.format.mime_type().to_string(),
        })
    }

    /// Execute the job: probe → decode → CMS → pipeline → encode.
    ///
    /// Returns a [`JobResult`] with encoded outputs and decode metadata.
    pub fn run(mut self) -> crate::PipeResult<JobResult> {
        let deadline = self.limits.and_then(Limits::to_deadline);
        self.run_control = Some(match (self.pulse.clone(), deadline) {
            (Some(pulse), Some(deadline)) => {
                zencodecs::SharedPulse::new(CombinedPulse { pulse, deadline })
            }
            (Some(pulse), None) => pulse,
            (None, Some(deadline)) => {
                zencodecs::SharedPulse::new(zencodec::how_far::StopOnly::new(deadline))
            }
            (None, None) => zencodecs::SharedPulse::default(),
        });
        // 1. Get primary input bytes.
        let input_bytes = match self.io.get(&self.decode_io_id) {
            Some(IoSlot::Input(data)) => data,
            _ => {
                return Err(at!(PipeError::Op(alloc::format!(
                    "no input data for io_id {}",
                    self.decode_io_id
                ))));
            }
        };

        // 2. Probe the source.
        let image_info = self.probe_input(input_bytes)?;

        // Enforce dimension and total pixel limits before decoding.
        if let Some(ref limits) = self.limits {
            limits.check_dimensions(image_info.width, image_info.height)?;
            if let Some(frame_count) = image_info.frame_count() {
                limits.check_frames(frame_count)?;
                let total = image_info.width as u64 * image_info.height as u64 * frame_count as u64;
                limits.check_total_pixels(total)?;
            }
        }

        let decode_info = DecodeInfo {
            io_id: self.decode_io_id,
            width: image_info.width,
            height: image_info.height,
            format: image_info.format,
            has_alpha: image_info.has_alpha,
            has_animation: image_info.is_animation(),
            mime_type: image_info.format.mime_type().to_string(),
        };

        // A frame-selection request renders one still, so it may target a
        // format with no animation encoder.
        let wants_single_frame = self
            .nodes
            .iter()
            .any(|n| n.schema().id == "zenpipe.riapi.frame");

        // 3. Build image facts for format selection.
        let facts = zencodecs::ImageFacts::from_image_info(&image_info)
            .with_animation(image_info.is_animation() && !wants_single_frame);

        // 4. Select output format.
        // The Constrain node's matte_color (RIAPI `matte`/`s.matte`) feeds the
        // codec intent so alpha-flattening composites on the requested color.
        let mut intent = self.intent.clone();
        // Explicit per-codec encode nodes (zenjpeg.encode, zenwebp.encode_*,
        // …) force the format and feed their decision-level params
        // (quality/effort/speed/distance/min_quality) into the intent hints —
        // previously captured by the bridge and dropped.
        apply_encode_node_intent(self.nodes, &mut intent);
        resolve_default_format(&mut intent);
        if intent.matte.is_none() {
            intent.matte = self.nodes.iter().find_map(|n| {
                if !matches!(n.schema().id, "zenresize.constrain" | "zenlayout.constrain") {
                    return None;
                }
                let s = n
                    .get_param("matte_color")
                    .and_then(|v| v.as_str().map(String::from))
                    .filter(|s| !s.is_empty())?;
                crate::bridge::parse_matte_rgb(&s)
            });
        }

        let decision = at_crate!(zencodecs::select_format_from_intent(
            &intent,
            &facts,
            &self.registry,
            &self.policy,
        ))
        .map_err_at(codec_err_to_pipe)?;

        // 4b. Animated inputs run per-frame pipelines so "resize this GIF"
        // stays a GIF. Falls back to the single-frame path when frame
        // selection was requested or the target format has no animation
        // encoder (static targets take the composited first frame).
        if image_info.is_animation() && !wants_single_frame {
            let codec_limits = self.limits.as_ref().map(Limits::to_codec_limits);
            let control = self.control();
            let (hint_q, hint_e) = decision_hint_overrides(&decision);
            if let Some((bytes, out_w, out_h)) = transcode_animated_nodes(
                input_bytes,
                &self.registry,
                codec_limits.as_ref(),
                self.codec_config.as_ref(),
                self.nodes,
                self.converters,
                decision.format,
                hint_q.unwrap_or(decision.quality.quality),
                decision.lossless,
                hint_e.or(decision.quality.effort),
                &control,
                self.limits.as_ref(),
            )? {
                return Ok(JobResult {
                    encode_results: vec![EncodeResult {
                        io_id: self.encode_io_id,
                        bytes,
                        width: out_w,
                        height: out_h,
                        format: decision.format,
                        mime_type: decision.format.mime_type().to_string(),
                        extension: decision.format.extension().to_string(),
                    }],
                    decode_infos: vec![decode_info],
                    selection: Some(zencodecs::SelectionTrace::from(decision.trace)),
                    trace: None,
                });
            }
        }

        // 5. Decode the source to a pixel stream, optionally extracting gain map.
        //
        // Gain map detection at probe time is unreliable (JPEG returns Unknown
        // because MPF scanning requires full decode). So when preserving, we
        // attempt extraction for any format that COULD contain a gain map,
        // and let the decoder report whether one was actually found.
        let format_may_have_gainmap = matches!(
            image_info.format,
            zencodec::ImageFormat::Jpeg
                | zencodec::ImageFormat::Avif
                | zencodec::ImageFormat::Jxl
                | zencodec::ImageFormat::Heic
        );

        // RIAPI `hdr=` / `gainmap=` directives (the HdrDirectives node)
        // override the builder-level gain-map mode.
        let hdr_directive = self.nodes.iter().find_map(|n| {
            if n.schema().id != "zenpipe.riapi.hdr" {
                return None;
            }
            let mode = n
                .get_param("mode")
                .and_then(|v| v.as_str().map(String::from))
                .unwrap_or_default();
            let headroom = n
                .get_param("headroom")
                .and_then(|v| v.as_f32())
                .unwrap_or(0.0);
            Some((mode, headroom))
        });
        let effective_gain_map_mode = match hdr_directive.as_ref().map(|(m, _)| m.as_str()) {
            Some("strip") => GainMapMode::Discard,
            Some("preserve") => GainMapMode::Preserve,
            Some("reconstruct") => GainMapMode::Reconstruct,
            _ => self.gain_map_mode,
        };
        let want_reconstruct = effective_gain_map_mode == GainMapMode::Reconstruct;
        let try_extract_gainmap =
            effective_gain_map_mode == GainMapMode::Preserve && format_may_have_gainmap;

        // Gain-map extraction requires the `job-ultrahdr` feature (gain-map
        // encode/decode lives behind `zencodecs/jpeg-ultrahdr`). Without it we
        // always take the plain decode path — gain maps are simply not carried,
        // and hdr=reconstruct fails loudly rather than silently returning SDR.
        let mut image_info = image_info;
        #[cfg(feature = "job-ultrahdr")]
        let (source, gain_map_sidecar) = if want_reconstruct {
            let headroom = hdr_directive
                .as_ref()
                .map(|(_, h)| *h)
                .filter(|h| *h > 0.0)
                .or(self.gain_map_headroom);
            let (hdr_source, reconstructed_info) =
                self.decode_source_reconstruct_hdr(input_bytes, headroom)?;
            image_info = reconstructed_info;
            (hdr_source, None)
        } else if try_extract_gainmap {
            self.decode_source_with_gainmap(input_bytes)?
        } else {
            (self.decode_source(input_bytes, &image_info)?, None)
        };
        #[cfg(not(feature = "job-ultrahdr"))]
        let (source, gain_map_sidecar) = {
            let _ = try_extract_gainmap;
            if want_reconstruct {
                return Err(at!(PipeError::Op(
                    "GainMapMode::Reconstruct / hdr=reconstruct requires the `job-ultrahdr` feature"
                        .into()
                )));
            }
            (self.decode_source(input_bytes, &image_info)?, None)
        };

        let has_gain_map = gain_map_sidecar.is_some();

        // Decide whether `OrientationMode::PreserveCarrier` can stream stored
        // rows end-to-end without materializing a rotated raster.
        let transposed_nodes = if self.orientation_mode == OrientationMode::PreserveCarrier
            && image_info.orientation != zencodec::Orientation::Identity
            && !self.renders_orientation()
            && target_supports_orientation_carrier(decision.format)
        {
            transpose_nodes_for_stored_orientation(
                self.nodes,
                image_info.orientation,
                source.width(),
                source.height(),
            )
        } else {
            None
        };
        let preserve_carrier_active = transposed_nodes.is_some();
        let active_nodes: &[Box<dyn zennode::NodeInstance>] = match transposed_nodes.as_deref() {
            Some(transposed) => transposed,
            None => self.nodes,
        };

        // 6. Apply CMS transform if needed.
        // When CMS is None, preserve the source color space (P3, Rec.2020, etc.)
        // — don't force conversion to sRGB.
        // RIAPI `ignoreicc=true` (the IccDirectives node) discards the embedded
        // profile entirely: no transform, and no ICC in the output metadata.
        let discard_icc = active_nodes.iter().any(|n| {
            n.schema().id == "zenpipe.riapi.icc"
                && n.get_param("discard_profile")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false)
        });
        let source = if discard_icc || want_reconstruct {
            source
        } else {
            self.apply_cms(source, &image_info, input_bytes)?
        };

        // 7. Normalize channel layout without discarding source precision.
        // Individual processing nodes negotiate the formats they need.
        let source = ensure_rgba(source)?;

        // 8. Build source info for orchestration.
        let is_hdr = want_reconstruct
            || matches!(
                crate::format::effective_transfer(&source.format()),
                crate::Transfer::Pq | crate::Transfer::Hlg(_)
            )
            || image_info
                .source_color
                .cicp
                .is_some_and(|c| matches!(c.transfer_characteristics, 16 | 18));
        let source_info = crate::orchestrate::SourceImageInfo {
            width: source.width(),
            height: source.height(),
            format: source.format(),
            has_alpha: image_info.has_alpha,
            has_animation: image_info.is_animation(),
            has_gain_map,
            is_hdr,
            exif_orientation: image_info.orientation.to_exif(),
            metadata: Some({
                let mut m = image_info.metadata();
                if want_reconstruct {
                    // Base SDR JPEG ICC does not describe reconstructed HDR pixels.
                    m.icc_profile = None;
                }
                // Display-critical, not descriptive: set orientation BEFORE
                // filtering so `Metadata::filtered` reconciles any retained EXIF
                // orientation tag against what the pipeline actually rendered.
                m.orientation = if self.renders_orientation() {
                    zencodec::Orientation::Identity
                } else {
                    image_info.orientation
                };
                let mut m = zencodecs::filter_metadata(&m, &self.metadata_policy);
                if discard_icc || want_reconstruct {
                    m.icc_profile = None;
                }
                m
            }),
        };

        // 9. Run the pipeline via orchestrate::stream().
        // When preserving gain maps, set hdr_mode to "preserve" so the sidecar
        // is tracked through geometry transforms (crop, resize, orientation).
        let hdr_mode = if want_reconstruct {
            "hdr_reconstruct"
        } else if has_gain_map {
            "preserve"
        } else {
            "sdr_only"
        };

        let config = crate::orchestrate::ProcessConfig {
            nodes: active_nodes,
            converters: self.converters,
            source_info: &source_info,
            hdr_mode,
            orientation_mode: if preserve_carrier_active {
                OrientationMode::PreserveCarrier
            } else {
                OrientationMode::Bake
            },
            trace_config: self.trace_config,
            limits: self.limits.as_ref(),
        };

        let mut output =
            crate::orchestrate::stream_with_memory(source, &config, gain_map_sidecar, |graph| {
                let decode = at_crate!(self.decode_request(input_bytes).estimate())
                    .map_err_at(codec_err_to_pipe)?;
                let encode = at_crate!(
                    self.encode_request(&decision, preserve_carrier_active)
                        .estimate(
                            graph.output_width,
                            graph.output_height,
                            graph.output_format.clone(),
                        )
                )
                .map_err_at(codec_err_to_pipe)?;
                // The job retains its encoded input and a streaming decoder
                // can keep its own copy until the last strip is consumed.
                Ok((input_bytes.len() as u64)
                    .saturating_mul(2)
                    .saturating_add(codec_peak_floor(
                        &decode,
                        source_info.width,
                        source_info.height,
                        &source_info.format,
                    ))
                    .saturating_add(codec_peak_floor(
                        &encode,
                        graph.output_width,
                        graph.output_height,
                        &graph.output_format,
                    )))
            })?;
        // The trace's NodeTiming / memory handles are shared with the live
        // pipeline; finalize after the encode has drained it.
        let trace = output.trace.take();

        // 10. Encode the output.
        let encode_result =
            self.stream_encode(output, &decision, preserve_carrier_active, want_reconstruct)?;

        let trace = trace.map(|mut t| {
            t.finish_execution();
            t
        });

        Ok(JobResult {
            encode_results: vec![encode_result],
            decode_infos: vec![decode_info],
            selection: Some(zencodecs::SelectionTrace::from(decision.trace)),
            trace,
        })
    }

    fn decode_request<'input>(
        &'input self,
        input: &'input [u8],
    ) -> zencodecs::DecodeRequest<'input> {
        let mut request = zencodecs::DecodeRequest::new(input)
            .with_registry(self.registry)
            .with_pulse(self.control());
        if let Some(config) = self.codec_config.as_ref() {
            request = request.with_codec_config(config);
        }
        if let Some(limits) = self.limits.as_ref() {
            request = request.with_limits(limits.to_codec_limits());
        }
        request
    }

    fn probe_input(&self, input: &[u8]) -> crate::PipeResult<zencodec::ImageInfo> {
        at_crate!(self.decode_request(input).probe()).map_err_at(codec_err_to_pipe)
    }

    fn encode_request(
        &self,
        decision: &zencodecs::FormatDecision,
        preserve_carrier_orientation: bool,
    ) -> zencodecs::EncodeRequest<'_> {
        let (hint_q, hint_e) = decision_hint_overrides(decision);
        let mut request = zencodecs::EncodeRequest::new(decision.format)
            .with_quality(hint_q.unwrap_or(decision.quality.quality))
            .with_lossless(decision.lossless)
            .with_metadata_policy(self.metadata_policy)
            .with_registry(self.registry)
            .with_pulse(self.control());
        if preserve_carrier_orientation {
            request =
                request.with_orientation_mode(zencodec::encode::EncodeOrientation::PreserveStored);
        }
        if let Some(effort) = hint_e.or(decision.quality.effort) {
            request = request.with_effort(effort);
        }
        if let Some(config) = &self.codec_config {
            request = request.with_codec_config(config);
        }
        if let Some(limits) = &self.limits {
            request = request.with_limits(limits.to_codec_limits());
        }
        request
    }

    /// The job's one shared operation control (composing any caller-provided
    /// pulse with the job's duration deadline established at `run()` entry).
    fn control(&self) -> zencodec::SharedPulse {
        self.run_control
            .clone()
            .or_else(|| self.pulse.clone())
            .unwrap_or_default()
    }

    /// The planned route of [`stream_encode`](Self::stream_encode): retain the
    /// configured job, declare the rows' color, plan, admit the schedule, then
    /// read rows and publish into memory.
    #[cfg(feature = "io")]
    fn planned_encode(
        &self,
        request: zencodecs::EncodeRequest<'_>,
        source: Box<dyn crate::Source>,
        (w, h): (u32, u32),
        target_format: zencodec::ImageFormat,
        policy: zencodec::operation::PolicySet,
        metadata: Option<&zencodec::Metadata>,
    ) -> crate::PipeResult<EncodeResult> {
        let configured = at_crate!(request.build_job(w, h)).map_err_at(codec_err_to_pipe)?;
        // The job embeds this metadata's carriers; the rows are declared with
        // the same interpretation, so planning compares like with like.
        let origin = metadata.map(|m| {
            zenpixels::ColorOrigin::from_icc_cicp(m.icc_profile.clone(), m.cicp)
                .unwrap_or_else(zenpixels::ColorOrigin::assumed)
        });
        let rows = crate::io::PipelineRows::new(source, origin)?;
        let limits = self.limits.as_ref();
        let storage = zencodec::storage::StorageBudget::new(
            limits
                .and_then(|l| l.max_memory_bytes)
                .map_or(256 << 20, |bytes| {
                    usize::try_from(bytes).unwrap_or(usize::MAX)
                }),
            4096,
        );
        // `policy` is the operation policy: its requirements are checked
        // against every offer before selection and named in a refusal.
        let options = zencodec_io::row_encode::Options::new(
            storage,
            limits.and_then(|l| l.max_output_bytes).unwrap_or(u64::MAX),
        );
        let pulse = self.control();
        let mut bytes = alloc::vec::Vec::new();
        zencodec_io::row_encode::encode_dyn_job(
            configured.job,
            rows,
            &mut bytes,
            policy,
            options,
            Some(pulse.as_pulse()),
        )
        .map_err(|e| {
            if let Some(reason) = crate::error::codec_stop_reason(&e) {
                at!(PipeError::Stopped(reason))
            } else {
                at!(PipeError::Codec(Box::new(e)))
            }
        })?;
        Ok(EncodeResult {
            io_id: self.encode_io_id,
            bytes,
            width: w,
            height: h,
            format: target_format,
            mime_type: target_format.mime_type().to_string(),
            extension: target_format.extension().to_string(),
        })
    }
}

/// Resolve an unset output format to the job API's documented default.
///
/// `CodecIntent::format == None` is "context-dependent" in zencodecs, and the
/// selector treats it like `FormatChoice::Auto`. The job envelope contract
/// (JSON-JOB-SPEC.md, `encode.format`) is: default `keep` (match the source
/// format), or `auto` when a `quality_profile` is set (imageflow-compatible).
/// Without this a JPEG job with no format/extension/encode node came back as
/// whatever the auto-selector liked best (JPEG XL when compiled in).
pub(crate) fn resolve_default_format(intent: &mut zencodecs::CodecIntent) {
    if intent.format.is_none() {
        intent.format = Some(if intent.quality_profile.is_some() {
            zencodecs::FormatChoice::Auto
        } else {
            zencodecs::FormatChoice::Keep
        });
    }
}

/// Fold explicit per-codec encode nodes into the codec intent.
///
/// The node's presence forces the output format (unless the caller already
/// chose one), and its decision-level params flow into the per-codec hint
/// map that `FormatDecision` consumes (`quality`, `effort`, `speed`,
/// `distance`, `min_quality`). Params the decision layer cannot express yet
/// (progressive, subsampling, quant tables, …) require native
/// `CodecConfig` boxes — the W10 remainder tracked in IMAGEFLOW-PARITY.md.
pub(crate) fn apply_encode_node_intent(
    nodes: &[Box<dyn zennode::NodeInstance>],
    intent: &mut zencodecs::CodecIntent,
) {
    use zencodec::ImageFormat as F;

    // Pass 1: a QualityIntentNode in the node list (format=/qp=/quality=/
    // accept.* keys) fills every intent field the builder left unset —
    // previously the node was only honored when the CALLER extracted it.
    for node in nodes {
        if node.schema().id != "zencodecs.quality_intent" {
            continue;
        }
        let Some(qin) = node
            .as_any()
            .downcast_ref::<zencodecs::zennode_defs::QualityIntentNode>()
        else {
            continue;
        };
        let ni = qin.to_codec_intent();
        if intent.format.is_none() {
            intent.format = ni.format;
        }
        if intent.quality_profile.is_none() {
            intent.quality_profile = ni.quality_profile;
        }
        if intent.quality_fallback.is_none() {
            intent.quality_fallback = ni.quality_fallback;
        }
        if intent.quality_dpr.is_none() {
            intent.quality_dpr = ni.quality_dpr;
        }
        if intent.lossless.is_none() {
            intent.lossless = ni.lossless;
        }
        if intent.allowed == zencodecs::CodecIntent::default().allowed {
            intent.allowed = ni.allowed;
        }
        merge_hints(&mut intent.hints, &ni.hints);
    }

    // Pass 2: explicit per-codec encode nodes.
    for node in nodes {
        let (format, hint_params): (F, &[(&str, &str)]) = match node.schema().id {
            "zenjpeg.encode" | "zenjpeg.encode_mozjpeg" => {
                (F::Jpeg, &[("quality", "quality"), ("effort", "effort")])
            }
            "zenpng.encode" => (
                F::Png,
                &[
                    ("png_quality", "quality"),
                    ("min_quality", "min_quality"),
                    ("effort", "effort"),
                ],
            ),
            "zenwebp.encode_lossy" => (F::WebP, &[("quality", "quality"), ("effort", "effort")]),
            "zenwebp.encode_lossless" => (F::WebP, &[("effort", "effort")]),
            "zengif.encode" => (F::Gif, &[("quality", "quality")]),
            "zenavif.encode" => (
                F::Avif,
                &[
                    ("quality", "quality"),
                    ("speed", "speed"),
                    ("effort", "effort"),
                ],
            ),
            "zenjxl.encode" => (
                F::Jxl,
                &[
                    ("jxl_quality", "quality"),
                    ("distance", "distance"),
                    ("effort", "effort"),
                ],
            ),
            "zentiff.encode" => (F::Tiff, &[]),
            "zenbitmaps.encode_bmp" => (F::Bmp, &[]),
            _ => continue,
        };

        if intent.format.is_none() {
            intent.format = Some(zencodecs::FormatChoice::Specific(format));
        }
        if node.schema().id == "zenwebp.encode_lossless" && intent.lossless.is_none() {
            intent.lossless = Some(zencodecs::intent::BoolKeep::True);
        }

        let hints = match format {
            F::Jpeg => &mut intent.hints.jpeg,
            F::Png => &mut intent.hints.png,
            F::WebP => &mut intent.hints.webp,
            F::Avif => &mut intent.hints.avif,
            F::Jxl => &mut intent.hints.jxl,
            F::Gif => &mut intent.hints.gif,
            _ => continue,
        };
        for (param, hint_key) in hint_params {
            let Some(v) = node.get_param(param) else {
                continue;
            };
            let text = match v {
                zennode::ParamValue::F32(f) => alloc::format!("{f}"),
                zennode::ParamValue::I32(i) => alloc::format!("{i}"),
                zennode::ParamValue::U32(u) => alloc::format!("{u}"),
                _ => continue,
            };
            hints.entry((*hint_key).into()).or_insert(text);
        }
    }
}

/// Fill unset entries of `dst` per-codec hint maps from `src`.
fn merge_hints(dst: &mut zencodecs::intent::PerCodecHints, src: &zencodecs::intent::PerCodecHints) {
    for (d, s) in [
        (&mut dst.jpeg, &src.jpeg),
        (&mut dst.png, &src.png),
        (&mut dst.webp, &src.webp),
        (&mut dst.avif, &src.avif),
        (&mut dst.jxl, &src.jxl),
        (&mut dst.gif, &src.gif),
    ] {
        for (k, v) in s {
            d.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
}

/// Per-codec `quality`/`effort` hints from the resolved decision, parsed.
///
/// These override the generic calibrated values on the encode request. The
/// per-codec keys apply on the encoder's generic quality scale for now —
/// exact native-unit mapping needs the per-codec `CodecConfig` boxes (the
/// W10 remainder tracked in IMAGEFLOW-PARITY.md).
pub(crate) fn decision_hint_overrides(
    decision: &zencodecs::FormatDecision,
) -> (Option<f32>, Option<u32>) {
    let hints = decision.hints_for_format();
    let q = hints.get("quality").and_then(|s| s.parse::<f32>().ok());
    let e = hints.get("effort").and_then(|s| s.parse::<u32>().ok());
    (q, e)
}

fn codec_peak_floor(
    estimate: &zencodecs::ResourceEstimate,
    width: u32,
    height: u32,
    format: &crate::format::PixelFormat,
) -> u64 {
    let frame = (width as u64)
        .saturating_mul(height as u64)
        .saturating_mul(format.layout().bytes_per_pixel().max(4) as u64);
    frame
        .max(estimate.peak_memory_bytes_est().unwrap_or(0))
        .max(estimate.peak_memory_bytes_max().unwrap_or(0))
}

/// Transcode an animated input through a per-frame node pipeline.
///
/// Every frame is decoded (composited to full canvas by the decoder),
/// pushed through a pipeline compiled from `nodes`, and fed to the target
/// format's animation encoder — frame timing and loop count carry over.
///
/// Returns `Ok(None)` when the target format has no animation encoder
/// (static formats like JPEG); callers fall back to single-frame behavior.
/// Shared by [`ImageJob`] and the imageflow-compat executor.
///
/// `control` is the operation's one control. The decoder and encoder jobs hold
/// it, so they stop inside a frame; the route also checks it between frames and
/// in each frame's pipeline. The same Pulse also reaches each native call. A stop anywhere is
/// [`PipeError::Stopped`], and nothing runs after it: not the next frame,
/// not the static fallback.
#[allow(clippy::too_many_arguments)] // crate-internal plumbing
pub(crate) fn transcode_animated_nodes(
    data: &[u8],
    registry: &zencodecs::AllowedFormats,
    codec_limits: Option<&zencodecs::Limits>,
    codec_config: Option<&zencodecs::config::CodecConfig>,
    nodes: &[Box<dyn zennode::NodeInstance>],
    converters: &[&dyn NodeConverter],
    target_format: zencodec::ImageFormat,
    quality: f32,
    lossless: bool,
    effort: Option<u32>,
    control: &zencodec::SharedPulse,
    limits: Option<&Limits>,
) -> crate::PipeResult<Option<(Vec<u8>, u32, u32)>> {
    // Animation decoder (frames arrive composited at canvas size).
    let mut decode_request = zencodecs::DecodeRequest::new(data)
        .with_registry(*registry)
        .with_pulse(control.clone());
    if let Some(cfg) = codec_config {
        decode_request = decode_request.with_codec_config(cfg);
    }
    if let Some(cl) = codec_limits {
        decode_request = decode_request.with_limits(*cl);
    }
    let input_live = (data.len() as u64).saturating_mul(2);
    let mut probed_frames = None;
    let decode_peak = if let Some(max) = limits.and_then(|l| l.max_memory_bytes) {
        let input_info = at_crate!(decode_request.probe()).map_err_at(codec_err_to_pipe)?;
        probed_frames = input_info.frame_count();
        let decode = at_crate!(decode_request.estimate()).map_err_at(codec_err_to_pipe)?;
        let peak = codec_peak_floor(
            &decode,
            input_info.width,
            input_info.height,
            &crate::format::RGBA8_SRGB,
        );
        // Animated AVIF retains separate native color and alpha decoders
        // across the sequence, including their per-worker scratch.
        let peak = if input_info.format == zencodec::ImageFormat::Avif && input_info.has_alpha {
            peak.saturating_mul(2)
        } else {
            peak
        };
        let live = input_live.saturating_add(peak);
        if live > max {
            return Err(at!(PipeError::LimitExceeded(alloc::format!(
                "estimated animation decode peak {live} bytes exceeds limit {max}"
            ))));
        }
        Some(peak)
    } else {
        None
    };
    let decoder =
        at_crate!(decode_request.animation_frame_decoder()).map_err_at(codec_err_to_pipe)?;
    let info = decoder.info().clone();
    let loop_count = decoder.loop_count();
    let (in_w, in_h) = (info.width, info.height);

    // Output dimensions come from the compiled pipeline's estimate, so the
    // encoder canvas matches whatever geometry the nodes apply per frame.
    let crate::bridge::CompileResult { graph, .. } = crate::bridge::compile_nodes(
        nodes,
        converters,
        in_w,
        in_h,
        #[cfg(feature = "std")]
        None,
    )?;
    let mut est_sources = hashbrown::HashMap::new();
    est_sources.insert(
        0,
        crate::graph::SourceInfo {
            width: in_w,
            height: in_h,
            format: crate::format::RGBA8_SRGB,
        },
    );
    let mut estimate = graph.estimate(&est_sources)?;
    let out_w = estimate.output_width.max(1);
    let out_h = estimate.output_height.max(1);

    // Animation encoder for the target — absent (static format) means the
    // caller keeps its single-frame behavior.
    let mut encode_request = zencodecs::EncodeRequest::new(target_format)
        .with_quality(quality)
        .with_registry(*registry)
        .with_loop_count(loop_count)
        .with_pulse(control.clone());
    if lossless {
        encode_request = encode_request.with_lossless(true);
    }
    if let Some(e) = effort {
        encode_request = encode_request.with_effort(e);
    }
    if let Some(cfg) = codec_config {
        encode_request = encode_request.with_codec_config(cfg);
    }
    if let Some(cl) = codec_limits {
        encode_request = encode_request.with_limits(*cl);
    }

    // EncodeRequest's estimate borrows the configured job. Defer any refusal
    // until we know the target actually has an animation encoder.
    let output_format = crate::format::RGBA8_SRGB;
    let encode_estimate =
        decode_peak.map(|_| encode_request.estimate(out_w, out_h, output_format.clone()));
    let encoder = match encode_request.animation_frame_encoder(out_w, out_h) {
        Ok(enc) => enc,
        // A stop is the operation's refusal, not a static target.
        Err(e) => {
            if let Some(reason) = crate::error::codec_stop_reason(e.error()) {
                return Err(at!(PipeError::Stopped(reason)));
            }
            return Ok(None);
        }
    };

    let mut max_frames = limits.and_then(|l| l.max_frames);
    if let Some(cl) = codec_limits {
        if let Some(mf) = cl.max_frames {
            max_frames = Some(max_frames.map_or(mf, |cur| cur.min(mf)));
        }
        if let Some(max_total) = cl.max_total_pixels {
            let per_frame = (in_w as u64).saturating_mul(in_h as u64).max(1);
            let allowed_frames = (max_total / per_frame).min(u32::MAX as u64) as u32;
            max_frames = Some(max_frames.map_or(allowed_frames, |cur| cur.min(allowed_frames)));
        }
    }
    if let Some(limits) = limits {
        if let (Some(decode_peak), Some(encode_estimate)) = (decode_peak, encode_estimate) {
            let frames = info
                .frame_count()
                .max(decoder.frame_count())
                .max(probed_frames)
                .or(max_frames)
                .ok_or_else(|| {
                    at!(PipeError::LimitExceeded(
                    "animation memory admission requires a declared frame count or a frame limit"
                        .into()
                ))
                })?;
            limits.check_frames(frames)?;
            max_frames = Some(frames);
            let encode = at_crate!(encode_estimate).map_err_at(codec_err_to_pipe)?;
            let encode_peak = codec_peak_floor(&encode, out_w, out_h, &output_format);

            // The source retains a native canvas, the per-frame pipeline
            // owns its clone, and conversion can overlap both with the
            // RowSink buffer. JXL can produce four f32 channels.
            let source_bpp = match info.format {
                zencodec::ImageFormat::Jxl => 16,
                zencodec::ImageFormat::Avif | zencodec::ImageFormat::Png => 8,
                _ => 4,
            };
            let source_copies = (in_w as u64 * in_h as u64).saturating_mul(2 * source_bpp);
            let output_canvas = (out_w as u64 * out_h as u64).saturating_mul(4);
            // Allow a whole converted canvas beside the sink canvas. Reserve
            // up to twice the raw frame plus chunk overhead for each encoded
            // frame, including an overlapping copy during muxing.
            let encoded = output_canvas.saturating_mul(2).saturating_add(4096);
            let mut retained = encoded.saturating_mul(2);
            if matches!(
                target_format,
                zencodec::ImageFormat::Avif
                    | zencodec::ImageFormat::Jxl
                    | zencodec::ImageFormat::Png
            ) {
                // These encoders retain raw frames until finish. Allow
                // the original frame and a converted or optimized copy.
                retained = retained.saturating_add(output_canvas.saturating_mul(2));
            }
            let animation_scratch = match target_format {
                // APNG's optimizer can evaluate up to three disposal
                // choices with SOURCE and OVER trials. Keep their canvases
                // and the compressor pool live beside the retained frames.
                // A 32x32 resize used 6,584 KiB beyond the composed plan
                // before this allowance.
                zencodec::ImageFormat::Png => {
                    (8u64 << 20).saturating_add(output_canvas.saturating_mul(16))
                }
                // The native AVIF sequence encoder exceeded the composed
                // still bounds by 2,456 KiB on the 32x32 resize witness.
                zencodec::ImageFormat::Avif => 4 << 20,
                _ => 0,
            };
            estimate.add_streaming(
                input_live
                    .saturating_add(decode_peak)
                    .saturating_add(encode_peak)
                    .saturating_add(source_copies)
                    .saturating_add(output_canvas.saturating_mul(2))
                    .saturating_add(animation_scratch)
                    .saturating_add(retained.saturating_mul(u64::from(frames))),
            );
        }
        estimate.check(limits)?;
    }

    let output = crate::animation::transcode_with_pulse_and_limits(
        decoder,
        encoder,
        out_w,
        out_h,
        output_format,
        |frame_src, _idx| Ok(crate::bridge::build_pipeline(frame_src, nodes, converters)?.source),
        Some(control.as_pulse()),
        max_frames,
    )?;

    Ok(Some((output.into_vec(), out_w, out_h)))
}

impl<'a> ImageJob<'a> {
    /// Decode input bytes to a pixel [`Source`].
    fn decode_source(
        &self,
        data: &[u8],
        info: &zencodec::ImageInfo,
    ) -> crate::PipeResult<Box<dyn Source>> {
        let _ = info; // may use for format negotiation later

        // Try streaming decode first, fall back to full-frame.
        match self.decode_request(data).build_streaming_decoder() {
            Ok(decoder) => {
                let decoder_source = crate::codec::DecoderSource::new(decoder)?;
                Ok(Box::new(decoder_source))
            }
            Err(e) => {
                if let Some(reason) = crate::error::codec_stop_reason(e.error()) {
                    return Err(at!(PipeError::Stopped(reason)));
                }
                let decoded = at_crate!(self.decode_request(data).decode_full_frame())
                    .map_err_at(codec_err_to_pipe)?;

                let source =
                    crate::sources::MaterializedSource::from_pixel_buf(decoded.into_buffer())?;
                Ok(Box::new(source))
            }
        }
    }

    /// Decode with HDR reconstruction: apply the gain map at decode time to
    /// produce HDR pixels (RIAPI `hdr=reconstruct`). `target_headroom` in
    /// stops; `None` = full headroom. Supported where the decoder implements
    /// reconstruction (JPEG UltraHDR and HEIC today) — other formats error loudly.
    #[cfg(feature = "job-ultrahdr")]
    fn decode_source_reconstruct_hdr(
        &self,
        data: &[u8],
        target_headroom: Option<f32>,
    ) -> crate::PipeResult<(Box<dyn Source>, zencodec::ImageInfo)> {
        let codec_limits = self.limits.as_ref().map(Limits::to_codec_limits);
        let mut request = zencodecs::DecodeRequest::new(data)
            .with_registry(self.registry)
            .reconstruct_gain_map_hdr(target_headroom);
        if let Some(ref config) = self.codec_config {
            request = request.with_codec_config(config);
        }
        if let Some(cl) = codec_limits {
            request = request.with_limits(cl);
        }
        request = request.with_pulse(self.control());
        let decoded = at_crate!(request.decode_full_frame()).map_err_at(codec_err_to_pipe)?;
        let info = decoded.info().clone();
        let source = crate::sources::MaterializedSource::from_pixel_buf(decoded.into_buffer())?;
        Ok((Box::new(source), info))
    }

    /// Decode source AND extract gain map in one call.
    ///
    /// Returns `(base_source, Option<SidecarStream>)`. The gain map is
    /// wrapped as a SidecarStream for the orchestration layer to track
    /// through geometry transforms.
    #[cfg(feature = "job-ultrahdr")]
    fn decode_source_with_gainmap(
        &self,
        data: &[u8],
    ) -> crate::PipeResult<(Box<dyn Source>, Option<crate::sidecar::SidecarStream>)> {
        let codec_limits = self.limits.as_ref().map(Limits::to_codec_limits);
        let mut request = zencodecs::DecodeRequest::new(data)
            .with_registry(self.registry)
            .with_gain_map_extraction(true);

        if let Some(ref config) = self.codec_config {
            request = request.with_codec_config(config);
        }
        if let Some(cl) = codec_limits {
            request = request.with_limits(cl);
        }
        request = request.with_pulse(self.control());

        let (decoded, gain_map) =
            at_crate!(request.decode_gain_map()).map_err_at(codec_err_to_pipe)?;

        // Convert base image to Source.
        let source = crate::sources::MaterializedSource::from_pixel_buf(decoded.into_buffer())?;

        // Convert gain map to SidecarStream.
        let sidecar = gain_map
            .map(
                |gm| -> Result<crate::sidecar::SidecarStream, whereat::At<PipeError>> {
                    let gm_w = gm.gain_map.width;
                    let gm_h = gm.gain_map.height;
                    let gm_channels = gm.gain_map.channels;
                    let params = gm.params(); // extract before moving data

                    // Determine pixel format from channel count. The transfer is
                    // **Linear**, not Srgb (#41): gain-map bytes are log2-quantized
                    // gain, not color samples (ultrahdr-core's own GainMap doc), and
                    // the layout pipeline is transfer-aware — an Srgb tag would run
                    // the sidecar resize through the sRGB EOTF/OETF round-trip,
                    // resampling gain values in the wrong space and corrupting them
                    // on every resized Preserve job. Linear means the resampler
                    // interpolates the encoded values directly, matching how the
                    // reference implementations (Skia SkGainmapShader, libultrahdr)
                    // sample gain maps.
                    let gm_format = if gm_channels == 1 {
                        crate::format::PixelFormat::new(
                            zenpixels::SampleLayout::GRAY8,
                            zenpixels::ColorSpace::GRAY_LINEAR,
                        )
                        .map_err(|error| at!(PipeError::Op(error.to_string())))?
                    } else {
                        crate::format::PixelFormat::new(
                            zenpixels::SampleLayout::RGB8,
                            zenpixels::ColorSpace::LINEAR_SRGB,
                        )
                        .map_err(|error| at!(PipeError::Op(error.to_string())))?
                    };

                    let gm_source = crate::sources::MaterializedSource::from_data(
                        gm.gain_map.data,
                        gm_w,
                        gm_h,
                        gm_format,
                    );

                    Ok(crate::sidecar::SidecarStream {
                        source: Box::new(gm_source),
                        width: gm_w,
                        height: gm_h,
                        kind: crate::sidecar::SidecarKind::GainMap { params },
                    })
                },
            )
            .transpose()?;

        Ok((Box::new(source), sidecar))
    }

    /// Whether the nodes re-orient the pixels: a `zenlayout.orient` node with a
    /// concrete non-identity EXIF value (2-8). The identity value `1` and the
    /// autorotate sentinel `0` leave the stored pixels as they are (the sentinel
    /// is not resolved when the geometry is compiled), so the source
    /// orientation still has to reach the encoder.
    fn renders_orientation(&self) -> bool {
        self.nodes.iter().any(|n| {
            n.schema().id == "zenlayout.orient"
                && n.get_param("orientation")
                    .and_then(|v| v.as_i32())
                    .is_some_and(|o| (2..=8).contains(&o))
        })
    }

    /// Apply CMS transform if configured and needed.
    ///
    /// - `Preserve`: skip transform for wide gamut (P3, Rec.2020 via CICP).
    ///   Only convert unknown vendor ICC profiles to sRGB.
    /// - `SrgbCompat`: convert non-sRGB to sRGB (loose matching).
    /// - `SceneReferred`: convert non-sRGB to sRGB (strict matching).
    /// - `None`: no CMS at all.
    #[cfg(feature = "std")]
    fn apply_cms(
        &self,
        source: Box<dyn Source>,
        info: &zencodec::ImageInfo,
        raw_data: &[u8],
    ) -> crate::PipeResult<Box<dyn Source>> {
        let cms_mode = match self.cms_mode {
            CmsMode::None => return Ok(source),
            CmsMode::Preserve => {
                // In Preserve mode, keep wide-gamut CICP (BT.2020 / Display-P3)
                // and any embedded ICC profile untouched so pixels and embedded
                // color metadata stay consistent through the pipeline (and
                // `zencodecs::color_fit` converts for ICC-less targets).
                if let Some(cicp) = info.source_color.cicp {
                    match cicp.color_primaries {
                        9 | 12 => return Ok(source), // BT.2020 or Display P3
                        _ => {}
                    }
                }
                if info
                    .source_color
                    .icc_profile
                    .as_deref()
                    .is_some_and(|b| !b.is_empty())
                {
                    return Ok(source);
                }
                zencodecs::CmsMode::SceneReferred
            }
            CmsMode::SrgbCompat => zencodecs::CmsMode::Compat,
            CmsMode::SceneReferred => zencodecs::CmsMode::SceneReferred,
        };

        // Check if transform is needed via zencodecs CMS module.
        let transform_icc = if info.format == zencodec::ImageFormat::Png {
            // PNG: the decoded colour (cICP over iCCP when both are present,
            // PNG-3 §4.3, decided by the decoder's colour authority) first;
            // the gAMA/cHRM/cICP chunks in the raw data are the fallback.
            let from_icc = zencodecs::cms::srgb_transform_icc(&info.source_color, None, cms_mode);
            let from_png = zencodecs::cms::png_srgb_transform_icc(raw_data, cms_mode);
            from_icc.or(from_png)
        } else {
            zencodecs::cms::srgb_transform_icc(&info.source_color, None, cms_mode)
        };

        let Some((src_icc, dst_icc)) = transform_icc else {
            return Ok(source); // Already sRGB
        };

        // Build and apply the transform.
        let format = source.format();
        let layout = format.layout();
        let alpha = format.color().alpha();
        let dst_icc_arc: std::sync::Arc<[u8]> = std::sync::Arc::from(dst_icc.as_slice());
        let icc_format = |profile| {
            zenpixels::ColorSpace::from_icc(profile, alpha, zenpixels::RenderingIntent::Perceptual)
                .and_then(|color| crate::format::PixelFormat::new(layout, color))
        };
        let Ok(src_fmt) = icc_format(std::sync::Arc::from(src_icc.as_slice())) else {
            return Ok(source);
        };
        let Ok(dst_fmt) = icc_format(std::sync::Arc::clone(&dst_icc_arc)) else {
            return Ok(source);
        };

        let transform = {
            use crate::CmsBackend as _;
            crate::Lcms.build_transform(&src_fmt, &dst_fmt, None)
        };

        match transform {
            Ok(row_transform) => {
                let transformed = crate::sources::IccTransformSource::from_transform(
                    source,
                    row_transform,
                    dst_icc_arc,
                );
                Ok(Box::new(transformed))
            }
            Err(e) => Err(at!(PipeError::Op(alloc::format!(
                "CMS transform failed: {e:?}"
            )))),
        }
    }

    /// Encode the streaming pipeline output.
    fn stream_encode(
        &self,
        mut output: crate::orchestrate::StreamingOutput,
        decision: &zencodecs::FormatDecision,
        preserve_carrier_orientation: bool,
        reconstructed_hdr: bool,
    ) -> crate::PipeResult<EncodeResult> {
        let mut source = output.source;
        let w = source.width();
        let h = source.height();
        let format = source.format();

        // Handle alpha removal for formats that don't support it (JPEG).
        let target_format = decision.format;
        // Reconstructed linear-float HDR targeted at integer-PQ HDR formats
        // (PNG / AVIF) encodes as 16-bit BT.2100 PQ (CICP 9/16/0/full).
        if reconstructed_hdr
            && format.layout().sample() == zenpixels::SampleType::F32
            && crate::format::format_transfer(&format) == crate::Transfer::Linear
            && matches!(
                target_format,
                zencodec::ImageFormat::Png | zencodec::ImageFormat::Avif
            )
        {
            let white = format
                .diffuse_white()
                .unwrap_or(zenpixels::DiffuseWhite::BT2408);
            let (pq_layout, pq_alpha) = if crate::format::format_has_alpha(&format) {
                (
                    zenpixels::SampleLayout::RGBA16,
                    zenpixels::AlphaMode::Straight,
                )
            } else {
                (zenpixels::SampleLayout::RGB16, zenpixels::AlphaMode::None)
            };
            let pq_fmt = zenpixels::PixelFormat::new(
                pq_layout,
                zenpixels::ColorSpace::rgb(
                    zenpixels::Primaries::Bt2020,
                    zenpixels::Transfer::Pq,
                    zenpixels::SignalRange::Full,
                    pq_alpha,
                    None,
                ),
            )
            .map_err(|e| at!(PipeError::Op(e.to_string())))?;
            if let Some(conv) =
                crate::ops::RowConverterOp::with_diffuse_white(format.clone(), pq_fmt, white)
            {
                source = Box::new(
                    crate::sources::TransformSource::new(source).push_boxed(Box::new(conv)),
                );
                let meta = output.metadata.get_or_insert_with(zencodec::Metadata::none);
                meta.icc_profile = None;
                meta.cicp = Some(zencodec::Cicp::new(9, 16, 0, true));
            }
        }
        let format = source.format();
        // HDR keeps its alpha for now. zencodecs tone-maps inside the encoder, and a matte
        // only means something after that. Opaque HDR encodes, translucent HDR refuses.
        let hdr = matches!(
            crate::format::format_transfer(&format),
            crate::Transfer::Pq | crate::Transfer::Hlg(_)
        );
        let format_has_alpha = crate::format::format_has_alpha(&format);
        let has_alpha_slot = format.layout().order().has_alpha_slot();
        let needs_alpha_removal =
            !target_format.supports_alpha() && (format_has_alpha || has_alpha_slot) && !hdr;

        if needs_alpha_removal {
            let matte = decision.matte.unwrap_or([255, 255, 255]);
            if format_has_alpha {
                // Composite onto the requested matte color in linear light while
                // preserving native bit depth and primaries when possible.
                if let Some(op) = crate::ops::MatteFlattenOp::for_format(
                    format.clone(),
                    matte,
                    crate::ops::MatteBlend::Linear,
                ) {
                    source = Box::new(crate::sources::TransformSource::new(source).push(op));
                } else {
                    if format != crate::format::RGBA8_SRGB {
                        let conv = crate::ops::RowConverterOp::new(
                            format.clone(),
                            crate::format::RGBA8_SRGB,
                        )
                        .ok_or_else(|| {
                            at!(PipeError::Op(alloc::format!(
                                "no conversion from {format:?} to composite on a matte"
                            )))
                        })?;
                        source = Box::new(
                            crate::sources::TransformSource::new(source).push_boxed(Box::new(conv)),
                        );
                    }
                    let op = crate::ops::MatteFlattenOp::new(matte[0], matte[1], matte[2]);
                    source = Box::new(crate::sources::TransformSource::new(source).push(op));
                }
            } else {
                // Opaque 4-channel pixels (AlphaMode::Opaque): strip the unused
                // alpha slot while preserving the source color space (including
                // opaque ICC profiles under CmsMode::Preserve).
                let rgb_same_color = crate::format::PixelFormat::new(
                    zenpixels::SampleLayout::new(
                        format.layout().sample(),
                        zenpixels::ChannelOrder::Rgb,
                    ),
                    format
                        .color()
                        .clone()
                        .with_alpha(zenpixels::AlphaMode::None),
                )
                .map_err(|error| at!(PipeError::Op(error.to_string())))?;
                if let Some(conv) = crate::ops::RowConverterOp::new(format.clone(), rgb_same_color)
                    .or_else(|| {
                        crate::ops::RowConverterOp::new(format.clone(), crate::format::RGB8_SRGB)
                    })
                {
                    source = Box::new(
                        crate::sources::TransformSource::new(source).push_boxed(Box::new(conv)),
                    );
                }
            }
        }

        let src_format = source.format();
        let control = self.control();

        let mut encode_request = self.encode_request(decision, preserve_carrier_orientation);
        if let Some(meta) = output.metadata.clone() {
            encode_request = encode_request.with_metadata(meta);
        }

        #[cfg(feature = "io")]
        if let Some(policy) = self.output_policy {
            if output.sidecar.is_some() {
                // A gain map is assembled from the whole image (MPF/tmap/jhgm).
                return Err(at!(PipeError::Codec(Box::new(
                    zencodec::UnsupportedOperation::GainMapEncode
                ))));
            }
            return self.planned_encode(
                encode_request,
                source,
                (w, h),
                target_format,
                policy,
                output.metadata.as_ref(),
            );
        }

        // Prepare gain map data for re-embedding (if sidecar was preserved).
        // These live outside the encode_request borrow scope. Gated on
        // `job-ultrahdr`: without it there is never a gain-map sidecar.
        #[cfg(feature = "job-ultrahdr")]
        let gain_map_data = output.sidecar.map(|sidecar| {
            let crate::sidecar::SidecarKind::GainMap { ref params } = sidecar.kind;
            // GainMapMetadata is a type alias for zencodec::GainMapParams
            // since ultrahdr-core 0.5 — the sidecar params ARE the metadata.
            let metadata = params.clone();
            // Repack to the tight 1- or 3-channel layout GainMap consumers
            // expect. The channel count follows the ISO 21496-1 metadata,
            // not pixel inspection; a resized sidecar comes out of the
            // layout pipeline expanded to RGBA with stride padding.
            let (width, height) = (sidecar.width(), sidecar.height());
            let src_ch = sidecar.format().layout().channels();
            let channels: u8 = if metadata.channels().is_multichannel() {
                3
            } else {
                1
            };
            let out_ch = channels as usize;
            let mut data =
                alloc::vec::Vec::with_capacity(width as usize * height as usize * out_ch);
            for y in 0..height as usize {
                let row_start = y * sidecar.stride();
                let row = &sidecar.data()[row_start..row_start + width as usize * src_ch];
                for px in row.chunks_exact(src_ch) {
                    for c in 0..out_ch {
                        data.push(px[c.min(src_ch - 1)]);
                    }
                }
            }
            let gain_map = zencodecs::GainMap {
                data,
                width,
                height,
                channels,
            };
            (gain_map, metadata)
        });

        // Attach gain map to encoder if the target format supports it.
        // Formats without gain map support (PNG, WebP, GIF, BMP, etc.)
        // silently drop the gain map — no error.
        let target_supports_gainmap = matches!(
            target_format,
            zencodec::ImageFormat::Jpeg | zencodec::ImageFormat::Avif | zencodec::ImageFormat::Jxl
        );
        #[cfg(feature = "job-ultrahdr")]
        if target_supports_gainmap && let Some((ref gm, ref meta)) = gain_map_data {
            encode_request = encode_request.with_gain_map(zencodecs::GainMapSource::Precomputed {
                gain_map: gm,
                metadata: meta,
            });
        }

        // When a gain map is present, use one-shot encode (gain map embedding
        // requires full-frame access for MPF/tmap/jhgm assembly).
        // Otherwise, try streaming encode with one-shot fallback.
        #[cfg(feature = "job-ultrahdr")]
        let has_gain_map_data = gain_map_data.is_some();
        #[cfg(not(feature = "job-ultrahdr"))]
        let has_gain_map_data = {
            let _ = target_supports_gainmap;
            false
        };
        let streaming_result = if has_gain_map_data {
            None // Force one-shot path
        } else {
            match encode_request.build_streaming_encoder(w, h) {
                Ok(enc) => Some(enc),
                Err(e) => {
                    if let Some(reason) = crate::error::codec_stop_reason(e.error()) {
                        return Err(at!(PipeError::Stopped(reason)));
                    }
                    None
                }
            }
        };
        match streaming_result {
            Some(streaming_enc) => {
                let mut sink =
                    crate::codec::EncoderSink::from_streaming(streaming_enc.encoder, src_format);
                crate::execute_with_pulse(source.as_mut(), &mut sink, Some(control.as_pulse()))?;
                let encode_output = sink
                    .take_output()
                    .ok_or_else(|| at!(PipeError::Op("encoder produced no output".to_string())))?;

                Ok(EncodeResult {
                    io_id: self.encode_io_id,
                    bytes: encode_output.data().to_vec(),
                    width: w,
                    height: h,
                    format: target_format,
                    mime_type: target_format.mime_type().to_string(),
                    extension: target_format.extension().to_string(),
                })
            }
            None => {
                // One-shot encode (full-frame materialize), preserving lossless,
                // effort, metadata, metadata_policy, codec_config, limits, and pulse.
                let materialized = crate::sources::MaterializedSource::from_source_with_pulse(
                    source,
                    Some(control.as_pulse()),
                )?;
                let pixels = at_crate!(zenpixels::PixelView::new(
                    materialized.data(),
                    materialized.width(),
                    materialized.height(),
                    materialized.stride(),
                    &src_format,
                ))
                .map_err_at(|e| PipeError::Codec(Box::new(e)))?;

                let mut oneshot_request =
                    self.encode_request(decision, preserve_carrier_orientation);
                if let Some(meta) = output.metadata {
                    oneshot_request = oneshot_request.with_metadata(meta);
                }

                // Re-attach gain map for one-shot encode (only if format supports it).
                #[cfg(feature = "job-ultrahdr")]
                if target_supports_gainmap && let Some((ref gm, ref meta)) = gain_map_data {
                    oneshot_request =
                        oneshot_request.with_gain_map(zencodecs::GainMapSource::Precomputed {
                            gain_map: gm,
                            metadata: meta,
                        });
                }

                let encode_output =
                    at_crate!(oneshot_request.encode(pixels)).map_err_at(codec_err_to_pipe)?;

                Ok(EncodeResult {
                    io_id: self.encode_io_id,
                    bytes: encode_output.data().to_vec(),
                    width: materialized.width(),
                    height: materialized.height(),
                    format: target_format,
                    mime_type: target_format.mime_type().to_string(),
                    extension: target_format.extension().to_string(),
                })
            }
        }
    }
}

/// Normalize to RGBA while retaining channel precision and color interpretation.
///
/// Adding alpha must not quantize an identity job before the encoder receives it.
/// Processing nodes remain responsible for their own format negotiation.
/// Whether `format` carries an orientation tag (`EXIF` / container transform)
/// so [`OrientationMode::PreserveCarrier`] can avoid raster rotation.
fn target_supports_orientation_carrier(format: zencodec::ImageFormat) -> bool {
    matches!(
        format,
        zencodec::ImageFormat::Jpeg
            | zencodec::ImageFormat::Png
            | zencodec::ImageFormat::WebP
            | zencodec::ImageFormat::Avif
            | zencodec::ImageFormat::Jxl
            | zencodec::ImageFormat::Tiff
    )
}

/// Map an upright pixel coordinate `(x, y)` back to stored raster coordinates
/// for a stored image of size `(stored_w, stored_h)`.
fn upright_to_stored_pos(
    o: zencodec::Orientation,
    x: u32,
    y: u32,
    stored_w: u32,
    stored_h: u32,
) -> (u32, u32) {
    match o {
        zencodec::Orientation::FlipH => (stored_w - 1 - x, y),
        zencodec::Orientation::Rotate180 => (stored_w - 1 - x, stored_h - 1 - y),
        zencodec::Orientation::FlipV => (x, stored_h - 1 - y),
        zencodec::Orientation::Transpose => (y, x),
        zencodec::Orientation::Rotate90 => (y, stored_h - 1 - x),
        zencodec::Orientation::Rotate270 => (stored_w - 1 - y, x),
        zencodec::Orientation::Transverse => (stored_w - 1 - y, stored_h - 1 - x),
        _ => (x, y),
    }
}

/// Transpose transposable nodes from upright display coordinates into stored-row
/// coordinates for [`OrientationMode::PreserveCarrier`].
///
/// Returns `None` if any node cannot cleanly commute with `orientation` (e.g.
/// overlays, watermarks, asymmetric spatial ops, or explicit orientation nodes),
/// causing the job to fall back transparently to [`OrientationMode::Bake`].
fn transpose_nodes_for_stored_orientation(
    nodes: &[Box<dyn zennode::NodeInstance>],
    orientation: zencodec::Orientation,
    mut cur_stored_w: u32,
    mut cur_stored_h: u32,
) -> Option<Vec<Box<dyn zennode::NodeInstance>>> {
    let swaps = orientation.swaps_axes();
    let mut out = Vec::with_capacity(nodes.len());

    for node in nodes {
        let id = node.schema().id;
        let mut cloned = node.clone_boxed();

        match id {
            // Pure resize / constrain: swap target width/height when orientation swaps axes.
            "zenresize.resize" | "zenresize.constrain" | "zenlayout.constrain" => {
                // Non-default asymmetric gravity or padding cannot commute cleanly without
                // transforming gravity; only commute plain resize/constrain without gravity.
                if cloned
                    .get_param("gravity")
                    .as_ref()
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.is_empty())
                {
                    return None;
                }
                if swaps {
                    for (wk, hk) in [("w", "h"), ("width", "height"), ("maxwidth", "maxheight")] {
                        let w = cloned.get_param(wk);
                        let h = cloned.get_param(hk);
                        if w.is_some() || h.is_some() {
                            if let Some(hv) = h {
                                cloned.set_param(wk, hv);
                            }
                            if let Some(wv) = w {
                                cloned.set_param(hk, wv);
                            }
                        }
                    }
                }
                if let Some(w) = cloned
                    .get_param("w")
                    .or_else(|| cloned.get_param("width"))
                    .and_then(|v| v.as_u32())
                    .filter(|&v| v > 0)
                {
                    cur_stored_w = w;
                }
                if let Some(h) = cloned
                    .get_param("h")
                    .or_else(|| cloned.get_param("height"))
                    .and_then(|v| v.as_u32())
                    .filter(|&v| v > 0)
                {
                    cur_stored_h = h;
                }
            }
            // Pixel-unit crop: map upright rect into stored coordinates via D4 inverse.
            "zenlayout.crop" => {
                let units_param = cloned.get_param("units");
                let units_is_px = units_param
                    .as_ref()
                    .and_then(|v| v.as_str())
                    .is_none_or(|u| u.is_empty() || u == "px" || u == "pixels");
                if !units_is_px {
                    return None;
                }
                let x_param = cloned.get_param("x")?;
                let y_param = cloned.get_param("y")?;
                let ux = x_param
                    .as_u32()
                    .or_else(|| x_param.as_i32().and_then(|v| u32::try_from(v).ok()))?;
                let uy = y_param
                    .as_u32()
                    .or_else(|| y_param.as_i32().and_then(|v| u32::try_from(v).ok()))?;
                let (w_key, w) = if let Some(v) = cloned.get_param("w").and_then(|v| v.as_u32()) {
                    ("w", v)
                } else {
                    ("width", cloned.get_param("width").and_then(|v| v.as_u32())?)
                };
                let (h_key, h) = if let Some(v) = cloned.get_param("h").and_then(|v| v.as_u32()) {
                    ("h", v)
                } else {
                    (
                        "height",
                        cloned.get_param("height").and_then(|v| v.as_u32())?,
                    )
                };
                if w == 0 || h == 0 || cur_stored_w == 0 || cur_stored_h == 0 {
                    return None;
                }
                let (up_w, up_h) = orientation.output_dimensions(cur_stored_w, cur_stored_h);
                if ux.checked_add(w)? > up_w || uy.checked_add(h)? > up_h {
                    return None;
                }
                let p0 = upright_to_stored_pos(orientation, ux, uy, cur_stored_w, cur_stored_h);
                let p1 = upright_to_stored_pos(
                    orientation,
                    ux + w - 1,
                    uy + h - 1,
                    cur_stored_w,
                    cur_stored_h,
                );
                let sx = p0.0.min(p1.0);
                let sy = p0.1.min(p1.1);
                let sw = p0.0.abs_diff(p1.0) + 1;
                let sh = p0.1.abs_diff(p1.1) + 1;
                if x_param.as_u32().is_some() {
                    cloned.set_param("x", zennode::ParamValue::U32(sx));
                    cloned.set_param("y", zennode::ParamValue::U32(sy));
                } else {
                    cloned.set_param("x", zennode::ParamValue::I32(sx as i32));
                    cloned.set_param("y", zennode::ParamValue::I32(sy as i32));
                }
                cloned.set_param(w_key, zennode::ParamValue::U32(sw));
                cloned.set_param(h_key, zennode::ParamValue::U32(sh));
                cur_stored_w = sw;
                cur_stored_h = sh;
            }
            // Per-pixel / codec / directive nodes commute freely with orientation.
            "zenpipe.remove_alpha"
            | "zenpipe.add_alpha"
            | "zenpipe.riapi.icc"
            | "zenpipe.riapi.hdr"
            | "zenpipe.riapi.frame"
            | "zenjpeg.encode"
            | "zenpng.encode"
            | "zenwebp.encode"
            | "zenwebp.encode_lossy"
            | "zenwebp.encode_lossless"
            | "zenavif.encode"
            | "zenjxl.encode"
            | "zentiff.encode" => {}
            // Any other node (orient, overlay, watermark, asymmetric spatial filter,
            // canvas extend, etc.) falls back cleanly to Bake.
            _ => return None,
        }

        out.push(cloned);
    }

    Some(out)
}

fn ensure_rgba(source: Box<dyn Source>) -> crate::PipeResult<Box<dyn Source>> {
    let src_format = source.format();

    // Build a target that matches the source primaries and transfer function
    // with RGBA layout at the same channel precision. Sources with no active
    // transparency keep `AlphaMode::Opaque` so opaque wide-gamut / ICC images
    // aren't misclassified as translucent downstream.
    let target_alpha = if crate::format::format_has_alpha(&src_format) {
        src_format.color().alpha()
    } else {
        zenpixels::AlphaMode::Opaque
    };
    let target_layout =
        zenpixels::SampleLayout::new(src_format.layout().sample(), zenpixels::ChannelOrder::Rgba);
    let target_color = match src_format.color() {
        zenpixels::ColorSpace::Gray {
            transfer,
            range,
            diffuse_white: white,
            ..
        } => zenpixels::ColorSpace::rgb(
            zenpixels::Primaries::Bt709,
            *transfer,
            *range,
            target_alpha,
            *white,
        ),
        other => other.clone().with_alpha(target_alpha),
    };
    let target = crate::format::PixelFormat::new(target_layout, target_color)
        .map_err(|error| at!(PipeError::Op(error.to_string())))?;

    if src_format == target {
        return Ok(source);
    }
    if let Some(converter) = crate::ops::RowConverterOp::new(src_format, target) {
        let transform =
            crate::sources::TransformSource::new(source).push_boxed(Box::new(converter));
        Ok(Box::new(transform))
    } else {
        Ok(source)
    }
}

/// Get raw bytes for an io_id from the IO map.
pub fn get_io_bytes(io: &HashMap<i32, IoSlot>, io_id: i32) -> Option<&[u8]> {
    match io.get(&io_id) {
        Some(IoSlot::Input(data)) => Some(data.as_slice()),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_normalization_keeps_narrow_u16_samples_and_interpretation() {
        let descriptor = zenpixels::PixelFormat::RGBA16_SRGB
            .with_range(zenpixels::SignalRange::Narrow)
            .unwrap();
        let data: Vec<u8> = [4096u16, 60160, 32768, 65535]
            .into_iter()
            .flat_map(u16::to_ne_bytes)
            .collect();
        let source =
            crate::sources::MaterializedSource::from_data(data.clone(), 1, 1, descriptor.clone());
        let normalized = ensure_rgba(Box::new(source)).unwrap();
        assert_eq!(normalized.format(), descriptor);
        let output = crate::sources::MaterializedSource::from_source(normalized).unwrap();
        assert_eq!(&output.data()[..data.len()], data.as_slice());
    }

    // ── Default output format (JSON-JOB-SPEC.md `encode.format`) ──
    //
    // Regression for `roundtrip_jpeg_no_nodes` (below, `nodes-jpeg`): with no
    // format/extension/encode node the selector saw `format: None`, treated it
    // as `Auto`, and a JPEG job came back as JPEG XL.

    #[test]
    fn default_format_is_keep_without_quality_profile() {
        let mut intent = zencodecs::CodecIntent::default();
        assert_eq!(intent.format, None);
        resolve_default_format(&mut intent);
        assert_eq!(intent.format, Some(zencodecs::FormatChoice::Keep));
    }

    #[test]
    fn default_format_is_auto_with_quality_profile() {
        let mut intent =
            zencodecs::CodecIntent::new().with_quality_profile(zencodecs::QualityProfile::Good);
        resolve_default_format(&mut intent);
        assert_eq!(intent.format, Some(zencodecs::FormatChoice::Auto));
    }

    #[test]
    fn explicit_format_is_left_alone() {
        let mut intent = zencodecs::CodecIntent::new()
            .with_format(zencodecs::FormatChoice::Specific(
                zencodec::ImageFormat::Png,
            ))
            .with_quality_profile(zencodecs::QualityProfile::Good);
        resolve_default_format(&mut intent);
        assert_eq!(
            intent.format,
            Some(zencodecs::FormatChoice::Specific(
                zencodec::ImageFormat::Png
            ))
        );
    }

    // ── Builder pattern ──

    #[test]
    fn builder_chaining_compiles_and_returns_self() {
        // Every builder method should return Self, enabling method chaining.
        let nodes: Vec<Box<dyn zennode::NodeInstance>> = vec![];
        let converters: Vec<&dyn crate::bridge::NodeConverter> = vec![];
        let _job = ImageJob::new()
            .add_input(0, vec![0u8; 4])
            .add_input_ref(2, &[1, 2, 3])
            .add_output(1)
            .with_decode_io(0)
            .with_encode_io(1)
            .with_nodes(&nodes)
            .with_converters(&converters)
            .with_intent(zencodecs::CodecIntent::default())
            .with_cms(CmsMode::None)
            .with_limits(Limits::default())
            .with_registry(zencodecs::AllowedFormats::all());
        // If this compiles, chaining works.
    }

    #[test]
    fn builder_defaults() {
        let job = ImageJob::new();
        assert_eq!(job.decode_io_id, 0);
        assert_eq!(job.encode_io_id, 1);
        assert!(job.io.is_empty());
        assert!(job.nodes.is_empty());
        assert!(job.converters.is_empty());
        assert!(job.limits.is_none());
        assert!(job.codec_config.is_none());
        assert!(job.trace_config.is_none());
    }

    #[test]
    fn builder_add_input_stores_data() {
        let data = vec![10u8, 20, 30];
        let job = ImageJob::new().add_input(5, data.clone());
        assert!(job.io.contains_key(&5));
        match &job.io[&5] {
            IoSlot::Input(d) => assert_eq!(d, &data),
            IoSlot::Output => panic!("expected Input"),
        }
    }

    #[test]
    fn builder_add_input_ref_clones_data() {
        let data = [10u8, 20, 30];
        let job = ImageJob::new().add_input_ref(3, &data);
        match &job.io[&3] {
            IoSlot::Input(d) => assert_eq!(d.as_slice(), &data),
            IoSlot::Output => panic!("expected Input"),
        }
    }

    #[test]
    fn builder_add_output_stores_output_variant() {
        let job = ImageJob::new().add_output(7);
        assert!(job.io.contains_key(&7));
        assert!(matches!(job.io[&7], IoSlot::Output));
    }

    #[test]
    fn builder_overwrite_io_slot() {
        // Adding input then output to the same io_id should overwrite.
        let job = ImageJob::new().add_input(0, vec![1, 2, 3]).add_output(0);
        assert!(matches!(job.io[&0], IoSlot::Output));
    }

    // ── get_io_bytes ──

    #[test]
    fn get_io_bytes_returns_input_data() {
        let mut io = HashMap::new();
        io.insert(0, IoSlot::Input(vec![0xDE, 0xAD, 0xBE, 0xEF]));
        let bytes = get_io_bytes(&io, 0);
        assert_eq!(bytes, Some([0xDE, 0xAD, 0xBE, 0xEF].as_slice()));
    }

    #[test]
    fn get_io_bytes_returns_none_for_output_slot() {
        let mut io = HashMap::new();
        io.insert(1, IoSlot::Output);
        assert_eq!(get_io_bytes(&io, 1), None);
    }

    #[test]
    fn get_io_bytes_returns_none_for_missing_key() {
        let io: HashMap<i32, IoSlot> = HashMap::new();
        assert_eq!(get_io_bytes(&io, 42), None);
    }

    #[test]
    fn get_io_bytes_empty_input() {
        let mut io = HashMap::new();
        io.insert(0, IoSlot::Input(vec![]));
        assert_eq!(get_io_bytes(&io, 0), Some([].as_slice()));
    }

    // ── Error paths ──

    #[test]
    fn deadline_is_shared_instead_of_restarted_for_each_stage() {
        use enough::Stop;
        let mut job = ImageJob::new()
            .with_limits(Limits::NONE.with_max_duration(core::time::Duration::from_secs(3600)));
        // Model a job whose original deadline has already expired. Asking for
        // the control at another stage must not grant a fresh hour.
        job.run_control = Some(zencodecs::SharedPulse::new(
            zencodec::how_far::StopOnly::new(crate::limits::Deadline::new(
                core::time::Duration::ZERO,
            )),
        ));
        for _ in 0..3 {
            assert_eq!(job.control().check(), Err(enough::StopReason::TimedOut));
        }
    }

    #[test]
    fn run_with_no_input_returns_error() {
        // No IO slots at all — run() should fail looking for decode_io_id=0.
        let result = ImageJob::new().add_output(1).run();
        assert!(result.is_err());
        let err = result.unwrap_err();
        let msg = alloc::format!("{err}");
        assert!(
            msg.contains("no input data"),
            "expected 'no input data' error, got: {msg}"
        );
    }

    #[test]
    fn run_with_output_slot_as_decode_input_returns_error() {
        // decode_io_id=0 points to an Output slot, not Input.
        let result = ImageJob::new().add_output(0).add_output(1).run();
        assert!(result.is_err());
        let err = result.unwrap_err();
        let msg = alloc::format!("{err}");
        assert!(
            msg.contains("no input data"),
            "expected 'no input data' error, got: {msg}"
        );
    }

    #[test]
    fn run_with_invalid_image_data_returns_probe_error() {
        // Valid Input slot but garbage data — probe should fail.
        let result = ImageJob::new()
            .add_input(0, vec![0, 0, 0, 0])
            .add_output(1)
            .run();
        assert!(result.is_err());
        let err = result.unwrap_err();
        let msg = alloc::format!("{err}");
        assert!(
            msg.contains("unrecognized") || msg.contains("codec") || msg.contains("format"),
            "expected probe error, got: {msg}"
        );
    }

    #[test]
    fn run_with_custom_decode_io_id_missing_returns_error() {
        // Set decode_io_id=5 but only have input at io_id=0.
        let result = ImageJob::new()
            .add_input(0, vec![1, 2, 3])
            .add_output(1)
            .with_decode_io(5)
            .run();
        assert!(result.is_err());
        let msg = alloc::format!("{}", result.unwrap_err());
        assert!(msg.contains("no input data for io_id 5"), "got: {msg}");
    }

    // ── CmsMode default ──

    #[test]
    fn cms_mode_default_is_preserve() {
        assert!(matches!(CmsMode::default(), CmsMode::Preserve));
    }

    // ── IoSlot Clone ──

    #[test]
    fn io_slot_input_clone() {
        let original = IoSlot::Input(vec![1, 2, 3, 4]);
        let cloned = original.clone();
        match (&original, &cloned) {
            (IoSlot::Input(a), IoSlot::Input(b)) => assert_eq!(a, b),
            _ => panic!("clone changed variant"),
        }
    }

    #[test]
    fn io_slot_output_clone() {
        let original = IoSlot::Output;
        let cloned = original.clone();
        assert!(matches!(cloned, IoSlot::Output));
    }

    // ── Struct field access ──

    #[test]
    fn encode_result_fields() {
        let er = EncodeResult {
            io_id: 1,
            bytes: vec![0xFF, 0xD8],
            width: 100,
            height: 200,
            format: zencodec::ImageFormat::Jpeg,
            mime_type: String::from("image/jpeg"),
            extension: String::from("jpg"),
        };
        assert_eq!(er.io_id, 1);
        assert_eq!(er.bytes, vec![0xFF, 0xD8]);
        assert_eq!(er.width, 100);
        assert_eq!(er.height, 200);
        assert_eq!(er.format, zencodec::ImageFormat::Jpeg);
        assert_eq!(er.mime_type, "image/jpeg");
        assert_eq!(er.extension, "jpg");
    }

    #[test]
    fn encode_result_clone_and_debug() {
        let er = EncodeResult {
            io_id: 0,
            bytes: vec![],
            width: 1,
            height: 1,
            format: zencodec::ImageFormat::Jpeg,
            mime_type: String::new(),
            extension: String::new(),
        };
        let cloned = er.clone();
        assert_eq!(cloned.io_id, er.io_id);
        // Debug should not panic.
        let _ = alloc::format!("{:?}", er);
    }

    #[test]
    fn decode_info_fields() {
        let di = DecodeInfo {
            io_id: 0,
            width: 640,
            height: 480,
            format: zencodec::ImageFormat::Jpeg,
            has_alpha: false,
            has_animation: false,
            mime_type: String::from("image/jpeg"),
        };
        assert_eq!(di.io_id, 0);
        assert_eq!(di.width, 640);
        assert_eq!(di.height, 480);
        assert_eq!(di.format, zencodec::ImageFormat::Jpeg);
        assert!(!di.has_alpha);
        assert!(!di.has_animation);
        assert_eq!(di.mime_type, "image/jpeg");
    }

    #[test]
    fn decode_info_clone_and_debug() {
        let di = DecodeInfo {
            io_id: 0,
            width: 1,
            height: 1,
            format: zencodec::ImageFormat::Png,
            has_alpha: true,
            has_animation: false,
            mime_type: String::from("image/png"),
        };
        let cloned = di.clone();
        assert_eq!(cloned.format, di.format);
        let _ = alloc::format!("{:?}", di);
    }

    #[test]
    fn job_result_fields() {
        let jr = JobResult {
            encode_results: vec![EncodeResult {
                io_id: 1,
                bytes: vec![1, 2, 3],
                width: 10,
                height: 10,
                format: zencodec::ImageFormat::Png,
                mime_type: String::from("image/png"),
                extension: String::from("png"),
            }],
            decode_infos: vec![DecodeInfo {
                io_id: 0,
                width: 10,
                height: 10,
                format: zencodec::ImageFormat::Png,
                has_alpha: false,
                has_animation: false,
                mime_type: String::from("image/png"),
            }],
            selection: None,
            trace: None,
        };
        assert_eq!(jr.encode_results.len(), 1);
        assert_eq!(jr.decode_infos.len(), 1);
        assert_eq!(jr.encode_results[0].io_id, 1);
        assert_eq!(jr.decode_infos[0].io_id, 0);
    }

    #[test]
    fn job_result_clone_and_debug() {
        let jr = JobResult {
            encode_results: vec![],
            decode_infos: vec![],
            selection: None,
            trace: None,
        };
        let cloned = jr.clone();
        assert!(cloned.encode_results.is_empty());
        let _ = alloc::format!("{:?}", jr);
    }

    // ── CmsMode variants ──

    #[test]
    fn cms_mode_copy() {
        let mode = CmsMode::SceneReferred;
        let copied = mode;
        assert!(matches!(copied, CmsMode::SceneReferred));
    }

    #[test]
    fn cms_mode_debug() {
        let _ = alloc::format!("{:?}", CmsMode::SrgbCompat);
        let _ = alloc::format!("{:?}", CmsMode::SceneReferred);
        let _ = alloc::format!("{:?}", CmsMode::None);
    }

    #[cfg(feature = "nodes-jxl")]
    #[test]
    fn jxl_level10_override_reaches_image_job_probe() {
        use zencodecs::config::CodecConfig;
        use zencodecs::{CodecIntent, FormatChoice, JxlCodestreamLevel, JxlDecoderConfig};

        // 16x16 linear RGBA F32, generated by the jxl_capability round trip.
        const JXL: &[u8] = &[
            0x00, 0x00, 0x00, 0x0c, 0x4a, 0x58, 0x4c, 0x20, 0x0d, 0x0a, 0x87, 0x0a, 0x00, 0x00,
            0x00, 0x14, 0x66, 0x74, 0x79, 0x70, 0x6a, 0x78, 0x6c, 0x20, 0x00, 0x00, 0x00, 0x00,
            0x6a, 0x78, 0x6c, 0x20, 0x00, 0x00, 0x00, 0x09, 0x6a, 0x78, 0x6c, 0x6c, 0x0a, 0x00,
            0x00, 0x00, 0xae, 0x6a, 0x78, 0x6c, 0x63, 0xff, 0x0a, 0x43, 0xc8, 0x09, 0x23, 0x10,
            0x8a, 0x16, 0x01, 0xe0, 0x1b, 0x4c, 0x80, 0x28, 0x00, 0x50, 0x02, 0x7d, 0xb5, 0x20,
            0x00, 0x00, 0x14, 0x1a, 0xfb, 0xe4, 0xb6, 0x55, 0x55, 0xf5, 0xff, 0x00, 0xfe, 0x1f,
            0xc0, 0x12, 0xc6, 0xc6, 0x9e, 0x18, 0x5c, 0x48, 0x38, 0x03, 0x77, 0x5e, 0x6b, 0x02,
            0x91, 0x5f, 0x2a, 0x54, 0x44, 0x21, 0xe1, 0xa1, 0x1b, 0x20, 0xe0, 0x01, 0x5d, 0x00,
            0x38, 0xdf, 0x6d, 0x9e, 0xdb, 0x83, 0xb1, 0x10, 0xc9, 0x83, 0x2e, 0xe6, 0x55, 0xc8,
            0xd9, 0xa3, 0xd5, 0xec, 0xbd, 0x87, 0x64, 0x00, 0x96, 0x94, 0x18, 0x40, 0x45, 0x14,
            0x34, 0x0d, 0xb0, 0xeb, 0x4a, 0x8d, 0x8c, 0xa5, 0x44, 0x4a, 0x8a, 0x91, 0x9f, 0x08,
            0x46, 0x1c, 0xbc, 0x2a, 0x8d, 0x70, 0x4b, 0x37, 0xb7, 0x2f, 0x78, 0xc7, 0xb1, 0x0b,
            0xa9, 0xb3, 0xf2, 0x10, 0xd7, 0x8f, 0x0d, 0x3b, 0x69, 0x46, 0xfd, 0x73, 0x53, 0xc9,
            0x45, 0x50, 0x27, 0x23, 0x49, 0xa9, 0x57, 0x9c, 0x4d, 0xbf, 0x40, 0x4a, 0xfc, 0x48,
            0x41, 0x4e, 0x5a, 0x1a, 0x10, 0x18, 0x56, 0x47, 0xe1, 0xe9, 0x86, 0xfb, 0x82, 0x15,
            0x52, 0xf2, 0x41, 0x94, 0x00,
        ];
        let config = || {
            CodecConfig::default().with_jxl_decoder(
                JxlDecoderConfig::new()
                    .with_max_still_codestream_level(JxlCodestreamLevel::Level10),
            )
        };
        let job = || {
            ImageJob::new()
                .add_input_ref(0, JXL)
                .add_output(1)
                .with_intent(
                    CodecIntent::new()
                        .with_format(FormatChoice::Specific(zencodec::ImageFormat::Png)),
                )
        };
        let error = job().probe().unwrap_err();
        let Some(zenjxl::JxlError::Decode(native)) =
            zencodec::find_cause::<zenjxl::JxlError>(&error)
        else {
            panic!("missing native Level 5 refusal: {error:?}");
        };
        assert_eq!(
            native.to_string(),
            "Security limit exceeded: bits_per_sample is 32, limit is 16"
        );
        let info = job().with_codec_config(config()).probe().unwrap();
        assert_eq!((info.width, info.height), (16, 16));
        assert!(info.has_alpha);
        let result = job().with_codec_config(config()).run().unwrap();
        let output = &result.encode_results[0];
        assert_eq!((output.width, output.height), (16, 16));
        assert_eq!(output.format, zencodec::ImageFormat::Png);

        struct TimedOut;
        impl enough::Stop for TimedOut {
            fn check(&self) -> Result<(), enough::StopReason> {
                Err(enough::StopReason::TimedOut)
            }
        }
        let error = job()
            .with_codec_config(config())
            .with_stop(TimedOut)
            .probe()
            .unwrap_err();
        assert!(matches!(
            error.error(),
            PipeError::Stopped(enough::StopReason::TimedOut)
        ));
    }

    // ── End-to-end with real JPEG ──

    /// End-to-end tests requiring a real JPEG codec.
    ///
    /// Run with: `cargo test --features job,nodes-jpeg,zencodecs/jpeg --lib -- job::tests::e2e_jpeg`
    ///
    /// The `nodes-jpeg` feature enables zenjpeg for zenpipe, while `zencodecs/jpeg`
    /// enables the JPEG codec inside zencodecs (used by `ImageJob::run()` for
    /// probing and format selection).
    #[cfg(feature = "nodes-jpeg")]
    mod e2e_jpeg {
        use super::*;

        /// Generate a small 8x8 JPEG using zenjpeg directly.
        fn make_test_jpeg() -> Vec<u8> {
            use zenjpeg::encoder::{ChromaSubsampling, EncoderConfig, PixelLayout};

            let w = 8u32;
            let h = 8u32;
            let bpp = 4usize; // RGBA
            let stride = w as usize * bpp;
            let mut pixels = vec![0u8; stride * h as usize];

            // Fill with a red gradient.
            for y in 0..h as usize {
                for x in 0..w as usize {
                    let i = y * stride + x * bpp;
                    pixels[i] = 200; // R
                    pixels[i + 1] = (x * 32) as u8; // G
                    pixels[i + 2] = (y * 32) as u8; // B
                    pixels[i + 3] = 255; // A
                }
            }

            let config = EncoderConfig::ycbcr(85.0, ChromaSubsampling::None)
                .progressive(false)
                .optimize_huffman(false);
            let mut enc = config
                .request()
                .encode_from_bytes(w, h, PixelLayout::Rgba8Srgb)
                .expect("encoder creation");

            enc.push(&pixels, h as usize, stride, enough::Unstoppable)
                .expect("push rows");
            enc.finish().expect("finish encode")
        }

        #[test]
        fn jpeg_probe_obeys_explicit_large_and_small_budgets() {
            let mut bytes = make_test_jpeg();
            let offset = bytes.windows(2).position(|m| m == [0xff, 0xc0]).unwrap();
            bytes[offset + 5..offset + 7].copy_from_slice(&14173_u16.to_be_bytes());
            bytes[offset + 7..offset + 9].copy_from_slice(&11339_u16.to_be_bytes());
            assert!(ImageJob::new().add_input_ref(0, &bytes).probe().is_err());
            let limits = Limits::NONE.with_max_pixels(200_000_000);
            let info = ImageJob::new()
                .with_limits(limits)
                .add_input_ref(0, &bytes)
                .probe()
                .unwrap();
            assert_eq!((info.width, info.height), (11339, 14173));
            let tight = Limits::NONE.with_max_pixels(120_000_000);
            assert!(
                ImageJob::new()
                    .with_limits(tight)
                    .add_input_ref(0, &bytes)
                    .probe()
                    .is_err()
            );
        }

        #[test]
        fn roundtrip_jpeg_no_nodes() {
            let jpeg_data = make_test_jpeg();

            // Verify it starts with JPEG SOI marker.
            assert_eq!(&jpeg_data[..2], &[0xFF, 0xD8], "not a valid JPEG");

            let result = ImageJob::new()
                .add_input(0, jpeg_data)
                .add_output(1)
                .with_cms(CmsMode::None)
                .run();

            let result = result.expect("ImageJob::run() failed");

            // Should have exactly one encode result and one decode info.
            assert_eq!(result.encode_results.len(), 1);
            assert_eq!(result.decode_infos.len(), 1);

            // Decode info should reflect the 8x8 JPEG input.
            let di = &result.decode_infos[0];
            assert_eq!(di.io_id, 0);
            assert_eq!(di.width, 8);
            assert_eq!(di.height, 8);
            assert_eq!(di.format, zencodec::ImageFormat::Jpeg);
            assert!(!di.has_alpha);
            assert!(!di.has_animation);
            assert_eq!(di.mime_type, "image/jpeg");

            // Encode result should contain valid output bytes.
            let er = &result.encode_results[0];
            assert_eq!(er.io_id, 1);
            assert!(!er.bytes.is_empty(), "output bytes should not be empty");
            assert_eq!(er.width, 8);
            assert_eq!(er.height, 8);

            // Output should be a valid JPEG (starts with SOI, ends with EOI).
            assert_eq!(
                &er.bytes[..2],
                &[0xFF, 0xD8],
                "output should start with JPEG SOI"
            );
            assert_eq!(
                &er.bytes[er.bytes.len() - 2..],
                &[0xFF, 0xD9],
                "output should end with JPEG EOI"
            );
        }

        #[test]
        fn roundtrip_jpeg_custom_io_ids() {
            let jpeg_data = make_test_jpeg();

            let result = ImageJob::new()
                .add_input(10, jpeg_data)
                .add_output(20)
                .with_decode_io(10)
                .with_encode_io(20)
                .with_cms(CmsMode::None)
                .run()
                .expect("ImageJob with custom io_ids failed");

            assert_eq!(result.decode_infos[0].io_id, 10);
            assert_eq!(result.encode_results[0].io_id, 20);
        }

        #[test]
        fn memory_limit_rejects_before_execution() {
            // The orchestrate pre-flight estimate gate must reject a job whose
            // budget can't cover even one strip — proving Limits now reach
            // past the pre-decode dimension checks.
            let jpeg_data = make_test_jpeg();
            let err = ImageJob::new()
                .add_input(0, jpeg_data)
                .add_output(1)
                .with_cms(CmsMode::None)
                .with_limits(Limits {
                    max_memory_bytes: Some(1),
                    ..Limits::NONE
                })
                .run()
                .expect_err("1-byte memory budget must fail");
            let msg = err.to_string();
            assert!(
                msg.contains("memory") || msg.contains("Limit"),
                "unexpected error: {msg}"
            );
        }

        #[test]
        fn to_codec_limits_maps_fields() {
            let l = Limits {
                max_pixels: Some(1_000_000),
                max_width: Some(2000),
                max_height: Some(1500),
                max_frames: Some(50),
                max_total_pixels: Some(7_000_000),
                max_output_bytes: Some(123_456),
                ..Limits::NONE
            };
            let rl = l.to_codec_limits();
            assert_eq!(rl.max_pixels, Some(1_000_000));
            assert_eq!(rl.max_width, Some(2000));
            assert_eq!(rl.max_height, Some(1500));
            assert_eq!(rl.max_frames, Some(50));
            // zenpipe#18: the cumulative animation budget must reach the codec layer.
            assert_eq!(rl.max_total_pixels, Some(7_000_000));
            assert_eq!(rl.max_output_bytes, Some(123_456));
        }

        /// An already-expired deadline reaches `DecodeRequest`/`EncodeRequest`
        /// and surfaces with its `StopReason::TimedOut` intact as `PipeError::Stopped`.
        #[test]
        fn expired_deadline_cancels_inside_codec() {
            let jpeg_data = make_test_jpeg();
            let err = ImageJob::new()
                .add_input(0, jpeg_data)
                .add_output(1)
                .with_cms(CmsMode::None)
                .with_limits(Limits::NONE.with_max_duration(core::time::Duration::ZERO))
                .run()
                .expect_err("expired deadline must fail the job");
            assert!(
                matches!(
                    err.error(),
                    PipeError::Stopped(enough::StopReason::TimedOut)
                ),
                "expected PipeError::Stopped(TimedOut), got: {err}"
            );
        }
    }
}

/// The animated route hands the job's one control to its codecs, so a stop is
/// seen inside a frame (decoder creation, frame rendering, frame encoding), not
/// only between frames. Each test runs the route with a control that is stopped
/// from its `fail_at`-th poll on, with zenpipe's deadline reason, and counts
/// every poll.
#[cfg(all(test, feature = "nodes-gif"))]
mod animation_control_tests {
    use super::*;
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use zencodec::animation::FrameDuration;
    use zencodec::enough::{Stop, StopReason};
    use zencodec::how_far::{Child, Execution, PhaseSpec, PlanError, Pulse, Report};

    const W: u32 = 24;
    const H: u32 = 16;
    const FRAMES: u32 = 3;

    struct Control {
        polls: Arc<AtomicUsize>,
        fail_at: usize,
    }
    impl Stop for Control {
        fn check(&self) -> Result<(), StopReason> {
            if self.polls.fetch_add(1, Ordering::Relaxed) >= self.fail_at {
                Err(StopReason::Cancelled)
            } else {
                Ok(())
            }
        }
    }
    impl Report for Control {
        fn advance(&self, _completed: u64) {}
    }
    impl Pulse for Control {
        fn split(
            &self,
            _execution: Execution,
            _parts: &[PhaseSpec<'_>],
        ) -> Result<Vec<Child<'_>>, PlanError> {
            Err(PlanError::Unsupported)
        }
    }

    fn control(fail_at: usize) -> (zencodec::SharedPulse, Arc<AtomicUsize>) {
        let polls = Arc::new(AtomicUsize::new(0));
        let pulse = zencodec::SharedPulse::new(Control {
            polls: polls.clone(),
            fail_at,
        });
        (pulse, polls)
    }

    fn animated_gif() -> Vec<u8> {
        let stride = W as usize * 4;
        let mut encoder = zencodecs::EncodeRequest::new(zencodec::ImageFormat::Gif)
            .animation_frame_encoder(W, H)
            .unwrap();
        for frame in 0..FRAMES {
            let bytes: Vec<u8> = (0..W * H)
                .flat_map(|n| [(n * 7 + frame * 40) as u8, (frame * 60) as u8, 200, 255])
                .collect();
            let pixels =
                zenpixels::PixelView::new(&bytes, W, H, stride, &zenpixels::formats::RGBA8_SRGB)
                    .unwrap();
            encoder
                .push_frame(pixels, FrameDuration::from_millis(100), None)
                .unwrap();
        }
        encoder.finish(None).unwrap().into_vec()
    }

    fn run(
        gif: &[u8],
        limits: Option<&zencodecs::Limits>,
        control: &zencodec::SharedPulse,
    ) -> crate::PipeResult<Option<(Vec<u8>, u32, u32)>> {
        transcode_animated_nodes(
            gif,
            &zencodecs::AllowedFormats::all(),
            limits,
            None,
            &[],
            &[],
            zencodec::ImageFormat::Gif,
            80.0,
            false,
            None,
            control,
            None,
        )
    }

    fn frames_in(gif: &[u8]) -> u32 {
        let mut decoder = zencodecs::DecodeRequest::new(gif)
            .animation_frame_decoder()
            .unwrap();
        let mut frames = 0;
        while decoder.render_next_frame_owned(None).unwrap().is_some() {
            frames += 1;
        }
        frames
    }

    #[test]
    fn image_job_admits_the_combined_animation_peak() {
        assert_animation_admission(zencodec::ImageFormat::Gif);
    }

    #[cfg(feature = "nodes-png")]
    #[test]
    fn image_job_admits_apng_frame_retention_and_optimization() {
        assert_animation_admission(zencodec::ImageFormat::Png);
    }

    fn assert_animation_admission(target: zencodec::ImageFormat) {
        let gif = animated_gif();
        let format = crate::format::RGBA8_SRGB;
        let decode = zencodecs::DecodeRequest::new(&gif).estimate().unwrap();
        let encode = zencodecs::EncodeRequest::new(target)
            .estimate(W, H, format.clone())
            .unwrap();
        let separate = codec_peak_floor(&decode, W, H, &format)
            .saturating_add((gif.len() as u64).saturating_mul(2))
            .max(codec_peak_floor(&encode, W, H, &format));
        let job = || {
            ImageJob::new()
                .add_input_ref(0, &gif)
                .add_output(1)
                .with_intent(
                    zencodecs::CodecIntent::new()
                        .with_format(zencodecs::FormatChoice::Specific(target)),
                )
        };
        let rejected = job()
            .with_limits(Limits::NONE.with_max_memory_bytes(separate))
            .run()
            .expect_err("the stages fit separately, but their combined memory exceeds the limit");
        let PipeError::LimitExceeded(message) = rejected.error() else {
            panic!("expected a memory limit refusal, got {rejected}");
        };
        let combined: u64 = message
            .strip_prefix("estimated peak memory ")
            .and_then(|msg| msg.split_once(" bytes"))
            .expect("combined graph and codec peak")
            .0
            .parse()
            .unwrap();
        let admitted = job()
            .with_limits(Limits::NONE.with_max_memory_bytes(combined))
            .run()
            .unwrap();
        let unbounded = job().run().unwrap();
        let output = &admitted.encode_results[0];
        assert_eq!(output.format, target);
        let bytes = &output.bytes;
        assert_eq!(bytes, &unbounded.encode_results[0].bytes);
        assert_eq!(frames_in(bytes), FRAMES);
    }

    /// A control that is already stopped refuses before any frame renders. The
    /// pixel budget is smaller than one frame: a route that renders a frame
    /// before its codec consults the control fails on that budget instead.
    #[test]
    fn a_stopped_control_refuses_before_the_first_frame_renders() {
        let gif = animated_gif();
        let budget = zencodecs::Limits::none().with_max_total_pixels(u64::from(W * H) - 1);
        let (stopped, polls) = control(0);
        match run(&gif, Some(&budget), &stopped) {
            Err(e) => assert!(
                matches!(e.error(), PipeError::Stopped(StopReason::Cancelled)),
                "expected the control's refusal, got {e}"
            ),
            Ok(_) => panic!("a stopped control must refuse the route"),
        }
        assert_eq!(
            polls.load(Ordering::Relaxed),
            1,
            "the first poll refuses and nothing polls after it"
        );
    }

    /// Every poll the route makes refuses there, with the control's reason, no
    /// output, and no later poll.
    #[test]
    fn every_poll_of_the_animated_route_refuses_without_output() {
        let gif = animated_gif();
        let (unstopped, polls) = control(usize::MAX);
        let (bytes, w, h) = run(&gif, None, &unstopped)
            .expect("unstopped route")
            .expect("GIF has an animation encoder");
        assert_eq!((w, h), (W, H));
        assert_eq!(
            frames_in(&bytes),
            FRAMES,
            "an unstopped route keeps every frame"
        );
        let total = polls.load(Ordering::Relaxed);
        assert!(total > 0, "the route never polled its control");
        let mut failures = Vec::new();
        for fail_at in 0..total {
            let (stopped, polls) = control(fail_at);
            match run(&gif, None, &stopped) {
                Ok(_) => failures.push(alloc::format!(
                    "poll {fail_at}/{total}: completed after the control stopped"
                )),
                Err(e) if !matches!(e.error(), PipeError::Stopped(StopReason::Cancelled)) => {
                    failures.push(alloc::format!("poll {fail_at}/{total}: refused as {e}"))
                }
                Err(_) => {}
            }
            let seen = polls.load(Ordering::Relaxed);
            if seen != fail_at + 1 {
                failures.push(alloc::format!(
                    "poll {fail_at}/{total}: {seen} polls, expected {} (work continued after the refusal)",
                    fail_at + 1
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "{} wrong stop points:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    #[cfg(feature = "nodes-png")]
    #[test]
    fn image_job_pulse_stop_policy_lossless_and_selection_trace() {
        // Minimal 4x4 PNG input.
        let px = [128u8; 4 * 4 * 3];
        let view =
            zenpixels::PixelView::new(&px, 4, 4, 12, &zenpixels::formats::RGB8_SRGB).unwrap();
        let png_bytes = zencodecs::EncodeRequest::new(zencodec::ImageFormat::Png)
            .encode(view)
            .unwrap()
            .into_vec();

        // 1. with_lossless(false) sets BoolKeep::False rather than None.
        let job_false = ImageJob::new().with_lossless(false);
        assert_eq!(job_false.intent.lossless, Some(zencodecs::BoolKeep::False));

        // 2. with_stop preserves exact StopReason (TimedOut).
        struct TimedOutStop;
        impl enough::Stop for TimedOutStop {
            fn check(&self) -> Result<(), StopReason> {
                Err(StopReason::TimedOut)
            }
        }
        let err = ImageJob::new()
            .add_input(0, png_bytes.clone())
            .add_output(1)
            .with_stop(TimedOutStop)
            .run()
            .unwrap_err();
        assert!(
            matches!(err.error(), PipeError::Stopped(StopReason::TimedOut)),
            "expected PipeError::Stopped(TimedOut), got {err:?}"
        );

        // 3. with_policy, EncodeResult.format, and JobResult.selection are populated.
        let result = ImageJob::new()
            .add_input(0, png_bytes)
            .add_output(1)
            .with_policy(zencodecs::CodecPolicy::default())
            .with_intent(zencodecs::CodecIntent::new().with_format(
                zencodecs::FormatChoice::Specific(zencodec::ImageFormat::Png),
            ))
            .run()
            .expect("ImageJob with policy should succeed");
        assert_eq!(result.encode_results[0].format, zencodec::ImageFormat::Png);
        assert!(
            result.selection.is_some(),
            "JobResult.selection must preserve FormatDecision.trace"
        );
    }
}
