//! Lossless bitstream fast paths for orient-only and JPEG↔JXL pipelines.
//!
//! Covers three zero-generation-loss fast paths that skip full pixel decoding:
//! - **JPEG → orient → JPEG** (`lossless-jpeg`): DCT coefficient transforms via
//!   `zenjpeg::lossless::transform()`.
//! - **JPEG → JXL** (`lossless-jxl`): byte-exact JBRD bitstream transcode via
//!   `zencodecs::transcode_jpeg_to_jxl_lossless()` (optionally preceded by a
//!   lossless DCT orientation transform when `lossless-jpeg` is also enabled).
//! - **JXL (JBRD) → JPEG** (`lossless-jxl`): byte-exact JPEG reconstruction via
//!   `zencodecs::reconstruct_jpeg_from_jxl()` (optionally followed by a lossless
//!   DCT orientation transform when `lossless-jpeg` is also enabled).
//!
//! # Usage
//!
//! Call [`try_lossless_transcode_with_pulse()`] (or the JPEG-only
//! [`try_lossless_jpeg_with_pulse()`]) before decoding the source image.
//! If it returns `Ok(Some(result))`, the lossless path succeeded and the result
//! is ready for output. If it returns `Ok(None)`, fall through to the normal
//! streaming pixel pipeline.
//!
//! # Supported operations
//!
//! Only pure orientation transforms (or an empty pixel pipeline) are handled:
//! - `zenlayout.orient` (auto-orient from EXIF tag)
//! - `zenlayout.flip_h`, `zenlayout.flip_v`
//! - `zenlayout.rotate_90`, `zenlayout.rotate_180`, `zenlayout.rotate_270`
//!
//! Any other processing node (resize, crop, filter, composite, etc.) causes
//! a fallback to the normal pixel pipeline.

use alloc::boxed::Box;
use alloc::vec::Vec;

#[cfg(feature = "lossless-jpeg")]
use zenjpeg::lossless::{EdgeHandling, LosslessTransform, TransformConfig};
use zennode::NodeInstance;

use crate::bridge::EncodeConfig;
use crate::error::PipeError;

/// Result of a successful lossless JPEG transform.
#[derive(Debug)]
pub struct LosslessResult {
    /// The transformed JPEG bytes, ready for output.
    pub data: Vec<u8>,
    /// Output image width (after transform).
    pub width: u32,
    /// Output image height (after transform).
    pub height: u32,
}

/// Result of a unified lossless bitstream fast path (JPEG→JPEG, JPEG→JXL, or JXL→JPEG).
#[derive(Debug)]
pub struct LosslessTranscodeResult {
    /// Output encoded bitstream bytes.
    pub data: Vec<u8>,
    /// Output image format (`ImageFormat::Jpeg` or `ImageFormat::Jxl`).
    pub format: zencodec::ImageFormat,
    /// Output image width (0 if unknown without full decode).
    pub width: u32,
    /// Output image height (0 if unknown without full decode).
    pub height: u32,
}

/// Unified lossless bitstream fast path covering JPEG→JPEG DCT transforms,
/// lossless JPEG→JXL (JBRD) transcoding, and JXL (JBRD)→JPEG reconstruction.
///
/// Returns `Ok(Some(result))` when the pipeline can complete without pixel
/// decoding. Returns `Ok(None)` when the caller should fall through to the
/// normal streaming pixel pipeline (unsupported format pair, non-orient pixel
/// nodes, non-JBRD JXL, or JPEG outside the JBRD boundary).
pub fn try_lossless_transcode_with_pulse(
    source_data: &[u8],
    nodes: &[Box<dyn NodeInstance>],
    encode_config: &EncodeConfig,
    exif_orientation: u8,
    pulse: Option<&dyn zencodec::Pulse>,
) -> Result<Option<LosslessTranscodeResult>, PipeError> {
    let control = pulse.unwrap_or(&zencodec::NoPulse);
    control.check().map_err(PipeError::Stopped)?;

    // 1. JPEG -> JPEG (DCT lossless orient / passthrough)
    #[cfg(feature = "lossless-jpeg")]
    if is_jpeg(source_data) && target_is_jpeg(encode_config) {
        return match try_lossless_jpeg_with_pulse(
            source_data,
            nodes,
            encode_config,
            exif_orientation,
            pulse,
        )? {
            Some(r) => Ok(Some(LosslessTranscodeResult {
                data: r.data,
                format: zencodec::ImageFormat::Jpeg,
                width: r.width,
                height: r.height,
            })),
            None => Ok(None),
        };
    }

    // 2. JPEG -> JXL (byte-exact JBRD lossless transcode, optional DCT orient first)
    #[cfg(feature = "lossless-jxl")]
    if is_jpeg(source_data) && target_is_jxl(encode_config) {
        return try_lossless_jpeg_to_jxl(
            source_data,
            nodes,
            encode_config,
            exif_orientation,
            pulse,
        );
    }

    // 3. JXL (JBRD) -> JPEG (byte-exact reconstruction, optional DCT orient after)
    #[cfg(feature = "lossless-jxl")]
    if is_jxl(source_data) && target_is_explicit_jpeg(encode_config) {
        return try_lossless_jxl_to_jpeg(
            source_data,
            nodes,
            encode_config,
            exif_orientation,
            pulse,
        );
    }

    let _ = (nodes, encode_config, exif_orientation);
    Ok(None)
}

