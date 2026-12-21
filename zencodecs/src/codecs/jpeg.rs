//! JPEG codec adapter using zenjpeg via trait interface.
//!
//! Probe, encode, and decode use the trait interface.
//! UltraHDR decode uses the native API (needs mid-decode extras access).

use alloc::borrow::Cow;
use alloc::boxed::Box;

use crate::config::CodecConfig;
use crate::error::Result;
use crate::limits::to_resource_limits;
use crate::{CodecError, DecodeOutput, ImageFormat, ImageInfo, Limits, SharedPulse};
#[cfg(feature = "jpeg-ultrahdr")]
use crate::{EncodeOutput, Metadata, pixel::ImgRef};
#[cfg(feature = "jpeg-ultrahdr")]
use rgb::{Rgb, Rgba};
use whereat::at;
use zencodec::decode::{Decode, DecodeJob as _, DecoderConfig as _};

/// Map a native `zenjpeg` error to [`CodecError`], preserving cooperative stop
/// reasons (`Cancelled` / `TimedOut`) via [`zencodec::errors::CategorizedError`].
fn map_zenjpeg_error(error: zenjpeg::decoder::Error) -> CodecError {
    if let zencodec::ErrorCategory::Stopped(reason) =
        zencodec::errors::CategorizedError::category(&error)
    {
        return CodecError::Stopped(reason);
    }
    CodecError::from_codec(ImageFormat::Jpeg, error)
}

/// Probe JPEG metadata without decoding pixels.
///
/// Uses `Permissive` strictness so we can extract dimensions and metadata from
/// structurally damaged files that would fail a full decode.
pub(crate) fn probe_with_limits(data: &[u8], limits: Option<&Limits>) -> Result<ImageInfo> {
    let mut config = zenjpeg::decoder::DecodeConfig::new().permissive();
    if let Some(max_pixels) = limits.and_then(|limits| limits.max_pixels) {
        config = config.max_pixels(max_pixels);
    }
    let info = config
        .read_info(data)
        .map_err(|e| at!(map_zenjpeg_error(e)))?;
    Ok(jpeg_info_to_image_info(&info))
}

/// Convert zenjpeg's `JpegInfo` to zencodec `ImageInfo`.
fn jpeg_info_to_image_info(info: &zenjpeg::decoder::JpegInfo) -> ImageInfo {
    let mut ii = ImageInfo::new(
        info.dimensions().width,
        info.dimensions().height,
        ImageFormat::Jpeg,
    )
    .with_bit_depth(info.precision())
    .with_channel_count(info.num_components())
    .with_progressive(matches!(
        info.mode(),
        zenjpeg::decoder::JpegMode::Progressive | zenjpeg::decoder::JpegMode::ArithmeticProgressive
    ));
    if let Some(icc) = info.icc_profile() {
        ii = ii.with_icc_profile(icc.to_vec());
    }
    if let Some(exif) = info.exif() {
        if let Some(orient) = zencodec::helpers::parse_exif_orientation(exif) {
            ii = ii.with_orientation(orient);
        }
        ii = ii.with_exif(exif.to_vec());
    }
    if let Some(xmp) = info.xmp() {
        ii = ii.with_xmp(xmp.as_bytes().to_vec());
    }

    // Detect UltraHDR gain map from XMP metadata.
    // Gain map image dimensions are 0 because they can't be determined at
    // probe time (the gain map is in an MPF secondary image).
    #[cfg(feature = "jpeg-ultrahdr")]
    if let Some(xmp) = info.xmp()
        && let Ok((metadata, _item_len)) = zenjpeg::ultrahdr::parse_xmp(xmp)
    {
        // `GainMapMetadata` is an alias for `GainMapParams` (ultrahdr-core 0.5).
        ii.supplements.gain_map = true;
        ii.gain_map = zencodec::gainmap::GainMapPresence::Available(alloc::boxed::Box::new(
            zencodec::gainmap::GainMapInfo::new(metadata, 0, 0, 0),
        ));
    }

    ii
}

