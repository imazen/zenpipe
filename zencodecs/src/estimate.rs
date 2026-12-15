//! Resource estimation and encode budgeting.
//!
//! Predicts encode/decode peak memory and wall-time **without running**, by
//! building the same per-format config the real encode would use and querying
//! the codec's `estimate_{encode,decode}_resources`. A codec without a
//! calibrated cost model returns [`ResourceEstimate::unknown`] (all-`None`), so
//! today the exact frame buffer is the certain term and the wall-time-driven
//! effort loop degrades to a graceful no-op until cost models ship — the same
//! posture imageflow's memory gate uses.

use crate::config::CodecConfig;
use crate::quality::QualityIntent;
use crate::{CodecError, Limits, Result};
use zencodec::ImageFormat;

pub use zencodec::estimate::{ComputeEnvironment, ImageCharacteristics, ResourceEstimate};

/// Frame allowance with room for the RGBA8/BGRA8 intermediate or the
/// wider layout described by `image`.
pub(crate) fn frame_buffer_bytes(image: &ImageCharacteristics) -> u64 {
    image
        .pixels()
        .saturating_mul(image.pixel_format().layout().bytes_per_pixel().max(4) as u64)
}

fn admission_peak(estimate: &ResourceEstimate, image: &ImageCharacteristics) -> u64 {
    let estimated = estimate.peak_memory_bytes_est().unwrap_or(0);
    let maximum = estimate.peak_memory_bytes_max().unwrap_or(0);
    estimated.max(maximum).max(frame_buffer_bytes(image))
}

pub(crate) fn with_runtime_peak(
    estimate: ResourceEstimate,
    image: &ImageCharacteristics,
    extra_runtime: u64,
) -> ResourceEstimate {
    if estimate.peak_memory_bytes_est().is_none() && estimate.peak_memory_bytes_max().is_none() {
        return estimate;
    }
    // Cold Linux calls fault in code and allocator pages independently of
    // the image dimensions. The small JPEG, WebP, GIF and bitmap witnesses
    // used up to 955 KiB beyond their codec working-set bounds.
    let cold_runtime = if cfg!(target_family = "wasm") {
        0
    } else {
        1024 * 1024
    };
    let bound = admission_peak(&estimate, image)
        .saturating_add(cold_runtime)
        .saturating_add(extra_runtime);
    estimate.with_peak_memory_bytes_max(bound)
}

#[cfg(feature = "jpeg")]
pub(crate) fn jpeg_decode_peak(
    image: &ImageCharacteristics,
    compute: &ComputeEnvironment,
    channels: u8,
) -> ResourceEstimate {
    use zencodec::decode::DecoderConfig as _;

    let estimate = zenjpeg::JpegDecoderConfig::default().estimate_decode_resources(image, compute);
    // Buffered paths hold padded i16 coefficients and f32 samples for each
    // source component, plus native interleaved and converted output.
    let padded_pixels = u64::from(image.width())
        .next_multiple_of(32)
        .saturating_mul(u64::from(image.height()).next_multiple_of(32));
    let planes = padded_pixels.saturating_mul(u64::from(channels.clamp(1, 4)) * (2 + 4));
    let outputs = frame_buffer_bytes(image).saturating_mul(2);
    let bound = admission_peak(&estimate, image).max(planes.saturating_add(outputs));
    estimate.with_peak_memory_bytes_max(bound)
}

#[cfg(feature = "jxl-decode")]
pub(crate) fn jxl_reference_peak(
    estimate: ResourceEstimate,
    image: &ImageCharacteristics,
) -> ResourceEstimate {
    // Patches and blending can retain four native reference frames. Each
    // reference may hold three f32 color planes and one f32 alpha plane.
    let references = image.pixels().saturating_mul(4 * 4 * 4);
    let bound = admission_peak(&estimate, image).saturating_add(references);
    estimate.with_peak_memory_bytes_max(bound)
}

#[cfg(feature = "bitmaps")]
fn bitmap_encode_bound(
    estimate: ResourceEstimate,
    image: &ImageCharacteristics,
    file_bytes: u64,
    staging_bytes: u64,
) -> ResourceEstimate {
    // The pipeline can retain its packed input, a conversion and a codec
    // staging buffer together. Output can be kept by both the row encoder
    // and its consumer, with an old allocation live when a Vec grows.
    let bound = image
        .uncompressed_frame_bytes()
        .saturating_add(staging_bytes.saturating_mul(2))
        .saturating_add(file_bytes.saturating_mul(6));
    let bound = bound.max(admission_peak(&estimate, image));
    estimate.with_peak_memory_bytes_max(bound)
}

