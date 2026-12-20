use super::*;

pub(super) fn validate_video_coding(coding: &Coding) -> EngineResult<()> {
    match coding {
        Coding::Verify(_) => Err(at!(EngineError::simple(
            Stage::Admit,
            Failure::UnsupportedEffect,
            "Coding::Verify is qualified for still SDR images only, not video targets",
        ))),
        Coding::KeepBytes | Coding::ExactJpegRoundTrip => Err(at!(EngineError::simple(
            Stage::Admit,
            Failure::UnsupportedEffect,
            "still-only passthrough/JPEG coding mode is not supported on video targets",
        ))),
        _ => Ok(()),
    }
}

/// Compute the exact Matroska/WebM `TimestampScale` clock selected by `zenwebm::mux::choose_scale`
/// for a single-track output with committed track `TimeBase`: when `num * 1_000_000_000` is evenly
/// divisible by `den` and fits in `u32`, WebM uses that exact nanosecond tick; otherwise 1 ms.
pub(super) fn webm_effective_clock(track_clock: TimeBase) -> TimeBase {
    const NS_PER_SECOND: u64 = 1_000_000_000;
    const DEFAULT_SCALE_NS: u32 = 1_000_000;
    let ns = u64::from(track_clock.numerator()).saturating_mul(NS_PER_SECOND);
    let den = u64::from(track_clock.denominator());
    let scale_ns = if den > 0 && ns.is_multiple_of(den) {
        u32::try_from(ns / den)
            .ok()
            .filter(|&s| s > 0)
            .unwrap_or(DEFAULT_SCALE_NS)
    } else {
        DEFAULT_SCALE_NS
    };
    TimeBase::new(scale_ns, NS_PER_SECOND as u32).expect("valid WebM nanosecond clock")
}

pub(super) fn check_endpoint_quantization(
    ticks: i128,
    src_base: TimeBase,
    out_clock: TimeBase,
    max_boundary_error: FrameDuration,
) -> EngineResult<()> {
    let s_num = ticks
        .checked_mul(i128::from(src_base.numerator()))
        .ok_or_else(|| {
            at!(EngineError::simple(
                Stage::Verify,
                Failure::ResourceLimit,
                "presentation endpoint numerator overflow",
            ))
        })?;
    let s_den = u128::from(src_base.denominator());
    let out_num = u128::from(out_clock.numerator());
    let out_den = u128::from(out_clock.denominator());
    let mag_num = s_num.unsigned_abs().checked_mul(out_den).ok_or_else(|| {
        at!(EngineError::simple(
            Stage::Verify,
            Failure::ResourceLimit,
            "quantized endpoint numerator overflow",
        ))
    })?;
    let den_ticks = s_den.checked_mul(out_num).ok_or_else(|| {
        at!(EngineError::simple(
            Stage::Verify,
            Failure::ResourceLimit,
            "quantized endpoint denominator overflow",
        ))
    })?;
    let rem = mag_num % den_ticks;
    // Distance to nearest output tick in scaled units: min(rem, den_ticks - rem) / (s_den * out_den) seconds.
    let d_num = rem.min(den_ticks - rem);
    let err_den = s_den.checked_mul(out_den).ok_or_else(|| {
        at!(EngineError::simple(
            Stage::Verify,
            Failure::ResourceLimit,
            "quantization error denominator overflow",
        ))
    })?;
    let m_num = u128::from(max_boundary_error.numerator());
    let m_den = u128::from(max_boundary_error.denominator());
    if crate::media::select::mul_u128_wide(d_num, m_den)
        > crate::media::select::mul_u128_wide(m_num, err_den)
    {
        return Err(at!(EngineError::simple(
            Stage::Verify,
            Failure::UnsupportedEffect,
            "video presentation boundary quantization error exceeded max_boundary_error",
        )));
    }
    Ok(())
}

