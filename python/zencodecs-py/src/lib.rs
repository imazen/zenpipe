#![forbid(unsafe_code)]

use std::sync::Arc;

use numpy::ndarray::ArrayD;
use numpy::{IntoPyArray, PyReadonlyArrayDyn, PyUntypedArrayMethods};
use pyo3::create_exception;
use pyo3::exceptions::{PyException, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBytes, PyDict};

use zencodec::advanced::MetadataFields;
use zencodec::time::FrameDuration;
use zencodec::{Cicp, ImageSequence, Metadata, MetadataPolicy, OrientationHint};
use zencodecs::cms::CmsMode;
use zencodecs::config::CodecConfig;
use zencodecs::config::avif_encode::Av1Backend;
use zencodecs::config::jpeg::{ChromaSubsampling, EncoderConfig as JpegEncoderConfig};
use zencodecs::transcode::{AnimationPolicy, TranscodeColor, TranscodeOptions};
use zencodecs::{
    AllowedFormats, CodecError, DecodeRequest, EncodeRequest, EncodeSpeed, FormatDecision,
    ImageFormat, ImageInfo, Limits,
};
use zenpixels::{
    AlphaMode, ChannelOrder, ColorOrigin, ColorSpace, PeakSource, PixelBuf, PixelFormat, PixelView,
    Primaries, RenderingIntent, SampleLayout, SampleType, SignalRange, Transfer,
};
use zenpixels_convert::{AlphaPolicy, ConvertPolicy, OutputPlan, OutputSignaling, PixelPlan};

create_exception!(_zencodecs, PyCodecError, PyException);
create_exception!(_zencodecs, PyUnrecognizedFormatError, PyCodecError);
create_exception!(_zencodecs, PyUnsupportedFormatError, PyCodecError);
create_exception!(_zencodecs, PyLimitExceededError, PyCodecError);
create_exception!(_zencodecs, PyInvalidInputError, PyCodecError);

fn map_codec_err(err: whereat::At<CodecError>) -> PyErr {
    let msg = err.to_string();
    match err.error() {
        CodecError::UnrecognizedFormat => PyUnrecognizedFormatError::new_err(msg),
        CodecError::UnsupportedFormat(_)
        | CodecError::DisabledFormat(_)
        | CodecError::UnsupportedOperation { .. } => PyUnsupportedFormatError::new_err(msg),
        CodecError::LimitExceeded(_) | CodecError::Oom => PyLimitExceededError::new_err(msg),
        CodecError::InvalidInput(_) => PyInvalidInputError::new_err(msg),
        CodecError::Codec { source, .. } => {
            match zencodec::CodecErrorExt::error_category(source.as_ref()) {
                Some(zencodec::ErrorCategory::Resource(_)) => PyLimitExceededError::new_err(msg),
                Some(
                    zencodec::ErrorCategory::Request(zencodec::errors::RequestError::Unsupported(
                        _,
                    ))
                    | zencodec::ErrorCategory::Image(zencodec::errors::ImageError::Unsupported(_)),
                ) => PyUnsupportedFormatError::new_err(msg),
                Some(zencodec::ErrorCategory::Request(_)) => PyInvalidInputError::new_err(msg),
                _ => PyCodecError::new_err(msg),
            }
        }
        _ => PyCodecError::new_err(msg),
    }
}

fn parse_format(name: &str) -> PyResult<ImageFormat> {
    let key = name.trim().to_ascii_lowercase();
    let key = key.strip_prefix('.').unwrap_or(&key);
    match key {
        "jpeg" | "jpg" | "jpe" | "jfif" => Ok(ImageFormat::Jpeg),
        "png" | "apng" => Ok(ImageFormat::Png),
        "webp" => Ok(ImageFormat::WebP),
        "gif" => Ok(ImageFormat::Gif),
        "avif" => Ok(ImageFormat::Avif),
        "jxl" => Ok(ImageFormat::Jxl),
        "heic" | "heif" => Ok(ImageFormat::Heic),
        "tiff" | "tif" => Ok(ImageFormat::Tiff),
        "bmp" | "dib" => Ok(ImageFormat::Bmp),
        "qoi" => Ok(ImageFormat::Qoi),
        "tga" => Ok(ImageFormat::Tga),
        "pnm" | "ppm" | "pgm" | "pbm" | "pam" | "pfm" => Ok(ImageFormat::Pnm),
        "hdr" | "rgbe" => Ok(ImageFormat::Hdr),
        "farbfeld" | "ff" => Ok(ImageFormat::Farbfeld),
        other => Err(PyUnsupportedFormatError::new_err(format!(
            "unknown image format: {other:?}"
        ))),
    }
}

fn format_name(fmt: ImageFormat) -> String {
    match fmt {
        ImageFormat::Jpeg => "jpeg".to_string(),
        ImageFormat::Png => "png".to_string(),
        ImageFormat::WebP => "webp".to_string(),
        ImageFormat::Gif => "gif".to_string(),
        ImageFormat::Avif => "avif".to_string(),
        ImageFormat::Jxl => "jxl".to_string(),
        ImageFormat::Heic => "heic".to_string(),
        ImageFormat::Tiff => "tiff".to_string(),
        ImageFormat::Bmp => "bmp".to_string(),
        ImageFormat::Qoi => "qoi".to_string(),
        ImageFormat::Tga => "tga".to_string(),
        ImageFormat::Pnm => "pnm".to_string(),
        ImageFormat::Hdr => "hdr".to_string(),
        ImageFormat::Farbfeld => "farbfeld".to_string(),
        ImageFormat::Jp2 => "jp2".to_string(),
        ImageFormat::Svg => "svg".to_string(),
        ImageFormat::Custom(def) => def.name.to_string(),
        other => format!("{other:?}").to_ascii_lowercase(),
    }
}

fn parse_orientation_hint(s: &str) -> PyResult<OrientationHint> {
    match s.trim().to_ascii_lowercase().as_str() {
        "correct" | "apply" | "upright" => Ok(OrientationHint::Correct),
        "preserve" | "raw" | "stored" => Ok(OrientationHint::Preserve),
        other => Err(PyValueError::new_err(format!(
            "orientation must be 'correct' or 'preserve', got {other:?}"
        ))),
    }
}

fn parse_dtype(s: &str) -> PyResult<SampleType> {
    match s.trim().to_ascii_lowercase().as_str() {
        "u8" | "uint8" => Ok(SampleType::U8),
        "u16" | "uint16" => Ok(SampleType::U16),
        "f32" | "float32" => Ok(SampleType::F32),
        other => Err(PyValueError::new_err(format!(
            "dtype must be 'uint8', 'uint16', or 'float32', got {other:?}"
        ))),
    }
}