#[cfg(feature = "lossless-jxl")]
fn try_lossless_jpeg_to_jxl(
    source_data: &[u8],
    nodes: &[Box<dyn NodeInstance>],
    encode_config: &EncodeConfig,
    exif_orientation: u8,
    pulse: Option<&dyn zencodec::Pulse>,
) -> Result<Option<LosslessTranscodeResult>, PipeError> {
    let control = pulse.unwrap_or(&zencodec::NoPulse);
    control.check().map_err(PipeError::Stopped)?;

    let (jpeg_bytes, width, height): (alloc::borrow::Cow<'_, [u8]>, u32, u32) = {
        #[cfg(feature = "lossless-jpeg")]
        {
            let Some(transform) = classify_nodes(nodes, exif_orientation) else {
                return Ok(None);
            };
            if transform == LosslessTransform::None {
                let (w, h) = probe_jpeg_dimensions(source_data).unwrap_or((0, 0));
                (alloc::borrow::Cow::Borrowed(source_data), w, h)
            } else {
                let cfg = TransformConfig {
                    transform,
                    edge_handling: EdgeHandling::TrimPartialBlocks,
                };
                let oriented = zenjpeg::lossless::transform(source_data, &cfg, control)
                    .map_err(map_zenjpeg_lossless_err)?;
                let (w, h) = probe_jpeg_dimensions(&oriented).unwrap_or_else(|| {
                    let (sw, sh) = probe_jpeg_dimensions(source_data).unwrap_or((0, 0));
                    transform.output_dimensions(sw, sh)
                });
                (alloc::borrow::Cow::Owned(oriented), w, h)
            }
        }
        #[cfg(not(feature = "lossless-jpeg"))]
        {
            if !nodes_are_identity_only(nodes, exif_orientation) {
                return Ok(None);
            }
            let (w, h) = probe_jpeg_dimensions(source_data).unwrap_or((0, 0));
            (alloc::borrow::Cow::Borrowed(source_data), w, h)
        }
    };

    control.check().map_err(PipeError::Stopped)?;
    let effort = encode_config
        .codec_params
        .as_deref()
        .and_then(|n| n.get_param("effort"))
        .and_then(|v| v.as_u32())
        .unwrap_or(7)
        .clamp(1, 10) as u8;
    // JPEGs outside the JBRD boundary (CMYK, 12-bit, arithmetic, sampling > 2)
    // fall back cleanly to the pixel pipeline.
    let Ok(out) = zencodecs::transcode_jpeg_to_jxl_lossless(&jpeg_bytes, effort) else {
        return Ok(None);
    };
    control.check().map_err(PipeError::Stopped)?;

    Ok(Some(LosslessTranscodeResult {
        data: out.data,
        format: zencodec::ImageFormat::Jxl,
        width,
        height,
    }))
}