/// Decode JPEG to pixels.
pub(crate) fn decode(
    data: &[u8],
    codec_config: Option<&CodecConfig>,
    limits: Option<&Limits>,
    pulse: SharedPulse,
    decode_policy: Option<zencodec::decode::DecodePolicy>,
    gain_map_render: zencodec::gainmap::GainMapRender,
    orientation: zencodec::OrientationHint,
) -> Result<DecodeOutput> {
    let mut dec = zenjpeg::JpegDecoderConfig::new();
    if let Some(cfg) = codec_config.and_then(|c| c.jpeg_decoder.as_ref()) {
        *dec.inner_mut() = cfg.as_ref().clone();
    }
    let mut job = dec.job();
    if let Some(lim) = limits {
        job = job.with_limits(to_resource_limits(lim));
    }
    job = job.with_pulse(pulse);
    if let Some(dp) = decode_policy {
        // Refuse a policy the codec cannot enforce instead of ignoring it.
        job.try_set_policy(dp)
            .map_err(|e| at!(CodecError::from_codec(ImageFormat::Jpeg, e)))?;
    }
    // BaseOnly (default) is a no-op; ReconstructHdr makes zenjpeg apply the
    // UltraHDR gain map and emit linear-float HDR pixels (needs `jpeg-ultrahdr`).
    job = job.with_gain_map_render(gain_map_render);
    // Preserve (default) leaves the EXIF tag authoritative; Correct bakes it.
    job = job.with_orientation(orientation);
    job.decoder(Cow::Borrowed(data), &[])
        .map_err(|e| at!(CodecError::from_codec(ImageFormat::Jpeg, e)))?
        .decode()
        .map_err(|e| at!(CodecError::from_codec(ImageFormat::Jpeg, e)))
}

/// Compute actual output dimensions for JPEG (applies DctScale, auto_orient).
pub(crate) fn decode_info(data: &[u8], _codec_config: Option<&CodecConfig>) -> Result<ImageInfo> {
    // Use probe_full which returns complete metadata
    zenjpeg::JpegDecoderConfig::new()
        .job()
        .probe_full(data)
        .map_err(|e| at!(CodecError::from_codec(ImageFormat::Jpeg, e)))
}

/// Build a JpegEncoderConfig from codec config or generic quality.
///
/// Uses `EncoderConfig` trait methods for generic params, with
/// Build a `CodecConfig` for a named JPEG encoder preset.
///
/// Supported presets: `mozjpeg_baseline`, `mozjpeg_progressive`, `mozjpeg_max`,
/// `jpegli_baseline`, `jpegli_progressive`, `hybrid_baseline`, `hybrid_progressive`,
/// `hybrid_max`.
///
/// Returns `None` for unrecognized preset names.
pub fn codec_config_for_preset(preset_name: &str, quality: f32) -> Option<CodecConfig> {
    let enc = zenjpeg::JpegEncoderConfig::from_preset(preset_name, quality)?;
    Some(CodecConfig {
        jpeg_encoder: Some(Box::new(enc.inner().clone())),
        ..CodecConfig::default()
    })
}

/// codec_config taking priority for format-specific overrides.
pub(crate) fn build_encoding(
    quality: Option<f32>,
    effort: Option<u32>,
    codec_config: Option<&CodecConfig>,
) -> zenjpeg::JpegEncoderConfig {
    use zencodec::encode::EncoderConfig;

    if let Some(cfg) = codec_config.and_then(|c| c.jpeg_encoder.as_ref()) {
        let mut e = zenjpeg::JpegEncoderConfig::new();
        *e.inner_mut() = cfg.as_ref().clone();
        e
    } else {
        let mut enc = zenjpeg::JpegEncoderConfig::new();
        if let Some(q) = quality {
            enc = enc.with_fidelity(zencodec::encode::Fidelity::codec_quality(q));
        }
        // Generic effort was silently dropped for JPEG before zenpipe#28;
        // zenjpeg clamps it to its 0..=2 native scale.
        if let Some(e) = effort {
            enc = enc.with_generic_effort(e as i32);
        }
        enc
    }
}

// ═══════════════════════════════════════════════════════════════════════
// Trait-based encoder dispatch
// ═══════════════════════════════════════════════════════════════════════