fn parse_speed(s: &str) -> PyResult<EncodeSpeed> {
    EncodeSpeed::from_name(s).ok_or_else(|| {
        PyValueError::new_err(format!(
            "speed must be 'fastest', 'realtime', 'offline', or 'offline-max', got {s:?}"
        ))
    })
}

fn parse_avif_backend(s: &str) -> PyResult<Av1Backend> {
    match s.trim().to_ascii_lowercase().replace('_', "-").as_str() {
        "rav1e" | "zenravif" | "ravif" => Ok(Av1Backend::Zenravif),
        "svt" | "svt-av1" | "zenav1-svt" | "svtav1" => Ok(Av1Backend::Zenav1Svt),
        other => Err(PyValueError::new_err(format!(
            "avif_backend must be 'rav1e' or 'svt', got {other:?}"
        ))),
    }
}

fn parse_subsampling(s: &str) -> PyResult<ChromaSubsampling> {
    match s
        .trim()
        .to_ascii_lowercase()
        .replace([':', '-'], "")
        .as_str()
    {
        "444" | "none" => Ok(ChromaSubsampling::None),
        "422" | "halfhorizontal" => Ok(ChromaSubsampling::HalfHorizontal),
        "420" | "quarter" => Ok(ChromaSubsampling::Quarter),
        "440" | "halfvertical" => Ok(ChromaSubsampling::HalfVertical),
        other => Err(PyValueError::new_err(format!(
            "chroma_subsampling must be '444', '422', '420', or '440', got {other:?}"
        ))),
    }
}

fn parse_metadata_policy(s: &str) -> PyResult<MetadataPolicy> {
    match s.trim().to_ascii_lowercase().replace('-', "_").as_str() {
        "preserve" | "preserve_exact" => Ok(MetadataPolicy::PreserveExact),
        "web" => Ok(MetadataPolicy::Web),
        "color_and_rotation" => Ok(MetadataPolicy::ColorAndRotation),
        "strip" | "none" => Ok(MetadataPolicy::Custom(MetadataFields::DISCARD_ALL)),
        other => Err(PyValueError::new_err(format!(
            "metadata_policy must be 'preserve', 'web', 'color_and_rotation', or 'strip', got {other:?}"
        ))),
    }
}

fn build_limits(
    max_width: Option<u32>,
    max_height: Option<u32>,
    max_pixels: Option<u64>,
    max_memory_bytes: Option<u64>,
    max_frames: Option<u32>,
) -> Option<Limits> {
    if max_width.is_none()
        && max_height.is_none()
        && max_pixels.is_none()
        && max_memory_bytes.is_none()
        && max_frames.is_none()
    {
        return None;
    }
    let mut lim = Limits::default();
    if let Some(w) = max_width {
        lim = lim.with_max_width(w);
    }
    if let Some(h) = max_height {
        lim = lim.with_max_height(h);
    }
    if let Some(p) = max_pixels {
        lim = lim.with_max_pixels(p);
    }
    if let Some(m) = max_memory_bytes {
        lim = lim.with_max_memory(m);
    }
    if let Some(f) = max_frames {
        lim = lim.with_max_frames(f);
    }
    Some(lim)
}

fn build_codec_config(
    format: ImageFormat,
    quality: Option<f32>,
    avif_backend: Option<Av1Backend>,
    chroma_subsampling: Option<ChromaSubsampling>,
    progressive: Option<bool>,
) -> Option<CodecConfig> {
    let mut cfg = CodecConfig::default();
    let mut touched = false;
    if format == ImageFormat::Avif
        && let Some(backend) = avif_backend
    {
        cfg = cfg.with_avif_backend(backend);
        touched = true;
    }
    if format == ImageFormat::Jpeg && (chroma_subsampling.is_some() || progressive.is_some()) {
        let q = quality.unwrap_or(85.0);
        let subs = chroma_subsampling.unwrap_or(ChromaSubsampling::Quarter);
        let mut jpeg_cfg = JpegEncoderConfig::ycbcr(q, subs);
        if let Some(prog) = progressive {
            jpeg_cfg = jpeg_cfg.progressive(prog);
        }
        cfg = cfg.with_jpeg_encoder(jpeg_cfg);
        touched = true;
    }
    touched.then_some(cfg)
}

fn primaries_str(p: Primaries) -> &'static str {
    match p {
        Primaries::Bt709 => "bt709",
        Primaries::DisplayP3 => "display_p3",
        Primaries::Bt2020 => "bt2020",
        Primaries::AdobeRgb => "adobe_rgb",
        Primaries::Unknown => "unknown",
        _ => "other",
    }
}

fn transfer_str(t: Transfer) -> &'static str {
    match t {
        Transfer::Linear => "linear",
        Transfer::Srgb => "srgb",
        Transfer::Bt709 => "bt709",
        Transfer::Pq => "pq",
        Transfer::Hlg(_) => "hlg",
        Transfer::Gamma(_) => "gamma",
        Transfer::Unknown => "unknown",
        _ => "other",
    }
}

fn dtype_str(s: SampleType) -> &'static str {
    match s {
        SampleType::U8 => "uint8",
        SampleType::U16 => "uint16",
        SampleType::F32 => "float32",
        SampleType::F16 => "float16",
        _ => "unknown",
    }
}

fn is_canonical_numpy_layout(layout: SampleLayout) -> bool {
    matches!(
        layout.sample(),
        SampleType::U8 | SampleType::U16 | SampleType::F32
    ) && matches!(
        layout.order(),
        ChannelOrder::Gray | ChannelOrder::GrayAlpha | ChannelOrder::Rgb | ChannelOrder::Rgba
    )
}