pub(super) fn video_fidelity_from_coding(
    coding: &Coding,
    report: &mut RouteReport,
) -> EngineResult<Option<Fidelity>> {
    validate_video_coding(coding)?;
    Ok(match coding {
        Coding::Auto => None,
        Coding::Lossless => Some(Fidelity::Lossless),
        Coding::CalibratedQuality(q) => Some(Fidelity::codec_quality(*q)),
        Coding::QualityProfile { level, dpr } => {
            Some(Fidelity::codec_quality(level.calibrated_quality(*dpr)))
        }
        Coding::AimFor(t) => {
            t.validate()?;
            if let Some(ref rev) = t.revision
                && rev != crate::engine::AIM_SEED_REVISION
            {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnsupportedEffect,
                    "Coding::AimFor calibration revision does not match pinned target revision",
                )));
            }
            let est_q = video_aim_seed(t);
            report.aim_metric = Some(t.metric);
            report.aim_target = Some(t.value);
            report.aim_revision = Some(crate::engine::AIM_SEED_REVISION.to_string());
            report.aim_estimated_quality = Some(est_q);
            Some(Fidelity::codec_quality(est_q))
        }
        Coding::LosslessOrKeep => Some(Fidelity::codec_quality(
            QualityLevel::Good.calibrated_quality(1.0),
        )),
        Coding::Verify(_) | Coding::KeepBytes | Coding::ExactJpegRoundTrip => unreachable!(),
    })
}

pub(super) fn video_aim_seed(target: &MetricTarget) -> f32 {
    match target.metric {
        Metric::Ssimulacra2 | Metric::ZensimA | Metric::ZensimB => target.value.clamp(10.0, 99.0),
        Metric::ButteraugliMax => (100.0 - target.value * 12.0).clamp(15.0, 98.0),
    }
}

/// Compact a decoded planar [`Frame`] into tightly packed, `StorageBudget`-accounted
/// planes so downstream encoders never see trailing-stride discrepancies and decoder DPB
/// slots are released immediately.
pub(super) fn repack_frame_tight(
    frame: Frame,
    storage: &zencodec::storage::StorageBudget,
) -> EngineResult<Frame> {
    let interp = Arc::clone(frame.interpretation());
    let timing = frame.timing();
    let pres = frame.presentation();
    let mapped = frame.map().map_err(|e| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::BackendFailure,
            "failed to map decoded frame planes for repacking",
        )
        .with_cause(e))
    })?;
    let mut planes = Vec::with_capacity(mapped.plane_count());
    for idx in 0..mapped.plane_count() {
        let plane = mapped.plane(idx).ok_or_else(|| {
            at!(EngineError::simple(
                Stage::Execute,
                Failure::BackendFailure,
                "decoded frame missing declared plane",
            ))
        })?;
        let owned = match plane.format().sample() {
            SampleType::U8 => repack_plane::<u8>(&plane, storage),
            SampleType::U16 => repack_plane::<u16>(&plane, storage),
            SampleType::F32 => repack_plane::<f32>(&plane, storage),
            _ => Err(at!(EngineError::simple(
                Stage::Execute,
                Failure::UnsupportedEffect,
                "unsupported plane sample word type in repack",
            ))),
        }?;
        planes.push(owned);
    }
    Ok(Frame::new(
        Arc::new(OwnedPlanes::new(planes)),
        interp,
        timing,
        pres,
    ))
}