use crate::dispatch::{BuiltEncoder, EncodeParams, StreamingEncoder, build_from_config};

pub(crate) fn build_trait_encoder<'a>(params: EncodeParams<'a>) -> BuiltEncoder<'a> {
    build_from_config(
        |p| build_encoding(p.quality, p.effort, p.codec_config),
        params,
    )
}

pub(crate) fn build_streaming(params: EncodeParams<'_>) -> crate::error::Result<StreamingEncoder> {
    crate::dispatch::build_streaming_from_config(
        |p| build_encoding(p.quality, p.effort, p.codec_config),
        params,
    )
}

pub(crate) fn build_job(
    params: EncodeParams<'_>,
) -> crate::error::Result<crate::dispatch::ConfiguredJob> {
    crate::dispatch::build_job_from_config(
        |p| build_encoding(p.quality, p.effort, p.codec_config),
        params,
    )
}

/// Derive the UltraHDR color gamut from CICP color primaries (zenpipe#40).
///
/// ultrahdr-core's gain-map math supports exactly the three UltraHDR
/// gamuts (BT.709, Display P3, BT.2100). An explicit CICP primaries code
/// outside that set is an encode **error** — silently computing BT.709
/// luma over, say, BT.470 pixels would bake wrong gain values into the
/// file. Absent CICP, or the explicit "unspecified" code 2, defaults to
/// BT.709 (the historical behavior).
#[cfg(feature = "jpeg-ultrahdr")]
fn uhdr_gamut_from_metadata(
    metadata: Option<&Metadata>,
) -> Result<zenjpeg::ultrahdr::UhdrColorGamut> {
    use zenjpeg::ultrahdr::UhdrColorGamut;
    let Some(cicp) = metadata.and_then(|m| m.cicp) else {
        return Ok(UhdrColorGamut::Bt709);
    };
    match cicp.color_primaries {
        1 | 2 => Ok(UhdrColorGamut::Bt709),
        9 => Ok(UhdrColorGamut::Bt2020),
        12 => Ok(UhdrColorGamut::DisplayP3),
        _ => Err(at!(CodecError::UnsupportedOperation {
            format: ImageFormat::Jpeg,
            detail: "UltraHDR encode supports BT.709 (CICP 1), Display P3 (CICP 12), \
                     and BT.2100 (CICP 9) color primaries; convert pixels to one of \
                     these gamuts before encoding",
        })),
    }
}

#[cfg(feature = "jpeg-ultrahdr")]
fn uhdr_pixel_buf_from_vec(
    data: alloc::vec::Vec<u8>,
    width: u32,
    height: u32,
    layout: zenjpeg::ultrahdr::UhdrPixelFormat,
    primaries: zenjpeg::ultrahdr::UhdrColorGamut,
    transfer: zenjpeg::ultrahdr::UhdrColorTransfer,
) -> Result<zenjpeg::ultrahdr::UhdrRawImage> {
    let alpha = if layout.order().has_alpha_slot() {
        zenpixels::AlphaMode::Straight
    } else {
        zenpixels::AlphaMode::None
    };
    let color = zenpixels::ColorSpace::rgb(
        primaries,
        transfer,
        zenpixels::SignalRange::Full,
        alpha,
        None,
    );
    let fmt = zenpixels::PixelFormat::new(layout, color)
        .map_err(|e| at!(CodecError::InvalidInput(alloc::format!("{e}"))))?;
    zenpixels::PixelBuf::from_bytes(data, width, height, fmt)
        .map_err(|e| at!(CodecError::InvalidInput(alloc::format!("{e}"))))
}