fn canonical_target_format(
    src: &PixelFormat,
    requested_dtype: Option<SampleType>,
    force_srgb: bool,
) -> PyResult<PixelFormat> {
    let sample = match requested_dtype {
        Some(s) => s,
        None => match src.layout().sample() {
            SampleType::U8 => SampleType::U8,
            SampleType::U16 => SampleType::U16,
            SampleType::F32 | SampleType::F16 | SampleType::F64 => SampleType::F32,
            _ => SampleType::U8,
        },
    };
    let order = match src.layout().order() {
        ChannelOrder::Gray => ChannelOrder::Gray,
        ChannelOrder::GrayAlpha => ChannelOrder::GrayAlpha,
        ChannelOrder::Rgb | ChannelOrder::Bgr | ChannelOrder::Rgbx | ChannelOrder::Bgrx => {
            ChannelOrder::Rgb
        }
        ChannelOrder::Rgba | ChannelOrder::Bgra | ChannelOrder::Cmyk => ChannelOrder::Rgba,
        _ => ChannelOrder::Rgba,
    };
    let layout = SampleLayout::new(sample, order);

    let alpha = if order.has_alpha_slot() {
        match src.color().alpha() {
            AlphaMode::Premultiplied => AlphaMode::Premultiplied,
            _ => AlphaMode::Straight,
        }
    } else {
        AlphaMode::None
    };

    let color = if force_srgb {
        let tf = if sample.is_float() {
            Transfer::Linear
        } else {
            Transfer::Srgb
        };
        if matches!(order, ChannelOrder::Gray | ChannelOrder::GrayAlpha) {
            ColorSpace::gray(tf, SignalRange::Full, alpha, None)
        } else {
            ColorSpace::rgb(Primaries::Bt709, tf, SignalRange::Full, alpha, None)
        }
    } else {
        match src.color() {
            ColorSpace::Rgb {
                primaries,
                transfer,
                range,
                diffuse_white,
                ..
            } => {
                let tf = if sample.is_float()
                    && *transfer == Transfer::Srgb
                    && requested_dtype == Some(SampleType::F32)
                {
                    Transfer::Linear
                } else {
                    *transfer
                };
                ColorSpace::rgb(*primaries, tf, *range, alpha, *diffuse_white)
            }
            ColorSpace::Gray {
                transfer,
                range,
                diffuse_white,
                ..
            } => {
                let tf = if sample.is_float()
                    && *transfer == Transfer::Srgb
                    && requested_dtype == Some(SampleType::F32)
                {
                    Transfer::Linear
                } else {
                    *transfer
                };
                ColorSpace::gray(tf, *range, alpha, *diffuse_white)
            }
            ColorSpace::Icc {
                profile, intent, ..
            } => {
                let ch = order.channels() as u8 - u8::from(order.has_alpha_slot());
                if ch == 1 || ch == 3 {
                    ColorSpace::icc(Arc::clone(profile), ch, alpha, *intent)
                } else {
                    ColorSpace::untagged(order.channels() as u8, alpha)
                }
            }
            ColorSpace::Untagged { .. } => ColorSpace::untagged(order.channels() as u8, alpha),
            _ => {
                let tf = if sample.is_float() {
                    Transfer::Linear
                } else {
                    Transfer::Srgb
                };
                if matches!(order, ChannelOrder::Gray | ChannelOrder::GrayAlpha) {
                    ColorSpace::gray(tf, SignalRange::Full, alpha, None)
                } else {
                    ColorSpace::rgb(Primaries::Bt709, tf, SignalRange::Full, alpha, None)
                }
            }
        }
    };

    PixelFormat::new(layout, color)
        .map_err(|e| PyValueError::new_err(format!("pixel format error: {e}")))
}

fn pixel_buf_to_numpy<'py>(py: Python<'py>, buf: &PixelBuf) -> PyResult<Bound<'py, PyAny>> {
    let w = buf.width() as usize;
    let h = buf.height() as usize;
    let ch = buf.format().layout().channels();
    let sample = buf.format().layout().sample();
    let shape: Vec<usize> = if ch == 1 { vec![h, w] } else { vec![h, w, ch] };
    let contiguous = buf
        .as_view()
        .to_contiguous_bytes()
        .map_err(|e| PyValueError::new_err(format!("pixel layout copy failed: {e}")))?;
    match sample {
        SampleType::U8 => {
            let arr = ArrayD::from_shape_vec(shape, contiguous.into_owned())
                .map_err(|e| PyValueError::new_err(e.to_string()))?;
            Ok(arr.into_pyarray(py).into_any())
        }
        SampleType::U16 => {
            let mut out = vec![0u16; h * w * ch];
            bytemuck::cast_slice_mut::<u16, u8>(&mut out).copy_from_slice(&contiguous);
            let arr = ArrayD::from_shape_vec(shape, out)
                .map_err(|e| PyValueError::new_err(e.to_string()))?;
            Ok(arr.into_pyarray(py).into_any())
        }
        SampleType::F32 => {
            let mut out = vec![0f32; h * w * ch];
            bytemuck::cast_slice_mut::<f32, u8>(&mut out).copy_from_slice(&contiguous);
            let arr = ArrayD::from_shape_vec(shape, out)
                .map_err(|e| PyValueError::new_err(e.to_string()))?;
            Ok(arr.into_pyarray(py).into_any())
        }
        other => Err(PyValueError::new_err(format!(
            "unsupported decoded sample type for NumPy export: {other:?}"
        ))),
    }
}

struct ExtractedPixels {
    width: u32,
    height: u32,
    channels: usize,
    bytes: Vec<u8>,
}

