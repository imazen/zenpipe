//! RAW/DNG decode adapter -- delegates to zenraw via trait interface.

use alloc::borrow::Cow;

use crate::config::CodecConfig;
use crate::error::Result;
use crate::limits::to_resource_limits;
use crate::{CodecError, DecodeOutput, ImageInfo, Limits, SharedPulse};
use whereat::at;
use zencodec::decode::{Decode, DecodeJob as _, DecoderConfig as _};

/// The ImageFormat for DNG files, re-exported from zenraw.
pub(crate) fn dng_format() -> zencodec::ImageFormat {
    zencodec::ImageFormat::Custom(&zenraw::DNG_FORMAT)
}

/// The ImageFormat for generic RAW files, re-exported from zenraw.
pub(crate) fn raw_format() -> zencodec::ImageFormat {
    zencodec::ImageFormat::Custom(&zenraw::RAW_FORMAT)
}

/// Detect the specific RAW format (DNG vs generic RAW).
pub(crate) fn detect_raw_format(data: &[u8]) -> Option<zencodec::ImageFormat> {
    if !zenraw::is_raw_file(data) {
        return None;
    }
    // zenraw classifies into specific sub-formats
    let classified = zenraw::classify(data);
    match classified {
        zenraw::FileFormat::Dng | zenraw::FileFormat::AppleDng => Some(dng_format()),
        // zenraw accepts any TIFF header as a candidate. Auto-dispatch needs
        // the shared registry's more specific RAW signature; otherwise enabling
        // RAW steals ordinary TIFF images from the TIFF decoder.
        zenraw::FileFormat::TiffRaw
            if !(zencodec::ImageFormat::Raw.definition().unwrap().detect)(data) =>
        {
            None
        }
        _ if classified.is_raw() => Some(raw_format()),
        _ => None,
    }
}

/// Build a RawDecoderConfig, optionally applying codec config overrides.
fn build_raw_decoder(codec_config: Option<&CodecConfig>) -> zenraw::RawDecoderConfig {
    let mut config = zenraw::RawDecoderConfig::new();
    if let Some(cfg) = codec_config.and_then(|c| c.raw_decoder.as_ref()) {
        config = zenraw::RawDecoderConfig::from_config(cfg.as_ref().clone());
    }
    config
}

/// Map a zenraw error to a CodecError.
fn map_err(
    format: zencodec::ImageFormat,
    e: impl core::error::Error + Send + Sync + 'static,
) -> whereat::At<CodecError> {
    at!(CodecError::from_codec(format, e))
}

/// Probe RAW/DNG metadata without decoding pixels.
pub(crate) fn probe(data: &[u8], limits: Option<&Limits>) -> Result<ImageInfo> {
    let format = detect_raw_format(data).unwrap_or_else(raw_format);
    let dec = build_raw_decoder(None);
    let mut job = dec.job();
    if let Some(lim) = limits {
        job = job.with_limits(to_resource_limits(lim));
    }
    job.probe(data).map_err(|e| map_err(format, e))
}

/// Decode RAW/DNG to pixels.
pub(crate) fn decode(
    data: &[u8],
    codec_config: Option<&CodecConfig>,
    limits: Option<&Limits>,
    pulse: SharedPulse,
    orientation: zencodec::OrientationHint,
) -> Result<DecodeOutput> {
    let format = detect_raw_format(data).unwrap_or_else(raw_format);
    let dec = build_raw_decoder(codec_config);
    let mut job = dec.job().with_orientation(orientation);
    if let Some(lim) = limits {
        job = job.with_limits(to_resource_limits(lim));
    }
    job = job.with_pulse(pulse);
    job.decoder(Cow::Borrowed(data), &[])
        .map_err(|e| map_err(format, e))?
        .decode()
        .map_err(|e| map_err(format, e))
}