#[cfg(feature = "bitmaps")]
fn bitmap_decode_bound(
    estimate: ResourceEstimate,
    image: &ImageCharacteristics,
    native_pixel_bytes: u64,
    scratch_bytes: u64,
) -> ResourceEstimate {
    // The native decoder can retain its raster while copying into a PixelBuf
    // and negotiating a different output layout. The existing model accounts
    // for the output frame. Add both native rasters and variable scratch.
    let bound = admission_peak(&estimate, image)
        .saturating_add(image.pixels().saturating_mul(native_pixel_bytes * 2))
        .saturating_add(scratch_bytes);
    estimate.with_peak_memory_bytes_max(bound)
}

/// Estimate encode resources for `format` at `quality` **without encoding**.
///
/// Builds the exact per-format encoder config that [`crate::dispatch`] would, so
/// the estimate is self-consistent with the real encode, then calls the codec's
/// `estimate_encode_resources`. Errors only on an unsupported/disabled output
/// format. The returned estimate is `unknown()` for codecs that don't model
/// their resource use — see the module docs.
pub fn estimate_encode(
    format: ImageFormat,
    quality: &QualityIntent,
    codec_config: Option<&CodecConfig>,
    image: &ImageCharacteristics,
    compute: &ComputeEnvironment,
) -> Result<ResourceEstimate> {
    #[cfg(any(
        feature = "jpeg",
        feature = "webp",
        feature = "png",
        feature = "avif-encode",
        feature = "jxl-encode",
        feature = "gif",
        feature = "bitmaps"
    ))]
    use zencodec::encode::EncoderConfig;
    let q = Some(quality.quality);
    let e = quality.effort;
    // Used by every per-format arm; bound here so a decode-only feature set
    // (no encoders compiled) doesn't warn on unused params.
    let _ = (q, e, codec_config, image, compute);
    // Each arm returns its own result, so a decode-only build (no arms) has no
    // unreachable success path.
    let estimate = match format {
        #[cfg(feature = "jpeg")]
        ImageFormat::Jpeg => Ok(crate::codecs::jpeg::build_encoding(q, e, codec_config)
            .estimate_encode_resources(image, compute)),
        #[cfg(feature = "webp")]
        ImageFormat::WebP => {
            Ok(
                crate::codecs::webp::build_encoding(q, e, quality.lossless, codec_config)
                    .estimate_encode_resources(image, compute),
            )
        }
        #[cfg(feature = "png")]
        ImageFormat::Png => {
            Ok(
                crate::codecs::png::build_encoding(q, e, quality.lossless, codec_config, None)
                    .estimate_encode_resources(image, compute),
            )
        }
        #[cfg(feature = "avif-encode")]
        ImageFormat::Avif => Ok({
            crate::codecs::avif_enc::build_encoding(q, e, quality.lossless, codec_config)
                .estimate_encode_resources(image, compute)
        }),
        #[cfg(feature = "jxl-encode")]
        ImageFormat::Jxl => Ok({
            crate::codecs::jxl_enc::build_encoding(q, e, quality.lossless, codec_config)
                .estimate_encode_resources(image, compute)
        }),
        #[cfg(feature = "gif")]
        ImageFormat::Gif => Ok(crate::codecs::gif::build_gif_encoding(q, e, codec_config)
            .estimate_encode_resources(image, compute)),
        #[cfg(feature = "bitmaps")]
        ImageFormat::Pnm => {
            let frame = image.pixels().saturating_mul(12);
            // A PFM can hold three 32-bit channels; the binary PAM header
            // needs at most 128 bytes even with ten-digit dimensions.
            Ok(bitmap_encode_bound(
                zenbitmaps::PnmEncoderConfig::new().estimate_encode_resources(image, compute),
                image,
                frame.saturating_add(128),
                frame,
            ))
        }
        #[cfg(feature = "bitmaps-bmp")]
        ImageFormat::Bmp => {
            let frame = image.pixels().saturating_mul(4);
            // Keep DWORD-aligned file rows and room for the 256-entry palette.
            let file = frame
                .saturating_add(u64::from(image.height()) * 3)
                .saturating_add(14 + 40 + 256 * 4);
            Ok(bitmap_encode_bound(
                zenbitmaps::BmpEncoderConfig::new().estimate_encode_resources(image, compute),
                image,
                file,
                frame,
            ))
        }
        #[cfg(feature = "bitmaps")]
        ImageFormat::Farbfeld => {
            let frame = image.pixels().saturating_mul(8);
            Ok(bitmap_encode_bound(
                zenbitmaps::FarbfeldEncoderConfig::new().estimate_encode_resources(image, compute),
                image,
                frame.saturating_add(16),
                frame,
            ))
        }
        #[cfg(feature = "tiff")]
        ImageFormat::Tiff => Ok(crate::codecs::tiff::estimate_encoding(
            e,
            codec_config,
            image,
            compute,
        )),
        #[cfg(feature = "bitmaps-qoi")]
        ImageFormat::Qoi => {
            // Worst case is the five-byte RGBA opcode for each pixel. The
            // row encoder also preallocates 64 KiB after its 14-byte header.
            let file = image
                .pixels()
                .saturating_mul(5)
                .saturating_add(14 + 8)
                .max(14 + 64 * 1024);
            Ok(bitmap_encode_bound(
                zenbitmaps::QoiEncoderConfig::new().estimate_encode_resources(image, compute),
                image,
                file,
                image.pixels().saturating_mul(4),
            ))
        }
        #[cfg(feature = "bitmaps-tga")]
        ImageFormat::Tga => {
            let frame = image.pixels().saturating_mul(4);
            Ok(bitmap_encode_bound(
                zenbitmaps::TgaEncoderConfig::new().estimate_encode_resources(image, compute),
                image,
                frame.saturating_add(18),
                frame,
            ))
        }
        #[cfg(feature = "bitmaps-hdr")]
        ImageFormat::Hdr => {
            // Four RGBE planes can each emit a literal-control byte per
            // sample. Every RLE scanline also has its four-byte marker.
            let file = image
                .pixels()
                .saturating_mul(8)
                .saturating_add(u64::from(image.height()) * 4)
                .saturating_add(64);
            Ok(bitmap_encode_bound(
                zenbitmaps::HdrEncoderConfig::new().estimate_encode_resources(image, compute),
                image,
                file,
                image
                    .pixels()
                    .saturating_mul(12)
                    .saturating_add(u64::from(image.width()) * 4),
            ))
        }
        _ => Err(whereat::at!(CodecError::UnsupportedFormat(format))),
    }?;
    let extra_runtime = match format {
        // Parallel GIF quantization retains allocator pages across palette
        // construction and row encoding. The 1024x768 streaming witness
        // exceeded the live-allocation model by 3,495 KiB.
        ImageFormat::Gif => 8 * 1024 * 1024,
        // The 200x200 WebP witness needed up to 1,082 KiB beyond the
        // codec estimate and shared cold-start allowance in 24 cold runs.
        ImageFormat::WebP => 2 * 1024 * 1024,
        // Small JPEG row encodes exceeded the shared startup allowance by
        // up to 541 KiB in the conformance set.
        ImageFormat::Jpeg => 1024 * 1024,
        // Cold bitmap row sinks need extra runtime pages. The small BMP
        // and farbfeld streaming cases exceeded the initial floor by
        // up to 526 KiB.
        ImageFormat::Bmp
        | ImageFormat::Farbfeld
        | ImageFormat::Hdr
        | ImageFormat::Pnm
        | ImageFormat::Qoi
        | ImageFormat::Tga => 1024 * 1024,
        _ => 0,
    };
    Ok(with_runtime_peak(estimate, image, extra_runtime))
}

