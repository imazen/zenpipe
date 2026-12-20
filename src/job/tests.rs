use super::*;

#[test]
fn layout_normalization_keeps_narrow_u16_samples_and_interpretation() {
    let descriptor = zenpixels::PixelFormat::RGBA16_SRGB
        .with_range(zenpixels::SignalRange::Narrow)
        .unwrap();
    let data: Vec<u8> = [4096u16, 60160, 32768, 65535]
        .into_iter()
        .flat_map(u16::to_ne_bytes)
        .collect();
    let source =
        crate::sources::MaterializedSource::from_data(data.clone(), 1, 1, descriptor.clone());
    let normalized = ensure_rgba(Box::new(source)).unwrap();
    assert_eq!(normalized.format(), descriptor);
    let output = crate::sources::MaterializedSource::from_source(normalized).unwrap();
    assert_eq!(&output.data()[..data.len()], data.as_slice());
}

// ── Default output format (JSON-JOB-SPEC.md `encode.format`) ──
//
// Regression for `roundtrip_jpeg_no_nodes` (below, `nodes-jpeg`): with no
// format/extension/encode node the selector saw `format: None`, treated it
// as `Auto`, and a JPEG job came back as JPEG XL.

#[test]
fn default_format_is_keep_without_quality_profile() {
    let mut intent = zencodecs::CodecIntent::default();
    assert_eq!(intent.format, None);
    resolve_default_format(&mut intent);
    assert_eq!(intent.format, Some(zencodecs::FormatChoice::Keep));
}

#[test]
fn default_format_is_auto_with_quality_profile() {
    let mut intent =
        zencodecs::CodecIntent::new().with_quality_profile(zencodecs::QualityProfile::Good);
    resolve_default_format(&mut intent);
    assert_eq!(intent.format, Some(zencodecs::FormatChoice::Auto));
}

#[test]
fn explicit_format_is_left_alone() {
    let mut intent = zencodecs::CodecIntent::new()
        .with_format(zencodecs::FormatChoice::Specific(
            zencodec::ImageFormat::Png,
        ))
        .with_quality_profile(zencodecs::QualityProfile::Good);
    resolve_default_format(&mut intent);
    assert_eq!(
        intent.format,
        Some(zencodecs::FormatChoice::Specific(
            zencodec::ImageFormat::Png
        ))
    );
}

// ── Builder pattern ──

#[test]
fn builder_chaining_compiles_and_returns_self() {
    // Every builder method should return Self, enabling method chaining.
    let nodes: Vec<Box<dyn zennode::NodeInstance>> = vec![];
    let converters: Vec<&dyn crate::bridge::NodeConverter> = vec![];
    let _job = ImageJob::new()
        .add_input(0, vec![0u8; 4])
        .add_input_ref(2, &[1, 2, 3])
        .add_output(1)
        .with_decode_io(0)
        .with_encode_io(1)
        .with_nodes(&nodes)
        .with_converters(&converters)
        .with_intent(zencodecs::CodecIntent::default())
        .with_cms(CmsMode::None)
        .with_limits(Limits::default())
        .with_registry(zencodecs::AllowedFormats::all());
    // If this compiles, chaining works.
}

#[test]
fn builder_defaults() {
    let job = ImageJob::new();
    assert_eq!(job.decode_io_id, 0);
    assert_eq!(job.encode_io_id, 1);
    assert!(job.io.is_empty());
    assert!(job.nodes.is_empty());
    assert!(job.converters.is_empty());
    assert!(job.limits.is_none());
    assert!(job.codec_config.is_none());
    assert!(job.trace_config.is_none());
}

#[test]
fn builder_add_input_stores_data() {
    let data = vec![10u8, 20, 30];
    let job = ImageJob::new().add_input(5, data.clone());
    assert!(job.io.contains_key(&5));
    match &job.io[&5] {
        IoSlot::Input(d) => assert_eq!(d, &data),
        IoSlot::Output => panic!("expected Input"),
    }
}

#[test]
fn builder_add_input_ref_clones_data() {
    let data = [10u8, 20, 30];
    let job = ImageJob::new().add_input_ref(3, &data);
    match &job.io[&3] {
        IoSlot::Input(d) => assert_eq!(d.as_slice(), &data),
        IoSlot::Output => panic!("expected Input"),
    }
}

#[test]
fn builder_add_output_stores_output_variant() {
    let job = ImageJob::new().add_output(7);
    assert!(job.io.contains_key(&7));
    assert!(matches!(job.io[&7], IoSlot::Output));
}

