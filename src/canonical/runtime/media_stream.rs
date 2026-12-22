use super::*;
#[cfg(feature = "media")]
use alloc::boxed::Box;

pub(super) fn aim_seed(target: &MetricTarget) -> f32 {
    match target.metric {
        Metric::Ssimulacra2 | Metric::ZensimA | Metric::ZensimB => target.value.clamp(10.0, 99.0),
        Metric::ButteraugliMax => (100.0 - target.value * 12.0).clamp(15.0, 98.0),
        _ => target.value.clamp(10.0, 99.0),
    }
}

pub(super) fn map_engine_err(err: whereat::At<EngineError>) -> whereat::At<PipeError> {
    let (engine_err, _trace) = err.decompose();
    match engine_err.failure() {
        zencodecs::engine::Failure::Stopped(reason) => at!(PipeError::Stopped(*reason)),
        zencodecs::engine::Failure::ResourceLimit => {
            at!(PipeError::LimitExceeded(engine_err.to_string()))
        }
        _ => at!(PipeError::Codec(alloc::boxed::Box::new(engine_err))),
    }
}

#[cfg(feature = "media")]
pub(super) fn select_frame_by_time(
    durs: &[FrameDuration],
    selection: DecodeSelection,
) -> PipeResult<usize> {
    let mut lcm_den: u128 = 1;
    for d in durs {
        let num = u128::from(d.numerator());
        let den = u128::from(d.denominator());
        let g = gcd_u128(num, den);
        let red_den = den / g;
        let lg = gcd_u128(lcm_den, red_den);
        lcm_den = (lcm_den / lg).checked_mul(red_den).ok_or_else(|| {
            at!(PipeError::Op(
                "frame timeline denominator overflow".to_string()
            ))
        })?;
        if lcm_den > u128::from(u32::MAX) {
            return Err(at!(PipeError::Op(
                "frame timeline common denominator exceeds TimeBase range".to_string()
            )));
        }
    }
    let tb = TimeBase::new(1, (lcm_den as u32).max(1))
        .map_err(|_| at!(PipeError::Op("invalid TimeBase".to_string())))?;
    let mut entries = Vec::with_capacity(durs.len());
    let mut acc_ticks: i64 = 0;
    for (i, d) in durs.iter().enumerate() {
        entries.push(PresentationEntry {
            presentation_index: i as u64,
            pts: Timestamp::new(acc_ticks, tb),
            decoded_keyframe: true,
            config_epoch: 0,
        });
        let step = u128::from(d.numerator()) * (lcm_den / u128::from(d.denominator()));
        acc_ticks = acc_ticks.saturating_add(i64::try_from(step).unwrap_or(i64::MAX));
    }
    let idx = build_presentation_index(entries, durs.len().max(1)).map_err(map_engine_err)?;
    select_presentation_index(&idx, selection).map_err(map_engine_err)
}

#[cfg(feature = "media")]
pub(super) fn gcd_u128(mut a: u128, mut b: u128) -> u128 {
    while b != 0 {
        let r = a % b;
        a = b;
        b = r;
    }
    a.max(1)
}

#[cfg(not(feature = "media"))]
pub(super) fn mul_u128_wide(a: u128, b: u128) -> (u128, u128) {
    let a_lo = (a as u64) as u128;
    let a_hi = a >> 64;
    let b_lo = (b as u64) as u128;
    let b_hi = b >> 64;
    let lo_lo = a_lo * b_lo;
    let lo_hi = a_lo * b_hi;
    let hi_lo = a_hi * b_lo;
    let hi_hi = a_hi * b_hi;
    let (mid, c1) = (lo_lo >> 64).overflowing_add(lo_hi);
    let (mid, c2) = mid.overflowing_add(hi_lo);
    let lo = (lo_lo & ((1u128 << 64) - 1)) | (mid << 64);
    let hi = hi_hi + (mid >> 64) + ((u128::from(c1) + u128::from(c2)) << 64);
    (hi, lo)
}

#[cfg(not(feature = "media"))]
pub(super) fn quantize_endpoints_exact_ms(
    durations: &[FrameDuration],
    target_base: TimeBase,
    policy: TimingPolicy,
) -> PipeResult<Vec<u64>> {
    fn gcd(mut a: u128, mut b: u128) -> u128 {
        while b != 0 {
            let r = a % b;
            a = b;
            b = r;
        }
        a.max(1)
    }
    let tb_num = u128::from(target_base.numerator());
    let tb_den = u128::from(target_base.denominator());
    let mut out = Vec::with_capacity(durations.len());
    let mut acc_num: u128 = 0;
    let mut acc_den: u128 = 1;
    let mut prev_ticks: u128 = 0;
    for &dur in durations {
        let d_num = u128::from(dur.numerator());
        let d_den = u128::from(dur.denominator());
        let g = gcd(acc_den, d_den);
        let lcm = (acc_den / g)
            .checked_mul(d_den)
            .ok_or_else(|| at!(PipeError::Op("timeline denominator overflow".to_string())))?;
        let new_num = acc_num
            .checked_mul(d_den / g)
            .and_then(|a| {
                d_num
                    .checked_mul(acc_den / g)
                    .and_then(|b| a.checked_add(b))
            })
            .ok_or_else(|| at!(PipeError::Op("timeline numerator overflow".to_string())))?;
        let rg = gcd(new_num, lcm);
        acc_num = new_num / rg;
        acc_den = lcm / rg;

        let num_ticks = acc_num
            .checked_mul(tb_den)
            .ok_or_else(|| at!(PipeError::Op("tick numerator overflow".to_string())))?;
        let den_ticks = acc_den
            .checked_mul(tb_num)
            .ok_or_else(|| at!(PipeError::Op("tick denominator overflow".to_string())))?;
        let rem = num_ticks % den_ticks;
        let q_floor = num_ticks / den_ticks;

        let target_ticks = match policy {
            TimingPolicy::Exact => {
                if rem != 0 {
                    return Err(at!(PipeError::Op(
                        "frame duration is not exactly representable on millisecond animation clock under TimingPolicy::Exact"
                            .to_string(),
                    )));
                }
                q_floor
            }
            TimingPolicy::QuantizeEndpoints { max_boundary_error } => {
                let q_ticks = if rem
                    .checked_mul(2)
                    .is_none_or(|two_rem| two_rem >= den_ticks)
                {
                    q_floor
                        .checked_add(1)
                        .ok_or_else(|| at!(PipeError::Op("quantized tick overflow".to_string())))?
                } else {
                    q_floor
                };
                let lhs = q_ticks
                    .checked_mul(tb_num)
                    .and_then(|v| v.checked_mul(acc_den))
                    .ok_or_else(|| {
                        at!(PipeError::Op("quantization error lhs overflow".to_string()))
                    })?;
                let rhs = acc_num.checked_mul(tb_den).ok_or_else(|| {
                    at!(PipeError::Op("quantization error rhs overflow".to_string()))
                })?;
                let err_num = lhs.abs_diff(rhs);
                let err_den = tb_den.checked_mul(acc_den).ok_or_else(|| {
                    at!(PipeError::Op(
                        "quantization error denom overflow".to_string()
                    ))
                })?;
                let m_num = u128::from(max_boundary_error.numerator());
                let m_den = u128::from(max_boundary_error.denominator());
                if mul_u128_wide(err_num, m_den) > mul_u128_wide(m_num, err_den) {
                    return Err(at!(PipeError::Op(
                        "cumulative quantized frame boundary error exceeded max_boundary_error"
                            .to_string(),
                    )));
                }
                q_ticks
            }
            _ => {
                return Err(at!(PipeError::Op(
                    "unsupported TimingPolicy variant".to_string()
                )));
            }
        };
        let delta = u64::try_from(target_ticks.saturating_sub(prev_ticks))
            .map_err(|_| at!(PipeError::Op("quantized duration overflow".to_string())))?;
        out.push(delta);
        prev_ticks = target_ticks;
    }
    Ok(out)
}

