#![cfg(all(feature = "tiff", feature = "png"))]

use zencodec::{
    ImageFormat, SharedPulse,
    collection::{Composition, ImageRequest, OpenRequest, SelectionError},
    image::{ImageGeometry, ImageInterpretation, ImageOutput},
    operation::PolicySet,
    source::{ReadAtShim, SliceReadAt},
};
use zencodecs::{
    AllowedFormats, CollectionTarget, EncodeRequest, Limits, collection_codecs,
    transcode_collection,
};
use zenpixels::{Orientation, PixelBuf, PixelFormat, PixelRect};

fn page(width: u32, gray: u8) -> ImageOutput {
    let pixels = PixelBuf::from_samples(
        vec![gray; width as usize],
        width,
        1,
        PixelFormat::GRAY8_SRGB,
    )
    .unwrap();
    let geometry = ImageGeometry {
        canvas_width: width,
        canvas_height: 1,
        region: PixelRect {
            x: 0,
            y: 0,
            width,
            height: 1,
        },
    };
    ImageOutput::packed(
        pixels,
        Vec::new(),
        ImageInterpretation::packed(geometry, Orientation::Identity),
    )
    .unwrap()
}

#[test]
fn selects_a_page_for_png_and_reorders_tiff_pages() {
    let opts = zentiff::TiffEncodeConfig::default();
    let data = zentiff::collection::encode_pages(
        [Ok(page(2, 33)), Ok(page(3, 197))],
        &opts,
        &enough::Unstoppable,
    )
    .unwrap();
    let allowed = AllowedFormats::all();
    let codec_set = collection_codecs(&allowed);
    let request = OpenRequest::new(Composition::Composited, 20);
    let mut input = ReadAtShim(SliceReadAt::new(&data));
    let format = ImageFormat::Tiff;
    let mut input = codec_set
        .open_collection(
            format,
            &mut input,
            request.clone(),
            PolicySet::new(),
            SharedPulse::default(),
        )
        .unwrap();
    let mut pages = input.images().unwrap();
    let first = input.next(&mut pages).unwrap().unwrap();
    let second = input.next(&mut pages).unwrap().unwrap();
    let png = transcode_collection(
        format,
        &mut input,
        core::slice::from_ref(&second),
        CollectionTarget::still(EncodeRequest::new(ImageFormat::Png)),
    )
    .unwrap();
    let oracle = std::env::var_os("ZENCODECS_COLLECTION_ORACLE_DIR").map(std::path::PathBuf::from);
    if let Some(dir) = &oracle {
        std::fs::write(dir.join("selected.png"), png.data()).unwrap();
    }
    let pixels = zencodecs::decode_full_frame(png.data(), &allowed)
        .unwrap()
        .into_buffer();
    assert_eq!(pixels.width(), 3);
    assert!(pixels.as_view().row(0).iter().all(|&sample| sample == 197));

    let tiff = |limits| CollectionTarget::Tiff {
        config: &opts,
        limits,
        pulse: SharedPulse::default(),
        registry: &allowed,
    };
    let output = transcode_collection(
        format,
        &mut input,
        &[second, first.clone(), first.clone()],
        tiff(Limits::none()),
    )
    .unwrap();
    if let Some(dir) = oracle {
        std::fs::write(dir.join("selected.tif"), output.data()).unwrap();
    }
    let mut output = ReadAtShim(SliceReadAt::new(output.data()));
    let mut output = codec_set
        .open_collection(
            format,
            &mut output,
            request,
            PolicySet::new(),
            SharedPulse::default(),
        )
        .unwrap();
    let mut pages = output.images().unwrap();
    for expected in [vec![197; 3], vec![33; 2], vec![33; 2]] {
        let id = output.next(&mut pages).unwrap().unwrap();
        output
            .decode(&id, &ImageRequest::new())
            .unwrap()
            .with_pixels(|view| {
                assert_eq!(view.row(0), expected);
            })
            .unwrap();
    }
    assert!(output.next(&mut pages).unwrap().is_none());
    let foreign = transcode_collection(
        format,
        &mut output,
        core::slice::from_ref(&first),
        tiff(Limits::none()),
    )
    .err()
    .unwrap();
    assert!(matches!(
        zencodec::find_cause::<SelectionError>(&foreign),
        Some(SelectionError::ForeignImage)
    ));
    let over_pixels = transcode_collection(
        format,
        &mut input,
        &[first.clone(), first],
        tiff(Limits::none().with_max_total_pixels(3)),
    )
    .err()
    .unwrap();
    assert!(matches!(
        zencodec::find_cause::<zencodec::LimitExceeded>(&over_pixels),
        Some(zencodec::LimitExceeded::TotalPixels { actual: 4, max: 3 })
    ));
}
