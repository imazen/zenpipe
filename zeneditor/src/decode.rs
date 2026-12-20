//! Native image decoding via zencodecs.
//!
//! The authoritative decode path — preserves native `zenpixels 0.6` pixel formats
//! (16-bit, PQ/HLG HDR, reconstructed UltraHDR linear float, Display P3, ICC)
//! and full container metadata (`ICC`, `EXIF`, `XMP`, `CICP`, gain maps) without
//! clamping to 8-bit sRGB on ingress.

#[cfg(feature = "decode")]
use zenpixels::{DiffuseWhite, Nits, PeakSource, PixelFormat};

/// Decoded image: RGBA8 pixels + dimensions (no metadata).
pub struct DecodedImage {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Native decode result: native `zenpixels 0.6` source + sRGB 8-bit preview fallback + metadata.
pub struct NativeDecodeOutput {
    /// Tightly-packed RGBA8 sRGB preview bytes (for callers expecting 8-bit fallback).
    pub data: Vec<u8>,
    /// Native-precision `MaterializedSource` preserving HDR / 16-bit / wide gamut / ICC.
    pub native_source: Option<zenpipe::sources::MaterializedSource>,
    /// Native pixel format of `native_source`.
    pub pixel_format: zenpixels::PixelFormat,
    pub width: u32,
    pub height: u32,
    pub metadata: zencodec::Metadata,
    pub format: zencodec::ImageFormat,
    pub has_gain_map: bool,
    pub is_hdr: bool,
    pub exif_orientation: u8,
}

/// Decode image bytes natively via zencodecs with full metadata and HDR/wide-gamut preservation.
///
/// - For UltraHDR / ISO 21496-1 gain-map images, attempts HDR linear-float reconstruction
///   via `reconstruct_gain_map_hdr(None)` so editing operates in full HDR headroom.
/// - Preserves native `PixelFormat` (`RGB16_BT2100_PQ`, `RGBA16`, `DisplayP3`, `ColorSpace::Icc`,
///   etc.) in `native_source` rather than clamping to `RGBA8_SRGB`.
/// - Uses pure-Rust `lcms` (`zencodecs::bundles::lcms_color_services`) and `zentone` AgX
///   to build the sRGB 8-bit fallback `data` without failing on HDR or ICC profiles.
#[cfg(feature = "decode")]
pub fn decode_native(bytes: &[u8]) -> Result<NativeDecodeOutput, String> {
    let base_output = zencodecs::DecodeRequest::new(bytes)
        .decode_full_frame()
        .map_err(|e| format!("decode: {e}"))?;

    let has_gain_map = base_output.info().supplements.gain_map
        || matches!(
            base_output.info().gain_map,
            zencodec::gainmap::GainMapPresence::Available(_)
        );
    let exif_orientation = base_output.info().orientation.to_exif();
    let format = base_output.format();
    let metadata = base_output.metadata();

    // If a gain map is present, try reconstructing native linear HDR so edits have full headroom.
    let output = if has_gain_map {
        match zencodecs::DecodeRequest::new(bytes)
            .reconstruct_gain_map_hdr(None)
            .decode_full_frame()
        {
            Ok(hdr_out) => hdr_out,
            Err(_) => base_output,
        }
    } else {
        base_output
    };

    let width = output.width();
    let height = output.height();
    let src_desc = output.pixel_format().clone();
    let is_hdr = src_desc.color().is_hdr()
        || (has_gain_map && src_desc.layout().sample() == zenpixels::SampleType::F32);

    // Pack native pixels tightly while preserving exact native PixelFormat.
    let pixels = output.pixels();
    let (src_data, src_stride) = pixels
        .as_strided()
        .ok_or_else(|| "decoded buffer is not strided".to_string())?;
    let src_bpp = src_desc.layout().bytes_per_pixel();
    let src_row_bytes = width as usize * src_bpp;
    let native_packed = if src_stride == src_row_bytes {
        src_data[..src_row_bytes * height as usize].to_vec()
    } else {
        let mut packed = Vec::with_capacity(src_row_bytes * height as usize);
        for y in 0..height as usize {
            let start = y * src_stride;
            packed.extend_from_slice(&src_data[start..start + src_row_bytes]);
        }
        packed
    };

    let native_source = zenpipe::sources::MaterializedSource::from_data(
        native_packed.clone(),
        width,
        height,
        src_desc.clone(),
    );

    // Build sRGB RGBA8 fallback for callers using `try_decode()` or inspecting `.data`.
    let dst_desc = PixelFormat::RGBA8_SRGB;
    let cs = zencodecs::bundles::lcms_color_services();
    let data = if src_desc == dst_desc {
        native_packed
    } else if is_hdr {
        let tm = zencodecs::engine::ToneMap::sdr(
            zencodecs::engine::ToneMapMethod::AgxDefault,
            PeakSource::Declared,
            DiffuseWhite::BT2408,
            Nits::new_positive_or_panic(203.0),
        )
        .map_err(|e| format!("tone-map setup: {e}"))?;
        let sdr = zencodecs::tonemap_agx::render_view_with_tonemap(pixels, &tm, &cs)
            .map_err(|e| format!("HDR preview tone-map: {e}"))?;
        let policy = zenpixels_convert::ConvertPolicy::canvas_render()
            .with_accelerators(zenpipe::format::DEFAULT_ACCELERATORS)
            .with_color_services(&cs);
        let rgba = zenpixels_convert::PixelPlan::convert(&sdr.as_view(), dst_desc, &policy)
            .map_err(|e| format!("HDR RGBA8 pack: {e}"))?;
        rgba.into_vec().map_err(|e| format!("RGBA8 pack: {e}"))?
    } else {
        let policy = zenpixels_convert::ConvertPolicy::canvas_render()
            .with_accelerators(zenpipe::format::DEFAULT_ACCELERATORS)
            .with_color_services(&cs);
        let rgba = zenpixels_convert::PixelPlan::convert(&pixels, dst_desc, &policy)
            .map_err(|e| format!("pixel conversion {src_desc:?} -> RGBA8_SRGB: {e}"))?;
        rgba.into_vec().map_err(|e| format!("RGBA8 pack: {e}"))?
    };

    Ok(NativeDecodeOutput {
        data,
        native_source: Some(native_source),
        pixel_format: src_desc,
        width,
        height,
        metadata,
        format,
        has_gain_map,
        is_hdr,
        exif_orientation,
    })
}

/// Try to decode image bytes. Returns None if format is unrecognized.
#[cfg(feature = "decode")]
pub fn try_decode(bytes: &[u8]) -> Option<DecodedImage> {
    let output = decode_native(bytes).ok()?;
    Some(DecodedImage {
        data: output.data,
        width: output.width,
        height: output.height,
    })
}

/// Detect image format from magic bytes.
#[cfg(feature = "decode")]
pub fn detect_format(bytes: &[u8]) -> Option<zencodec::ImageFormat> {
    zencodec::ImageFormatRegistry::common().detect(bytes)
}

/// Formats the browser can decode natively — skip WASM fallback for these.
pub fn browser_handles(format: zencodec::ImageFormat) -> bool {
    matches!(
        format,
        zencodec::ImageFormat::Jpeg
            | zencodec::ImageFormat::Png
            | zencodec::ImageFormat::WebP
            | zencodec::ImageFormat::Gif
    )
}

/// List of non-browser formats this decoder supports (for UI display).
pub fn wasm_decode_formats() -> &'static [&'static str] {
    &["jxl", "avif", "bmp"]
}

