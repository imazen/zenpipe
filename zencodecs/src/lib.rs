//! # zencodecs
//!
//! Unified image codec abstraction over multiple format-specific encoders and decoders.
//!
//! ## Overview
//!
//! zencodecs is a thin dispatch layer that provides:
//! - **Format detection** from magic bytes or file extensions
//! - **Codec dispatch** to format-specific implementations
//! - **Typed pixel buffers** via `imgref::ImgVec` and `rgb` crate types
//! - **Runtime codec registry** for enabling/disabling formats
//! - **Unified error handling** across all codecs
//!
//! Each codec is feature-gated. Enable only what you need:
//!
//! ```toml
//! [dependencies]
//! zencodecs = { version = "0.1", features = ["jpeg", "webp", "png"] }
//! ```
//!
//! ## Usage Examples
//!
//! ### Detect and Decode
//!
//! ```no_run
//! use zencodecs::{ImageFormat, DecodeRequest};
//!
//! let data: &[u8] = &[]; // your image bytes
//! let decoded = DecodeRequest::new(data).decode_full_frame()?;
//! println!("{}x{} {:?}", decoded.width(), decoded.height(), decoded.pixels());
//! # Ok::<(), whereat::At<zencodecs::CodecError>>(())
//! ```
//!
//! ### Encode to Different Format
//!
//! ```no_run
//! use zencodecs::{EncodeRequest, ImageFormat};
//! use zenpixels::{PixelBuf, PixelFormat};
//!
//! let buf = PixelBuf::from_bytes(vec![0u8; 100 * 100 * 4], 100, 100, PixelFormat::RGBA8_SRGB).unwrap();
//! let webp = EncodeRequest::new(ImageFormat::WebP)
//!     .with_quality(85.0)
//!     .encode(buf.as_view())?;
//! println!("Encoded {} bytes", webp.data().len());
//! # Ok::<(), whereat::At<zencodecs::CodecError>>(())
//! ```
//!
//! ### Probe Image Metadata
//!
//! ```no_run
//! use zencodecs::from_bytes;
//!
//! let data: &[u8] = &[]; // your image bytes
//! let info = from_bytes(data)?;
//! println!("{}x{} {:?}", info.width, info.height, info.format);
//! # Ok::<(), whereat::At<zencodecs::CodecError>>(())
//! ```
//!
//! ### Control Available Codecs
//!
//! ```no_run
//! use zencodecs::{AllowedFormats, ImageFormat, DecodeRequest};
//!
//! let registry = AllowedFormats::none()
//!     .with_decode(ImageFormat::Jpeg, true)
//!     .with_decode(ImageFormat::Png, true);
//!
//! let data: &[u8] = &[]; // your image bytes
//! let decoded = DecodeRequest::new(data)
//!     .with_registry(registry)
//!     .decode_full_frame()?;
//! # Ok::<(), whereat::At<zencodecs::CodecError>>(())
//! ```
//!
//! ## What This Crate Does NOT Do
//!
//! - **No image processing**: no resize, crop, or rotate. Use `zenpipe`/`zenresize`
//!   or similar for that; zencodecs is decode/encode dispatch only.
//!
//! Color management (ICC/CICP, feature `cms`), streaming decode/encode
//! (`push_decode`, `streaming_encoder`), and animation (GIF/WebP frame
//! iteration via the `DynAnimationFrame{Decoder,Encoder}` traits) are all
//! implemented — see the modules above, not a "not yet" list.