/// Estimate decode resources for `format` **without decoding**, using a default
/// per-format decoder config. Advisory: returns [`ResourceEstimate::unknown`]
/// for a format whose decoder isn't compiled in, and codecs that don't model
/// decode cost return `unknown` too (the frame buffer then dominates).
pub fn estimate_decode(
    format: ImageFormat,
    image: &ImageCharacteristics,
    compute: &ComputeEnvironment,
) -> ResourceEstimate {
    #[cfg(any(
        feature = "bitmaps",
        feature = "gif",
        feature = "heic-decode",
        feature = "jp2-decode",
        feature = "jxl-decode",
        feature = "pdf-decode",
        feature = "png",
        feature = "raw-decode",
        feature = "svg",
        feature = "tiff",
        feature = "webp",
    ))]
    use zencodec::decode::DecoderConfig;
    let _ = (image, compute);
    let estimate = match format {
        #[cfg(feature = "jpeg")]
        ImageFormat::Jpeg => jpeg_decode_peak(image, compute, 4),
        #[cfg(feature = "webp")]
        ImageFormat::WebP => zenwebp::zencodec::WebpDecoderConfig::default()
            .estimate_decode_resources(image, compute),
        #[cfg(feature = "png")]
        ImageFormat::Png => {
            zenpng::PngDecoderConfig::default().estimate_decode_resources(image, compute)
        }
        #[cfg(feature = "jxl-decode")]
        ImageFormat::Jxl => jxl_reference_peak(
            zenjxl::JxlDecoderConfig::default().estimate_decode_resources(image, compute),
            image,
        ),
        #[cfg(feature = "gif")]
        ImageFormat::Gif => {
            zengif::GifDecoderConfig::default().estimate_decode_resources(image, compute)
        }
        #[cfg(feature = "avif-decode")]
        ImageFormat::Avif => crate::codecs::avif_dec::estimate(
            image,
            compute,
            zencodec::ThreadingPolicy::Parallel,
            false,
            true,
        ),
        #[cfg(feature = "heic-decode")]
        ImageFormat::Heic => {
            let estimate = heic::HeicDecoderConfig::new().estimate_decode_resources(image, compute);
            // The native model counts 4:2:0 planes and one output. Retain
            // additional room for full-resolution chroma, HEVC block
            // scratch, and an output canvas during strip conversion.
            let codec_buffers = image.pixels().saturating_mul(16);
            let bound = admission_peak(&estimate, image).saturating_add(codec_buffers);
            estimate.with_peak_memory_bytes_max(bound)
        }
        #[cfg(feature = "bitmaps")]
        ImageFormat::Pnm => bitmap_decode_bound(
            zenbitmaps::PnmDecoderConfig::new().estimate_decode_resources(image, compute),
            image,
            16,
            u64::from(image.width()) * 16,
        ),
        #[cfg(feature = "bitmaps")]
        ImageFormat::Farbfeld => bitmap_decode_bound(
            zenbitmaps::FarbfeldDecoderConfig::new().estimate_decode_resources(image, compute),
            image,
            8,
            u64::from(image.width()) * 8,
        ),
        #[cfg(feature = "bitmaps-bmp")]
        ImageFormat::Bmp => bitmap_decode_bound(
            zenbitmaps::BmpDecoderConfig::new().estimate_decode_resources(image, compute),
            image,
            8,
            0,
        ),
        #[cfg(feature = "bitmaps-qoi")]
        ImageFormat::Qoi => bitmap_decode_bound(
            zenbitmaps::QoiDecoderConfig::new().estimate_decode_resources(image, compute),
            image,
            4,
            u64::from(image.width()) * 4,
        ),
        #[cfg(feature = "bitmaps-tga")]
        ImageFormat::Tga => bitmap_decode_bound(
            zenbitmaps::TgaDecoderConfig::new().estimate_decode_resources(image, compute),
            image,
            4,
            // The color-map count is a u16 and entries use up to four bytes.
            u64::from(u16::MAX) * 4 + u64::from(image.width()) * 4,
        ),
        #[cfg(feature = "bitmaps-hdr")]
        ImageFormat::Hdr => bitmap_decode_bound(
            zenbitmaps::HdrDecoderConfig::new().estimate_decode_resources(image, compute),
            image,
            // The raw RGBF32 raster is promoted to RGBAF32 for PixelBuf.
            16,
            u64::from(image.width()) * 16,
        ),
        #[cfg(feature = "pdf-decode")]
        // PDF is a `Custom` format (`zenpdf::PDF_FORMAT` has `image_format: None`,
        // so `ImageFormat::Custom(&PDF_FORMAT)` is what `detect_format`/
        // `pdf_format()` actually produce) -- a bare `ImageFormat::Pdf` arm here
        // is dead code, never matched by a real probe/decode. Match by name,
        // mirroring the dng/raw arm below.
        ImageFormat::Custom(def) if def.name == "pdf" => {
            zenpdf::PdfDecoderConfig::new().estimate_decode_resources(image, compute)
        }
        #[cfg(feature = "raw-decode")]
        ImageFormat::Custom(def) if def.name == "dng" || def.name == "raw" => {
            zenraw::RawDecoderConfig::new().estimate_decode_resources(image, compute)
        }
        #[cfg(feature = "tiff")]
        ImageFormat::Tiff => {
            zentiff::codec::TiffDecoderCodecConfig::new().estimate_decode_resources(image, compute)
        }
        #[cfg(feature = "jp2-decode")]
        ImageFormat::Jp2 => {
            zenjp2::Jp2DecoderConfig::new().estimate_decode_resources(image, compute)
        }
        // SVG is a Custom format (zensvg's definition), matched by name like pdf.
        #[cfg(feature = "svg")]
        ImageFormat::Custom(def) if def.name == "svg" => {
            zensvg::SvgDecoderConfig::new().estimate_decode_resources(image, compute)
        }
        _ => ResourceEstimate::unknown(),
    };
    // The small HEIC conformance case C039 reached 7,004 KiB of cold
    // incremental RSS, 5,471 KiB above the canvas and codec model.
    let extra_runtime = match format {
        ImageFormat::Heic => 6 * 1024 * 1024,
        ImageFormat::Jpeg => 1024 * 1024,
        _ => 0,
    };
    with_runtime_peak(estimate, image, extra_runtime)
}