/// Decode UltraHDR JPEG to linear f32 RGBA HDR pixels.
///
/// Encode linear f32 RGB pixels to UltraHDR JPEG.
///
/// Takes HDR content in linear f32 RGB and produces a backward-compatible
/// UltraHDR JPEG with embedded gain map.
#[cfg(feature = "jpeg-ultrahdr")]
pub(crate) fn encode_ultrahdr_rgb_f32(
    img: ImgRef<Rgb<f32>>,
    quality: Option<f32>,
    gainmap_quality: Option<f32>,
    metadata: Option<&Metadata>,
    codec_config: Option<&CodecConfig>,
    limits: Option<&Limits>,
    pulse: SharedPulse,
) -> Result<EncodeOutput> {
    use zenjpeg::ultrahdr::{GainMapConfig, UhdrColorTransfer, UhdrPixelFormat, encode_ultrahdr};

    let stop_token: &dyn enough::Stop = &pulse;
    let width = img.width() as u32;
    let height = img.height() as u32;

    // Enforce limits if provided.
    if let Some(limits) = limits {
        limits
            .check_dimensions(width, height)
            .map_err(|e| at!(CodecError::LimitExceeded(alloc::format!("{e}"))))?;
    }

    // Convert ImgRef<Rgb<f32>> to RawImage (RGBA f32)
    let (buf, _, _) = img.to_contiguous_buf();
    let alloc_size = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(16))
        .ok_or_else(|| at!(CodecError::Oom))?;
    let mut rgba_data: alloc::vec::Vec<u8> = alloc::vec::Vec::with_capacity(alloc_size);
    for px in buf.iter() {
        rgba_data.extend_from_slice(&px.r.to_le_bytes());
        rgba_data.extend_from_slice(&px.g.to_le_bytes());
        rgba_data.extend_from_slice(&px.b.to_le_bytes());
        rgba_data.extend_from_slice(&1.0f32.to_le_bytes()); // alpha = 1.0
    }

    let hdr = uhdr_pixel_buf_from_vec(
        rgba_data,
        width,
        height,
        UhdrPixelFormat::RGBAF32,
        uhdr_gamut_from_metadata(metadata)?,
        UhdrColorTransfer::Linear,
    )?;

    let enc = build_encoding(quality, None, codec_config);
    let gm_quality = gainmap_quality.unwrap_or(75.0);

    let jpeg_data = encode_ultrahdr(
        &hdr,
        &GainMapConfig::default(),
        enc.inner(),
        gm_quality,
        stop_token,
    )
    .map_err(|e| at!(map_zenjpeg_error(e)))?;

    Ok(EncodeOutput::new(jpeg_data, ImageFormat::Jpeg))
}

/// Encode linear f32 RGBA pixels to UltraHDR JPEG.
///
/// Takes HDR content in linear f32 RGBA and produces a backward-compatible
/// UltraHDR JPEG with embedded gain map. Alpha is discarded.
#[cfg(feature = "jpeg-ultrahdr")]
pub(crate) fn encode_ultrahdr_rgba_f32(
    img: ImgRef<Rgba<f32>>,
    quality: Option<f32>,
    gainmap_quality: Option<f32>,
    metadata: Option<&Metadata>,
    codec_config: Option<&CodecConfig>,
    limits: Option<&Limits>,
    pulse: SharedPulse,
) -> Result<EncodeOutput> {
    use zenjpeg::ultrahdr::{GainMapConfig, UhdrColorTransfer, UhdrPixelFormat, encode_ultrahdr};

    let stop_token: &dyn enough::Stop = &pulse;
    let width = img.width() as u32;
    let height = img.height() as u32;

    // Enforce limits if provided.
    if let Some(limits) = limits {
        limits
            .check_dimensions(width, height)
            .map_err(|e| at!(CodecError::LimitExceeded(alloc::format!("{e}"))))?;
    }

    // Convert ImgRef<Rgba<f32>> to RawImage (RGBA f32)
    let (buf, _, _) = img.to_contiguous_buf();
    let rgba_bytes: &[u8] = bytemuck::cast_slice(buf.as_ref());

    let hdr = uhdr_pixel_buf_from_vec(
        rgba_bytes.to_vec(),
        width,
        height,
        UhdrPixelFormat::RGBAF32,
        uhdr_gamut_from_metadata(metadata)?,
        UhdrColorTransfer::Linear,
    )?;

    let enc = build_encoding(quality, None, codec_config);
    let gm_quality = gainmap_quality.unwrap_or(75.0);

    let jpeg_data = encode_ultrahdr(
        &hdr,
        &GainMapConfig::default(),
        enc.inner(),
        gm_quality,
        stop_token,
    )
    .map_err(|e| at!(map_zenjpeg_error(e)))?;

    Ok(EncodeOutput::new(jpeg_data, ImageFormat::Jpeg))
}

