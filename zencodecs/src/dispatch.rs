//! Dynamic encoder dispatch.
//!
//! Provides [`build_encoder`] factory that creates a type-erased encoder closure
//! for any supported format. Each codec's `Encoder` trait impl handles pixel
//! format dispatch internally.

use crate::config::CodecConfig;
use crate::error::Result;
use crate::macros::dispatch_format;
use crate::{CodecError, ImageFormat, Limits, Metadata, SharedPulse};
use alloc::boxed::Box;
use whereat::at;
use zencodec::encode::EncodeOutput;
use zenpixels::{PixelFormat, PixelView, PixelViewMut};

/// Encoding parameters extracted from [`EncodeRequest`](crate::EncodeRequest).
// Every field is read by some encoder; with only decoders compiled the request
// still carries them, unread.
#[cfg_attr(
    not(any(
        feature = "jpeg",
        feature = "webp",
        feature = "gif",
        feature = "png",
        feature = "avif-encode",
        feature = "jxl-encode",
        feature = "bitmaps",
        feature = "bitmaps-bmp",
        feature = "bitmaps-qoi",
        feature = "bitmaps-tga",
        feature = "bitmaps-hdr",
        feature = "tiff"
    )),
    allow(dead_code)
)]
pub(crate) struct EncodeParams<'a> {
    // Read by the encoders that map quality and effort; bitmap formats take neither.
    #[cfg_attr(
        not(any(
            feature = "jpeg",
            feature = "webp",
            feature = "gif",
            feature = "png",
            feature = "avif-encode",
            feature = "jxl-encode"
        )),
        allow(dead_code)
    )]
    pub quality: Option<f32>,
    #[cfg_attr(
        not(any(
            feature = "jpeg",
            feature = "webp",
            feature = "gif",
            feature = "png",
            feature = "avif-encode",
            feature = "jxl-encode",
            feature = "tiff"
        )),
        allow(dead_code)
    )]
    pub effort: Option<u32>,
    #[allow(dead_code)] // Not every compiled codec has a lossless configuration.
    pub lossless: bool,
    pub prefer_streaming: bool,
    pub metadata: Option<Metadata>,
    /// Retention policy applied to `metadata` before handing it to the codec.
    pub metadata_policy: zencodec::MetadataPolicy,
    // The bitmap formats have no per-codec configuration.
    #[cfg_attr(
        not(any(
            feature = "jpeg",
            feature = "webp",
            feature = "png",
            feature = "avif-encode",
            feature = "jxl-encode",
            feature = "gif",
            feature = "tiff"
        )),
        allow(dead_code)
    )]
    pub codec_config: Option<&'a CodecConfig>,
    pub limits: Option<&'a Limits>,
    pub pulse: SharedPulse,
    pub encode_policy: Option<zencodec::encode::EncodePolicy>,
    pub orientation_mode: Option<zencodec::encode::EncodeOrientation>,
    #[cfg(feature = "tonemap")]
    pub tone_map_policy: crate::ToneMapPolicy,
    #[cfg(feature = "tonemap")]
    pub tone_map_peak: crate::ToneMapPeak,
    /// Explicit color signal to emit (e.g. a source `source_color` resolved from
    /// an ICC profile that the pixel descriptor's color-space enum can't carry).
    /// Currently honored by the PNG encoder (cICP chunk). `None` lets the encoder
    /// derive color from the pixel descriptor as before.
    #[allow(dead_code)] // Consumed by the optional PNG arm.
    pub cicp: Option<zencodec::Cicp>,
}

/// Fold `Metadata::orientation` into the EXIF blob for formats whose only
/// orientation carrier is EXIF (zenpipe#36, gap 1).
///
/// JPEG, PNG, and WebP have no native orientation field; their decoders
/// normalize the EXIF Orientation tag into `info.orientation`, so a caller
/// who sets `Metadata::with_orientation(..)` with no EXIF blob would see the
/// field silently dropped. When the field is non-identity: no blob → author
/// a minimal TIFF with just the Orientation tag; a blob without the tag →
/// insert it; a blob that already carries the tag → untouched (the codec
/// boundary's `MetadataPolicy` reconciles it to the field). Formats with a
/// native carrier (AVIF irot/imir, JXL codestream orientation — where EXIF
/// orientation is *not* authoritative) are left alone.
///
/// Only the precomputed gain-map path uses it: that path encodes the caller's
/// pixels and gain map unrotated. Ordinary encodes bake orientation into the
/// pixels instead (`crate::orient_fit`).
#[cfg(any(
    test,
    feature = "jpeg-ultrahdr",
    feature = "avif-encode",
    all(feature = "jxl-encode", feature = "jxl-decode"),
    feature = "checked-transcode"
))]
#[allow(deprecated)] // Preserve the existing serializer on this compatibility path.
pub(crate) fn fold_orientation_into_exif(meta: Metadata, format: ImageFormat) -> Metadata {
    use zenmeta::exif::{Exif, TextEncoding};
    if meta.orientation == zencodec::Orientation::Identity
        || !matches!(
            format,
            ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP
        )
    {
        return meta;
    }
    let authored = match meta.exif.as_deref() {
        None => {
            let mut e = Exif::new(TextEncoding::Ascii);
            e.set_orientation(meta.orientation);
            Some(zenmeta::exif::serialize(&e))
        }
        Some(blob) => match Exif::parse(blob) {
            // Tag present: the policy layer reconciles it to the field.
            Some(e) if e.orientation().is_some() => None,
            Some(mut e) => {
                e.set_orientation(meta.orientation);
                Some(zenmeta::exif::serialize(&e))
            }
            // Malformed blob: leave it to the codec's own handling.
            None => None,
        },
    };
    match authored {
        Some(bytes) => meta.with_exif(bytes),
        None => meta,
    }
}

/// Type-erased one-shot encode closure.
pub(crate) type EncodeFn<'a> = Box<dyn FnOnce(PixelView<'_>) -> Result<EncodeOutput> + 'a>;

/// A built encoder: a closure that encodes pixels + its supported pixel formats.
pub(crate) struct BuiltEncoder<'a> {
    pub encoder: EncodeFn<'a>,
    /// Read only by the gain-map encodes; the closure negotiates its own.
    #[cfg_attr(
        not(any(
            feature = "jpeg-ultrahdr",
            feature = "avif-encode",
            all(feature = "jxl-encode", feature = "jxl-decode")
        )),
        allow(dead_code)
    )]
    pub supported: &'static [PixelFormat],
}

/// Normalize `Transfer::Unknown` / `Primaries::Unknown` to standard defaults
/// (`Bt709`, `Srgb` for integer / `Linear` for float) when converting or
/// negotiating formats under `zenpixels 0.5`'s strict unknown-transfer rules.
pub(crate) fn normalize_unknown_format(fmt: &PixelFormat) -> Option<PixelFormat> {
    let default_tf = if fmt.layout().sample().is_float() {
        zenpixels::Transfer::Linear
    } else {
        zenpixels::Transfer::Srgb
    };
    let color = match &fmt.color() {
        zenpixels::ColorSpace::Rgb {
            primaries,
            transfer,
            range,
            alpha,
            diffuse_white,
            ..
        } if *primaries == zenpixels::Primaries::Unknown
            || *transfer == zenpixels::Transfer::Unknown =>
        {
            zenpixels::ColorSpace::rgb(
                if *primaries == zenpixels::Primaries::Unknown {
                    zenpixels::Primaries::Bt709
                } else {
                    *primaries
                },
                if *transfer == zenpixels::Transfer::Unknown {
                    default_tf
                } else {
                    *transfer
                },
                *range,
                *alpha,
                *diffuse_white,
            )
        }
        zenpixels::ColorSpace::RgbCustom {
            transfer: zenpixels::Transfer::Unknown,
            ..
        } => fmt.color().clone().with_transfer(default_tf),
        zenpixels::ColorSpace::Gray {
            transfer: zenpixels::Transfer::Unknown,
            range,
            alpha,
            diffuse_white,
            ..
        } => zenpixels::ColorSpace::gray(default_tf, *range, *alpha, *diffuse_white),
        _ => return None,
    };
    PixelFormat::new(fmt.layout(), color).ok()
}

fn relabel_view_zero_copy<'a>(pixels: PixelView<'a>, format: PixelFormat) -> PixelView<'a> {
    let origin = pixels.origin().cloned();
    let claims = pixels.attached_claims();
    let mut out = pixels
        .with_format(format)
        .expect("relabeling view preserves layout and geometry")
        .with_assumed_claims(claims);
    if let Some(origin) = origin {
        out = out.with_origin_owned(origin);
    }
    out
}

/// Relabel `ColorSpace::Icc` to its matching parametric carrier layout ONLY when
/// `has_icc_meta` is true (i.e. `color_fit` retained the ICC profile on an
/// ICC-capable target so the encoder writes the samples verbatim alongside the
/// embedded profile). When `has_icc_meta` is false, returns `None` so `ColorSpace::Icc`
/// is converted honestly via CMS instead of relabeled as sRGB.
fn relabel_icc_for_carrier(fmt: &PixelFormat, has_icc_meta: bool) -> Option<PixelFormat> {
    if !has_icc_meta {
        return None;
    }
    let zenpixels::ColorSpace::Icc { alpha, .. } = *fmt.color() else {
        return None;
    };
    let transfer = match fmt.layout().sample() {
        zenpixels::SampleType::F32 => zenpixels::Transfer::Linear,
        _ => zenpixels::Transfer::Srgb,
    };
    let color = if fmt.layout().order().is_gray_family() {
        zenpixels::ColorSpace::gray(transfer, zenpixels::SignalRange::Full, alpha, None)
    } else {
        zenpixels::ColorSpace::rgb(
            zenpixels::Primaries::Bt709,
            transfer,
            zenpixels::SignalRange::Full,
            alpha,
            None,
        )
    };
    PixelFormat::new(fmt.layout(), color).ok()
}

