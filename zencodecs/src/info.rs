//! Image metadata probing without full decode.

pub use zencodec::ImageInfo;

use crate::error::Result;
use crate::macros::dispatch_format;
use crate::{AllowedFormats, CodecError, ImageFormat};
use whereat::at;

/// Detect image format from magic bytes using the common format registry.
///
/// RAW/DNG detection is attempted before common formats for TIFF-based files,
/// since DNG files share TIFF magic bytes but should be dispatched to the
/// RAW decoder, not the TIFF handler.
pub(crate) fn detect_format(data: &[u8]) -> Option<ImageFormat> {
    // Try RAW/DNG before common formats — DNG shares TIFF magic bytes,
    // and we want the more specific RAW match to take priority.
    #[cfg(feature = "raw-decode")]
    if let Some(fmt) = crate::codecs::raw::detect_raw_format(data) {
        return Some(fmt);
    }
    // PDF (`%PDF-`) is an unambiguous signature and is not in the common
    // registry, so check it before the common formats.
    #[cfg(feature = "pdf-decode")]
    if crate::codecs::pdf::detect_pdf(data) {
        return Some(crate::codecs::pdf::pdf_format());
    }
    // Try common formats (JPEG, PNG, GIF, WebP, TIFF, JP2, etc.)
    if let Some(fmt) = zencodec::ImageFormatRegistry::common().detect(data) {
        // zencodec's common registry detects SVG as the built-in
        // `ImageFormat::Svg`; zensvg (and every svg arm in this crate) keys on
        // zensvg's own Custom definition, so normalize to it once svg is wired.
        #[cfg(feature = "svg")]
        if fmt == ImageFormat::Svg {
            return Some(zensvg::svg_format());
        }
        return Some(fmt);
    }
    // SVG detection is last — it scans for `<svg` in up to 1024 bytes,
    // and SVGZ shares gzip magic with non-image gzip files.
    #[cfg(feature = "svg")]
    if crate::codecs::svg::detect_svg(data) {
        return Some(zensvg::svg_format());
    }
    None
}

/// Probe image metadata without decoding pixels.
///
/// Uses format auto-detection and dispatches to the appropriate codec's probe.
/// All compiled-in codecs are attempted.
pub fn from_bytes(data: &[u8]) -> Result<ImageInfo> {
    from_bytes_with_registry(data, &AllowedFormats::all())
}

/// Probe image metadata with a specific registry.
///
/// Only formats enabled in the registry will be attempted.
pub fn from_bytes_with_registry(data: &[u8], registry: &AllowedFormats) -> Result<ImageInfo> {
    let format = detect_format(data).ok_or_else(|| at!(CodecError::UnrecognizedFormat))?;

    if !registry.can_decode(format) {
        return Err(at!(CodecError::DisabledFormat(format)));
    }

    probe_format_full(data, format)
}

/// Probe with a known format (skips auto-detection).
pub fn from_bytes_format(data: &[u8], format: ImageFormat) -> Result<ImageInfo> {
    probe_format_full(data, format)
}

/// Probe format — used by DecodeRequest::probe().
pub(crate) fn probe_format(
    data: &[u8],
    format: ImageFormat,
    limits: Option<&crate::Limits>,
) -> Result<ImageInfo> {
    probe_format_limited(data, format, limits)
}

/// Compute actual decode output dimensions for an image.
///
/// Unlike [`from_bytes`] which returns stored file dimensions, this applies
/// codec-specific config transforms (JPEG DctScale, auto_orient) to predict
/// what [`DecodeRequest::decode`](crate::DecodeRequest::decode) will actually produce.
///
/// For codecs without dimension transforms, this is equivalent to `from_bytes`.
pub fn decode_info(data: &[u8]) -> Result<ImageInfo> {
    decode_info_with_config(data, None)
}

/// Compute actual decode output dimensions with codec-specific config.
pub fn decode_info_with_config(
    data: &[u8],
    codec_config: Option<&crate::config::CodecConfig>,
) -> Result<ImageInfo> {
    let format = detect_format(data).ok_or_else(|| at!(CodecError::UnrecognizedFormat))?;
    decode_info_format(data, format, codec_config)
}