/// Encode SDR pixels + precomputed gain map to UltraHDR JPEG.
#[cfg(feature = "jpeg-ultrahdr")]
#[allow(clippy::too_many_arguments)]
pub(crate) fn encode_with_precomputed_gainmap(
    sdr_pixels: &[u8],
    width: u32,
    height: u32,
    channels: u8,
    quality: Option<f32>,
    effort: Option<u32>,
    codec_config: Option<&CodecConfig>,
    gain_map_data: &[u8],
    gain_map_width: u32,
    gain_map_height: u32,
    gain_map_channels: u8,
    metadata: &zencodec::gainmap::GainMapMetadata,
    source_metadata: &zencodec::Metadata,
    limits: Option<&Limits>,
    pulse: SharedPulse,
) -> Result<EncodeOutput> {
    use enough::Stop as _;
    use zenjpeg::ultrahdr::{
        GainMapEncodingFormat, UhdrColorTransfer, UhdrPixelFormat, encode_with_gainmap_metadata,
    };

    pulse.check().map_err(|r| at!(CodecError::Stopped(r)))?;
    if let Some(lim) = limits {
        lim.check_dimensions(width, height)
            .map_err(|e| at!(CodecError::LimitExceeded(alloc::format!("{e}"))))?;
        lim.check_dimensions(gain_map_width, gain_map_height)
            .map_err(|e| at!(CodecError::LimitExceeded(alloc::format!("{e}"))))?;
    }

    let stop_token: &dyn enough::Stop = &pulse;
    let pixel_format = match channels {
        3 => UhdrPixelFormat::RGB8,
        4 => UhdrPixelFormat::RGBA8,
        _ => {
            return Err(at!(CodecError::InvalidInput(alloc::format!(
                "unsupported {channels} channels for gain map encode"
            ))));
        }
    };

    let sdr = uhdr_pixel_buf_from_vec(
        sdr_pixels.to_vec(),
        width,
        height,
        pixel_format,
        uhdr_gamut_from_metadata(Some(source_metadata))?,
        UhdrColorTransfer::Srgb,
    )?;

    let gain_map = zenjpeg::ultrahdr::GainMap {
        data: gain_map_data.to_vec(),
        width: gain_map_width,
        height: gain_map_height,
        channels: gain_map_channels,
    };

    let enc = build_encoding(quality, effort, codec_config);

    let out = encode_with_gainmap_metadata(
        &sdr,
        &gain_map,
        metadata,
        enc.inner(),
        quality.unwrap_or(75.0).min(85.0),
        GainMapEncodingFormat::Both,
        source_metadata,
        &zencodec::MetadataPolicy::PreserveExact,
        stop_token,
    )
    .map_err(|e| at!(map_zenjpeg_error(e)))?;

    Ok(EncodeOutput::new(out, ImageFormat::Jpeg))
}

#[cfg(test)]
mod progressive_probe_tests {
    use super::*;
    use crate::EncodeRequest;
    use crate::config::CodecConfig;
    use zenjpeg::encoder::{ChromaSubsampling, EncoderConfig};
    use zenpixels::{PixelFormat, PixelView};