/// Peak job memory, mirroring imageflow's gate:
/// `max(decode_peak, encode_peak) + one frame buffer`. Returns
/// `(expected_avg, conservative_max)` bytes. Codec working sets are 0 until
/// codecs model them, so the buffer dominates today.
pub fn peak_job_bytes(
    decode: &ResourceEstimate,
    encode: &ResourceEstimate,
    image: &ImageCharacteristics,
) -> (u64, u64) {
    let buffer = frame_buffer_bytes(image);
    let d_avg = decode.peak_memory_bytes_est().unwrap_or(0);
    let d_max = decode.peak_memory_bytes_max().unwrap_or(d_avg);
    let e_avg = encode.peak_memory_bytes_est().unwrap_or(0);
    let e_max = encode.peak_memory_bytes_max().unwrap_or(e_avg);
    (
        d_avg.max(e_avg).saturating_add(buffer),
        d_max.max(e_max).saturating_add(buffer),
    )
}

/// Reject before running if the admission estimate for `estimate` over `image`
/// exceeds `limits.max_memory_bytes`. Uses the larger of the codec's typical
/// estimate and upper bound. Codec estimates include the frame the operation
/// holds (encoder input or decoder output). For an unmodeled codec the frame
/// size is the known floor.
pub fn check_estimate_against_limits(
    estimate: &ResourceEstimate,
    image: &ImageCharacteristics,
    limits: &Limits,
) -> Result<()> {
    if let Some(max) = limits.max_memory_bytes {
        let peak = admission_peak(estimate, image);
        if peak > max {
            return Err(whereat::at!(CodecError::LimitExceeded(alloc::format!(
                "estimated peak memory {peak} bytes exceeds max_memory_bytes {max}"
            ))));
        }
    }
    Ok(())
}