/// Build the permissive conversion policy used at codec encode boundaries,
/// with SIMD accelerators and (when enabled) the default CMS backend.
fn encode_adapt_policy() -> zenpixels_convert::ConvertPolicy {
    #[allow(unused_mut)]
    let mut policy = zenpixels_convert::ConvertPolicy::permissive()
        .with_accelerators(crate::DEFAULT_ACCELERATORS);
    #[cfg(feature = "cms")]
    {
        policy = policy.with_cms(crate::cms::default_backend());
    }
    policy
}

/// Normalize `Transfer::Unknown` / `Primaries::Unknown` before calling
/// `adapt_for_encode` when the encoder's `supported` list does not directly
/// match the view's format.
pub(crate) fn normalize_unknown_for_encode<'a>(
    pixels: PixelView<'a>,
    supported: &[PixelFormat],
) -> PixelView<'a> {
    if supported.contains(pixels.format()) {
        return pixels;
    }
    match normalize_unknown_format(pixels.format()) {
        Some(norm) => relabel_view_zero_copy(pixels, norm),
        None => pixels,
    }
}

/// For PNG encodes carrying explicit job-level ICC/CICP metadata, `zenpng`'s
/// `bind_color` treats `ColorSpace::Rgb { Bt709, Srgb }` as an explicit sRGB
/// CICP claim that contradicts non-sRGB metadata, whereas `ColorSpace::Untagged`
/// lets the job's metadata govern the written color chunks.
fn untag_format_for_png_metadata(fmt: &PixelFormat) -> Option<PixelFormat> {
    match *fmt.color() {
        zenpixels::ColorSpace::Rgb {
            primaries: zenpixels::Primaries::Bt709 | zenpixels::Primaries::Unknown,
            transfer: zenpixels::Transfer::Srgb | zenpixels::Transfer::Unknown,
            range: zenpixels::SignalRange::Full,
            alpha,
            ..
        }
        | zenpixels::ColorSpace::Gray {
            transfer: zenpixels::Transfer::Srgb | zenpixels::Transfer::Unknown,
            range: zenpixels::SignalRange::Full,
            alpha,
            ..
        } => PixelFormat::new(
            fmt.layout(),
            zenpixels::ColorSpace::untagged(fmt.layout().channels() as u8, alpha),
        )
        .ok(),
        _ => None,
    }
}

fn untag_view_for_png_metadata<'a>(
    pixels: PixelView<'a>,
    format: ImageFormat,
    has_color_meta: bool,
) -> PixelView<'a> {
    if format != ImageFormat::Png || !has_color_meta {
        return pixels;
    }
    match untag_format_for_png_metadata(pixels.format()) {
        Some(untagged) => relabel_view_zero_copy(pixels, untagged),
        None => pixels,
    }
}

/// Lossy palette PNG (`png-zenquant` with `!lossless && quality < 100`)
/// quantizes to 8-bit sRGB palette entries and cannot preserve 16-bit HDR.
#[cfg(feature = "tonemap")]
fn target_is_sdr_only(format: ImageFormat, lossless: bool, quality: Option<f32>) -> bool {
    cfg!(feature = "png-zenquant")
        && format == ImageFormat::Png
        && !lossless
        && quality.is_some_and(|q| q < 100.0)
}

/// Non-generic one-shot encode pipeline shared by all codecs and custom
/// `DynEncoderConfig`s (`#137`, `#88`). Outlined (`#[inline(never)]`) so
/// monomorphization per codec emits only a tiny config-building shim.
#[inline(never)]
fn encode_one_shot_dyn(
    format: ImageFormat,
    supported: &'static [PixelFormat],
    caps: &'static zencodec::encode::EncodeCapabilities,
    mut job: Box<dyn zencodec::encode::DynEncodeJob>,
    params: EncodeParams<'_>,
    pixels: PixelView<'_>,
) -> Result<EncodeOutput> {
    // Re-encodes write upright pixels and orientation 1 unless the
    // caller requested `EncodeOrientation::PreserveStored`.
    let (orientation, upright) =
        crate::orient_fit::plan(params.metadata.as_ref(), params.orientation_mode);
    let strict = params
        .encode_policy
        .is_some_and(|p| p.resolve_strict(false));
    // Check the original colour description before pixel negotiation
    // can replace it with the converted samples' sRGB description.
    if strict {
        crate::color_fit::plan(upright.as_ref(), caps)
            .check_strict(true)
            .map_err(|detail| at!(CodecError::UnsupportedOperation { format, detail }))?;
    }
    let oriented = crate::orient_fit::orient(&pixels, orientation).map_err(|e| {
        at!(CodecError::InvalidInput(alloc::format!(
            "orienting pixels for {format:?}: {e}"
        )))
    })?;
    let pixels = match &oriented {
        Some(b) => b.as_view(),
        None => pixels.reborrow(),
    };
    crate::row_contract::check_dimensions(format, pixels.width(), pixels.height())
        .map_err(|e| at!(CodecError::InvalidInput(alloc::format!("{e}"))))?;
    // HDR pixels into a target that carries neither HDR nor CICP are
    // tone-mapped to sRGB first (see `crate::tonemap`); the fitting
    // below then sees sRGB pixels.
    #[cfg(feature = "tonemap")]
    let toned = crate::tonemap::one_shot_with_peak(
        &pixels,
        upright.as_ref(),
        caps,
        target_is_sdr_only(format, params.lossless, params.quality),
        params.tone_map_policy,
        params.tone_map_peak,
        strict,
    )
    .map_err(|e| {
        at!(CodecError::InvalidInput(alloc::format!(
            "tone mapping HDR for {format:?}: {e}"
        )))
    })?;
    #[cfg(feature = "tonemap")]
    let (pixels, upright) = match &toned {
        Some((b, m)) => (b.as_view(), m.clone()),
        None => (pixels.reborrow(), upright),
    };
    // A pixel-format change that changes the colour space converts
    // from the described colour and re-describes the result.
    let fitted =
        crate::color_fit::fit_to_supported(&pixels, upright.as_ref(), supported).map_err(|e| {
            at!(CodecError::InvalidInput(alloc::format!(
                "converting to a pixel format {format:?} accepts: {e}"
            )))
        })?;
    let (pixels, upright) = match &fitted {
        Some((b, m)) => (b.as_view(), Some(m.clone())),
        None => (pixels.reborrow(), upright),
    };
    // Fit the colour description to what this format carries,
    // converting the pixels when it can't carry theirs.
    let fit = crate::color_fit::plan(upright.as_ref(), caps)
        .check_strict(strict)
        .map_err(|detail| at!(CodecError::UnsupportedOperation { format, detail }))?;
    let (metadata, converted) = match fit {
        crate::color_fit::ColorFit::Keep => (upright.clone(), None),
        crate::color_fit::ColorFit::Metadata(m) | crate::color_fit::ColorFit::Dropped(m) => {
            (Some(m), None)
        }
        crate::color_fit::ColorFit::ConvertToSrgb { from, metadata } => {
            let buf = crate::color_fit::convert_to_srgb(&pixels, &from).map_err(|e| {
                at!(CodecError::InvalidInput(alloc::format!(
                    "converting to sRGB for {format:?}, which cannot carry the source colour: {e}"
                )))
            })?;
            (Some(metadata), Some(buf))
        }
    };
    let pixels = match &converted {
        Some(b) => b.as_view(),
        None => pixels.reborrow(),
    };
    let has_icc_meta = metadata.as_ref().is_some_and(|m| m.icc_profile.is_some());
    let pixels = match relabel_icc_for_carrier(pixels.format(), has_icc_meta) {
        Some(carrier_fmt) => relabel_view_zero_copy(pixels, carrier_fmt),
        None => pixels,
    };
    // Negotiate the cheapest pixel format the encoder accepts;
    // zero-copy when it already accepts these pixels.
    let pixels = normalize_unknown_for_encode(pixels, supported);
    let adapt_policy = encode_adapt_policy();
    let (_, adapted) = zenpixels_convert::OutputPlan::adapt_for_encode(
        pixels,
        &zenpixels::ColorOrigin::assumed(),
        supported,
        &adapt_policy,
        zenpixels::PeakSource::Declared,
        zenpixels_convert::OutputSignaling::Strip,
    )
    .map_err(|e| {
        at!(CodecError::InvalidInput(alloc::format!(
            "pixel format negotiation: {e}"
        )))
    })?;
    let pixels = adapted.pixels().as_view();
    job.set_pulse(params.pulse);
    if let Some(lim) = params.limits {
        job.set_limits(crate::limits::to_resource_limits(lim));
    }
    let filtered_meta = metadata.map(|meta| {
        let meta = crate::color_fit::exif_color_space(meta);
        zenmeta::metadata::filter(&meta, &params.metadata_policy)
    });
    let has_color_meta = params.cicp.is_some()
        || filtered_meta
            .as_ref()
            .is_some_and(|m| m.icc_profile.is_some() || m.cicp.is_some());
    if let Some(meta) = filtered_meta {
        job.set_unfiltered_metadata(meta);
    }
    if let Some(mode) = params.orientation_mode {
        let is_exif_carrier = matches!(
            format,
            ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP
        );
        if let Err(e) = job.try_set_orientation_mode(mode) {
            let is_unsupported_orient = e.downcast_ref::<zencodec::UnsupportedOperation>()
                == Some(&zencodec::UnsupportedOperation::EncodeOrientation);
            if !(is_exif_carrier
                && mode == zencodec::encode::EncodeOrientation::PreserveStored
                && is_unsupported_orient)
            {
                return Err(at!(CodecError::from_codec_boxed(format, e)));
            }
        }
    }
    if let Some(mut ep) = params.encode_policy {
        // Color-fit strictness was enforced above, before conversion.
        // Do not ask a carrier-free codec to re-admit that discharged
        // pipeline requirement. All native emission requirements remain.
        ep.strict = None;
        job.try_set_policy(ep)
            .map_err(|e| at!(CodecError::from_codec_boxed(format, e)))?;
    }
    let enc = job
        .into_encoder()
        .map_err(|e| at!(CodecError::from_codec_boxed(format, e)))?;
    let pixels = untag_view_for_png_metadata(pixels, format, has_color_meta);
    enc.encode(pixels)
        .map_err(|e| at!(CodecError::from_codec_boxed(format, e)))
}