#![cfg_attr(not(feature = "std"), no_std)]
#![forbid(unsafe_code)]
// With every codec backend compiled out (zenpipe builds zencodecs with
// `default-features = false` until nodes-* features enable codecs), the
// per-format dispatch surface — match arms, helpers, macros, and the
// feature-gated test bodies — is dead by construction. Relax the
// dead-code lints for that degenerate combination only.
#![cfg_attr(
    not(any(
        feature = "jpeg",
        feature = "webp",
        feature = "gif",
        feature = "png",
        feature = "avif-decode",
        feature = "avif-encode",
        feature = "jxl-decode",
        feature = "jxl-encode",
        feature = "heic-decode",
        feature = "tiff",
        feature = "svg",
        feature = "jp2-decode",
        feature = "bitmaps",
        feature = "raw-decode"
    )),
    allow(
        dead_code,
        unused_imports,
        unused_macros,
        unused_variables,
        unreachable_code
    )
)]

extern crate alloc;

whereat::define_at_crate_info!(path = "zencodecs/");

/// Default SIMD accelerator table attached to `ConvertPolicy` instances built by `zencodecs`.
pub(crate) const DEFAULT_ACCELERATORS: zenpixels_convert::accelerators::Accelerators =
    zenpixels_convert::accelerators::Accelerators::ALL;

/// Enable all `zenpixels-convert` SIMD accelerators in the process-wide registry.
pub fn enable_simd_accelerators() {
    zenpixels_convert::accelerators::enable_all();
}

pub mod bundles;
#[cfg(feature = "cms")]
pub mod cms;
pub mod codec_id;
mod codecs;
pub mod color;
mod color_fit;
pub mod config;
pub mod decision;
mod decode;
mod dispatch;
mod dyn_dispatch;
mod encode;
pub mod engine;
mod error;
pub mod estimate;
mod format_set;
pub mod gainmap;
mod info;
pub mod intent;
pub mod inventory;
#[cfg(any(
    feature = "iqa-zensim",
    feature = "iqa-ssimulacra2",
    feature = "iqa-butteraugli"
))]
pub mod iqa;
mod limits;
mod macros;
#[cfg(feature = "media")]
pub mod media;
#[cfg(feature = "metadata")]
pub mod metadata;
mod orient_fit;
#[cfg(feature = "picker")]
pub mod picker;
pub mod pixel;
pub mod policy;
pub mod quality;
pub(crate) mod quality_calibration;
mod registry;
pub mod routing;
#[cfg(any(
    feature = "jpeg",
    feature = "webp",
    feature = "gif",
    feature = "png",
    feature = "avif-encode",
    feature = "jxl-encode",
    feature = "bitmaps",
    feature = "tiff",
))]
mod row_contract;
pub mod select;
pub mod speed;
#[cfg(feature = "tonemap")]
mod tonemap;
#[cfg(feature = "tonemap")]
pub use tonemap::{ToneMapPeak, ToneMapPolicy};
pub mod trace;
pub mod transcode;
#[cfg(feature = "zennode")]
pub mod zennode_defs;