fn extract_typed_array<T>(arr: &Bound<'_, PyAny>) -> Option<PyResult<ExtractedPixels>>
where
    T: numpy::Element + bytemuck::Pod,
{
    let ro = arr.extract::<PyReadonlyArrayDyn<'_, T>>().ok()?;
    let (width, height, channels) = match ro.shape() {
        [h, w] => (*w as u32, *h as u32, 1),
        [h, w, c] if (1..=4).contains(c) => (*w as u32, *h as u32, *c),
        shape => {
            return Some(Err(PyValueError::new_err(format!(
                "expected 2D (H, W) or 3D (H, W, 1..=4) array, got shape {shape:?}"
            ))));
        }
    };
    let view = ro.as_array();
    let std_arr = view.as_standard_layout();
    let Some(slice) = std_arr.as_slice() else {
        return Some(Err(PyValueError::new_err(
            "array could not be made contiguous",
        )));
    };
    Some(Ok(ExtractedPixels {
        width,
        height,
        channels,
        bytes: bytemuck::cast_slice::<T, u8>(slice).to_vec(),
    }))
}

fn numpy_to_pixel_buf(
    arr: &Bound<'_, PyAny>,
    primaries: Option<Primaries>,
    transfer: Option<Transfer>,
    icc_profile: Option<&[u8]>,
) -> PyResult<PixelBuf> {
    let (sample, extracted) = if let Some(res) = extract_typed_array::<u8>(arr) {
        (SampleType::U8, res?)
    } else if let Some(res) = extract_typed_array::<u16>(arr) {
        (SampleType::U16, res?)
    } else if let Some(res) = extract_typed_array::<f32>(arr) {
        (SampleType::F32, res?)
    } else {
        return Err(PyTypeError::new_err(
            "expected a NumPy array with dtype uint8, uint16, or float32",
        ));
    };
    let ExtractedPixels {
        width: w,
        height: h,
        channels: ch,
        bytes,
    } = extracted;

    let order = match ch {
        1 => ChannelOrder::Gray,
        2 => ChannelOrder::GrayAlpha,
        3 => ChannelOrder::Rgb,
        4 => ChannelOrder::Rgba,
        _ => unreachable!(),
    };
    let layout = SampleLayout::new(sample, order);
    let alpha = if order.has_alpha_slot() {
        AlphaMode::Straight
    } else {
        AlphaMode::None
    };
    let default_tf = if sample.is_float() {
        Transfer::Linear
    } else {
        Transfer::Srgb
    };
    let color = if let Some(icc) = icc_profile.filter(|b| !b.is_empty())
        && primaries.is_none()
        && transfer.is_none()
        && matches!(ch, 1 | 3 | 4)
    {
        let color_ch = if ch == 1 { 1 } else { 3 };
        ColorSpace::icc(Arc::from(icc), color_ch, alpha, RenderingIntent::Perceptual)
    } else if matches!(ch, 1 | 2) {
        ColorSpace::gray(
            transfer.unwrap_or(default_tf),
            SignalRange::Full,
            alpha,
            None,
        )
    } else {
        ColorSpace::rgb(
            primaries.unwrap_or(Primaries::Bt709),
            transfer.unwrap_or(default_tf),
            SignalRange::Full,
            alpha,
            None,
        )
    };
    let fmt = PixelFormat::new(layout, color).map_err(|e| PyValueError::new_err(e.to_string()))?;
    PixelBuf::from_bytes(bytes, w, h, fmt).map_err(|e| PyValueError::new_err(e.to_string()))
}

fn normalize_decoded_pixels(
    raw_data: &[u8],
    pixels: PixelBuf,
    info: &mut ImageInfo,
    requested_dtype: Option<SampleType>,
    apply_cms: bool,
) -> PyResult<PixelBuf> {
    let mut current = pixels;

    // Optional ICC/CICP color management to sRGB via pure-Rust lcms.
    if apply_cms
        && let Some((src_icc, _dst_icc)) =
            zencodecs::cms::srgb_transform_icc(&info.source_color, Some(raw_data), CmsMode::Compat)
    {
        let target_fmt = canonical_target_format(current.format(), requested_dtype, true)?;
        let src_icc_arc: Arc<[u8]> = Arc::from(src_icc.as_slice());
        let src_fmt = current
            .format()
            .with_icc(Arc::clone(&src_icc_arc), RenderingIntent::Perceptual)
            .unwrap_or_else(|_| current.format().clone());
        let origin = ColorOrigin::from_icc(src_icc_arc);
        let policy = ConvertPolicy::permissive()
            .with_accelerators(zenpixels_convert::accelerators::Accelerators::ALL)
            .with_cms(zencodecs::cms::default_backend())
            .with_alpha(AlphaPolicy::DiscardUnchecked);
        if let Ok(plan) = OutputPlan::build(
            &src_fmt,
            &target_fmt,
            &policy,
            PeakSource::Declared,
            OutputSignaling::Strip,
        ) && let Ok(src_view) = current.as_view().with_format(&src_fmt)
            && let Ok(ready) = plan.execute_view(src_view.with_origin(&origin), &origin)
            && let Ok(owned) = ready.into_parts().0.into_owned()
        {
            current = owned;
            info.source_color.icc_profile = None;
            info.source_color.cicp = Some(Cicp::SRGB);
            return Ok(current);
        }
    }

    // Ensure pixel layout is canonical NumPy order (Gray/GrayA/RGB/RGBA) and requested dtype.
    let can_convert_color = apply_cms
        && !matches!(
            current.format().color(),
            ColorSpace::Untagged { .. }
                | ColorSpace::Rgb {
                    primaries: Primaries::Unknown,
                    ..
                }
                | ColorSpace::Rgb {
                    transfer: Transfer::Unknown,
                    ..
                }
                | ColorSpace::Gray {
                    transfer: Transfer::Unknown,
                    ..
                }
        );

    let needs_dtype = requested_dtype.is_some_and(|req| req != current.format().layout().sample());
    let needs_layout = !is_canonical_numpy_layout(current.format().layout());

    if !can_convert_color && !needs_dtype && !needs_layout {
        return Ok(current);
    }

    let target_fmt = canonical_target_format(current.format(), requested_dtype, can_convert_color)?;
    if current.format() != &target_fmt {
        let policy = ConvertPolicy::permissive()
            .with_accelerators(zenpixels_convert::accelerators::Accelerators::ALL)
            .with_cms(zencodecs::cms::default_backend())
            .with_alpha(AlphaPolicy::DiscardUnchecked);
        current = PixelPlan::convert(&current.as_view(), &target_fmt, &policy)
            .map_err(|e| PyValueError::new_err(format!("pixel format conversion failed: {e}")))?;
        if can_convert_color {
            info.source_color.icc_profile = None;
            info.source_color.cicp = Some(Cicp::SRGB);
        }
    }
    Ok(current)
}

/// Probed header metadata for an encoded image.
#[pyclass(name = "ImageInfo", frozen)]
#[derive(Clone)]
pub struct PyImageInfo {
    info: ImageInfo,
}

#[pymethods]
impl PyImageInfo {
    #[getter]
    fn width(&self) -> u32 {
        self.info.width
    }

    #[getter]
    fn height(&self) -> u32 {
        self.info.height
    }

    #[getter]
    fn format(&self) -> String {
        format_name(self.info.format)
    }

    #[getter]
    fn mime_type(&self) -> &'static str {
        self.info.format.mime_type()
    }

    #[getter]
    fn has_alpha(&self) -> bool {
        self.info.has_alpha
    }

    #[getter]
    fn bit_depth(&self) -> Option<u8> {
        self.info.source_color.bit_depth
    }

    #[getter]
    fn channel_count(&self) -> Option<u8> {
        self.info.source_color.channel_count
    }

    #[getter]
    fn is_progressive(&self) -> bool {
        self.info.is_progressive
    }

    #[getter]
    fn is_animated(&self) -> bool {
        matches!(self.info.sequence, ImageSequence::Animation { .. })
    }

    #[getter]
    fn frame_count(&self) -> Option<u32> {
        match self.info.sequence {
            ImageSequence::Single => Some(1),
            ImageSequence::Animation { frame_count, .. } => frame_count,
            ImageSequence::Multi { image_count, .. } => image_count,
            _ => None,
        }
    }

    #[getter]
    fn orientation(&self) -> u8 {
        self.info.orientation.to_exif()
    }

    #[getter]
    fn has_gain_map(&self) -> bool {
        self.info.supplements.gain_map
    }

    #[getter]
    fn icc_profile<'py>(&self, py: Python<'py>) -> Option<Bound<'py, PyBytes>> {
        self.info
            .source_color
            .icc_profile
            .as_deref()
            .map(|b| PyBytes::new(py, b))
    }

    #[getter]
    fn exif<'py>(&self, py: Python<'py>) -> Option<Bound<'py, PyBytes>> {
        self.info
            .embedded_metadata
            .exif
            .as_deref()
            .map(|b| PyBytes::new(py, b))
    }

    #[getter]
    fn xmp<'py>(&self, py: Python<'py>) -> Option<Bound<'py, PyBytes>> {
        self.info
            .embedded_metadata
            .xmp
            .as_deref()
            .map(|b| PyBytes::new(py, b))
    }

    #[getter]
    fn cicp(&self) -> Option<(u8, u8, u8, bool)> {
        self.info.source_color.cicp.map(|c| {
            (
                c.color_primaries,
                c.transfer_characteristics,
                c.matrix_coefficients,
                c.full_range,
            )
        })
    }

    fn __repr__(&self) -> String {
        format!(
            "ImageInfo({}x{}, format={:?}, alpha={}, animated={}, orientation={})",
            self.info.width,
            self.info.height,
            self.format(),
            self.info.has_alpha,
            self.is_animated(),
            self.orientation()
        )
    }
}