/// Object-safe extension of [`zencodec::encode::DynEncoderConfig`] whose jobs
/// are `Send`, enabling custom encoders to participate in both one-shot and
/// streaming [`EncodeRequest`](crate::EncodeRequest) dispatch (`#88`).
///
/// Blanket-implemented for every `EncoderConfig + 'static` with `Send` job,
/// encoder, and row encoder.
pub trait CustomEncoderConfig: zencodec::encode::DynEncoderConfig {
    /// Create a `Send` type-erased encode job.
    fn dyn_send_job(&self) -> Box<dyn zencodec::encode::DynEncodeJob + Send>;
}

impl<C> CustomEncoderConfig for C
where
    C: zencodec::encode::EncoderConfig + 'static,
    C::Job: Send + 'static,
    <C::Job as zencodec::encode::EncodeJob>::Enc: Send,
    <C::Job as zencodec::encode::EncodeJob>::RowEnc: Send,
{
    fn dyn_send_job(&self) -> Box<dyn zencodec::encode::DynEncodeJob + Send> {
        use zencodec::encode::EncodeJob as _;
        self.clone().job().into_dyn_job()
    }
}

/// Build a type-erased one-shot encoder from a caller-provided [`CustomEncoderConfig`].
pub(crate) fn build_dyn_encoder<'a>(
    config: &'a dyn CustomEncoderConfig,
    params: EncodeParams<'a>,
) -> BuiltEncoder<'a> {
    let format = config.format();
    let supported = config.supported_pixel_formats();
    let caps = config.capabilities();
    BuiltEncoder {
        encoder: Box::new(move |pixels| {
            encode_one_shot_dyn(format, supported, caps, config.dyn_job(), params, pixels)
        }),
        supported,
    }
}

/// Build a type-erased encoder from a config-building closure.
///
/// The closure receives `EncodeParams` and returns the concrete `EncoderConfig`.
/// Config construction happens inside the returned closure so the config's
/// lifetime doesn't escape the function; all pixel/color/metadata adaptation
/// runs in the shared non-generic [`encode_one_shot_dyn`] helper.
#[cfg(any(
    feature = "jpeg",
    feature = "webp",
    feature = "gif",
    feature = "png",
    feature = "avif-encode",
    feature = "jxl-encode",
    feature = "bitmaps",
    feature = "bitmaps-bmp",
    feature = "bitmaps-qoi",
    feature = "bitmaps-tga",
    feature = "bitmaps-hdr",
    feature = "tiff"
))]
pub(crate) fn build_from_config<'a, C, F>(
    build_config: F,
    params: EncodeParams<'a>,
) -> BuiltEncoder<'a>
where
    C: zencodec::encode::EncoderConfig + 'static,
    F: FnOnce(&EncodeParams<'a>) -> C + 'a,
    <C::Job as zencodec::encode::EncodeJob>::Enc: zencodec::encode::Encoder + Send,
    <C::Job as zencodec::encode::EncodeJob>::RowEnc: zencodec::encode::RowEncoder + Send,
{
    BuiltEncoder {
        encoder: Box::new(move |pixels| {
            use zencodec::encode::DynEncoderConfig as _;
            let mut config = build_config(&params);
            if params.prefer_streaming
                && !params
                    .codec_config
                    .is_some_and(|c| c.has_encode_override(C::format()))
            {
                config = config.with_prefer_streaming(true);
            }
            let job = config.dyn_job();
            encode_one_shot_dyn(
                C::format(),
                C::supported_pixel_formats(),
                C::capabilities(),
                job,
                params,
                pixels,
            )
        }),
        supported: C::supported_pixel_formats(),
    }
}

// ===========================================================================
// Object-safe encoder config -- zero-generics codec-agnostic encoding
// ===========================================================================

/// Object-safe encoder configuration.
///
/// Blanket-implemented for all [`EncoderConfig`](zencodec::encode::EncoderConfig)
/// types whose encoder implements [`Encoder`](zencodec::encode::Encoder).
/// Enables fully codec-agnostic code with no generic parameters:
///
/// ```rust,ignore
/// fn save(enc: &dyn AnyEncoder, pixels: PixelView<'_>) -> Result<Vec<u8>, At<CodecError>> {
///     let output = enc.encode_pixels(pixels, None, None, SharedPulse::default())?;
///     Ok(output.into_vec())
/// }
///
/// let jpeg = JpegEncoderConfig::new().with_generic_quality(85.0);
/// let webp = WebpEncoderConfig::lossy();
/// save(&jpeg, pixels.clone())?;
/// save(&webp, pixels)?;
/// ```
pub trait AnyEncoder: Send + Sync {
    /// The image format this encoder produces.
    fn format(&self) -> ImageFormat;

    /// Pixel formats this encoder accepts natively.
    fn supported_pixel_formats(&self) -> &'static [PixelFormat];

    /// Encode type-erased pixels.
    fn encode_pixels(
        &self,
        pixels: PixelView<'_>,
        metadata: Option<Metadata>,
        limits: Option<&Limits>,
        pulse: SharedPulse,
    ) -> Result<EncodeOutput>;
}

impl<C> AnyEncoder for C
where
    C: zencodec::encode::EncoderConfig,
    <C::Job as zencodec::encode::EncodeJob>::Enc: zencodec::encode::Encoder + Send,
{
    fn format(&self) -> ImageFormat {
        C::format()
    }

    fn supported_pixel_formats(&self) -> &'static [PixelFormat] {
        C::supported_pixel_formats()
    }

    fn encode_pixels(
        &self,
        pixels: PixelView<'_>,
        metadata: Option<Metadata>,
        limits: Option<&Limits>,
        pulse: SharedPulse,
    ) -> Result<EncodeOutput> {
        use zencodec::encode::{EncodeJob as _, Encoder as _};

        // Re-encodes write upright pixels and orientation 1.
        let (orientation, metadata) = crate::orient_fit::upright(metadata.as_ref());
        let oriented = crate::orient_fit::orient(&pixels, orientation).map_err(|e| {
            at!(CodecError::InvalidInput(alloc::format!(
                "orienting pixels for {:?}: {e}",
                C::format()
            )))
        })?;
        let pixels = match &oriented {
            Some(b) => b.as_view(),
            None => pixels.reborrow(),
        };
        // A pixel-format change that changes the colour space converts from
        // the described colour and re-describes the result.
        let fitted = crate::color_fit::fit_to_supported(
            &pixels,
            metadata.as_ref(),
            C::supported_pixel_formats(),
        )
        .map_err(|e| {
            at!(CodecError::InvalidInput(alloc::format!(
                "converting to a pixel format {:?} accepts: {e}",
                C::format()
            )))
        })?;
        let (pixels, metadata) = match &fitted {
            Some((b, m)) => (b.as_view(), Some(m.clone())),
            None => (pixels.reborrow(), metadata),
        };

        // Negotiate pixel format -- convert input to something the encoder supports
        let pixels = normalize_unknown_for_encode(pixels, C::supported_pixel_formats());
        let (_, adapted) = zenpixels_convert::OutputPlan::adapt_for_encode(
            pixels,
            &zenpixels::ColorOrigin::assumed(),
            C::supported_pixel_formats(),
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
        let adapted_pixels = adapted.pixels().as_view();

        let mut job = self.clone().job();
        job = job.with_pulse(pulse);
        let filtered_meta = metadata.map(|m| {
            let m = crate::color_fit::exif_color_space(m);
            zenmeta::metadata::filter(&m, &zencodec::MetadataPolicy::PreserveExact)
        });
        let has_color_meta = filtered_meta
            .as_ref()
            .is_some_and(|m| m.icc_profile.is_some() || m.cicp.is_some());
        if let Some(m) = filtered_meta {
            // Type-erased convenience path carries no policy; embed verbatim.
            job = job.with_unfiltered_metadata(m);
        }
        if let Some(l) = limits {
            job = job.with_limits(crate::limits::to_resource_limits(l));
        }
        let format = C::format();
        let enc = job
            .encoder()
            .map_err(|e| at!(CodecError::from_codec(format, e)))?;
        let adapted_pixels = untag_view_for_png_metadata(adapted_pixels, format, has_color_meta);
        enc.encode(adapted_pixels)
            .map_err(|e| at!(CodecError::from_codec(format, e)))
    }
}

/// Object-safe streaming + one-shot encoder used across `zencodecs` adapters
/// and [`TranscodeSink`](crate::TranscodeSink).
///
/// Bridges `zencodec 0.2`'s split [`DynEncodeJob`](zencodec::encode::DynEncodeJob) /
/// [`DynEncoder`](zencodec::encode::DynEncoder) /
/// [`DynRowEncoder`](zencodec::encode::DynRowEncoder) lifecycle so callers can
/// either declare dimensions up front with [`begin`](Self::begin), push strips
/// incrementally with [`push_rows`](Self::push_rows), or encode one-shot with
/// [`encode`](Self::encode).
pub trait DynStreamingEncoder: Send {
    /// Suggested strip height for optimal row-level encoding (`0` = no preference).
    fn preferred_strip_height(&self) -> u32 {
        0
    }

    /// One-shot encode of a complete image.
    fn encode(
        self: Box<Self>,
        pixels: PixelView<'_>,
    ) -> core::result::Result<EncodeOutput, zencodec::encode::BoxedError>;

    /// One-shot encode permitting destructive in-place buffer modification.
    fn encode_in_place(
        self: Box<Self>,
        pixels: PixelViewMut<'_>,
    ) -> core::result::Result<EncodeOutput, zencodec::encode::BoxedError> {
        self.encode(pixels.into_view())
    }

    /// Declare dimensions and pixel format before pushing strips; returns when
    /// encoded output bytes become available.
    fn begin(
        &mut self,
        width: u32,
        height: u32,
        pixel_format: PixelFormat,
    ) -> core::result::Result<zencodec::encode::OutputTiming, zencodec::encode::BoxedError>;

    /// Encoded bytes ready to drain before [`finish`](Self::finish).
    fn pending_output(&self) -> &[u8] {
        &[]
    }

    /// Mark the first `n` pending bytes as sent.
    fn consume_output(&mut self, n: usize) {
        let _ = n;
    }

    /// Append all pending bytes to `into` and consume them.
    fn take_output(&mut self, into: &mut alloc::vec::Vec<u8>) {
        let pending = self.pending_output();
        let n = pending.len();
        into.extend_from_slice(pending);
        self.consume_output(n);
    }

    /// Push scanline rows incrementally.
    fn push_rows(
        &mut self,
        rows: PixelView<'_>,
    ) -> core::result::Result<(), zencodec::encode::BoxedError>;

    /// Finalize streaming row encoding and return the remaining encoded output.
    fn finish(self: Box<Self>) -> core::result::Result<EncodeOutput, zencodec::encode::BoxedError>;
}

enum JobStreamingState {
    Ready(Box<dyn zencodec::encode::DynEncodeJob + Send>),
    Row(Box<dyn zencodec::encode::DynRowEncoder>),
    Buffered {
        job: Box<dyn zencodec::encode::DynEncodeJob + Send>,
        width: u32,
        format: PixelFormat,
        rows: alloc::vec::Vec<u8>,
        filled: u32,
    },
    Done,
}

struct JobStreamingEncoder {
    state: JobStreamingState,
    limits: Limits,
    supported: &'static [PixelFormat],
    has_icc_meta: bool,
    untag_png_meta: bool,
}

impl JobStreamingEncoder {
    fn new(
        job: Box<dyn zencodec::encode::DynEncodeJob + Send>,
        limits: Limits,
        supported: &'static [PixelFormat],
        has_icc_meta: bool,
        untag_png_meta: bool,
    ) -> Self {
        Self {
            state: JobStreamingState::Ready(job),
            limits,
            supported,
            has_icc_meta,
            untag_png_meta,
        }
    }

    fn adapt_view<'a>(
        supported: &'static [PixelFormat],
        has_icc_meta: bool,
        pixels: PixelView<'a>,
    ) -> core::result::Result<zenpixels_convert::EncodeReady<'a>, zencodec::encode::BoxedError>
    {
        let pixels = match relabel_icc_for_carrier(pixels.format(), has_icc_meta) {
            Some(carrier_fmt) => relabel_view_zero_copy(pixels, carrier_fmt),
            None => pixels,
        };
        let pixels = normalize_unknown_for_encode(pixels, supported);
        let policy = encode_adapt_policy();
        let (_, adapted) = zenpixels_convert::OutputPlan::adapt_for_encode(
            pixels,
            &zenpixels::ColorOrigin::assumed(),
            supported,
            &policy,
            zenpixels::PeakSource::Declared,
            zenpixels_convert::OutputSignaling::Strip,
        )
        .map_err(|e| -> zencodec::encode::BoxedError { alloc::format!("{e}").into() })?;
        Ok(adapted)
    }

    fn row_bytes(
        width: u32,
        pixel_format: &PixelFormat,
    ) -> core::result::Result<usize, zencodec::encode::BoxedError> {
        (width as usize)
            .checked_mul(pixel_format.layout().bytes_per_pixel())
            .ok_or_else(|| "row size overflows usize".into())
    }
}