// Re-exports
pub use codec_id::CodecId;
#[cfg(feature = "jpeg")]
pub use codecs::jpeg::codec_config_for_preset as jpeg_codec_config_for_preset;
pub use decision::FormatDecision;
pub use decode::{DecodeOutput, DecodeRequest};
pub use dispatch::DynStreamingEncoder;
pub use dispatch::{AnyEncoder, ConfiguredJob, StreamingEncoder};
pub use encode::{EncodeOutput, EncodeRequest};
pub use engine::{
    AIM_SEED_REVISION, AlphaPolicy, ChromaPolicy, ChromaSampling, CodecOptions, Coding,
    ColorTarget, Completion, DecodeNeeds, DecodeOrientation, Effort, Encoded, Engine, EngineError,
    EngineResult, Failure, FormatPreferences, GainMapAction, GainMapEffect, GainMapEncodePolicy,
    GainMapFidelity, GainMapRendition, GamutMode, Inspect, Inspection, LoopCount, LoopPolicy,
    MediaEnvelope, MediaKind, MetadataPolicy as OutputMetadataPolicy, Metric, MetricScorer,
    MetricScorerMetadata, MetricTarget, OptionMode, OptionValue, OrientationMode, OutputIntent,
    PrepareError, PrepareResult, PreparedDecode, PreparedMetricScorer, ProbeDepth, ProbedInput,
    PublicationMode, QualityLevel, RegisteredMetricInfo, RejectReason, RouteKind, RouteReport, Run,
    SelectionEvent, SelectionTrace as RouteTrace, SequencePolicy, Stage, TargetFormat,
    TimingPolicy, ToneMap, ToneMapMethod, ToneMapPolicy as OutputToneMapPolicy, TrackPolicy,
    UnspecifiedColor, WorkspacePolicy,
};
pub use error::{CodecError, Result};
pub use estimate::{ComputeEnvironment, ImageCharacteristics, ResourceEstimate};
pub use estimate::{
    EffortPlan, EncodeBudget, check_estimate_against_limits, estimate_decode, estimate_encode,
    peak_job_bytes, plan_encode_effort,
};
pub use format_set::FormatSet;
pub use info::ImageInfo;
pub use info::{decode_info, decode_info_with_config};
pub use info::{from_bytes, from_bytes_format, from_bytes_with_registry};
pub use intent::{BoolKeep, CodecIntent, FormatChoice, PerCodecHints};
pub use limits::{Limits, Stop};
#[cfg(feature = "picker")]
pub use picker::MlpFormatPicker;
#[cfg(feature = "picker-api")]
pub use picker::OfferPick;
pub use policy::CodecPolicy;
pub use quality::{QualityIntent, QualityProfile};
pub use routing::{Routing, RoutingError, Rule, RuleKey};
pub use speed::EncodeSpeed;
// quality_calibration is `pub(crate)` for now — the measured tables/helpers are
// internal until the public quality-conversion surface is finalized. Reach them
// via `crate::quality_calibration::...` inside the crate.
pub use registry::AllowedFormats;
pub use select::ImageFacts;
pub use select::{FormatPicker, select_format_from_intent, select_format_from_intent_with_picker};
pub use trace::SelectionTrace;
pub use transcode::{
    AnimationPolicy, AnimationRefusal, SupplementPolicy, SupplementSet, TranscodeColor,
    TranscodeOptions, TranscodeOutput, TranscodeSink, TranscodeWriter,
    estimate_animation_transcode,
};
pub use zencodec::ImageFormat;
pub use zencodec::Metadata;

/// Apply a retention [`MetadataPolicy`] to extracted [`Metadata`] and reconcile
/// its embedded EXIF orientation tag against `metadata.orientation`.
#[must_use]
pub fn filter_metadata(metadata: &Metadata, policy: &MetadataPolicy) -> Metadata {
    zenmeta::metadata::filter(metadata, policy)
}
pub use zencodec::decode::SourceColor;
/// New in zencodec 0.1.21: field-level metadata retention ([`MetadataPolicy`])
/// and color-carrier emission ([`ColorEmitPolicy`]). Set them on an
/// [`EncodeRequest`] via [`EncodeRequest::with_metadata_policy`] /
/// [`EncodeRequest::with_color_emit_policy`], or on a [`transcode`] via
/// [`TranscodeOptions`].
pub use zencodec::{ColorEmitPolicy, MetadataPolicy};
pub use zencodec::{NoPulse, Pulse, SharedPulse};
/// EXIF/container orientation: the resolved value ([`Orientation`]) and the
/// decode-time policy ([`OrientationHint`]) for [`DecodeRequest::with_orientation`].
pub use zencodec::{Orientation, OrientationHint};

// Color / ICC profile classification
#[cfg(feature = "cms")]
pub use cms::{CmsMode, PngColorInfo};
pub use color::{SourceColorExt, icc_profile_is_srgb};

// Gain map types (format-agnostic)
pub use gainmap::decode_gain_map_source;
#[cfg(all(
    feature = "png",
    any(feature = "jpeg-ultrahdr", feature = "heic-decode")
))]
pub use gainmap::transcode_to_hdr_pq_png;
#[cfg(feature = "jpeg-ultrahdr")]
pub use gainmap::{DecodedGainMap, GainMap, GainMapMetadata, GainMapSource};
pub use zencodec::decode::GainMapRender;
pub use zencodec::gainmap::{
    GainMapDirection, GainMapInfo, GainMapMetadata as GainMapParams, GainMapPresence,
};