#[cfg(feature = "lossless-jxl")]
fn try_lossless_jxl_to_jpeg(
    source_data: &[u8],
    nodes: &[Box<dyn NodeInstance>],
    _encode_config: &EncodeConfig,
    exif_orientation: u8,
    pulse: Option<&dyn zencodec::Pulse>,
) -> Result<Option<LosslessTranscodeResult>, PipeError> {
    let control = pulse.unwrap_or(&zencodec::NoPulse);
    control.check().map_err(PipeError::Stopped)?;

    // Check pixel-node eligibility before paying to parse the JBRD box.
    #[cfg(feature = "lossless-jpeg")]
    let transform = match classify_nodes(nodes, exif_orientation) {
        Some(t) => t,
        None => return Ok(None),
    };
    #[cfg(not(feature = "lossless-jpeg"))]
    if !nodes_are_identity_only(nodes, exif_orientation) {
        return Ok(None);
    }

    let Some(jpeg) = zencodecs::reconstruct_jpeg_from_jxl(source_data)
        .map_err(|e| PipeError::Op(alloc::format!("lossless JXL->JPEG reconstruct failed: {e}")))?
    else {
        // Valid non-JBRD JXL — fall back to pixel decoding.
        return Ok(None);
    };

    control.check().map_err(PipeError::Stopped)?;

    #[cfg(feature = "lossless-jpeg")]
    let jpeg = if transform == LosslessTransform::None {
        jpeg
    } else {
        let cfg = TransformConfig {
            transform,
            edge_handling: EdgeHandling::TrimPartialBlocks,
        };
        zenjpeg::lossless::transform(&jpeg, &cfg, control).map_err(map_zenjpeg_lossless_err)?
    };

    let (w, h) = probe_jpeg_dimensions(&jpeg).unwrap_or((0, 0));
    Ok(Some(LosslessTranscodeResult {
        data: jpeg,
        format: zencodec::ImageFormat::Jpeg,
        width: w,
        height: h,
    }))
}

/// Try to execute a pipeline via lossless JPEG transforms.
///
/// The native coefficient transform currently accepts cancellation only: this
/// route checks the supplied Pulse but does not plan or report progress phases.
///
/// Returns `Ok(Some(result))` if all processing nodes are pure orientation
/// transforms and the source/output are both JPEG. Returns `Ok(None)` if
/// the pipeline requires pixel decoding (caller should fall through to
/// the normal streaming path).
///
/// # Arguments
///
/// * `source_data` — Raw source image bytes (must be JPEG).
/// * `nodes` — The full node list (decode, pixel, and encode phases).
///   Only pixel-phase nodes are inspected; decode/encode nodes are skipped.
/// * `encode_config` — Encode configuration (used to check output format).
/// * `exif_orientation` — EXIF orientation tag (1-8) from source probing.
/// * `pulse` — Optional cooperative control; `None` adds no control.
///
/// # Errors
///
/// Returns `Err` only if the lossless transform itself fails (corrupt JPEG,
/// etc.). A pipeline that can't be done losslessly returns `Ok(None)`.
#[cfg(feature = "lossless-jpeg")]
pub fn try_lossless_jpeg_with_pulse(
    source_data: &[u8],
    nodes: &[Box<dyn NodeInstance>],
    encode_config: &EncodeConfig,
    exif_orientation: u8,
    pulse: Option<&dyn zencodec::Pulse>,
) -> Result<Option<LosslessResult>, PipeError> {
    let control = pulse.unwrap_or(&zencodec::NoPulse);
    control.check().map_err(PipeError::Stopped)?;
    // 1. Source must be JPEG (check magic bytes).
    if !is_jpeg(source_data) {
        return Ok(None);
    }

    // 2. Output must be JPEG (explicit JPEG, "keep", or auto/None).
    if !target_is_jpeg(encode_config) {
        return Ok(None);
    }

    // 3. Separate nodes by role and classify pixel-processing nodes.
    let transform = match classify_nodes(nodes, exif_orientation) {
        Some(t) => t,
        None => return Ok(None),
    };

    // 4. Identity transform — return source unchanged.
    if transform == LosslessTransform::None {
        // Probe dimensions from JPEG headers for the result.
        let (w, h) = probe_jpeg_dimensions(source_data).unwrap_or((0, 0));
        return Ok(Some(LosslessResult {
            data: source_data.to_vec(),
            width: w,
            height: h,
        }));
    }

    // 5. Execute the lossless transform on DCT coefficients.
    let config = TransformConfig {
        transform,
        edge_handling: EdgeHandling::TrimPartialBlocks,
    };

    let result = zenjpeg::lossless::transform(source_data, &config, control)
        .map_err(map_zenjpeg_lossless_err)?;

    // 6. Probe output dimensions.
    let (w, h) = probe_jpeg_dimensions(&result).unwrap_or_else(|| {
        // Fallback: compute from source dims + transform.
        let (sw, sh) = probe_jpeg_dimensions(source_data).unwrap_or((0, 0));
        transform.output_dimensions(sw, sh)
    });

    Ok(Some(LosslessResult {
        data: result,
        width: w,
        height: h,
    }))
}