/// Extract the embedded JPEG preview from a DNG/TIFF RAW file.
///
/// DNG files commonly contain a reduced-resolution JPEG preview in IFD0.
/// Apple ProRAW files embed a full-resolution sRGB JPEG rendered by the
/// camera pipeline.
///
/// Returns the raw JPEG bytes, or `None` if no preview is found.
#[cfg(feature = "raw-decode-exif")]
pub(crate) fn extract_preview(data: &[u8]) -> Option<alloc::vec::Vec<u8>> {
    zenraw::exif::extract_dng_preview(data)
}

/// Read structured EXIF and DNG metadata from a RAW file using zenraw.
///
/// This returns zenraw's own `ExifMetadata` which includes DNG-specific
/// fields (color matrices, white balance, calibration illuminants).
#[cfg(feature = "raw-decode-exif")]
pub(crate) fn read_raw_metadata(data: &[u8]) -> Option<zenraw::exif::ExifMetadata> {
    zenraw::exif::read_metadata(data)
}

/// Extract an ISO 21496-1 gain map from a DNG/RAW file.
///
/// Apple APPLEDNG files (iPhone ProRAW) embed a preview JPEG that may contain
/// an HDR gain map via MPF (Multi-Picture Format), the same structure used by
/// UltraHDR JPEGs. This function extracts the gain map JPEG, decodes it to
/// pixels, and converts the XMP metadata to [`crate::gainmap::GainMapMetadata`].
///
/// Returns `None` if:
/// - The file is not an Apple DNG with a gain map
///
/// Embedded JPEG errors, including cancellation and limits, take precedence
/// over gain-map metadata errors.
#[cfg(feature = "raw-decode-gainmap")]
pub(crate) fn extract_gainmap(
    data: &[u8],
    limits: Option<&Limits>,
    pulse: SharedPulse,
) -> Result<Option<crate::gainmap::DecodedGainMap>> {
    use crate::gainmap::{DecodedGainMap, GainMap};

    let Some(gm_info) = zenraw::apple::extract_gain_map(data) else {
        return Ok(None);
    };

    let gm_output = decode_gainmap_jpeg(&gm_info.jpeg_data, limits, pulse)?;
    let gm_rgb8 = zenpixels_convert::PixelPlan::convert(
        &gm_output.pixels(),
        &zenpixels::PixelFormat::RGB8_SRGB,
        &zenpixels_convert::ConvertPolicy::codec_fit()
            .with_alpha(zenpixels_convert::AlphaPolicy::DiscardUnchecked)
            .with_accelerators(crate::DEFAULT_ACCELERATORS),
    )
    .map_err(|e| {
        at!(CodecError::InvalidInput(alloc::format!(
            "converting gain map to RGB8: {e}"
        )))
    })?;
    let gm_w = gm_rgb8.width();
    let gm_h = gm_rgb8.height();

    // Collapse to single-channel when provably achromatic. `compact_to_buf`
    // runs the R==G==B analysis AND bit-exact byte selection in one call.
    // The source is RGB8 — no alpha lane, already 8-bit — so chroma is the
    // only axis of the report that can fire here.
    let (gm_data, channels) =
        match zenpixels_convert::compact_to_buf(&gm_rgb8.as_view()).map_err(|e| {
            at!(CodecError::InvalidInput(alloc::format!(
                "compacting gain map: {e}"
            )))
        })? {
            Some(reduced) => {
                let channels = reduced.format().layout().channels() as u8;
                let bytes = reduced
                    .as_view()
                    .to_contiguous_bytes()
                    .map_err(|e| at!(CodecError::InvalidInput(alloc::format!("{e}"))))?
                    .into_owned();
                (bytes, channels)
            }
            None => (
                gm_rgb8
                    .as_view()
                    .to_contiguous_bytes()
                    .map_err(|e| at!(CodecError::InvalidInput(alloc::format!("{e}"))))?
                    .into_owned(),
                3u8,
            ),
        };

    let (metadata, base_is_hdr) = checked_gainmap_metadata(&gm_info)?;

    // Determine source format: AMPF files start with JPEG SOI but are
    // handled here for gain map extraction. Use the RAW format if detected,
    // otherwise fall back to JPEG (for AMPF) or DNG.
    let format = detect_raw_format(data).unwrap_or_else(|| {
        if data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8 {
            zencodec::ImageFormat::Jpeg
        } else {
            dng_format()
        }
    });

    Ok(Some(DecodedGainMap {
        gain_map: GainMap {
            data: gm_data,
            width: gm_w,
            height: gm_h,
            channels,
        },
        metadata,
        base_is_hdr,
        source_format: format,
    }))
}