/// A soft resource budget for one encode. Absent fields are unconstrained.
///
/// The effort loop ([`plan_encode_effort`]) fits an encode under these by
/// trading compression effort for speed; it is advisory for wall-time until
/// codecs ship time estimators, while the memory term is enforceable today via
/// the exact frame buffer.
#[derive(Clone, Debug, Default, PartialEq)]
#[non_exhaustive]
pub struct EncodeBudget {
    /// Max wall-clock encode time (ms) at `cores`. Evaluated only when the codec
    /// models wall time; otherwise the loop leaves effort untouched.
    pub wall_ms: Option<u64>,
    /// Cores available for the encode (folds into the estimate via `at_cores`).
    pub cores: Option<u32>,
    /// Max peak memory (bytes): codec working set + the exact frame buffer.
    pub peak_mem_bytes: Option<u64>,
}

/// Outcome of fitting an effort to an [`EncodeBudget`].
#[derive(Clone, Debug)]
pub struct EffortPlan {
    /// Chosen generic effort. `None` keeps the codec/quality default (budget not
    /// binding, or not evaluable); `Some(n)` is a reduced effort forced to fit.
    pub effort: Option<u32>,
    /// The estimate at the chosen effort.
    pub estimate: ResourceEstimate,
    /// Whether the chosen effort has no KNOWN budget violation. `false` only when
    /// even the lowest effort exceeds an evaluable budget.
    pub fits: bool,
}

/// Generic effort levels for the budget sweep, highest (best compression) first.
/// Each codec clamps to its native range; "higher = slower, better compression".
const EFFORT_SWEEP: [u32; 9] = [9, 8, 7, 6, 5, 4, 3, 2, 1];

enum BudgetFit {
    Fits,
    Exceeds,
    Unevaluable,
}

