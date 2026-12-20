use super::*;

impl<'io> PreparedJob<'io> {
    /// Inspect pre-execution admission summary.
    #[must_use]
    pub const fn admission(&self) -> &AdmissionReport {
        &self.admission
    }

    /// Execute the prepared canonical DAG and collect all declared output artifacts.
    pub fn run(self) -> PipeResult<JobResult> {
        self.run_with_pulse(SharedPulse::default())
    }

    /// Execute the prepared canonical DAG with cooperative cancellation and deadline
    /// polling (`pulse`) checked before every graph node, before every output encode,
    /// and forwarded into every codec, conversion, and `Coding::Verify` scorer call.
    pub fn run_with_pulse(self, pulse: SharedPulse) -> PipeResult<JobResult> {
        pulse.check().map_err(|r| at!(PipeError::Stopped(r)))?;
        let limits = self.services.effective_limits(&self.engine, &self.job);
        let mut mem = LiveMemBudget::new(&limits);
        let run = self
            .services
            .build_run_with_pulse(&self.engine, &self.job, pulse.clone());
        let cs = self
            .services
            .color_services
            .clone()
            .unwrap_or_else(|| self.engine.color_services().clone());
        let graph: &Graph = self.job.graph();
        let mut values: Vec<NodeValue<'io>> = Vec::with_capacity(graph.nodes().len());
        let warnings = self.admission.warnings.clone();

        for op in graph.nodes() {
            pulse.check().map_err(|r| at!(PipeError::Stopped(r)))?;
            let val = match op {
                ImageOp::Decode(d) => self.exec_decode(d, &run, &limits, &mut mem)?,
                ImageOp::Canvas { size, fill_rgba } => {
                    let pixels = make_solid_canvas(*size, *fill_rgba, &limits, &mut mem)?;
                    NodeValue::Still {
                        pixels,
                        metadata: Metadata::none(),
                        source_format: None,
                        raw_bytes: None,
                    }
                }
                ImageOp::ColorIngest(c) => {
                    let src = &values[c.src.index()];
                    exec_color_ingest(
                        src,
                        c.mode,
                        c.target.as_ref(),
                        c.strict_invalid_icc,
                        &cs,
                        &self.engine,
                        &run,
                        &limits,
                        &mut mem,
                    )?
                }
                ImageOp::ColorSpace(c) => {
                    let src = &values[c.src.index()];
                    exec_color_space(src, &c.to, &cs, &self.engine, &run, &limits, &mut mem)?
                }
                ImageOp::ToneMap(tm) => {
                    let src = &values[tm.src.index()];
                    exec_tone_map(src, &tm.render, &cs, &self.engine, &run, &limits, &mut mem)?
                }
                ImageOp::GainMap(gm) => {
                    let src = &values[gm.src.index()];
                    match gm.action {
                        zencodecs::engine::GainMapAction::BaseOnly => {
                            clone_node_value(src, &mut mem)?
                        }
                        _ => {
                            return Err(at!(PipeError::Op(
                                "gain_map reconstruct/carry requires a decoded gain-map attachment (not available in this runtime path)"
                                    .to_string(),
                            )));
                        }
                    }
                }
                ImageOp::MakeGainMap(_) => {
                    return Err(at!(PipeError::Op(
                        "make_gain_map derivation and container attachment is not yet supported by canonical runtime"
                            .to_string(),
                    )));
                }
                ImageOp::Geometry(g) => {
                    let src_idx = geometry_src(g).index();
                    exec_geometry(
                        &values[src_idx],
                        g,
                        &cs,
                        &self.engine,
                        &run,
                        &limits,
                        &mut mem,
                    )?
                }
                ImageOp::Filter(f) => {
                    let src_idx = filter_src(f).index();
                    exec_filter(
                        &values[src_idx],
                        f,
                        &cs,
                        &self.engine,
                        &run,
                        &limits,
                        &mut mem,
                    )?
                }
                ImageOp::Composite(comp) => {
                    let canvas = &values[comp.canvas.index()];
                    let fg = &values[comp.foreground.index()];
                    exec_composite(canvas, fg, comp, &cs, &self.engine, &run, &limits, &mut mem)?
                }
            };
            values.push(val);
        }

        let mut outputs = Vec::with_capacity(graph.outputs().len());
        for out in graph.outputs() {
            pulse.check().map_err(|r| at!(PipeError::Stopped(r)))?;
            match out {
                OutputOp::Encode(enc) => {
                    let src = &values[enc.src.index()];
                    let artifact = self.exec_encode(src, enc, &cs, &run, &limits, &mut mem)?;
                    outputs.push(artifact);
                }
                OutputOp::Pixels { src, slot, format } => {
                    let mut buf = materialize_first_still(
                        &values[src.index()],
                        &cs,
                        &self.engine,
                        &run,
                        &limits,
                        &mut mem,
                    )?;
                    if let Some(target_fmt) = format
                        && buf.format() != target_fmt
                    {
                        let old_sz = (buf.as_view().row_bytes() as u64)
                            .saturating_mul(u64::from(buf.height()));
                        let converted = convert_pixel_buf(
                            &buf, target_fmt, &cs, false, &limits, &mut mem, &pulse,
                        )?;
                        drop(buf);
                        mem.release(old_sz);
                        buf = converted;
                    }
                    let total_bytes = check_canvas_limits(
                        buf.width(),
                        buf.height(),
                        buf.format().layout().bytes_per_pixel(),
                        &limits,
                    )? as u64;
                    if let Some(max_out) = limits.max_output_bytes
                        && total_bytes > max_out
                    {
                        return Err(at!(PipeError::LimitExceeded(format!(
                            "raw pixel output {total_bytes} B exceeds max_output_bytes {max_out}"
                        ))));
                    }
                    let (w, h) = (buf.width(), buf.height());
                    outputs.push(OutputArtifact {
                        slot: slot.clone(),
                        kind: "pixels",
                        mime: "application/octet-stream".to_string(),
                        bytes: Vec::new(),
                        pixels: Some(buf),
                        width: w,
                        height: h,
                        frames: None,
                        video_codec: None,
                        report: RouteReport::default(),
                    });
                }
            }
        }

        pulse.check().map_err(|r| at!(PipeError::Stopped(r)))?;
        Ok(JobResult { outputs, warnings })
    }

