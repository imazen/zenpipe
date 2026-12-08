use alloc::{sync::Arc, vec, vec::Vec};

use zencodec::storage::StorageBudget;
use zencodec::time::{TimeBase, Timestamp};
use zencodec_media::frame::OwnedPlanes;
use zencodec_media::frame::{Frame, FrameGeometry, FrameInterpretation, FrameTiming, Presentation};
use zenpixels::{
    BitPacking, ChromaSiting, ChromaSubsampling, PlanarLayout, PlaneBuf, PlaneFormat, PlaneRole,
    SampleType, StorageSample,
};

use super::repack_frame_tight;

fn frame_420(formats: &[PlaneFormat], planes: Vec<PlaneBuf>) -> Frame {
    let layout =
        PlanarLayout::new(formats, ChromaSubsampling::Yuv420, ChromaSiting::TopLeft).unwrap();
    Frame::new(
        Arc::new(OwnedPlanes::new(planes)),
        Arc::new(FrameInterpretation::new(FrameGeometry::full(4, 4), layout)),
        FrameTiming::at(Timestamp::new(17, TimeBase::new(1, 1000).unwrap()))
            .with_duration_ticks(13),
        Presentation::KEYFRAME,
    )
}

#[cfg(feature = "webm")]
fn assert_pump_refuses_component<S: StorageSample + From<u8>>(
    declared: [PlaneFormat; 3],
    actual: [PlaneFormat; 3],
) {
    use core::error::Error;

    use zencodec::CodecSet;
    use zencodec::source::SourceAccess;
    use zencodec_media::frame::MapError;
    use zencodec_media::registry::ContainerId;
    use zencodec_media::track::CodecId;

    use super::MediaPump;
    use crate::bundles;
    use crate::engine::{Engine, Failure, OutputIntent, PublicationMode, Run, WorkspacePolicy};

    let planes = actual
        .iter()
        .zip([8, 64, 192])
        .map(|(&format, sample)| {
            let (width, height) = format.plane_dimensions_for_frame(4, 4);
            PlaneBuf::from_samples(
                vec![S::from(sample); (width * height) as usize],
                width,
                height,
                format,
            )
            .unwrap()
        })
        .collect();
    let set = bundles::register_all_enabled(CodecSet::new()).unwrap();
    let storage = StorageBudget::new(0, 0);
    let run = Run::new()
        .with_storage(storage.clone())
        .with_workspace_policy(WorkspacePolicy::BestEffort);
    let intent = OutputIntent::video(ContainerId::Webm, CodecId::Vp9)
        .with_publication(PublicationMode::Incremental);
    let mut pump = MediaPump::prepare_transcode(
        Engine::new(set).unwrap(),
        ContainerId::Webm,
        &SourceAccess::forward_stream(),
        intent,
        &run,
    )
    .unwrap();
    pump.pending_frames_for_enc
        .push_back(frame_420(&declared, planes));

    let error = pump.advance().unwrap_err();
    assert_eq!(error.error().failure(), &Failure::BackendFailure);
    let cause = error
        .error()
        .source()
        .unwrap()
        .downcast_ref::<MapError>()
        .unwrap();
    assert!(matches!(
        cause,
        MapError::Component {
            index: 1,
            expected_dimensions: (2, 2),
            actual_dimensions: (2, 2),
            expected_format,
            actual_format,
        } if *expected_format == declared[1] && *actual_format == actual[1]
    ));
    assert!(pump.encoder.is_none());
    assert!(pump.faulted);
    assert_eq!(pump.committed_bytes(), 0);
    assert_eq!(storage.reserved_bytes(), 0);
    assert_eq!(storage.reserved_objects(), 0);
}

#[cfg(feature = "webm")]
#[test]
fn media_pump_refuses_reversed_chroma_roles() {
    let y = PlaneFormat::new(PlaneRole::Y, SampleType::U8);
    let cb = PlaneFormat::new(PlaneRole::Cb, SampleType::U8).with_subsampling_420();
    let cr = PlaneFormat::new(PlaneRole::Cr, SampleType::U8).with_subsampling_420();
    assert_pump_refuses_component::<u8>([y, cb, cr], [y, cr, cb]);
}