fn estimate_fits(
    est: &ResourceEstimate,
    image: &ImageCharacteristics,
    budget: &EncodeBudget,
) -> BudgetFit {
    let mut evaluated = false;
    if let Some(limit) = budget.wall_ms
        && let Some(ms) = est.wall_ms()
    {
        evaluated = true;
        if ms > limit {
            return BudgetFit::Exceeds;
        }
    }
    if let Some(limit) = budget.peak_mem_bytes {
        evaluated = true;
        let peak = admission_peak(est, image);
        if peak > limit {
            return BudgetFit::Exceeds;
        }
    }
    if evaluated {
        BudgetFit::Fits
    } else {
        BudgetFit::Unevaluable
    }
}

/// Pick the highest generic effort whose estimate fits `budget` for encoding
/// `format` at `quality`.
///
/// Keeps the quality's own effort when the budget isn't binding at the default
/// effort, or can't be evaluated (e.g. a wall-time budget against a codec that
/// doesn't model time); only reduces effort under real pressure. Returns
/// `fits = false` only when even the lowest effort exceeds an evaluable budget
/// (e.g. the frame buffer alone exceeds a memory budget).
pub fn plan_encode_effort(
    format: ImageFormat,
    quality: &QualityIntent,
    codec_config: Option<&CodecConfig>,
    image: &ImageCharacteristics,
    budget: &EncodeBudget,
) -> Result<EffortPlan> {
    let compute =
        ComputeEnvironment::conservative().with_cores(budget.cores.unwrap_or(1).max(1) as usize);

    // 1) Estimate at the quality's own effort (codec default when None).
    let base = estimate_encode(format, quality, codec_config, image, &compute)?;
    match estimate_fits(&base, image, budget) {
        // Budget not binding, or no estimator to evaluate it → don't override.
        BudgetFit::Fits | BudgetFit::Unevaluable => {
            return Ok(EffortPlan {
                effort: quality.effort,
                estimate: base,
                fits: true,
            });
        }
        BudgetFit::Exceeds => {}
    }

    // 2) Default effort exceeds an evaluable budget → reduce effort to fit.
    //    Sweep high→low; the first that fits is the highest-effort fit (best
    //    compression within budget). Efforts >= the default also exceed and are
    //    simply skipped.
    for &effort in &EFFORT_SWEEP {
        let q = quality.clone().with_effort(effort);
        let est = estimate_encode(format, &q, codec_config, image, &compute)?;
        if matches!(estimate_fits(&est, image, budget), BudgetFit::Fits) {
            return Ok(EffortPlan {
                effort: Some(effort),
                estimate: est,
                fits: true,
            });
        }
    }

    // 3) Nothing fits even at the lowest effort. Report it, not fitting.
    let lowest = *EFFORT_SWEEP.last().unwrap();
    let q = quality.clone().with_effort(lowest);
    let est = estimate_encode(format, &q, codec_config, image, &compute)?;
    Ok(EffortPlan {
        effort: Some(lowest),
        estimate: est,
        fits: false,
    })
}

#[cfg(test)]
#[cfg(feature = "webp")] // a compiled lossy encoder with an effort dial
mod tests {
    use super::*;

    fn chars(w: u32, h: u32) -> ImageCharacteristics {
        ImageCharacteristics::new(w, h, zenpixels::PixelFormat::RGBA8_SRGB)
    }

    #[test]
    fn encode_decode_estimate_buffer_dominates_until_models_ship() {
        let q = QualityIntent::from_quality(75.0);
        let c = chars(1000, 1000);
        let env = ComputeEnvironment::conservative().with_cores(4);
        let enc = estimate_encode(ImageFormat::WebP, &q, None, &c, &env).unwrap();
        let dec = estimate_decode(ImageFormat::WebP, &c, &env);
        let (avg, max) = peak_job_bytes(&dec, &enc, &c);
        let buffer = 1000u64 * 1000 * 4;
        assert!(avg >= buffer && max >= buffer);
        // No codec models its working set yet → peak == the exact buffer.
        if enc.peak_memory_bytes_est().is_none() && dec.peak_memory_bytes_est().is_none() {
            assert_eq!(avg, buffer);
        }
    }

    #[test]
    fn unsupported_encode_format_errors() {
        let c = chars(64, 64);
        let env = ComputeEnvironment::conservative();
        let q = QualityIntent::from_quality(75.0);
        // Heic is decode-only (no encoder wired) → error.
        assert!(estimate_encode(ImageFormat::Heic, &q, None, &c, &env).is_err());
        #[cfg(not(feature = "bitmaps"))]
        assert!(estimate_encode(ImageFormat::Pnm, &q, None, &c, &env).is_err());
    }