/// Decoded image holding canonical pixels + full color and container metadata.
#[pyclass(name = "DecodedImage", frozen)]
pub struct PyDecodedImage {
    pixels: PixelBuf,
    info: ImageInfo,
}

#[pymethods]
impl PyDecodedImage {
    #[getter]
    fn width(&self) -> u32 {
        self.pixels.width()
    }

    #[getter]
    fn height(&self) -> u32 {
        self.pixels.height()
    }

    #[getter]
    fn channels(&self) -> usize {
        self.pixels.format().layout().channels()
    }

    #[getter]
    fn dtype(&self) -> &'static str {
        dtype_str(self.pixels.format().layout().sample())
    }

    #[getter]
    fn format(&self) -> String {
        format_name(self.info.format)
    }

    #[getter]
    fn pixel_format(&self) -> String {
        format!("{:?}", self.pixels.format().layout())
    }

    #[getter]
    fn primaries(&self) -> &'static str {
        match self.pixels.format().color() {
            ColorSpace::Rgb { primaries, .. } => primaries_str(*primaries),
            _ => "unknown",
        }
    }

    #[getter]
    fn transfer(&self) -> &'static str {
        match self.pixels.format().color() {
            ColorSpace::Rgb { transfer, .. } | ColorSpace::Gray { transfer, .. } => {
                transfer_str(*transfer)
            }
            _ => "unknown",
        }
    }

    #[getter]
    fn is_hdr(&self) -> bool {
        let tf_hdr = matches!(
            self.pixels.format().color(),
            ColorSpace::Rgb {
                transfer: Transfer::Pq | Transfer::Hlg(_) | Transfer::Linear,
                ..
            } | ColorSpace::Gray {
                transfer: Transfer::Pq | Transfer::Hlg(_) | Transfer::Linear,
                ..
            }
        );
        tf_hdr || self.pixels.format().layout().sample().is_float()
    }

    #[getter]
    fn info(&self) -> PyImageInfo {
        PyImageInfo {
            info: self.info.clone(),
        }
    }

    #[getter]
    fn orientation(&self) -> u8 {
        self.info.orientation.to_exif()
    }

    #[getter]
    fn icc_profile<'py>(&self, py: Python<'py>) -> Option<Bound<'py, PyBytes>> {
        self.info
            .source_color
            .icc_profile
            .as_deref()
            .map(|b| PyBytes::new(py, b))
    }

    #[getter]
    fn exif<'py>(&self, py: Python<'py>) -> Option<Bound<'py, PyBytes>> {
        self.info
            .embedded_metadata
            .exif
            .as_deref()
            .map(|b| PyBytes::new(py, b))
    }

    #[getter]
    fn xmp<'py>(&self, py: Python<'py>) -> Option<Bound<'py, PyBytes>> {
        self.info
            .embedded_metadata
            .xmp
            .as_deref()
            .map(|b| PyBytes::new(py, b))
    }

    #[getter]
    fn cicp(&self) -> Option<(u8, u8, u8, bool)> {
        self.info.source_color.cicp.map(|c| {
            (
                c.color_primaries,
                c.transfer_characteristics,
                c.matrix_coefficients,
                c.full_range,
            )
        })
    }

    /// Return decoded pixels as a NumPy ndarray (H, W) or (H, W, C).
    #[getter]
    fn pixels<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        pixel_buf_to_numpy(py, &self.pixels)
    }

    /// Return decoded pixels as a NumPy ndarray (alias for `.pixels`).
    fn to_numpy<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        pixel_buf_to_numpy(py, &self.pixels)
    }

    /// NumPy `__array__` protocol so `np.asarray(img)` works directly.
    #[pyo3(signature = (dtype=None, copy=None))]
    fn __array__<'py>(
        &self,
        py: Python<'py>,
        dtype: Option<&Bound<'py, PyAny>>,
        copy: Option<bool>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let _ = copy;
        let arr = pixel_buf_to_numpy(py, &self.pixels)?;
        if let Some(dt) = dtype {
            arr.call_method1("astype", (dt,))
        } else {
            Ok(arr)
        }
    }

    fn __repr__(&self) -> String {
        format!(
            "DecodedImage({}x{}, channels={}, dtype={}, format={:?})",
            self.width(),
            self.height(),
            self.channels(),
            self.dtype(),
            self.format()
        )
    }
}

/// One frame from an animated image (GIF, WebP, APNG, AVIF, JXL).
#[pyclass(name = "AnimationFrame", frozen)]
pub struct PyAnimationFrame {
    pixels: PixelBuf,
    duration_ms: u32,
    frame_index: u32,
}

