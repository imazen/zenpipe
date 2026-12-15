//! Format-specific codec configuration and re-exports.
//!
//! Each codec's configuration types are re-exported behind feature gates.
//! The [`CodecConfig`] struct bundles all format-specific overrides into
//! a single value that can be passed to encode/decode requests.

// Only the codec configs below that are stored boxed use it.
#[cfg(any(
    feature = "jpeg",
    feature = "webp",
    feature = "gif",
    feature = "avif-decode",
    feature = "avif-encode",
    feature = "jxl-decode",
    feature = "jxl-encode",
    feature = "tiff",
    feature = "raw-decode"
))]
use alloc::boxed::Box;

// --- Re-exports ---

/// JPEG configuration types from zenjpeg.
#[cfg(feature = "jpeg")]
pub mod jpeg {
    pub use zenjpeg::decoder::{
        ChromaUpsampling, DecodeConfig, DecodedExtras, JpegInfo, MpfDirectory, MpfEntry,
        MpfImageType, OutputTarget, PreserveConfig, PreservedMpfImage, PreservedSegment,
        SegmentType, Strictness,
    };
    pub use zenjpeg::encoder::{
        ChromaSubsampling, ColorMode, EncodeRequest as JpegEncodeRequest, EncoderConfig, Exif,
        ExifFields, HuffmanStrategy, Orientation, PixelLayout as JpegPixelLayout, Quality,
    };
    pub use zenjpeg::lossless::LosslessTransform;

    /// UltraHDR types for HDR gain map encoding/decoding.
    #[cfg(feature = "jpeg-ultrahdr")]
    pub mod ultrahdr {
        pub use zenjpeg::ultrahdr::{
            // Gain map types
            GainMap,
            GainMapConfig,
            GainMapMetadata,
            // Streaming
            HdrReconstructor,
            // Color types
            UhdrColorGamut,
            UhdrColorTransfer,
            UhdrPixelFormat,
            UhdrRawImage,
            // Core workflow functions
            UltraHdrExtras,
            apply_gainmap,
            create_hdr_reconstructor,
            decode_ultrahdr,
            decode_ultrahdr_hdr,
            encode_ultrahdr,
            encode_ultrahdr_with_curve,
            encode_with_gainmap,
        };
    }
}

/// WebP configuration types from zenwebp.
#[cfg(feature = "webp")]
pub mod webp {
    pub use zenwebp::decoder::UpsamplingMethod;
    pub use zenwebp::zencodec::{WebpCustomParams, WebpEncoderConfig};
    pub use zenwebp::{
        DecodeConfig, LosslessConfig, LossyConfig, PixelLayout as WebpPixelLayout, Preset,
    };
}

/// GIF configuration types from zengif.
#[cfg(feature = "gif")]
pub mod gif {
    pub use zengif::EncoderConfig;
}

/// PNG configuration types from zenpng.
#[cfg(feature = "png")]
pub mod png_codec {
    pub use zenpng::{Compression, Filter};
}

/// AVIF decode configuration from zenavif.
#[cfg(feature = "avif-decode")]
pub mod avif_decode {
    pub use zenavif::DecoderConfig;
}

/// AVIF encode configuration from zenavif.
#[cfg(feature = "avif-encode")]
pub mod avif_encode {
    pub use zenavif::{
        Av1Backend, AvifCustomParams, AvifEncoderConfig, EncodeAlphaMode, EncodeBitDepth,
        EncodeColorModel, EncoderConfig,
    };
}

/// JPEG XL decode configuration from zenjxl.
#[cfg(feature = "jxl-decode")]
pub mod jxl_decode {
    pub use zenjxl::JxlDecoderConfig;
}

/// JPEG XL encode configuration from zenjxl.
#[cfg(feature = "jxl-encode")]
pub mod jxl_encode {
    pub use zenjxl::{JxlCustomParams, JxlEncoderConfig, LosslessConfig, LossyConfig};
}

/// TIFF encode/decode configuration from zentiff.
#[cfg(feature = "tiff")]
pub mod tiff {
    pub use zentiff::{TiffDecodeConfig, TiffEncodeConfig};
}