    #[cfg(any(feature = "bitmaps", feature = "tiff"))]
    #[test]
    fn enabled_bitmap_and_tiff_formats_have_memory_bounds() {
        let c = chars(64, 64);
        let env = ComputeEnvironment::conservative();
        let q = QualityIntent::from_quality(75.0);
        let formats = [
            #[cfg(feature = "bitmaps")]
            ImageFormat::Pnm,
            #[cfg(feature = "bitmaps")]
            ImageFormat::Farbfeld,
            #[cfg(feature = "bitmaps-bmp")]
            ImageFormat::Bmp,
            #[cfg(feature = "tiff")]
            ImageFormat::Tiff,
            #[cfg(feature = "bitmaps-qoi")]
            ImageFormat::Qoi,
            #[cfg(feature = "bitmaps-tga")]
            ImageFormat::Tga,
            #[cfg(feature = "bitmaps-hdr")]
            ImageFormat::Hdr,
        ];
        for format in formats {
            let encode = estimate_encode(format, &q, None, &c, &env).unwrap();
            let decode = estimate_decode(format, &c, &env);
            for estimate in [encode, decode] {
                assert!(
                    estimate.peak_memory_bytes_max().unwrap()
                        >= estimate.peak_memory_bytes_est().unwrap(),
                    "{format:?}"
                );
            }
        }
    }

    #[test]
    fn limits_gate_honors_explicit_bound_and_wide_frame_floor() {
        let image = ImageCharacteristics::new(64, 64, zenpixels::PixelFormat::RGBAF32_LINEAR);
        let limit = Limits::none().with_max_memory(70_000);
        let estimate = ResourceEstimate::new(65_536, 1).with_peak_memory_bytes_max(80_000);
        assert!(check_estimate_against_limits(&estimate, &image, &limit).is_err());
        let limit = Limits::none().with_max_memory(65_535);
        assert!(
            check_estimate_against_limits(&ResourceEstimate::unknown(), &image, &limit).is_err()
        );
    }

    #[test]
    fn cold_runtime_is_added_to_a_known_working_set() {
        let image = chars(8, 8);
        let estimate = ResourceEstimate::new(512, 0).with_peak_memory_bytes_max(1024);
        let actual = with_runtime_peak(estimate, &image, 0);
        assert_eq!(actual.peak_memory_bytes_est(), Some(512));
        assert_eq!(
            actual.peak_memory_bytes_max(),
            Some(
                1024 + if cfg!(target_family = "wasm") {
                    0
                } else {
                    1024 * 1024
                }
            )
        );
    }

    #[cfg(all(feature = "avif-decode", not(target_family = "wasm")))]
    #[test]
    fn avif_decode_bound_tracks_native_workers() {
        use zencodec::ThreadingPolicy::{Parallel, Sequential};

        let image = chars(1024, 768);
        let compute = ComputeEnvironment::conservative().with_cores(40);
        let bound = |policy, custom| {
            crate::codecs::avif_dec::estimate(&image, &compute, policy, custom, false)
                .peak_memory_bytes_max()
                .unwrap()
        };
        assert_eq!(bound(Sequential, false), bound(Sequential, true));
        assert_eq!(
            bound(Parallel, false) - bound(Sequential, false),
            39 * 512 * 1024
        );
        assert_eq!(
            bound(Parallel, true) - bound(Sequential, false),
            255 * 512 * 1024
        );
    }

    #[cfg(feature = "bitmaps-bmp")]
    #[test]
    fn bmp_decode_bound_accounts_for_retained_native_rasters() {
        let image = chars(1024, 768);
        let estimate = estimate_decode(
            ImageFormat::Bmp,
            &image,
            &ComputeEnvironment::conservative(),
        );
        let native_rasters = image.pixels() * 2 * 8;
        assert!(
            estimate.peak_memory_bytes_max().unwrap()
                >= native_rasters + frame_buffer_bytes(&image)
        );
    }