#[cfg(feature = "raw-decode-gainmap")]
fn checked_gainmap_metadata(
    info: &zenraw::apple::GainMapInfo,
) -> Result<(crate::gainmap::GainMapMetadata, bool)> {
    use zenmeta::gainmap::{IsoGainMapChannel, IsoGainMapRecord};
    use zenpixels::GainMapDirection;

    let mut record = IsoGainMapRecord::default();
    let mut channel = IsoGainMapChannel::default();
    // HDRToneMap provides scalar log2 gain and headroom fields. HDRGainMap
    // supplies a legacy headroom in stops when neither ISO field is present.
    if let Some(max) = info.gain_map_max.or(info.alternate_headroom) {
        channel.max = max;
        channel.min = info.gain_map_min.unwrap_or(channel.min);
        channel.gamma = info.gamma.unwrap_or(channel.gamma);
        channel.base_offset = info.offset_sdr.unwrap_or(channel.base_offset);
        channel.alternate_offset = info.offset_hdr.unwrap_or(channel.alternate_offset);
        record.base_hdr_headroom = info.base_headroom.unwrap_or(0.0);
        record.alternate_hdr_headroom = info.alternate_headroom.unwrap_or(max);
    } else if let Some(headroom) = info.headroom {
        channel.max = headroom;
        record.alternate_hdr_headroom = headroom;
    } else {
        return Err(at!(CodecError::InvalidInput(
            "RAW gain map is missing rendering parameters".into(),
        )));
    }

    record.channels = [channel; 3];
    let base_is_hdr = info.base_rendition_is_hdr.unwrap_or(false);
    record.backward_direction = base_is_hdr;
    let metadata = record.to_metadata().map_err(|e| {
        at!(CodecError::InvalidInput(alloc::format!(
            "RAW gain-map metadata: {e}"
        )))
    })?;

    // Zenmeta may project an input to the nearest wire fraction. RAW decode
    // requires numerical equality with the parsed values before using it.
    let projected = metadata.channel(0);
    for (field, input, decoded) in [
        (
            "BaseHeadroom",
            record.base_hdr_headroom,
            metadata.base_hdr_headroom().to_f64(),
        ),
        (
            "AlternateHeadroom",
            record.alternate_hdr_headroom,
            metadata.alternate_hdr_headroom().to_f64(),
        ),
        (
            "GainMapMin",
            channel.min,
            projected.min_gain_stops().to_f64(),
        ),
        (
            "GainMapMax",
            channel.max,
            projected.max_gain_stops().to_f64(),
        ),
        ("Gamma", channel.gamma, projected.gamma().to_f64()),
        (
            "OffsetSDR",
            channel.base_offset,
            projected.base_offset().to_f64(),
        ),
        (
            "OffsetHDR",
            channel.alternate_offset,
            projected.alternate_offset().to_f64(),
        ),
    ] {
        if input != decoded {
            return Err(at!(CodecError::InvalidInput(alloc::format!(
                "RAW gain-map {field} cannot be represented exactly"
            ))));
        }
    }
    let expected = if base_is_hdr {
        GainMapDirection::Reverse
    } else {
        GainMapDirection::Forward
    };
    if metadata.direction() != Some(expected) {
        return Err(at!(CodecError::InvalidInput(
            "RAW gain-map BaseRenditionIsHDR conflicts with headroom order".into(),
        )));
    }
    Ok((metadata, base_is_hdr))
}

#[cfg(feature = "raw-decode-gainmap")]
fn decode_gainmap_jpeg(
    data: &[u8],
    limits: Option<&Limits>,
    pulse: SharedPulse,
) -> Result<DecodeOutput> {
    crate::codecs::jpeg::decode(
        data,
        None,
        limits,
        pulse,
        // Gain coefficients use the JPEG sample values directly.
        Some(zencodec::decode::DecodePolicy::none().with_allow_icc(false)),
        zencodec::gainmap::GainMapRender::BaseOnly,
        zencodec::OrientationHint::Preserve,
    )
}