pub(super) fn repack_plane<S: StorageSample>(
    plane: &PlaneView<'_>,
    storage: &zencodec::storage::StorageBudget,
) -> EngineResult<PlaneBuf> {
    let (width, height) = (plane.width(), plane.height());
    let format = plane.format();
    let overflow = || {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::ResourceLimit,
            "decoded plane size overflow",
        ))
    };
    let stride_bytes = (width as usize)
        .checked_mul(format.bytes_per_element())
        .ok_or_else(overflow)?;
    let total_bytes = stride_bytes
        .checked_mul(height as usize)
        .ok_or_else(overflow)?;
    // The selected sample type fixes the word size, including within interleaved elements.
    let word_bytes = core::mem::size_of::<S>();
    let row_words = stride_bytes / word_bytes;
    let mut buf = storage
        .filled(total_bytes / word_bytes, S::default())
        .map_err(|e| {
            at!(EngineError::simple(
                Stage::Execute,
                Failure::ResourceLimit,
                "storage budget exhausted repacking plane",
            )
            .with_cause(e))
        })?;
    for y in 0..height {
        let row = plane.row_raw_words::<S>(y).map_err(|e| {
            at!(EngineError::simple(
                Stage::Execute,
                Failure::BackendFailure,
                "failed to borrow decoded plane row",
            )
            .with_cause(e))
        })?;
        if row.len() != row_words {
            return Err(at!(EngineError::simple(
                Stage::Execute,
                Failure::BackendFailure,
                "decoded plane row does not match declared width",
            )));
        }
        let offset = y as usize * row_words;
        buf.as_mut_slice()[offset..offset + row_words].copy_from_slice(row);
    }
    PlaneBuf::from_external(buf.freeze(), width, height, stride_bytes, format).map_err(|(e, _)| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::BackendFailure,
            "failed to build tight decoded plane",
        )
        .with_cause(e))
    })
}