/// Structural, zero-pixel-allocation GIF87a/GIF89a frame counter (O(1) RAM).
/// Returns `Some(count)` only when the byte stream parses cleanly through GIF block headers;
/// returns `None` on malformed/truncated structure.
pub(super) fn count_gif_frames(bytes: &[u8]) -> Option<usize> {
    if bytes.len() < 13 || (&bytes[..6] != b"GIF87a" && &bytes[..6] != b"GIF89a") {
        return None;
    }
    let packed = bytes[10];
    let mut pos: usize = 13;
    if (packed & 0x80) != 0 {
        let gct_entries = 1usize << ((packed & 0x07) + 1);
        pos = pos.checked_add(gct_entries * 3)?;
        if pos > bytes.len() {
            return None;
        }
    }
    let mut frames: usize = 0;
    while pos < bytes.len() {
        match bytes[pos] {
            0x3B => return Some(frames),
            0x2C => {
                pos = pos.checked_add(10)?;
                if pos > bytes.len() {
                    return None;
                }
                let img_packed = bytes[pos - 1];
                if (img_packed & 0x80) != 0 {
                    let lct_entries = 1usize << ((img_packed & 0x07) + 1);
                    pos = pos.checked_add(lct_entries * 3)?;
                    if pos > bytes.len() {
                        return None;
                    }
                }
                pos = pos.checked_add(1)?; // LZW minimum code size
                if pos > bytes.len() {
                    return None;
                }
                loop {
                    let sub_len = *bytes.get(pos)? as usize;
                    pos = pos.checked_add(1)?;
                    if sub_len == 0 {
                        break;
                    }
                    pos = pos.checked_add(sub_len)?;
                    if pos > bytes.len() {
                        return None;
                    }
                }
                frames = frames.checked_add(1)?;
            }
            0x21 => {
                pos = pos.checked_add(2)?;
                if pos > bytes.len() {
                    return None;
                }
                loop {
                    let sub_len = *bytes.get(pos)? as usize;
                    pos = pos.checked_add(1)?;
                    if sub_len == 0 {
                        break;
                    }
                    pos = pos.checked_add(sub_len)?;
                    if pos > bytes.len() {
                        return None;
                    }
                }
            }
            0x00 => pos += 1,
            _ => return None,
        }
    }
    Some(frames)
}