#[cfg(all(test, feature = "raw-decode-gainmap"))]
mod gainmap_controls {
    use super::*;
    use crate::DecodeRequest;
    use alloc::vec::Vec;
    use zenjpeg::container::{MpImageType, mpf, xmp};
    use zenpixels::{GainMapColorSpace, GainMapDirection};

    fn neutral_jpeg() -> Vec<u8> {
        solid_jpeg([128; 3])
    }

    fn solid_jpeg(rgb: [u8; 3]) -> Vec<u8> {
        let pixels = rgb.repeat(16);
        let view =
            zenpixels::PixelView::new(&pixels, 4, 4, 12, &zenpixels::formats::RGB8_SRGB).unwrap();
        crate::EncodeRequest::new(zencodec::ImageFormat::Jpeg)
            .encode(view)
            .unwrap()
            .into_vec()
    }

    fn apple_mpf(base: &[u8], gain: &[u8], attributes: Option<&str>) -> Vec<u8> {
        let gain = match attributes {
            Some(attributes) => {
                let xml = alloc::format!(
                    r#"<x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description xmlns:HDRToneMap="http://ns.apple.com/HDRToneMap/1.0/" xmlns:HDRGainMap="http://ns.apple.com/HDRGainMap/1.0/" {attributes}/></rdf:RDF></x:xmpmeta>"#,
                );
                [&gain[..2], &xmp::create_xmp_app1_marker(&xml), &gain[2..]].concat()
            }
            None => gain.to_vec(),
        };
        let entries = [(MpImageType::Undefined, gain.len())];
        let header_len = mpf::create_mpf_header_typed(base.len(), &entries, Some(2)).len();
        let header = mpf::create_mpf_header_typed(base.len() + header_len, &entries, Some(2));
        let bytes = [&base[..2], &header, &base[2..], &gain].concat();
        assert_eq!(
            zenraw::apple::extract_gain_map(&bytes).unwrap().jpeg_data,
            gain
        );
        bytes
    }

    #[test]
    fn embedded_jpeg_keeps_timeout_and_limits() {
        let bytes = neutral_jpeg();
        let output = decode_gainmap_jpeg(&bytes, None, SharedPulse::default()).unwrap();
        assert_eq!((output.width(), output.height()), (4, 4));
        struct Timeout;
        impl zencodec::how_far::Stop for Timeout {
            fn check(&self) -> core::result::Result<(), zencodec::how_far::StopReason> {
                Err(zencodec::how_far::StopReason::TimedOut)
            }
        }
        let error = decode_gainmap_jpeg(
            &bytes,
            None,
            SharedPulse::new(zencodec::how_far::StopOnly::new(Timeout)),
        )
        .unwrap_err();
        assert!(
            matches!(
                error.error(),
                CodecError::Stopped(zencodec::how_far::StopReason::TimedOut)
            ),
            "{error:?}"
        );
        assert!(
            decode_gainmap_jpeg(
                &bytes,
                Some(&Limits::none().with_max_pixels(1)),
                SharedPulse::default()
            )
            .is_err()
        );
        assert!(decode_gainmap_jpeg(b"invalid JPEG", None, SharedPulse::default()).is_err());
    }

