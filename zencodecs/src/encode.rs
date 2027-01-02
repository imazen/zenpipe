//! Image encoding.
//!
//! Uses [`dispatch::build_encoder`](crate::dispatch::build_encoder) for format dispatch.
//! Each codec's `Encoder` trait impl handles pixel format dispatch internally;
//! pixel format negotiation is handled by [`zenpixels_convert::OutputPlan::adapt_for_encode`].

use crate::config::CodecConfig;
use crate::dispatch::EncodeParams;
use crate::error::Result;
use crate::estimate::{
    ComputeEnvironment, ImageCharacteristics, ResourceEstimate, check_estimate_against_limits,
    estimate_encode,
};
#[cfg(feature = "jpeg-ultrahdr")]
use crate::pixel::{ImgRef, Rgb, Rgba};
use crate::policy::CodecPolicy;
use crate::quality::{QualityIntent, QualityProfile};
use crate::select::ImageFacts;
use crate::speed::EncodeSpeed;
use crate::{AllowedFormats, CodecError, ImageFormat, Limits, Metadata, SharedPulse};
use whereat::at;
use zencodec::encode::EncodePolicy;
use zencodec::{ColorEmitPolicy, MetadataPolicy};
use zenpixels::{ColorSpace, PixelFormat, PixelView};

pub use zencodec::encode::EncodeOutput;

#[cfg(any(
    feature = "jpeg-ultrahdr",
    feature = "avif-encode",
    all(feature = "jxl-encode", feature = "jxl-decode")
))]
struct PrecomputedGainMapRef<'a> {
    data: &'a [u8],
    width: u32,
    height: u32,
    channels: u8,
    metadata: &'a zencodec::gainmap::GainMapMetadata,
}

/// Image encode request builder.
///
/// # Example
///
/// ```no_run
/// use zencodecs::{EncodeRequest, ImageFormat};
/// use zenpixels::{PixelBuf, PixelFormat};
///
/// let buf = PixelBuf::from_bytes(vec![0u8; 100 * 100 * 4], 100, 100, PixelFormat::RGBA8_SRGB).unwrap();
/// let output = EncodeRequest::new(ImageFormat::WebP)
///     .with_quality(85.0)
///     .encode(buf.as_view())?;
/// # Ok::<(), whereat::At<zencodecs::CodecError>>(())
/// ```
pub struct EncodeRequest<'a> {
    format: Option<ImageFormat>,
    quality: Option<f32>,
    quality_profile: Option<QualityProfile>,
    dpr: Option<f32>,
    effort: Option<u32>,
    /// Named speed preset; resolved to a per-format effort (and, for
    /// `Fastest`, sequential threading) at build time. `effort` wins.
    speed: Option<EncodeSpeed>,
    lossless: bool,
    prefer_streaming: bool,
    limits: Option<Limits>,
    pulse: SharedPulse,
    metadata: Option<Metadata>,
    /// Retention policy applied to `metadata` when the codec embeds it.
    /// Defaults to [`MetadataPolicy::PreserveExact`] (verbatim).
    metadata_policy: MetadataPolicy,
    registry: Option<AllowedFormats>,
    codec_config: Option<&'a CodecConfig>,
    policy: Option<CodecPolicy>,
    encode_policy: Option<EncodePolicy>,
    orientation_mode: Option<zencodec::encode::EncodeOrientation>,
    /// Optional loop count for animation encoding (`Some(0)` = infinite,
    /// `Some(n)` = `n` loops, `None` = codec default).
    loop_count: Option<u32>,
    /// Optional explicit alpha-presence hint for auto-format selection when
    /// encoding buffers whose pixel format has an alpha slot but whose pixels
    /// are actually opaque.
    alpha_hint: Option<bool>,
    #[cfg(feature = "tonemap")]
    tone_map_policy: crate::ToneMapPolicy,
    #[cfg(feature = "tonemap")]
    tone_map_peak: crate::ToneMapPeak,
    image_facts: Option<ImageFacts>,
    /// Explicit color signal to emit when the pixel descriptor can't carry it
    /// (e.g. an ICC-resolved source primary set). PNG-only today. See
    /// [`with_cicp`](Self::with_cicp).
    cicp: Option<zencodec::Cicp>,
    /// Quality for UltraHDR gain map JPEG (0-100). Only used by `encode_ultrahdr_*`.
    #[cfg(feature = "jpeg-ultrahdr")]
    gainmap_quality: Option<f32>,
    /// Precomputed gain map data + ISO 21496-1 metadata for embedding in JPEG/AVIF/JXL.
    #[cfg(any(
        feature = "jpeg-ultrahdr",
        feature = "avif-encode",
        all(feature = "jxl-encode", feature = "jxl-decode")
    ))]
    gain_map_source: Option<PrecomputedGainMapRef<'a>>,
    /// Caller-provided custom encoder config (e.g. for `ImageFormat::Custom`
    /// codecs such as `imij` or custom format overrides, `#88`).
    custom_encoder: Option<&'a dyn crate::dispatch::CustomEncoderConfig>,
}