#[cfg(feature = "webm")]
#[test]
fn media_pump_refuses_contradictory_word_packing() {
    let y = PlaneFormat::new(PlaneRole::Y, SampleType::U16);
    let cb = PlaneFormat::new(PlaneRole::Cb, SampleType::U16).with_subsampling_420();
    let cr = PlaneFormat::new(PlaneRole::Cr, SampleType::U16).with_subsampling_420();
    let shifted = cb
        .try_with_packing(BitPacking::shifted(10, 3).unwrap())
        .unwrap();
    let lsb = cb.try_with_packing(BitPacking::lsb(10).unwrap()).unwrap();
    assert_pump_refuses_component::<u16>([y, shifted, cr], [y, lsb, cr]);
}

fn assert_repacked_chroma<S: StorageSample>(
    chroma_format: PlaneFormat,
    padded: [S; 12],
    active: [[S; 4]; 2],
) {
    assert_eq!(chroma_format.sample(), S::SAMPLE_TYPE);
    let y_format = PlaneFormat::new(PlaneRole::Y, S::SAMPLE_TYPE);
    let luma = PlaneBuf::from_samples(vec![S::default(); 16], 4, 4, y_format).unwrap();
    let word_bytes = core::mem::size_of::<S>();
    let source_budget = StorageBudget::new(core::mem::size_of_val(&padded), 1);
    let mut source = source_budget.filled(padded.len(), S::default()).unwrap();
    source.as_mut_slice().copy_from_slice(&padded);
    let chroma = PlaneBuf::from_external(source.freeze(), 2, 2, 6 * word_bytes, chroma_format)
        .map_err(|(error, _)| error)
        .unwrap();
    let frame = frame_420(&[y_format, chroma_format], vec![luma, chroma]);
    let timing = frame.timing();
    let interpretation = Arc::clone(frame.interpretation());
    let tight_bytes = 24 * word_bytes;

    let budget = StorageBudget::new(tight_bytes, 2);
    let repacked = repack_frame_tight(frame.clone(), &budget).unwrap();
    assert_eq!(budget.reserved_bytes(), tight_bytes);
    assert_eq!(budget.reserved_objects(), 2);
    assert_eq!(repacked.timing(), timing);
    assert_eq!(repacked.presentation(), Presentation::KEYFRAME);
    assert!(Arc::ptr_eq(repacked.interpretation(), &interpretation));
    {
        let mapped = repacked.map().unwrap();
        assert_eq!(mapped.plane_count(), 2);
        let chroma = mapped.plane(1).unwrap();
        assert_eq!(chroma.format(), chroma_format);
        let (chroma_data, chroma_stride) = chroma.as_strided().unwrap();
        assert_eq!(chroma_stride, 4 * word_bytes);
        assert_eq!(chroma_data.len(), 8 * word_bytes);
        for (y, expected) in active.iter().enumerate() {
            assert_eq!(chroma.row_raw_words::<S>(y as u32).unwrap(), expected);
        }
    }
    drop(repacked);
    assert_eq!(budget.reserved_bytes(), 0);
    assert_eq!(budget.reserved_objects(), 0);

    let short_budget = StorageBudget::new(tight_bytes - 1, 2);
    let err = repack_frame_tight(frame, &short_budget).unwrap_err();
    assert_eq!(
        err.error().failure(),
        &crate::engine::Failure::ResourceLimit
    );
    assert_eq!(short_budget.reserved_bytes(), 0);
    assert_eq!(short_budget.reserved_objects(), 0);
    assert_eq!(source_budget.reserved_bytes(), 0);
    assert_eq!(source_budget.reserved_objects(), 0);
}

#[test]
fn repack_preserves_padded_cbcr_order_and_accounting() {
    let format = PlaneFormat::new(PlaneRole::CbCr, SampleType::U8).with_subsampling_420();
    assert_repacked_chroma::<u8>(
        format,
        [11, 100, 22, 110, 241, 242, 33, 120, 44, 130, 243, 244],
        [[11, 100, 22, 110], [33, 120, 44, 130]],
    );
}

#[test]
fn repack_preserves_padded_shifted_u16_crcb_order_and_accounting() {
    let format = PlaneFormat::new(PlaneRole::CrCb, SampleType::U16)
        .with_subsampling_420()
        .try_with_packing(BitPacking::shifted(10, 3).unwrap())
        .unwrap();
    assert_repacked_chroma::<u16>(
        format,
        [
            0x18a0, 0x58, 0x12e0, 0x110, 0xffff, 0xeeee, 0x17a8, 0x318, 0x1ff0, 0x568, 0xdddd,
            0xcccc,
        ],
        [
            [0x18a0, 0x58, 0x12e0, 0x110],
            [0x17a8, 0x318, 0x1ff0, 0x568],
        ],
    );
}