    #[test]
    fn apple_mpf_iso_preserves_all_effective_values_exactly() {
        let jpeg = neutral_jpeg();
        let bytes = apple_mpf(
            &jpeg,
            &jpeg,
            Some(concat!(
                r#"HDRToneMap:BaseHeadroom="0.5" HDRToneMap:AlternateHeadroom="3" "#,
                r#"HDRToneMap:GainMapMin="-0.25" HDRToneMap:GainMapMax="2" "#,
                r#"HDRToneMap:Gamma="1.00000001490116119384765625" "#,
                r#"HDRToneMap:OffsetSDR="0.03125" HDRToneMap:OffsetHDR="0.0625" "#,
                r#"HDRToneMap:BaseRenditionIsHDR="False""#,
            )),
        );
        let (_, map) = DecodeRequest::new(&bytes).decode_gain_map().unwrap();
        let map = map.unwrap();
        assert_eq!(map.source_format, zencodec::ImageFormat::Jpeg);
        assert!(!map.base_is_hdr);
        assert_eq!(map.metadata.direction(), Some(GainMapDirection::Forward));
        assert_eq!(map.metadata.application_space(), GainMapColorSpace::Base);
        assert!(!map.metadata.channels().is_multichannel());
        assert_eq!(map.metadata.base_hdr_headroom().to_f64(), 0.5);
        assert_eq!(map.metadata.alternate_hdr_headroom().to_f64(), 3.0);
        let channel = map.metadata.channel(0);
        assert_eq!(channel.min_gain_stops().to_f64(), -0.25);
        assert_eq!(channel.max_gain_stops().to_f64(), 2.0);
        assert_eq!(channel.gamma().numerator, 67_108_865);
        assert_eq!(channel.gamma().denominator.get(), 67_108_864);
        assert_eq!(channel.base_offset().to_f64(), 1.0 / 32.0);
        assert_eq!(channel.alternate_offset().to_f64(), 1.0 / 16.0);
        assert_eq!(
            (
                map.gain_map.width,
                map.gain_map.height,
                map.gain_map.channels
            ),
            (4, 4, 1)
        );
        assert_eq!(map.gain_map.data, [128; 16]);
    }

    #[test]
    fn apple_mpf_preserves_legacy_and_iso_defaults_and_reverse_direction() {
        let jpeg = neutral_jpeg();
        for fields in [
            r#"HDRGainMap:HDRGainMapHeadroom="2.5" HDRToneMap:Gamma="0""#,
            r#"HDRToneMap:GainMapMax="2.5" HDRToneMap:BaseHeadroom="-0""#,
            r#"HDRToneMap:AlternateHeadroom="2.5""#,
        ] {
            let bytes = apple_mpf(&jpeg, &jpeg, Some(fields));
            let (_, map) = DecodeRequest::new(&bytes).decode_gain_map().unwrap();
            let map = map.unwrap();
            assert!(!map.base_is_hdr);
            assert_eq!(map.metadata.direction(), Some(GainMapDirection::Forward));
            assert_eq!(map.metadata.base_hdr_headroom().to_f64(), 0.0);
            assert_eq!(map.metadata.alternate_hdr_headroom().to_f64(), 2.5);
            assert!(!map.metadata.channels().is_multichannel());
            let channel = map.metadata.channel(0);
            assert_eq!(channel.min_gain_stops().to_f64(), 0.0);
            assert_eq!(channel.max_gain_stops().to_f64(), 2.5);
            assert_eq!(channel.gamma().to_f64(), 1.0);
            for offset in [channel.base_offset(), channel.alternate_offset()] {
                assert_eq!((offset.numerator, offset.denominator.get()), (1, 64));
            }
        }

        let reverse = apple_mpf(
            &jpeg,
            &jpeg,
            Some(concat!(
                r#"HDRToneMap:BaseHeadroom="3" HDRToneMap:AlternateHeadroom="1" "#,
                r#"HDRToneMap:BaseRenditionIsHDR="True" "#,
                r#"HDRToneMap:OffsetSDR="0.03125" HDRToneMap:OffsetHDR="0.0625""#,
            )),
        );
        let (_, map) = DecodeRequest::new(&reverse).decode_gain_map().unwrap();
        let map = map.unwrap();
        assert!(map.base_is_hdr);
        assert_eq!(map.metadata.direction(), Some(GainMapDirection::Reverse));
        assert_eq!(map.metadata.backward_direction(), Some(true));
        let channel = map.metadata.channel(0);
        assert_eq!(channel.base_offset().to_f64(), 1.0 / 32.0);
        assert_eq!(channel.alternate_offset().to_f64(), 1.0 / 16.0);
    }