#[allow(clippy::type_complexity)]
pub(super) fn decode_encoded_animation(
    engine: &Engine,
    bytes: &[u8],
    run: &Run<'_>,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
) -> PipeResult<(
    Vec<(PixelBuf, Option<FrameDuration>)>,
    LoopCount,
    Metadata,
    Option<ImageFormat>,
)> {
    let probed = engine.probe(bytes, run).map_err(map_engine_err)?;
    let fmt = probed.inspection().envelope.image_format.ok_or_else(|| {
        at!(PipeError::Op(
            "animated input missing image format".to_string()
        ))
    })?;
    let mut eff = engine.resolve_run(run).map_err(map_engine_err)?;
    let offers = engine
        .decode_offers(&probed, &DecodeNeeds::primary(), run)
        .map_err(map_engine_err)?;
    let offer = offers.first().ok_or_else(|| {
        at!(PipeError::Op(
            "no eligible registered decoder for animated image".to_string()
        ))
    })?;
    let mut report = RouteReport::default();
    eff.admit_workspace(offer.id().as_str(), offer.workspace(), &mut report)
        .map_err(map_engine_err)?;
    let ws_bytes = match offer.workspace() {
        zencodec::source::NativeBound::Exact(b) | zencodec::source::NativeBound::UpperBound(b) => b,
        _ => 0,
    };
    // For GIF decoders whose offer reports NativeBound::Unknown, reserve BOTH the owned
    // encoded input copy (`zengif` calls `data.into_owned()` on open!) AND the 9 B/px live
    // internal working buffers (1 B/px indexed + 4 B/px canvas + 4 B/px Restore-Previous
    // snapshot) BEFORE opening the decoder! Also validate GIF frame count structurally upfront.
    let pre_gif_frames = (fmt == ImageFormat::Gif)
        .then(|| count_gif_frames(bytes))
        .flatten();
    if fmt == ImageFormat::Gif && pre_gif_frames.is_none() && mem.limit.is_some() {
        return Err(at!(PipeError::LimitExceeded(
            "GIF animation frame count could not be structurally determined under finite max_memory_bytes"
                .to_string(),
        )));
    }
    let probed_px = u64::from(probed.inspection().envelope.width)
        .saturating_mul(u64::from(probed.inspection().envelope.height));
    let gif_metered_ws = if ws_bytes == 0 && fmt == ImageFormat::Gif {
        probed_px.saturating_mul(9)
    } else {
        0
    };
    let gif_input_copy = if fmt == ImageFormat::Gif {
        bytes.len() as u64
    } else {
        0
    };
    let mut extra_dec_ws = gif_metered_ws.saturating_add(gif_input_copy);
    let initial_ws = ws_bytes.saturating_add(extra_dec_ws);
    let provider_metered_ws = ws_bytes.saturating_add(gif_metered_ws);
    if initial_ws > 0 {
        mem.charge(initial_ws)?;
    }
    let entry = match engine
        .codecs()
        .factories::<ImageDecodeRole>(&fmt)
        .find(|e| e.id == *offer.id())
    {
        Some(e) => e,
        None => {
            if initial_ws > 0 {
                mem.release(initial_ws);
            }
            return Err(at!(PipeError::Op(
                "selected animation decoder not found in CodecSet".to_string()
            )));
        }
    };
    let mut job = entry.factory.dyn_job();
    let mut dec_limits = mem.limits_with_remaining(eff.resources.limits());
    if mem.limit.is_some() && provider_metered_ws > 0 {
        // The decoder's own metered workspace (`provider_metered_ws`) is already reserved in `mem`
        // via `initial_ws`. Passing `mem.remaining()` would starve the decoder of its own reserved
        // workspace, while adding `mem.remaining()` would let the decoder consume credit reserved
        // for retained output frames. Cap the decoder to `provider_metered_ws` so it can use 100%
        // of its reserved workspace while keeping retained-frame credit strictly in `mem`.
        dec_limits.max_memory_bytes = Some(provider_metered_ws);
    }
    job.set_limits(dec_limits);
    job.set_pulse(eff.resources.pulse().clone());
    let mut dec = match job.into_animation_frame_decoder(Cow::Borrowed(bytes), &[]) {
        Ok(d) => d,
        Err(e) => {
            if initial_ws > 0 {
                mem.release(initial_ws);
            }
            return Err(at!(PipeError::Op(format!(
                "animation frame decoder open failed: {e}"
            ))));
        }
    };
    let loops = match dec.loop_count() {
        Some(0) => LoopCount::Infinite,
        Some(n) => NonZeroU32::new(n).map_or(LoopCount::Unspecified, LoopCount::Plays),
        None => LoopCount::Unspecified,
    };
    let metadata = Metadata::from(dec.info());
    let known_frame_count = dec.frame_count().map(|n| n as usize).or(pre_gif_frames);
    let canvas_px = u64::from(dec.info().width).saturating_mul(u64::from(dec.info().height));
    if ws_bytes == 0 && fmt == ImageFormat::Gif {
        let actual_gif_ws = canvas_px
            .saturating_mul(9)
            .saturating_add(bytes.len() as u64);
        if actual_gif_ws > extra_dec_ws {
            let delta = actual_gif_ws - extra_dec_ws;
            if let Err(e) = mem.charge(delta) {
                drop(dec);
                mem.release(initial_ws);
                return Err(e);
            }
            extra_dec_ws = actual_gif_ws;
        }
    }
    let total_dec_ws = ws_bytes.saturating_add(extra_dec_ws);
    if known_frame_count.is_none() && mem.limit.is_some() {
        drop(dec);
        if total_dec_ws > 0 {
            mem.release(total_dec_ws);
        }
        return Err(at!(PipeError::LimitExceeded(
            "animated decoder cannot establish total frame count for EOF detection under finite max_memory_bytes"
                .to_string(),
        )));
    }
    let est_frame_bytes = canvas_px.saturating_mul(4);
    let max_frames = limits.max_frames.unwrap_or(1_000_000) as usize;
    let mut frames = Vec::new();
    let decode_res: PipeResult<()> = (|| {
        loop {
            if let Some(fc) = known_frame_count
                && frames.len() >= fc
            {
                break;
            }
            mem.check_transient(est_frame_bytes)?;
            let Some(frame) = dec
                .render_next_frame_owned(Some(eff.resources.pulse()))
                .map_err(|e| at!(PipeError::Op(format!("animation frame decode failed: {e}"))))?
            else {
                break;
            };
            if frames.len() >= max_frames {
                return Err(at!(PipeError::LimitExceeded(format!(
                    "animated image frame count exceeds max_frames {max_frames}"
                ))));
            }
            let dur = frame.duration();
            let buf = frame.into_buffer();
            let frame_bytes = check_canvas_limits(
                buf.width(),
                buf.height(),
                buf.format().layout().bytes_per_pixel(),
                limits,
            )? as u64;
            mem.charge(frame_bytes)?;
            frames.push((buf, Some(dur)));
        }
        Ok(())
    })();
    drop(dec);
    if total_dec_ws > 0 {
        mem.release(total_dec_ws);
    }
    decode_res?;
    if frames.is_empty() {
        return Err(at!(PipeError::Op(
            "animated image decoded zero frames".to_string()
        )));
    }
    Ok((frames, loops, metadata, Some(fmt)))
}

pub(super) fn clone_pixel_view(
    view: PixelView<'_>,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
) -> PipeResult<PixelBuf> {
    let w = view.width();
    let h = view.height();
    let fmt = view.format().clone();
    let bpp = fmt.layout().bytes_per_pixel();
    let total = check_canvas_limits(w, h, bpp, limits)?;
    mem.charge(total as u64)?;
    let row_bytes = (w as usize) * bpp;
    let mut raw = Vec::new();
    raw.try_reserve_exact(total).map_err(|_| {
        at!(PipeError::LimitExceeded(
            "pixel clone allocation failed".to_string()
        ))
    })?;
    for y in 0..h {
        raw.extend_from_slice(&view.row(y)[..row_bytes]);
    }
    PixelBuf::from_bytes(raw, w, h, fmt).map_err(|e| at!(PipeError::Op(e.to_string())))
}

pub(super) fn clone_node_value<'io>(
    val: &NodeValue<'io>,
    mem: &mut LiveMemBudget,
) -> PipeResult<NodeValue<'io>> {
    match val {
        NodeValue::Still {
            pixels,
            metadata,
            source_format,
            raw_bytes,
        } => {
            let sz =
                (pixels.as_view().row_bytes() as u64).saturating_mul(u64::from(pixels.height()));
            mem.charge(sz)?;
            Ok(NodeValue::Still {
                pixels: pixels.clone(),
                metadata: metadata.clone(),
                source_format: *source_format,
                raw_bytes: *raw_bytes,
            })
        }
        NodeValue::Sequence {
            frames,
            loops,
            metadata,
            source_format,
            #[cfg(feature = "media")]
            source_tracks,
            #[cfg(feature = "media")]
            source_video_track_idx,
        } => {
            for (b, _) in frames {
                let sz = (b.as_view().row_bytes() as u64).saturating_mul(u64::from(b.height()));
                mem.charge(sz)?;
            }
            Ok(NodeValue::Sequence {
                frames: frames.clone(),
                loops: *loops,
                metadata: metadata.clone(),
                source_format: *source_format,
                #[cfg(feature = "media")]
                source_tracks: source_tracks.clone(),
                #[cfg(feature = "media")]
                source_video_track_idx: *source_video_track_idx,
            })
        }
        #[cfg(feature = "media")]
        NodeValue::VideoStream {
            bytes,
            container,
            ops,
        } => Ok(NodeValue::VideoStream {
            bytes,
            container: container.clone(),
            ops: ops.clone(),
        }),
    }
}

