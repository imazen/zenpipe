use super::*;

/// Render one planar video [`Frame`] to a packed [`PixelBuf`] using `zencodec_render::media::VideoRenderPlan`
/// and the run's frozen [`ColorServices`](zenpixels_convert::ColorServices).
pub fn render_frame_to_pixel_buf(
    frame: &Frame,
    output_format: PixelFormat,
    eff: &EffectiveRun,
) -> EngineResult<PixelBuf> {
    let crop = frame.interpretation().geometry.crop;
    let (w, h) = (crop.width, crop.height);
    let bpp = output_format.layout().bytes_per_pixel();
    let stride = (w as usize).checked_mul(bpp).ok_or_else(|| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::ResourceLimit,
            "render stride overflow"
        ))
    })?;
    let total = stride.checked_mul(h as usize).ok_or_else(|| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::ResourceLimit,
            "render size overflow"
        ))
    })?;
    if let Some(max_mem) = eff.resources.limits().max_memory_bytes
        && (total as u64) > max_mem
    {
        return Err(at!(EngineError::simple(
            Stage::Execute,
            Failure::ResourceLimit,
            "rendered poster buffer exceeds max_memory_bytes",
        )));
    }
    let mut raw = Vec::new();
    raw.try_reserve_exact(total).map_err(|_| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::ResourceLimit,
            "render buffer allocation failed",
        ))
    })?;
    raw.resize(total, 0u8);
    let mut plan = VideoRenderPlan::new(output_format.clone())
        .with_reconstruction(
            PlanarReconstructionOptions::bilinear()
                .with_unknown_siting_fallback(ChromaSiting::Center),
        )
        .with_color_services(eff.color_services.clone())
        .with_storage(eff.resources.storage().clone());
    {
        let mut view_mut =
            PixelViewMut::new(&mut raw, w, h, stride, &output_format).map_err(|e| {
                at!(EngineError::simple(
                    Stage::Execute,
                    Failure::BackendFailure,
                    "output PixelViewMut failed"
                )
                .with_cause(e))
            })?;
        plan.render(frame, &mut view_mut).map_err(|e| {
            at!(EngineError::simple(
                Stage::Execute,
                Failure::BackendFailure,
                "VideoRenderPlan render failed"
            )
            .with_boxed_cause(e))
        })?;
    }
    PixelBuf::from_bytes(raw, w, h, output_format).map_err(|e| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::BackendFailure,
            "PixelBuf creation failed"
        )
        .with_cause(e))
    })
}

pub(super) fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

/// Compute exact rational common clock (`1 / lcm_den`) for `durations` under `TimingPolicy::Exact`.
pub(super) fn exact_common_time_base(durations: &[FrameDuration]) -> EngineResult<TimeBase> {
    let mut lcm_den: u128 = 1;
    for d in durations {
        let num = u128::from(d.numerator());
        let den = u128::from(d.denominator());
        let g = gcd_u128(num, den);
        let red_den = den / g;
        let lg = gcd_u128(lcm_den, red_den);
        lcm_den = (lcm_den / lg).checked_mul(red_den).ok_or_else(|| {
            at!(EngineError::simple(
                Stage::Admit,
                Failure::UnsupportedEffect,
                "exact rational timeline denominator overflowed u128",
            ))
        })?;
        if lcm_den > u128::from(u32::MAX) {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::UnsupportedEffect,
                "exact rational timeline common denominator exceeds TimeBase u32 range",
            )));
        }
    }
    let den_u32 = (lcm_den as u32).max(1);
    TimeBase::new(1, den_u32).map_err(|_| {
        at!(EngineError::simple(
            Stage::Admit,
            Failure::UnsupportedEffect,
            "failed to construct exact rational TimeBase",
        ))
    })
}

