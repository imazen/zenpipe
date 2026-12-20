use super::*;

impl MediaPump {
    /// Prepare a sans-I/O [`MediaPump`] for a container-to-container video transcode.
    ///
    /// Extracts the destination container and video codec directly from `intent.target`
    /// (`TargetFormat::Video { container, codec }`) as the single source of truth, and
    /// validates coding, loop policy, routing, and demuxer workspace upfront.
    pub fn prepare_transcode(
        engine: Engine,
        source_container: ContainerId,
        source_access: &SourceAccess,
        intent: OutputIntent,
        run: &Run<'_>,
    ) -> EngineResult<Self> {
        intent.validate()?;
        let TargetFormat::Video {
            container: target_container,
            codec: target_codec,
        } = intent.target.clone()
        else {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::InvalidRequest,
                "MediaPump::prepare_transcode requires TargetFormat::Video in OutputIntent",
            )));
        };
        validate_container_codec_tuple(&target_container, &target_codec)?;
        validate_video_coding(&intent.coding)?;

        // Validate explicit loop directives upfront so repeating loop targets refuse cleanly.
        let loop_policy = match intent.sequence {
            SequencePolicy::Preserve { loops, .. } => loops,
            SequencePolicy::FirstPresentation => LoopPolicy::Set(LoopCount::once()),
        };
        let _ = normalize_loop_for_target(LoopCount::once(), loop_policy, &target_container)?;

        let mut eff = engine.resolve_run(run)?;
        eff.check_stop(Stage::Prepare)?;
        if let Some(known) = source_access.known_len
            && let Some(max_in) = eff.resources.limits().max_input_bytes
            && known > max_in
        {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::ResourceLimit,
                "media source length exceeds max_input_bytes",
            )));
        }
        if !eff.routing.permits_output_container(&target_container) {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::PolicyRefusal,
                "target output container is denied by Routing",
            )));
        }

        let mut report = RouteReport {
            route: Some(RouteKind::Media),
            output_container: Some(target_container.clone()),
            output_video_codec: Some(target_codec.clone()),
            ..Default::default()
        };

        let (demux_id, demux_factory) =
            select_demuxer(&engine, &source_container, &mut eff, &mut report)?;
        let demux_offer = demux_factory
            .quote(&DemuxNeeds::default(), source_access, &eff.resources)
            .map_err(|e| {
                at!(EngineError::simple(
                    Stage::Prepare,
                    Failure::UnsupportedEffect,
                    "demuxer quote failed",
                )
                .with_cause(e))
            })?;
        eff.admit_workspace(demux_id.as_str(), demux_offer.workspace, &mut report)?;
        let demuxer = demux_factory
            .open(&demux_offer, &eff.resources)
            .map_err(|e| {
                at!(EngineError::simple(
                    Stage::Prepare,
                    Failure::BackendFailure,
                    "demuxer open failed",
                )
                .with_cause(e))
            })?;

        let max_out_cap = {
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
        let staged_pub = if intent.publication == PublicationMode::Verified {
            Some(PublicationBuffer::new(
                PublicationMode::Verified,
                max_out_cap,
                eff.resources.storage().clone(),
            )?)
        } else {
            None
        };

        let pump_id = (NEXT_PUMP_ID.fetch_add(1, Ordering::Relaxed) as u32).max(1);

        Ok(Self {
            pump_id,
            engine,
            effective: eff,
            intent,
            target_container,
            target_codec,
            demuxer,
            video_track_idx: None,
            decoder: None,
            timeline: None,
            encoder: None,
            muxer: None,
            mux_begun: false,
            pending_packet_for_dec: None,
            pending_frames_for_enc: VecDeque::new(),
            frames_accepted: 0,
            pending_packet_for_mux: None,
            pending_tail: Vec::new(),
            pending_tail_offset: 0,
            pending_patches: VecDeque::new(),
            staged_pub,
            verified_payload: None,
            verified_hold: None,
            verified_offset: 0,
            verified_check: None,
            demux_done: false,
            dec_ended: false,
            dec_done: false,
            enc_ended: false,
            enc_done: false,
            mux_finished: false,
            input_buf: Vec::new(),
            input_offset: 0,
            input_total_len: source_access.known_len,
            pending_requests: Vec::new(),
            stalled_at_eof: false,
            next_seq: 1,
            pending_ticket: PendingTicket::None,
            committed_bytes: 0,
            mux_committed_clock: None,
            pending_unknown_end: false,
            faulted: false,
            report,
        })
    }

    /// Borrow the current route report.
    #[must_use]
    pub const fn report(&self) -> &RouteReport {
        &self.report
    }

    /// Configured publication mode for this pump.
    #[must_use]
    pub const fn publication_mode(&self) -> PublicationMode {
        self.intent.publication
    }

    /// Target output container for this pump.
    #[must_use]
    pub const fn target_container(&self) -> &ContainerId {
        &self.target_container
    }

    /// Verification receipt populated only after [`PublicationMode::Verified`] finishes
    /// full structural readback verification (`Headers` -> all `Packet`s -> `Done`).
    #[must_use]
    pub const fn verified_receipt(&self) -> Option<&VerifiedCheck> {
        self.verified_check.as_ref()
    }

    /// Bytes confirmed written externally so far (guaranteed `0` prior to verification
    /// completing under [`PublicationMode::Verified`]).
    #[must_use]
    pub const fn committed_bytes(&self) -> u64 {
        self.committed_bytes
    }

    /// Record an external transport error, fusing the pump so zero further native calls run.
    pub fn fail_transport(&mut self, cause: BoxedError) -> EngineError {
        self.faulted = true;
        self.pending_ticket = PendingTicket::None;
        self.verified_payload = None;
        self.verified_hold = None;
        EngineError::simple(Stage::Execute, Failure::Io, "media transport failed")
            .with_boxed_cause(cause)
            .with_committed_bytes(self.committed_bytes)
            .with_diagnostics(self.report.clone(), self.effective.trace.clone())
    }

    fn alloc_ticket(&mut self) -> EngineResult<IoTicket> {
        let seq = self.next_seq;
        self.next_seq = seq.checked_add(1).ok_or_else(|| {
            at!(EngineError::simple(
                Stage::Execute,
                Failure::ResourceLimit,
                "MediaPump IoTicket sequence exhausted",
            ))
        })?;
        Ok(IoTicket((u64::from(self.pump_id) << 32) | u64::from(seq)))
    }

    fn fail(&mut self, err: At<EngineError>) -> At<EngineError> {
        self.faulted = true;
        self.pending_ticket = PendingTicket::None;
        self.verified_payload = None;
        self.verified_hold = None;
        err
    }

    /// Take ownership of a ready verified payload directly with zero copy (so in-memory drivers
    /// transfer the single staged allocation rather than peaking at 2N bytes).
    pub(super) fn take_ready_verified_payload(&mut self) -> Option<Vec<u8>> {
        if self.verified_check.is_some()
            && self.verified_offset == 0
            && self.pending_ticket == PendingTicket::None
        {
            let bytes = self.verified_payload.take()?;
            self.committed_bytes = self.committed_bytes.saturating_add(bytes.len() as u64);
            self.verified_offset = 0;
            self.verified_hold = None;
            return Some(bytes);
        }
        None
    }

    fn check_output_budget(&self, offered_len: usize) -> EngineResult<()> {
        if let Some(max_out) = self.effective.resources.limits().max_output_bytes {
            let projected = self
                .committed_bytes
                .checked_add(offered_len as u64)
                .ok_or_else(|| {
                    at!(EngineError::simple(
                        Stage::Publish,
                        Failure::ResourceLimit,
                        "media output byte counter overflow",
                    )
                    .with_committed_bytes(self.committed_bytes))
                })?;
            if projected > max_out {
                return Err(at!(EngineError::simple(
                    Stage::Publish,
                    Failure::ResourceLimit,
                    "media output exceeds max_output_bytes",
                )
                .with_committed_bytes(self.committed_bytes)));
            }
        }
        Ok(())
    }

    /// Supply input bytes answering an outstanding [`PumpEvent::NeedInput`] ticket.
    ///
    /// Validates ticket identity, direction, request-offset alignment, `total_len`
    /// consistency, exact `Range` EOF semantics, and exact `max_memory_bytes` /
    /// `max_input_bytes` limits BEFORE mutating any internal state. Any protocol
    /// violation permanently fuses the pump.
    pub fn supply_input(&mut self, ticket: IoTicket, input: Input<'_>) -> EngineResult<usize> {
        if self.faulted {
            return Err(at!(EngineError::simple(
                Stage::Execute,
                Failure::BackendFailure,
                "MediaPump is faulted; no further input accepted",
            )));
        }
        match self.pending_ticket {
            PendingTicket::Input(expected) if expected == ticket => {}
            _ => {
                return Err(self.fail(at!(EngineError::simple(
                    Stage::Execute,
                    Failure::InvalidRequest,
                    "stale or wrong-direction IoTicket passed to supply_input",
                ))));
            }
        }
        if let Err(e) = self.effective.check_stop(Stage::Execute) {
            return Err(self.fail(e));
        }

        // 1. Validate total_len consistency before mutating state.
        if let (Some(known), Some(reported)) = (self.input_total_len, input.total_len)
            && known != reported
        {
            return Err(self.fail(at!(EngineError::simple(
                Stage::Execute,
                Failure::InvalidRequest,
                "conflicting total_len supplied to MediaPump::supply_input",
            ))));
        }
        let effective_total = input.total_len.or(self.input_total_len);
        if let Some(max_in) = self.effective.resources.limits().max_input_bytes {
            let reply_end = input
                .offset
                .checked_add(input.bytes.len() as u64)
                .ok_or_else(|| {
                    self.fail(at!(EngineError::simple(
                        Stage::Execute,
                        Failure::ResourceLimit,
                        "input offset + len overflow",
                    )))
                })?;
            if reply_end > max_in || effective_total.is_some_and(|t| t > max_in) {
                return Err(self.fail(at!(EngineError::simple(
                    Stage::Execute,
                    Failure::ResourceLimit,
                    "media input exceeds max_input_bytes",
                ))));
            }
        }
        if let Some(total) = effective_total {
            let reply_end = input
                .offset
                .checked_add(input.bytes.len() as u64)
                .ok_or_else(|| {
                    self.fail(at!(EngineError::simple(
                        Stage::Execute,
                        Failure::InvalidRequest,
                        "input offset + len overflow",
                    )))
                })?;
            if reply_end > total {
                return Err(self.fail(at!(EngineError::simple(
                    Stage::Execute,
                    Failure::InvalidRequest,
                    "input slice extends past known total_len",
                ))));
            }
        }

        // 2. Validate that input.offset matches one of the outstanding ticketed requests.
        let matching_req = self
            .pending_requests
            .iter()
            .copied()
            .find(|req| match *req {
                InputRequest::AtLeast { offset, .. } => input.offset == offset,
                InputRequest::Range(r) => input.offset == r.offset,
                _ => false,
            });
        let Some(matched) = matching_req else {
            return Err(self.fail(at!(EngineError::simple(
                Stage::Execute,
                Failure::InvalidRequest,
                "supply_input offset did not match any outstanding NeedInput request",
            ))));
        };

        let bytes = input.bytes;
        // Exact positive-length Range requests MUST be fulfilled completely before stepping;
        // a short nonempty (or empty) reply cannot leak a partial window into the demuxer.
        if let InputRequest::Range(r) = matched
            && (bytes.len() as u64) < r.length
        {
            return Err(self.fail(at!(EngineError::simple(
                Stage::Execute,
                Failure::InvalidData,
                "input reply was shorter than requested exact byte Range",
            ))));
        }
        // Honor caller's exact max_memory_bytes with NO arbitrary floor!
        let max_buf = self
            .effective
            .resources
            .limits()
            .max_memory_bytes
            .and_then(|v| usize::try_from(v).ok())
            .unwrap_or(32 * 1024 * 1024);

        let current_end = self
            .input_offset
            .saturating_add(self.input_buf.len() as u64);
        let prev_len = self.input_buf.len();
        let prev_off = self.input_offset;

        if bytes.is_empty() {
            // Empty reply signals EOF at `input.offset`. Exact positive-length Range requests
            // CANNOT be satisfied by EOF!
            if let InputRequest::Range(r) = matched
                && r.length > 0
            {
                return Err(self.fail(at!(EngineError::simple(
                    Stage::Execute,
                    Failure::InvalidData,
                    "media stream reached EOF before satisfying exact Range request",
                ))));
            }
            if self.stalled_at_eof && input.offset == current_end {
                return Err(self.fail(at!(EngineError::simple(
                    Stage::Execute,
                    Failure::InvalidData,
                    "media stream reached EOF before completing container structure",
                ))));
            }
            // All checks passed -> commit state mutations.
            if let Some(t) = effective_total {
                self.input_total_len = Some(t);
            }
            if input.offset != current_end {
                self.input_offset = input.offset;
                self.input_buf.clear();
            }
            if self.input_total_len.is_none() {
                self.input_total_len = Some(
                    self.input_offset
                        .saturating_add(self.input_buf.len() as u64),
                );
            }
            self.stalled_at_eof = true;
        } else if !self.input_buf.is_empty() && input.offset == current_end {
            // Forward-only streaming append without re-reading earlier bytes.
            let next_len = self
                .input_buf
                .len()
                .checked_add(bytes.len())
                .ok_or_else(|| {
                    self.fail(at!(EngineError::simple(
                        Stage::Execute,
                        Failure::ResourceLimit,
                        "MediaPump input staging buffer overflow",
                    )))
                })?;
            if next_len > max_buf {
                return Err(self.fail(at!(EngineError::simple(
                    Stage::Execute,
                    Failure::ResourceLimit,
                    "MediaPump input staging buffer exceeded max_memory_bytes",
                ))));
            }
            if self.input_buf.try_reserve(bytes.len()).is_err() {
                return Err(self.fail(at!(EngineError::simple(
                    Stage::Execute,
                    Failure::ResourceLimit,
                    "MediaPump input staging allocation failed",
                ))));
            }
            if let Some(t) = effective_total {
                self.input_total_len = Some(t);
            }
            self.input_buf.extend_from_slice(bytes);
            self.stalled_at_eof = false;
        } else if !self.input_buf.is_empty()
            && input.offset >= self.input_offset
            && input.offset < current_end
        {
            let overlap = (current_end - input.offset) as usize;
            if bytes.len() <= overlap {
                return Err(self.fail(at!(EngineError::simple(
                    Stage::Execute,
                    Failure::InvalidRequest,
                    "supply_input provided bytes already buffered without advancing stream",
                ))));
            }
            let extra = &bytes[overlap..];
            let next_len = self
                .input_buf
                .len()
                .checked_add(extra.len())
                .ok_or_else(|| {
                    self.fail(at!(EngineError::simple(
                        Stage::Execute,
                        Failure::ResourceLimit,
                        "MediaPump input staging buffer overflow",
                    )))
                })?;
            if next_len > max_buf {
                return Err(self.fail(at!(EngineError::simple(
                    Stage::Execute,
                    Failure::ResourceLimit,
                    "MediaPump input staging buffer exceeded max_memory_bytes",
                ))));
            }
            if self.input_buf.try_reserve(extra.len()).is_err() {
                return Err(self.fail(at!(EngineError::simple(
                    Stage::Execute,
                    Failure::ResourceLimit,
                    "MediaPump input staging allocation failed",
                ))));
            }
            if let Some(t) = effective_total {
                self.input_total_len = Some(t);
            }
            self.input_buf.extend_from_slice(extra);
            self.stalled_at_eof = false;
        } else {
            if bytes.len() > max_buf {
                return Err(self.fail(at!(EngineError::simple(
                    Stage::Execute,
                    Failure::ResourceLimit,
                    "MediaPump input staging chunk exceeded max_memory_bytes",
                ))));
            }
            let mut next_buf = Vec::new();
            if next_buf.try_reserve_exact(bytes.len()).is_err() {
                return Err(self.fail(at!(EngineError::simple(
                    Stage::Execute,
                    Failure::ResourceLimit,
                    "MediaPump input staging allocation failed",
                ))));
            }
            next_buf.extend_from_slice(bytes);
            if let Some(t) = effective_total {
                self.input_total_len = Some(t);
            }
            self.input_offset = input.offset;
            self.input_buf = next_buf;
            self.stalled_at_eof = false;
        }

        if self.input_offset == prev_off && self.input_buf.len() == prev_len && !bytes.is_empty() {
            return Err(self.fail(at!(EngineError::simple(
                Stage::Execute,
                Failure::InvalidRequest,
                "supply_input provided bytes already buffered without advancing stream",
            ))));
        }
        self.pending_requests.clear();
        self.pending_ticket = PendingTicket::None;
        Ok(bytes.len())
    }

    /// Confirm that `bytes` from the outstanding [`PumpEvent::NeedWriter`] offer were written.
    ///
    /// - For [`WriteOffer::Append`], partial positive writes (`1..=offered_len`) are allowed
    ///   and the remaining slice will be re-offered on the next [`Self::advance`]. Passing `0`
    ///   for a non-empty append offer is treated as a protocol/write-zero error and fuses the pump.
    /// - For [`WriteOffer::Patch`], the entire patch (`bytes == offered_len`) must commit
    ///   atomically.
    /// - Any stale, wrong-direction, or out-of-range confirmation permanently fuses the pump.
    pub fn confirm_written(&mut self, ticket: IoTicket, bytes: usize) -> EngineResult<()> {
        if self.faulted {
            return Err(at!(EngineError::simple(
                Stage::Publish,
                Failure::BackendFailure,
                "MediaPump is faulted; no further writes accepted",
            )));
        }
        match self.pending_ticket {
            PendingTicket::WriteMuxAppend {
                ticket: expected,
                offered_len,
            } if expected == ticket => {
                if bytes == 0 && offered_len > 0 {
                    return Err(self.fail(at!(EngineError::simple(
                        Stage::Publish,
                        Failure::Io,
                        "confirm_written reported zero bytes written for non-empty append offer",
                    ))));
                }
                if bytes > offered_len {
                    return Err(self.fail(at!(EngineError::simple(
                        Stage::Publish,
                        Failure::InvalidRequest,
                        "confirm_written byte count exceeded offered write length",
                    ))));
                }
                if let Some(mux) = self.muxer.as_mut() {
                    mux.consume_output(bytes);
                }
                self.committed_bytes = self.committed_bytes.saturating_add(bytes as u64);
                self.pending_ticket = PendingTicket::None;
                Ok(())
            }
            PendingTicket::WriteTailAppend {
                ticket: expected,
                offered_len,
            } if expected == ticket => {
                if bytes == 0 && offered_len > 0 {
                    return Err(self.fail(at!(EngineError::simple(
                        Stage::Publish,
                        Failure::Io,
                        "confirm_written reported zero bytes written for non-empty tail offer",
                    ))));
                }
                if bytes > offered_len {
                    return Err(self.fail(at!(EngineError::simple(
                        Stage::Publish,
                        Failure::InvalidRequest,
                        "confirm_written byte count exceeded offered tail write length",
                    ))));
                }
                self.pending_tail_offset = self.pending_tail_offset.saturating_add(bytes);
                if self.pending_tail_offset >= self.pending_tail.len() {
                    self.pending_tail.clear();
                    self.pending_tail_offset = 0;
                }
                self.committed_bytes = self.committed_bytes.saturating_add(bytes as u64);
                self.pending_ticket = PendingTicket::None;
                Ok(())
            }
            PendingTicket::WriteVerifiedAppend {
                ticket: expected,
                offered_len,
            } if expected == ticket => {
                if bytes == 0 && offered_len > 0 {
                    return Err(self.fail(at!(EngineError::simple(
                        Stage::Publish,
                        Failure::Io,
                        "confirm_written reported zero bytes written for verified payload offer",
                    ))));
                }
                if bytes > offered_len {
                    return Err(self.fail(at!(EngineError::simple(
                        Stage::Publish,
                        Failure::InvalidRequest,
                        "confirm_written byte count exceeded offered verified write length",
                    ))));
                }
                self.verified_offset = self.verified_offset.saturating_add(bytes);
                if self
                    .verified_payload
                    .as_ref()
                    .is_some_and(|p| self.verified_offset >= p.len())
                {
                    self.verified_payload = None;
                    self.verified_hold = None;
                    self.verified_offset = 0;
                }
                self.committed_bytes = self.committed_bytes.saturating_add(bytes as u64);
                self.pending_ticket = PendingTicket::None;
                Ok(())
            }
            PendingTicket::WritePatch {
                ticket: expected,
                offered_len,
            } if expected == ticket => {
                if bytes != offered_len {
                    return Err(self.fail(at!(EngineError::simple(
                        Stage::Publish,
                        Failure::Io,
                        "short patch write is not allowed; full patch must commit atomically",
                    ))));
                }
                let _ = self.pending_patches.pop_front();
                self.pending_ticket = PendingTicket::None;
                Ok(())
            }
            _ => Err(self.fail(at!(EngineError::simple(
                Stage::Publish,
                Failure::InvalidRequest,
                "stale or wrong-direction IoTicket passed to confirm_written",
            )))),
        }
    }

    /// Advance the pump by one downstream-first step.
    ///
    /// Calling `advance()` while a prior [`IoTicket`] is unresolved is a terminal protocol
    /// error that permanently fuses the pump.
    pub fn advance(&mut self) -> EngineResult<PumpEvent<'_>> {
        if self.faulted {
            return Err(at!(EngineError::simple(
                Stage::Execute,
                Failure::BackendFailure,
                "MediaPump is faulted",
            )));
        }
        if self.pending_ticket != PendingTicket::None {
            return Err(self.fail(at!(EngineError::simple(
                Stage::Execute,
                Failure::InvalidRequest,
                "cannot advance MediaPump while an IoTicket is unresolved",
            ))));
        }
        if let Err(e) = self.effective.check_stop(Stage::Execute) {
            return Err(self.fail(e));
        }

        // 1. Downstream-first: drain pending muxer bytes (staging privately under Verified,
        //    or emitting NeedWriter directly under Incremental with end-to-end budget checks).
        if let Some(mux) = self.muxer.as_mut()
            && !mux.pending_output().is_empty()
        {
            if self.intent.publication == PublicationMode::Verified {
                let mut tmp = Vec::new();
                mux.take_output(&mut tmp);
                if let Some(staged) = self.staged_pub.as_mut()
                    && let Err(e) = staged.append(&tmp)
                {
                    return Err(self.fail(e));
                }
                return Ok(PumpEvent::Presented);
            }
            let offered_len = mux.pending_output().len();
            if let Err(e) = self.check_output_budget(offered_len) {
                return Err(self.fail(e));
            }
            let ticket = match self.alloc_ticket() {
                Ok(t) => t,
                Err(e) => return Err(self.fail(e)),
            };
            self.pending_ticket = PendingTicket::WriteMuxAppend {
                ticket,
                offered_len,
            };
            let bytes = self.muxer.as_ref().expect("checked").pending_output();
            return Ok(PumpEvent::NeedWriter {
                ticket,
                write: WriteOffer::Append(bytes),
            });
        }

        // 2. Drain verified post-readback payload (PublicationMode::Verified only).
        if let Some(ref payload) = self.verified_payload
            && self.verified_offset < payload.len()
        {
            let offered_len = payload.len() - self.verified_offset;
            if let Err(e) = self.check_output_budget(offered_len) {
                return Err(self.fail(e));
            }
            let ticket = match self.alloc_ticket() {
                Ok(t) => t,
                Err(e) => return Err(self.fail(e)),
            };
            self.pending_ticket = PendingTicket::WriteVerifiedAppend {
                ticket,
                offered_len,
            };
            let bytes = &self.verified_payload.as_ref().expect("checked")[self.verified_offset..];
            return Ok(PumpEvent::NeedWriter {
                ticket,
                write: WriteOffer::Append(bytes),
            });
        }

        // 3. Drain any queued finish tail bytes (Incremental mode).
        if self.pending_tail_offset < self.pending_tail.len() {
            let offered_len = self.pending_tail.len() - self.pending_tail_offset;
            if let Err(e) = self.check_output_budget(offered_len) {
                return Err(self.fail(e));
            }
            let ticket = match self.alloc_ticket() {
                Ok(t) => t,
                Err(e) => return Err(self.fail(e)),
            };
            self.pending_ticket = PendingTicket::WriteTailAppend {
                ticket,
                offered_len,
            };
            let bytes = &self.pending_tail[self.pending_tail_offset..];
            return Ok(PumpEvent::NeedWriter {
                ticket,
                write: WriteOffer::Append(bytes),
            });
        }

        // 4. Drain any queued finish patches (if any).
        if let Some((offset, patch_bytes)) = self.pending_patches.front() {
            let offset = *offset;
            let offered_len = patch_bytes.len();
            let ticket = match self.alloc_ticket() {
                Ok(t) => t,
                Err(e) => return Err(self.fail(e)),
            };
            self.pending_ticket = PendingTicket::WritePatch {
                ticket,
                offered_len,
            };
            let bytes = self.pending_patches.front().expect("checked").1.as_slice();
            return Ok(PumpEvent::NeedWriter {
                ticket,
                write: WriteOffer::Patch { offset, bytes },
            });
        }

        if self.mux_finished {
            return Ok(PumpEvent::Finished);
        }

        // 5. Push any queued encoded packet into the required BoundedMuxer.
        if self.pending_packet_for_mux.is_some() {
            let pulse: Option<&dyn zencodec::Pulse> = Some(self.effective.resources.pulse());
            if let Some(mux) = self.muxer.as_mut() {
                let Some(bounded) = mux.as_bounded_mut() else {
                    return Err(self.fail(at!(EngineError::simple(
                        Stage::Execute,
                        Failure::UnsupportedEffect,
                        "MediaPump requires a BoundedMuxer for backpressured output admission",
                    ))));
                };
                match bounded.try_write_packet(&mut self.pending_packet_for_mux, pulse) {
                    Ok(PacketWrite::Accepted) => return Ok(PumpEvent::Presented),
                    Ok(PacketWrite::DrainOutput) => {
                        let offered_len = bounded.pending_output().len();
                        if offered_len == 0 {
                            return Err(self.fail(at!(EngineError::simple(
                                Stage::Execute,
                                Failure::BackendFailure,
                                "BoundedMuxer requested DrainOutput with empty pending buffer",
                            ))));
                        }
                        if self.intent.publication == PublicationMode::Verified {
                            let mut tmp = Vec::new();
                            bounded.take_output(&mut tmp);
                            if let Some(staged) = self.staged_pub.as_mut()
                                && let Err(e) = staged.append(&tmp)
                            {
                                return Err(self.fail(e));
                            }
                            return Ok(PumpEvent::Presented);
                        }
                        if let Err(e) = self.check_output_budget(offered_len) {
                            return Err(self.fail(e));
                        }
                        let ticket = match self.alloc_ticket() {
                            Ok(t) => t,
                            Err(e) => return Err(self.fail(e)),
                        };
                        self.pending_ticket = PendingTicket::WriteMuxAppend {
                            ticket,
                            offered_len,
                        };
                        let bytes = self.muxer.as_ref().expect("checked").pending_output();
                        return Ok(PumpEvent::NeedWriter {
                            ticket,
                            write: WriteOffer::Append(bytes),
                        });
                    }
                    Ok(_) => return Ok(PumpEvent::Presented),
                    Err(e) => {
                        return Err(self.fail(at!(EngineError::simple(
                            Stage::Execute,
                            Failure::BackendFailure,
                            "bounded muxer packet write failed",
                        )
                        .with_cause(e))));
                    }
                }
            }
        }

        // 6. Drain encoded packets from the video encoder.
        if !self.enc_done
            && let Some(enc) = self.encoder.as_mut()
        {
            let pulse: Option<&dyn zencodec::Pulse> = Some(self.effective.resources.pulse());
            match enc.receive(pulse) {
                Ok(Receive::Ready(pkt)) => {
                    if let Err(e) = self.ensure_muxer_begun() {
                        return Err(self.fail(e));
                    }
                    self.pending_packet_for_mux = Some(pkt);
                    return Ok(PumpEvent::Presented);
                }
                Ok(Receive::Progress { .. }) => return Ok(PumpEvent::Presented),
                Ok(Receive::EndOfStream) => {
                    self.enc_done = true;
                    return Ok(PumpEvent::Presented);
                }
                Ok(Receive::NeedInput) => {}
                Ok(_) => return Ok(PumpEvent::Presented),
                Err(e) => {
                    return Err(self.fail(at!(EngineError::simple(
                        Stage::Execute,
                        Failure::BackendFailure,
                        "video encoder receive failed",
                    )
                    .with_cause(e))));
                }
            }
        }

        // 7. Feed queued mapped frames to the video encoder (lazy encoder init on first frame).
        if let Some(frame) = self.pending_frames_for_enc.pop_front() {
            let frame = match repack_frame_tight(frame, self.effective.resources.storage()) {
                Ok(f) => f,
                Err(e) => return Err(self.fail(e)),
            };
            if let Err(e) = self.ensure_encoder_opened(&frame) {
                return Err(self.fail(e));
            }
            let pulse: Option<&dyn zencodec::Pulse> = Some(self.effective.resources.pulse());
            let enc = self.encoder.as_mut().expect("opened above");
            match enc.send(&frame, pulse) {
                Ok(SendStatus::Accepted) => return Ok(PumpEvent::Presented),
                Ok(SendStatus::ReceivePending) => {
                    self.pending_frames_for_enc.push_front(frame);
                    return Ok(PumpEvent::Presented);
                }
                Ok(_) => return Ok(PumpEvent::Presented),
                Err(e) => {
                    return Err(self.fail(at!(EngineError::simple(
                        Stage::Execute,
                        Failure::BackendFailure,
                        "video encoder send failed",
                    )
                    .with_cause(e))));
                }
            }
        }

        // 8. If decoder is done and no frames remain, close encoder input or finish muxer.
        if self.dec_done && self.pending_frames_for_enc.is_empty() {
            if let Some(enc) = self.encoder.as_mut() {
                if !self.enc_ended {
                    let pulse: Option<&dyn zencodec::Pulse> =
                        Some(self.effective.resources.pulse());
                    if let Err(e) = enc.end_input(pulse) {
                        return Err(self.fail(at!(EngineError::simple(
                            Stage::Execute,
                            Failure::BackendFailure,
                            "video encoder end_input failed",
                        )
                        .with_cause(e))));
                    }
                    self.enc_ended = true;
                    return Ok(PumpEvent::Presented);
                }
            } else {
                self.enc_done = true;
            }

            if self.enc_done && !self.mux_finished {
                if let Some(mut mux) = self.muxer.take() {
                    let pulse: Option<&dyn zencodec::Pulse> =
                        Some(self.effective.resources.pulse());
                    let mut pre_finish = Vec::new();
                    if !mux.pending_output().is_empty() {
                        mux.take_output(&mut pre_finish);
                    }
                    let finished: MuxFinish = match mux.finish(pulse) {
                        Ok(f) => f,
                        Err(e) => {
                            return Err(self.fail(at!(EngineError::simple(
                                Stage::Publish,
                                Failure::BackendFailure,
                                "muxer finish failed",
                            )
                            .with_cause(e))));
                        }
                    };
                    if self.intent.publication == PublicationMode::Verified {
                        let mut staged = self.staged_pub.take().ok_or_else(|| {
                            self.fail(at!(EngineError::simple(
                                Stage::Verify,
                                Failure::BackendFailure,
                                "missing Verified staging buffer",
                            )))
                        })?;
                        if !pre_finish.is_empty()
                            && let Err(e) = staged.append(&pre_finish)
                        {
                            return Err(self.fail(e));
                        }
                        if !finished.tail.is_empty()
                            && let Err(e) = staged.append(&finished.tail)
                        {
                            return Err(self.fail(e));
                        }
                        for patch in finished.patches {
                            if let Err(e) = staged.apply_patch(patch.offset, &patch.bytes) {
                                return Err(self.fail(e));
                            }
                        }
                        let (published, hold) = match staged.finish_retained(
                            &self.target_container,
                            &self.engine,
                            &mut self.effective,
                            &mut self.report,
                        ) {
                            Ok(p) => p,
                            Err(e) => return Err(self.fail(e)),
                        };
                        self.verified_check = published.verified;
                        self.verified_payload = Some(published.bytes);
                        self.verified_hold = hold;
                        self.verified_offset = 0;
                        self.mux_finished = true;
                        return Ok(PumpEvent::Presented);
                    }
                    if !finished.patches.is_empty() {
                        return Err(self.fail(at!(EngineError::simple(
                            Stage::Publish,
                            Failure::UnsupportedEffect,
                            "muxer emitted seek-back patches in Incremental forward publication mode",
                        ))));
                    }
                    if !pre_finish.is_empty() {
                        pre_finish.extend_from_slice(&finished.tail);
                        self.pending_tail = pre_finish;
                    } else {
                        self.pending_tail = finished.tail;
                    }
                    self.pending_tail_offset = 0;
                    self.mux_finished = true;
                    return Ok(PumpEvent::Presented);
                } else {
                    self.mux_finished = true;
                    return Ok(PumpEvent::Finished);
                }
            }
        }

        // 9. Drain frames from the video decoder into PresentationMap.
        if !self.dec_done
            && let Some(dec) = self.decoder.as_mut()
        {
            let pulse: Option<&dyn zencodec::Pulse> = Some(self.effective.resources.pulse());
            match dec.receive(pulse) {
                Ok(Receive::Ready(frame)) => {
                    if self.timeline.is_some() {
                        let ready: Vec<MappedPresentation> = {
                            let tl = self.timeline.as_mut().expect("checked");
                            if let Err(e) = tl.push_frame(frame) {
                                return Err(self.fail(e));
                            }
                            tl.drain_ready().collect()
                        };
                        for item in ready {
                            match item {
                                MappedPresentation::Frame(f) => {
                                    if let Err(e) = self.enqueue_decoded_frame(f) {
                                        return Err(self.fail(e));
                                    }
                                    if self.dec_done {
                                        break;
                                    }
                                }
                                MappedPresentation::Gap { .. } => {
                                    return Err(self.fail(at!(EngineError::simple(
                                        Stage::Execute,
                                        Failure::UnsupportedEffect,
                                        "explicit timeline edit gap cannot be silently dropped during video transcode",
                                    ))));
                                }
                            }
                        }
                    } else if let Err(e) = self.enqueue_decoded_frame(frame) {
                        return Err(self.fail(e));
                    }
                    return Ok(PumpEvent::Presented);
                }
                Ok(Receive::Progress { .. }) => return Ok(PumpEvent::Presented),
                Ok(Receive::EndOfStream) => {
                    if self.timeline.is_some() {
                        let ready: Vec<MappedPresentation> = {
                            let tl = self.timeline.as_mut().expect("checked");
                            if let Err(e) = tl.finish() {
                                return Err(self.fail(e));
                            }
                            tl.drain_ready().collect()
                        };
                        for item in ready {
                            match item {
                                MappedPresentation::Frame(f) => {
                                    if let Err(e) = self.enqueue_decoded_frame(f) {
                                        return Err(self.fail(e));
                                    }
                                    if self.dec_done {
                                        break;
                                    }
                                }
                                MappedPresentation::Gap { .. } => {
                                    return Err(self.fail(at!(EngineError::simple(
                                        Stage::Execute,
                                        Failure::UnsupportedEffect,
                                        "explicit timeline edit gap cannot be silently dropped during video transcode",
                                    ))));
                                }
                            }
                        }
                    }
                    if self.pending_unknown_end
                        && matches!(
                            self.intent.sequence,
                            SequencePolicy::Preserve {
                                timing: TimingPolicy::QuantizeEndpoints { .. },
                                ..
                            }
                        )
                    {
                        return Err(self.fail(at!(EngineError::simple(
                            Stage::Verify,
                            Failure::UnsupportedEffect,
                            "final video presentation missing duration_ticks; cannot verify endpoint quantization within max_boundary_error",
                        ))));
                    }
                    self.dec_done = true;
                    return Ok(PumpEvent::Presented);
                }
                Ok(Receive::NeedInput) => {}
                Ok(_) => return Ok(PumpEvent::Presented),
                Err(e) => {
                    return Err(self.fail(at!(EngineError::simple(
                        Stage::Execute,
                        Failure::BackendFailure,
                        "video decoder receive failed",
                    )
                    .with_cause(e))));
                }
            }
        }

        // 10. Push pending demuxed packet into the video decoder (recording EVERY accepted packet's
        //     PTS + optional discard ONLY after `SendStatus::Accepted` so retry/failure never
        //     pollutes the queue and hidden/visible same-PTS ambiguity is refused).
        if !self.dec_done
            && let Some(mut pkt) = self.pending_packet_for_dec.take()
            && let Some(dec) = self.decoder.as_mut()
        {
            let pkt_pts = pkt.pts();
            let pkt_discard = pkt.discard();
            let pulse: Option<&dyn zencodec::Pulse> = Some(self.effective.resources.pulse());
            match dec.send(&mut pkt, pulse) {
                Ok(SendStatus::Accepted) => {
                    if let Some(tl) = self.timeline.as_mut()
                        && let Err(e) = tl.record_accepted_packet(pkt_pts, pkt_discard)
                    {
                        return Err(self.fail(e));
                    }
                    return Ok(PumpEvent::Presented);
                }
                Ok(SendStatus::ReceivePending) => {
                    self.pending_packet_for_dec = Some(pkt);
                    return Ok(PumpEvent::Presented);
                }
                Ok(_) => return Ok(PumpEvent::Presented),
                Err(e) => {
                    return Err(self.fail(at!(EngineError::simple(
                        Stage::Execute,
                        Failure::BackendFailure,
                        "video decoder send failed",
                    )
                    .with_cause(e))));
                }
            }
        }

        // 11. If demuxer is done, end decoder input.
        if self.demux_done {
            if !self.dec_done
                && let Some(dec) = self.decoder.as_mut()
            {
                if !self.dec_ended {
                    let pulse: Option<&dyn zencodec::Pulse> =
                        Some(self.effective.resources.pulse());
                    if let Err(e) = dec.end_input(pulse) {
                        return Err(self.fail(at!(EngineError::simple(
                            Stage::Execute,
                            Failure::BackendFailure,
                            "video decoder end_input failed",
                        )
                        .with_cause(e))));
                    }
                    self.dec_ended = true;
                    return Ok(PumpEvent::Presented);
                }
            } else {
                self.dec_done = true;
            }
            return Ok(PumpEvent::Presented);
        }

        // 12. Step the demuxer with currently buffered input bytes.
        let input =
            Input::new(self.input_offset, &self.input_buf).with_total_len_opt(self.input_total_len);
        let pulse: Option<&dyn zencodec::Pulse> = Some(self.effective.resources.pulse());
        let prog = match self.demuxer.step(input, pulse) {
            Ok(p) => p,
            Err(e) => {
                return Err(self.fail(at!(EngineError::simple(
                    Stage::Execute,
                    Failure::InvalidData,
                    "demuxer step failed",
                )
                .with_cause(e))));
            }
        };
        if prog.consumed > self.input_buf.len() {
            return Err(self.fail(at!(EngineError::simple(
                Stage::Execute,
                Failure::BackendFailure,
                "demuxer overconsumed offered input buffer",
            ))));
        }
        if prog.consumed > 0 {
            self.input_buf.drain(..prog.consumed);
            self.input_offset = self.input_offset.saturating_add(prog.consumed as u64);
            self.stalled_at_eof = false;
        }

        match prog.event {
            DemuxEvent::Need => {
                let mut buf_start = self.input_offset;
                let buf_end = self
                    .input_offset
                    .saturating_add(self.input_buf.len() as u64);
                let at_known_eof = self.input_total_len.is_some_and(|t| buf_end >= t);

                // Validate exact Range requests against known EOF upfront: a truncated Range
                // can NEVER be satisfied by EOF!
                if let Some(total) = self.input_total_len {
                    let all_ranges_past_eof = !self.demuxer.requested().is_empty()
                        && self.demuxer.requested().iter().all(|req| match *req {
                            InputRequest::Range(r) => {
                                r.offset.checked_add(r.length).is_none_or(|end| end > total)
                            }
                            _ => false,
                        });
                    if all_ranges_past_eof {
                        return Err(self.fail(at!(EngineError::simple(
                            Stage::Execute,
                            Failure::InvalidData,
                            "demuxer requested exact byte Range extending past known EOF",
                        ))));
                    }
                }

                // Case A: Demuxer consumed bytes and still needs data at `buf_start` that is
                // already satisfied by `self.input_buf` (exact Range NEVER satisfied by EOF alone).
                if prog.consumed > 0
                    && self.demuxer.requested().iter().any(|req| match *req {
                        InputRequest::AtLeast { offset, min_len } => {
                            offset == buf_start && (self.input_buf.len() >= min_len || at_known_eof)
                        }
                        InputRequest::Range(r) => {
                            r.offset == buf_start && (self.input_buf.len() as u64) >= r.length
                        }
                        _ => false,
                    })
                {
                    return Ok(PumpEvent::Presented);
                }

                // Case B: Demuxer requested a forward offset strictly inside our buffered window
                // already satisfied in-memory (exact Range NEVER satisfied by EOF alone).
                if let Some(advance_to) = self.demuxer.requested().iter().find_map(|req| match *req
                {
                    InputRequest::AtLeast { offset, min_len }
                        if offset > buf_start && offset <= buf_end =>
                    {
                        let avail = (buf_end - offset) as usize;
                        if avail >= min_len || at_known_eof {
                            Some(offset)
                        } else {
                            None
                        }
                    }
                    InputRequest::Range(r) if r.offset > buf_start && r.offset <= buf_end => {
                        let avail = buf_end - r.offset;
                        if avail >= r.length {
                            Some(r.offset)
                        } else {
                            None
                        }
                    }
                    _ => None,
                }) {
                    let skip = (advance_to - buf_start) as usize;
                    self.input_buf.drain(..skip);
                    self.input_offset = advance_to;
                    self.stalled_at_eof = false;
                    return Ok(PumpEvent::Presented);
                }

                // Case B2: All requested alternatives start strictly inside `(buf_start..buf_end)`
                // (or beyond) and extend past `buf_end`. Drain the unused prefix up to the
                // earliest requested offset so Case C can ask solely for the missing suffix.
                let min_inside = self
                    .demuxer
                    .requested()
                    .iter()
                    .filter_map(|req| req.offset())
                    .min();
                if let Some(min_off) = min_inside
                    && min_off > buf_start
                    && min_off < buf_end
                    && self
                        .demuxer
                        .requested()
                        .iter()
                        .all(|req| req.offset().is_some_and(|o| o >= min_off))
                {
                    let skip = (min_off - buf_start) as usize;
                    self.input_buf.drain(..skip);
                    self.input_offset = min_off;
                    buf_start = min_off;
                    self.stalled_at_eof = false;
                }

                let ticket = match self.alloc_ticket() {
                    Ok(t) => t,
                    Err(e) => return Err(self.fail(e)),
                };
                self.pending_ticket = PendingTicket::Input(ticket);
                self.pending_requests.clear();
                for &req in self.demuxer.requested() {
                    // Case C: Request starts at `buf_start` and needs more bytes past `buf_end`.
                    // Normalize to the missing suffix at `buf_end` while PRESERVING exact
                    // `InputRequest::Range` semantics (never downgrading `Range` to `AtLeast`).
                    let normalized = match req {
                        InputRequest::AtLeast { offset, min_len }
                            if !self.input_buf.is_empty() && offset == buf_start =>
                        {
                            let want_end = offset
                                .saturating_add(min_len as u64)
                                .max(buf_end.saturating_add(1));
                            let extra = usize::try_from(want_end - buf_end).unwrap_or(1).max(1);
                            InputRequest::at_least(buf_end, extra)
                        }
                        InputRequest::Range(r)
                            if !self.input_buf.is_empty() && r.offset == buf_start =>
                        {
                            let want_end = r
                                .offset
                                .saturating_add(r.length)
                                .max(buf_end.saturating_add(1));
                            let missing = want_end - buf_end;
                            InputRequest::range(buf_end, missing)
                        }
                        // Case D: Random seek outside current window (backward or past `buf_end`).
                        other => other,
                    };
                    self.pending_requests.push(normalized);
                }
                if self.pending_requests.is_empty() {
                    self.pending_requests
                        .push(InputRequest::at_least(buf_end, 1));
                }
                Ok(PumpEvent::NeedInput {
                    ticket,
                    requests: &self.pending_requests,
                })
            }
            DemuxEvent::Headers => {
                if let Err(e) = self.on_demux_headers() {
                    return Err(self.fail(e));
                }
                Ok(PumpEvent::Presented)
            }
            DemuxEvent::Packet(pkt) => {
                if Some(pkt.track() as usize) == self.video_track_idx {
                    self.pending_packet_for_dec = Some(pkt);
                }
                Ok(PumpEvent::Presented)
            }
            DemuxEvent::ConfigChanged { track, .. } => {
                if Some(track as usize) == self.video_track_idx
                    && let Some(t) = self.demuxer.tracks().get(track as usize)
                    && let Some(dec) = self.decoder.as_mut()
                {
                    let cfg = CodecConfig::from(t);
                    let pulse: Option<&dyn zencodec::Pulse> =
                        Some(self.effective.resources.pulse());
                    if let Err(e) = dec.configure(&cfg, pulse) {
                        return Err(self.fail(at!(EngineError::simple(
                            Stage::Execute,
                            Failure::BackendFailure,
                            "decoder reconfigure on ConfigChanged failed",
                        )
                        .with_cause(e))));
                    }
                }
                Ok(PumpEvent::Presented)
            }
            DemuxEvent::Seeked(_) => Ok(PumpEvent::Presented),
            DemuxEvent::Done => {
                self.demux_done = true;
                Ok(PumpEvent::Presented)
            }
            _ => Ok(PumpEvent::Presented),
        }
    }

    fn enqueue_decoded_frame(&mut self, frame: Frame) -> EngineResult<()> {
        if let Some(max_frames) = self.effective.resources.limits().max_frames
            && self.frames_accepted >= u64::from(max_frames)
        {
            return Err(at!(EngineError::simple(
                Stage::Execute,
                Failure::ResourceLimit,
                "video stream frame count exceeded max_frames",
            )));
        }
        // Enforce QuantizeEndpoints { max_boundary_error } against the ACTUAL committed encoder
        // and container output clocks (opening encoder + muxer first so no fallback clock is used)
        // on BOTH start AND end endpoints; track missing final durations so an unknown end endpoint
        // at EOF is refused rather than silently accepted.
        if let SequencePolicy::Preserve {
            timing: TimingPolicy::QuantizeEndpoints { max_boundary_error },
            ..
        } = self.intent.sequence
        {
            self.ensure_encoder_opened(&frame)?;
            self.ensure_muxer_begun()?;
            let enc_clock = self
                .encoder
                .as_ref()
                .and_then(|e| e.output_config().map(|c| c.time_base))
                .ok_or_else(|| {
                    at!(EngineError::simple(
                        Stage::Verify,
                        Failure::BackendFailure,
                        "video encoder did not commit an output time_base for quantization verification",
                    ))
                })?;
            let pts = frame.timing().pts.ok_or_else(|| {
                at!(EngineError::simple(
                    Stage::Verify,
                    Failure::UnsupportedEffect,
                    "video presentation missing timestamp cannot satisfy QuantizeEndpoints bound",
                ))
            })?;
            // Require a proven committed output scale from the selected muxer (either via
            // Exact timing support or a known built-in muxer's scale rule); never assume a scale
            // for an unknown third-party routed muxer!
            let mux_clock = self.mux_committed_clock.ok_or_else(|| {
                at!(EngineError::simple(
                    Stage::Verify,
                    Failure::UnsupportedEffect,
                    "selected muxer does not commit a known output timestamp scale to verify QuantizeEndpoints",
                ))
            })?;
            check_endpoint_quantization(
                i128::from(pts.ticks()),
                pts.base(),
                enc_clock,
                max_boundary_error,
            )?;
            if mux_clock != enc_clock {
                check_endpoint_quantization(
                    i128::from(pts.ticks()),
                    pts.base(),
                    mux_clock,
                    max_boundary_error,
                )?;
            }
            if let Some(dur_ticks) = frame.timing().duration_ticks {
                let end_ticks = i128::from(pts.ticks())
                    .checked_add(i128::from(dur_ticks))
                    .ok_or_else(|| {
                        at!(EngineError::simple(
                            Stage::Verify,
                            Failure::ResourceLimit,
                            "presentation end timestamp overflow",
                        ))
                    })?;
                check_endpoint_quantization(end_ticks, pts.base(), enc_clock, max_boundary_error)?;
                if mux_clock != enc_clock {
                    check_endpoint_quantization(
                        end_ticks,
                        pts.base(),
                        mux_clock,
                        max_boundary_error,
                    )?;
                }
                self.pending_unknown_end = false;
            } else {
                // Interior frame's end endpoint will be resolved by the next frame's checked PTS;
                // if this turns out to be the final frame at EOF, `pending_unknown_end` causes refusal.
                self.pending_unknown_end = true;
            }
        }
        self.frames_accepted = self.frames_accepted.saturating_add(1);
        self.pending_frames_for_enc.push_back(frame);
        if matches!(self.intent.sequence, SequencePolicy::FirstPresentation) {
            self.dec_done = true;
            self.demux_done = true;
            self.pending_packet_for_dec = None;
        }
        Ok(())
    }

    fn on_demux_headers(&mut self) -> EngineResult<()> {
        let tracks = self.demuxer.tracks().to_vec();
        // MediaPump builds a single output video track; never silently drop audio/side tracks!
        let v_idx = validate_track_policy(&tracks, &self.intent.tracks, true)?;
        self.video_track_idx = Some(v_idx);
        let track = &tracks[v_idx];
        let cfg = CodecConfig::from(track);
        let max_w = self.effective.resources.limits().max_width.unwrap_or(4_096);
        let max_h = self
            .effective
            .resources
            .limits()
            .max_height
            .unwrap_or(4_096);
        let extent = track
            .video_info()
            .filter(|v| v.coded_width > 0 && v.coded_height > 0)
            .map(|v| (v.coded_width, v.coded_height))
            .unwrap_or((max_w.min(4_096), max_h.min(4_096)));
        let need = VideoDecodeNeeds::new(extent, 16);

        let (_id, factory, plan) = select_video_decoder(
            &self.engine,
            &cfg,
            &need,
            &mut self.effective,
            &mut self.report,
        )?;
        let mut dec = factory
            .open(&plan, &self.effective.resources)
            .map_err(|e| {
                at!(EngineError::simple(
                    Stage::Prepare,
                    Failure::BackendFailure,
                    "video decoder open failed",
                )
                .with_cause(e))
            })?;
        let pulse: Option<&dyn zencodec::Pulse> = Some(self.effective.resources.pulse());
        dec.configure(&cfg, pulse).map_err(|e| {
            at!(EngineError::simple(
                Stage::Prepare,
                Failure::BackendFailure,
                "video decoder initial configure failed",
            )
            .with_cause(e))
        })?;
        self.decoder = Some(dec);

        let evidence = TimingEvidence::new(
            TrimTreatment::ApplyInPresentation,
            TrimTreatment::ApplyInPresentation,
        );
        self.timeline = Some(TimelineBridge::prepare(
            track,
            evidence,
            &self.effective.resources,
        )?);
        Ok(())
    }

    fn ensure_encoder_opened(&mut self, sample_frame: &Frame) -> EngineResult<()> {
        if self.encoder.is_some() {
            return Ok(());
        }
        let interp = Arc::clone(sample_frame.interpretation());
        let clock = sample_frame
            .timing()
            .pts
            .map(Timestamp::base)
            .unwrap_or_else(|| TimeBase::new(1, 1000).expect("valid 1/1000 clock"));
        let mut need = VideoEncodeNeeds::new(self.target_codec.clone(), interp, clock, 16);
        if let Some(fid) = video_fidelity_from_coding(&self.intent.coding, &mut self.report)? {
            need = need.with_fidelity(fid);
        }
        let (_id, factory, plan) =
            select_video_encoder(&self.engine, &need, &mut self.effective, &mut self.report)?;
        let enc = factory
            .open(&plan, &self.effective.resources)
            .map_err(|e| {
                at!(EngineError::simple(
                    Stage::Prepare,
                    Failure::BackendFailure,
                    "video encoder open failed",
                )
                .with_cause(e))
            })?;
        self.encoder = Some(enc);
        Ok(())
    }

    fn ensure_muxer_begun(&mut self) -> EngineResult<()> {
        if self.mux_begun {
            return Ok(());
        }
        let enc = self.encoder.as_ref().ok_or_else(|| {
            at!(EngineError::simple(
                Stage::Prepare,
                Failure::BackendFailure,
                "encoder not initialized before mux begin",
            ))
        })?;
        let out_cfg = enc.output_config().ok_or_else(|| {
            at!(EngineError::simple(
                Stage::Prepare,
                Failure::BackendFailure,
                "encoder did not report output_config before first packet",
            ))
        })?;

        let mut tb = TrackInfo::video(
            0,
            out_cfg.codec.clone(),
            out_cfg.time_base,
            out_cfg
                .video
                .clone()
                .unwrap_or_else(|| VideoTrackInfo::new(64, 64)),
        );
        if let Some(priv_bytes) = &out_cfg.private {
            tb = tb.with_codec_private(Arc::clone(priv_bytes));
        }
        let track_info = tb.build().map_err(|e| {
            at!(EngineError::simple(
                Stage::Prepare,
                Failure::InvalidData,
                "failed to construct output TrackInfo",
            )
            .with_cause(e))
        })?;

        let tracks: Arc<[TrackInfo]> = Arc::from(vec![track_info]);
        let hint = match self.intent.publication {
            PublicationMode::Incremental => MuxHint::forward_only(),
            PublicationMode::Verified => MuxHint::default(),
        };
        // Bind `mux_committed_clock` directly to the plan ACTUALLY opened and begun:
        // - For `TimingPolicy::Exact`: select & begin with `MediaTimingPolicy::Exact`.
        // - For `TimingPolicy::QuantizeEndpoints`: try `MediaTimingPolicy::Exact` FIRST and,
        //   if admitted, actually OPEN and `begin_exact_timing` on that exact plan! Only fall
        //   back to `BestEffort` when `Exact` is declined, and only assign a committed clock
        //   when concrete factory pointer identity proves a built-in muxer's known scale rule.
        let (mux_factory, mux_plan, opened_exact) = match self.intent.sequence {
            SequencePolicy::Preserve {
                timing: TimingPolicy::Exact,
                ..
            } => {
                let (_id, f, p) = select_muxer(
                    &self.engine,
                    &self.target_container,
                    Arc::clone(&tracks),
                    self.intent.publication,
                    MediaTimingPolicy::Exact,
                    &mut self.effective,
                    &mut self.report,
                )?;
                (f, p, true)
            }
            SequencePolicy::Preserve {
                timing: TimingPolicy::QuantizeEndpoints { .. },
                ..
            } => {
                if let Ok((_id, f, p)) = select_muxer(
                    &self.engine,
                    &self.target_container,
                    Arc::clone(&tracks),
                    self.intent.publication,
                    MediaTimingPolicy::Exact,
                    &mut self.effective,
                    &mut self.report,
                ) {
                    (f, p, true)
                } else {
                    let (_id, f, p) = select_muxer(
                        &self.engine,
                        &self.target_container,
                        Arc::clone(&tracks),
                        self.intent.publication,
                        MediaTimingPolicy::BestEffort,
                        &mut self.effective,
                        &mut self.report,
                    )?;
                    (f, p, false)
                }
            }
            _ => {
                let (_id, f, p) = select_muxer(
                    &self.engine,
                    &self.target_container,
                    Arc::clone(&tracks),
                    self.intent.publication,
                    MediaTimingPolicy::BestEffort,
                    &mut self.effective,
                    &mut self.report,
                )?;
                (f, p, false)
            }
        };
        self.mux_committed_clock = if opened_exact {
            Some(out_cfg.time_base)
        } else if self.target_container == ContainerId::Webm
            && crate::bundles::is_builtin_webm_mux(&mux_factory)
        {
            Some(webm_effective_clock(out_cfg.time_base))
        } else if self.target_container == ContainerId::Ivf
            && crate::bundles::is_builtin_ivf_mux(&mux_factory)
        {
            Some(out_cfg.time_base)
        } else {
            None
        };
        let mut mux = mux_factory
            .open(&mux_plan, &self.effective.resources)
            .map_err(|e| {
                at!(EngineError::simple(
                    Stage::Prepare,
                    Failure::BackendFailure,
                    "muxer open failed",
                )
                .with_cause(e))
            })?;
        if mux.as_bounded_mut().is_none() {
            return Err(at!(EngineError::simple(
                Stage::Prepare,
                Failure::UnsupportedEffect,
                "MediaPump requires a BoundedMuxer for backpressured output admission",
            )));
        }
        if opened_exact {
            mux.begin_exact_timing(&tracks, hint)
        } else {
            mux.begin(&tracks, hint)
        }
        .map_err(|e| {
            at!(EngineError::simple(
                Stage::Prepare,
                Failure::BackendFailure,
                "muxer begin failed",
            )
            .with_cause(e))
        })?;
        self.muxer = Some(mux);
        self.mux_begun = true;
        Ok(())
    }
}