#[cfg(all(test, feature = "decode"))]
mod tests {
    use super::*;

    #[test]
    fn detect_jpeg() {
        assert_eq!(
            detect_format(&[0xFF, 0xD8, 0xFF, 0xE0, 0, 0, 0, 0, 0, 0, 0, 0]),
            Some(zencodec::ImageFormat::Jpeg)
        );
    }

    #[test]
    fn detect_jxl_codestream() {
        assert_eq!(
            detect_format(&[0xFF, 0x0A, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]),
            Some(zencodec::ImageFormat::Jxl)
        );
    }

    #[test]
    fn detect_avif() {
        let mut bytes = vec![0u8; 16];
        bytes[0..4].copy_from_slice(&16u32.to_be_bytes());
        bytes[4..8].copy_from_slice(b"ftyp");
        bytes[8..12].copy_from_slice(b"avif");
        assert_eq!(detect_format(&bytes), Some(zencodec::ImageFormat::Avif));
    }

    #[test]
    fn detect_heic() {
        let mut bytes = vec![0u8; 16];
        bytes[0..4].copy_from_slice(&16u32.to_be_bytes());
        bytes[4..8].copy_from_slice(b"ftyp");
        bytes[8..12].copy_from_slice(b"heic");
        assert_eq!(detect_format(&bytes), Some(zencodec::ImageFormat::Heic));
    }

    #[test]
    fn detect_bmp() {
        let mut bytes = vec![0u8; 18];
        bytes[0] = b'B';
        bytes[1] = b'M';
        assert_eq!(detect_format(&bytes), Some(zencodec::ImageFormat::Bmp));
    }

    #[test]
    fn browser_formats_skipped() {
        assert!(browser_handles(zencodec::ImageFormat::Jpeg));
        assert!(browser_handles(zencodec::ImageFormat::Png));
        assert!(!browser_handles(zencodec::ImageFormat::Jxl));
        assert!(!browser_handles(zencodec::ImageFormat::Heic));
    }
}