#[pymethods]
impl PyAnimationFrame {
    #[getter]
    fn width(&self) -> u32 {
        self.pixels.width()
    }

    #[getter]
    fn height(&self) -> u32 {
        self.pixels.height()
    }

    #[getter]
    fn duration_ms(&self) -> u32 {
        self.duration_ms
    }

    #[getter]
    fn frame_index(&self) -> u32 {
        self.frame_index
    }

    #[getter]
    fn pixels<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        pixel_buf_to_numpy(py, &self.pixels)
    }

    fn __repr__(&self) -> String {
        format!(
            "AnimationFrame(index={}, {}x{}, duration_ms={})",
            self.frame_index,
            self.width(),
            self.height(),
            self.duration_ms
        )
    }
}

#[pyfunction]
#[pyo3(signature = (data, *, format=None, max_width=None, max_height=None, max_pixels=None))]
fn probe_bytes(
    py: Python<'_>,
    data: &[u8],
    format: Option<&str>,
    max_width: Option<u32>,
    max_height: Option<u32>,
    max_pixels: Option<u64>,
) -> PyResult<PyImageInfo> {
    let owned = data.to_vec();
    let fmt = format.map(parse_format).transpose()?;
    let limits = build_limits(max_width, max_height, max_pixels, None, None);

    let info = py.detach(move || {
        let mut req = DecodeRequest::new(&owned);
        if let Some(f) = fmt {
            req = req.with_format(f);
        }
        if let Some(lim) = limits {
            req = req.with_limits(lim);
        }
        req.probe()
    });
    info.map(|info| PyImageInfo { info }).map_err(map_codec_err)
}

#[pyfunction]
#[pyo3(signature = (
    data,
    *,
    format=None,
    dtype=None,
    orientation="correct",
    cms=false,
    hdr_gain_map=false,
    max_width=None,
    max_height=None,
    max_pixels=None,
    max_memory_bytes=None,
))]
#[allow(clippy::too_many_arguments)]
fn decode_bytes(
    py: Python<'_>,
    data: &[u8],
    format: Option<&str>,
    dtype: Option<&str>,
    orientation: &str,
    cms: bool,
    hdr_gain_map: bool,
    max_width: Option<u32>,
    max_height: Option<u32>,
    max_pixels: Option<u64>,
    max_memory_bytes: Option<u64>,
) -> PyResult<PyDecodedImage> {
    let owned = data.to_vec();
    let fmt = format.map(parse_format).transpose()?;
    let requested_dtype = dtype.map(parse_dtype).transpose()?;
    let orient_hint = parse_orientation_hint(orientation)?;
    let limits = build_limits(max_width, max_height, max_pixels, max_memory_bytes, None);

    let result = py.detach(move || -> PyResult<(PixelBuf, ImageInfo)> {
        let mut req = DecodeRequest::new(&owned).with_orientation(orient_hint);
        if let Some(f) = fmt {
            req = req.with_format(f);
        }
        if let Some(lim) = limits {
            req = req.with_limits(lim);
        }
        if hdr_gain_map {
            req = req.reconstruct_gain_map_hdr(None);
        }
        let output = req.decode_full_frame().map_err(map_codec_err)?;
        let mut info = output.info().clone();
        let pixels = output.into_buffer();
        let normalized = normalize_decoded_pixels(&owned, pixels, &mut info, requested_dtype, cms)?;
        Ok((normalized, info))
    })?;

    Ok(PyDecodedImage {
        pixels: result.0,
        info: result.1,
    })
}

struct EncodeParams {
    format: ImageFormat,
    quality: Option<f32>,
    lossless: bool,
    effort: Option<u32>,
    speed: Option<EncodeSpeed>,
    metadata: Option<Metadata>,
    metadata_policy: MetadataPolicy,
    avif_backend: Option<Av1Backend>,
    chroma_subsampling: Option<ChromaSubsampling>,
    progressive: Option<bool>,
    max_memory_bytes: Option<u64>,
}

fn encode_pixel_buf(py: Python<'_>, buf: PixelBuf, params: EncodeParams) -> PyResult<Vec<u8>> {
    let limits = build_limits(None, None, None, params.max_memory_bytes, None);
    let codec_cfg = build_codec_config(
        params.format,
        params.quality,
        params.avif_backend,
        params.chroma_subsampling,
        params.progressive,
    );

    py.detach(move || {
        let mut req = EncodeRequest::new(params.format)
            .with_lossless(params.lossless)
            .with_metadata_policy(params.metadata_policy);
        if let Some(q) = params.quality {
            req = req.with_quality(q);
        }
        if let Some(e) = params.effort {
            req = req.with_effort(e);
        }
        if let Some(s) = params.speed {
            req = req.with_speed(s);
        }
        if let Some(meta) = params.metadata {
            req = req.with_metadata(meta);
        }
        if let Some(lim) = limits {
            req = req.with_limits(lim);
        }
        if let Some(ref cfg) = codec_cfg {
            req = req.with_codec_config(cfg);
        }
        req.encode(buf.as_view())
            .map(|out| out.into_vec())
            .map_err(map_codec_err)
    })
}