// zencodec trait re-exports
pub use zencodec::decode::{
    AnimationFrame, DecodeJob, DecodePolicy, DecodeRowSink, DecoderConfig,
    DynAnimationFrameDecoder, DynStreamingDecoder, OutputInfo, OwnedAnimationFrame,
};
pub use zencodec::encode::{
    DynAnimationFrameEncoder, DynEncoder, DynRowEncoder, EncodeJob, EncodePolicy, EncoderConfig,
};

// Pixel conversion helpers (delegating to zenpixels-convert 0.5 ImagePlan)
/// Convert pixels to RGB8 sRGB if opaque, or RGBA8 sRGB if translucent.
pub fn to_rgb8_if_opaque<S: zenpixels_convert::PixelSource + ?Sized>(
    src: &S,
) -> core::result::Result<zenpixels::PixelBuf, whereat::At<zenpixels_convert::ConvertError>> {
    zenpixels_convert::PixelPlan::to_rgb8_if_opaque(src)
}

/// Convert pixels to RGBA8 sRGB.
///
/// With `cms` enabled, embedded ICC profiles are converted with the default
/// color management backend.
pub fn to_rgba8<S: zenpixels_convert::PixelSource + ?Sized>(
    src: &S,
) -> core::result::Result<zenpixels::PixelBuf, whereat::At<zenpixels_convert::ConvertError>> {
    let policy =
        zenpixels_convert::ConvertPolicy::codec_fit().with_accelerators(DEFAULT_ACCELERATORS);
    #[cfg(feature = "cms")]
    let policy = policy.with_cms(crate::cms::default_backend());
    zenpixels_convert::PixelPlan::convert(src, &zenpixels::formats::RGBA8_SRGB, &policy)
}

/// Convert pixels to BGRA8 sRGB.
pub fn to_bgra8<S: zenpixels_convert::PixelSource + ?Sized>(
    src: &S,
) -> core::result::Result<zenpixels::PixelBuf, whereat::At<zenpixels_convert::ConvertError>> {
    zenpixels_convert::PixelPlan::to_bgra8(src)
}

/// Convert pixels to Gray8 sRGB if opaque, or RGBA8 sRGB if translucent.
pub fn to_gray8_if_opaque<S: zenpixels_convert::PixelSource + ?Sized>(
    src: &S,
) -> core::result::Result<zenpixels::PixelBuf, whereat::At<zenpixels_convert::ConvertError>> {
    zenpixels_convert::PixelPlan::to_gray8_if_opaque(src)
}

#[cfg(feature = "png")]
pub use zenpng::{PngDecodeJob, PngDecoderConfig, PngEncodeJob, PngEncoderConfig};

#[cfg(feature = "webp")]
pub use zenwebp::zencodec::{WebpDecodeJob, WebpDecoderConfig, WebpEncodeJob, WebpEncoderConfig};

#[cfg(feature = "gif")]
pub use zengif::{GifDecodeJob, GifDecoderConfig, GifEncodeJob, GifEncoderConfig};

#[cfg(feature = "jpeg")]
pub use zenjpeg::{JpegDecodeJob, JpegDecoderConfig, JpegEncodeJob, JpegEncoderConfig};

#[cfg(feature = "jpeg-ultrahdr")]
pub use zenjpeg::ultrahdr::UltraHdrExtras;

#[cfg(feature = "jxl-decode")]
pub use zenjxl::{JxlCodestreamLevel, JxlDecodeJob, JxlDecoderConfig};

#[cfg(feature = "jxl-encode")]
pub use zenjxl::{JxlEncodeJob, JxlEncoderConfig};