#[test]
fn builder_overwrite_io_slot() {
    // Adding input then output to the same io_id should overwrite.
    let job = ImageJob::new().add_input(0, vec![1, 2, 3]).add_output(0);
    assert!(matches!(job.io[&0], IoSlot::Output));
}

// ── get_io_bytes ──

#[test]
fn get_io_bytes_returns_input_data() {
    let mut io = HashMap::new();
    io.insert(0, IoSlot::Input(vec![0xDE, 0xAD, 0xBE, 0xEF]));
    let bytes = get_io_bytes(&io, 0);
    assert_eq!(bytes, Some([0xDE, 0xAD, 0xBE, 0xEF].as_slice()));
}

#[test]
fn get_io_bytes_returns_none_for_output_slot() {
    let mut io = HashMap::new();
    io.insert(1, IoSlot::Output);
    assert_eq!(get_io_bytes(&io, 1), None);
}

#[test]
fn get_io_bytes_returns_none_for_missing_key() {
    let io: HashMap<i32, IoSlot> = HashMap::new();
    assert_eq!(get_io_bytes(&io, 42), None);
}

#[test]
fn get_io_bytes_empty_input() {
    let mut io = HashMap::new();
    io.insert(0, IoSlot::Input(vec![]));
    assert_eq!(get_io_bytes(&io, 0), Some([].as_slice()));
}

// ── Error paths ──

#[test]
fn deadline_is_shared_instead_of_restarted_for_each_stage() {
    use enough::Stop;
    let mut job = ImageJob::new()
        .with_limits(Limits::NONE.with_max_duration(core::time::Duration::from_secs(3600)));
    // Model a job whose original deadline has already expired. Asking for
    // the control at another stage must not grant a fresh hour.
    job.run_control = Some(zencodecs::SharedPulse::new(
        zencodec::how_far::StopOnly::new(crate::limits::Deadline::new(core::time::Duration::ZERO)),
    ));
    for _ in 0..3 {
        assert_eq!(job.control().check(), Err(enough::StopReason::TimedOut));
    }
}

#[test]
fn run_with_no_input_returns_error() {
    // No IO slots at all — run() should fail looking for decode_io_id=0.
    let result = ImageJob::new().add_output(1).run();
    assert!(result.is_err());
    let err = result.unwrap_err();
    let msg = alloc::format!("{err}");
    assert!(
        msg.contains("no input data"),
        "expected 'no input data' error, got: {msg}"
    );
}

#[test]
fn run_with_output_slot_as_decode_input_returns_error() {
    // decode_io_id=0 points to an Output slot, not Input.
    let result = ImageJob::new().add_output(0).add_output(1).run();
    assert!(result.is_err());
    let err = result.unwrap_err();
    let msg = alloc::format!("{err}");
    assert!(
        msg.contains("no input data"),
        "expected 'no input data' error, got: {msg}"
    );
}

#[test]
fn run_with_invalid_image_data_returns_probe_error() {
    // Valid Input slot but garbage data — probe should fail.
    let result = ImageJob::new()
        .add_input(0, vec![0, 0, 0, 0])
        .add_output(1)
        .run();
    assert!(result.is_err());
    let err = result.unwrap_err();
    let msg = alloc::format!("{err}");
    assert!(
        msg.contains("unrecognized") || msg.contains("codec") || msg.contains("format"),
        "expected probe error, got: {msg}"
    );
}

#[test]
fn run_with_custom_decode_io_id_missing_returns_error() {
    // Set decode_io_id=5 but only have input at io_id=0.
    let result = ImageJob::new()
        .add_input(0, vec![1, 2, 3])
        .add_output(1)
        .with_decode_io(5)
        .run();
    assert!(result.is_err());
    let msg = alloc::format!("{}", result.unwrap_err());
    assert!(msg.contains("no input data for io_id 5"), "got: {msg}");
}

// ── CmsMode default ──

#[test]
fn cms_mode_default_is_preserve() {
    assert!(matches!(CmsMode::default(), CmsMode::Preserve));
}

// ── IoSlot Clone ──

#[test]
fn io_slot_input_clone() {
    let original = IoSlot::Input(vec![1, 2, 3, 4]);
    let cloned = original.clone();
    match (&original, &cloned) {
        (IoSlot::Input(a), IoSlot::Input(b)) => assert_eq!(a, b),
        _ => panic!("clone changed variant"),
    }
}