/// Encode a sequence of packed RGB/RGBA frames with exact [`FrameDuration`]s into a video
/// container (`MP4`, `WebM`, or `IVF`) using `VideoCapturePlan` -> `VideoEncodeRole` -> `MuxRole`.
///
/// Enforces [`normalize_loop_for_target`], exact rational timing (or bounded endpoint
/// quantization via [`quantize_endpoints`]), video fidelity forwarding, and complete container
/// readback under [`PublicationMode::Verified`].
pub fn encode_frames_to_video(
    engine: &Engine,
    frames: &[(PixelView<'_>, FrameDuration)],
    source_loops: LoopCount,
    intent: &OutputIntent,
    run: &Run<'_>,
) -> EngineResult<Completion<Encoded>> {
    intent.validate()?;
    let TargetFormat::Video {
        container: target_container,
        codec: target_codec,
    } = &intent.target
    else {
        return Err(at!(EngineError::simple(
            Stage::Admit,
            Failure::InvalidRequest,
            "encode_frames_to_video requires TargetFormat::Video",
        )));
    };
    validate_container_codec_tuple(target_container, target_codec)?;
    let mut aim_report = RouteReport::default();
    let requested_fidelity = video_fidelity_from_coding(&intent.coding, &mut aim_report)?;
    if frames.is_empty() {
        return Err(at!(EngineError::simple(
            Stage::Admit,
            Failure::InvalidRequest,
            "encode_frames_to_video requires at least one frame",
        )));
    }
    let (timing_policy, loop_policy) = match intent.sequence {
        SequencePolicy::Preserve { timing, loops } => (timing, loops),
        SequencePolicy::FirstPresentation => {
            (TimingPolicy::Exact, LoopPolicy::Set(LoopCount::once()))
        }
    };
    let _ = normalize_loop_for_target(source_loops, loop_policy, target_container)?;

    let mut eff = engine.resolve_run(run)?;
    eff.check_stop(Stage::Prepare)?;
    let mut report = RouteReport {
        route: Some(RouteKind::Media),
        output_container: Some(target_container.clone()),
        output_video_codec: Some(target_codec.clone()),
        aim_metric: aim_report.aim_metric,
        aim_target: aim_report.aim_target,
        aim_revision: aim_report.aim_revision,
        aim_estimated_quality: aim_report.aim_estimated_quality,
        ..Default::default()
    };

    let frame_slice = match intent.sequence {
        SequencePolicy::FirstPresentation => &frames[..1],
        SequencePolicy::Preserve { .. } => frames,
    };
    if let Some(max_f) = eff.resources.limits().max_frames
        && frame_slice.len() > max_f as usize
    {
        return Err(at!(EngineError::simple(
            Stage::Admit,
            Failure::ResourceLimit,
            "frame count exceeds max_frames",
        )));
    }

    // Resolve exact clock and tick durations BEFORE any encoding or muxing!
    let durs: Vec<FrameDuration> = frame_slice.iter().map(|(_, d)| *d).collect();
    let clock = match timing_policy {
        TimingPolicy::Exact => exact_common_time_base(&durs)?,
        TimingPolicy::QuantizeEndpoints { .. } => {
            TimeBase::new(1, 1000).expect("valid 1/1000 clock")
        }
    };
    let quantized = quantize_endpoints(&durs, clock, timing_policy)?;

    let (w, h) = (frame_slice[0].0.width(), frame_slice[0].0.height());

    // Standard 8-bit 4:2:0 BT.709 limited-range planar capture target (supported by AV1, VP8, and VP9).
    let y_fmt = PlaneFormat::new(zenpixels::PlaneRole::Y, SampleType::U8);
    let cb_fmt = PlaneFormat::new(zenpixels::PlaneRole::Cb, SampleType::U8).with_subsampling_420();
    let cr_fmt = PlaneFormat::new(zenpixels::PlaneRole::Cr, SampleType::U8).with_subsampling_420();
    let signal = Cicp::new(1, 1, 1, false);
    let formats = [y_fmt, cb_fmt, cr_fmt];
    let mut capture = VideoCapturePlan::new(
        formats,
        ChromaSiting::TopLeft,
        signal,
        eff.resources.storage().clone(),
    )
    .with_color_services(eff.color_services.clone());

    let planar_layout =
        PlanarLayout::new(&formats, ChromaSubsampling::Yuv420, ChromaSiting::TopLeft).map_err(
            |e| {
                at!(EngineError::simple(
                    Stage::Prepare,
                    Failure::InvalidRequest,
                    "PlanarLayout construction failed",
                )
                .with_cause(e))
            },
        )?;
    let interp = Arc::new(
        FrameInterpretation::new(FrameGeometry::full(w, h), planar_layout)
            .with_color(ColorClaim::new(Some(signal), Some(signal), Some(signal))),
    );
    let mut enc_need = VideoEncodeNeeds::new(target_codec.clone(), Arc::clone(&interp), clock, 16);
    if let Some(fid) = requested_fidelity {
        enc_need = enc_need.with_fidelity(fid);
    }
    let (_enc_id, enc_factory, enc_plan) =
        select_video_encoder(engine, &enc_need, &mut eff, &mut report)?;
    let mut enc = enc_factory.open(&enc_plan, &eff.resources).map_err(|e| {
        at!(EngineError::simple(
            Stage::Prepare,
            Failure::BackendFailure,
            "video encoder open failed"
        )
        .with_cause(e))
    })?;

    let mut video_track = VideoTrackInfo::new(w, h);
    video_track.color = Some(signal);
    let cap_cfg = CodecConfig::new(target_codec.clone(), clock).with_video(video_track);
    let pulse: Option<&dyn zencodec::Pulse> = Some(eff.resources.pulse());

    let mut mux_packets: Vec<Packet> = Vec::new();
    let mut pts_ticks: i64 = 0;

    for ((view, _), &dur_ticks) in frame_slice.iter().zip(quantized.durations.iter()) {
        eff.check_stop(Stage::Execute)?;
        if (view.width(), view.height()) != (w, h) {
            return Err(at!(EngineError::simple(
                Stage::Execute,
                Failure::InvalidRequest,
                "all video frames must share identical canvas dimensions",
            )));
        }
        let timing =
            FrameTiming::at(Timestamp::new(pts_ticks, clock)).with_duration_ticks(dur_ticks);
        let dur_i64 = i64::try_from(dur_ticks).map_err(|_| {
            at!(EngineError::simple(
                Stage::Execute,
                Failure::ResourceLimit,
                "frame tick duration overflowed i64",
            ))
        })?;
        pts_ticks = pts_ticks.checked_add(dur_i64).ok_or_else(|| {
            at!(EngineError::simple(
                Stage::Execute,
                Failure::ResourceLimit,
                "cumulative presentation timestamp overflowed i64",
            ))
        })?;

        let frame = capture.capture(view, &cap_cfg, timing).map_err(|e| {
            at!(EngineError::simple(
                Stage::Execute,
                Failure::BackendFailure,
                "VideoCapturePlan capture failed"
            )
            .with_boxed_cause(e))
        })?;
        loop {
            match enc.send(&frame, pulse) {
                Ok(SendStatus::Accepted) => break,
                Ok(SendStatus::ReceivePending) => {
                    drain_enc_packets(&mut enc, &mut mux_packets, pulse)?;
                }
                Ok(_) => break,
                Err(e) => {
                    return Err(at!(EngineError::simple(
                        Stage::Execute,
                        Failure::BackendFailure,
                        "video encoder send failed",
                    )
                    .with_cause(e)));
                }
            }
        }
        drain_enc_packets(&mut enc, &mut mux_packets, pulse)?;
    }

    enc.end_input(pulse).map_err(|e| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::BackendFailure,
            "video encoder end_input failed"
        )
        .with_cause(e))
    })?;
    loop {
        match enc.receive(pulse) {
            Ok(Receive::Ready(pkt)) => mux_packets.push(pkt),
            Ok(Receive::Progress { .. }) => {}
            Ok(Receive::EndOfStream | Receive::NeedInput) => break,
            Ok(_) => {}
            Err(e) => {
                return Err(at!(EngineError::simple(
                    Stage::Execute,
                    Failure::BackendFailure,
                    "video encoder drain failed",
                )
                .with_cause(e)));
            }
        }
    }

    let out_cfg = enc.output_config().cloned().unwrap_or_else(|| {
        CodecConfig::new(target_codec.clone(), clock).with_video(VideoTrackInfo::new(w, h))
    });
    let mut tb = TrackInfo::video(
        0,
        out_cfg.codec.clone(),
        out_cfg.time_base,
        out_cfg.video.unwrap_or_else(|| VideoTrackInfo::new(w, h)),
    );
    if let Some(p) = &out_cfg.private {
        tb = tb.with_codec_private(Arc::clone(p));
    }
    let track = tb.build().map_err(|e| {
        at!(EngineError::simple(
            Stage::Prepare,
            Failure::InvalidData,
            "TrackInfo build failed"
        )
        .with_cause(e))
    })?;
    let tracks: Arc<[TrackInfo]> = Arc::from(vec![track]);
    let media_timing = match timing_policy {
        TimingPolicy::Exact => MediaTimingPolicy::Exact,
        TimingPolicy::QuantizeEndpoints { .. } => MediaTimingPolicy::BestEffort,
    };
    let (_mux_id, mux_factory, mux_plan) = select_muxer(
        engine,
        target_container,
        Arc::clone(&tracks),
        intent.publication,
        media_timing,
        &mut eff,
        &mut report,
    )?;
    let pulse: Option<&dyn zencodec::Pulse> = Some(eff.resources.pulse());
    let mut mux = mux_factory.open(&mux_plan, &eff.resources).map_err(|e| {
        at!(
            EngineError::simple(Stage::Prepare, Failure::BackendFailure, "muxer open failed")
                .with_cause(e)
        )
    })?;
    let hint = match intent.publication {
        PublicationMode::Incremental => MuxHint::forward_only(),
        PublicationMode::Verified => MuxHint::default(),
    };
    match media_timing {
        MediaTimingPolicy::Exact => mux.begin_exact_timing(&tracks, hint),
        _ => mux.begin(&tracks, hint),
    }
    .map_err(|e| {
        at!(EngineError::simple(
            Stage::Prepare,
            Failure::BackendFailure,
            "muxer begin failed"
        )
        .with_cause(e))
    })?;

    let max_out = {
        let out_lim = eff
            .resources
            .limits()
            .max_output_bytes
            .and_then(|v| usize::try_from(v).ok());
        let mem_lim = eff
            .resources
            .limits()
            .max_memory_bytes
            .and_then(|v| usize::try_from(v).ok());
        match (out_lim, mem_lim) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => 64 * 1024 * 1024,
        }
    };
    let mut pub_buf =
        PublicationBuffer::new(intent.publication, max_out, eff.resources.storage().clone())?;

    let drain_pending = |m: &mut dyn DynMuxer, pb: &mut PublicationBuffer| -> EngineResult<()> {
        if !m.pending_output().is_empty() {
            let mut tmp = Vec::new();
            m.take_output(&mut tmp);
            pb.append(&tmp)?;
        }
        Ok(())
    };
    drain_pending(mux.as_mut(), &mut pub_buf)?;

    for pkt in mux_packets {
        eff.check_stop(Stage::Execute)?;
        let mut slot = Some(pkt);
        if let Some(bounded) = mux.as_bounded_mut() {
            loop {
                match bounded.try_write_packet(&mut slot, pulse) {
                    Ok(PacketWrite::Accepted) => break,
                    Ok(PacketWrite::DrainOutput) => {
                        let mut tmp = Vec::new();
                        bounded.take_output(&mut tmp);
                        pub_buf.append(&tmp)?;
                    }
                    Ok(_) => break,
                    Err(e) => {
                        return Err(at!(EngineError::simple(
                            Stage::Execute,
                            Failure::BackendFailure,
                            "bounded mux write failed",
                        )
                        .with_cause(e)));
                    }
                }
            }
        } else if let Some(p) = slot.take() {
            mux.write_packet(p, pulse).map_err(|e| {
                at!(EngineError::simple(
                    Stage::Execute,
                    Failure::BackendFailure,
                    "mux write failed"
                )
                .with_cause(e))
            })?;
        }
        drain_pending(mux.as_mut(), &mut pub_buf)?;
    }

    let finished = mux.finish(pulse).map_err(|e| {
        at!(
            EngineError::simple(Stage::Publish, Failure::BackendFailure, "mux finish failed")
                .with_cause(e)
        )
    })?;
    if !finished.tail.is_empty() {
        pub_buf.append(&finished.tail)?;
    }
    for patch in finished.patches {
        pub_buf.apply_patch(patch.offset, &patch.bytes)?;
    }

    let published = pub_buf.finish(target_container, engine, &mut eff, &mut report)?;
    Ok(Completion {
        output: Encoded::container(published.bytes, published.container),
        decisions: Box::new(zencodec::operation::OperationReport::default()),
        report,
        trace: eff.trace,
    })
}