    #[cfg(feature = "tiff")]
    #[test]
    fn tiff_lzw_estimate_includes_stream_scratch() {
        let image = chars(1024, 768);
        let env = ComputeEnvironment::conservative();
        let quality = QualityIntent::default();
        let estimate = |compression| {
            let config = CodecConfig::default()
                .with_tiff_encoder(zentiff::TiffEncodeConfig::new().with_compression(compression));
            estimate_encode(ImageFormat::Tiff, &quality, Some(&config), &image, &env)
                .unwrap()
                .peak_memory_bytes_max()
                .unwrap()
        };
        let uncompressed = estimate(zentiff::Compression::Uncompressed);
        let lzw = estimate(zentiff::Compression::Lzw);
        assert!(lzw >= uncompressed + (16 << 20));
    }

    #[test]
    fn limits_gate_rejects_when_buffer_exceeds_else_passes() {
        let c = chars(2000, 2000); // 16 MB frame buffer
        let env = ComputeEnvironment::conservative();
        let enc = estimate_encode(
            ImageFormat::WebP,
            &QualityIntent::from_quality(75.0),
            None,
            &c,
            &env,
        )
        .unwrap();
        let tight = Limits::none().with_max_memory(1_000_000);
        assert!(check_estimate_against_limits(&enc, &c, &tight).is_err());
        let loose = Limits::none().with_max_memory(64_000_000);
        assert!(check_estimate_against_limits(&enc, &c, &loose).is_ok());
    }

    #[test]
    fn effort_loop_keeps_default_when_unconstrained() {
        let q = QualityIntent::from_quality(75.0);
        let c = chars(500, 500);
        let plan =
            plan_encode_effort(ImageFormat::WebP, &q, None, &c, &EncodeBudget::default()).unwrap();
        assert_eq!(plan.effort, q.effort); // unchanged (None)
        assert!(plan.fits);
    }

    #[test]
    fn effort_loop_generous_memory_budget_keeps_default() {
        let q = QualityIntent::from_quality(75.0);
        let c = chars(500, 500); // 1 MB buffer
        let budget = EncodeBudget {
            peak_mem_bytes: Some(64_000_000),
            ..Default::default()
        };
        let plan = plan_encode_effort(ImageFormat::WebP, &q, None, &c, &budget).unwrap();
        assert_eq!(plan.effort, None); // default kept (buffer fits)
        assert!(plan.fits);
    }

    #[test]
    fn effort_loop_unmeetable_memory_budget_reports_unfit() {
        let q = QualityIntent::from_quality(75.0);
        let c = chars(2000, 2000); // 16 MB buffer
        // Below the effort-independent frame buffer → no effort can fit.
        let budget = EncodeBudget {
            peak_mem_bytes: Some(1_000_000),
            ..Default::default()
        };
        let plan = plan_encode_effort(ImageFormat::WebP, &q, None, &c, &budget).unwrap();
        assert!(!plan.fits);
    }
}

#[cfg(all(test, feature = "pdf-decode"))]
mod pdf_tests {
    use super::*;

    // ═══════════════════════════════════════════════════════════════════
    // Bug #6 regression: `estimate_decode`'s PDF arm used to key on the
    // bare `ImageFormat::Pdf` variant, which is dead code -- `pdf_format()`
    // (and every real probe/decode) always produces
    // `ImageFormat::Custom(&zenpdf::PDF_FORMAT)`, never the named variant,
    // so PDF decode-estimates silently fell through to the `unknown()`
    // floor even with `pdf-decode` compiled in.
    // ═══════════════════════════════════════════════════════════════════

    #[test]
    fn pdf_is_a_custom_format_not_the_named_variant() {
        // Confirms *why* the old `ImageFormat::Pdf` arm was unreachable: the
        // definition's `image_format` is `None`, so `to_image_format()`
        // (what `pdf_format()` calls) always wraps as `Custom`, never `Pdf`.
        assert_eq!(zenpdf::PDF_FORMAT.image_format, None);
        assert_eq!(
            zenpdf::PDF_FORMAT.to_image_format(),
            ImageFormat::Custom(&zenpdf::PDF_FORMAT)
        );
    }

    #[test]
    fn pdf_custom_format_reaches_zenpdf_estimator() {
        // Compare the delegated result to the backend directly, so a fallback
        // to unknown() fails when the backend provides an estimate.
        use zencodec::decode::DecoderConfig;
        let c = ImageCharacteristics::new(64, 64, zenpixels::PixelFormat::RGBA8_SRGB);
        let env = ComputeEnvironment::conservative();
        let est = estimate_decode(ImageFormat::Custom(&zenpdf::PDF_FORMAT), &c, &env);
        let direct = zenpdf::PdfDecoderConfig::new().estimate_decode_resources(&c, &env);
        assert_eq!(est, with_runtime_peak(direct, &c, 0));
    }
}