#[test]
fn io_slot_output_clone() {
    let original = IoSlot::Output;
    let cloned = original.clone();
    assert!(matches!(cloned, IoSlot::Output));
}

// ── Struct field access ──

#[test]
fn encode_result_fields() {
    let er = EncodeResult {
        io_id: 1,
        bytes: vec![0xFF, 0xD8],
        width: 100,
        height: 200,
        format: zencodec::ImageFormat::Jpeg,
        mime_type: String::from("image/jpeg"),
        extension: String::from("jpg"),
    };
    assert_eq!(er.io_id, 1);
    assert_eq!(er.bytes, vec![0xFF, 0xD8]);
    assert_eq!(er.width, 100);
    assert_eq!(er.height, 200);
    assert_eq!(er.format, zencodec::ImageFormat::Jpeg);
    assert_eq!(er.mime_type, "image/jpeg");
    assert_eq!(er.extension, "jpg");
}

#[test]
fn encode_result_clone_and_debug() {
    let er = EncodeResult {
        io_id: 0,
        bytes: vec![],
        width: 1,
        height: 1,
        format: zencodec::ImageFormat::Jpeg,
        mime_type: String::new(),
        extension: String::new(),
    };
    let cloned = er.clone();
    assert_eq!(cloned.io_id, er.io_id);
    // Debug should not panic.
    let _ = alloc::format!("{:?}", er);
}

#[test]
fn decode_info_fields() {
    let di = DecodeInfo {
        io_id: 0,
        width: 640,
        height: 480,
        format: zencodec::ImageFormat::Jpeg,
        has_alpha: false,
        has_animation: false,
        mime_type: String::from("image/jpeg"),
    };
    assert_eq!(di.io_id, 0);
    assert_eq!(di.width, 640);
    assert_eq!(di.height, 480);
    assert_eq!(di.format, zencodec::ImageFormat::Jpeg);
    assert!(!di.has_alpha);
    assert!(!di.has_animation);
    assert_eq!(di.mime_type, "image/jpeg");
}

#[test]
fn decode_info_clone_and_debug() {
    let di = DecodeInfo {
        io_id: 0,
        width: 1,
        height: 1,
        format: zencodec::ImageFormat::Png,
        has_alpha: true,
        has_animation: false,
        mime_type: String::from("image/png"),
    };
    let cloned = di.clone();
    assert_eq!(cloned.format, di.format);
    let _ = alloc::format!("{:?}", di);
}

#[test]
fn job_result_fields() {
    let jr = JobResult {
        encode_results: vec![EncodeResult {
            io_id: 1,
            bytes: vec![1, 2, 3],
            width: 10,
            height: 10,
            format: zencodec::ImageFormat::Png,
            mime_type: String::from("image/png"),
            extension: String::from("png"),
        }],
        decode_infos: vec![DecodeInfo {
            io_id: 0,
            width: 10,
            height: 10,
            format: zencodec::ImageFormat::Png,
            has_alpha: false,
            has_animation: false,
            mime_type: String::from("image/png"),
        }],
        selection: None,
        trace: None,
    };
    assert_eq!(jr.encode_results.len(), 1);
    assert_eq!(jr.decode_infos.len(), 1);
    assert_eq!(jr.encode_results[0].io_id, 1);
    assert_eq!(jr.decode_infos[0].io_id, 0);
}

#[test]
fn job_result_clone_and_debug() {
    let jr = JobResult {
        encode_results: vec![],
        decode_infos: vec![],
        selection: None,
        trace: None,
    };
    let cloned = jr.clone();
    assert!(cloned.encode_results.is_empty());
    let _ = alloc::format!("{:?}", jr);
}

// ── CmsMode variants ──

#[test]
fn cms_mode_copy() {
    let mode = CmsMode::SceneReferred;
    let copied = mode;
    assert!(matches!(copied, CmsMode::SceneReferred));
}

#[test]
fn cms_mode_debug() {
    let _ = alloc::format!("{:?}", CmsMode::SrgbCompat);
    let _ = alloc::format!("{:?}", CmsMode::SceneReferred);
    let _ = alloc::format!("{:?}", CmsMode::None);
}