    fn test_rgb8(w: u32, h: u32) -> alloc::vec::Vec<u8> {
        let mut buf = alloc::vec::Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                buf.push(((x.wrapping_mul(17)) ^ (y.wrapping_mul(31))) as u8);
                buf.push((x.wrapping_mul(7) + y.wrapping_mul(13)) as u8);
                buf.push(((x ^ y).wrapping_mul(23)) as u8);
            }
        }
        buf
    }

    #[test]
    fn jpeg_probe_reports_baseline_vs_progressive() {
        let (w, h) = (32u32, 32u32);
        let raw = test_rgb8(w, h);
        let fmt = PixelFormat::RGB8_SRGB;
        let px = PixelView::new(&raw, w, h, w as usize * 3, &fmt).unwrap();

        let baseline_cfg = CodecConfig::default().with_jpeg_encoder(
            EncoderConfig::ycbcr(85.0, ChromaSubsampling::Quarter).force_baseline(),
        );
        let baseline = EncodeRequest::new(ImageFormat::Jpeg)
            .with_codec_config(&baseline_cfg)
            .encode(px.clone())
            .unwrap()
            .into_vec();
        assert!(baseline.windows(2).any(|m| m == [0xFF, 0xC0]));
        assert!(!probe_with_limits(&baseline, None).unwrap().is_progressive);
        assert!(!crate::from_bytes(&baseline).unwrap().is_progressive);

        let progressive = EncodeRequest::new(ImageFormat::Jpeg)
            .with_quality(85.0)
            .with_effort(1)
            .encode(px)
            .unwrap()
            .into_vec();
        assert!(progressive.windows(2).any(|m| m == [0xFF, 0xC2]));
        assert!(
            probe_with_limits(&progressive, None)
                .unwrap()
                .is_progressive
        );
        assert!(crate::from_bytes(&progressive).unwrap().is_progressive);
    }
}

#[cfg(all(test, feature = "jpeg-ultrahdr"))]
mod ultrahdr_gamut_tests {
    use super::*;
    use zenjpeg::ultrahdr::UhdrColorGamut;

    fn meta_with_primaries(code: u8) -> Metadata {
        let mut m = Metadata::default();
        // PQ transfer + identity matrix; only color_primaries matters here.
        m.cicp = Some(zencodec::Cicp::new(code, 16, 0, true));
        m
    }

    /// zenpipe#40: the UltraHDR gamut follows CICP color primaries instead
    /// of a hardcoded BT.709.
    #[test]
    fn gamut_follows_cicp_primaries() {
        assert_eq!(
            uhdr_gamut_from_metadata(None).unwrap(),
            UhdrColorGamut::Bt709
        );
        assert_eq!(
            uhdr_gamut_from_metadata(Some(&Metadata::default())).unwrap(),
            UhdrColorGamut::Bt709,
            "no CICP defaults to BT.709"
        );
        assert_eq!(
            uhdr_gamut_from_metadata(Some(&meta_with_primaries(1))).unwrap(),
            UhdrColorGamut::Bt709
        );
        assert_eq!(
            uhdr_gamut_from_metadata(Some(&meta_with_primaries(2))).unwrap(),
            UhdrColorGamut::Bt709,
            "explicit 'unspecified' defaults to BT.709"
        );
        assert_eq!(
            uhdr_gamut_from_metadata(Some(&meta_with_primaries(9))).unwrap(),
            UhdrColorGamut::Bt2020
        );
        assert_eq!(
            uhdr_gamut_from_metadata(Some(&meta_with_primaries(12))).unwrap(),
            UhdrColorGamut::DisplayP3
        );
    }

    /// Explicit primaries outside the three UltraHDR gamuts must be an
    /// encode error, not a silent BT.709 fallback — BT.709 luma over other
    /// primaries computes wrong gain values.
    #[test]
    fn unsupported_primaries_is_an_error() {
        for code in [4u8, 5, 6, 7, 8, 10, 11, 22] {
            let err = uhdr_gamut_from_metadata(Some(&meta_with_primaries(code)));
            assert!(err.is_err(), "CICP primaries {code} must be rejected");
        }
    }
}