#[cfg(feature = "lossless-jpeg")]
fn map_zenjpeg_lossless_err(e: zenjpeg::decoder::Error) -> PipeError {
    if let zencodec::ErrorCategory::Stopped(reason) =
        zencodec::errors::CategorizedError::category(&e)
    {
        PipeError::Stopped(reason)
    } else if let Some(reason) = crate::error::codec_stop_reason(&e) {
        PipeError::Stopped(reason)
    } else {
        PipeError::Op(alloc::format!("lossless JPEG transform failed: {e}"))
    }
}

/// Classify all pixel-processing nodes as a single composed lossless transform.
///
/// Returns `None` if any node requires pixel decoding (resize, crop, filter, etc.).
/// Returns `Some(LosslessTransform::None)` for an empty pipeline.
///
/// Decode and encode phase nodes are skipped (they configure the codec, not pixels).
#[cfg(feature = "lossless-jpeg")]
fn classify_nodes(
    nodes: &[Box<dyn NodeInstance>],
    exif_orientation: u8,
) -> Option<LosslessTransform> {
    use zennode::NodeRole;

    let mut combined = LosslessTransform::None;

    for node in nodes {
        let role = node.schema().role;
        // Skip decode/encode phase nodes — they don't affect pixels.
        if matches!(role, NodeRole::Encode | NodeRole::Decode) {
            continue;
        }

        let schema_id = node.schema().id;
        let step_transform = match schema_id {
            "zenlayout.flip_h" => LosslessTransform::FlipHorizontal,
            "zenlayout.flip_v" => LosslessTransform::FlipVertical,
            "zenlayout.rotate_90" => LosslessTransform::Rotate90,
            "zenlayout.rotate_180" => LosslessTransform::Rotate180,
            "zenlayout.rotate_270" => LosslessTransform::Rotate270,
            "zenlayout.orient" => {
                // Orient node: read the orientation field, or use source EXIF.
                // orientation=0 is a sentinel for "use EXIF orientation at decode time".
                let exif_val = node
                    .get_param("orientation")
                    .and_then(|v| v.as_u32())
                    .map(|v| v as u8)
                    .filter(|&v| v != 0)
                    .unwrap_or(exif_orientation);
                orientation_to_lossless(exif_val)?
            }
            // Any other pixel-processing node → not lossless.
            _ => return None,
        };

        combined = combined.then(step_transform);
    }

    Some(combined)
}

#[cfg(all(feature = "lossless-jxl", not(feature = "lossless-jpeg")))]
fn nodes_are_identity_only(nodes: &[Box<dyn NodeInstance>], exif_orientation: u8) -> bool {
    use zennode::NodeRole;

    for node in nodes {
        if matches!(node.schema().role, NodeRole::Encode | NodeRole::Decode) {
            continue;
        }
        if node.schema().id == "zenlayout.orient" {
            let exif_val = node
                .get_param("orientation")
                .and_then(|v| v.as_u32())
                .map(|v| v as u8)
                .filter(|&v| v != 0)
                .unwrap_or(exif_orientation);
            if exif_val == 1 {
                continue;
            }
        }
        return false;
    }
    true
}

/// Map an EXIF orientation tag (1-8) to a `LosslessTransform`.
#[cfg(feature = "lossless-jpeg")]
fn orientation_to_lossless(exif_orientation: u8) -> Option<LosslessTransform> {
    LosslessTransform::from_exif_orientation(exif_orientation)
}

/// Check if the target output format is JPEG (or will default to JPEG).
///
/// Returns true for explicit "jpeg", "jpg", "keep" (same as source), or None/auto
/// (which defaults to source format for JPEG inputs).
#[cfg(feature = "lossless-jpeg")]
fn target_is_jpeg(encode_config: &EncodeConfig) -> bool {
    matches!(
        encode_config.format.as_deref(),
        Some("jpeg") | Some("jpg") | Some("keep") | None
    )
}

/// Check if the target output format explicitly requests JPEG (used for JXL→JPEG).
#[cfg(any(test, feature = "lossless-jxl"))]
fn target_is_explicit_jpeg(encode_config: &EncodeConfig) -> bool {
    matches!(encode_config.format.as_deref(), Some("jpeg") | Some("jpg"))
}