/// Stream transformed packed RGB/RGBA frames one at a time into a video container
/// (`MP4`, `WebM`, or `IVF`) via `VideoCapturePlan -> LocalVideoEncoder -> DynMuxer`.
///
/// Unlike [`encode_frames_to_video`], callers yield one `(PixelBuf, FrameDuration)`
/// at a time from `frame_stream` and each frame is captured, encoded, and dropped
/// before pulling the next — keeping live frame memory O(1) rather than O(N frames).
///
/// `source_time_base` provides the exact clock when `TimingPolicy::Exact` is requested.
/// Returns `(Completion<Encoded>, width, height, frame_count)`.
pub fn encode_frame_stream_to_video<I>(
    engine: &Engine,
    mut frame_stream: I,
    source_time_base: TimeBase,
    source_loops: LoopCount,
    intent: &OutputIntent,
    run: &Run<'_>,
) -> EngineResult<(Completion<Encoded>, u32, u32, u64)>
where
    I: Iterator<Item = EngineResult<(PixelBuf, FrameDuration)>>,
{
    intent.validate()?;
    let TargetFormat::Video {
        container: target_container,
        codec: target_codec,
    } = &intent.target
    else {
        return Err(at!(EngineError::simple(
            Stage::Admit,
            Failure::InvalidRequest,
            "encode_frame_stream_to_video requires TargetFormat::Video",
        )));
    };
    validate_container_codec_tuple(target_container, target_codec)?;
    let mut aim_report = RouteReport::default();
    let requested_fidelity = video_fidelity_from_coding(&intent.coding, &mut aim_report)?;
    let (timing_policy, loop_policy) = match intent.sequence {
        SequencePolicy::Preserve { timing, loops } => (timing, loops),
        SequencePolicy::FirstPresentation => {
            (TimingPolicy::Exact, LoopPolicy::Set(LoopCount::once()))
        }
    };
    let _ = normalize_loop_for_target(source_loops, loop_policy, target_container)?;

    let mut eff = engine.resolve_run(run)?;
    eff.check_stop(Stage::Prepare)?;
    let mut report = RouteReport {
        route: Some(RouteKind::Media),
        output_container: Some(target_container.clone()),
        output_video_codec: Some(target_codec.clone()),
        aim_metric: aim_report.aim_metric,
        aim_target: aim_report.aim_target,
        aim_revision: aim_report.aim_revision,
        aim_estimated_quality: aim_report.aim_estimated_quality,
        ..Default::default()
    };

    let first_only = matches!(intent.sequence, SequencePolicy::FirstPresentation);
    let max_frames = eff.resources.limits().max_frames;

    let clock = match timing_policy {
        TimingPolicy::Exact => source_time_base,
        TimingPolicy::QuantizeEndpoints { .. } => {
            TimeBase::new(1, 1000).expect("valid 1/1000 clock")
        }
    };

    // Pull first frame to learn output dimensions (w, h) before opening the encoder.
    let Some(first_res) = frame_stream.next() else {
        return Err(at!(EngineError::simple(
            Stage::Admit,
            Failure::InvalidRequest,
            "encode_frame_stream_to_video received zero frames",
        )));
    };
    let (first_buf, first_dur) = first_res?;
    let (w, h) = (first_buf.width(), first_buf.height());

    let y_fmt = PlaneFormat::new(zenpixels::PlaneRole::Y, SampleType::U8);
    let cb_fmt = PlaneFormat::new(zenpixels::PlaneRole::Cb, SampleType::U8).with_subsampling_420();
    let cr_fmt = PlaneFormat::new(zenpixels::PlaneRole::Cr, SampleType::U8).with_subsampling_420();
    let signal = Cicp::new(1, 1, 1, false);
    let formats = [y_fmt, cb_fmt, cr_fmt];
    let mut capture = VideoCapturePlan::new(
        formats,
        ChromaSiting::TopLeft,
        signal,
        eff.resources.storage().clone(),
    )
    .with_color_services(eff.color_services.clone());

    let planar_layout =
        PlanarLayout::new(&formats, ChromaSubsampling::Yuv420, ChromaSiting::TopLeft).map_err(
            |e| {
                at!(EngineError::simple(
                    Stage::Prepare,
                    Failure::InvalidRequest,
                    "PlanarLayout construction failed",
                )
                .with_cause(e))
            },
        )?;
    let interp = Arc::new(
        FrameInterpretation::new(FrameGeometry::full(w, h), planar_layout)
            .with_color(ColorClaim::new(Some(signal), Some(signal), Some(signal))),
    );
    let mut enc_need = VideoEncodeNeeds::new(target_codec.clone(), Arc::clone(&interp), clock, 16);
    if let Some(fid) = requested_fidelity {
        enc_need = enc_need.with_fidelity(fid);
    }
    let (_enc_id, enc_factory, enc_plan) =
        select_video_encoder(engine, &enc_need, &mut eff, &mut report)?;
    let mut enc = enc_factory.open(&enc_plan, &eff.resources).map_err(|e| {
        at!(EngineError::simple(
            Stage::Prepare,
            Failure::BackendFailure,
            "video encoder open failed"
        )
        .with_cause(e))
    })?;

    let mut video_track = VideoTrackInfo::new(w, h);
    video_track.color = Some(signal);
    let cap_cfg = CodecConfig::new(target_codec.clone(), clock).with_video(video_track);
    let pulse: Option<&dyn zencodec::Pulse> = Some(eff.resources.pulse());

    let mut mux_packets: Vec<Packet> = Vec::new();
    let mut pts_ticks: i64 = 0;
    let mut frame_count: u64 = 0;
    let mut all_durs: Vec<FrameDuration> = Vec::new();

    let mut encode_one = |buf: PixelBuf, dur: FrameDuration| -> EngineResult<()> {
        eff.check_stop(Stage::Execute)?;
        if let Some(max_f) = max_frames
            && frame_count >= u64::from(max_f)
        {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::ResourceLimit,
                "frame count exceeds max_frames",
            )));
        }
        if (buf.width(), buf.height()) != (w, h) {
            return Err(at!(EngineError::simple(
                Stage::Execute,
                Failure::InvalidRequest,
                "all video frames must share identical canvas dimensions",
            )));
        }
        all_durs.push(dur);
        let q = quantize_endpoints(&all_durs, clock, timing_policy)?;
        let dur_ticks = *q.durations.last().unwrap_or(&1);

        let timing =
            FrameTiming::at(Timestamp::new(pts_ticks, clock)).with_duration_ticks(dur_ticks);
        let dur_i64 = i64::try_from(dur_ticks).map_err(|_| {
            at!(EngineError::simple(
                Stage::Execute,
                Failure::ResourceLimit,
                "frame tick duration overflowed i64",
            ))
        })?;
        pts_ticks = pts_ticks.checked_add(dur_i64).ok_or_else(|| {
            at!(EngineError::simple(
                Stage::Execute,
                Failure::ResourceLimit,
                "cumulative presentation timestamp overflowed i64",
            ))
        })?;

        let frame = capture
            .capture(&buf.as_view(), &cap_cfg, timing)
            .map_err(|e| {
                at!(EngineError::simple(
                    Stage::Execute,
                    Failure::BackendFailure,
                    "VideoCapturePlan capture failed"
                )
                .with_boxed_cause(e))
            })?;
        drop(buf);
        loop {
            match enc.send(&frame, pulse) {
                Ok(SendStatus::Accepted) => break,
                Ok(SendStatus::ReceivePending) => {
                    drain_enc_packets(&mut enc, &mut mux_packets, pulse)?;
                }
                Ok(_) => break,
                Err(e) => {
                    return Err(at!(EngineError::simple(
                        Stage::Execute,
                        Failure::BackendFailure,
                        "video encoder send failed",
                    )
                    .with_cause(e)));
                }
            }
        }
        drain_enc_packets(&mut enc, &mut mux_packets, pulse)?;
        frame_count += 1;
        Ok(())
    };

    encode_one(first_buf, first_dur)?;
    if !first_only {
        for next in frame_stream {
            let (buf, dur) = next?;
            encode_one(buf, dur)?;
        }
    }

    enc.end_input(pulse).map_err(|e| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::BackendFailure,
            "video encoder end_input failed"
        )
        .with_cause(e))
    })?;
    loop {
        match enc.receive(pulse) {
            Ok(Receive::Ready(pkt)) => mux_packets.push(pkt),
            Ok(Receive::Progress { .. }) => {}
            Ok(Receive::EndOfStream | Receive::NeedInput) => break,
            Ok(_) => {}
            Err(e) => {
                return Err(at!(EngineError::simple(
                    Stage::Execute,
                    Failure::BackendFailure,
                    "video encoder drain failed",
                )
                .with_cause(e)));
            }
        }
    }

    let out_cfg = enc.output_config().cloned().unwrap_or_else(|| {
        CodecConfig::new(target_codec.clone(), clock).with_video(VideoTrackInfo::new(w, h))
    });
    let mut tb = TrackInfo::video(
        0,
        out_cfg.codec.clone(),
        out_cfg.time_base,
        out_cfg.video.unwrap_or_else(|| VideoTrackInfo::new(w, h)),
    );
    if let Some(p) = &out_cfg.private {
        tb = tb.with_codec_private(Arc::clone(p));
    }
    let track = tb.build().map_err(|e| {
        at!(EngineError::simple(
            Stage::Prepare,
            Failure::InvalidData,
            "TrackInfo build failed"
        )
        .with_cause(e))
    })?;
    let tracks: Arc<[TrackInfo]> = Arc::from(vec![track]);
    let media_timing = match timing_policy {
        TimingPolicy::Exact => MediaTimingPolicy::Exact,
        TimingPolicy::QuantizeEndpoints { .. } => MediaTimingPolicy::BestEffort,
    };
    let (_mux_id, mux_factory, mux_plan) = select_muxer(
        engine,
        target_container,
        Arc::clone(&tracks),
        intent.publication,
        media_timing,
        &mut eff,
        &mut report,
    )?;
    let pulse: Option<&dyn zencodec::Pulse> = Some(eff.resources.pulse());
    let mut mux = mux_factory.open(&mux_plan, &eff.resources).map_err(|e| {
        at!(
            EngineError::simple(Stage::Prepare, Failure::BackendFailure, "muxer open failed")
                .with_cause(e)
        )
    })?;
    let hint = match intent.publication {
        PublicationMode::Incremental => MuxHint::forward_only(),
        PublicationMode::Verified => MuxHint::default(),
    };
    match media_timing {
        MediaTimingPolicy::Exact => mux.begin_exact_timing(&tracks, hint),
        _ => mux.begin(&tracks, hint),
    }
    .map_err(|e| {
        at!(EngineError::simple(
            Stage::Prepare,
            Failure::BackendFailure,
            "muxer begin failed"
        )
        .with_cause(e))
    })?;

    let max_out = {
        let out_lim = eff
            .resources
            .limits()
            .max_output_bytes
            .and_then(|v| usize::try_from(v).ok());
        let mem_lim = eff
            .resources
            .limits()
            .max_memory_bytes
            .and_then(|v| usize::try_from(v).ok());
        match (out_lim, mem_lim) {
            (Some(a), Some(b)) => a.min(b),
            (Some(a), None) | (None, Some(a)) => a,
            (None, None) => 64 * 1024 * 1024,
        }
    };
    let mut pub_buf =
        PublicationBuffer::new(intent.publication, max_out, eff.resources.storage().clone())?;
    let drain_pending = |m: &mut dyn DynMuxer, pb: &mut PublicationBuffer| -> EngineResult<()> {
        if !m.pending_output().is_empty() {
            let mut tmp = Vec::new();
            m.take_output(&mut tmp);
            pb.append(&tmp)?;
        }
        Ok(())
    };
    drain_pending(mux.as_mut(), &mut pub_buf)?;

    for pkt in mux_packets {
        eff.check_stop(Stage::Execute)?;
        let mut slot = Some(pkt);
        if let Some(bounded) = mux.as_bounded_mut() {
            loop {
                match bounded.try_write_packet(&mut slot, pulse) {
                    Ok(PacketWrite::Accepted) => break,
                    Ok(PacketWrite::DrainOutput) => {
                        let mut tmp = Vec::new();
                        bounded.take_output(&mut tmp);
                        pub_buf.append(&tmp)?;
                    }
                    Ok(_) => break,
                    Err(e) => {
                        return Err(at!(EngineError::simple(
                            Stage::Execute,
                            Failure::BackendFailure,
                            "bounded mux write failed",
                        )
                        .with_cause(e)));
                    }
                }
            }
        } else if let Some(p) = slot.take() {
            mux.write_packet(p, pulse).map_err(|e| {
                at!(EngineError::simple(
                    Stage::Execute,
                    Failure::BackendFailure,
                    "mux write failed"
                )
                .with_cause(e))
            })?;
        }
        drain_pending(mux.as_mut(), &mut pub_buf)?;
    }

    let finished = mux.finish(pulse).map_err(|e| {
        at!(
            EngineError::simple(Stage::Publish, Failure::BackendFailure, "mux finish failed")
                .with_cause(e)
        )
    })?;
    if !finished.tail.is_empty() {
        pub_buf.append(&finished.tail)?;
    }
    for patch in finished.patches {
        pub_buf.apply_patch(patch.offset, &patch.bytes)?;
    }

    let published = pub_buf.finish(target_container, engine, &mut eff, &mut report)?;
    Ok((
        Completion {
            output: Encoded::container(published.bytes, published.container),
            decisions: Box::new(zencodec::operation::OperationReport::default()),
            report,
            trace: eff.trace,
        },
        w,
        h,
        frame_count,
    ))
}