    #[test]
    fn apple_mpf_keeps_scalar_metadata_with_rgb_gain_pixels() {
        let base = neutral_jpeg();
        let color = solid_jpeg([220, 90, 30]);
        let bytes = apple_mpf(&base, &color, Some(r#"HDRToneMap:GainMapMax="2""#));
        let (_, map) = DecodeRequest::new(&bytes).decode_gain_map().unwrap();
        let map = map.unwrap();
        assert_eq!(map.gain_map.channels, 3);
        assert_eq!(map.gain_map.data.len(), 48);
        assert!(
            map.gain_map
                .data
                .as_chunks::<3>()
                .0
                .iter()
                .all(|pixel| pixel[0] > pixel[1] && pixel[1] > pixel[2])
        );
        assert!(!map.metadata.channels().is_multichannel());
        assert_eq!(map.metadata.channel(2).max_gain_stops().to_f64(), 2.0);
    }

    #[test]
    fn apple_mpf_rejects_bad_metadata_only_for_explicit_gain_map_decode() {
        let jpeg = neutral_jpeg();
        let (base, no_map) = DecodeRequest::new(&jpeg).decode_gain_map().unwrap();
        assert!(no_map.is_none());
        for (fields, reason) in [
            (None, "missing rendering parameters"),
            (
                Some(r#"HDRToneMap:Gamma="1""#),
                "missing rendering parameters",
            ),
            (
                Some(r#"HDRGainMap:HDRGainMapHeadroom="0""#),
                "rendering headroom",
            ),
            (
                Some(r#"HDRToneMap:GainMapMax="2" HDRToneMap:Gamma="0""#),
                "invalid gamma",
            ),
            (
                Some(r#"HDRToneMap:GainMapMax="2" HDRToneMap:OffsetSDR="NaN""#),
                "base_offset",
            ),
            (
                Some(r#"HDRToneMap:GainMapMax="2" HDRToneMap:Gamma="1.0000000000000002""#),
                "Gamma cannot be represented exactly",
            ),
            (
                Some(r#"HDRToneMap:GainMapMax="2" HDRToneMap:AlternateHeadroom="4294967296""#),
                "alternate_hdr_headroom",
            ),
            (
                Some(r#"HDRToneMap:GainMapMax="2" HDRToneMap:BaseRenditionIsHDR="True""#),
                "backward_direction",
            ),
            (
                Some(
                    r#"HDRToneMap:BaseHeadroom="3" HDRToneMap:AlternateHeadroom="1" HDRToneMap:BaseRenditionIsHDR="False""#,
                ),
                "BaseRenditionIsHDR",
            ),
            (
                Some(r#"HDRToneMap:BaseHeadroom="3" HDRToneMap:AlternateHeadroom="1""#),
                "BaseRenditionIsHDR",
            ),
        ] {
            let bytes = apple_mpf(&jpeg, &jpeg, fields);
            let error = DecodeRequest::new(&bytes).decode_gain_map().unwrap_err();
            assert!(
                matches!(error.error(), CodecError::InvalidInput(message) if message.contains(reason)),
                "{fields:?}: expected {reason:?}, got {error:?}"
            );
            let ordinary = DecodeRequest::new(&bytes).decode_full_frame().unwrap();
            assert_eq!(ordinary.info().orientation, base.info().orientation);
            for y in 0..base.height() {
                assert_eq!(ordinary.pixels().row(y), base.pixels().row(y));
            }
        }
    }

    #[test]
    fn apple_mpf_embedded_jpeg_failures_precede_missing_parameters() {
        let jpeg = neutral_jpeg();
        let truncated = [0xff, 0xd8, 0xff, 0xd9];
        let bytes = apple_mpf(&jpeg, &truncated, None);
        let error = DecodeRequest::new(&bytes).decode_gain_map().unwrap_err();
        assert!(
            matches!(
                error.error(),
                CodecError::Codec {
                    format: zencodec::ImageFormat::Jpeg,
                    ..
                }
            ),
            "{error:?}"
        );
    }
}