#[cfg(feature = "heic-decode")]
pub use heic::{HeicDecodeJob, HeicDecoderConfig};

#[cfg(feature = "bitmaps")]
pub use zenbitmaps::{
    FarbfeldDecodeJob, FarbfeldDecoderConfig, FarbfeldEncodeJob, FarbfeldEncoderConfig,
    PnmDecodeJob, PnmDecoderConfig, PnmEncodeJob, PnmEncoderConfig,
};

#[cfg(feature = "bitmaps-bmp")]
pub use zenbitmaps::{BmpDecodeJob, BmpDecoderConfig, BmpEncodeJob, BmpEncoderConfig};

#[cfg(feature = "raw-decode")]
pub use zenraw::{RawDecodeConfig, RawDecoderConfig};

#[cfg(feature = "svg")]
pub use zensvg::{SvgDecodeJob, SvgDecoderConfig};

// ═══════════════════════════════════════════════════════════════════════
// Top-level convenience functions (streaming-first API)
// ═══════════════════════════════════════════════════════════════════════

/// Primary decode API: push decoded rows into a sink. Zero materialization.
///
/// The decoder writes rows into the sink as they become available.
/// For formats that support row-based streaming (JPEG, PNG), this
/// avoids allocating the full image buffer. For formats that require
/// full-image decode (WebP, AVIF), the codec buffers internally.
///
/// This is the preferred decode path. Use [`DecodeRequest::decode_full_frame()`]
/// only when you genuinely need all pixels in memory.
///
/// # Example
///
/// ```rust,ignore
/// use zencodecs::{push_decode, AllowedFormats};
///
/// let mut sink = /* your DecodeRowSink impl */;
/// let info = zencodecs::push_decode(&data, &mut sink, &AllowedFormats::all())?;
/// println!("Decoded {}x{}", info.width(), info.height());
/// ```
pub fn push_decode(
    data: &[u8],
    sink: &mut dyn zencodec::decode::DecodeRowSink,
    registry: &AllowedFormats,
) -> error::Result<zencodec::decode::OutputInfo> {
    DecodeRequest::new(data)
        .with_registry(*registry)
        .push_decode(sink)
}

/// Primary encode API: build a streaming encoder.
///
/// Returns a [`StreamingEncoder`] containing a `DynEncoder` that accepts
/// rows via `push_rows()` and produces encoded bytes on `finish()`.
///
/// The caller is responsible for pixel format conversion per-strip via
/// [`zenpixels_convert::adapt::adapt_for_encode_cow`]. The `StreamingEncoder`
/// provides the encoder's `supported` pixel descriptors for negotiation.
///
/// # Example
///
/// ```rust,ignore
/// use zencodecs::{streaming_encoder, AllowedFormats, FormatDecision, ImageFormat};
///
/// let decision = FormatDecision::for_format_quality(ImageFormat::Jpeg, 85.0);
///
/// let se = zencodecs::streaming_encoder(
///     ImageFormat::Jpeg,
///     &decision,
///     1920, 1080,
///     None,
///     &AllowedFormats::all(),
/// )?;
/// // se.encoder.push_rows(strip)?;
/// // let output = se.encoder.finish()?;
/// ```
pub fn streaming_encoder(
    format: ImageFormat,
    decision: &FormatDecision,
    width: u32,
    height: u32,
    metadata: Option<zencodec::Metadata>,
    registry: &AllowedFormats,
) -> error::Result<StreamingEncoder> {
    let mut request = EncodeRequest::new(format)
        .with_quality(decision.quality.quality)
        .with_registry(*registry);

    if decision.lossless {
        request = request.with_lossless(true);
    }
    if let Some(effort) = decision.quality.effort {
        request = request.with_effort(effort);
    }
    if let Some(meta) = metadata {
        request = request.with_metadata(meta);
    }

    request.build_streaming_encoder(width, height)
}