/// Compute actual decode output dimensions for a known format.
fn decode_info_format(
    data: &[u8],
    format: ImageFormat,
    codec_config: Option<&crate::config::CodecConfig>,
) -> Result<ImageInfo> {
    #[cfg(not(any(feature = "jpeg", feature = "jxl-decode")))]
    let _ = codec_config;
    match format {
        // JPEG needs codec support for DctScale dimension transforms
        #[cfg(feature = "jpeg")]
        ImageFormat::Jpeg => {
            if data.len() > PROBE_CAP {
                if let Ok(info) = crate::codecs::jpeg::decode_info(&data[..PROBE_CAP], codec_config)
                {
                    return Ok(info);
                }
                // Capped probe failed -- retry with full data and warn
                let mut info = crate::codecs::jpeg::decode_info(data, codec_config)?;
                info.warnings.push(alloc::format!(
                    "metadata located beyond {}KB fast-probe cap; required full scan",
                    PROBE_CAP / 1024
                ));
                return Ok(info);
            }
            crate::codecs::jpeg::decode_info(data, codec_config)
        }

        #[cfg(feature = "jxl-decode")]
        ImageFormat::Jxl => probe_jxl_with_config(data, codec_config, None),

        // Other codecs: decode_info == probe (no dimension transforms)
        _ => probe_format_full(data, format),
    }
}

/// Maximum bytes to pass to codec probes on the initial attempt.
///
/// Codec probes only need file headers and metadata markers, not pixel data.
/// Capping the input avoids scanning megabytes of entropy-coded data in large
/// files. If the probe fails with capped data (e.g., a JPEG with a very large
/// ICC profile pushing SOF past the cap), we retry with the full data.
///
/// Per-format header sizes (typical):
/// - PNG: IHDR at byte 8, iCCP/tEXt before IDAT -- usually <10KB
/// - GIF: header is 13 bytes, global color table <1KB
/// - WebP: VP8X at byte 12, metadata chunks -- usually <10KB
/// - JPEG: all metadata markers before SOS -- usually <100KB, rarely >256KB
/// - AVIF: ftyp+meta boxes -- usually <20KB
/// - JXL: frame header -- usually <4KB
///
/// 256KB handles >99.9% of real-world files on the first attempt.
pub(crate) const PROBE_CAP: usize = 256 * 1024;

/// Dispatch to format-specific codec probe.
///
/// Tries with capped input first to avoid scanning pixel data in large files.
/// Falls back to full data if the capped probe fails.
fn probe_format_full(data: &[u8], format: ImageFormat) -> Result<ImageInfo> {
    probe_format_limited(data, format, None)
}

fn probe_format_limited(
    data: &[u8],
    format: ImageFormat,
    limits: Option<&crate::Limits>,
) -> Result<ImageInfo> {
    if let Some(lim) = limits {
        lim.check_input_size(data.len() as u64)
            .map_err(|e| at!(CodecError::LimitExceeded(alloc::format!("{e}"))))?;
    }
    #[cfg(feature = "jxl-decode")]
    if format == ImageFormat::Jxl {
        // The JXL adapter owns its prefix retry and checks the whole input.
        let info = probe_codec(data, format, limits)?;
        if let Some(lim) = limits {
            lim.check_image_info(&info)
                .map_err(|e| at!(CodecError::LimitExceeded(alloc::format!("{e}"))))?;
        }
        return Ok(info);
    }
    let info = if data.len() > PROBE_CAP {
        if let Ok(info) = probe_codec(&data[..PROBE_CAP], format, limits) {
            info
        } else {
            // Capped probe failed -- retry with full data and warn
            let mut info = probe_codec(data, format, limits)?;
            info.warnings.push(alloc::format!(
                "metadata located beyond {}KB fast-probe cap; required full scan",
                PROBE_CAP / 1024
            ));
            info
        }
    } else {
        probe_codec(data, format, limits)?
    };
    if let Some(lim) = limits {
        lim.check_image_info(&info)
            .map_err(|e| at!(CodecError::LimitExceeded(alloc::format!("{e}"))))?;
    }
    Ok(info)
}

#[cfg(feature = "jxl-decode")]
fn probe_jxl_with_config(
    data: &[u8],
    codec_config: Option<&crate::config::CodecConfig>,
    limits: Option<&crate::Limits>,
) -> Result<ImageInfo> {
    probe_jxl(&crate::dyn_dispatch::DecodeParams {
        data,
        codec_config,
        limits,
        pulse: crate::SharedPulse::default(),
        preferred: &[],
        decode_policy: None,
        extract_gain_map: false,
        orientation: zencodec::OrientationHint::Preserve,
        gain_map_render: zencodec::decode::GainMapRender::BaseOnly,
    })
}