/// Check if the target output format explicitly requests JXL.
#[cfg(any(test, feature = "lossless-jxl"))]
fn target_is_jxl(encode_config: &EncodeConfig) -> bool {
    matches!(encode_config.format.as_deref(), Some("jxl"))
}

/// Check JPEG magic bytes (SOI marker: 0xFF 0xD8).
fn is_jpeg(data: &[u8]) -> bool {
    data.len() >= 2 && data[0] == 0xFF && data[1] == 0xD8
}

/// Check JPEG XL magic bytes (bare codestream `0xFF 0x0A` or ISOBMFF container).
#[cfg(any(test, feature = "lossless-jxl"))]
fn is_jxl(data: &[u8]) -> bool {
    (data.len() >= 2 && data[0] == 0xFF && data[1] == 0x0A)
        || (data.len() >= 12
            && data[..12]
                == [
                    0x00, 0x00, 0x00, 0x0C, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A,
                ])
}

/// Probe JPEG dimensions from SOF marker without full decode.
///
/// Scans for SOF0/SOF1/SOF2 markers and reads the height/width fields.
/// Returns `None` if no SOF marker is found.
fn probe_jpeg_dimensions(data: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2; // Skip SOI (0xFF 0xD8)
    while i + 1 < data.len() {
        if data[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = data[i + 1];
        // SOF markers: SOF0 (0xC0), SOF1 (0xC1), SOF2 (0xC2)
        if matches!(marker, 0xC0..=0xC2) {
            // SOF structure: marker (2) + length (2) + precision (1) + height (2) + width (2)
            if i + 9 <= data.len() {
                let h = u16::from_be_bytes([data[i + 5], data[i + 6]]) as u32;
                let w = u16::from_be_bytes([data[i + 7], data[i + 8]]) as u32;
                return Some((w, h));
            }
            return None;
        }
        // SOS (0xDA) — start of scan, stop searching
        if marker == 0xDA {
            break;
        }
        // Skip over segment: read length and advance
        if i + 3 < data.len() {
            let seg_len = u16::from_be_bytes([data[i + 2], data[i + 3]]) as usize;
            i += 2 + seg_len;
        } else {
            break;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use alloc::string::ToString;
    use alloc::vec;

    use super::*;

    #[test]
    fn is_jpeg_valid() {
        assert!(is_jpeg(&[0xFF, 0xD8, 0xFF, 0xE0]));
        assert!(!is_jpeg(&[0x89, 0x50, 0x4E, 0x47])); // PNG
        assert!(!is_jpeg(&[0xFF])); // too short
        assert!(!is_jpeg(&[]));
    }

    #[test]
    fn is_jxl_valid() {
        assert!(is_jxl(&[0xFF, 0x0A, 0x00, 0x01]));
        assert!(is_jxl(&[
            0x00, 0x00, 0x00, 0x0C, b'J', b'X', b'L', b' ', 0x0D, 0x0A, 0x87, 0x0A,
        ]));
        assert!(!is_jxl(&[0xFF, 0xD8, 0xFF, 0xE0]));
        assert!(!is_jxl(&[]));
    }

    #[test]
    fn target_format_checks() {
        let mut config = EncodeConfig::default();
        #[cfg(feature = "lossless-jpeg")]
        assert!(target_is_jpeg(&config)); // None → true
        assert!(!target_is_explicit_jpeg(&config));
        assert!(!target_is_jxl(&config));

        config.format = Some("jpeg".to_string());
        #[cfg(feature = "lossless-jpeg")]
        assert!(target_is_jpeg(&config));
        assert!(target_is_explicit_jpeg(&config));

        config.format = Some("jpg".to_string());
        #[cfg(feature = "lossless-jpeg")]
        assert!(target_is_jpeg(&config));
        assert!(target_is_explicit_jpeg(&config));

        config.format = Some("keep".to_string());
        #[cfg(feature = "lossless-jpeg")]
        assert!(target_is_jpeg(&config));
        assert!(!target_is_explicit_jpeg(&config));

        config.format = Some("jxl".to_string());
        #[cfg(feature = "lossless-jpeg")]
        assert!(!target_is_jpeg(&config));
        assert!(target_is_jxl(&config));

        config.format = Some("png".to_string());
        #[cfg(feature = "lossless-jpeg")]
        assert!(!target_is_jpeg(&config));
        assert!(!target_is_jxl(&config));
    }

    #[cfg(feature = "lossless-jpeg")]
    #[test]
    fn orientation_to_lossless_mapping() {
        assert_eq!(orientation_to_lossless(1), Some(LosslessTransform::None));
        assert_eq!(
            orientation_to_lossless(6),
            Some(LosslessTransform::Rotate90)
        );
        assert_eq!(
            orientation_to_lossless(8),
            Some(LosslessTransform::Rotate270)
        );
        assert_eq!(orientation_to_lossless(0), None);
        assert_eq!(orientation_to_lossless(9), None);
    }

    #[cfg(feature = "lossless-jpeg")]
    #[test]
    fn classify_empty_nodes_is_identity() {
        let nodes: Vec<Box<dyn NodeInstance>> = vec![];
        assert_eq!(classify_nodes(&nodes, 1), Some(LosslessTransform::None));
    }

    #[cfg(feature = "lossless-jpeg")]
    #[test]
    fn compose_via_then() {
        // Rotate90 then FlipH = Transpose
        let a = LosslessTransform::Rotate90;
        let b = LosslessTransform::FlipHorizontal;
        let combined = a.then(b);
        assert_eq!(combined, LosslessTransform::Transpose);
    }

    #[test]
    fn probe_jpeg_dimensions_minimal() {
        let mut data = vec![0xFF, 0xD8]; // SOI
        data.extend_from_slice(&[0xFF, 0xC0]); // SOF0 marker
        data.extend_from_slice(&[0x00, 0x0B]); // length = 11
        data.push(8); // precision
        data.extend_from_slice(&[0x01, 0xE0]); // height = 480
        data.extend_from_slice(&[0x02, 0x80]); // width = 640

        assert_eq!(probe_jpeg_dimensions(&data), Some((640, 480)));
    }

    #[test]
    fn probe_jpeg_dimensions_not_jpeg() {
        assert_eq!(probe_jpeg_dimensions(&[0x89, 0x50, 0x4E, 0x47]), None);
    }

    #[cfg(feature = "lossless-jxl")]
    #[test]
    fn lossless_jpeg_jxl_roundtrip_is_byte_exact() {
        // Create a real baseline JPEG via zencodecs (dev-dep enables jpeg).
        let (w, h) = (32u32, 24u32);
        let mut rgb = Vec::with_capacity((w * h * 3) as usize);
        for y in 0..h {
            for x in 0..w {
                rgb.push(((x * 7 + y * 3) % 256) as u8);
                rgb.push((((x * 5) ^ (y * 11)) % 256) as u8);
                rgb.push(((x * 13 + y * 17) % 256) as u8);
            }
        }
        let fmt = zenpixels::PixelFormat::RGB8_SRGB;
        let view = zenpixels::PixelView::new(&rgb, w, h, w as usize * 3, &fmt).unwrap();
        let jpeg = zencodecs::EncodeRequest::new(zencodec::ImageFormat::Jpeg)
            .with_quality(85.0)
            .encode(view)
            .unwrap()
            .into_vec();

        let nodes: Vec<Box<dyn NodeInstance>> = vec![];
        let to_jxl = EncodeConfig {
            format: Some("jxl".to_string()),
            ..EncodeConfig::default()
        };
        let jxl = try_lossless_transcode_with_pulse(&jpeg, &nodes, &to_jxl, 1, None)
            .unwrap()
            .expect("JPEG->JXL lossless fast path should trigger");
        assert_eq!(jxl.format, zencodec::ImageFormat::Jxl);
        assert_eq!((jxl.width, jxl.height), (w, h));
        assert!(is_jxl(&jxl.data));

        let to_jpeg = EncodeConfig {
            format: Some("jpeg".to_string()),
            ..EncodeConfig::default()
        };
        let recon = try_lossless_transcode_with_pulse(&jxl.data, &nodes, &to_jpeg, 1, None)
            .unwrap()
            .expect("JXL->JPEG lossless reconstruction should trigger");
        assert_eq!(recon.format, zencodec::ImageFormat::Jpeg);
        assert_eq!((recon.width, recon.height), (w, h));
        assert_eq!(recon.data, jpeg, "JBRD round-trip must be byte-exact");
    }
}
