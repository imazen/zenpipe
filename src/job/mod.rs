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
        #[allow(unused_mut)]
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

mod exec;
pub use exec::get_io_bytes;
use exec::*;
pub(crate) use exec::{
    apply_encode_node_intent, decision_hint_overrides, resolve_default_format,
    transcode_animated_nodes,
};

#[cfg(test)]
mod tests;