pub(super) fn materialize_first_still(
    val: &NodeValue<'_>,
    _cs: &ColorServices,
    _engine: &Engine,
    _run: &Run<'_>,
    _limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
) -> PipeResult<PixelBuf> {
    match val {
        NodeValue::Still { pixels, .. } => {
            let sz =
                (pixels.as_view().row_bytes() as u64).saturating_mul(u64::from(pixels.height()));
            mem.charge(sz)?;
            Ok(pixels.clone())
        }
        NodeValue::Sequence { frames, .. } => {
            let first = &frames[0].0;
            let sz = (first.as_view().row_bytes() as u64).saturating_mul(u64::from(first.height()));
            mem.charge(sz)?;
            Ok(first.clone())
        }
        #[cfg(feature = "media")]
        NodeValue::VideoStream { bytes, ops, .. } => {
            let comp = extract_poster_from_bytes(
                _engine,
                bytes,
                DecodeSelection::PresentationIndex {
                    track: None,
                    index: 0,
                },
                PixelFormat::RGB8_SRGB,
                _run,
            )
            .map_err(map_engine_err)?;
            let buf = comp.output.0;
            let sz = (buf.as_view().row_bytes() as u64).saturating_mul(u64::from(buf.height()));
            mem.charge(sz)?;
            if ops.is_empty() {
                Ok(buf)
            } else {
                apply_deferred_video_ops(buf, ops, _cs, _run, _limits, mem)
            }
        }
    }
}