/// RAW/DNG decode configuration from zenraw.
#[cfg(feature = "raw-decode")]
pub mod raw {
    pub use zenraw::{DemosaicMethod, RawDecodeConfig};
}

// --- Unified codec config ---

/// Format-specific configuration overrides.
///
/// Contains optional boxed configs for each codec. When a config is `Some`,
/// the codec adapter will use it instead of deriving settings from the
/// generic quality/effort/lossless parameters on `EncodeRequest`/`DecodeRequest`.
///
/// This gives callers full control over codec behavior without zencodecs
/// having to expose every knob in its own API.
///
/// # Example
///
/// ```ignore
/// use zencodecs::{EncodeRequest, ImageFormat};
/// use zencodecs::config::{jpeg::EncoderConfig, CodecConfig};
///
/// let jpeg_config = EncoderConfig::ycbcr(92, zencodecs::config::jpeg::ChromaSubsampling::Half);
/// let config = CodecConfig::default().with_jpeg_encoder(jpeg_config);
/// let request = EncodeRequest::new(ImageFormat::Jpeg).with_codec_config(&config);
/// ```
#[derive(Default)]
#[non_exhaustive]
pub struct CodecConfig {
    /// JPEG encoder configuration (overrides quality/effort).
    #[cfg(feature = "jpeg")]
    pub jpeg_encoder: Option<Box<jpeg::EncoderConfig>>,

    /// JPEG decoder configuration.
    #[cfg(feature = "jpeg")]
    pub jpeg_decoder: Option<Box<jpeg::DecodeConfig>>,

    /// WebP decoder configuration (upsampling method, limits).
    #[cfg(feature = "webp")]
    pub webp_decoder: Option<Box<webp::DecodeConfig>>,

    /// WebP lossy encoder configuration (overrides quality).
    #[cfg(feature = "webp")]
    pub webp_lossy: Option<Box<webp::LossyConfig>>,

    /// WebP lossless encoder configuration.
    #[cfg(feature = "webp")]
    pub webp_lossless: Option<Box<webp::LosslessConfig>>,

    /// GIF encoder configuration.
    #[cfg(feature = "gif")]
    pub gif_encoder: Option<Box<gif::EncoderConfig>>,

    /// PNG compression level.
    #[cfg(feature = "png")]
    pub png_compression: Option<zenpng::Compression>,

    /// PNG filter strategy.
    #[cfg(feature = "png")]
    pub png_filter: Option<zenpng::Filter>,

    /// AVIF decoder configuration.
    #[cfg(feature = "avif-decode")]
    pub avif_decoder: Option<Box<avif_decode::DecoderConfig>>,

    /// JPEG XL decoder configuration, including explicit still and animation admission.
    /// Defaults to Level 5 when unset.
    #[cfg(feature = "jxl-decode")]
    pub jxl_decoder: Option<Box<zenjxl::JxlDecoderConfig>>,

    /// JPEG XL encoder configuration (overrides quality/effort/lossless).
    #[cfg(feature = "jxl-encode")]
    pub jxl_encoder: Option<Box<zenjxl::JxlEncoderConfig>>,

    /// Full AVIF encoder configuration (overrides defaults; preserves 4:4:4,
    /// bit depth, lossless, backend, and SVT/rav1e tuning).
    #[cfg(feature = "avif-encode")]
    pub avif_encoder: Option<Box<avif_encode::EncoderConfig>>,

    /// Explicit AV1 encode backend selection (`Zenravif`, `Zenav1Svt`, or `Zenav1Aom`).
    #[cfg(feature = "avif-encode")]
    pub avif_backend: Option<avif_encode::Av1Backend>,

    /// AVIF encode quality override (0-100).
    /// When set, overrides the generic quality on EncodeRequest.
    #[cfg(feature = "avif-encode")]
    pub avif_quality: Option<f32>,

    /// AVIF encode speed (1-10, lower = slower/better).
    #[cfg(feature = "avif-encode")]
    pub avif_speed: Option<u8>,

    /// AVIF alpha quality override.
    #[cfg(feature = "avif-encode")]
    pub avif_alpha_quality: Option<f32>,