#[cfg(feature = "nodes-jxl")]
#[test]
fn jxl_level10_override_reaches_image_job_probe() {
    use zencodecs::config::CodecConfig;
    use zencodecs::{CodecIntent, FormatChoice, JxlCodestreamLevel, JxlDecoderConfig};

    // 16x16 linear RGBA F32, generated by the jxl_capability round trip.
    const JXL: &[u8] = &[
        0x00, 0x00, 0x00, 0x0c, 0x4a, 0x58, 0x4c, 0x20, 0x0d, 0x0a, 0x87, 0x0a, 0x00, 0x00, 0x00,
        0x14, 0x66, 0x74, 0x79, 0x70, 0x6a, 0x78, 0x6c, 0x20, 0x00, 0x00, 0x00, 0x00, 0x6a, 0x78,
        0x6c, 0x20, 0x00, 0x00, 0x00, 0x09, 0x6a, 0x78, 0x6c, 0x6c, 0x0a, 0x00, 0x00, 0x00, 0xae,
        0x6a, 0x78, 0x6c, 0x63, 0xff, 0x0a, 0x43, 0xc8, 0x09, 0x23, 0x10, 0x8a, 0x16, 0x01, 0xe0,
        0x1b, 0x4c, 0x80, 0x28, 0x00, 0x50, 0x02, 0x7d, 0xb5, 0x20, 0x00, 0x00, 0x14, 0x1a, 0xfb,
        0xe4, 0xb6, 0x55, 0x55, 0xf5, 0xff, 0x00, 0xfe, 0x1f, 0xc0, 0x12, 0xc6, 0xc6, 0x9e, 0x18,
        0x5c, 0x48, 0x38, 0x03, 0x77, 0x5e, 0x6b, 0x02, 0x91, 0x5f, 0x2a, 0x54, 0x44, 0x21, 0xe1,
        0xa1, 0x1b, 0x20, 0xe0, 0x01, 0x5d, 0x00, 0x38, 0xdf, 0x6d, 0x9e, 0xdb, 0x83, 0xb1, 0x10,
        0xc9, 0x83, 0x2e, 0xe6, 0x55, 0xc8, 0xd9, 0xa3, 0xd5, 0xec, 0xbd, 0x87, 0x64, 0x00, 0x96,
        0x94, 0x18, 0x40, 0x45, 0x14, 0x34, 0x0d, 0xb0, 0xeb, 0x4a, 0x8d, 0x8c, 0xa5, 0x44, 0x4a,
        0x8a, 0x91, 0x9f, 0x08, 0x46, 0x1c, 0xbc, 0x2a, 0x8d, 0x70, 0x4b, 0x37, 0xb7, 0x2f, 0x78,
        0xc7, 0xb1, 0x0b, 0xa9, 0xb3, 0xf2, 0x10, 0xd7, 0x8f, 0x0d, 0x3b, 0x69, 0x46, 0xfd, 0x73,
        0x53, 0xc9, 0x45, 0x50, 0x27, 0x23, 0x49, 0xa9, 0x57, 0x9c, 0x4d, 0xbf, 0x40, 0x4a, 0xfc,
        0x48, 0x41, 0x4e, 0x5a, 0x1a, 0x10, 0x18, 0x56, 0x47, 0xe1, 0xe9, 0x86, 0xfb, 0x82, 0x15,
        0x52, 0xf2, 0x41, 0x94, 0x00,
    ];
    let config = || {
        CodecConfig::default().with_jxl_decoder(
            JxlDecoderConfig::new().with_max_still_codestream_level(JxlCodestreamLevel::Level10),
        )
    };
    let job = || {
        ImageJob::new()
            .add_input_ref(0, JXL)
            .add_output(1)
            .with_intent(
                CodecIntent::new().with_format(FormatChoice::Specific(zencodec::ImageFormat::Png)),
            )
    };
    let error = job().probe().unwrap_err();
    let Some(zenjxl::JxlError::Decode(native)) = zencodec::find_cause::<zenjxl::JxlError>(&error)
    else {
        panic!("missing native Level 5 refusal: {error:?}");
    };
    assert_eq!(
        native.to_string(),
        "Security limit exceeded: bits_per_sample is 32, limit is 16"
    );
    let info = job().with_codec_config(config()).probe().unwrap();
    assert_eq!((info.width, info.height), (16, 16));
    assert!(info.has_alpha);
    let result = job().with_codec_config(config()).run().unwrap();
    let output = &result.encode_results[0];
    assert_eq!((output.width, output.height), (16, 16));
    assert_eq!(output.format, zencodec::ImageFormat::Png);

    struct TimedOut;
    impl enough::Stop for TimedOut {
        fn check(&self) -> Result<(), enough::StopReason> {
            Err(enough::StopReason::TimedOut)
        }
    }
    let error = job()
        .with_codec_config(config())
        .with_stop(TimedOut)
        .probe()
        .unwrap_err();
    assert!(matches!(
        error.error(),
        PipeError::Stopped(enough::StopReason::TimedOut)
    ));
}