#[cfg(feature = "media")]
#[allow(clippy::type_complexity)]
pub(super) fn decode_all_video_frames(
    engine: &Engine,
    bytes: &[u8],
    track_policy: Option<&zencodecs::engine::TrackPolicy>,
    run: &Run<'_>,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
) -> PipeResult<(
    Vec<(PixelBuf, Option<FrameDuration>)>,
    Vec<TrackInfo>,
    usize,
    RouteReport,
)> {
    use zencodec::decode::Input;
    use zencodec::source::SourceAccess;
    use zencodec_media::container::DemuxEvent;
    use zencodec_media::registry::{DemuxNeeds, VideoDecodeNeeds};
    use zencodec_media::session::{CodecConfig, Receive, SendStatus};
    use zencodec_media::timeline::{TimingEvidence, TrimTreatment};
    use zencodec_media::track::TrackKind;
    use zencodecs::media::pump::render_frame_to_pixel_buf;
    use zencodecs::media::route::{select_demuxer, select_video_decoder};
    use zencodecs::media::timeline::{MappedPresentation, TimelineBridge};

    let mut eff = engine.resolve_run(run).map_err(map_engine_err)?;
    eff.check_stop(zencodecs::engine::Stage::Inspect)
        .map_err(map_engine_err)?;
    let mut report = RouteReport {
        route: Some(zencodecs::engine::RouteKind::Media),
        ..Default::default()
    };
    let container = zencodecs::media::probe::probe_container_bytes(
        engine.codecs(),
        bytes,
        &zencodec_media::registry::ProbeLimits::default(),
    )
    .map_err(map_engine_err)?
    .ok_or_else(|| at!(PipeError::Op("unrecognized video container".to_string())))?
    .0;

    let (demux_id, demux_factory) =
        select_demuxer(engine, &container, &mut eff, &mut report).map_err(map_engine_err)?;
    let total_len = bytes.len() as u64;
    let access = SourceAccess::borrowed(total_len);
    let offer = demux_factory
        .quote(&DemuxNeeds::default(), &access, &eff.resources)
        .map_err(|e| at!(PipeError::Op(format!("demux quote failed: {e}"))))?;
    eff.admit_workspace(demux_id.as_str(), offer.workspace, &mut report)
        .map_err(map_engine_err)?;
    let mut demux = demux_factory
        .open(&offer, &eff.resources)
        .map_err(|e| at!(PipeError::Op(format!("demux open failed: {e}"))))?;

    let mut offset = 0usize;
    let mut tracks = Vec::new();
    let mut packets = Vec::new();
    let max_frames = limits.max_frames.unwrap_or(1_000_000) as usize;
    loop {
        eff.check_stop(zencodecs::engine::Stage::Execute)
            .map_err(map_engine_err)?;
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
            .map_err(|e| at!(PipeError::Op(format!("demux step failed: {e}"))))?;
        if prog.consumed > slice.len() {
            return Err(at!(PipeError::Op(
                "demuxer consumed more bytes than offered".to_string()
            )));
        }
        offset = offset.saturating_add(prog.consumed);
        match prog.event {
            DemuxEvent::Need => {
                if let Some(req) = demux.requested().first().copied() {
                    let target = req.offset().map(|o| o as usize).unwrap_or(offset);
                    if target == offset && offset >= bytes.len() {
                        break;
                    }
                    offset = target.min(bytes.len());
                } else {
                    break;
                }
            }
            DemuxEvent::Headers => tracks = demux.tracks().to_vec(),
            DemuxEvent::Packet(p) => packets.push(p),
            DemuxEvent::Done => break,
            _ => {}
        }
    }

    let v_idx = if let Some(tp) = track_policy {
        validate_track_policy(&tracks, tp, true).map_err(map_engine_err)?
    } else {
        tracks
            .iter()
            .position(|t| t.kind() == TrackKind::Video)
            .ok_or_else(|| at!(PipeError::Op("container has no video track".to_string())))?
    };
    let track = &tracks[v_idx];
    let cfg = CodecConfig::from(track);
    let extent = track
        .video_info()
        .filter(|v| v.coded_width > 0 && v.coded_height > 0)
        .map(|v| (v.coded_width, v.coded_height))
        .unwrap_or((4_096, 4_096));
    let need = VideoDecodeNeeds::new(extent, 16);
    let (_did, dec_factory, dec_plan) =
        select_video_decoder(engine, &cfg, &need, &mut eff, &mut report).map_err(map_engine_err)?;
    let pulse: Option<&dyn zencodec::Pulse> = Some(eff.resources.pulse());
    let mut dec = dec_factory
        .open(&dec_plan, &eff.resources)
        .map_err(|e| at!(PipeError::Op(format!("video decoder open failed: {e}"))))?;
    dec.configure(&cfg, pulse).map_err(|e| {
        at!(PipeError::Op(format!(
            "video decoder configure failed: {e}"
        )))
    })?;

    let mut tl = TimelineBridge::prepare(
        track,
        TimingEvidence::new(
            TrimTreatment::ApplyInPresentation,
            TrimTreatment::ApplyInPresentation,
        ),
        &eff.resources,
    )
    .map_err(map_engine_err)?;

    let mut out_frames: Vec<(PixelBuf, Option<FrameDuration>)> = Vec::new();
    let mut collect_ready = |tl: &mut TimelineBridge, mem: &mut LiveMemBudget| -> PipeResult<()> {
        for item in tl.drain_ready() {
            match item {
                MappedPresentation::Frame(f) => {
                    if out_frames.len() >= max_frames {
                        return Err(at!(PipeError::LimitExceeded(format!(
                            "video stream frame count exceeds max_frames {max_frames}"
                        ))));
                    }
                    let dur = f.timing().duration_ticks.and_then(|ticks| {
                        let tb = f
                            .timing()
                            .pts
                            .map(Timestamp::base)
                            .unwrap_or_else(|| track.time_base());
                        FrameDuration::new(
                            ticks.saturating_mul(u64::from(tb.numerator())),
                            tb.denominator(),
                        )
                        .ok()
                    });
                    let buf = render_frame_to_pixel_buf(&f, PixelFormat::RGBA8_SRGB, &eff)
                        .map_err(map_engine_err)?;
                    let frame_bytes = check_canvas_limits(
                        buf.width(),
                        buf.height(),
                        buf.format().layout().bytes_per_pixel(),
                        limits,
                    )? as u64;
                    mem.charge(frame_bytes)?;
                    out_frames.push((buf, dur));
                }
                MappedPresentation::Gap { .. } => {
                    return Err(at!(PipeError::Op(
                        "explicit timeline edit gap cannot be silently dropped when materializing video frames"
                            .to_string(),
                    )));
                }
            }
        }
        Ok(())
    };

    for mut pkt in packets.into_iter().filter(|p| p.track() as usize == v_idx) {
        eff.check_stop(zencodecs::engine::Stage::Execute)
            .map_err(map_engine_err)?;
        let pkt_pts = pkt.pts();
        let pkt_discard = pkt.discard();
        loop {
            match dec.send(&mut pkt, pulse) {
                Ok(SendStatus::Accepted) => {
                    tl.record_accepted_packet(pkt_pts, pkt_discard)
                        .map_err(map_engine_err)?;
                    break;
                }
                Ok(SendStatus::ReceivePending) => {
                    while let Ok(Receive::Ready(f)) = dec.receive(pulse) {
                        tl.push_frame(f).map_err(map_engine_err)?;
                        collect_ready(&mut tl, mem)?;
                    }
                }
                Ok(_) => break,
                Err(e) => return Err(at!(PipeError::Op(format!("video decode send failed: {e}")))),
            }
        }
        loop {
            match dec.receive(pulse) {
                Ok(Receive::Ready(f)) => {
                    tl.push_frame(f).map_err(map_engine_err)?;
                    collect_ready(&mut tl, mem)?;
                }
                Ok(Receive::Progress { .. }) => {}
                Ok(Receive::NeedInput | Receive::EndOfStream) => break,
                Ok(_) => {}
                Err(e) => {
                    return Err(at!(PipeError::Op(format!(
                        "video decode receive failed: {e}"
                    ))));
                }
            }
        }
    }
    dec.end_input(pulse)
        .map_err(|e| at!(PipeError::Op(format!("video decode end_input failed: {e}"))))?;
    loop {
        match dec.receive(pulse) {
            Ok(Receive::Ready(f)) => {
                tl.push_frame(f).map_err(map_engine_err)?;
                collect_ready(&mut tl, mem)?;
            }
            Ok(Receive::Progress { .. }) => {}
            Ok(Receive::EndOfStream | Receive::NeedInput) => break,
            Ok(_) => {}
            Err(e) => {
                return Err(at!(PipeError::Op(format!(
                    "video decode drain failed: {e}"
                ))));
            }
        }
    }
    tl.finish().map_err(map_engine_err)?;
    collect_ready(&mut tl, mem)?;
    if out_frames.is_empty() {
        return Err(at!(PipeError::Op(
            "video stream produced zero decoded frames".to_string()
        )));
    }
    Ok((out_frames, tracks, v_idx, report))
}