pub(super) fn drain_enc_packets(
    enc: &mut Box<LocalVideoEncoder>,
    out: &mut Vec<Packet>,
    pulse: Option<&dyn zencodec::Pulse>,
) -> EngineResult<()> {
    loop {
        match enc.receive(pulse) {
            Ok(Receive::Ready(pkt)) => out.push(pkt),
            Ok(Receive::Progress { .. }) => {}
            Ok(Receive::NeedInput | Receive::EndOfStream) => break,
            Ok(_) => {}
            Err(e) => {
                return Err(at!(EngineError::simple(
                    Stage::Execute,
                    Failure::BackendFailure,
                    "video encoder receive failed",
                )
                .with_cause(e)));
            }
        }
    }
    Ok(())
}

/// High-level convenience: transcode a media container byte slice to a target video container+codec
/// via the sans-I/O [`MediaPump`] and [`drive_pump_in_memory`].
pub fn transcode_media_bytes(
    engine: &Engine,
    bytes: &[u8],
    intent: &OutputIntent,
    run: &Run<'_>,
) -> EngineResult<Completion<Encoded>> {
    let source_container = crate::media::probe::probe_container_bytes(
        engine.codecs(),
        bytes,
        &zencodec_media::registry::ProbeLimits::default(),
    )?
    .ok_or_else(|| {
        at!(EngineError::simple(
            Stage::Inspect,
            Failure::UnrecognizedFormat,
            "input bytes did not match a registered media container",
        ))
    })?
    .0;

    let access = SourceAccess::borrowed(bytes.len() as u64);
    let mut pump = MediaPump::prepare_transcode(
        engine.clone(),
        source_container,
        &access,
        intent.clone(),
        run,
    )?;

    let published = drive_pump_in_memory(&mut pump, bytes, 64 * 1024)?;

    Ok(Completion {
        output: Encoded::container(published.bytes, published.container),
        decisions: Box::new(zencodec::operation::OperationReport::default()),
        report: pump.report.clone(),
        trace: pump.effective.trace,
    })
}