#[cfg(feature = "jxl-decode")]
pub(crate) fn probe_jxl(params: &crate::dyn_dispatch::DecodeParams<'_>) -> Result<ImageInfo> {
    let mut info = crate::codecs::jxl_dec::probe(params)?;
    finalize_gain_map_presence(&mut info);
    Ok(info)
}

/// Set gain map presence based on format capabilities.
///
/// Called after codec-specific probe to fill in `ImageInfo.gain_map` when
/// the underlying codec doesn't populate it. Also keeps
/// `supplements.gain_map` in sync.
fn finalize_gain_map_presence(info: &mut ImageInfo) {
    // If the codec already set a non-Unknown value, respect it
    if !info.gain_map.is_unknown() {
        // Sync supplements flag with the resolved gain_map state
        info.supplements.gain_map = info.gain_map.is_present();
        return;
    }

    match info.format {
        // Formats that never contain gain maps
        ImageFormat::Png
        | ImageFormat::WebP
        | ImageFormat::Gif
        | ImageFormat::Bmp
        | ImageFormat::Pnm
        | ImageFormat::Farbfeld
        | ImageFormat::Qoi
        | ImageFormat::Tga
        | ImageFormat::Hdr
        | ImageFormat::Tiff => {
            info.gain_map = zencodec::gainmap::GainMapPresence::Absent;
            info.supplements.gain_map = false;
        }
        // JPEG 2000 never contains gain maps
        ImageFormat::Jp2 => {
            info.gain_map = zencodec::gainmap::GainMapPresence::Absent;
            info.supplements.gain_map = false;
        }
        // Formats that CAN contain gain maps — leave Unknown until decode
        // (JPEG, AVIF, JXL, RAW need full decode or deeper parsing)
        _ => {}
    }
}

/// Dispatch to the format-specific codec probe (requires codec feature).
fn probe_codec(
    data: &[u8],
    format: ImageFormat,
    limits: Option<&crate::Limits>,
) -> Result<ImageInfo> {
    let _ = limits;
    let mut info = dispatch_format! {
        format, unsupported = return Err(at!(CodecError::UnsupportedFormat(format)));
        Jpeg => "jpeg" => crate::codecs::jpeg::probe_with_limits(data, limits)?,
        WebP => "webp" => crate::codecs::webp::probe(data, limits)?,
        Gif => "gif" => crate::codecs::gif::probe(data, limits)?,
        Png => "png" => crate::codecs::png::probe(data, limits)?,
        Avif => "avif-decode" => crate::codecs::avif_dec::probe_with_threading(
            data,
            limits.map_or(zencodec::ThreadingPolicy::Parallel, |l| l.threading()),
            true,
        )?,
        Jxl => "jxl-decode" => probe_jxl_with_config(data, None, limits)?,
        Heic => "heic-decode" => crate::codecs::heic::probe(data, limits)?,
        Pnm => "bitmaps" => crate::codecs::pnm::probe(data, limits)?,
        Bmp => "bitmaps-bmp" => crate::codecs::bmp::probe(data, limits)?,
        Farbfeld => "bitmaps" => crate::codecs::farbfeld::probe(data, limits)?,
        Tiff => "tiff" => crate::codecs::tiff::probe(data, limits)?,
        Qoi => "bitmaps-qoi" => crate::codecs::qoi::probe(data, limits)?,
        Tga => "bitmaps-tga" => crate::codecs::tga::probe(data, limits)?,
        Hdr => "bitmaps-hdr" => crate::codecs::hdr::probe(data, limits)?;
        // RAW/DNG: built-in ImageFormat::Raw and zenraw Custom definitions
        #[cfg(feature = "raw-decode")]
        ImageFormat::Raw => crate::codecs::raw::probe(data, limits)?,
        #[cfg(feature = "raw-decode")]
        ImageFormat::Custom(def) if def.name == "dng" || def.name == "raw" => {
            crate::codecs::raw::probe(data, limits)?
        }
        // JPEG 2000: Custom format from zenjp2
        #[cfg(feature = "jp2-decode")]
        ImageFormat::Jp2 => crate::codecs::jp2::probe(data, limits)?,
        // SVG/SVGZ: Custom format from zensvg
        #[cfg(feature = "svg")]
        ImageFormat::Custom(def) if def.name == "svg" => crate::codecs::svg::probe(data, limits)?,
        // PDF: built-in ImageFormat::Pdf and zenpdf Custom definition
        #[cfg(feature = "pdf-decode")]
        ImageFormat::Pdf => crate::codecs::pdf::probe(data, limits)?,
        #[cfg(feature = "pdf-decode")]
        ImageFormat::Custom(def) if def.name == "pdf" => crate::codecs::pdf::probe(data, limits)?,
        _ => return Err(at!(CodecError::UnsupportedFormat(format))),
    };
    // For formats that conventionally assume sRGB when no color metadata is
    // present (JPEG, PNG, WebP, GIF), set implicit CICP so downstream
    // encoders always have a color space signal.
    finalize_implicit_srgb(&mut info);
    finalize_gain_map_presence(&mut info);
    Ok(info)
}