    fn exec_decode(
        &self,
        op: &DecodeNodeOp,
        run: &Run<'_>,
        limits: &ResourceLimits,
        mem: &mut LiveMemBudget,
    ) -> PipeResult<NodeValue<'io>> {
        let binding = self.bindings.inputs.get(&op.slot).ok_or_else(|| {
            at!(PipeError::Op(format!(
                "missing binding for decode slot '{}'",
                op.slot.as_str()
            )))
        })?;
        match binding {
            InputBinding::Pixels(view) => {
                #[cfg(feature = "media")]
                if let Some(sel) = op.select {
                    match sel {
                        DecodeSelection::All => {}
                        DecodeSelection::PresentationIndex {
                            track: None,
                            index: 0,
                        } => {}
                        DecodeSelection::Page(0) => {}
                        _ => {
                            return Err(at!(PipeError::Op(
                                "decode.select requested non-zero or time-based presentation on raw single-frame PixelView input"
                                    .to_string(),
                            )));
                        }
                    }
                }
                #[cfg(not(feature = "media"))]
                if let Some(idx) = op.select_frame
                    && idx > 0
                {
                    return Err(at!(PipeError::Op(format!(
                        "select_frame {idx} exceeds single-frame PixelView input"
                    ))));
                }
                Ok(NodeValue::Still {
                    pixels: clone_pixel_view(view.clone(), limits, mem)?,
                    metadata: Metadata::none(),
                    source_format: None,
                    raw_bytes: None,
                })
            }
            InputBinding::Frames { frames, loops } => {
                if frames.is_empty() {
                    return Err(at!(PipeError::Op(
                        "frame sequence input binding must contain at least one frame".to_string(),
                    )));
                }
                #[cfg(feature = "media")]
                if let Some(sel) = op.select {
                    match sel {
                        DecodeSelection::All => {}
                        DecodeSelection::PresentationIndex { track, index } => {
                            if track.is_some() {
                                return Err(at!(PipeError::Op(
                                    "decode.select track override is not valid on raw frame sequence bindings"
                                        .to_string(),
                                )));
                            }
                            let idx = usize::try_from(index).map_err(|_| {
                                at!(PipeError::Op("presentation_index out of range".to_string()))
                            })?;
                            let (view, _) = frames.get(idx).ok_or_else(|| {
                                at!(PipeError::Op(format!(
                                    "presentation_index {idx} exceeds bound sequence length {}",
                                    frames.len()
                                )))
                            })?;
                            return Ok(NodeValue::Still {
                                pixels: clone_pixel_view(view.clone(), limits, mem)?,
                                metadata: Metadata::none(),
                                source_format: None,
                                raw_bytes: None,
                            });
                        }
                        DecodeSelection::PresentationTime { track, .. } => {
                            if track.is_some() {
                                return Err(at!(PipeError::Op(
                                    "decode.select track override is not valid on raw frame sequence bindings"
                                        .to_string(),
                                )));
                            }
                            let durs: Vec<FrameDuration> = frames.iter().map(|(_, d)| *d).collect();
                            let chosen = select_frame_by_time(&durs, sel)?;
                            return Ok(NodeValue::Still {
                                pixels: clone_pixel_view(frames[chosen].0.clone(), limits, mem)?,
                                metadata: Metadata::none(),
                                source_format: None,
                                raw_bytes: None,
                            });
                        }
                        DecodeSelection::Page(_) => {
                            return Err(at!(PipeError::Op(
                                "page selection is not valid on frame sequence inputs".to_string()
                            )));
                        }
                        _ => {}
                    }
                }
                #[cfg(not(feature = "media"))]
                if let Some(index) = op.select_frame {
                    let idx = usize::try_from(index)
                        .map_err(|_| at!(PipeError::Op("select_frame out of range".to_string())))?;
                    let (view, _) = frames.get(idx).ok_or_else(|| {
                        at!(PipeError::Op(format!(
                            "select_frame {idx} exceeds bound sequence length {}",
                            frames.len()
                        )))
                    })?;
                    return Ok(NodeValue::Still {
                        pixels: clone_pixel_view(view.clone(), limits, mem)?,
                        metadata: Metadata::none(),
                        source_format: None,
                        raw_bytes: None,
                    });
                }
                let mut owned = Vec::with_capacity(frames.len());
                for (v, d) in frames {
                    owned.push((clone_pixel_view(v.clone(), limits, mem)?, Some(*d)));
                }
                Ok(NodeValue::Sequence {
                    frames: owned,
                    loops: *loops,
                    metadata: Metadata::none(),
                    source_format: None,
                    #[cfg(feature = "media")]
                    source_tracks: None,
                    #[cfg(feature = "media")]
                    source_video_track_idx: None,
                })
            }
            InputBinding::Bytes(bytes) => {
                #[cfg(feature = "media")]
                {
                    if let Some((container, _)) = zencodecs::media::probe::probe_container_bytes(
                        self.engine.codecs(),
                        bytes,
                        &zencodec_media::registry::ProbeLimits::default(),
                    )
                    .map_err(map_engine_err)?
                    {
                        let is_still_bmff = container == ContainerId::Mp4
                            && matches!(
                                self.engine.codecs().detect(bytes),
                                Some(ImageFormat::Avif | ImageFormat::Heic)
                            );
                        if !is_still_bmff {
                            if let Some(sel) = op.select {
                                match sel {
                                    DecodeSelection::PresentationIndex { .. }
                                    | DecodeSelection::PresentationTime { .. } => {
                                        let comp = extract_poster_from_bytes(
                                            &self.engine,
                                            bytes,
                                            sel,
                                            PixelFormat::RGB8_SRGB,
                                            run,
                                        )
                                        .map_err(map_engine_err)?;
                                        let poster_bytes = check_canvas_limits(
                                            comp.output.0.width(),
                                            comp.output.0.height(),
                                            comp.output.0.format().layout().bytes_per_pixel(),
                                            limits,
                                        )?
                                            as u64;
                                        mem.charge(poster_bytes)?;
                                        return Ok(NodeValue::Still {
                                            pixels: comp.output.0,
                                            metadata: Metadata::none(),
                                            source_format: None,
                                            raw_bytes: None,
                                        });
                                    }
                                    DecodeSelection::All => {
                                        return Ok(NodeValue::VideoStream {
                                            bytes,
                                            container,
                                            ops: Vec::new(),
                                        });
                                    }
                                    DecodeSelection::Page(_) => {
                                        return Err(at!(PipeError::Op(
                                            "page selection is not valid on video containers"
                                                .to_string(),
                                        )));
                                    }
                                    _ => {
                                        return Ok(NodeValue::VideoStream {
                                            bytes,
                                            container,
                                            ops: Vec::new(),
                                        });
                                    }
                                }
                            }
                            return Ok(NodeValue::VideoStream {
                                bytes,
                                container,
                                ops: Vec::new(),
                            });
                        }
                    }
                }

                // Probe image bytes once so animated images (WebP/GIF/AVIF/APNG) decode ALL frames
                // instead of collapsing to 1 frame via `DecodeNeeds::primary()`!
                let probed = self.engine.probe(bytes, run).map_err(map_engine_err)?;
                if probed.inspection().envelope.kind == MediaKind::Animation {
                    let anim_run = self.services.build_run_with_limits_and_pulse(
                        mem.limits_with_remaining(limits),
                        run.pulse().clone(),
                    );
                    let (frames, loops, metadata, source_format) =
                        decode_encoded_animation(&self.engine, bytes, &anim_run, limits, mem)?;
                    #[cfg(feature = "media")]
                    if let Some(sel) = op.select {
                        match sel {
                            DecodeSelection::All => {}
                            DecodeSelection::PresentationIndex { track, index } => {
                                if track.is_some() {
                                    return Err(at!(PipeError::Op(
                                        "track selection is not valid on animated image inputs"
                                            .to_string(),
                                    )));
                                }
                                let idx = usize::try_from(index).map_err(|_| {
                                    at!(PipeError::Op(
                                        "presentation_index out of range".to_string()
                                    ))
                                })?;
                                let (px, _) = frames.into_iter().nth(idx).ok_or_else(|| {
                                    at!(PipeError::Op(
                                        "presentation_index exceeds animated image frame count"
                                            .to_string(),
                                    ))
                                })?;
                                return Ok(NodeValue::Still {
                                    pixels: px,
                                    metadata,
                                    source_format,
                                    raw_bytes: None,
                                });
                            }
                            DecodeSelection::PresentationTime { track, .. } => {
                                if track.is_some() {
                                    return Err(at!(PipeError::Op(
                                        "track selection is not valid on animated image inputs"
                                            .to_string(),
                                    )));
                                }
                                let durs: Vec<FrameDuration> = frames
                                    .iter()
                                    .map(|(_, d)| {
                                        d.unwrap_or_else(|| FrameDuration::from_millis(1))
                                    })
                                    .collect();
                                let idx = select_frame_by_time(&durs, sel)?;
                                let (px, _) = frames.into_iter().nth(idx).expect("valid idx");
                                return Ok(NodeValue::Still {
                                    pixels: px,
                                    metadata,
                                    source_format,
                                    raw_bytes: None,
                                });
                            }
                            DecodeSelection::Page(_) => {
                                return Err(at!(PipeError::Op(
                                    "page selection is not valid on animated image inputs"
                                        .to_string(),
                                )));
                            }
                            _ => {}
                        }
                    }
                    #[cfg(not(feature = "media"))]
                    if let Some(index) = op.select_frame {
                        let idx = usize::try_from(index).map_err(|_| {
                            at!(PipeError::Op("select_frame out of range".to_string()))
                        })?;
                        let (px, _) = frames.into_iter().nth(idx).ok_or_else(|| {
                            at!(PipeError::Op(
                                "select_frame exceeds animated image frame count".to_string()
                            ))
                        })?;
                        return Ok(NodeValue::Still {
                            pixels: px,
                            metadata,
                            source_format,
                            raw_bytes: None,
                        });
                    }
                    return Ok(NodeValue::Sequence {
                        frames,
                        loops,
                        metadata,
                        source_format,
                        #[cfg(feature = "media")]
                        source_tracks: None,
                        #[cfg(feature = "media")]
                        source_video_track_idx: None,
                    });
                }

                // Still image: validate selection before decoding.
                #[cfg(feature = "media")]
                if let Some(sel) = op.select {
                    match sel {
                        DecodeSelection::All => {}
                        DecodeSelection::PresentationIndex {
                            track: None,
                            index: 0,
                        } => {}
                        DecodeSelection::Page(0) => {}
                        _ => {
                            return Err(at!(PipeError::Op(
                                "decode.select requested non-zero or time-based presentation on still image input"
                                    .to_string(),
                            )));
                        }
                    }
                }
                #[cfg(not(feature = "media"))]
                if let Some(idx) = op.select_frame
                    && idx > 0
                {
                    return Err(at!(PipeError::Op(format!(
                        "select_frame {idx} exceeds still image input"
                    ))));
                }

                let decode_limits = mem.limits_with_remaining(limits);
                let decode_run = self
                    .services
                    .build_run_with_limits_and_pulse(decode_limits, run.pulse().clone());
                let probed_still = self
                    .engine
                    .probe(bytes, &decode_run)
                    .map_err(map_engine_err)?;
                let pw = probed_still.inspection().envelope.width;
                let ph = probed_still.inspection().envelope.height;
                if pw > 0 && ph > 0 {
                    let est_bytes = u64::from(pw)
                        .saturating_mul(u64::from(ph))
                        .saturating_mul(3);
                    mem.check_transient(est_bytes)?;
                }
                let needs = DecodeNeeds::still().with_orientation(op.orientation);
                let comp = self
                    .engine
                    .decode(&needs, bytes, &decode_run)
                    .map_err(map_engine_err)?;
                let decoded = comp.output;
                let source_format = Some(decoded.format());
                let metadata = decoded.metadata();
                let pixels = decoded.into_buffer();
                let decoded_bytes = check_canvas_limits(
                    pixels.width(),
                    pixels.height(),
                    pixels.format().layout().bytes_per_pixel(),
                    limits,
                )? as u64;
                mem.charge(decoded_bytes)?;
                Ok(NodeValue::Still {
                    pixels,
                    metadata,
                    source_format,
                    raw_bytes: Some(bytes),
                })
            }
        }
    }

    fn exec_encode(
        &self,
        src: &NodeValue<'io>,
        enc: &EncodeNodeOp,
        cs: &ColorServices,
        run: &Run<'_>,
        limits: &ResourceLimits,
        mem: &mut LiveMemBudget,
    ) -> PipeResult<OutputArtifact> {
        // Route `Coding::KeepBytes` through `Engine::transcode` so metadata, orientation,
        // routing, and output byte limit gates run identically instead of bypassing checks!
        if enc.intent.coding == Coding::KeepBytes {
            if let NodeValue::Still {
                pixels,
                raw_bytes: Some(raw),
                ..
            } = src
            {
                let comp = self
                    .engine
                    .transcode(&enc.intent, raw, run)
                    .map_err(map_engine_err)?;
                let out_bytes = comp.output.as_bytes().to_vec();
                if let Some(max_out) = limits.max_output_bytes
                    && (out_bytes.len() as u64) > max_out
                {
                    return Err(at!(PipeError::LimitExceeded(format!(
                        "KeepBytes output {} B exceeds max_output_bytes {max_out}",
                        out_bytes.len()
                    ))));
                }
                let fmt = comp.report.output_format.unwrap_or(ImageFormat::Png);
                return Ok(OutputArtifact {
                    slot: enc.slot.clone(),
                    kind: "still",
                    mime: fmt.mime_type().to_string(),
                    bytes: out_bytes,
                    pixels: None,
                    width: pixels.width(),
                    height: pixels.height(),
                    frames: None,
                    video_codec: None,
                    report: comp.report,
                });
            }
            return Err(at!(PipeError::Op(
                "Coding::KeepBytes requires unmodified encoded source bytes".to_string()
            )));
        }

        match (&enc.intent.target, src) {
            #[cfg(feature = "media")]
            (
                TargetFormat::Video { container, codec },
                NodeValue::VideoStream { bytes, ops, .. },
            ) => {
                if ops.is_empty() {
                    let comp = transcode_media_bytes(&self.engine, bytes, &enc.intent, run)
                        .map_err(map_engine_err)?;
                    let out_bytes = comp.output.as_bytes().to_vec();
                    let (w, h, nframes) =
                        probe_video_dims_best_effort(&self.engine, &out_bytes, run, limits);
                    Ok(OutputArtifact {
                        slot: enc.slot.clone(),
                        kind: "video",
                        mime: container_mime(container).to_string(),
                        bytes: out_bytes,
                        pixels: None,
                        width: w,
                        height: h,
                        frames: nframes,
                        video_codec: Some(video_codec_token(codec).to_string()),
                        report: comp.report,
                    })
                } else {
                    stream_video_ops_to_video(
                        &self.engine,
                        bytes,
                        ops,
                        enc,
                        container,
                        codec,
                        cs,
                        run,
                        limits,
                        mem,
                    )
                }
            }
            #[cfg(feature = "media")]
            (
                TargetFormat::Video { container, codec },
                NodeValue::Sequence {
                    frames,
                    loops,
                    source_tracks,
                    source_video_track_idx,
                    ..
                },
            ) => {
                if let Some(tracks) = source_tracks {
                    let wanted = validate_track_policy(tracks, &enc.intent.tracks, true)
                        .map_err(map_engine_err)?;
                    if let Some(materialized) = source_video_track_idx
                        && *materialized != wanted
                    {
                        return Err(at!(PipeError::Op(format!(
                            "TrackPolicy selected video track {wanted}, but upstream geometry/filter materialized track {materialized}"
                        ))));
                    }
                }
                let mut views: Vec<(PixelView<'_>, FrameDuration)> =
                    Vec::with_capacity(frames.len());
                for (b, d_opt) in frames {
                    let dur = d_opt.ok_or_else(|| {
                        at!(PipeError::Op(
                            "source video frame is missing explicit duration; refusing to fabricate timing"
                                .to_string(),
                        ))
                    })?;
                    views.push((b.as_view(), dur));
                }
                let (w, h) = (frames[0].0.width(), frames[0].0.height());
                let count = match enc.intent.sequence {
                    SequencePolicy::FirstPresentation => 1u64,
                    SequencePolicy::Preserve { .. } => frames.len() as u64,
                    _ => frames.len() as u64,
                };
                let comp = encode_frames_to_video(&self.engine, &views, *loops, &enc.intent, run)
                    .map_err(map_engine_err)?;
                Ok(OutputArtifact {
                    slot: enc.slot.clone(),
                    kind: "video",
                    mime: container_mime(container).to_string(),
                    bytes: comp.output.as_bytes().to_vec(),
                    pixels: None,
                    width: w,
                    height: h,
                    frames: Some(count),
                    video_codec: Some(video_codec_token(codec).to_string()),
                    report: comp.report,
                })
            }
            #[cfg(feature = "media")]
            (TargetFormat::Video { container, codec }, NodeValue::Still { pixels, .. }) => {
                let dur = FrameDuration::from_millis(40);
                let views = [(pixels.as_view(), dur)];
                let comp = encode_frames_to_video(
                    &self.engine,
                    &views,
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
                    width: pixels.width(),
                    height: pixels.height(),
                    frames: Some(1),
                    video_codec: Some(video_codec_token(codec).to_string()),
                    report: comp.report,
                })
            }
            #[cfg(feature = "media")]
            (_, NodeValue::VideoStream { bytes, ops, .. }) => {
                // Video -> still (FirstPresentation) or video -> animation (WebP/GIF).
                match enc.intent.sequence {
                    SequencePolicy::FirstPresentation => {
                        let poster = extract_poster_from_bytes(
                            &self.engine,
                            bytes,
                            DecodeSelection::PresentationIndex {
                                track: None,
                                index: 0,
                            },
                            PixelFormat::RGB8_SRGB,
                            run,
                        )
                        .map_err(map_engine_err)?;
                        let mut buf = poster.output.0;
                        if !ops.is_empty() {
                            let sz = (buf.as_view().row_bytes() as u64)
                                .saturating_mul(u64::from(buf.height()));
                            mem.charge(sz)?;
                            buf = apply_deferred_video_ops(buf, ops, cs, run, limits, mem)?;
                        }
                        let comp = self
                            .engine
                            .encode_pixels(&enc.intent, buf.as_view(), &Metadata::none(), None, run)
                            .map_err(map_engine_err)?;
                        let fmt = comp.report.output_format.unwrap_or(ImageFormat::Png);
                        Ok(OutputArtifact {
                            slot: enc.slot.clone(),
                            kind: "still",
                            mime: fmt.mime_type().to_string(),
                            bytes: comp.output.as_bytes().to_vec(),
                            pixels: None,
                            width: buf.width(),
                            height: buf.height(),
                            frames: Some(1),
                            video_codec: None,
                            report: comp.report,
                        })
                    }
                    SequencePolicy::Preserve { .. } | _ => {
                        let (mut frames, tracks, v_idx, report) = decode_all_video_frames(
                            &self.engine,
                            bytes,
                            Some(&enc.intent.tracks),
                            run,
                            limits,
                            mem,
                        )?;
                        let wanted = validate_track_policy(&tracks, &enc.intent.tracks, true)
                            .map_err(map_engine_err)?;
                        if wanted != v_idx {
                            return Err(at!(PipeError::Op(format!(
                                "selected video track {wanted} did not match decoded track {v_idx}"
                            ))));
                        }
                        if !ops.is_empty() {
                            let mut transformed = Vec::with_capacity(frames.len());
                            for (buf, dur) in frames.drain(..) {
                                let out = apply_deferred_video_ops(buf, ops, cs, run, limits, mem)?;
                                transformed.push((out, dur));
                            }
                            frames = transformed;
                        }
                        self.encode_sequence_to_animation(
                            &frames,
                            LoopCount::once(),
                            &Metadata::none(),
                            enc,
                            cs,
                            run,
                            limits,
                            mem,
                            report,
                        )
                    }
                }
            }
            (
                _,
                NodeValue::Sequence {
                    frames,
                    loops,
                    metadata,
                    #[cfg(feature = "media")]
                    source_tracks,
                    #[cfg(feature = "media")]
                    source_video_track_idx,
                    ..
                },
            ) => {
                #[cfg(feature = "media")]
                if let Some(tracks) = source_tracks {
                    let wanted = validate_track_policy(tracks, &enc.intent.tracks, true)
                        .map_err(map_engine_err)?;
                    if let Some(materialized) = source_video_track_idx
                        && *materialized != wanted
                    {
                        return Err(at!(PipeError::Op(format!(
                            "TrackPolicy selected video track {wanted}, but upstream geometry/filter materialized track {materialized}"
                        ))));
                    }
                }
                match enc.intent.sequence {
                    SequencePolicy::FirstPresentation => {
                        let buf = &frames[0].0;
                        let still_run = self.services.build_run_with_limits_and_pulse(
                            mem.limits_with_remaining(limits),
                            run.pulse().clone(),
                        );
                        let comp = self
                            .engine
                            .encode_pixels(&enc.intent, buf.as_view(), metadata, None, &still_run)
                            .map_err(map_engine_err)?;
                        let fmt = comp.report.output_format.unwrap_or(ImageFormat::Png);
                        let out_bytes = comp.output.into_vec();
                        mem.charge(out_bytes.len() as u64)?;
                        Ok(OutputArtifact {
                            slot: enc.slot.clone(),
                            kind: "still",
                            mime: fmt.mime_type().to_string(),
                            bytes: out_bytes,
                            pixels: None,
                            width: buf.width(),
                            height: buf.height(),
                            frames: Some(1),
                            video_codec: None,
                            report: comp.report,
                        })
                    }
                    SequencePolicy::Preserve { .. } | _ => self.encode_sequence_to_animation(
                        frames,
                        *loops,
                        metadata,
                        enc,
                        cs,
                        run,
                        limits,
                        mem,
                        RouteReport::default(),
                    ),
                }
            }
            (
                _,
                NodeValue::Still {
                    pixels,
                    metadata,
                    source_format,
                    ..
                },
            ) => {
                let still_run = self.services.build_run_with_limits_and_pulse(
                    mem.limits_with_remaining(limits),
                    run.pulse().clone(),
                );
                let comp = self
                    .engine
                    .encode_pixels(
                        &enc.intent,
                        pixels.as_view(),
                        metadata,
                        *source_format,
                        &still_run,
                    )
                    .map_err(map_engine_err)?;
                let fmt = comp
                    .report
                    .output_format
                    .or(*source_format)
                    .unwrap_or(ImageFormat::Png);
                let out_bytes = comp.output.into_vec();
                mem.charge(out_bytes.len() as u64)?;
                Ok(OutputArtifact {
                    slot: enc.slot.clone(),
                    kind: "still",
                    mime: fmt.mime_type().to_string(),
                    bytes: out_bytes,
                    pixels: None,
                    width: pixels.width(),
                    height: pixels.height(),
                    frames: None,
                    video_codec: None,
                    report: comp.report,
                })
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn encode_sequence_to_animation(
        &self,
        frames: &[(PixelBuf, Option<FrameDuration>)],
        source_loops: LoopCount,
        metadata: &Metadata,
        enc: &EncodeNodeOp,
        cs: &ColorServices,
        run: &Run<'_>,
        limits: &ResourceLimits,
        mem: &mut LiveMemBudget,
        mut base_report: RouteReport,
    ) -> PipeResult<OutputArtifact> {
        if frames.is_empty() {
            return Err(at!(PipeError::Op(
                "cannot encode empty frame sequence".to_string()
            )));
        }
        let (timing_policy, loop_policy) = match enc.intent.sequence {
            SequencePolicy::Preserve { timing, loops } => (timing, loops),
            SequencePolicy::FirstPresentation => {
                (TimingPolicy::Exact, LoopPolicy::Set(LoopCount::once()))
            }
            _ => (TimingPolicy::Exact, LoopPolicy::Preserve),
        };
        let effective_loops = match loop_policy {
            LoopPolicy::Preserve => source_loops,
            LoopPolicy::Set(explicit) => explicit,
            _ => source_loops,
        };

        let mut durs: Vec<FrameDuration> = Vec::with_capacity(frames.len());
        for (_, d_opt) in frames {
            let d = d_opt.ok_or_else(|| {
                at!(PipeError::Op(
                    "source frame is missing explicit duration; refusing to fabricate timing"
                        .to_string(),
                ))
            })?;
            durs.push(d);
        }

        // Enforce TimingPolicy on millisecond animation container clock (WebP/GIF) BEFORE encoding,
        // identically whether or not the `media` feature is compiled in!
        let ms_clock = TimeBase::new(1, 1000).expect("valid 1/1000 clock");
        #[cfg(feature = "media")]
        let ms_ticks: Vec<u64> = quantize_endpoints(&durs, ms_clock, timing_policy)
            .map_err(map_engine_err)?
            .durations;
        #[cfg(not(feature = "media"))]
        let ms_ticks: Vec<u64> = quantize_endpoints_exact_ms(&durs, ms_clock, timing_policy)?;

        let (w, h) = (frames[0].0.width(), frames[0].0.height());
        let env = zencodecs::engine::MediaEnvelope {
            kind: MediaKind::Animation,
            image_format: None,
            #[cfg(feature = "media")]
            container: None,
            width: w,
            height: h,
            has_alpha: true,
            frame_count: u32::try_from(frames.len()).ok(),
            orientation: Orientation::Identity,
            has_gain_map: false,
            has_non_video_tracks: false,
        };
        let mut eff = self.engine.resolve_run(run).map_err(map_engine_err)?;
        let offers = self
            .engine
            .encode_offers(&enc.intent, &env, run)
            .map_err(map_engine_err)?;
        let offer = offers.first().ok_or_else(|| {
            at!(PipeError::Op(
                "no registered animation encoder for target format".to_string()
            ))
        })?;
        // Admit workspace under Strict/BestEffort + PolicySet just like still & video paths!
        eff.admit_workspace(offer.id().as_str(), offer.workspace(), &mut base_report)
            .map_err(map_engine_err)?;
        let target_fmt = offer.format();
        let entry = self
            .engine
            .codecs()
            .factories::<ImageEncodeRole>(&target_fmt)
            .find(|e| e.id == *offer.id())
            .ok_or_else(|| {
                at!(PipeError::Op(format!(
                    "selected animation encoder '{}' not found in CodecSet",
                    offer.id().as_str()
                )))
            })?;

        let fidelity = match &enc.intent.coding {
            Coding::Auto => None,
            Coding::CalibratedQuality(q) => Some(Fidelity::codec_quality(*q)),
            Coding::QualityProfile { level, dpr } => {
                Some(Fidelity::codec_quality(level.calibrated_quality(*dpr)))
            }
            Coding::AimFor(t) => {
                t.validate().map_err(map_engine_err)?;
                if let Some(ref rev) = t.revision
                    && rev != zencodecs::engine::AIM_SEED_REVISION
                {
                    return Err(map_engine_err(at!(EngineError::simple(
                        zencodecs::engine::Stage::Admit,
                        zencodecs::engine::Failure::UnsupportedEffect,
                        "Coding::AimFor calibration revision does not match pinned target revision",
                    ))));
                }
                let est_q = aim_seed(t);
                base_report.aim_metric = Some(t.metric);
                base_report.aim_target = Some(t.value);
                base_report.aim_revision = Some(zencodecs::engine::AIM_SEED_REVISION.to_string());
                base_report.aim_estimated_quality = Some(est_q);
                Some(Fidelity::codec_quality(est_q))
            }
            Coding::Lossless => Some(Fidelity::Lossless),
            Coding::LosslessOrKeep => Some(Fidelity::codec_quality(
                QualityLevel::Good.calibrated_quality(1.0),
            )),
            Coding::Verify(_) => {
                return Err(at!(PipeError::Op(
                    "Coding::Verify is qualified for still SDR images only, not animations"
                        .to_string(),
                )));
            }
            Coding::KeepBytes | Coding::ExactJpegRoundTrip | _ => {
                return Err(at!(PipeError::Op(
                    "still-only passthrough/JPEG coding mode is not supported on animations"
                        .to_string(),
                )));
            }
        };
        let mut job = match fidelity {
            Some(f) => entry.factory.config().try_fidelity_job(f).map_err(|e| {
                at!(PipeError::Op(format!(
                    "animation encoder refused requested fidelity: {e}"
                )))
            })?,
            None => entry.factory.config().dyn_job(),
        };
        job.set_limits(*eff.resources.limits());
        job.set_pulse(eff.resources.pulse().clone());
        job.set_canvas_size(w, h);
        let loop_u32 = match effective_loops {
            LoopCount::Infinite => Some(0u32),
            LoopCount::Plays(n) => Some(n.get()),
            LoopCount::Unspecified | _ => None,
        };
        job.set_loop_count(loop_u32);
        let filtered_meta =
            zencodecs::filter_metadata(metadata, &enc.intent.metadata.to_zencodec());
        job.set_unfiltered_metadata(filtered_meta);

        let mut anim_enc = job.into_animation_frame_encoder().map_err(|e| {
            at!(PipeError::Op(format!(
                "provider '{}' does not support animated encoding for {target_fmt:?}: {e}",
                offer.id().as_str()
            )))
        })?;

        for ((buf, _), &dur_ms) in frames.iter().zip(ms_ticks.iter()) {
            eff.check_stop(zencodecs::engine::Stage::Execute)
                .map_err(map_engine_err)?;
            let dur = FrameDuration::new(dur_ms, 1000).map_err(|_| {
                at!(PipeError::Op(
                    "quantized animation frame duration invalid".to_string()
                ))
            })?;
            if *buf.format() == PixelFormat::RGBA8_SRGB {
                let _ = anim_enc
                    .push_frame(buf.as_view(), dur, Some(eff.resources.pulse()))
                    .map_err(|e| at!(PipeError::Op(format!("animation push_frame failed: {e}"))))?;
            } else {
                let rgba = convert_pixel_buf(
                    buf,
                    &PixelFormat::RGBA8_SRGB,
                    cs,
                    false,
                    limits,
                    mem,
                    run.pulse(),
                )?;
                let rgba_sz =
                    (rgba.as_view().row_bytes() as u64).saturating_mul(u64::from(rgba.height()));
                let push_res = anim_enc
                    .push_frame(rgba.as_view(), dur, Some(eff.resources.pulse()))
                    .map_err(|e| at!(PipeError::Op(format!("animation push_frame failed: {e}"))));
                drop(rgba);
                mem.release(rgba_sz);
                let _ = push_res?;
            }
        }
        let encoded = anim_enc
            .finish(Some(eff.resources.pulse()))
            .map_err(|e| at!(PipeError::Op(format!("animation finish failed: {e}"))))?;
        let out_bytes = encoded.into_vec();
        if let Some(max_out) = eff.resources.limits().max_output_bytes
            && (out_bytes.len() as u64) > max_out
        {
            return Err(at!(PipeError::LimitExceeded(format!(
                "encoded animation {} B exceeds max_output_bytes {max_out}",
                out_bytes.len()
            ))));
        }
        base_report.encoder = Some(offer.id().clone());
        base_report.output_format = Some(target_fmt);
        Ok(OutputArtifact {
            slot: enc.slot.clone(),
            kind: "animation",
            mime: target_fmt.mime_type().to_string(),
            bytes: out_bytes,
            pixels: None,
            width: w,
            height: h,
            frames: Some(frames.len() as u64),
            video_codec: None,
            report: base_report,
        })
    }
}