/// Probe video dimensions and frame count from demux container headers + packet
/// count in O(1) RAM without decoding every frame. Falls back to decoding at most
/// one single poster frame only when the container track header omits coded dims.
#[cfg(feature = "media")]
pub(super) fn probe_video_dims_best_effort(
    engine: &Engine,
    bytes: &[u8],
    run: &Run<'_>,
    _limits: &ResourceLimits,
) -> (u32, u32, Option<u64>) {
    use zencodec::decode::Input;
    use zencodec::source::SourceAccess;
    use zencodec_media::container::DemuxEvent;
    use zencodec_media::registry::DemuxNeeds;
    use zencodec_media::track::TrackKind;
    use zencodecs::media::route::select_demuxer;

    let Ok(mut eff) = engine.resolve_run(run) else {
        return (0, 0, None);
    };
    let mut report = RouteReport::default();
    let Ok(Some((container, _))) = zencodecs::media::probe::probe_container_bytes(
        engine.codecs(),
        bytes,
        &zencodec_media::registry::ProbeLimits::default(),
    ) else {
        return (0, 0, None);
    };
    let Ok((_, demux_factory)) = select_demuxer(engine, &container, &mut eff, &mut report) else {
        return (0, 0, None);
    };
    let total_len = bytes.len() as u64;
    let access = SourceAccess::borrowed(total_len);
    let Ok(offer) = demux_factory.quote(&DemuxNeeds::default(), &access, &eff.resources) else {
        return (0, 0, None);
    };
    let Ok(mut demux) = demux_factory.open(&offer, &eff.resources) else {
        return (0, 0, None);
    };

    let mut offset = 0usize;
    let mut video_track_idx: Option<usize> = None;
    let mut coded_dims: (u32, u32) = (0, 0);
    let mut packet_count: u64 = 0;

    loop {
        let pulse: Option<&dyn zencodec::Pulse> = Some(eff.resources.pulse());
        let slice = if offset <= bytes.len() {
            &bytes[offset..]
        } else {
            &[]
        };
        let Ok(prog) = demux.step(
            Input::new(offset as u64, slice).with_total_len(total_len),
            pulse,
        ) else {
            break;
        };
        if prog.consumed > slice.len() {
            break;
        }
        offset = offset.saturating_add(prog.consumed);
        match prog.event {
            DemuxEvent::Need => {
                if let Some(req) = demux.requested().first().copied() {
                    let target = req.offset().map(|o| o as usize).unwrap_or(offset);
                    if target == offset && offset >= bytes.len() {
                        break;
                    }
                    offset = target.min(bytes.len());
                } else {
                    break;
                }
            }
            DemuxEvent::Headers => {
                for (i, t) in demux.tracks().iter().enumerate() {
                    if t.kind() == TrackKind::Video {
                        video_track_idx = Some(i);
                        if let Some(v) = t.video_info() {
                            coded_dims = (v.coded_width, v.coded_height);
                        }
                        break;
                    }
                }
            }
            DemuxEvent::Packet(p) => {
                if video_track_idx.is_some_and(|vi| p.track() as usize == vi) {
                    packet_count = packet_count.saturating_add(1);
                }
            }
            DemuxEvent::Done => break,
            _ => {}
        }
    }

    let (mut w, mut h) = coded_dims;
    if (w == 0 || h == 0)
        && let Ok(poster) = extract_poster_from_bytes(
            engine,
            bytes,
            DecodeSelection::PresentationIndex {
                track: None,
                index: 0,
            },
            PixelFormat::RGB8_SRGB,
            run,
        )
    {
        w = poster.output.0.width();
        h = poster.output.0.height();
    }
    let frames = if packet_count > 0 {
        Some(packet_count)
    } else {
        None
    };
    (w, h, frames)
}

#[cfg(feature = "media")]
pub(super) fn apply_deferred_video_op(
    buf: &PixelBuf,
    op: &DeferredVideoOp,
    cs: &ColorServices,
    run: &Run<'_>,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
) -> PipeResult<PixelBuf> {
    match op {
        DeferredVideoOp::ColorIngest {
            mode,
            target,
            strict_invalid_icc,
        } => match mode {
            ColorIngestMode::KeepTagged => {
                let sz = (buf.as_view().row_bytes() as u64).saturating_mul(u64::from(buf.height()));
                mem.charge(sz)?;
                Ok(buf.clone())
            }
            ColorIngestMode::Assign => {
                let tgt = target.as_ref().ok_or_else(|| {
                    at!(PipeError::Op(
                        "color_ingest.assign requires target".to_string()
                    ))
                })?;
                let new_fmt = PixelFormat::new(buf.format().layout(), tgt.clone())
                    .map_err(|error| at!(PipeError::Op(error.to_string())))?;
                let raw = clone_pixel_view(buf.as_view(), limits, mem)?
                    .into_vec()
                    .map_err(|e| at!(PipeError::Op(e.to_string())))?;
                PixelBuf::from_bytes(raw, buf.width(), buf.height(), new_fmt)
                    .map_err(|e| at!(PipeError::Op(e.to_string())))
            }
            ColorIngestMode::Convert => {
                let tgt = target.as_ref().ok_or_else(|| {
                    at!(PipeError::Op(
                        "color_ingest.convert requires target".to_string()
                    ))
                })?;
                let new_fmt = PixelFormat::new(buf.format().layout(), tgt.clone())
                    .map_err(|error| at!(PipeError::Op(error.to_string())))?;
                convert_pixel_buf(
                    buf,
                    &new_fmt,
                    cs,
                    *strict_invalid_icc,
                    limits,
                    mem,
                    run.pulse(),
                )
            }
        },
        DeferredVideoOp::ColorSpace(to) => {
            convert_pixel_buf(buf, to, cs, false, limits, mem, run.pulse())
        }
        DeferredVideoOp::ToneMap(render) => apply_tone_map_buf(buf, render, cs, run, limits, mem),
        DeferredVideoOp::Geometry(g) => apply_geometry_buf(buf, g, cs, run, limits, mem),
        DeferredVideoOp::Filter(f) => apply_filter_buf(buf, f, cs, run, limits, mem),
    }
}

#[cfg(feature = "media")]
pub(super) fn apply_deferred_video_ops(
    mut cur: PixelBuf,
    ops: &[DeferredVideoOp],
    cs: &ColorServices,
    run: &Run<'_>,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
) -> PipeResult<PixelBuf> {
    for op in ops {
        let old_sz = (cur.as_view().row_bytes() as u64).saturating_mul(u64::from(cur.height()));
        let next = apply_deferred_video_op(&cur, op, cs, run, limits, mem)?;
        drop(cur);
        mem.release(old_sz);
        cur = next;
    }
    Ok(cur)
}