/// Set `source_color.cicp = Cicp::SRGB` when no ICC profile or CICP is present
/// and the format's convention is to assume sRGB.
///
/// Formats like AVIF and JXL always carry explicit CICP or ICC, so
/// this only applies to legacy formats (JPEG, PNG, WebP, GIF, BMP, PNM, Farbfeld).
fn finalize_implicit_srgb(info: &mut ImageInfo) {
    // Skip if any color metadata is already present.
    if info.source_color.cicp.is_some() || info.source_color.icc_profile.is_some() {
        return;
    }

    // Only apply to formats where sRGB is the conventional default.
    match info.format {
        ImageFormat::Jpeg
        | ImageFormat::Png
        | ImageFormat::WebP
        | ImageFormat::Gif
        | ImageFormat::Bmp
        | ImageFormat::Pnm
        | ImageFormat::Farbfeld => {
            info.source_color.cicp = Some(zenpixels::Cicp::SRGB);
        }
        // AVIF, JXL, TIFF, RAW: don't assume — these formats carry
        // explicit color metadata, and assuming sRGB would be wrong for HDR.
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unrecognized_format() {
        let data = b"not an image";
        let result = from_bytes(data);
        assert!(matches!(
            result.as_ref().map_err(|e| e.error()),
            Err(CodecError::UnrecognizedFormat)
        ));
    }

    #[test]
    fn disabled_format() {
        let jpeg_data = [0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10];
        let registry = AllowedFormats::none();

        let result = from_bytes_with_registry(&jpeg_data, &registry);
        assert!(matches!(
            result.as_ref().map_err(|e| e.error()),
            Err(CodecError::DisabledFormat(_))
        ));
    }

    // ═══════════════════════════════════════════════════════════════════
    // Custom-format (PDF) registry gating — probe side of the same
    // fail-open/fail-closed bug pinned in registry.rs and decode.rs.
    // ═══════════════════════════════════════════════════════════════════

    #[test]
    #[cfg(feature = "pdf-decode")]
    fn custom_format_none_denies_pdf_probe() {
        // `AllowedFormats::none()` must deny a Custom format (PDF) exactly
        // like any named format — no bypass.
        let pdf_data = b"%PDF-1.4";
        let registry = AllowedFormats::none();
        let result = from_bytes_with_registry(pdf_data, &registry);
        assert!(matches!(
            result.as_ref().map_err(|e| e.error()),
            Err(CodecError::DisabledFormat(_))
        ));
    }

    #[test]
    #[cfg(feature = "pdf-decode")]
    fn custom_format_all_lets_pdf_probe_reach_codec() {
        // Regression: `from_bytes` (registry = `all()`) used to reject PDF
        // (and every other Custom format) with `DisabledFormat` unconditionally,
        // because `AllowedFormats::can_decode` could never see past
        // `FormatSet`'s inability to represent `ImageFormat::Custom`. Bytes
        // past the `%PDF-` signature are garbage, so zenpdf's own probe fails
        // — but with a `Codec` error, not `DisabledFormat`, proving the
        // registry check passed the format through to the codec.
        let pdf_data = b"%PDF-1.4\ngarbage, not a real PDF body";
        let result = from_bytes(pdf_data);
        assert!(
            !matches!(
                result.as_ref().map_err(|e| e.error()),
                Err(CodecError::DisabledFormat(_))
            ),
            "PDF must not be rejected as DisabledFormat under AllowedFormats::all(): {result:?}"
        );
    }
}