/// Drive a prepared [`MediaPump`] in memory over a complete byte slice (supporting arbitrary
/// chunk sizes and random-access range requests).
///
/// Derives publication mode, output limits, target container, and codec registry directly
/// from `pump` as the single source of truth.
pub fn drive_pump_in_memory(
    pump: &mut MediaPump,
    source_bytes: &[u8],
    max_chunk: usize,
) -> EngineResult<PublishedMedia> {
    let chunk_cap = max_chunk.max(1);
    let total_len = source_bytes.len() as u64;
    if let Some(max_in) = pump.effective.resources.limits().max_input_bytes
        && total_len > max_in
    {
        return Err(at!(EngineError::simple(
            Stage::Admit,
            Failure::ResourceLimit,
            "media input length exceeds max_input_bytes",
        )));
    }
    let max_out_cap = {
        let out_lim = pump
            .effective
            .resources
            .limits()
            .max_output_bytes
            .and_then(|v| usize::try_from(v).ok());
        let mem_lim = pump
            .effective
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
    let target_container = pump.target_container.clone();
    let publication = pump.intent.publication;
    let mut out_buf = PublicationBuffer::new(
        PublicationMode::Incremental,
        max_out_cap,
        pump.effective.resources.storage().clone(),
    )?;
    let mut moved_verified: Option<Vec<u8>> = None;

    loop {
        if let Some(verified_bytes) = pump.take_ready_verified_payload() {
            moved_verified = Some(verified_bytes);
        }
        match pump.advance()? {
            PumpEvent::NeedInput { ticket, requests } => {
                let req = requests
                    .first()
                    .copied()
                    .unwrap_or(InputRequest::at_least(0, 1));
                let (offset, max_take) = match req {
                    InputRequest::AtLeast { offset, min_len } => (offset, chunk_cap.max(min_len)),
                    InputRequest::Range(r) => {
                        let len = usize::try_from(r.length).unwrap_or(usize::MAX);
                        (r.offset, len)
                    }
                    _ => (0, chunk_cap),
                };
                let start = usize::try_from(offset).unwrap_or(source_bytes.len());
                if start >= source_bytes.len() {
                    let _ = pump
                        .supply_input(ticket, Input::new(offset, &[]).with_total_len(total_len))?;
                } else {
                    let avail = source_bytes.len() - start;
                    let take = avail.min(max_take);
                    let slice = &source_bytes[start..start + take];
                    let inp = Input::new(offset, slice).with_total_len(total_len);
                    let _ = pump.supply_input(ticket, inp)?;
                }
            }
            PumpEvent::NeedWriter { ticket, write } => match write {
                WriteOffer::Append(chunk) => {
                    let len = chunk.len();
                    out_buf.append(chunk)?;
                    pump.confirm_written(ticket, len)?;
                }
                WriteOffer::Patch { offset, bytes } => {
                    let patch_len = bytes.len();
                    out_buf.apply_patch(offset, bytes)?;
                    pump.confirm_written(ticket, patch_len)?;
                }
            },
            PumpEvent::Presented => {}
            PumpEvent::Finished => break,
        }
    }

    let verified = match publication {
        PublicationMode::Verified => {
            let receipt = pump.verified_receipt().cloned().ok_or_else(|| {
                at!(EngineError::simple(
                    Stage::Verify,
                    Failure::CorruptOutput,
                    "Verified MediaPump finished without a verification receipt",
                ))
            })?;
            Some(receipt)
        }
        PublicationMode::Incremental => None,
    };

    if let Some(bytes) = moved_verified {
        return Ok(PublishedMedia {
            container: target_container,
            committed_bytes: pump.committed_bytes(),
            bytes,
            verified,
        });
    }
    let mut published = out_buf.finish(
        &target_container,
        &pump.engine,
        &mut pump.effective,
        &mut pump.report,
    )?;
    published.committed_bytes = pump.committed_bytes();
    published.verified = verified;
    Ok(published)
}

/// Extract a single decoded RGB/RGBA poster [`PixelBuf`] from a video container (MP4/WebM/IVF)
/// by presentation index or presentation timestamp using `PresentationMap` + `VideoRenderPlan`.
///
/// Enforces `max_input_bytes`, `max_frames`, and `max_memory_bytes`, rejects non-single
/// selections (`All`, `Page`) upfront, and retains only the single winning frame in memory.
pub fn extract_poster_from_bytes(
    engine: &Engine,
    bytes: &[u8],
    selection: DecodeSelection,
    output_format: PixelFormat,
    run: &Run<'_>,
) -> EngineResult<Completion<(PixelBuf, Timestamp, u64)>> {
    // Reject non-single selections upfront before demuxing or decoding anything.
    let requested_track = match selection {
        DecodeSelection::PresentationIndex { track, .. } => track,
        DecodeSelection::PresentationTime { track, .. } => track,
        DecodeSelection::All => {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::InvalidRequest,
                "extract_poster_from_bytes requires PresentationIndex or PresentationTime (not All)",
            )));
        }
        DecodeSelection::Page(_) => {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::InvalidRequest,
                "DecodeSelection::Page is not valid for video poster extraction",
            )));
        }
    };

    let mut eff = engine.resolve_run(run)?;
    eff.check_stop(Stage::Inspect)?;
    if let Some(max_in) = eff.resources.limits().max_input_bytes
        && (bytes.len() as u64) > max_in
    {
        return Err(at!(EngineError::simple(
            Stage::Inspect,
            Failure::ResourceLimit,
            "media input length exceeds max_input_bytes",
        )));
    }
    let max_frames = eff.resources.limits().max_frames.unwrap_or(1_000_000) as usize;
    let max_pkt_bytes = eff
        .resources
        .limits()
        .max_memory_bytes
        .unwrap_or(64 * 1024 * 1024);

    let mut report = RouteReport {
        route: Some(RouteKind::Media),
        ..Default::default()
    };

    let container = crate::media::probe::probe_container_bytes(
        engine.codecs(),
        bytes,
        &zencodec_media::registry::ProbeLimits::default(),
    )?
    .ok_or_else(|| {
        at!(EngineError::simple(
            Stage::Inspect,
            Failure::UnrecognizedFormat,
            "bytes did not match a recognized video container",
        ))
    })?
    .0;

    let (demux_id, demux_factory) = select_demuxer(engine, &container, &mut eff, &mut report)?;
    let total_len = bytes.len() as u64;
    let access = SourceAccess::borrowed(total_len);
    let demux_offer = demux_factory
        .quote(&DemuxNeeds::default(), &access, &eff.resources)
        .map_err(|e| {
            at!(EngineError::simple(
                Stage::Prepare,
                Failure::UnsupportedEffect,
                "demux quote failed"
            )
            .with_cause(e))
        })?;
    eff.admit_workspace(demux_id.as_str(), demux_offer.workspace, &mut report)?;
    let mut demux = demux_factory
        .open(&demux_offer, &eff.resources)
        .map_err(|e| {
            at!(
                EngineError::simple(Stage::Prepare, Failure::BackendFailure, "demux open failed")
                    .with_cause(e)
            )
        })?;

    // Stream demux -> decode directly with O(1) frame memory and O(1) online selection
    // (zero growing PresentationEntry Vec and zero quadratic prefix cloning)!
    let mut offset: usize = 0;
    let mut video_track_idx: Option<usize> = None;
    let mut dec: Option<Box<LocalVideoDecoder>> = None;
    let mut timeline: Option<TimelineBridge> = None;
    let mut fallback_tb = TimeBase::new(1, 1000).expect("valid 1/1000 clock");
    let mut frames_seen: u64 = 0;
    let mut best_frame: Option<(u64, Timestamp, Frame)> = None;
    let mut packet_bytes_seen: u64 = 0;
    let mut demux_done = false;
    let mut early_found = false;

    let mut collect_ready = |tl: &mut TimelineBridge,
                             tb: TimeBase,
                             frames_seen: &mut u64,
                             best_frame: &mut Option<(u64, Timestamp, Frame)>,
                             early_found: &mut bool|
     -> EngineResult<()> {
        for item in tl.drain_ready() {
            if let MappedPresentation::Frame(mf) = item {
                if *frames_seen >= max_frames as u64 {
                    return Err(at!(EngineError::simple(
                        Stage::Execute,
                        Failure::ResourceLimit,
                        "video stream frame count exceeded max_frames",
                    )));
                }
                let ord = *frames_seen;
                *frames_seen = ord.saturating_add(1);
                let pts = mf
                    .timing()
                    .pts
                    .unwrap_or_else(|| Timestamp::new(ord as i64, tb));

                match selection {
                    DecodeSelection::PresentationIndex {
                        index: target_idx, ..
                    } => {
                        if ord == target_idx {
                            *best_frame = Some((ord, pts, mf));
                            *early_found = true;
                            break;
                        }
                    }
                    DecodeSelection::PresentationTime { time, mode, .. } => match mode {
                        SeekMode::AtOrBefore => {
                            if cmp_timestamp_exact(pts, time) != core::cmp::Ordering::Greater {
                                *best_frame = Some((ord, pts, mf));
                            }
                        }
                        SeekMode::AtOrAfter => {
                            if cmp_timestamp_exact(pts, time) != core::cmp::Ordering::Less {
                                *best_frame = Some((ord, pts, mf));
                                *early_found = true;
                                break;
                            }
                        }
                        SeekMode::Nearest => {
                            let replace = match best_frame {
                                None => true,
                                Some((_, best_pts, _)) => {
                                    is_strictly_closer_to_target(pts, *best_pts, time)
                                }
                            };
                            if replace {
                                *best_frame = Some((ord, pts, mf));
                            }
                        }
                    },
                    _ => {}
                }
            }
        }
        Ok(())
    };

    while !demux_done && !early_found {
        eff.check_stop(Stage::Execute)?;
        let pulse: Option<&dyn zencodec::Pulse> = Some(eff.resources.pulse());
        let slice = if offset <= bytes.len() {
            &bytes[offset..]
        } else {
            &[]
        };
        let prog = demux
            .step(
                Input::new(offset as u64, slice).with_total_len(total_len),
                pulse,
            )
            .map_err(|e| {
                at!(
                    EngineError::simple(Stage::Execute, Failure::InvalidData, "demux step failed")
                        .with_cause(e)
                )
            })?;
        offset = offset.saturating_add(prog.consumed);
        match prog.event {
            DemuxEvent::Need => {
                if let Some(req) = demux.requested().first().copied() {
                    let target_off = req.offset().map(|o| o as usize).unwrap_or(offset);
                    if target_off == offset && offset >= bytes.len() {
                        break;
                    }
                    offset = target_off.min(bytes.len());
                } else {
                    break;
                }
            }
            DemuxEvent::Headers => {
                let tracks = demux.tracks().to_vec();
                let v_idx = match requested_track {
                    Some(t) => {
                        if tracks
                            .get(t as usize)
                            .is_none_or(|tr| tr.kind() != TrackKind::Video)
                        {
                            return Err(at!(EngineError::simple(
                                Stage::Admit,
                                Failure::InvalidRequest,
                                "requested track index is not a video track",
                            )));
                        }
                        t as usize
                    }
                    None => tracks
                        .iter()
                        .position(|t| t.kind() == TrackKind::Video)
                        .ok_or_else(|| {
                            at!(EngineError::simple(
                                Stage::Inspect,
                                Failure::InvalidData,
                                "media container has no video track",
                            ))
                        })?,
                };
                video_track_idx = Some(v_idx);
                let track = &tracks[v_idx];
                fallback_tb = track.time_base();
                let cfg = CodecConfig::from(track);
                let max_w = eff.resources.limits().max_width.unwrap_or(4_096);
                let max_h = eff.resources.limits().max_height.unwrap_or(4_096);
                let extent = track
                    .video_info()
                    .filter(|v| v.coded_width > 0 && v.coded_height > 0)
                    .map(|v| (v.coded_width, v.coded_height))
                    .unwrap_or((max_w.min(4_096), max_h.min(4_096)));
                let need = VideoDecodeNeeds::new(extent, 16);
                let (_dec_id, dec_factory, dec_plan) =
                    select_video_decoder(engine, &cfg, &need, &mut eff, &mut report)?;
                let mut d = dec_factory.open(&dec_plan, &eff.resources).map_err(|e| {
                    at!(EngineError::simple(
                        Stage::Prepare,
                        Failure::BackendFailure,
                        "video decoder open failed"
                    )
                    .with_cause(e))
                })?;
                let pulse: Option<&dyn zencodec::Pulse> = Some(eff.resources.pulse());
                d.configure(&cfg, pulse).map_err(|e| {
                    at!(EngineError::simple(
                        Stage::Prepare,
                        Failure::BackendFailure,
                        "decoder configure failed"
                    )
                    .with_cause(e))
                })?;
                dec = Some(d);
                timeline = Some(TimelineBridge::prepare(
                    track,
                    TimingEvidence::new(
                        TrimTreatment::ApplyInPresentation,
                        TrimTreatment::ApplyInPresentation,
                    ),
                    &eff.resources,
                )?);
            }
            DemuxEvent::Packet(mut pkt) => {
                if Some(pkt.track() as usize) != video_track_idx {
                    continue;
                }
                packet_bytes_seen = packet_bytes_seen.saturating_add(pkt.len() as u64);
                if packet_bytes_seen > max_pkt_bytes.saturating_mul(4) {
                    return Err(at!(EngineError::simple(
                        Stage::Execute,
                        Failure::ResourceLimit,
                        "demuxed packet bytes exceeded resource budget",
                    )));
                }
                let Some(d) = dec.as_mut() else { continue };
                let Some(tl) = timeline.as_mut() else {
                    continue;
                };
                let pkt_pts = pkt.pts();
                let pkt_discard = pkt.discard();
                let pulse: Option<&dyn zencodec::Pulse> = Some(eff.resources.pulse());
                loop {
                    match d.send(&mut pkt, pulse) {
                        Ok(SendStatus::Accepted) => {
                            tl.record_accepted_packet(pkt_pts, pkt_discard)?;
                            break;
                        }
                        Ok(SendStatus::ReceivePending) => {
                            drain_decoder_frames(
                                d,
                                tl,
                                fallback_tb,
                                &mut frames_seen,
                                &mut best_frame,
                                &mut early_found,
                                &mut collect_ready,
                                pulse,
                            )?;
                            if early_found {
                                break;
                            }
                        }
                        Ok(_) => break,
                        Err(e) => {
                            return Err(at!(EngineError::simple(
                                Stage::Execute,
                                Failure::BackendFailure,
                                "video decoder send failed",
                            )
                            .with_cause(e)));
                        }
                    }
                }
                if !early_found {
                    drain_decoder_frames(
                        d,
                        tl,
                        fallback_tb,
                        &mut frames_seen,
                        &mut best_frame,
                        &mut early_found,
                        &mut collect_ready,
                        pulse,
                    )?;
                }
            }
            DemuxEvent::Done => {
                demux_done = true;
            }
            _ => {}
        }
    }

    if !early_found && let (Some(d), Some(tl)) = (dec.as_mut(), timeline.as_mut()) {
        let pulse: Option<&dyn zencodec::Pulse> = Some(eff.resources.pulse());
        d.end_input(pulse).map_err(|e| {
            at!(EngineError::simple(
                Stage::Execute,
                Failure::BackendFailure,
                "decoder end_input failed"
            )
            .with_cause(e))
        })?;
        drain_decoder_frames(
            d,
            tl,
            fallback_tb,
            &mut frames_seen,
            &mut best_frame,
            &mut early_found,
            &mut collect_ready,
            pulse,
        )?;
        if !early_found {
            tl.finish()?;
            collect_ready(
                tl,
                fallback_tb,
                &mut frames_seen,
                &mut best_frame,
                &mut early_found,
            )?;
        }
    }

    if frames_seen == 0 {
        return Err(at!(EngineError::simple(
            Stage::Execute,
            Failure::InvalidData,
            "cannot select presentation from empty stream",
        )));
    }
    let (chosen_idx, chosen_pts, chosen_frame) = best_frame.ok_or_else(|| {
        at!(EngineError::simple(
            Stage::Execute,
            Failure::InvalidRequest,
            "no presentation matched requested DecodeSelection",
        ))
    })?;

    let buf = render_frame_to_pixel_buf(&chosen_frame, output_format, &eff)?;
    report.selected_primary = true;
    Ok(Completion {
        output: (buf, chosen_pts, chosen_idx),
        decisions: Box::new(zencodec::operation::OperationReport::default()),
        report,
        trace: eff.trace,
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn drain_decoder_frames<F>(
    dec: &mut Box<LocalVideoDecoder>,
    timeline: &mut TimelineBridge,
    fallback_tb: TimeBase,
    frames_seen: &mut u64,
    best_frame: &mut Option<(u64, Timestamp, Frame)>,
    early_found: &mut bool,
    collect_ready: &mut F,
    pulse: Option<&dyn zencodec::Pulse>,
) -> EngineResult<()>
where
    F: FnMut(
        &mut TimelineBridge,
        TimeBase,
        &mut u64,
        &mut Option<(u64, Timestamp, Frame)>,
        &mut bool,
    ) -> EngineResult<()>,
{
    loop {
        match dec.receive(pulse) {
            Ok(Receive::Ready(f)) => {
                timeline.push_frame(f)?;
                collect_ready(timeline, fallback_tb, frames_seen, best_frame, early_found)?;
                if *early_found {
                    break;
                }
            }
            Ok(Receive::Progress { .. }) => {}
            Ok(Receive::NeedInput | Receive::EndOfStream) => break,
            Ok(_) => {}
            Err(e) => {
                return Err(at!(EngineError::simple(
                    Stage::Execute,
                    Failure::BackendFailure,
                    "video decoder receive failed",
                )
                .with_cause(e)));
            }
        }
    }
    Ok(())
}