// ── End-to-end with real JPEG ──

/// End-to-end tests requiring a real JPEG codec.
///
/// Run with: `cargo test --features job,nodes-jpeg,zencodecs/jpeg --lib -- job::tests::e2e_jpeg`
///
/// The `nodes-jpeg` feature enables zenjpeg for zenpipe, while `zencodecs/jpeg`
/// enables the JPEG codec inside zencodecs (used by `ImageJob::run()` for
/// probing and format selection).
#[cfg(feature = "nodes-jpeg")]
mod e2e_jpeg {
    use super::*;

    /// Generate a small 8x8 JPEG using zenjpeg directly.
    fn make_test_jpeg() -> Vec<u8> {
        use zenjpeg::encoder::{ChromaSubsampling, EncoderConfig, PixelLayout};

        let w = 8u32;
        let h = 8u32;
        let bpp = 4usize; // RGBA
        let stride = w as usize * bpp;
        let mut pixels = vec![0u8; stride * h as usize];

        // Fill with a red gradient.
        for y in 0..h as usize {
            for x in 0..w as usize {
                let i = y * stride + x * bpp;
                pixels[i] = 200; // R
                pixels[i + 1] = (x * 32) as u8; // G
                pixels[i + 2] = (y * 32) as u8; // B
                pixels[i + 3] = 255; // A
            }
        }

        let config = EncoderConfig::ycbcr(85.0, ChromaSubsampling::None)
            .progressive(false)
            .optimize_huffman(false);
        let mut enc = config
            .request()
            .encode_from_bytes(w, h, PixelLayout::Rgba8Srgb)
            .expect("encoder creation");

        enc.push(&pixels, h as usize, stride, enough::Unstoppable)
            .expect("push rows");
        enc.finish().expect("finish encode")
    }

    #[test]
    fn jpeg_probe_obeys_explicit_large_and_small_budgets() {
        let mut bytes = make_test_jpeg();
        let offset = bytes.windows(2).position(|m| m == [0xff, 0xc0]).unwrap();
        bytes[offset + 5..offset + 7].copy_from_slice(&14173_u16.to_be_bytes());
        bytes[offset + 7..offset + 9].copy_from_slice(&11339_u16.to_be_bytes());
        assert!(ImageJob::new().add_input_ref(0, &bytes).probe().is_err());
        let limits = Limits::NONE.with_max_pixels(200_000_000);
        let info = ImageJob::new()
            .with_limits(limits)
            .add_input_ref(0, &bytes)
            .probe()
            .unwrap();
        assert_eq!((info.width, info.height), (11339, 14173));
        let tight = Limits::NONE.with_max_pixels(120_000_000);
        assert!(
            ImageJob::new()
                .with_limits(tight)
                .add_input_ref(0, &bytes)
                .probe()
                .is_err()
        );
    }

    #[test]
    fn roundtrip_jpeg_no_nodes() {
        let jpeg_data = make_test_jpeg();

        // Verify it starts with JPEG SOI marker.
        assert_eq!(&jpeg_data[..2], &[0xFF, 0xD8], "not a valid JPEG");

        let result = ImageJob::new()
            .add_input(0, jpeg_data)
            .add_output(1)
            .with_cms(CmsMode::None)
            .run();

        let result = result.expect("ImageJob::run() failed");

        // Should have exactly one encode result and one decode info.
        assert_eq!(result.encode_results.len(), 1);
        assert_eq!(result.decode_infos.len(), 1);

        // Decode info should reflect the 8x8 JPEG input.
        let di = &result.decode_infos[0];
        assert_eq!(di.io_id, 0);
        assert_eq!(di.width, 8);
        assert_eq!(di.height, 8);
        assert_eq!(di.format, zencodec::ImageFormat::Jpeg);
        assert!(!di.has_alpha);
        assert!(!di.has_animation);
        assert_eq!(di.mime_type, "image/jpeg");

        // Encode result should contain valid output bytes.
        let er = &result.encode_results[0];
        assert_eq!(er.io_id, 1);
        assert!(!er.bytes.is_empty(), "output bytes should not be empty");
        assert_eq!(er.width, 8);
        assert_eq!(er.height, 8);

        // Output should be a valid JPEG (starts with SOI, ends with EOI).
        assert_eq!(
            &er.bytes[..2],
            &[0xFF, 0xD8],
            "output should start with JPEG SOI"
        );
        assert_eq!(
            &er.bytes[er.bytes.len() - 2..],
            &[0xFF, 0xD9],
            "output should end with JPEG EOI"
        );
    }