/// Probe image metadata without decoding pixels.
///
/// Detects format from magic bytes and dispatches to the appropriate
/// codec's header parser. Returns dimensions, format, alpha, animation,
/// supplement inventory, and embedded metadata.
///
/// This is a convenience wrapper around [`from_bytes_with_registry`].
///
/// # Example
///
/// ```no_run
/// use zencodecs::{probe, AllowedFormats};
///
/// let data: &[u8] = &[]; // your image bytes
/// let info = zencodecs::probe(data, &AllowedFormats::all())?;
/// println!("{}x{} {:?}", info.width, info.height, info.format);
/// # Ok::<(), whereat::At<zencodecs::CodecError>>(())
/// ```
pub fn probe(data: &[u8], registry: &AllowedFormats) -> error::Result<zencodec::ImageInfo> {
    from_bytes_with_registry(data, registry)
}

/// Full-frame decode: decode an entire image to pixels.
///
/// Convenience wrapper around [`DecodeRequest::decode_full_frame()`].
/// Use this when you genuinely need all pixels in memory (e.g., for resize,
/// analysis, or non-streaming consumers). Prefer [`push_decode`] for
/// streaming workloads.
///
/// # Example
///
/// ```rust,ignore
/// use zencodecs::{decode_full_frame, AllowedFormats};
///
/// let output = zencodecs::decode_full_frame(&jpeg_bytes, &AllowedFormats::all())?;
/// println!("{}x{}", output.width(), output.height());
/// ```
pub fn decode_full_frame(data: &[u8], registry: &AllowedFormats) -> error::Result<DecodeOutput> {
    DecodeRequest::new(data)
        .with_registry(*registry)
        .decode_full_frame()
}

/// Decode an image and extract its gain map, if present.
///
/// Convenience wrapper around [`DecodeRequest::decode_gain_map()`].
/// Returns the base image decode output plus an optional gain map.
///
/// # Example
///
/// ```rust,ignore
/// use zencodecs::{decode_gain_map, AllowedFormats};
///
/// let (output, gainmap) = zencodecs::decode_gain_map(&jpeg_bytes, &AllowedFormats::all())?;
/// if let Some(gm) = gainmap {
///     println!("Gain map: {}x{}", gm.gain_map.width, gm.gain_map.height);
/// }
/// ```
#[cfg(feature = "jpeg-ultrahdr")]
pub fn decode_gain_map(
    data: &[u8],
    registry: &AllowedFormats,
) -> error::Result<(DecodeOutput, Option<gainmap::DecodedGainMap>)> {
    DecodeRequest::new(data)
        .with_registry(*registry)
        .decode_gain_map()
}

/// Lossless JXL→JPEG reconstruction (the inverse). See
/// [`transcode::reconstruct_jpeg_from_jxl`].
#[cfg(feature = "jxl-jpeg-reconstruct")]
pub use transcode::reconstruct_jpeg_from_jxl;
/// Lossless byte-exact JPEG→JXL transcode (JBRD / brunsli-parity). See
/// [`transcode::transcode_jpeg_to_jxl_lossless`].
#[cfg(feature = "jpeg-jxl-transcode")]
pub use transcode::transcode_jpeg_to_jxl_lossless;
/// Transcode an image: decode and re-encode to a different format/quality.
///
/// This is a convenience wrapper around [`transcode::transcode`].
/// See that function for full documentation.
///
/// # Example
///
/// ```rust,ignore
/// use zencodecs::{transcode, TranscodeOptions, FormatDecision, AllowedFormats};
///
/// let output = zencodecs::transcode(
///     &jpeg_bytes,
///     &decision,
///     &TranscodeOptions::default(),
///     &AllowedFormats::all(),
/// )?;
/// ```
pub use transcode::{
    CollectionTarget, QualityTarget, collection_codecs, transcode, transcode_collection,
    transcode_to_quality,
};

/// Checked pixel transcoding through the shared fallible policy resolver.
#[cfg(feature = "checked-transcode")]
pub mod checked_transcode;