/// Stream a video container through a deferred unary op chain and into a target video
/// container one presentation frame at a time (O(1) live frame RAM).
#[cfg(feature = "media")]
#[allow(clippy::too_many_arguments)]
pub(super) fn stream_video_ops_to_video(
    engine: &Engine,
    bytes: &[u8],
    ops: &[DeferredVideoOp],
    enc: &EncodeNodeOp,
    container: &ContainerId,
    codec: &MediaCodecId,
    cs: &ColorServices,
    run: &Run<'_>,
    limits: &ResourceLimits,
    mem: &mut LiveMemBudget,
) -> PipeResult<OutputArtifact> {
    use alloc::collections::VecDeque;
    use zencodec::decode::Input;
    use zencodec::source::SourceAccess;
    use zencodec_media::container::DemuxEvent;
    use zencodec_media::registry::{DemuxNeeds, LocalVideoDecoder, VideoDecodeNeeds};
    use zencodec_media::session::{CodecConfig, Receive, SendStatus};
    use zencodec_media::timeline::{TimingEvidence, TrimTreatment};
    use zencodecs::media::route::{select_demuxer, select_video_decoder};
    use zencodecs::media::timeline::{MappedPresentation, TimelineBridge};

    let mut eff = engine.resolve_run(run).map_err(map_engine_err)?;
    eff.check_stop(zencodecs::engine::Stage::Inspect)
        .map_err(map_engine_err)?;
    let mut route_report = RouteReport {
        route: Some(zencodecs::engine::RouteKind::Media),
        ..Default::default()
    };
    let src_container = zencodecs::media::probe::probe_container_bytes(
        engine.codecs(),
        bytes,
        &zencodec_media::registry::ProbeLimits::default(),
    )
    .map_err(map_engine_err)?
    .ok_or_else(|| at!(PipeError::Op("unrecognized video container".to_string())))?
    .0;

    let (demux_id, demux_factory) =
        select_demuxer(engine, &src_container, &mut eff, &mut route_report)
            .map_err(map_engine_err)?;
    let total_len = bytes.len() as u64;
    let access = SourceAccess::borrowed(total_len);
    let offer = demux_factory
        .quote(&DemuxNeeds::default(), &access, &eff.resources)
        .map_err(|e| at!(PipeError::Op(format!("demux quote failed: {e}"))))?;
    eff.admit_workspace(demux_id.as_str(), offer.workspace, &mut route_report)
        .map_err(map_engine_err)?;
    let mut demux = demux_factory
        .open(&offer, &eff.resources)
        .map_err(|e| at!(PipeError::Op(format!("demux open failed: {e}"))))?;

    let mut offset = 0usize;
    let mut tracks = Vec::new();
    let mut packets = Vec::new();
    loop {
        eff.check_stop(zencodecs::engine::Stage::Execute)
            .map_err(map_engine_err)?;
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
            .map_err(|e| at!(PipeError::Op(format!("demux step failed: {e}"))))?;
        if prog.consumed > slice.len() {
            return Err(at!(PipeError::Op(
                "demuxer consumed more bytes than offered".to_string()
            )));
        }
        offset = offset.saturating_add(prog.consumed);
        match prog.event {
            DemuxEvent::Need => {
                if let Some(req) = demux.requested().first().copied() {
                    let target = req.offset().map(|o| o as usize).unwrap_or(offset);
                    if target == offset && offset >= bytes.len() {
                        break;
                    }
                    offset = target.min(bytes.len());
                } else {
                    break;
                }
            }
            DemuxEvent::Headers => tracks = demux.tracks().to_vec(),
            DemuxEvent::Packet(p) => packets.push(p),
            DemuxEvent::Done => break,
            _ => {}
        }
    }

    let v_idx = validate_track_policy(&tracks, &enc.intent.tracks, true).map_err(map_engine_err)?;
    let track = &tracks[v_idx];
    let track_time_base = track.time_base();
    let cfg = CodecConfig::from(track);
    let extent = track
        .video_info()
        .filter(|v| v.coded_width > 0 && v.coded_height > 0)
        .map(|v| (v.coded_width, v.coded_height))
        .unwrap_or((4_096, 4_096));
    let need = VideoDecodeNeeds::new(extent, 16);
    let (_did, dec_factory, dec_plan) =
        select_video_decoder(engine, &cfg, &need, &mut eff, &mut route_report)
            .map_err(map_engine_err)?;
    let pulse_ref: Option<&dyn zencodec::Pulse> = Some(eff.resources.pulse());
    let mut dec = dec_factory
        .open(&dec_plan, &eff.resources)
        .map_err(|e| at!(PipeError::Op(format!("video decoder open failed: {e}"))))?;
    dec.configure(&cfg, pulse_ref).map_err(|e| {
        at!(PipeError::Op(format!(
            "video decoder configure failed: {e}"
        )))
    })?;

    let tl = TimelineBridge::prepare(
        track,
        TimingEvidence::new(
            TrimTreatment::ApplyInPresentation,
            TrimTreatment::ApplyInPresentation,
        ),
        &eff.resources,
    )
    .map_err(map_engine_err)?;

    let video_packets: VecDeque<zencodec_media::packet::Packet> = packets
        .into_iter()
        .filter(|p| p.track() as usize == v_idx)
        .collect();

    struct StreamingVideoFrameIter<'a, 'r> {
        packets: VecDeque<zencodec_media::packet::Packet>,
        dec: Box<LocalVideoDecoder>,
        tl: TimelineBridge,
        ready: VecDeque<MappedPresentation>,
        drained_input: bool,
        finished: bool,
        track_time_base: TimeBase,
        eff: &'a zencodecs::engine::EffectiveRun,
        ops: &'a [DeferredVideoOp],
        cs: &'a ColorServices,
        run: &'a Run<'r>,
        limits: &'a ResourceLimits,
        mem: &'a mut LiveMemBudget,
        prev_yielded_bytes: u64,
    }

    impl Iterator for StreamingVideoFrameIter<'_, '_> {
        type Item = zencodecs::engine::EngineResult<(PixelBuf, FrameDuration)>;

        fn next(&mut self) -> Option<Self::Item> {
            // Release the previous yielded frame's budget (encoder already consumed & dropped it).
            if self.prev_yielded_bytes > 0 {
                self.mem.release(self.prev_yielded_bytes);
                self.prev_yielded_bytes = 0;
            }
            let pulse: Option<&dyn zencodec::Pulse> = Some(self.eff.resources.pulse());
            loop {
                if let Some(item) = self.ready.pop_front() {
                    match item {
                        MappedPresentation::Frame(f) => {
                            let dur = match f.timing().duration_ticks.and_then(|ticks| {
                                let tb = f
                                    .timing()
                                    .pts
                                    .map(Timestamp::base)
                                    .unwrap_or(self.track_time_base);
                                FrameDuration::new(
                                    ticks.saturating_mul(u64::from(tb.numerator())),
                                    tb.denominator(),
                                )
                                .ok()
                            }) {
                                Some(d) => d,
                                None => {
                                    return Some(Err(at!(EngineError::simple(
                                        zencodecs::engine::Stage::Execute,
                                        zencodecs::engine::Failure::InvalidData,
                                        "source video frame is missing explicit duration; refusing to fabricate timing",
                                    ))));
                                }
                            };
                            let rendered = match crate::sources::PlanarStripSource::from_frame(
                                &f, self.eff, 16,
                            )
                            .and_then(|src| {
                                drain_source_to_pixel_buf(
                                    Box::new(src),
                                    self.limits,
                                    self.mem,
                                    self.run.pulse(),
                                )
                            }) {
                                Ok(buf) => buf,
                                Err(e) => {
                                    return Some(Err(pipe_err_to_engine(e)));
                                }
                            };
                            drop(f);
                            let transformed = match apply_deferred_video_ops(
                                rendered,
                                self.ops,
                                self.cs,
                                self.run,
                                self.limits,
                                self.mem,
                            ) {
                                Ok(buf) => buf,
                                Err(e) => return Some(Err(pipe_err_to_engine(e))),
                            };
                            self.prev_yielded_bytes = (transformed.as_view().row_bytes() as u64)
                                .saturating_mul(u64::from(transformed.height()));
                            return Some(Ok((transformed, dur)));
                        }
                        MappedPresentation::Gap { .. } => {
                            return Some(Err(at!(EngineError::simple(
                                zencodecs::engine::Stage::Execute,
                                zencodecs::engine::Failure::UnsupportedEffect,
                                "explicit timeline edit gap cannot be silently dropped during video transform",
                            ))));
                        }
                    }
                }

                if self.finished {
                    return None;
                }

                if let Err(e) = self.eff.check_stop(zencodecs::engine::Stage::Execute) {
                    self.finished = true;
                    return Some(Err(e));
                }

                if let Some(mut pkt) = self.packets.pop_front() {
                    let pkt_pts = pkt.pts();
                    let pkt_discard = pkt.discard();
                    loop {
                        match self.dec.send(&mut pkt, pulse) {
                            Ok(SendStatus::Accepted) => {
                                if let Err(e) = self.tl.record_accepted_packet(pkt_pts, pkt_discard)
                                {
                                    self.finished = true;
                                    return Some(Err(e));
                                }
                                break;
                            }
                            Ok(SendStatus::ReceivePending) => {
                                while let Ok(Receive::Ready(f)) = self.dec.receive(pulse) {
                                    if let Err(e) = self.tl.push_frame(f) {
                                        self.finished = true;
                                        return Some(Err(e));
                                    }
                                    self.ready.extend(self.tl.drain_ready());
                                }
                            }
                            Ok(_) => break,
                            Err(e) => {
                                self.finished = true;
                                return Some(Err(at!(EngineError::simple(
                                    zencodecs::engine::Stage::Execute,
                                    zencodecs::engine::Failure::BackendFailure,
                                    "video decode send failed",
                                )
                                .with_cause(e))));
                            }
                        }
                    }
                    loop {
                        match self.dec.receive(pulse) {
                            Ok(Receive::Ready(f)) => {
                                if let Err(e) = self.tl.push_frame(f) {
                                    self.finished = true;
                                    return Some(Err(e));
                                }
                                self.ready.extend(self.tl.drain_ready());
                            }
                            Ok(Receive::Progress { .. }) => {}
                            Ok(Receive::NeedInput | Receive::EndOfStream) => break,
                            Ok(_) => {}
                            Err(e) => {
                                self.finished = true;
                                return Some(Err(at!(EngineError::simple(
                                    zencodecs::engine::Stage::Execute,
                                    zencodecs::engine::Failure::BackendFailure,
                                    "video decode receive failed",
                                )
                                .with_cause(e))));
                            }
                        }
                    }
                } else if !self.drained_input {
                    self.drained_input = true;
                    if let Err(e) = self.dec.end_input(pulse) {
                        self.finished = true;
                        return Some(Err(at!(EngineError::simple(
                            zencodecs::engine::Stage::Execute,
                            zencodecs::engine::Failure::BackendFailure,
                            "video decode end_input failed",
                        )
                        .with_cause(e))));
                    }
                    loop {
                        match self.dec.receive(pulse) {
                            Ok(Receive::Ready(f)) => {
                                if let Err(e) = self.tl.push_frame(f) {
                                    self.finished = true;
                                    return Some(Err(e));
                                }
                                self.ready.extend(self.tl.drain_ready());
                            }
                            Ok(Receive::Progress { .. }) => {}
                            Ok(Receive::EndOfStream | Receive::NeedInput) => break,
                            Ok(_) => {}
                            Err(e) => {
                                self.finished = true;
                                return Some(Err(at!(EngineError::simple(
                                    zencodecs::engine::Stage::Execute,
                                    zencodecs::engine::Failure::BackendFailure,
                                    "video decode drain failed",
                                )
                                .with_cause(e))));
                            }
                        }
                    }
                    if let Err(e) = self.tl.finish() {
                        self.finished = true;
                        return Some(Err(e));
                    }
                    self.ready.extend(self.tl.drain_ready());
                    self.finished = true;
                }
            }
        }
    }

    impl Drop for StreamingVideoFrameIter<'_, '_> {
        fn drop(&mut self) {
            if self.prev_yielded_bytes > 0 {
                self.mem.release(self.prev_yielded_bytes);
                self.prev_yielded_bytes = 0;
            }
        }
    }

    let iter = StreamingVideoFrameIter {
        packets: video_packets,
        dec,
        tl,
        ready: VecDeque::new(),
        drained_input: false,
        finished: false,
        track_time_base,
        eff: &eff,
        ops,
        cs,
        run,
        limits,
        mem,
        prev_yielded_bytes: 0,
    };

    let (comp, w, h, frame_count) = encode_frame_stream_to_video(
        engine,
        iter,
        track_time_base,
        LoopCount::once(),
        &enc.intent,
        run,
    )
    .map_err(map_engine_err)?;

    Ok(OutputArtifact {
        slot: enc.slot.clone(),
        kind: "video",
        mime: container_mime(container).to_string(),
        bytes: comp.output.as_bytes().to_vec(),
        pixels: None,
        width: w,
        height: h,
        frames: Some(frame_count),
        video_codec: Some(video_codec_token(codec).to_string()),
        report: comp.report,
    })
}

#[cfg(feature = "media")]
pub(super) fn pipe_err_to_engine(e: whereat::At<PipeError>) -> whereat::At<EngineError> {
    let failure = match e.error() {
        PipeError::LimitExceeded(_) => zencodecs::engine::Failure::ResourceLimit,
        PipeError::Stopped(r) => zencodecs::engine::Failure::Stopped(*r),
        _ => zencodecs::engine::Failure::BackendFailure,
    };
    at!(EngineError::simple(
        zencodecs::engine::Stage::Execute,
        failure,
        "streaming video frame pipeline failed",
    )
    .with_cause(e.decompose().0))
}

#[cfg(feature = "media")]
pub(super) fn container_mime(c: &ContainerId) -> &'static str {
    match c {
        ContainerId::Mp4 => "video/mp4",
        ContainerId::Webm => "video/webm",
        ContainerId::Ivf => "video/x-ivf",
        _ => "application/octet-stream",
    }
}

#[cfg(feature = "media")]
pub(super) fn video_codec_token(c: &MediaCodecId) -> &'static str {
    match c {
        MediaCodecId::Av1 => "av1",
        MediaCodecId::Vp8 => "vp8",
        MediaCodecId::Vp9 => "vp9",
        _ => "unknown",
    }
}