    #[test]
    fn roundtrip_jpeg_custom_io_ids() {
        let jpeg_data = make_test_jpeg();

        let result = ImageJob::new()
            .add_input(10, jpeg_data)
            .add_output(20)
            .with_decode_io(10)
            .with_encode_io(20)
            .with_cms(CmsMode::None)
            .run()
            .expect("ImageJob with custom io_ids failed");

        assert_eq!(result.decode_infos[0].io_id, 10);
        assert_eq!(result.encode_results[0].io_id, 20);
    }

    #[test]
    fn memory_limit_rejects_before_execution() {
        // The orchestrate pre-flight estimate gate must reject a job whose
        // budget can't cover even one strip — proving Limits now reach
        // past the pre-decode dimension checks.
        let jpeg_data = make_test_jpeg();
        let err = ImageJob::new()
            .add_input(0, jpeg_data)
            .add_output(1)
            .with_cms(CmsMode::None)
            .with_limits(Limits {
                max_memory_bytes: Some(1),
                ..Limits::NONE
            })
            .run()
            .expect_err("1-byte memory budget must fail");
        let msg = err.to_string();
        assert!(
            msg.contains("memory") || msg.contains("Limit"),
            "unexpected error: {msg}"
        );
    }

    #[test]
    fn to_codec_limits_maps_fields() {
        let l = Limits {
            max_pixels: Some(1_000_000),
            max_width: Some(2000),
            max_height: Some(1500),
            max_frames: Some(50),
            max_total_pixels: Some(7_000_000),
            max_output_bytes: Some(123_456),
            ..Limits::NONE
        };
        let rl = l.to_codec_limits();
        assert_eq!(rl.max_pixels, Some(1_000_000));
        assert_eq!(rl.max_width, Some(2000));
        assert_eq!(rl.max_height, Some(1500));
        assert_eq!(rl.max_frames, Some(50));
        // zenpipe#18: the cumulative animation budget must reach the codec layer.
        assert_eq!(rl.max_total_pixels, Some(7_000_000));
        assert_eq!(rl.max_output_bytes, Some(123_456));
    }

    /// An already-expired deadline reaches `DecodeRequest`/`EncodeRequest`
    /// and surfaces with its `StopReason::TimedOut` intact as `PipeError::Stopped`.
    #[test]
    fn expired_deadline_cancels_inside_codec() {
        let jpeg_data = make_test_jpeg();
        let err = ImageJob::new()
            .add_input(0, jpeg_data)
            .add_output(1)
            .with_cms(CmsMode::None)
            .with_limits(Limits::NONE.with_max_duration(core::time::Duration::ZERO))
            .run()
            .expect_err("expired deadline must fail the job");
        assert!(
            matches!(
                err.error(),
                PipeError::Stopped(enough::StopReason::TimedOut)
            ),
            "expected PipeError::Stopped(TimedOut), got: {err}"
        );
    }
}

/// The animated route hands the job's one control to its codecs, so a stop is
/// seen inside a frame (decoder creation, frame rendering, frame encoding), not
/// only between frames. Each test runs the route with a control that is stopped
/// from its `fail_at`-th poll on, with zenpipe's deadline reason, and counts
/// every poll.
#[cfg(all(test, feature = "nodes-gif"))]
mod animation_control_tests {
    use super::*;
    use alloc::sync::Arc;
    use core::sync::atomic::{AtomicUsize, Ordering};
    use zencodec::animation::FrameDuration;
    use zencodec::enough::{Stop, StopReason};
    use zencodec::how_far::{Child, Execution, PhaseSpec, PlanError, Pulse, Report};

    const W: u32 = 24;
    const H: u32 = 16;
    const FRAMES: u32 = 3;

    struct Control {
        polls: Arc<AtomicUsize>,
        fail_at: usize,
    }
    impl Stop for Control {
        fn check(&self) -> Result<(), StopReason> {
            if self.polls.fetch_add(1, Ordering::Relaxed) >= self.fail_at {
                Err(StopReason::Cancelled)
            } else {
                Ok(())
            }
        }
    }
    impl Report for Control {
        fn advance(&self, _completed: u64) {}
    }
    impl Pulse for Control {
        fn split(
            &self,
            _execution: Execution,
            _parts: &[PhaseSpec<'_>],
        ) -> Result<Vec<Child<'_>>, PlanError> {
            Err(PlanError::Unsupported)
        }
    }