#[pyfunction]
#[pyo3(signature = (
    image,
    format,
    *,
    quality=None,
    lossless=false,
    effort=None,
    speed=None,
    icc_profile=None,
    exif=None,
    xmp=None,
    cicp=None,
    metadata_policy="preserve",
    avif_backend=None,
    chroma_subsampling=None,
    progressive=None,
    max_memory_bytes=None,
))]
#[allow(clippy::too_many_arguments)]
fn encode_pixels<'py>(
    py: Python<'py>,
    image: &Bound<'py, PyAny>,
    format: &str,
    quality: Option<f32>,
    lossless: bool,
    effort: Option<u32>,
    speed: Option<&str>,
    icc_profile: Option<&[u8]>,
    exif: Option<&[u8]>,
    xmp: Option<&[u8]>,
    cicp: Option<(u8, u8, u8, bool)>,
    metadata_policy: &str,
    avif_backend: Option<&str>,
    chroma_subsampling: Option<&str>,
    progressive: Option<bool>,
    max_memory_bytes: Option<u64>,
) -> PyResult<Bound<'py, PyBytes>> {
    let fmt = parse_format(format)?;
    let parsed_speed = speed.map(parse_speed).transpose()?;
    let parsed_policy = parse_metadata_policy(metadata_policy)?;
    let parsed_backend = avif_backend.map(parse_avif_backend).transpose()?;
    let parsed_subs = chroma_subsampling.map(parse_subsampling).transpose()?;

    let (buf, mut meta, mut has_meta) =
        if let Ok(decoded) = image.extract::<PyRef<'_, PyDecodedImage>>() {
            (decoded.pixels.clone(), decoded.info.metadata(), true)
        } else {
            let (primaries, transfer) = if let Some((p, t, _, _)) = cicp {
                (Primaries::from_cicp(p), Transfer::from_cicp(t))
            } else {
                (None, None)
            };
            (
                numpy_to_pixel_buf(image, primaries, transfer, icc_profile)?,
                Metadata::none(),
                false,
            )
        };

    if let Some(icc) = icc_profile {
        meta = meta.with_icc(icc.to_vec());
        has_meta = true;
    }
    if let Some(ex) = exif {
        meta = meta.with_exif(ex.to_vec());
        has_meta = true;
    }
    if let Some(xm) = xmp {
        meta = meta.with_xmp(xm.to_vec());
        has_meta = true;
    }
    if let Some((p, t, m, r)) = cicp {
        meta = meta.with_cicp(Cicp::new(p, t, m, r));
        has_meta = true;
    }

    let bytes = encode_pixel_buf(
        py,
        buf,
        EncodeParams {
            format: fmt,
            quality,
            lossless,
            effort,
            speed: parsed_speed,
            metadata: has_meta.then_some(meta),
            metadata_policy: parsed_policy,
            avif_backend: parsed_backend,
            chroma_subsampling: parsed_subs,
            progressive,
            max_memory_bytes,
        },
    )?;
    Ok(PyBytes::new(py, &bytes))
}

#[pyfunction]
#[pyo3(signature = (
    data,
    format,
    *,
    quality=None,
    lossless=false,
    effort=None,
    metadata_policy="preserve",
    allow_first_frame=false,
    convert_to_srgb=false,
    max_pixels=None,
    max_memory_bytes=None,
))]
#[allow(clippy::too_many_arguments)]
fn transcode_bytes<'py>(
    py: Python<'py>,
    data: &[u8],
    format: &str,
    quality: Option<f32>,
    lossless: bool,
    effort: Option<u32>,
    metadata_policy: &str,
    allow_first_frame: bool,
    convert_to_srgb: bool,
    max_pixels: Option<u64>,
    max_memory_bytes: Option<u64>,
) -> PyResult<Bound<'py, PyBytes>> {
    let owned = data.to_vec();
    let target_fmt = parse_format(format)?;
    let parsed_policy = parse_metadata_policy(metadata_policy)?;
    let limits = build_limits(None, None, max_pixels, max_memory_bytes, None);

    let out = py.detach(move || -> PyResult<Vec<u8>> {
        // Fast lossless JPEG <-> JXL coefficient-domain paths when explicitly requested.
        if lossless
            && !convert_to_srgb
            && let Ok(src_info) = zencodecs::from_bytes(&owned)
        {
            if src_info.format == ImageFormat::Jpeg && target_fmt == ImageFormat::Jxl {
                let eff = effort.unwrap_or(7).min(9) as u8;
                return zencodecs::transcode_jpeg_to_jxl_lossless(&owned, eff)
                    .map(|o| o.data)
                    .map_err(map_codec_err);
            }
            if src_info.format == ImageFormat::Jxl
                && target_fmt == ImageFormat::Jpeg
                && let Some(jpeg) =
                    zencodecs::reconstruct_jpeg_from_jxl(&owned).map_err(map_codec_err)?
            {
                return Ok(jpeg);
            }
        }

        let mut decision = match quality {
            Some(q) => FormatDecision::for_format_quality(target_fmt, q),
            None => FormatDecision::for_format(target_fmt),
        };
        if lossless {
            decision = decision.with_lossless(true);
        }
        if let Some(e) = effort {
            decision.quality = decision.quality.with_effort(e);
        }

        let mut opts = TranscodeOptions::new()
            .with_metadata_policy(parsed_policy)
            .with_animation(if allow_first_frame {
                AnimationPolicy::FirstFrame
            } else {
                AnimationPolicy::Refuse
            });
        if convert_to_srgb {
            opts = opts.with_color(TranscodeColor::Srgb8);
        }
        if let Some(lim) = limits {
            opts = opts.with_limits(lim);
        }
        let registry = AllowedFormats::all();
        zencodecs::transcode(&owned, &decision, &opts, &registry)
            .map(|o| o.data)
            .map_err(map_codec_err)
    })?;

    Ok(PyBytes::new(py, &out))
}

#[pyfunction]
#[pyo3(signature = (data, *, format=None, max_frames=None, max_pixels=None))]
fn decode_frames_bytes(
    py: Python<'_>,
    data: &[u8],
    format: Option<&str>,
    max_frames: Option<u32>,
    max_pixels: Option<u64>,
) -> PyResult<Vec<PyAnimationFrame>> {
    let owned = data.to_vec();
    let fmt = format.map(parse_format).transpose()?;
    let limits = build_limits(None, None, max_pixels, None, max_frames);

    py.detach(move || {
        let mut req = DecodeRequest::new(&owned);
        if let Some(f) = fmt {
            req = req.with_format(f);
        }
        if let Some(lim) = limits {
            req = req.with_limits(lim);
        }
        let mut decoder = req.animation_frame_decoder().map_err(map_codec_err)?;
        let mut frames = Vec::new();
        while let Some(frame) = decoder
            .render_next_frame_owned(None)
            .map_err(|e| PyCodecError::new_err(e.to_string()))?
        {
            let dur = frame.duration();
            let duration_ms = ((u128::from(dur.numerator()) * 1000
                + u128::from(dur.denominator()) / 2)
                / u128::from(dur.denominator()))
            .min(u128::from(u32::MAX)) as u32;
            let frame_index = frame.frame_index();
            let raw_buf = frame.into_buffer();
            let target_fmt = canonical_target_format(raw_buf.format(), None, false)?;
            let pixels = if raw_buf.format().layout() != target_fmt.layout() {
                let policy = ConvertPolicy::permissive()
                    .with_accelerators(zenpixels_convert::accelerators::Accelerators::ALL)
                    .with_alpha(AlphaPolicy::DiscardUnchecked);
                PixelPlan::convert(&raw_buf.as_view(), &target_fmt, &policy)
                    .map_err(|e| PyValueError::new_err(e.to_string()))?
            } else {
                raw_buf
            };
            frames.push(PyAnimationFrame {
                pixels,
                duration_ms,
                frame_index,
            });
            if let Some(max_f) = max_frames
                && frames.len() >= max_f as usize
            {
                break;
            }
        }
        Ok(frames)
    })
}