fn is_encode_planning_refusal(err: &(dyn core::error::Error + 'static)) -> bool {
    if err.downcast_ref::<zencodec::UnsupportedOperation>()
        == Some(&zencodec::UnsupportedOperation::EncodePlanning)
    {
        return true;
    }
    let check_codec = |ce: &zencodec::CodecError| {
        ce.category()
            == zencodec::ErrorCategory::Request(zencodec::errors::RequestError::Unsupported(
                zencodec::UnsupportedOperation::EncodePlanning,
            ))
    };
    if let Some(ce) = err.downcast_ref::<zencodec::CodecError>() {
        return check_codec(ce);
    }
    if let Some(at_ce) = err.downcast_ref::<whereat::At<zencodec::CodecError>>() {
        return check_codec(at_ce.error());
    }
    false
}

impl DynStreamingEncoder for JobStreamingEncoder {
    fn preferred_strip_height(&self) -> u32 {
        match &self.state {
            JobStreamingState::Row(enc) => enc.preferred_strip_height(),
            _ => 0,
        }
    }

    fn encode(
        self: Box<Self>,
        pixels: PixelView<'_>,
    ) -> core::result::Result<EncodeOutput, zencodec::encode::BoxedError> {
        let supported = self.supported;
        let has_icc_meta = self.has_icc_meta;
        let untag_png_meta = self.untag_png_meta;
        match self.state {
            JobStreamingState::Ready(job) => {
                let adapted = Self::adapt_view(supported, has_icc_meta, pixels)?;
                let view = untag_view_for_png_metadata(
                    adapted.pixels().as_view(),
                    ImageFormat::Png,
                    untag_png_meta,
                );
                job.into_encoder()?.encode(view)
            }
            _ => Err("one-shot encode after row encoding started".into()),
        }
    }

    fn encode_in_place(
        self: Box<Self>,
        pixels: PixelViewMut<'_>,
    ) -> core::result::Result<EncodeOutput, zencodec::encode::BoxedError> {
        let supported = self.supported;
        let has_icc_meta = self.has_icc_meta;
        let untag_png_meta = self.untag_png_meta;
        match self.state {
            JobStreamingState::Ready(job) => {
                if !untag_png_meta && supported.contains(pixels.format()) {
                    job.into_encoder()?.encode_in_place(pixels)
                } else {
                    let adapted = Self::adapt_view(supported, has_icc_meta, pixels.into_view())?;
                    let view = untag_view_for_png_metadata(
                        adapted.pixels().as_view(),
                        ImageFormat::Png,
                        untag_png_meta,
                    );
                    job.into_encoder()?.encode(view)
                }
            }
            _ => Err("one-shot encode after row encoding started".into()),
        }
    }

    fn begin(
        &mut self,
        width: u32,
        height: u32,
        pixel_format: PixelFormat,
    ) -> core::result::Result<zencodec::encode::OutputTiming, zencodec::encode::BoxedError> {
        let one = alloc::vec![0u8; pixel_format.layout().bytes_per_pixel()];
        let one_view = PixelView::new(&one, 1, 1, one.len(), &pixel_format)
            .map_err(|e| -> zencodec::encode::BoxedError { alloc::format!("{e:?}").into() })?;
        let adapted_fmt = Self::adapt_view(self.supported, self.has_icc_meta, one_view)?
            .pixels()
            .as_view()
            .format()
            .clone();
        let adapted_fmt = if self.untag_png_meta {
            untag_format_for_png_metadata(&adapted_fmt).unwrap_or(adapted_fmt)
        } else {
            adapted_fmt
        };
        let job = match core::mem::replace(&mut self.state, JobStreamingState::Done) {
            JobStreamingState::Ready(job) => job,
            other => {
                self.state = other;
                return Err("begin after an earlier declaration or rows".into());
            }
        };
        let declaration =
            zencodec::encode::EncodeDeclaration::new(width, height, adapted_fmt.clone());
        match job.plan_encode(&declaration) {
            Ok(_) => {
                let row = job.into_row_encoder(&declaration)?;
                let timing = row.plan().timing;
                self.state = JobStreamingState::Row(row);
                Ok(timing)
            }
            Err(e) if is_encode_planning_refusal(e.as_ref()) => {
                self.limits.check_dimensions(width, height)?;
                let row_bytes = Self::row_bytes(width, &adapted_fmt)?;
                let total = row_bytes
                    .checked_mul(height as usize)
                    .ok_or("image size overflows usize")?;
                self.limits.check_memory(total as u64)?;
                self.state = JobStreamingState::Buffered {
                    job,
                    width,
                    format: adapted_fmt,
                    rows: alloc::vec::Vec::new(),
                    filled: 0,
                };
                Ok(zencodec::encode::OutputTiming::AT_FINISH)
            }
            Err(e) => Err(e),
        }
    }

    fn pending_output(&self) -> &[u8] {
        match &self.state {
            JobStreamingState::Row(enc) => enc.pending_output(),
            _ => &[],
        }
    }

    fn consume_output(&mut self, n: usize) {
        if let JobStreamingState::Row(enc) = &mut self.state {
            enc.consume_output(n);
        }
    }

    fn take_output(&mut self, into: &mut alloc::vec::Vec<u8>) {
        if let JobStreamingState::Row(enc) = &mut self.state {
            enc.take_output(into);
        }
    }

    fn push_rows(
        &mut self,
        rows: PixelView<'_>,
    ) -> core::result::Result<(), zencodec::encode::BoxedError> {
        let adapted = Self::adapt_view(self.supported, self.has_icc_meta, rows)?;
        let rows = untag_view_for_png_metadata(
            adapted.pixels().as_view(),
            ImageFormat::Png,
            self.untag_png_meta,
        );
        if let JobStreamingState::Ready(_) = &self.state {
            let JobStreamingState::Ready(job) =
                core::mem::replace(&mut self.state, JobStreamingState::Done)
            else {
                unreachable!()
            };
            self.state = JobStreamingState::Buffered {
                job,
                width: rows.width(),
                format: rows.format().clone(),
                rows: alloc::vec::Vec::new(),
                filled: 0,
            };
        }
        match &mut self.state {
            JobStreamingState::Row(enc) => enc.push_rows(rows),
            JobStreamingState::Buffered {
                width,
                format,
                rows: buf,
                filled,
                ..
            } => {
                if rows.width() != *width || rows.format() != format {
                    return Err("rows differ in width or pixel format from the image".into());
                }
                let next_filled = filled
                    .checked_add(rows.height())
                    .ok_or("row count overflows u32")?;
                let row_bytes = Self::row_bytes(*width, format)?;
                let add = row_bytes
                    .checked_mul(rows.height() as usize)
                    .ok_or("strip size overflows usize")?;
                let total = buf
                    .len()
                    .checked_add(add)
                    .ok_or("image size overflows usize")?;
                self.limits.check_memory(total as u64)?;
                buf.try_reserve(add)
                    .map_err(|_| -> zencodec::encode::BoxedError {
                        "row buffer allocation failed".into()
                    })?;
                for y in 0..rows.height() {
                    buf.extend_from_slice(&rows.row(y)[..row_bytes]);
                }
                *filled = next_filled;
                Ok(())
            }
            JobStreamingState::Ready(_) => unreachable!(),
            JobStreamingState::Done => Err("row encoding already finished or failed".into()),
        }
    }

    fn finish(self: Box<Self>) -> core::result::Result<EncodeOutput, zencodec::encode::BoxedError> {
        match self.state {
            JobStreamingState::Row(enc) => enc.finish(),
            JobStreamingState::Buffered {
                job,
                width,
                format,
                rows,
                filled,
            } => {
                let row_bytes = Self::row_bytes(width, &format)?;
                let view = PixelView::new(&rows, width, filled, row_bytes, &format).map_err(
                    |e| -> zencodec::encode::BoxedError { alloc::format!("{e:?}").into() },
                )?;
                job.encode(view)
            }
            JobStreamingState::Ready(_) => Err("finish before rows or declaration".into()),
            JobStreamingState::Done => Err("row encoding already finished or failed".into()),
        }
    }
}

/// A streaming encoder: a [`DynStreamingEncoder`] + its supported pixel formats.
///
/// The caller pushes strips via [`DynStreamingEncoder::push_rows()`] and finalizes
/// with [`DynStreamingEncoder::finish()`]. Use [`adapt_for_encode`] per-strip
/// to convert pixel formats without materializing the full image.
///
/// All codec encoders are `'static` (they clone/Arc their config), so this
/// type has no lifetime parameter.
///
/// [`adapt_for_encode`]: zenpixels_convert::OutputPlan::adapt_for_encode
pub struct StreamingEncoder {
    /// The type-erased encoder. Call `push_rows()` per strip, `finish()` when done.
    ///
    /// `DynStreamingEncoder: Send`, so this can be moved across threads
    /// or used in `zenpipe::codec::EncoderSink::from_streaming`.
    pub encoder: Box<dyn DynStreamingEncoder + Send>,
    /// Pixel formats accepted by this encoder and its conversion adapters.
    /// Pass to `adapt_for_encode` to pick the cheapest conversion. A tone-map
    /// adapter advertises HDR inputs so rendering happens before SDR negotiation.
    pub supported: &'static [PixelFormat],
    /// The resolved output format.
    pub format: ImageFormat,
}

/// Build a [`DynStreamingEncoder`] from a config-building closure.
///
/// Like [`build_from_config`] but returns the live encoder object
/// instead of a one-shot closure. The encoder supports both
/// `push_rows()` (streaming) and `encode()` (one-shot).
///
/// Works because `EncoderConfig::job(self)` consumes the config.
/// All codec encoders own their data (clone/Arc configs).
///
/// Cancellation is checked once before building the encoder.
/// For streaming encode the caller controls pacing and can check
/// the stop token between `push_rows()` calls.
/// Non-generic streaming encoder assembly shared by built-in codecs and
/// caller-provided [`DynEncoderConfig`](zencodec::encode::DynEncoderConfig)s.
#[inline(never)]
pub(crate) fn build_streaming_dyn(
    format: ImageFormat,
    supported_native: &'static [PixelFormat],
    caps: &'static zencodec::encode::EncodeCapabilities,
    mut job: Box<dyn zencodec::encode::DynEncodeJob + Send>,
    params: EncodeParams<'_>,
) -> Result<StreamingEncoder> {
    job.set_pulse(params.pulse);
    if let Some(lim) = params.limits {
        job.set_limits(crate::limits::to_resource_limits(lim));
    }
    // Re-encodes write upright pixels and orientation 1 unless the caller
    // requested `EncodeOrientation::PreserveStored`; rows are collected and
    // oriented at `finish` when a rotation or flip is needed.
    let (orientation, upright) =
        crate::orient_fit::plan(params.metadata.as_ref(), params.orientation_mode);
    let strict = params
        .encode_policy
        .is_some_and(|p| p.resolve_strict(false));
    if strict {
        crate::color_fit::plan(upright.as_ref(), caps)
            .check_strict(true)
            .map_err(|detail| at!(CodecError::UnsupportedOperation { format, detail }))?;
    }
    // HDR strips into a target that carries neither HDR nor CICP are
    // tone-mapped to sRGB (see `crate::tonemap`).
    #[cfg(feature = "tonemap")]
    let tone_map = crate::tonemap::plan_with_peak(
        upright.as_ref(),
        caps,
        target_is_sdr_only(format, params.lossless, params.quality),
        params.tone_map_policy,
        params.tone_map_peak,
        strict,
    );
    #[cfg(feature = "tonemap")]
    let upright = match &tone_map {
        Some(plan) => plan.metadata.clone(),
        None => upright,
    };
    // Fit the colour description to what this format carries; the pixels
    // are converted strip by strip when it can't carry theirs.
    let fit = crate::color_fit::plan(upright.as_ref(), caps)
        .check_strict(strict)
        .map_err(|detail| at!(CodecError::UnsupportedOperation { format, detail }))?;
    let (metadata, convert_from) = match fit {
        crate::color_fit::ColorFit::Keep => (upright.clone(), None),
        crate::color_fit::ColorFit::Metadata(m) | crate::color_fit::ColorFit::Dropped(m) => {
            (Some(m), None)
        }
        crate::color_fit::ColorFit::ConvertToSrgb { from, metadata } => {
            (Some(metadata), Some(from))
        }
    };
    let filtered_meta = metadata.map(|meta| {
        let meta = crate::color_fit::exif_color_space(meta);
        zenmeta::metadata::filter(&meta, &params.metadata_policy)
    });
    let has_icc_meta = filtered_meta
        .as_ref()
        .is_some_and(|m| m.icc_profile.is_some());
    let has_color_meta = params.cicp.is_some()
        || filtered_meta
            .as_ref()
            .is_some_and(|m| m.icc_profile.is_some() || m.cicp.is_some());
    if let Some(meta) = filtered_meta {
        job.set_unfiltered_metadata(meta);
    }
    if let Some(mode) = params.orientation_mode {
        let is_exif_carrier = matches!(
            format,
            ImageFormat::Jpeg | ImageFormat::Png | ImageFormat::WebP
        );
        if let Err(e) = job.try_set_orientation_mode(mode) {
            let is_unsupported_orient = e.downcast_ref::<zencodec::UnsupportedOperation>()
                == Some(&zencodec::UnsupportedOperation::EncodeOrientation);
            if !(is_exif_carrier
                && mode == zencodec::encode::EncodeOrientation::PreserveStored
                && is_unsupported_orient)
            {
                return Err(at!(CodecError::from_codec_boxed(format, e)));
            }
        }
    }
    if let Some(mut ep) = params.encode_policy {
        ep.strict = None;
        job.try_set_policy(ep)
            .map_err(|e| at!(CodecError::from_codec_boxed(format, e)))?;
    }
    let encoder: Box<dyn DynStreamingEncoder + Send> = Box::new(JobStreamingEncoder::new(
        job,
        params
            .limits
            .copied()
            .unwrap_or_else(crate::limits::server_limits),
        supported_native,
        has_icc_meta,
        format == ImageFormat::Png && has_color_meta,
    ));
    let encoder: Box<dyn DynStreamingEncoder + Send> = match convert_from {
        Some(from) => Box::new(ColorConvertingEncoder {
            inner: encoder,
            from,
        }),
        None => encoder,
    };
    let encoder: Box<dyn DynStreamingEncoder + Send> =
        if orientation != zencodec::Orientation::Identity {
            Box::new(
                BufferedRowEncoder::new(
                    encoder,
                    params
                        .limits
                        .copied()
                        .unwrap_or_else(crate::limits::server_limits),
                )
                .with_orientation(orientation),
            )
        } else if caps.push_rows() {
            encoder
        } else {
            Box::new(BufferedRowEncoder::new(
                encoder,
                params
                    .limits
                    .copied()
                    .unwrap_or_else(crate::limits::server_limits),
            ))
        };
    #[cfg(feature = "tonemap")]
    let supported = if tone_map.is_some() {
        crate::tonemap::STREAMING_INPUTS
    } else {
        supported_native
    };
    #[cfg(not(feature = "tonemap"))]
    let supported = supported_native;
    #[cfg(feature = "tonemap")]
    let encoder: Box<dyn DynStreamingEncoder + Send> = match tone_map {
        Some(plan) => Box::new(ToneMappingEncoder {
            inner: encoder,
            plan,
        }),
        None => encoder,
    };
    let encoder = Box::new(crate::row_contract::RowEncoder::new(
        encoder,
        format,
        params
            .limits
            .copied()
            .unwrap_or_else(crate::limits::server_limits),
        orientation,
    ));
    Ok(StreamingEncoder {
        encoder,
        supported,
        format,
    })
}

/// Build a streaming encoder from a caller-provided [`CustomEncoderConfig`].
pub(crate) fn build_dyn_streaming_encoder(
    config: &dyn CustomEncoderConfig,
    params: EncodeParams<'_>,
) -> Result<StreamingEncoder> {
    build_streaming_dyn(
        config.format(),
        config.supported_pixel_formats(),
        config.capabilities(),
        config.dyn_send_job(),
        params,
    )
}

#[cfg(any(
    feature = "jpeg",
    feature = "webp",
    feature = "gif",
    feature = "png",
    feature = "avif-encode",
    feature = "jxl-encode",
    feature = "bitmaps",
    feature = "bitmaps-bmp",
    feature = "bitmaps-qoi",
    feature = "bitmaps-tga",
    feature = "bitmaps-hdr",
    feature = "tiff"
))]
pub(crate) fn build_streaming_from_config<C, F>(
    build_config: F,
    params: EncodeParams<'_>,
) -> Result<StreamingEncoder>
where
    C: zencodec::encode::EncoderConfig + 'static,
    F: FnOnce(&EncodeParams<'_>) -> C,
    C::Job: Send + 'static,
    <C::Job as zencodec::encode::EncodeJob>::Enc: zencodec::encode::Encoder + Send,
    <C::Job as zencodec::encode::EncodeJob>::RowEnc: zencodec::encode::RowEncoder + Send,
{
    use zencodec::encode::EncodeJob as _;
    let mut config = build_config(&params);
    if params.prefer_streaming
        && !params
            .codec_config
            .is_some_and(|c| c.has_encode_override(C::format()))
    {
        config = config.with_prefer_streaming(true);
    }
    build_streaming_dyn(
        C::format(),
        C::supported_pixel_formats(),
        C::capabilities(),
        config.job().into_dyn_job(),
        params,
    )
}

/// A configured encoder job, before any encoder exists.
///
/// Retain it across planning and policy, then hand it to a planned row driver
/// (`zencodec_io::row_encode::encode_job` through an erased-job adapter). The
/// job carries the request's quality, effort, limits, pulse and metadata.
pub struct ConfiguredJob {
    /// The erased job; `plan_encode` and `into_encoder` are available on it.
    pub job: Box<dyn zencodec::encode::DynEncodeJob>,
    /// Pixel formats the encoder accepts natively.
    pub supported: &'static [PixelFormat],
    /// The resolved output format.
    pub format: ImageFormat,
}

/// The configuration [`build_streaming_from_config`] builds, kept as a job.
///
/// A required encode policy is applied with the checked setter: a codec that
/// cannot honor it refuses here. (The streaming path keeps its legacy
/// best-effort setter, which may ignore such a policy.)
#[cfg(any(feature = "jpeg", feature = "png"))]
pub(crate) fn build_job_from_config<C, F>(
    build_config: F,
    params: EncodeParams<'_>,
) -> Result<ConfiguredJob>
where
    C: zencodec::encode::EncoderConfig + 'static,
    F: FnOnce(&EncodeParams<'_>) -> C,
    <C::Job as zencodec::encode::EncodeJob>::Enc: zencodec::encode::Encoder + Send,
    <C::Job as zencodec::encode::EncodeJob>::RowEnc: zencodec::encode::RowEncoder + Send,
    <C::Job as zencodec::encode::EncodeJob>::AnimationFrameEnc:
        zencodec::encode::AnimationFrameEncoder,
{
    use zencodec::encode::DynEncoderConfig as _;
    let config = build_config(&params);
    let format = C::format();
    let mut job = config.dyn_job();
    job.set_pulse(params.pulse);
    if let Some(lim) = params.limits {
        job.set_limits(crate::limits::to_resource_limits(lim));
    }
    if let Some(meta) = params.metadata {
        job.set_unfiltered_metadata(zenmeta::metadata::filter(&meta, &params.metadata_policy));
    }
    if let Some(mode) = params.orientation_mode {
        job.try_set_orientation_mode(mode)
            .map_err(|source| at!(CodecError::from_codec_boxed(format, source)))?;
    }
    if let Some(policy) = params.encode_policy {
        job.try_set_policy(policy)
            .map_err(|source| at!(CodecError::from_codec_boxed(format, source)))?;
    }
    Ok(ConfiguredJob {
        job,
        supported: C::supported_pixel_formats(),
        format,
    })
}

/// Build a configured job for the specified format. Planned row encoding is
/// qualified for JPEG and PNG; other formats refuse instead of falling back.
pub(crate) fn build_job(format: ImageFormat, params: EncodeParams<'_>) -> Result<ConfiguredJob> {
    let _ = &params;
    match format {
        #[cfg(feature = "jpeg")]
        ImageFormat::Jpeg => crate::codecs::jpeg::build_job(params),
        #[cfg(feature = "png")]
        ImageFormat::Png => crate::codecs::png::build_job(params),
        _ => Err(at!(CodecError::UnsupportedOperation {
            format,
            detail: "planned row encoding is qualified for JPEG and PNG only",
        })),
    }
}

/// Relabels default-sRGB strips to `ColorSpace::Untagged` before forwarding to
/// `zenpng` when the streaming encode job carries explicit ICC/CICP metadata.
/// Converts each strip to sRGB before the codec sees it, for a target that
/// cannot carry the source colour (see `crate::color_fit`). The conversion is
/// per pixel, so strip by strip gives what a whole-image conversion gives.
struct ColorConvertingEncoder {
    inner: Box<dyn DynStreamingEncoder + Send>,
    from: crate::color_fit::Source,
}

impl ColorConvertingEncoder {
    fn convert(
        &self,
        pixels: PixelView<'_>,
    ) -> core::result::Result<zenpixels::PixelBuf, zencodec::encode::BoxedError> {
        crate::color_fit::convert_to_srgb(&pixels, &self.from).map_err(|e| e.into())
    }
}

impl DynStreamingEncoder for ColorConvertingEncoder {
    fn preferred_strip_height(&self) -> u32 {
        self.inner.preferred_strip_height()
    }

    fn encode(
        self: Box<Self>,
        pixels: PixelView<'_>,
    ) -> core::result::Result<EncodeOutput, zencodec::encode::BoxedError> {
        let buf = self.convert(pixels)?;
        self.inner.encode(buf.as_view())
    }

    fn encode_in_place(
        self: Box<Self>,
        pixels: PixelViewMut<'_>,
    ) -> core::result::Result<EncodeOutput, zencodec::encode::BoxedError> {
        let buf = self.convert(pixels.into_view())?;
        self.inner.encode(buf.as_view())
    }

    fn begin(
        &mut self,
        width: u32,
        height: u32,
        pixel_format: PixelFormat,
    ) -> core::result::Result<zencodec::encode::OutputTiming, zencodec::encode::BoxedError> {
        // Declare the format the converted strips will carry: convert
        // one pixel through the same function.
        let one = alloc::vec![0u8; pixel_format.layout().bytes_per_pixel()];
        let px = PixelView::new(&one, 1, 1, one.len(), &pixel_format)
            .map_err(|e| -> zencodec::encode::BoxedError { alloc::format!("{e:?}").into() })?;
        let target = self.convert(px)?.format().clone();
        self.inner.begin(width, height, target)
    }

    fn pending_output(&self) -> &[u8] {
        self.inner.pending_output()
    }

    fn consume_output(&mut self, n: usize) {
        self.inner.consume_output(n)
    }

    fn take_output(&mut self, into: &mut alloc::vec::Vec<u8>) {
        self.inner.take_output(into)
    }

    fn push_rows(
        &mut self,
        rows: PixelView<'_>,
    ) -> core::result::Result<(), zencodec::encode::BoxedError> {
        let buf = self.convert(rows)?;
        self.inner.push_rows(buf.as_view())
    }

    fn finish(self: Box<Self>) -> core::result::Result<EncodeOutput, zencodec::encode::BoxedError> {
        self.inner.finish()
    }
}

/// Tone-maps each HDR strip to sRGB before the codec sees it, for a target
/// that carries neither HDR nor CICP (see `crate::tonemap`). Tone mapping is
/// per pixel, so strip by strip gives what a whole-image tone map with the
/// same content peak gives. Strips that aren't HDR pass through unchanged.
#[cfg(feature = "tonemap")]
struct ToneMappingEncoder {
    inner: Box<dyn DynStreamingEncoder + Send>,
    plan: crate::tonemap::ToneMapPlan,
}

/// Render HDR strips to sRGB8 before handing off to inner adapters (`ColorConvertingEncoder`,
/// `BufferedRowEncoder`, `JobStreamingEncoder`). Non-HDR strips (including ICC-tagged SDR)
/// pass straight through untouched so downstream color/carrier adapters see their true space.
#[cfg(feature = "tonemap")]
fn with_tone_mapped<R>(
    plan: &crate::tonemap::ToneMapPlan,
    pixels: PixelView<'_>,
    consume: impl FnOnce(PixelView<'_>) -> core::result::Result<R, zencodec::encode::BoxedError>,
) -> core::result::Result<R, zencodec::encode::BoxedError> {
    with_rendered(plan, pixels, true, consume)
}

#[cfg(feature = "tonemap")]
fn with_rendered<R>(
    plan: &crate::tonemap::ToneMapPlan,
    pixels: PixelView<'_>,
    real_pixels: bool,
    consume: impl FnOnce(PixelView<'_>) -> core::result::Result<R, zencodec::encode::BoxedError>,
) -> core::result::Result<R, zencodec::encode::BoxedError> {
    let toned = match plan.source_for(pixels.format()) {
        Some(source) => {
            let source = source?;
            let toned = crate::tonemap::tone_map_to_srgb8(&pixels, source, plan.peak(source))?;
            if real_pixels {
                plan.check_alpha(&toned.as_view())?;
            }
            Some(toned)
        }
        None => None,
    };
    let pixels = toned
        .as_ref()
        .map_or_else(|| pixels.reborrow(), |buf| buf.as_view());
    consume(pixels)
}

#[cfg(feature = "tonemap")]
impl DynStreamingEncoder for ToneMappingEncoder {
    fn preferred_strip_height(&self) -> u32 {
        self.inner.preferred_strip_height()
    }

    fn encode(
        self: Box<Self>,
        pixels: PixelView<'_>,
    ) -> core::result::Result<EncodeOutput, zencodec::encode::BoxedError> {
        let Self { inner, plan } = *self;
        with_tone_mapped(&plan, pixels, |p| inner.encode(p))
    }

    fn encode_in_place(
        self: Box<Self>,
        pixels: PixelViewMut<'_>,
    ) -> core::result::Result<EncodeOutput, zencodec::encode::BoxedError> {
        let Self { inner, plan } = *self;
        with_tone_mapped(&plan, pixels.into_view(), |p| inner.encode(p))
    }

    fn begin(
        &mut self,
        width: u32,
        height: u32,
        pixel_format: PixelFormat,
    ) -> core::result::Result<zencodec::encode::OutputTiming, zencodec::encode::BoxedError> {
        let one = alloc::vec![0u8; pixel_format.layout().bytes_per_pixel()];
        let px = PixelView::new(&one, 1, 1, one.len(), &pixel_format)
            .map_err(|e| -> zencodec::encode::BoxedError { alloc::format!("{e:?}").into() })?;
        // This pixel only finds the format, and its alpha means nothing.
        with_rendered(&self.plan, px, false, |p| {
            self.inner.begin(width, height, p.format().clone())
        })
    }

    fn pending_output(&self) -> &[u8] {
        self.inner.pending_output()
    }
    fn consume_output(&mut self, n: usize) {
        self.inner.consume_output(n)
    }
    fn take_output(&mut self, into: &mut alloc::vec::Vec<u8>) {
        self.inner.take_output(into)
    }

    fn push_rows(
        &mut self,
        rows: PixelView<'_>,
    ) -> core::result::Result<(), zencodec::encode::BoxedError> {
        with_tone_mapped(&self.plan, rows, |p| self.inner.push_rows(p))
    }

    fn finish(self: Box<Self>) -> core::result::Result<EncodeOutput, zencodec::encode::BoxedError> {
        self.inner.finish()
    }
}

/// Row-level encode over a codec that only encodes whole images.
///
/// `begin` and `push_rows` collect tightly packed rows (allocated
/// fallibly); `finish` hands them to the codec's one-shot `encode`. Output
/// arrives at `finish` ([`OutputTiming::AT_FINISH`]).
///
/// [`OutputTiming::AT_FINISH`]: zencodec::encode::OutputTiming::AT_FINISH
struct BufferedRowEncoder {
    inner: Box<dyn DynStreamingEncoder + Send>,
    limits: Limits,
    failed: bool,
    /// Applied to the collected image at `finish` (re-encodes are written
    /// upright; see `crate::orient_fit`).
    orientation: zencodec::Orientation,
    /// Width, declared height (if `begin` ran) and pixel format.
    image: Option<(u32, Option<u32>, PixelFormat)>,
    rows: alloc::vec::Vec<u8>,
    filled: u32,
}

impl BufferedRowEncoder {
    fn new(inner: Box<dyn DynStreamingEncoder + Send>, limits: Limits) -> Self {
        Self {
            inner,
            limits,
            failed: false,
            orientation: zencodec::Orientation::Identity,
            image: None,
            rows: alloc::vec::Vec::new(),
            filled: 0,
        }
    }

    fn with_orientation(mut self, orientation: zencodec::Orientation) -> Self {
        self.orientation = orientation;
        self
    }

    fn row_bytes(
        width: u32,
        pixel_format: &PixelFormat,
    ) -> core::result::Result<usize, zencodec::encode::BoxedError> {
        (width as usize)
            .checked_mul(pixel_format.layout().bytes_per_pixel())
            .ok_or_else(|| "row size overflows usize".into())
    }
}

impl DynStreamingEncoder for BufferedRowEncoder {
    fn preferred_strip_height(&self) -> u32 {
        self.inner.preferred_strip_height()
    }

    fn encode(
        self: Box<Self>,
        pixels: PixelView<'_>,
    ) -> core::result::Result<EncodeOutput, zencodec::encode::BoxedError> {
        if self.image.is_some() || self.failed {
            return Err("one-shot encode after row encoding started".into());
        }
        self.inner.encode(pixels)
    }

    fn encode_in_place(
        self: Box<Self>,
        pixels: PixelViewMut<'_>,
    ) -> core::result::Result<EncodeOutput, zencodec::encode::BoxedError> {
        if self.image.is_some() || self.failed {
            return Err("one-shot encode after row encoding started".into());
        }
        self.inner.encode_in_place(pixels)
    }

    fn begin(
        &mut self,
        width: u32,
        height: u32,
        pixel_format: PixelFormat,
    ) -> core::result::Result<zencodec::encode::OutputTiming, zencodec::encode::BoxedError> {
        if self.image.is_some() || self.failed {
            return Err("begin after an earlier declaration or rows".into());
        }
        let (out_width, out_height) = self.orientation.output_dimensions(width, height);
        self.limits.check_dimensions(out_width, out_height)?;
        let total = Self::row_bytes(width, &pixel_format)?
            .checked_mul(height as usize)
            .ok_or("image size overflows usize")?;
        self.limits.check_memory(total as u64)?;
        self.rows
            .try_reserve_exact(total)
            .map_err(|_| -> zencodec::encode::BoxedError {
                "row buffer allocation failed".into()
            })?;
        self.image = Some((width, Some(height), pixel_format));
        Ok(zencodec::encode::OutputTiming::AT_FINISH)
    }

    fn push_rows(
        &mut self,
        rows: PixelView<'_>,
    ) -> core::result::Result<(), zencodec::encode::BoxedError> {
        if self.failed {
            return Err("row encoding already failed".into());
        }
        let result = (|| {
            let (width, height, ref pixel_format) = *self
                .image
                .get_or_insert_with(|| (rows.width(), None, rows.format().clone()));
            if rows.width() != width || rows.format() != pixel_format {
                return Err("rows differ in width or pixel format from the image".into());
            }
            let filled = self
                .filled
                .checked_add(rows.height())
                .ok_or("row count overflows u32")?;
            if height.is_some_and(|h| filled > h) {
                return Err("more rows than the declared height".into());
            }
            let (out_width, out_height) = self.orientation.output_dimensions(width, filled);
            self.limits.check_dimensions(out_width, out_height)?;
            let row_bytes = Self::row_bytes(width, pixel_format)?;
            let add = row_bytes
                .checked_mul(rows.height() as usize)
                .ok_or("strip size overflows usize")?;
            let total = self
                .rows
                .len()
                .checked_add(add)
                .ok_or("image size overflows usize")?;
            self.limits.check_memory(total as u64)?;
            self.rows
                .try_reserve(add)
                .map_err(|_| -> zencodec::encode::BoxedError {
                    "row buffer allocation failed".into()
                })?;
            for y in 0..rows.height() {
                self.rows.extend_from_slice(&rows.row(y)[..row_bytes]);
            }
            self.filled = filled;
            Ok(())
        })();
        if result.is_err() {
            self.failed = true;
        }
        result
    }

    fn finish(self: Box<Self>) -> core::result::Result<EncodeOutput, zencodec::encode::BoxedError> {
        let this = *self;
        if this.failed {
            return Err("row encoding already failed".into());
        }
        let (width, height, pixel_format) = this.image.ok_or("finish before any rows")?;
        if height.is_some_and(|h| h != this.filled) {
            return Err("fewer rows than the declared height".into());
        }
        let row_bytes = Self::row_bytes(width, &pixel_format)?;
        let pixels = PixelView::new(&this.rows, width, this.filled, row_bytes, &pixel_format)
            .map_err(|e| -> zencodec::encode::BoxedError { alloc::format!("{e:?}").into() })?;
        let output = match crate::orient_fit::orient(&pixels, this.orientation)? {
            Some(oriented) => this.inner.encode(oriented.as_view()),
            None => this.inner.encode(pixels),
        }?;
        this.limits.check_output_size(output.len() as u64)?;
        Ok(output)
    }
}

/// Build a streaming encoder for the specified format.
pub(crate) fn build_streaming_encoder(
    format: ImageFormat,
    params: EncodeParams<'_>,
) -> Result<StreamingEncoder> {
    // Only the encoder arms below consume `params`.
    #[cfg(not(any(
        feature = "jpeg",
        feature = "webp",
        feature = "gif",
        feature = "png",
        feature = "avif-encode",
        feature = "jxl-encode",
        feature = "bitmaps",
        feature = "bitmaps-bmp",
        feature = "bitmaps-qoi",
        feature = "bitmaps-tga",
        feature = "bitmaps-hdr",
        feature = "tiff"
    )))]
    let _ = params;
    dispatch_format! {
        format, unsupported = Err(at!(CodecError::UnsupportedFormat(format)));
        Jpeg => "jpeg" => crate::codecs::jpeg::build_streaming(params),
        WebP => "webp" => crate::codecs::webp::build_streaming(params),
        Gif => "gif" => crate::codecs::gif::build_streaming(params),
        Png => "png" => crate::codecs::png::build_streaming(params),
        Avif => "avif-encode" => crate::codecs::avif_enc::build_streaming(params),
        Jxl => "jxl-encode" => crate::codecs::jxl_enc::build_streaming(params),
        Pnm => "bitmaps" => crate::codecs::pnm::build_streaming(params),
        Bmp => "bitmaps-bmp" => crate::codecs::bmp::build_streaming(params),
        Farbfeld => "bitmaps" => crate::codecs::farbfeld::build_streaming(params),
        Tiff => "tiff" => crate::codecs::tiff::build_streaming(params),
        Qoi => "bitmaps-qoi" => crate::codecs::qoi::build_streaming(params),
        Tga => "bitmaps-tga" => crate::codecs::tga::build_streaming(params),
        Hdr => "bitmaps-hdr" => crate::codecs::hdr::build_streaming(params);
        _ => Err(at!(CodecError::UnsupportedFormat(format))),
    }
}