    /// TIFF encoder configuration (compression, predictor, BigTIFF).
    #[cfg(feature = "tiff")]
    pub tiff_encoder: Option<Box<tiff::TiffEncodeConfig>>,

    /// RAW/DNG decoder configuration (demosaic method, gamma, crop, orientation).
    #[cfg(feature = "raw-decode")]
    pub raw_decoder: Option<Box<raw::RawDecodeConfig>>,
}

impl CodecConfig {
    /// Only overrides for the selected encoder suppress the generic preference.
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
    pub(crate) fn has_encode_override(&self, format: crate::ImageFormat) -> bool {
        match format {
            #[cfg(feature = "jpeg")]
            crate::ImageFormat::Jpeg => self.jpeg_encoder.is_some(),
            #[cfg(feature = "webp")]
            crate::ImageFormat::WebP => self.webp_lossy.is_some() || self.webp_lossless.is_some(),
            #[cfg(feature = "gif")]
            crate::ImageFormat::Gif => self.gif_encoder.is_some(),
            #[cfg(feature = "png")]
            crate::ImageFormat::Png => self.png_compression.is_some() || self.png_filter.is_some(),
            #[cfg(feature = "avif-encode")]
            crate::ImageFormat::Avif => {
                self.avif_encoder.is_some()
                    || self.avif_backend.is_some()
                    || self.avif_quality.is_some()
                    || self.avif_speed.is_some()
                    || self.avif_alpha_quality.is_some()
            }
            #[cfg(feature = "jxl-encode")]
            crate::ImageFormat::Jxl => self.jxl_encoder.is_some(),
            #[cfg(feature = "tiff")]
            crate::ImageFormat::Tiff => self.tiff_encoder.is_some(),
            _ => false,
        }
    }

    /// Set JPEG encoder configuration.
    #[cfg(feature = "jpeg")]
    pub fn with_jpeg_encoder(mut self, config: jpeg::EncoderConfig) -> Self {
        self.jpeg_encoder = Some(Box::new(config));
        self
    }

    /// Set JPEG decoder configuration.
    #[cfg(feature = "jpeg")]
    pub fn with_jpeg_decoder(mut self, config: jpeg::DecodeConfig) -> Self {
        self.jpeg_decoder = Some(Box::new(config));
        self
    }

    /// Set WebP decoder configuration (upsampling method, limits).
    #[cfg(feature = "webp")]
    pub fn with_webp_decoder(mut self, config: webp::DecodeConfig) -> Self {
        self.webp_decoder = Some(Box::new(config));
        self
    }

    /// Set WebP lossy encoder configuration.
    #[cfg(feature = "webp")]
    pub fn with_webp_lossy(mut self, config: webp::LossyConfig) -> Self {
        self.webp_lossy = Some(Box::new(config));
        self
    }

    /// Set WebP lossless encoder configuration.
    #[cfg(feature = "webp")]
    pub fn with_webp_lossless(mut self, config: webp::LosslessConfig) -> Self {
        self.webp_lossless = Some(Box::new(config));
        self
    }

    /// Set GIF encoder configuration.
    #[cfg(feature = "gif")]
    pub fn with_gif_encoder(mut self, config: gif::EncoderConfig) -> Self {
        self.gif_encoder = Some(Box::new(config));
        self
    }

    /// Set PNG compression level.
    #[cfg(feature = "png")]
    pub fn with_png_compression(mut self, compression: zenpng::Compression) -> Self {
        self.png_compression = Some(compression);
        self
    }

    /// Set PNG filter strategy.
    #[cfg(feature = "png")]
    pub fn with_png_filter(mut self, filter: zenpng::Filter) -> Self {
        self.png_filter = Some(filter);
        self
    }

    /// Set AVIF decoder configuration.
    #[cfg(feature = "avif-decode")]
    pub fn with_avif_decoder(mut self, config: avif_decode::DecoderConfig) -> Self {
        self.avif_decoder = Some(Box::new(config));
        self
    }