#[pyfunction]
#[pyo3(signature = (
    frames,
    durations_ms,
    format,
    *,
    loop_count=Some(0),
    quality=None,
    lossless=false,
    effort=None,
    speed=None,
))]
#[allow(clippy::too_many_arguments)]
fn encode_animation_arrays<'py>(
    py: Python<'py>,
    frames: Vec<Bound<'py, PyAny>>,
    durations_ms: Vec<u32>,
    format: &str,
    loop_count: Option<u32>,
    quality: Option<f32>,
    lossless: bool,
    effort: Option<u32>,
    speed: Option<&str>,
) -> PyResult<Bound<'py, PyBytes>> {
    if frames.is_empty() {
        return Err(PyInvalidInputError::new_err(
            "encode_animation requires at least one frame",
        ));
    }
    if frames.len() != durations_ms.len() {
        return Err(PyInvalidInputError::new_err(
            "frames and durations_ms must have equal length",
        ));
    }
    let fmt = parse_format(format)?;
    let parsed_speed = speed.map(parse_speed).transpose()?;

    let mut bufs = Vec::with_capacity(frames.len());
    for frame in &frames {
        let mut buf = numpy_to_pixel_buf(frame, None, None, None)?;
        // Animation encoders uniformly accept RGBA8 sRGB (and GIF/APNG/WebP/AVIF/JXL all handle it).
        if *buf.format() != PixelFormat::RGBA8_SRGB {
            let policy = ConvertPolicy::permissive()
                .with_accelerators(zenpixels_convert::accelerators::Accelerators::ALL);
            buf = PixelPlan::convert(&buf.as_view(), &PixelFormat::RGBA8_SRGB, &policy)
                .map_err(|e| PyValueError::new_err(format!("frame conversion failed: {e}")))?;
        }
        bufs.push(buf);
    }

    let canvas_w = bufs[0].width();
    let canvas_h = bufs[0].height();
    for (i, b) in bufs.iter().enumerate().skip(1) {
        if b.width() != canvas_w || b.height() != canvas_h {
            return Err(PyInvalidInputError::new_err(format!(
                "frame {i} dimensions {}x{} do not match frame 0 ({canvas_w}x{canvas_h})",
                b.width(),
                b.height()
            )));
        }
    }

    let out = py.detach(move || -> PyResult<Vec<u8>> {
        let mut req = EncodeRequest::new(fmt)
            .with_lossless(lossless)
            .with_loop_count(loop_count);
        if let Some(q) = quality {
            req = req.with_quality(q);
        }
        if let Some(e) = effort {
            req = req.with_effort(e);
        }
        if let Some(s) = parsed_speed {
            req = req.with_speed(s);
        }
        let mut enc = req
            .animation_frame_encoder(canvas_w, canvas_h)
            .map_err(map_codec_err)?;
        let _ = enc.begin(
            canvas_w,
            canvas_h,
            PixelFormat::RGBA8_SRGB,
            Some(bufs.len() as u32),
        );
        for (buf, ms) in bufs.iter().zip(durations_ms.iter()) {
            let view: PixelView<'_> = buf.as_view();
            enc.push_frame(view, FrameDuration::from_millis(*ms), None)
                .map_err(|e| PyCodecError::new_err(e.to_string()))?;
        }
        let encoded = enc
            .finish(None)
            .map_err(|e| PyCodecError::new_err(e.to_string()))?;
        Ok(encoded.into_vec())
    })?;

    Ok(PyBytes::new(py, &out))
}

/// Return a dict mapping format name -> {"decode", "encode", "animation_decode", "animation_encode"}.
#[pyfunction]
fn supported_formats<'py>(py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
    let reg = AllowedFormats::all();
    let result = PyDict::new(py);
    let known = [
        ImageFormat::Jpeg,
        ImageFormat::Png,
        ImageFormat::WebP,
        ImageFormat::Gif,
        ImageFormat::Avif,
        ImageFormat::Jxl,
        ImageFormat::Heic,
        ImageFormat::Tiff,
        ImageFormat::Bmp,
        ImageFormat::Qoi,
        ImageFormat::Tga,
        ImageFormat::Pnm,
        ImageFormat::Hdr,
        ImageFormat::Farbfeld,
    ];
    for fmt in known {
        let caps = PyDict::new(py);
        let can_dec = reg.can_decode(fmt);
        let can_enc = reg.can_encode(fmt);
        let anim_dec = can_dec && fmt.supports_animation();
        let anim_enc = can_enc
            && matches!(
                fmt,
                ImageFormat::Gif
                    | ImageFormat::WebP
                    | ImageFormat::Png
                    | ImageFormat::Avif
                    | ImageFormat::Jxl
            );
        caps.set_item("decode", can_dec)?;
        caps.set_item("encode", can_enc)?;
        caps.set_item("animation_decode", anim_dec)?;
        caps.set_item("animation_encode", anim_enc)?;
        result.set_item(format_name(fmt), caps)?;
    }
    Ok(result)
}

#[pymodule]
fn _zencodecs(py: Python<'_>, m: &Bound<'_, PyModule>) -> PyResult<()> {
    zenpixels_convert::accelerators::enable_all();
    m.add("CodecError", py.get_type::<PyCodecError>())?;
    m.add(
        "UnrecognizedFormatError",
        py.get_type::<PyUnrecognizedFormatError>(),
    )?;
    m.add(
        "UnsupportedFormatError",
        py.get_type::<PyUnsupportedFormatError>(),
    )?;
    m.add("LimitExceededError", py.get_type::<PyLimitExceededError>())?;
    m.add("InvalidInputError", py.get_type::<PyInvalidInputError>())?;

    m.add_class::<PyImageInfo>()?;
    m.add_class::<PyDecodedImage>()?;
    m.add_class::<PyAnimationFrame>()?;

    m.add_function(wrap_pyfunction!(probe_bytes, m)?)?;
    m.add_function(wrap_pyfunction!(decode_bytes, m)?)?;
    m.add_function(wrap_pyfunction!(encode_pixels, m)?)?;
    m.add_function(wrap_pyfunction!(transcode_bytes, m)?)?;
    m.add_function(wrap_pyfunction!(decode_frames_bytes, m)?)?;
    m.add_function(wrap_pyfunction!(encode_animation_arrays, m)?)?;
    m.add_function(wrap_pyfunction!(supported_formats, m)?)?;
    Ok(())
}
