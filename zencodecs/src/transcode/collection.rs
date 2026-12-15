use alloc::boxed::Box;
use whereat::at;
use zencodec::{
    collection::{Collection, ImageId, ImageRequest},
    encode::EncodeOutput,
    operation::{CheckedCollection, OperationPolicy},
};

use crate::{CodecError, EncodeRequest, ImageFormat, Result};

/// Target for explicit selection from an opened image collection.
#[non_exhaustive]
pub enum CollectionTarget<'a> {
    /// Transcode exactly one selected image using the ordinary encoder request.
    Still(Box<EncodeRequest<'a>>),
    /// Write the selected images in caller order to one TIFF.
    #[cfg(feature = "tiff")]
    Tiff {
        /// TIFF compression and predictor settings.
        config: &'a zentiff::TiffEncodeConfig,
        /// Per-page dimensions, total output pixels and encoded byte limit.
        limits: crate::Limits,
        /// Cancellation throughout selection and encode.
        pulse: crate::SharedPulse,
        /// Runtime authorization for the TIFF encoder.
        registry: &'a crate::AllowedFormats,
    },
}

impl<'a> CollectionTarget<'a> {
    /// Select an ordinary still-image encoder.
    pub fn still(request: EncodeRequest<'a>) -> Self {
        Self::Still(Box::new(request))
    }
}

/// Transcode images selected by ID from the same opened, checked collection.
///
/// Enumerate the source with `images` or `children` before passing its IDs
/// here. IDs from another opening fail during selection. A still target
/// requires exactly one ID. TIFF writes one page per ID in the supplied order,
/// allowing differently sized pages and repeated IDs. An error discards the
/// entire file.
pub fn transcode_collection<C: Collection, R: OperationPolicy>(
    source_format: ImageFormat,
    source: &mut CheckedCollection<C, R>,
    selection: &[ImageId],
    target: CollectionTarget<'_>,
) -> Result<EncodeOutput> {
    if selection.is_empty() {
        return Err(at!(CodecError::InvalidInput(
            "select at least one image".into()
        )));
    }
    let mut decode = |id| {
        source
            .decode(id, &ImageRequest::new())
            .map(|outcome| outcome.into_output())
            .map_err(|error| at!(CodecError::from_codec(source_format, error)))
    };
    match target {
        CollectionTarget::Still(request) => {
            let [id] = selection else {
                return Err(at!(CodecError::InvalidInput(
                    "a still target requires exactly one selected image".into()
                )));
            };
            request.encode_collection_image(&decode(id)?, source_format)
        }
        #[cfg(feature = "tiff")]
        CollectionTarget::Tiff {
            config,
            limits,
            pulse,
            registry,
        } => {
            use enough::Stop;
            let format = ImageFormat::Tiff;
            if !registry.can_encode(format) {
                return Err(at!(CodecError::DisabledFormat(format)));
            }
            let mut total = 0u64;
            let pages = selection.iter().map(
                |id| -> core::result::Result<_, zencodec::collection::Cause> {
                    pulse
                        .check()
                        .map_err(|reason| at!(CodecError::Stopped(reason)))?;
                    let image = decode(id)?;
                    let geometry = image.interpretation().geometry.region;
                    limits
                        .check_dimensions(geometry.width, geometry.height)
                        .map_err(whereat::At::wrap)?;
                    total = total
                        .checked_add(u64::from(geometry.width) * u64::from(geometry.height))
                        .ok_or_else(|| {
                            at!(CodecError::LimitExceeded(
                                "selected page pixels overflow".into()
                            ))
                        })?;
                    limits
                        .check_total_pixels(total)
                        .map_err(whereat::At::wrap)?;
                    Ok(image)
                },
            );
            let data = zentiff::collection::encode_pages(pages, config, &pulse)
                .map_err(|error| at!(CodecError::from_codec_boxed(format, error)))?;
            limits
                .check_output_size(data.len() as u64)
                .map_err(|error| at!(CodecError::from_codec(format, error)))?;
            Ok(EncodeOutput::new(data, format))
        }
    }
}

/// Build the native collection registry for the enabled and permitted codecs.
/// Use `CodecSet::open_collection` to set the source view and discovery budget.
pub fn collection_codecs(registry: &crate::AllowedFormats) -> zencodec::CodecSet {
    #[allow(unused_mut)]
    let mut codecs = zencodec::CodecSet::new();
    // An empty feature configuration still exposes an empty registry.
    let _ = registry;
    #[cfg(feature = "tiff")]
    if registry.can_decode(ImageFormat::Tiff) {
        codecs = codecs.with_collection(zentiff::collection::TiffCollectionFactory::new());
    }
    #[cfg(feature = "heic-decode")]
    if registry.can_decode(ImageFormat::Heic) {
        codecs = codecs.with_collection(heic::HeicCollectionFactory::default());
    }
    #[cfg(feature = "pdf-decode")]
    if registry.can_decode(ImageFormat::Custom(&zenpdf::PDF_FORMAT)) {
        codecs = codecs.with_collection(zenpdf::PdfCollectionFactory::default());
    }
    codecs
}