/// Build a type-erased encoder for the specified format.
///
/// Each codec arm delegates to its `build_trait_encoder` which builds
/// the codec-specific config, creates the encode job, and returns
/// a closure that calls `Encoder::encode(pixels)` via the trait.
pub(crate) fn build_encoder<'a>(
    format: ImageFormat,
    params: EncodeParams<'a>,
) -> Result<BuiltEncoder<'a>> {
    // Only the encoder arms below consume `params`.
    #[cfg(not(any(
        feature = "jpeg",
        feature = "webp",
        feature = "gif",
        feature = "png",
        feature = "avif-encode",
        feature = "jxl-encode",
        feature = "bitmaps",
        feature = "bitmaps-bmp",
        feature = "bitmaps-qoi",
        feature = "bitmaps-tga",
        feature = "bitmaps-hdr",
        feature = "tiff"
    )))]
    let _ = params;
    dispatch_format! {
        format, unsupported = Err(at!(CodecError::UnsupportedFormat(format)));
        Jpeg => "jpeg" => Ok(crate::codecs::jpeg::build_trait_encoder(params)),
        WebP => "webp" => Ok(crate::codecs::webp::build_trait_encoder(params)),
        Gif => "gif" => Ok(crate::codecs::gif::build_trait_encoder(params)),
        Png => "png" => Ok(crate::codecs::png::build_trait_encoder(params)),
        Avif => "avif-encode" => Ok(crate::codecs::avif_enc::build_trait_encoder(params)),
        Jxl => "jxl-encode" => Ok(crate::codecs::jxl_enc::build_trait_encoder(params)),
        Pnm => "bitmaps" => Ok(crate::codecs::pnm::build_trait_encoder(params)),
        Bmp => "bitmaps-bmp" => Ok(crate::codecs::bmp::build_trait_encoder(params)),
        Farbfeld => "bitmaps" => Ok(crate::codecs::farbfeld::build_trait_encoder(params)),
        Tiff => "tiff" => Ok(crate::codecs::tiff::build_trait_encoder(params)),
        Qoi => "bitmaps-qoi" => Ok(crate::codecs::qoi::build_trait_encoder(params)),
        Tga => "bitmaps-tga" => Ok(crate::codecs::tga::build_trait_encoder(params)),
        Hdr => "bitmaps-hdr" => Ok(crate::codecs::hdr::build_trait_encoder(params));
        _ => Err(at!(CodecError::UnsupportedFormat(format))),
    }
}