impl<'a> EncodeRequest<'a> {
    /// Encode to a specific format.
    pub fn new(format: ImageFormat) -> Self {
        Self {
            format: Some(format),
            quality: None,
            quality_profile: None,
            dpr: None,
            effort: None,
            speed: None,
            lossless: false,
            prefer_streaming: false,
            limits: Some(crate::limits::server_limits()),
            pulse: SharedPulse::default(),
            metadata: None,
            metadata_policy: MetadataPolicy::PreserveExact,
            registry: None,
            codec_config: None,
            policy: None,
            encode_policy: None,
            orientation_mode: None,
            loop_count: None,
            alpha_hint: None,
            #[cfg(feature = "tonemap")]
            tone_map_policy: crate::ToneMapPolicy::Bt2408,
            #[cfg(feature = "tonemap")]
            tone_map_peak: crate::ToneMapPeak::Declared,
            image_facts: None,
            cicp: None,
            #[cfg(feature = "jpeg-ultrahdr")]
            gainmap_quality: None,
            #[cfg(any(
                feature = "jpeg-ultrahdr",
                feature = "avif-encode",
                all(feature = "jxl-encode", feature = "jxl-decode")
            ))]
            gain_map_source: None,
            custom_encoder: None,
        }
    }

    /// Supply a caller-provided [`CustomEncoderConfig`](crate::dispatch::CustomEncoderConfig)
    /// for one-shot and streaming encodes (including `ImageFormat::Custom`
    /// formats registered in [`AllowedFormats::with_registered_custom_encode`], `#88`).
    pub fn with_custom_encoder(
        mut self,
        encoder: &'a dyn crate::dispatch::CustomEncoderConfig,
    ) -> Self {
        self.custom_encoder = Some(encoder);
        self
    }

    /// Require stored sample orientation or physically upright samples.
    /// Omission preserves codec defaults. Unsupported codecs refuse before
    /// encoding; metadata supplies the intrinsic orientation.
    pub fn with_orientation_mode(mut self, mode: zencodec::encode::EncodeOrientation) -> Self {
        self.orientation_mode = Some(mode);
        self
    }

    /// Set the animation loop count (`Some(0)` = infinite, `Some(n)` = `n` loops,
    /// `None` = codec default). Used by [`animation_frame_encoder`](Self::animation_frame_encoder).
    pub fn with_loop_count(mut self, count: Option<u32>) -> Self {
        self.loop_count = count;
        self
    }

    /// Override alpha presence for auto-format selection (e.g. set `false` when
    /// encoding an RGBA8 buffer whose pixels are all opaque so JPEG remains eligible).
    /// Ignored when an explicit format or [`with_image_facts`](Self::with_image_facts) is set.
    pub fn with_alpha_hint(mut self, has_alpha: bool) -> Self {
        self.alpha_hint = Some(has_alpha);
        self
    }

    /// Auto-select best format based on image stats and allowed encoders.
    pub fn auto() -> Self {
        Self {
            format: None,
            quality: None,
            quality_profile: None,
            dpr: None,
            effort: None,
            speed: None,
            lossless: false,
            prefer_streaming: false,
            limits: Some(crate::limits::server_limits()),
            pulse: SharedPulse::default(),
            metadata: None,
            metadata_policy: MetadataPolicy::PreserveExact,
            registry: None,
            codec_config: None,
            policy: None,
            encode_policy: None,
            orientation_mode: None,
            loop_count: None,
            alpha_hint: None,
            #[cfg(feature = "tonemap")]
            tone_map_policy: crate::ToneMapPolicy::Bt2408,
            #[cfg(feature = "tonemap")]
            tone_map_peak: crate::ToneMapPeak::Declared,
            image_facts: None,
            cicp: None,
            #[cfg(feature = "jpeg-ultrahdr")]
            gainmap_quality: None,
            #[cfg(any(
                feature = "jpeg-ultrahdr",
                feature = "avif-encode",
                all(feature = "jxl-encode", feature = "jxl-decode")
            ))]
            gain_map_source: None,
            custom_encoder: None,
        }
    }

    /// What HDR pixels do for an SDR-only target, in still-image one-shot and row
    /// encodes. By default they tone-map. [`Preserve`](crate::ToneMapPolicy::Preserve)
    /// refuses instead. Strict encode policy also refuses irreversible conversion.
    /// HDR-capable targets retain HDR.
    #[cfg(feature = "tonemap")]
    pub fn with_tone_map_policy(mut self, policy: crate::ToneMapPolicy) -> Self {
        self.tone_map_policy = policy;
        self
    }

    /// Control how the HDR content peak luminance is determined when tone-mapping
    /// PQ sources (`Declared` default, `Measured` on one-shot, or `Fixed(Nits)`).
    #[cfg(feature = "tonemap")]
    pub fn with_tone_map_peak(mut self, peak: crate::ToneMapPeak) -> Self {
        self.tone_map_peak = peak;
        self
    }

    /// Set quality (0-100).
    pub fn with_quality(mut self, quality: f32) -> Self {
        self.quality = Some(quality);
        self
    }

    /// Prefer incremental encoded output when the codec supports it.
    ///
    /// Explicit encoder settings in [`crate::config::CodecConfig`] take precedence. This is
    /// a preference: call `begin` on the built encoder and inspect its timing
    /// to learn whether that particular configuration streams.
    pub fn with_prefer_streaming(mut self, prefer: bool) -> Self {
        self.prefer_streaming = prefer;
        self
    }

    /// Set encoding effort (speed/quality tradeoff).
    pub fn with_effort(mut self, effort: u32) -> Self {
        self.effort = Some(effort);
        self
    }

    /// Set a named encode-speed preset (zenpipe#28).
    ///
    /// Resolves to a per-codec generic effort once the output format is
    /// known — see [`EncodeSpeed::generic_effort`] for the table — so the
    /// same `Realtime` request gets a cheap AVIF speed and a mild JPEG
    /// trellis setting. [`EncodeSpeed::Fastest`] additionally forces
    /// [`ThreadingPolicy::Sequential`](zencodec::ThreadingPolicy::Sequential)
    /// on the codec's limits. An explicit [`with_effort`](Self::with_effort)
    /// always takes precedence over the preset's effort.
    pub fn with_speed(mut self, speed: EncodeSpeed) -> Self {
        self.speed = Some(speed);
        self
    }

    /// The speed preset set via [`with_speed`](Self::with_speed), if any.
    pub fn speed(&self) -> Option<EncodeSpeed> {
        self.speed
    }

    /// Effort to hand the codec for `format`: explicit `effort`, else the
    /// preset's per-format value, else `None` (codec default).
    fn effort_for(&self, format: ImageFormat) -> Option<u32> {
        self.effort
            .or_else(|| self.speed.map(|s| s.generic_effort(format)))
    }

    /// Limits with the preset's threading applied, when that changes
    /// anything (only `Fastest` does). `None` → use the caller's limits as-is.
    fn speed_limits(&self) -> Option<Limits> {
        let speed = self.speed?;
        let base = self.limits.unwrap_or_else(crate::limits::server_limits);
        let applied = speed.apply_to_limits(base);
        (applied.threading != base.threading).then_some(applied)
    }

    /// Request lossless encoding.
    pub fn with_lossless(mut self, lossless: bool) -> Self {
        self.lossless = lossless;
        self
    }

    /// Set resource limits.
    ///
    /// Without this call the request uses bounded server defaults (16 384 px
    /// per side, 120 MP, 4 GiB, 10 000 frames, 1 Gpixel in total). Pass
    /// `Limits::none()` to opt out of every bound.
    pub fn with_limits(mut self, limits: Limits) -> Self {
        self.limits = Some(limits);
        self
    }

    /// Retain an operation pulse (cancellation, progress, phase planning) for
    /// every codec job this request creates. The default is the no-op pulse.
    /// A cancellation-only source fits through `zencodec::how_far::StopOnly`.
    pub fn with_pulse(mut self, pulse: SharedPulse) -> Self {
        self.pulse = pulse;
        self
    }

    /// Set metadata to embed in the output (ICC profile, EXIF, XMP).
    ///
    /// Not all formats carry every metadata type. Descriptive metadata may be
    /// omitted; unsupported color signaling can be rejected to avoid changing
    /// the meaning of the pixels. This method does not convert colors. Use an
    /// explicit pixel conversion before encoding to a restricted format such
    /// as GIF, or select `TranscodeColor::Srgb8` in the high-level transcode API.
    pub fn with_metadata(mut self, metadata: Metadata) -> Self {
        self.metadata = Some(metadata);
        self
    }

    /// Set the metadata **retention policy** applied when the codec embeds the
    /// metadata attached via [`with_metadata`](Self::with_metadata).
    ///
    /// Defaults to [`MetadataPolicy::PreserveExact`] — embed verbatim, reconciling
    /// only a stale EXIF orientation tag (the double-rotation guard). For web
    /// publishing prefer [`MetadataPolicy::Web`], which strips
    /// GPS/camera/timestamps/XMP while keeping orientation, rights, and color
    /// signaling. The policy is applied before handing the metadata to the codec.
    pub fn with_metadata_policy(mut self, policy: MetadataPolicy) -> Self {
        self.metadata_policy = policy;
        self
    }

    /// Set a codec registry to control which formats are enabled.
    pub fn with_registry(mut self, registry: AllowedFormats) -> Self {
        self.registry = Some(registry);
        self
    }

    /// Set format-specific codec configuration.
    ///
    /// When set, the relevant codec's config overrides the generic
    /// quality/effort parameters for that format.
    pub fn with_codec_config(mut self, config: &'a CodecConfig) -> Self {
        self.codec_config = Some(config);
        self
    }

    /// Set a named quality profile instead of a raw quality value.
    ///
    /// Quality profiles map to per-codec calibrated settings via
    /// imageflow's perceptual tuning tables. When both `with_quality()`
    /// and `with_quality_profile()` are set, the profile takes precedence.
    pub fn with_quality_profile(mut self, profile: QualityProfile) -> Self {
        self.quality_profile = Some(profile);
        self
    }

    /// Set device pixel ratio for quality adjustment.
    ///
    /// At DPR 1.0, artifacts are magnified 3x → quality increases.
    /// At DPR 6.0, pixels are tiny → quality can decrease.
    /// Baseline is 3.0 (no adjustment). Only affects profile-based quality.
    pub fn with_dpr(mut self, dpr: f32) -> Self {
        self.dpr = Some(dpr);
        self
    }

    /// Set a per-request codec policy for filtering and preferences.
    ///
    /// The policy controls which codec implementations are available
    /// and which output formats are candidates for auto-selection.
    pub fn with_policy(mut self, policy: CodecPolicy) -> Self {
        self.policy = Some(policy);
        self
    }

    /// Set encode color-emission and strictness policy.
    ///
    /// Metadata retention is controlled by [`Self::with_metadata_policy`].
    /// See [`EncodePolicy`] for details.
    ///
    /// # Example
    ///
    /// ```
    /// use zencodecs::{EncodeRequest, ImageFormat};
    /// use zencodec::{ColorEmitPolicy, encode::EncodePolicy};
    ///
    /// let request = EncodeRequest::new(ImageFormat::Jpeg)
    ///     .with_encode_policy(EncodePolicy::none().with_color(ColorEmitPolicy::Compatibility));
    /// ```
    pub fn with_encode_policy(mut self, policy: EncodePolicy) -> Self {
        self.encode_policy = Some(policy);
        self
    }

    /// Set the **color-emission** policy (ICC profile vs CICP code points) for the
    /// output — e.g. [`ColorEmitPolicy::Compact`] (prefer CICP, drop a redundant
    /// ICC) or [`ColorEmitPolicy::Compatibility`] (always embed an ICC).
    ///
    /// Convenience over [`with_encode_policy`](Self::with_encode_policy): it merges
    /// into the encode policy's `color` field, preserving its strictness.
    /// Codecs read it during encode via
    /// [`EncodePolicy::resolve_color`](zencodec::encode::EncodePolicy::resolve_color)
    /// and reconcile it against their carriers with `zencodec::resolve_color_emit`.
    pub fn with_color_emit_policy(mut self, policy: ColorEmitPolicy) -> Self {
        let ep = self.encode_policy.unwrap_or_else(EncodePolicy::none);
        self.encode_policy = Some(ep.with_color(policy));
        self
    }

    /// Emit an explicit color signal (cICP) that the pixel descriptor's
    /// color-space enum can't represent — e.g. a source color resolved from an
    /// ICC profile (unspecified-nclx + ICC ⇒ Display P3), which
    /// lives in `ImageInfo::source_color`, not the descriptor. Without this the
    /// encoder falls back to the descriptor's color space and a wide-gamut image
    /// re-encoded to PNG is silently mislabeled sRGB.
    ///
    /// Currently honored by the PNG encoder (writes the `cICP` chunk).
    pub fn with_cicp(mut self, cicp: Option<zencodec::Cicp>) -> Self {
        self.cicp = cicp;
        self
    }

    /// Set image facts for better format auto-selection.
    ///
    /// When using `auto()`, providing facts about the source image
    /// improves format selection (e.g., preferring AVIF for small images,
    /// JPEG for large opaque images).
    pub fn with_image_facts(mut self, facts: ImageFacts) -> Self {
        self.image_facts = Some(facts);
        self
    }

    /// Set the quality for the UltraHDR gain map JPEG (0-100).
    ///
    /// Only used by `encode_ultrahdr_rgb_f32` / `encode_ultrahdr_rgba_f32`.
    /// Defaults to 75.0 if not set.
    #[cfg(feature = "jpeg-ultrahdr")]
    pub fn with_gainmap_quality(mut self, quality: f32) -> Self {
        self.gainmap_quality = Some(quality);
        self
    }

    /// Attach a gain map to the encoded output.
    ///
    /// The gain map will be embedded in a format-appropriate way:
    /// - **JPEG**: Embedded as UltraHDR (MPF secondary image + XMP metadata)
    /// - **JXL**: Embedded as jhgm box (requires `jxl-encode` + `jxl-decode` features)
    /// - **AVIF**: Embedded as tmap item (requires `avif-encode`)
    ///
    /// Currently only [`GainMapSource::Precomputed`] is supported.
    ///
    /// # Example
    ///
    /// ```no_run
    /// use zencodecs::{EncodeRequest, ImageFormat, GainMapSource};
    /// use zencodecs::GainMap;
    /// use zencodecs::GainMapMetadata;
    ///
    /// # fn example(gain_map: &GainMap, metadata: &zencodecs::GainMapMetadata) {
    /// let request = EncodeRequest::new(ImageFormat::Jpeg)
    ///     .with_quality(85.0)
    ///     .with_gain_map(GainMapSource::Precomputed {
    ///         gain_map: &gain_map,
    ///         metadata: &metadata,
    ///     });
    /// # }
    /// ```
    #[cfg(feature = "jpeg-ultrahdr")]
    pub fn with_gain_map(mut self, source: crate::gainmap::GainMapSource<'a>) -> Self {
        let crate::gainmap::GainMapSource::Precomputed { gain_map, metadata } = source;
        self.gain_map_source = Some(PrecomputedGainMapRef {
            data: &gain_map.data,
            width: gain_map.width,
            height: gain_map.height,
            channels: gain_map.channels,
            metadata,
        });
        self
    }

    /// Attach a precomputed gain map from raw 8-bit grayscale (1ch) or RGB (3ch)
    /// pixels and ISO 21496-1 metadata.
    ///
    /// Unlike [`with_gain_map`](Self::with_gain_map), this does not require
    /// `jpeg-ultrahdr` and works in AVIF-only (`avif-encode`) and JXL-only
    /// (`jxl-encode`) builds as well as JPEG UltraHDR builds.
    #[cfg(any(
        feature = "jpeg-ultrahdr",
        feature = "avif-encode",
        all(feature = "jxl-encode", feature = "jxl-decode")
    ))]
    pub fn with_precomputed_gain_map(
        mut self,
        data: &'a [u8],
        width: u32,
        height: u32,
        channels: u8,
        metadata: &'a zencodec::gainmap::GainMapMetadata,
    ) -> Self {
        self.gain_map_source = Some(PrecomputedGainMapRef {
            data,
            width,
            height,
            channels,
            metadata,
        });
        self
    }

    // ═══════════════════════════════════════════════════════════════════
    // UltraHDR encode (JPEG-specific, bypasses dispatch)
    // ═══════════════════════════════════════════════════════════════════

    /// Encode linear f32 RGB pixels to UltraHDR JPEG.
    ///
    /// Takes HDR content in linear f32 RGB and produces a backward-compatible
    /// UltraHDR JPEG with embedded gain map. The `quality` setting controls
    /// the SDR base JPEG quality.
    #[cfg(feature = "jpeg-ultrahdr")]
    pub fn encode_ultrahdr_rgb_f32(self, img: ImgRef<Rgb<f32>>) -> Result<EncodeOutput> {
        if self.orientation_mode.is_some() {
            return Err(at!(CodecError::from_codec(
                ImageFormat::Jpeg,
                zencodec::UnsupportedOperation::EncodeOrientation
            )));
        }

        let registry = self.registry.unwrap_or_else(AllowedFormats::all);

        if !registry.can_encode(ImageFormat::Jpeg) {
            return Err(at!(CodecError::DisabledFormat(ImageFormat::Jpeg)));
        }

        crate::codecs::jpeg::encode_ultrahdr_rgb_f32(
            img,
            self.quality,
            self.gainmap_quality,
            self.metadata.as_ref(),
            self.codec_config,
            self.limits.as_ref(),
            self.pulse,
        )
    }

    /// Encode linear f32 RGBA pixels to UltraHDR JPEG.
    ///
    /// Takes HDR content in linear f32 RGBA and produces a backward-compatible
    /// UltraHDR JPEG with embedded gain map. Alpha is discarded.
    /// The `quality` setting controls the SDR base JPEG quality.
    #[cfg(feature = "jpeg-ultrahdr")]
    pub fn encode_ultrahdr_rgba_f32(self, img: ImgRef<Rgba<f32>>) -> Result<EncodeOutput> {
        if self.orientation_mode.is_some() {
            return Err(at!(CodecError::from_codec(
                ImageFormat::Jpeg,
                zencodec::UnsupportedOperation::EncodeOrientation
            )));
        }

        let registry = self.registry.unwrap_or_else(AllowedFormats::all);

        if !registry.can_encode(ImageFormat::Jpeg) {
            return Err(at!(CodecError::DisabledFormat(ImageFormat::Jpeg)));
        }

        crate::codecs::jpeg::encode_ultrahdr_rgba_f32(
            img,
            self.quality,
            self.gainmap_quality,
            self.metadata.as_ref(),
            self.codec_config,
            self.limits.as_ref(),
            self.pulse,
        )
    }

    // ═══════════════════════════════════════════════════════════════════
    // Animation encode
    // ═══════════════════════════════════════════════════════════════════

    /// Create a full-frame animation encoder.
    ///
    /// Push frames sequentially, then call `finish()` to get the encoded output.
    /// Supported formats: GIF, WebP, PNG (APNG).
    ///
    /// # Example
    ///
    /// ```no_run
    /// use zencodecs::{EncodeRequest, ImageFormat};
    ///
    /// let mut encoder = EncodeRequest::new(ImageFormat::Gif)
    ///     .with_quality(80.0)
    ///     .animation_frame_encoder(320, 240)?;
    /// // encoder.push_frame(pixels, delay_ms, None)?;
    /// // let output = encoder.finish(None)?;
    /// # Ok::<(), whereat::At<zencodecs::CodecError>>(())
    /// ```
    pub fn animation_frame_encoder(
        self,
        width: u32,
        height: u32,
    ) -> Result<alloc::boxed::Box<dyn zencodec::encode::DynAnimationFrameEncoder>> {
        let registry = self.registry.unwrap_or_else(AllowedFormats::all);

        let format = match self.format {
            Some(f) => f,
            None => {
                return Err(at!(CodecError::InvalidInput(
                    "animation encode requires an explicit format (use new(), not auto())".into(),
                )));
            }
        };

        if !registry.can_encode(format) {
            return Err(at!(CodecError::DisabledFormat(format)));
        }

        let resolved_quality = self.resolve_quality_for(format);
        let effort = self.effort_for(format);
        let speed_limits = self.speed_limits();

        // Frames are written upright, like a still (`crate::orient_fit`),
        // unless `EncodeOrientation::PreserveStored` was requested.
        let (orientation, metadata) =
            crate::orient_fit::plan(self.metadata.as_ref(), self.orientation_mode);
        let (canvas_width, canvas_height) = orientation.output_dimensions(width, height);
        let inner = crate::dyn_dispatch::dyn_animation_frame_encoder(
            format,
            crate::dyn_dispatch::AnimEncodeParams {
                quality: resolved_quality,
                effort,
                lossless: self.lossless,
                cicp: self.cicp,
                prefer_streaming: self.prefer_streaming,
                metadata,
                metadata_policy: self.metadata_policy,
                codec_config: self.codec_config,
                limits: speed_limits.as_ref().or(self.limits.as_ref()),
                pulse: self.pulse,
                encode_policy: self.encode_policy,
                orientation_mode: self.orientation_mode,
                canvas_width,
                canvas_height,
                loop_count: self.loop_count,
            },
        )?;
        if orientation == zencodec::Orientation::Identity {
            return Ok(inner);
        }
        Ok(alloc::boxed::Box::new(
            crate::orient_fit::OrientedAnimationEncoder { inner, orientation },
        ))
    }

    // ═══════════════════════════════════════════════════════════════════
    // Build streaming encoder for pipeline use
    // ═══════════════════════════════════════════════════════════════════

    /// Build a streaming encoder without encoding anything.
    ///
    /// Returns a [`StreamingEncoder`] containing:
    /// - A `DynEncoder` that accepts rows via `push_rows()` / `finish()`
    /// - The encoder's `supported` pixel formats (for `adapt_for_encode`)
    /// - The resolved output `format`
    ///
    /// The caller is responsible for pixel format conversion per-strip via
    /// [`adapt_for_encode`]. This avoids materializing the full image for
    /// format conversion — only a strip-sized buffer is needed.
    ///
    /// Codecs that require the full image (WebP, AVIF) buffer internally
    /// inside their `push_rows()` implementation. That's the codec's
    /// decision — the pipeline never buffers.
    ///
    /// [`adapt_for_encode`]: zenpixels_convert::OutputPlan::adapt_for_encode
    ///
    /// # Example
    ///
    /// ```rust,ignore
    /// use zencodecs::{EncodeRequest, ImageFormat};
    /// use zenpixels::{ColorOrigin, PeakSource};
    /// use zenpixels_convert::{ConvertPolicy, OutputPlan, OutputSignaling};
    ///
    /// let se = EncodeRequest::new(ImageFormat::Jpeg)
    ///     .with_quality(85.0)
    ///     .build_streaming_encoder(1920, 1080)?;
    ///
    /// // Per strip:
    /// let (_, ready) = OutputPlan::adapt_for_encode(
    ///     strip_view,
    ///     &ColorOrigin::assumed(),
    ///     se.supported,
    ///     &ConvertPolicy::permissive(),
    ///     PeakSource::Declared,
    ///     OutputSignaling::Strip,
    /// )?;
    /// se.encoder.push_rows(ready.pixels().as_view())?;
    ///
    /// // Finalize:
    /// let output = se.encoder.finish()?;
    /// ```
    pub fn build_streaming_encoder(
        self,
        width: u32,
        height: u32,
    ) -> Result<crate::dispatch::StreamingEncoder> {
        let custom = self.custom_encoder;
        self.with_resolved_rows(width, height, |format, params| {
            if let Some(cfg) = custom {
                if cfg.format() != format {
                    return Err(at!(CodecError::InvalidInput(alloc::format!(
                        "custom encoder format {:?} does not match requested format {format:?}",
                        cfg.format()
                    ))));
                }
                crate::dispatch::build_dyn_streaming_encoder(cfg, params)
            } else {
                crate::dispatch::build_streaming_encoder(format, params)
            }
        })
    }

    /// Resolve the configured job for planned row encoding, without
    /// constructing an encoder.
    ///
    /// Format selection, quality, effort, metadata and limits resolve exactly as
    /// for [`build_streaming_encoder`](Self::build_streaming_encoder). Retain the
    /// returned job across planning and output policy (for example
    /// `zencodec_io::row_encode::encode_job`), so the plan that is admitted is the
    /// one that starts. A required encode policy is applied with the checked
    /// setter and refuses when unsupported. Planned row encoding is qualified for
    /// JPEG and PNG; other formats refuse instead of falling back.
    pub fn build_job(self, width: u32, height: u32) -> Result<crate::dispatch::ConfiguredJob> {
        self.with_resolved_rows(width, height, crate::dispatch::build_job)
    }

    /// Shared resolution for streaming encoders and configured jobs; `build`
    /// runs while the resolved parameters' borrows are alive.
    fn with_resolved_rows<T>(
        self,
        width: u32,
        height: u32,
        build: impl FnOnce(ImageFormat, crate::dispatch::EncodeParams<'_>) -> Result<T>,
    ) -> Result<T> {
        let registry = self.registry.unwrap_or_else(AllowedFormats::all);
        let default_policy = CodecPolicy::new();
        let policy = self.policy.as_ref().unwrap_or(&default_policy);

        let format = match self.format {
            Some(f) => f,
            None => {
                let facts = self.image_facts.clone().unwrap_or(ImageFacts {
                    has_alpha: self.alpha_hint.unwrap_or(false),
                    pixel_count: width as u64 * height as u64,
                    ..Default::default()
                });
                let intent = self.quality_intent();
                crate::select::select_format(&facts, &intent, &registry, policy)?.format
            }
        };

        if !registry.can_encode(format) {
            return Err(at!(CodecError::DisabledFormat(format)));
        }
        if self.lossless && !format.supports_lossless() {
            return Err(at!(CodecError::UnsupportedOperation {
                format,
                detail: "lossless encoding not supported",
            }));
        }

        let resolved_quality = self.resolve_quality_for(format);
        let effort = self.effort_for(format);
        let speed_limits = self.speed_limits();

        let params = crate::dispatch::EncodeParams {
            quality: resolved_quality,
            effort,
            lossless: self.lossless,
            prefer_streaming: self.prefer_streaming,
            // Orientation is baked into the pixels downstream
            // (`crate::orient_fit`), not folded into EXIF.
            metadata: self.metadata,
            metadata_policy: self.metadata_policy,
            codec_config: self.codec_config,
            limits: speed_limits.as_ref().or(self.limits.as_ref()),
            pulse: self.pulse,
            encode_policy: self.encode_policy,
            orientation_mode: self.orientation_mode,
            #[cfg(feature = "tonemap")]
            tone_map_policy: self.tone_map_policy,
            #[cfg(feature = "tonemap")]
            tone_map_peak: self.tone_map_peak,
            cicp: self.cicp,
        };

        build(format, params)
    }

    // ═══════════════════════════════════════════════════════════════════
    // One-shot encode
    // ═══════════════════════════════════════════════════════════════════

    /// Encode pixels (one-shot, full materialization).
    ///
    /// `pixels` is a type-erased pixel view with format, dimensions,
    /// and stride. Construct via [`PixelView::new()`](zenpixels::PixelView::new).
    ///
    /// For auto-format selection (`EncodeRequest::auto()`), alpha presence is
    /// derived from `pixels.format().color.alpha()` (straight or premultiplied
    /// alpha excludes JPEG). Override with [`with_alpha_hint`](Self::with_alpha_hint)
    /// or [`with_image_facts`](Self::with_image_facts) when encoding an RGBA
    /// buffer whose pixels are actually opaque.
    ///
    /// For streaming encode, use [`build_streaming_encoder`](Self::build_streaming_encoder).
    pub fn encode(self, pixels: PixelView<'_>) -> Result<EncodeOutput> {
        let has_alpha = self.alpha_hint.unwrap_or_else(|| {
            matches!(
                pixels.format().color().alpha(),
                zenpixels::AlphaMode::Straight | zenpixels::AlphaMode::Premultiplied
            )
        });
        self.encode_dispatch(pixels, has_alpha)
    }

    /// Encode the packed raster selected through a checked collection.
    pub(crate) fn encode_collection_image(
        mut self,
        image: &zencodec::image::ImageOutput,
        source_format: ImageFormat,
    ) -> Result<EncodeOutput> {
        if self.metadata.is_none() {
            let interpretation = image.interpretation();
            let mut metadata = interpretation
                .source_details
                .get::<Metadata>()
                .cloned()
                .unwrap_or_default();
            metadata.orientation = interpretation.orientation.unwrap_or_default();
            self.metadata = Some(metadata);
        }
        self.cicp = self
            .cicp
            .or_else(|| self.metadata.as_ref().and_then(|meta| meta.cicp));
        image
            .with_pixels(|view| self.encode(view))
            .map_err(|error| at!(CodecError::from_codec(source_format, error)))?
    }

    // ═══════════════════════════════════════════════════════════════════
    // Typed convenience: full-frame encode from imgref::ImgRef
    //
    // Each method picks the right `PixelFormat` from the typed pixel
    // and calls [`encode`](Self::encode).
    //
    // These are convenience wrappers — the canonical entry point
    // is [`encode`](Self::encode) with a hand-built `PixelView`.
    // ═══════════════════════════════════════════════════════════════════

    /// Encode a full RGB8 (sRGB) frame from an `imgref::ImgRef<rgb::Rgb<u8>>`.
    pub fn encode_full_frame_rgb8(
        self,
        img: imgref::ImgRef<'_, rgb::Rgb<u8>>,
    ) -> Result<EncodeOutput> {
        let pixels = PixelView::from_imgref(img, ColorSpace::SRGB)
            .map_err(|e| at!(CodecError::InvalidInput(alloc::format!("{e}"))))?;
        self.encode(pixels)
    }

    /// Encode a full RGBA8 (sRGB, straight alpha) frame.
    pub fn encode_full_frame_rgba8(
        self,
        img: imgref::ImgRef<'_, rgb::Rgba<u8>>,
    ) -> Result<EncodeOutput> {
        let pixels = PixelView::from_imgref(img, ColorSpace::SRGB_ALPHA)
            .map_err(|e| at!(CodecError::InvalidInput(alloc::format!("{e}"))))?;
        self.encode(pixels)
    }

    /// Encode a full BGRA8 (sRGB) frame.
    pub fn encode_full_frame_bgra8(
        self,
        img: imgref::ImgRef<'_, rgb::Bgra<u8>>,
    ) -> Result<EncodeOutput> {
        let pixels = PixelView::from_imgref(img, ColorSpace::SRGB_ALPHA)
            .map_err(|e| at!(CodecError::InvalidInput(alloc::format!("{e}"))))?;
        self.encode(pixels)
    }

    /// Encode a full BGRX8 frame — alpha byte present but treated as padding.
    pub fn encode_full_frame_bgrx8(
        self,
        img: imgref::ImgRef<'_, rgb::Bgra<u8>>,
    ) -> Result<EncodeOutput> {
        let width = u32::try_from(img.width())
            .map_err(|_| at!(CodecError::InvalidInput("image width overflows u32".into())))?;
        let height = u32::try_from(img.height()).map_err(|_| {
            at!(CodecError::InvalidInput(
                "image height overflows u32".into()
            ))
        })?;
        let stride = img.stride().checked_mul(4).ok_or_else(|| {
            at!(CodecError::InvalidInput(
                "image stride overflows usize".into()
            ))
        })?;
        let pixels = PixelView::new(
            bytemuck::cast_slice(img.buf()),
            width,
            height,
            stride,
            &zenpixels::formats::BGRX8_SRGB,
        )
        .map_err(|e| at!(CodecError::InvalidInput(alloc::format!("{e}"))))?;
        self.encode(pixels)
    }

    /// Encode a full grayscale 8-bit (sRGB) frame.
    pub fn encode_full_frame_gray8(
        self,
        img: imgref::ImgRef<'_, rgb::Gray<u8>>,
    ) -> Result<EncodeOutput> {
        let pixels = PixelView::from_imgref(img, ColorSpace::GRAY_SRGB)
            .map_err(|e| at!(CodecError::InvalidInput(alloc::format!("{e}"))))?;
        self.encode(pixels)
    }

    /// Encode a full RGB f32 (linear light) frame.
    pub fn encode_full_frame_rgb_f32(
        self,
        img: imgref::ImgRef<'_, rgb::Rgb<f32>>,
    ) -> Result<EncodeOutput> {
        let pixels = PixelView::from_imgref(img, ColorSpace::LINEAR_SRGB)
            .map_err(|e| at!(CodecError::InvalidInput(alloc::format!("{e}"))))?;
        self.encode(pixels)
    }

    /// Encode a full RGBA f32 (linear light, straight alpha) frame.
    pub fn encode_full_frame_rgba_f32(
        self,
        img: imgref::ImgRef<'_, rgb::Rgba<f32>>,
    ) -> Result<EncodeOutput> {
        let pixels = PixelView::from_imgref(img, ColorSpace::LINEAR_SRGB_ALPHA)
            .map_err(|e| at!(CodecError::InvalidInput(alloc::format!("{e}"))))?;
        self.encode(pixels)
    }

    /// Encode a full grayscale f32 (linear light) frame.
    pub fn encode_full_frame_gray_f32(
        self,
        img: imgref::ImgRef<'_, rgb::Gray<f32>>,
    ) -> Result<EncodeOutput> {
        let pixels = PixelView::from_imgref(img, ColorSpace::GRAY_LINEAR)
            .map_err(|e| at!(CodecError::InvalidInput(alloc::format!("{e}"))))?;
        self.encode(pixels)
    }

    // ═══════════════════════════════════════════════════════════════════
    // Core dispatch
    // ═══════════════════════════════════════════════════════════════════

    /// Resolve the effective quality value.
    ///
    /// Resolve quality for a target format.
    ///
    /// PNG is natively lossless: when neither `quality` nor `quality_profile`
    /// was specified, return `None` so `png-zenquant` stays in lossless mode
    /// rather than implicitly switching to lossy palette quantization.
    fn resolve_quality_for(&self, format: ImageFormat) -> Option<f32> {
        if format == ImageFormat::Png && self.quality.is_none() && self.quality_profile.is_none() {
            None
        } else {
            Some(self.resolve_quality())
        }
    }

    /// Priority: quality_profile (with optional DPR) > raw quality > default (Good profile).
    fn resolve_quality(&self) -> f32 {
        if let Some(profile) = self.quality_profile {
            let intent = match self.dpr {
                Some(dpr) => profile.to_intent_with_dpr(dpr),
                None => profile.to_intent(),
            };
            intent.quality
        } else if let Some(q) = self.quality {
            q
        } else {
            QualityProfile::default().generic_quality()
        }
    }

    /// Build a [`QualityIntent`] from the request's quality settings.
    pub fn quality_intent(&self) -> QualityIntent {
        let mut intent = if let Some(profile) = self.quality_profile {
            match self.dpr {
                Some(dpr) => profile.to_intent_with_dpr(dpr),
                None => profile.to_intent(),
            }
        } else if let Some(q) = self.quality {
            QualityIntent::from_quality(q)
        } else {
            QualityIntent::default()
        };
        if let Some(e) = self.effort {
            intent = intent.with_effort(e);
        } else if let (Some(speed), Some(format)) = (self.speed, self.format) {
            intent = intent.with_effort(speed.generic_effort(format));
        }
        if self.lossless {
            intent = intent.with_lossless(true);
        }
        intent
    }

    // ═══════════════════════════════════════════════════════════════════
    // Core dispatch
    // ═══════════════════════════════════════════════════════════════════

    /// Estimate the resources this encode will consume for a frame of the given
    /// dimensions and pixel descriptor, without encoding.
    ///
    /// Mirrors [`DecodeRequest::estimate`](crate::DecodeRequest::estimate) on the
    /// encode side: callers use it for admission control or effort planning before
    /// committing pixels. The peak includes the input frame the encoder holds.
    /// Use `peak_memory_bytes_max()` when available for the conservative bound.
    pub fn estimate(
        &self,
        width: u32,
        height: u32,
        pixel_format: PixelFormat,
    ) -> Result<ResourceEstimate> {
        let has_alpha = self.alpha_hint.unwrap_or_else(|| {
            matches!(
                pixel_format.color().alpha(),
                zenpixels::AlphaMode::Straight | zenpixels::AlphaMode::Premultiplied
            )
        });
        let format = self.resolve_encode_format(width, height, has_alpha)?;
        let image = ImageCharacteristics::new(width, height, pixel_format);
        if let Some(cfg) = self.custom_encoder {
            if cfg.format() != format {
                return Err(at!(CodecError::InvalidInput(alloc::format!(
                    "custom encoder format {:?} does not match requested format {format:?}",
                    cfg.format()
                ))));
            }
            return Ok(cfg.estimate_encode_resources(&image, &ComputeEnvironment::conservative()));
        }
        estimate_encode(
            format,
            &self.quality_intent(),
            self.codec_config,
            &image,
            &ComputeEnvironment::conservative(),
        )
    }

    /// Resolve the output format for the given frame facts: honor an explicit
    /// format, else run auto-selection, then validate it is enabled and (when
    /// lossless was requested) supports lossless.
    fn resolve_encode_format(
        &self,
        width: u32,
        height: u32,
        has_alpha: bool,
    ) -> Result<ImageFormat> {
        let registry = self.registry.unwrap_or_else(AllowedFormats::all);
        let default_policy = CodecPolicy::new();
        let policy = self.policy.as_ref().unwrap_or(&default_policy);

        let format = match self.format {
            Some(f) => f,
            None => {
                // Use the format selection engine.
                let facts = self.image_facts.clone().unwrap_or(ImageFacts {
                    has_alpha,
                    pixel_count: width as u64 * height as u64,
                    ..Default::default()
                });
                let intent = self.quality_intent();
                crate::select::select_format(&facts, &intent, &registry, policy)?.format
            }
        };

        if !registry.can_encode(format) {
            return Err(at!(CodecError::DisabledFormat(format)));
        }
        if self.lossless && !format.supports_lossless() {
            return Err(at!(CodecError::UnsupportedOperation {
                format,
                detail: "lossless encoding not supported",
            }));
        }
        Ok(format)
    }

    /// Internal: resolve format → validate → build encoder →
    /// negotiate pixel format via zenpixels → encode.
    fn encode_dispatch(self, pixels: PixelView<'_>, has_alpha: bool) -> Result<EncodeOutput> {
        let pixel_format = pixels.format().clone();
        let width = pixels.width();
        let height = pixels.height();
        let format = self.resolve_encode_format(width, height, has_alpha)?;
        #[cfg(any(
            feature = "jpeg-ultrahdr",
            feature = "avif-encode",
            all(feature = "jxl-encode", feature = "jxl-decode")
        ))]
        if self.orientation_mode.is_some() && self.gain_map_source.is_some() {
            return Err(at!(CodecError::from_codec(
                format,
                zencodec::UnsupportedOperation::EncodeOrientation
            )));
        }

        // Pre-flight memory admission: when Limits::max_memory_bytes is set, reject
        // before building the encoder if the calibrated encode estimate exceeds it.
        // Gated on the est (the admission-safe upper bound), matching the decode path;
        // the est already includes the input frame, so we do not add it on top.
        if let Some(ref limits) = self.limits
            && limits.max_memory_bytes.is_some()
        {
            let image = ImageCharacteristics::new(width, height, pixel_format);
            let est = if let Some(cfg) = self.custom_encoder {
                if cfg.format() != format {
                    return Err(at!(CodecError::InvalidInput(alloc::format!(
                        "custom encoder format {:?} does not match requested format {format:?}",
                        cfg.format()
                    ))));
                }
                cfg.estimate_encode_resources(&image, &ComputeEnvironment::conservative())
            } else {
                estimate_encode(
                    format,
                    &self.quality_intent(),
                    self.codec_config,
                    &image,
                    &ComputeEnvironment::conservative(),
                )?
            };
            check_estimate_against_limits(&est, &image, limits)?;
        }

        let resolved_quality = self.resolve_quality_for(format);
        let effort = self.effort_for(format);
        let speed_limits = self.speed_limits();
        let limits = speed_limits.as_ref().or(self.limits.as_ref());

        #[cfg(any(
            feature = "jpeg-ultrahdr",
            feature = "avif-encode",
            all(feature = "jxl-encode", feature = "jxl-decode")
        ))]
        let gain_map_source_metadata = if self.gain_map_source.is_some() {
            let mut source = self.metadata.clone().unwrap_or_else(Metadata::none);
            if let Some(cicp) = self.cicp {
                source.cicp = Some(cicp);
            }
            crate::dispatch::fold_orientation_into_exif(source, format)
        } else {
            Metadata::none()
        };

        let params = EncodeParams {
            quality: resolved_quality,
            effort,
            lossless: self.lossless,
            prefer_streaming: self.prefer_streaming,
            // Orientation is baked into the pixels downstream
            // (`crate::orient_fit`), not folded into EXIF.
            metadata: self.metadata,
            metadata_policy: self.metadata_policy,
            codec_config: self.codec_config,
            limits,
            pulse: self.pulse.clone(),
            encode_policy: self.encode_policy,
            orientation_mode: self.orientation_mode,
            #[cfg(feature = "tonemap")]
            tone_map_policy: self.tone_map_policy,
            #[cfg(feature = "tonemap")]
            tone_map_peak: self.tone_map_peak,
            cicp: self.cicp,
        };

        let built = if let Some(cfg) = self.custom_encoder {
            if cfg.format() != format {
                return Err(at!(CodecError::InvalidInput(alloc::format!(
                    "custom encoder format {:?} does not match requested format {format:?}",
                    cfg.format()
                ))));
            }
            crate::dispatch::build_dyn_encoder(cfg, params)
        } else {
            crate::dispatch::build_encoder(format, params)?
        };

        // Preserve the validated row view, including inputs whose final
        // row omits trailing padding. Dispatch negotiates formats per row.

        // Check if we should embed a precomputed gain map
        #[cfg(any(
            feature = "jpeg-ultrahdr",
            feature = "avif-encode",
            all(feature = "jxl-encode", feature = "jxl-decode")
        ))]
        if let Some(gm) = &self.gain_map_source {
            // Apply the caller's retention policy on the specialized path.
            // The guard rejects removal that would alter rendering.
            let retained = zenmeta::display::filter_for_gain_map(
                &gain_map_source_metadata,
                gm.metadata,
                &self.metadata_policy,
            )
            .map_err(|e| {
                at!(CodecError::InvalidInput(alloc::format!(
                    "gain-map metadata retention: {e}"
                )))
            })?;
            // Use zenpixels to negotiate the cheapest pixel format conversion.
            let (_, ready) = zenpixels_convert::OutputPlan::adapt_for_encode(
                pixels,
                &zenpixels::ColorOrigin::assumed(),
                built.supported,
                &zenpixels_convert::ConvertPolicy::permissive()
                    .with_accelerators(crate::DEFAULT_ACCELERATORS),
                zenpixels::PeakSource::Declared,
                zenpixels_convert::OutputSignaling::Strip,
            )
            .map_err(|e| {
                at!(CodecError::InvalidInput(alloc::format!(
                    "pixel format negotiation: {e}"
                )))
            })?;
            let pixel_view = ready.pixels().as_view();
            let contiguous = pixel_view.to_contiguous_bytes().map_err(|e| {
                at!(CodecError::InvalidInput(alloc::format!(
                    "contiguous pixel bytes: {e}"
                )))
            })?;

            #[cfg(feature = "jpeg-ultrahdr")]
            if format == ImageFormat::Jpeg {
                let channels =
                    if pixel_view.format().layout().order() == zenpixels::ChannelOrder::Rgba {
                        4u8
                    } else {
                        3u8
                    };
                return crate::codecs::jpeg::encode_with_precomputed_gainmap(
                    &contiguous,
                    pixel_view.width(),
                    pixel_view.height(),
                    channels,
                    resolved_quality,
                    effort,
                    self.codec_config,
                    gm.data,
                    gm.width,
                    gm.height,
                    gm.channels,
                    gm.metadata,
                    &retained,
                    limits,
                    self.pulse,
                );
            }
            #[cfg(all(feature = "jxl-encode", feature = "jxl-decode"))]
            if format == ImageFormat::Jxl {
                return crate::codecs::jxl_enc::encode_with_precomputed_gainmap(
                    &contiguous,
                    pixel_view.width(),
                    pixel_view.height(),
                    pixel_view.format().clone(),
                    resolved_quality,
                    effort,
                    self.codec_config,
                    gm.data,
                    gm.width,
                    gm.height,
                    gm.channels,
                    gm.metadata,
                    &retained,
                    limits,
                    &self.pulse,
                );
            }
            #[cfg(feature = "avif-encode")]
            if format == ImageFormat::Avif {
                return crate::codecs::avif_enc::encode_with_precomputed_gainmap(
                    &contiguous,
                    pixel_view.width(),
                    pixel_view.height(),
                    pixel_view.format().clone(),
                    resolved_quality,
                    effort,
                    self.codec_config,
                    gm.data,
                    gm.width,
                    gm.height,
                    gm.channels,
                    gm.metadata,
                    &retained,
                    limits,
                    &self.pulse,
                );
            }
            return Err(at!(CodecError::UnsupportedOperation {
                format,
                detail: "gain map embedding not supported for this format",
            }));
        }

        (built.encoder)(pixels)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "webp")]
    use alloc::vec;
    #[cfg(all(feature = "jpeg", feature = "webp", feature = "png"))]
    use rgb::Rgb;
    #[cfg(feature = "webp")]
    use rgb::Rgba;

    #[test]
    fn builder_pattern() {
        let request = EncodeRequest::new(ImageFormat::Jpeg)
            .with_quality(85.0)
            .with_lossless(false);

        assert_eq!(request.format, Some(ImageFormat::Jpeg));
        assert_eq!(request.quality, Some(85.0));
        assert!(!request.lossless);
    }

    #[cfg(all(feature = "jpeg", feature = "webp", feature = "png"))]
    #[test]
    fn lossless_with_jpeg_error() {
        let img = imgref::ImgVec::new(
            vec![
                Rgb {
                    r: 255u8,
                    g: 255,
                    b: 255
                };
                100 * 100
            ],
            100,
            100,
        );
        let ps = PixelView::from_imgref(img.as_ref(), ColorSpace::SRGB).unwrap();
        let result = EncodeRequest::new(ImageFormat::Jpeg)
            .with_lossless(true)
            .encode(ps);

        assert!(matches!(
            result.as_ref().map_err(|e| e.error()),
            Err(CodecError::UnsupportedOperation { .. })
        ));
    }

    #[test]
    fn codec_config_builder() {
        let config = CodecConfig::default();
        let _request = EncodeRequest::new(ImageFormat::Jpeg).with_codec_config(&config);
    }

    #[test]
    fn metadata_builder() {
        let meta = Metadata::none()
            .with_icc(b"fake_icc".as_slice())
            .with_exif(b"fake_exif".as_slice())
            .with_xmp(b"fake_xmp".as_slice());
        let _request = EncodeRequest::new(ImageFormat::Jpeg).with_metadata(meta);
    }

    #[cfg(all(feature = "jpeg", feature = "webp", feature = "png"))]
    #[test]
    fn encode_srgba8_imgref_opaque() {
        let img = imgref::ImgVec::new(
            vec![
                Rgba {
                    r: 128u8,
                    g: 64,
                    b: 32,
                    a: 255
                };
                10 * 10
            ],
            10,
            10,
        );
        let ps = PixelView::from_imgref(img.as_ref(), ColorSpace::SRGB_ALPHA).unwrap();
        let output = EncodeRequest::new(ImageFormat::Jpeg)
            .with_quality(75.0)
            .encode(ps)
            .unwrap();
        assert!(!output.data().is_empty());
    }

    #[test]
    #[cfg(feature = "webp")]
    fn encode_srgba8_imgref_straight() {
        let img = imgref::ImgVec::new(
            vec![
                Rgba {
                    r: 128u8,
                    g: 64,
                    b: 32,
                    a: 200
                };
                10 * 10
            ],
            10,
            10,
        );
        // WebP supports alpha
        let ps = PixelView::from_imgref(img.as_ref(), ColorSpace::SRGB_ALPHA).unwrap();
        let output = EncodeRequest::new(ImageFormat::WebP)
            .with_quality(75.0)
            .encode(ps)
            .unwrap();
        assert!(!output.data().is_empty());
    }

    /// Zero generics — `&dyn AnyEncoder` is fully codec-agnostic.
    #[test]
    #[cfg(all(feature = "jpeg", feature = "webp"))]
    fn any_encoder_dyn_dispatch() {
        use crate::AnyEncoder;

        // This function has NO generic parameters
        fn encode_with(config: &dyn AnyEncoder, img: imgref::ImgRef<Rgba<u8>>) -> EncodeOutput {
            let pixels = PixelView::from_imgref(
                img,
                ColorSpace::SRGB_ALPHA.with_alpha(zenpixels::AlphaMode::Opaque),
            )
            .unwrap();
            config
                .encode_pixels(pixels, None, None, SharedPulse::default())
                .unwrap()
        }

        let img = imgref::ImgVec::new(
            vec![
                Rgba {
                    r: 128u8,
                    g: 64,
                    b: 32,
                    a: 255
                };
                10 * 10
            ],
            10,
            10,
        );

        let jpeg = zenjpeg::JpegEncoderConfig::new().with_calibrated_quality(75.0);
        let webp = zenwebp::zencodec::WebpEncoderConfig::lossy();

        let jpeg_out = encode_with(&jpeg, img.as_ref());
        let webp_out = encode_with(&webp, img.as_ref());

        assert_eq!(jpeg_out.format(), ImageFormat::Jpeg);
        assert_eq!(webp_out.format(), ImageFormat::WebP);
        assert!(!jpeg_out.data().is_empty());
        assert!(!webp_out.data().is_empty());
    }

    #[cfg(all(feature = "jpeg", feature = "webp", feature = "png"))]
    #[test]
    fn quality_profile_encode() {
        let img = imgref::ImgVec::new(
            vec![
                Rgb {
                    r: 128u8,
                    g: 64,
                    b: 32,
                };
                10 * 10
            ],
            10,
            10,
        );
        let ps = PixelView::from_imgref(img.as_ref(), ColorSpace::SRGB).unwrap();
        let output = EncodeRequest::new(ImageFormat::Jpeg)
            .with_quality_profile(QualityProfile::Good)
            .encode(ps)
            .unwrap();
        assert!(!output.data().is_empty());
    }

    #[cfg(all(feature = "jpeg", feature = "webp", feature = "png"))]
    #[test]
    fn quality_profile_with_dpr_encode() {
        let img = imgref::ImgVec::new(
            vec![
                Rgb {
                    r: 128u8,
                    g: 64,
                    b: 32,
                };
                10 * 10
            ],
            10,
            10,
        );
        // DPR 1.0 should increase quality (larger output)
        let high = EncodeRequest::new(ImageFormat::Jpeg)
            .with_quality_profile(QualityProfile::Good)
            .with_dpr(1.0)
            .encode(PixelView::from_imgref(img.as_ref(), ColorSpace::SRGB).unwrap())
            .unwrap();
        // DPR 6.0 should decrease quality (smaller output)
        let low = EncodeRequest::new(ImageFormat::Jpeg)
            .with_quality_profile(QualityProfile::Good)
            .with_dpr(6.0)
            .encode(PixelView::from_imgref(img.as_ref(), ColorSpace::SRGB).unwrap())
            .unwrap();
        // Higher quality should generally produce more bytes
        assert!(
            high.data().len() >= low.data().len(),
            "DPR 1.0 ({} bytes) should be >= DPR 6.0 ({} bytes)",
            high.data().len(),
            low.data().len()
        );
    }

    #[test]
    fn speed_preset_resolves_per_format_effort() {
        // Preset effort lands in the intent (format known) …
        let jpeg = EncodeRequest::new(ImageFormat::Jpeg).with_speed(EncodeSpeed::Offline);
        assert_eq!(jpeg.effort_for(ImageFormat::Jpeg), Some(2));
        assert_eq!(jpeg.quality_intent().effort, Some(2));
        // … differs per format for the same preset …
        let webp = EncodeRequest::new(ImageFormat::WebP).with_speed(EncodeSpeed::Offline);
        assert_eq!(webp.quality_intent().effort, Some(7));
        // … and auto-select requests resolve it once the format is picked.
        let auto = EncodeRequest::auto().with_speed(EncodeSpeed::Realtime);
        assert_eq!(auto.quality_intent().effort, None);
        assert_eq!(auto.effort_for(ImageFormat::Avif), Some(2));
        assert_eq!(auto.effort_for(ImageFormat::Png), Some(3));
    }

    #[test]
    fn explicit_effort_wins_over_speed_preset() {
        let req = EncodeRequest::new(ImageFormat::Png)
            .with_speed(EncodeSpeed::OfflineMax)
            .with_effort(1);
        assert_eq!(req.effort_for(ImageFormat::Png), Some(1));
        assert_eq!(req.quality_intent().effort, Some(1));
    }

    #[test]
    fn fastest_forces_sequential_threading_without_widening_others() {
        use zencodec::ThreadingPolicy;
        let fast = EncodeRequest::new(ImageFormat::Png).with_speed(EncodeSpeed::Fastest);
        assert_eq!(
            fast.speed_limits().map(|l| l.threading),
            Some(ThreadingPolicy::Sequential)
        );
        // Other presets leave the caller's limits untouched.
        assert!(
            EncodeRequest::new(ImageFormat::Png)
                .with_speed(EncodeSpeed::Offline)
                .speed_limits()
                .is_none()
        );
        // An explicit Sequential from the caller is never widened by a preset.
        let seq = Limits::none().with_threading(ThreadingPolicy::Sequential);
        let req = EncodeRequest::new(ImageFormat::Png)
            .with_limits(seq)
            .with_speed(EncodeSpeed::OfflineMax);
        assert!(req.speed_limits().is_none());
        // No preset → nothing to apply.
        assert!(
            EncodeRequest::new(ImageFormat::Png)
                .speed_limits()
                .is_none()
        );
    }

    #[cfg(feature = "png")]
    #[test]
    fn png_speed_presets_reach_the_encoder() {
        // Fastest → PNG effort 0 (stored / no compression search) must be
        // larger than OfflineMax → effort 10 on compressible content. If the
        // preset were dropped both encodes would be byte-identical.
        let w = 64usize;
        let h = 64usize;
        let px: alloc::vec::Vec<u8> = (0..w * h)
            .flat_map(|i| {
                let x = (i % w) as u8;
                let y = (i / w) as u8;
                [
                    x.wrapping_mul(3),
                    y.wrapping_mul(5),
                    (x ^ y).wrapping_mul(2),
                ]
            })
            .collect();
        let ps = PixelView::new(
            &px,
            w as u32,
            h as u32,
            w * 3,
            &zenpixels::formats::RGB8_SRGB,
        )
        .unwrap();
        let fast = EncodeRequest::new(ImageFormat::Png)
            .with_lossless(true)
            .with_speed(EncodeSpeed::Fastest)
            .encode(ps)
            .unwrap();
        let ps = PixelView::new(
            &px,
            w as u32,
            h as u32,
            w * 3,
            &zenpixels::formats::RGB8_SRGB,
        )
        .unwrap();
        let max = EncodeRequest::new(ImageFormat::Png)
            .with_lossless(true)
            .with_speed(EncodeSpeed::OfflineMax)
            .encode(ps)
            .unwrap();
        assert!(
            fast.data().len() > max.data().len(),
            "Fastest PNG ({}) should be larger than OfflineMax PNG ({})",
            fast.data().len(),
            max.data().len()
        );
    }

    #[test]
    fn quality_intent_accessor() {
        let req = EncodeRequest::new(ImageFormat::Jpeg)
            .with_quality_profile(QualityProfile::High)
            .with_effort(7)
            .with_lossless(false);
        let intent = req.quality_intent();
        assert!((intent.quality - 91.0).abs() < 0.5);
        assert_eq!(intent.effort, Some(7));
        assert!(!intent.lossless);
    }

    #[cfg(all(feature = "jpeg", feature = "webp", feature = "png"))]
    #[test]
    fn auto_with_policy() {
        let img = imgref::ImgVec::new(
            vec![
                Rgb {
                    r: 128u8,
                    g: 64,
                    b: 32,
                };
                10 * 10
            ],
            10,
            10,
        );
        let ps = PixelView::from_imgref(img.as_ref(), ColorSpace::SRGB).unwrap();
        let output = EncodeRequest::auto()
            .with_quality(75.0)
            .with_policy(CodecPolicy::web_safe_output())
            .encode(ps)
            .unwrap();
        // web_safe_output only allows JPEG, PNG, GIF — for opaque lossy, JPEG wins
        assert_eq!(output.format(), ImageFormat::Jpeg);
    }

    #[cfg(all(feature = "jpeg", feature = "webp", feature = "png"))]
    #[test]
    fn auto_with_image_facts() {
        let img = imgref::ImgVec::new(
            vec![
                Rgba {
                    r: 128u8,
                    g: 64,
                    b: 32,
                    a: 128,
                };
                10 * 10
            ],
            10,
            10,
        );
        let facts = ImageFacts {
            has_alpha: true,
            pixel_count: 100,
            ..Default::default()
        };
        let ps = PixelView::from_imgref(img.as_ref(), ColorSpace::SRGB_ALPHA).unwrap();
        let output = EncodeRequest::auto()
            .with_quality(75.0)
            .with_image_facts(facts)
            .encode(ps)
            .unwrap();
        // With alpha, should pick a format that supports alpha (not JPEG)
        assert_ne!(output.format(), ImageFormat::Jpeg);
    }

    #[cfg(all(feature = "png", feature = "webp"))]
    #[test]
    fn lossless_wins_over_lower_quality_across_lossless_codecs() {
        let (w, h) = (16u32, 16u32);
        let mut rgba = alloc::vec::Vec::with_capacity((w * h * 4) as usize);
        for y in 0..h {
            for x in 0..w {
                rgba.push(((x * 17 + y * 5) % 256) as u8);
                rgba.push((((x * 11) ^ (y * 29)) % 256) as u8);
                rgba.push(((x * 7 + y * 13) % 256) as u8);
                rgba.push(if (x + y) % 3 == 0 { 200 } else { 255 });
            }
        }
        let fmt = zenpixels::PixelFormat::RGBA8_SRGB;
        let view = PixelView::new(&rgba, w, h, w as usize * 4, &fmt).unwrap();

        let formats = [
            ImageFormat::Png,
            ImageFormat::WebP,
            #[cfg(all(feature = "jxl-encode", feature = "jxl-decode"))]
            ImageFormat::Jxl,
            #[cfg(all(feature = "avif-encode", feature = "avif-decode"))]
            ImageFormat::Avif,
        ];
        for fmt in formats {
            let encoded = EncodeRequest::new(fmt)
                .with_quality(50.0)
                .with_lossless(true)
                .encode(view.clone())
                .unwrap()
                .into_vec();
            let decoded = crate::DecodeRequest::new(&encoded)
                .decode_full_frame()
                .unwrap();
            let out = decoded.pixels().to_contiguous_bytes().unwrap();
            assert_eq!(
                out.as_ref(),
                rgba.as_slice(),
                "{fmt:?}: explicit with_lossless(true) must beat with_quality(50.0)"
            );
        }

        #[cfg(feature = "jpeg")]
        {
            let err = EncodeRequest::new(ImageFormat::Jpeg)
                .with_lossless(true)
                .encode(view)
                .unwrap_err();
            assert!(matches!(
                err.error(),
                CodecError::UnsupportedOperation { .. }
            ));
        }
    }
}