    fn control(fail_at: usize) -> (zencodec::SharedPulse, Arc<AtomicUsize>) {
        let polls = Arc::new(AtomicUsize::new(0));
        let pulse = zencodec::SharedPulse::new(Control {
            polls: polls.clone(),
            fail_at,
        });
        (pulse, polls)
    }

    fn animated_gif() -> Vec<u8> {
        let stride = W as usize * 4;
        let mut encoder = zencodecs::EncodeRequest::new(zencodec::ImageFormat::Gif)
            .animation_frame_encoder(W, H)
            .unwrap();
        for frame in 0..FRAMES {
            let bytes: Vec<u8> = (0..W * H)
                .flat_map(|n| [(n * 7 + frame * 40) as u8, (frame * 60) as u8, 200, 255])
                .collect();
            let pixels =
                zenpixels::PixelView::new(&bytes, W, H, stride, &zenpixels::formats::RGBA8_SRGB)
                    .unwrap();
            encoder
                .push_frame(pixels, FrameDuration::from_millis(100), None)
                .unwrap();
        }
        encoder.finish(None).unwrap().into_vec()
    }

    fn run(
        gif: &[u8],
        limits: Option<&zencodecs::Limits>,
        control: &zencodec::SharedPulse,
    ) -> crate::PipeResult<Option<(Vec<u8>, u32, u32)>> {
        transcode_animated_nodes(
            gif,
            &zencodecs::AllowedFormats::all(),
            limits,
            None,
            &[],
            &[],
            zencodec::ImageFormat::Gif,
            80.0,
            false,
            None,
            control,
            None,
        )
    }

    fn frames_in(gif: &[u8]) -> u32 {
        let mut decoder = zencodecs::DecodeRequest::new(gif)
            .animation_frame_decoder()
            .unwrap();
        let mut frames = 0;
        while decoder.render_next_frame_owned(None).unwrap().is_some() {
            frames += 1;
        }
        frames
    }

    #[test]
    fn image_job_admits_the_combined_animation_peak() {
        assert_animation_admission(zencodec::ImageFormat::Gif);
    }

    #[cfg(feature = "nodes-png")]
    #[test]
    fn image_job_admits_apng_frame_retention_and_optimization() {
        assert_animation_admission(zencodec::ImageFormat::Png);
    }

    fn assert_animation_admission(target: zencodec::ImageFormat) {
        let gif = animated_gif();
        let format = crate::format::RGBA8_SRGB;
        let decode = zencodecs::DecodeRequest::new(&gif).estimate().unwrap();
        let encode = zencodecs::EncodeRequest::new(target)
            .estimate(W, H, format.clone())
            .unwrap();
        let separate = codec_peak_floor(&decode, W, H, &format)
            .saturating_add((gif.len() as u64).saturating_mul(2))
            .max(codec_peak_floor(&encode, W, H, &format));
        let job = || {
            ImageJob::new()
                .add_input_ref(0, &gif)
                .add_output(1)
                .with_intent(
                    zencodecs::CodecIntent::new()
                        .with_format(zencodecs::FormatChoice::Specific(target)),
                )
        };
        let rejected = job()
            .with_limits(Limits::NONE.with_max_memory_bytes(separate))
            .run()
            .expect_err("the stages fit separately, but their combined memory exceeds the limit");
        let PipeError::LimitExceeded(message) = rejected.error() else {
            panic!("expected a memory limit refusal, got {rejected}");
        };
        let combined: u64 = message
            .strip_prefix("estimated peak memory ")
            .and_then(|msg| msg.split_once(" bytes"))
            .expect("combined graph and codec peak")
            .0
            .parse()
            .unwrap();
        let admitted = job()
            .with_limits(Limits::NONE.with_max_memory_bytes(combined))
            .run()
            .unwrap();
        let unbounded = job().run().unwrap();
        let output = &admitted.encode_results[0];
        assert_eq!(output.format, target);
        let bytes = &output.bytes;
        assert_eq!(bytes, &unbounded.encode_results[0].bytes);
        assert_eq!(frames_in(bytes), FRAMES);
    }