    /// Set JPEG XL decoder configuration for probe, estimate and decode requests.
    #[cfg(feature = "jxl-decode")]
    pub fn with_jxl_decoder(mut self, config: zenjxl::JxlDecoderConfig) -> Self {
        self.jxl_decoder = Some(Box::new(config));
        self
    }

    /// Set JPEG XL encoder configuration.
    #[cfg(feature = "jxl-encode")]
    pub fn with_jxl_encoder(mut self, config: zenjxl::JxlEncoderConfig) -> Self {
        self.jxl_encoder = Some(Box::new(config));
        self
    }

    /// Set full AVIF encoder configuration (4:4:4, 10/12-bit, lossless, backend, tuning).
    #[cfg(feature = "avif-encode")]
    pub fn with_avif_encoder(mut self, config: avif_encode::EncoderConfig) -> Self {
        self.avif_encoder = Some(Box::new(config));
        self
    }

    /// Select the AV1 encoder backend for AVIF (`Zenravif`, `Zenav1Svt`, or `Zenav1Aom`).
    #[cfg(feature = "avif-encode")]
    pub fn with_avif_backend(mut self, backend: avif_encode::Av1Backend) -> Self {
        self.avif_backend = Some(backend);
        self
    }

    /// Set AVIF encode quality (0-100).
    #[cfg(feature = "avif-encode")]
    pub fn with_avif_quality(mut self, quality: f32) -> Self {
        self.avif_quality = Some(quality);
        self
    }

    /// Set AVIF encode speed (1-10, lower = slower/better).
    #[cfg(feature = "avif-encode")]
    pub fn with_avif_speed(mut self, speed: u8) -> Self {
        self.avif_speed = Some(speed);
        self
    }

    /// Set AVIF alpha quality (0-100).
    #[cfg(feature = "avif-encode")]
    pub fn with_avif_alpha_quality(mut self, quality: f32) -> Self {
        self.avif_alpha_quality = Some(quality);
        self
    }

    /// Set TIFF encoder configuration.
    #[cfg(feature = "tiff")]
    pub fn with_tiff_encoder(mut self, config: tiff::TiffEncodeConfig) -> Self {
        self.tiff_encoder = Some(Box::new(config));
        self
    }

    /// Set RAW/DNG decoder configuration.
    #[cfg(feature = "raw-decode")]
    pub fn with_raw_decoder(mut self, config: raw::RawDecodeConfig) -> Self {
        self.raw_decoder = Some(Box::new(config));
        self
    }
}

impl core::fmt::Debug for CodecConfig {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        let mut d = f.debug_struct("CodecConfig");

        #[cfg(feature = "jpeg")]
        {
            d.field("jpeg_encoder", &self.jpeg_encoder.is_some());
            d.field("jpeg_decoder", &self.jpeg_decoder.is_some());
        }
        #[cfg(feature = "webp")]
        {
            d.field("webp_decoder", &self.webp_decoder.is_some());
            d.field("webp_lossy", &self.webp_lossy.is_some());
            d.field("webp_lossless", &self.webp_lossless.is_some());
        }
        #[cfg(feature = "gif")]
        d.field("gif_encoder", &self.gif_encoder.is_some());
        #[cfg(feature = "png")]
        {
            d.field("png_compression", &self.png_compression);
            d.field("png_filter", &self.png_filter);
        }
        #[cfg(feature = "avif-decode")]
        d.field("avif_decoder", &self.avif_decoder.is_some());
        #[cfg(feature = "jxl-decode")]
        d.field("jxl_decoder", &self.jxl_decoder.is_some());
        #[cfg(feature = "jxl-encode")]
        d.field("jxl_encoder", &self.jxl_encoder.is_some());
        #[cfg(feature = "avif-encode")]
        {
            d.field("avif_encoder", &self.avif_encoder.is_some());
            d.field("avif_backend", &self.avif_backend);
            d.field("avif_quality", &self.avif_quality);
            d.field("avif_speed", &self.avif_speed);
        }
        #[cfg(feature = "tiff")]
        d.field("tiff_encoder", &self.tiff_encoder.is_some());
        #[cfg(feature = "raw-decode")]
        d.field("raw_decoder", &self.raw_decoder.is_some());

        d.finish()
    }
}