#[cfg(all(test, feature = "jpeg-ultrahdr"))]
mod metadata_retention_tests {
    use super::*;
    #[test]
    fn precomputed_gain_map_retains_rights_only_when_requested() {
        use zencodec::{MetadataPolicy, Orientation};
        use zenmeta::exif::{Exif, TextEncoding};
        let pixels: alloc::vec::Vec<u8> = (0..16 * 16 * 3)
            .map(|i| ((i * 37 + i / 7 * 53) % 256) as u8)
            .collect();
        let gain_map = crate::gainmap::GainMap {
            width: 4,
            height: 4,
            channels: 1,
            data: alloc::vec![128; 16],
        };
        let params = crate::gainmap::GainMapMetadata::sdr_to_hdr_stops(2.0).unwrap();
        let mut exif = Exif::new(TextEncoding::Ascii);
        exif.set_artist("PUBLIC-ARTIST");
        exif.set_orientation(Orientation::Rotate90);
        let meta = Metadata::none()
            .with_exif(zenmeta::exif::serialize(&exif))
            .with_orientation(Orientation::Rotate90)
            .with_xmp(b"PRIVATE-XMP".to_vec())
            .with_cicp(zencodec::Cicp::SRGB);
        for (policy, keep_artist) in [
            (MetadataPolicy::Web, true),
            (MetadataPolicy::ColorAndRotation, false),
        ] {
            let view =
                zenpixels::PixelView::new(&pixels, 16, 16, 48, &zenpixels::formats::RGB8_SRGB)
                    .unwrap();
            let output = crate::EncodeRequest::new(ImageFormat::Jpeg)
                .with_metadata(meta.clone())
                .with_metadata_policy(policy)
                .with_gain_map(crate::gainmap::GainMapSource::Precomputed {
                    gain_map: &gain_map,
                    metadata: &params,
                })
                .encode(view)
                .unwrap()
                .into_vec();
            assert!(!output.windows(11).any(|w| w == b"PRIVATE-XMP"));
            let info = probe_with_limits(&output, None).unwrap();
            assert_eq!(info.orientation, Orientation::Rotate90);
            assert_eq!(
                output.windows(13).any(|w| w == b"PUBLIC-ARTIST"),
                keep_artist
            );
            let (_, gm) = crate::DecodeRequest::new(&output)
                .decode_gain_map()
                .unwrap();
            assert!(gm.is_some());
        }
    }

    #[cfg(feature = "jpeg-ultrahdr")]
    #[test]
    fn ultrahdr_encode_preserves_stop_reason() {
        use enough::StopReason;

        struct FixedStop(StopReason);
        impl enough::Stop for FixedStop {
            fn check(&self) -> core::result::Result<(), StopReason> {
                Err(self.0)
            }
        }

        let hdr_rgb = alloc::vec![rgb::Rgb { r: 1.0f32, g: 0.5, b: 0.25 }; 16 * 16];
        let hdr_rgba = alloc::vec![
            rgb::Rgba {
                r: 1.0f32,
                g: 0.5,
                b: 0.25,
                a: 1.0
            };
            16 * 16
        ];
        let sdr = alloc::vec![128u8; 16 * 16 * 3];
        let gain_map = crate::gainmap::GainMap {
            width: 4,
            height: 4,
            channels: 1,
            data: alloc::vec![128; 16],
        };
        let params = crate::gainmap::GainMapMetadata::sdr_to_hdr_stops(2.0).unwrap();

        for reason in [StopReason::TimedOut, StopReason::Cancelled] {
            let pulse = SharedPulse::new(zencodec::how_far::StopOnly::new(FixedStop(reason)));

            let err = encode_ultrahdr_rgb_f32(
                imgref::Img::new(&hdr_rgb, 16, 16),
                Some(85.0),
                Some(75.0),
                None,
                None,
                None,
                pulse.clone(),
            )
            .unwrap_err();
            assert!(
                matches!(err.error(), CodecError::Stopped(r) if *r == reason),
                "encode_ultrahdr_rgb_f32 expected Stopped({reason:?}), got {err:?}"
            );

            let err = encode_ultrahdr_rgba_f32(
                imgref::Img::new(&hdr_rgba, 16, 16),
                Some(85.0),
                Some(75.0),
                None,
                None,
                None,
                pulse.clone(),
            )
            .unwrap_err();
            assert!(
                matches!(err.error(), CodecError::Stopped(r) if *r == reason),
                "encode_ultrahdr_rgba_f32 expected Stopped({reason:?}), got {err:?}"
            );

            let err = encode_with_precomputed_gainmap(
                &sdr,
                16,
                16,
                3,
                Some(85.0),
                None,
                None,
                &gain_map.data,
                gain_map.width,
                gain_map.height,
                gain_map.channels,
                &params,
                &Metadata::none(),
                None,
                pulse,
            )
            .unwrap_err();
            assert!(
                matches!(err.error(), CodecError::Stopped(r) if *r == reason),
                "encode_with_precomputed_gainmap expected Stopped({reason:?}), got {err:?}"
            );
        }
    }
}