#[cfg(test)]
#[allow(deprecated)] // Exercise the existing compatibility serializer.
mod fold_tests {
    use super::*;
    use zencodec::Orientation;
    use zenmeta::exif::Exif;

    fn tag_of(meta: &Metadata) -> Option<Orientation> {
        meta.exif
            .as_deref()
            .and_then(Exif::parse)
            .and_then(|e| e.orientation())
    }

    #[test]
    fn authors_a_blob_when_none_exists() {
        let m = Metadata::none().with_orientation(Orientation::Rotate90);
        let out = fold_orientation_into_exif(m, ImageFormat::Jpeg);
        assert_eq!(tag_of(&out), Some(Orientation::Rotate90));
        assert_eq!(out.orientation, Orientation::Rotate90);
    }

    #[test]
    fn inserts_the_tag_into_a_blob_that_lacks_it_and_keeps_other_fields() {
        let mut e = Exif::new(zenmeta::exif::TextEncoding::Ascii);
        e.set_copyright("(c) test");
        let m = Metadata::none()
            .with_exif(e.to_bytes())
            .with_orientation(Orientation::Rotate270);
        let out = fold_orientation_into_exif(m, ImageFormat::Png);
        assert_eq!(tag_of(&out), Some(Orientation::Rotate270));
        let parsed = Exif::parse(out.exif.as_deref().unwrap()).unwrap();
        assert_eq!(parsed.copyright().as_deref(), Some("(c) test"));
    }

    #[test]
    fn leaves_identity_native_carriers_and_existing_tags_alone() {
        // Identity: nothing to emit.
        let m = Metadata::none();
        assert!(
            fold_orientation_into_exif(m, ImageFormat::WebP)
                .exif
                .is_none()
        );
        // AVIF carries orientation natively (irot/imir) — no EXIF authored.
        let m = Metadata::none().with_orientation(Orientation::Rotate90);
        assert!(
            fold_orientation_into_exif(m, ImageFormat::Avif)
                .exif
                .is_none()
        );
        // Existing tag: blob byte-identical (reconciliation is the policy's job).
        let mut e = Exif::new(zenmeta::exif::TextEncoding::Ascii);
        e.set_orientation(Orientation::Rotate180);
        let blob = e.to_bytes();
        let m = Metadata::none()
            .with_exif(blob.clone())
            .with_orientation(Orientation::Rotate90);
        let out = fold_orientation_into_exif(m, ImageFormat::Jpeg);
        assert_eq!(out.exif.as_deref(), Some(blob.as_slice()));
    }
}