    /// A control that is already stopped refuses before any frame renders. The
    /// pixel budget is smaller than one frame: a route that renders a frame
    /// before its codec consults the control fails on that budget instead.
    #[test]
    fn a_stopped_control_refuses_before_the_first_frame_renders() {
        let gif = animated_gif();
        let budget = zencodecs::Limits::none().with_max_total_pixels(u64::from(W * H) - 1);
        let (stopped, polls) = control(0);
        match run(&gif, Some(&budget), &stopped) {
            Err(e) => assert!(
                matches!(e.error(), PipeError::Stopped(StopReason::Cancelled)),
                "expected the control's refusal, got {e}"
            ),
            Ok(_) => panic!("a stopped control must refuse the route"),
        }
        assert_eq!(
            polls.load(Ordering::Relaxed),
            1,
            "the first poll refuses and nothing polls after it"
        );
    }

    /// Every poll the route makes refuses there, with the control's reason, no
    /// output, and no later poll.
    #[test]
    fn every_poll_of_the_animated_route_refuses_without_output() {
        let gif = animated_gif();
        let (unstopped, polls) = control(usize::MAX);
        let (bytes, w, h) = run(&gif, None, &unstopped)
            .expect("unstopped route")
            .expect("GIF has an animation encoder");
        assert_eq!((w, h), (W, H));
        assert_eq!(
            frames_in(&bytes),
            FRAMES,
            "an unstopped route keeps every frame"
        );
        let total = polls.load(Ordering::Relaxed);
        assert!(total > 0, "the route never polled its control");
        let mut failures = Vec::new();
        for fail_at in 0..total {
            let (stopped, polls) = control(fail_at);
            match run(&gif, None, &stopped) {
                Ok(_) => failures.push(alloc::format!(
                    "poll {fail_at}/{total}: completed after the control stopped"
                )),
                Err(e) if !matches!(e.error(), PipeError::Stopped(StopReason::Cancelled)) => {
                    failures.push(alloc::format!("poll {fail_at}/{total}: refused as {e}"))
                }
                Err(_) => {}
            }
            let seen = polls.load(Ordering::Relaxed);
            if seen != fail_at + 1 {
                failures.push(alloc::format!(
                    "poll {fail_at}/{total}: {seen} polls, expected {} (work continued after the refusal)",
                    fail_at + 1
                ));
            }
        }
        assert!(
            failures.is_empty(),
            "{} wrong stop points:\n{}",
            failures.len(),
            failures.join("\n")
        );
    }

    #[cfg(feature = "nodes-png")]
    #[test]
    fn image_job_pulse_stop_policy_lossless_and_selection_trace() {
        // Minimal 4x4 PNG input.
        let px = [128u8; 4 * 4 * 3];
        let view =
            zenpixels::PixelView::new(&px, 4, 4, 12, &zenpixels::formats::RGB8_SRGB).unwrap();
        let png_bytes = zencodecs::EncodeRequest::new(zencodec::ImageFormat::Png)
            .encode(view)
            .unwrap()
            .into_vec();

        // 1. with_lossless(false) sets BoolKeep::False rather than None.
        let job_false = ImageJob::new().with_lossless(false);
        assert_eq!(job_false.intent.lossless, Some(zencodecs::BoolKeep::False));

        // 2. with_stop preserves exact StopReason (TimedOut).
        struct TimedOutStop;
        impl enough::Stop for TimedOutStop {
            fn check(&self) -> Result<(), StopReason> {
                Err(StopReason::TimedOut)
            }
        }
        let err = ImageJob::new()
            .add_input(0, png_bytes.clone())
            .add_output(1)
            .with_stop(TimedOutStop)
            .run()
            .unwrap_err();
        assert!(
            matches!(err.error(), PipeError::Stopped(StopReason::TimedOut)),
            "expected PipeError::Stopped(TimedOut), got {err:?}"
        );

        // 3. with_policy, EncodeResult.format, and JobResult.selection are populated.
        let result = ImageJob::new()
            .add_input(0, png_bytes)
            .add_output(1)
            .with_policy(zencodecs::CodecPolicy::default())
            .with_intent(zencodecs::CodecIntent::new().with_format(
                zencodecs::FormatChoice::Specific(zencodec::ImageFormat::Png),
            ))
            .run()
            .expect("ImageJob with policy should succeed");
        assert_eq!(result.encode_results[0].format, zencodec::ImageFormat::Png);
        assert!(
            result.selection.is_some(),
            "JobResult.selection must preserve FormatDecision.trace"
        );
    }
}
