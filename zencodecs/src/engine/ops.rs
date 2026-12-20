use super::*;

impl Engine {
    /// Construct an immutable [`Engine`] from a registration-only [`CodecSet`].
    ///
    /// Rejects any [`CodecSet`] carrying pre-stamped operation defaults (`limits`,
    /// `pulse`, `decode_policy`, or `encode_policy`) so execution defaults always
    /// originate from one authoritative composition root.
    pub fn new(codecs: CodecSet) -> EngineResult<Self> {
        if codecs.has_operation_defaults() {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::InvalidRequest,
                "Engine::new requires a registration-only CodecSet without pre-stamped operation defaults",
            )));
        }
        Ok(Self {
            engine_id: NEXT_ENGINE_ID.fetch_add(1, Ordering::Relaxed),
            codecs,
            routing: Routing::unrestricted(),
            limits: default_engine_limits(),
            storage_max_bytes: 256 * 1024 * 1024,
            storage_max_objects: 1_024,
            color_services: ColorServices::default(),
            scorers: BTreeMap::new(),
        })
    }

    /// Borrow the underlying immutable [`CodecSet`].
    #[must_use]
    pub const fn codecs(&self) -> &CodecSet {
        &self.codecs
    }

    /// Borrow the engine's ceiling [`Routing`].
    #[must_use]
    pub const fn routing(&self) -> &Routing {
        &self.routing
    }

    /// Borrow the engine's ceiling [`ResourceLimits`].
    #[must_use]
    pub const fn limits(&self) -> &ResourceLimits {
        &self.limits
    }

    /// Borrow the engine's default [`ColorServices`].
    #[must_use]
    pub const fn color_services(&self) -> &ColorServices {
        &self.color_services
    }

    /// Iterate over all registered score-only [`MetricScorer`] bindings in deterministic [`Metric`] order.
    pub fn registered_metric_scorers(&self) -> impl Iterator<Item = RegisteredMetricInfo<'_>> {
        self.scorers
            .iter()
            .map(|(&metric, reg)| RegisteredMetricInfo {
                metric,
                scorer: &reg.scorer,
                max_attempts: reg.max_attempts,
            })
    }

    /// Look up the registered score-only [`MetricScorer`] binding for `metric`.
    #[must_use]
    pub fn metric_scorer(&self, metric: Metric) -> Option<RegisteredMetricInfo<'_>> {
        self.scorers.get(&metric).map(|reg| RegisteredMetricInfo {
            metric,
            scorer: &reg.scorer,
            max_attempts: reg.max_attempts,
        })
    }

    /// Set the engine's trusted ceiling [`Routing`].
    #[must_use]
    pub fn with_routing(mut self, ceiling: Routing) -> Self {
        self.routing = ceiling;
        self
    }

    /// Set the engine's ceiling [`ResourceLimits`].
    pub fn with_limits(mut self, limits: ResourceLimits) -> EngineResult<Self> {
        self.limits = limits;
        Ok(self)
    }

    /// Set the engine's managed storage budget ceiling.
    pub fn with_storage_limits(
        mut self,
        max_bytes: usize,
        max_objects: usize,
    ) -> EngineResult<Self> {
        if max_bytes == 0 || max_objects == 0 {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::InvalidRequest,
                "storage ceiling bytes and objects must be non-zero",
            )));
        }
        self.storage_max_bytes = max_bytes;
        self.storage_max_objects = max_objects;
        Ok(self)
    }

    /// Bind default [`ColorServices`] (CMS backend and/or tone mapper).
    #[must_use]
    pub fn with_color_services(mut self, services: ColorServices) -> Self {
        self.color_services = services;
        self
    }

    /// Register a score-only scalar [`MetricScorer`] for [`Coding::Verify`] with a finite attempt cap.
    ///
    /// Rejects duplicate bindings for the same [`Metric`].
    pub fn with_metric_scorer(
        mut self,
        scorer: Arc<dyn MetricScorer>,
        max_attempts: NonZeroU32,
    ) -> EngineResult<Self> {
        let metric = scorer.metric();
        if self.scorers.contains_key(&metric) {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::InvalidRequest,
                "duplicate MetricScorer registration for the same Metric",
            )));
        }
        self.scorers.insert(
            metric,
            RegisteredScorer {
                scorer,
                max_attempts,
            },
        );
        Ok(self)
    }

    /// Resolve and freeze an [`EffectiveRun`] by intersecting `run` under `self`'s ceilings.
    pub fn resolve_run(&self, run: &Run<'_>) -> EngineResult<EffectiveRun> {
        let routing = match run.routing {
            Some(child) => self
                .routing
                .merge(child)
                .map_err(|e| at!(EngineError::from(e)))?,
            None => self.routing.clone(),
        };

        let limits = match &run.limits {
            Some(req) => intersect_limits(&self.limits, req),
            None => self.limits,
        };

        let storage = match &run.storage {
            Some(s) => {
                if s.max_bytes() > self.storage_max_bytes
                    || s.max_objects() > self.storage_max_objects
                {
                    return Err(at!(EngineError::simple(
                        Stage::Admit,
                        Failure::ResourceLimit,
                        "caller StorageBudget exceeds Engine storage ceiling",
                    )));
                }
                s.clone()
            }
            None => StorageBudget::new(self.storage_max_bytes, self.storage_max_objects),
        };

        let resources = JobResources::new(limits, storage, run.pulse.clone());

        let color_services = match &run.color_services {
            Some(req) => req
                .resolve_against(&self.color_services)
                .freeze_or_strict(None),
            None => self.color_services.freeze_or_strict(None),
        };
        if let CmsChoice::Use(binding) = color_services.cms_choice()
            && let Ok(rid) = RegistrationId::new(binding.id())
            && !routing.permits_provider(&RuleKey::Cms, &rid)
        {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::PolicyRefusal,
                "configured CMS backend is denied by Routing",
            )));
        }

        let trace = if run.max_trace_events > 0 {
            Some(SelectionTrace::with_limit(run.max_trace_events))
        } else {
            None
        };

        Ok(EffectiveRun {
            routing,
            resources,
            color_services,
            workspace_policy: run.workspace_policy,
            policy: run.policy,
            admitted_workspace_bytes: 0,
            trace,
        })
    }

    /// Probe an input byte slice once under the engine's resource limits and registered detectors.
    pub fn probe<'io>(&self, bytes: &'io [u8], run: &Run<'_>) -> EngineResult<ProbedInput<'io>> {
        let mut eff = self.resolve_run(run)?;
        eff.check_stop(Stage::Inspect)?;
        if let Some(max_in) = eff.resources.limits().max_input_bytes
            && (bytes.len() as u64) > max_in
        {
            return Err(at!(EngineError::simple(
                Stage::Inspect,
                Failure::ResourceLimit,
                "input byte length exceeds max_input_bytes",
            )));
        }

        // 1. Check registered media containers first when `media` is enabled, distinguishing
        //    actual video MP4/WebM/IVF from still AVIF/HEIC (BMFF disambiguation).
        #[cfg(feature = "media")]
        {
            let media_probe = crate::media::probe::probe_container_bytes(
                &self.codecs,
                bytes,
                &zencodec_media::registry::ProbeLimits::default(),
            )?;
            if let Some((container, probed_by)) = media_probe {
                // Distinguish AVIF/HEIC still containers from MP4 video tracks:
                // if image detection identifies Avif/Heic and container is Mp4, check ftyp brand!
                let is_still_bmff = container == ContainerId::Mp4
                    && matches!(
                        self.codecs.detect(bytes),
                        Some(ImageFormat::Avif | ImageFormat::Heic)
                    );
                if !is_still_bmff {
                    eff.trace_event(SelectionEvent::DetectedContainer(container.clone()));
                    let env = MediaEnvelope {
                        kind: MediaKind::Video,
                        image_format: None,
                        container: Some(container),
                        width: 0,
                        height: 0,
                        has_alpha: false,
                        frame_count: None,
                        orientation: Orientation::Identity,
                        has_gain_map: false,
                        has_non_video_tracks: false,
                    };
                    return Ok(ProbedInput {
                        bytes,
                        inspection: Box::new(Inspection {
                            envelope: env,
                            image_info: None,
                            probed_by: Some(probed_by),
                        }),
                    });
                }
            }
        }

        // 2. Detect image format via registered CodecSet magic/detectors.
        let format = self.codecs.detect(bytes).ok_or_else(|| {
            at!(EngineError::simple(
                Stage::Inspect,
                Failure::UnrecognizedFormat,
                "input bytes did not match any recognized image or container format",
            ))
        })?;
        eff.trace_event(SelectionEvent::DetectedImage(format));

        if !eff.routing.permits_input_format(format) {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::DeniedFormat(format),
                "detected input format is denied by Routing",
            )));
        }

        // 3. Probe header using the top-ranked eligible decoder registration for `format`.
        let key = RuleKey::ImageDecode(format);
        let ranked = eff.routing.rank_candidates(
            &key,
            self.codecs
                .factories::<ImageDecodeRole>(&format)
                .map(|entry| (entry.id.clone(), entry)),
        );

        let has_named_decoders = self
            .codecs
            .factories::<ImageDecodeRole>(&format)
            .next()
            .is_some();
        let (info, probed_by) = if let Some((id, entry)) = ranked.first() {
            let mut job = entry.factory.dyn_job();
            job.set_limits(*eff.resources.limits());
            job.set_pulse(eff.resources.pulse().clone());
            let info = job.probe(bytes).map_err(|e| {
                classify_backend_error(
                    Stage::Inspect,
                    Failure::InvalidData,
                    "decoder header probe failed",
                    e,
                    &eff,
                    None,
                )
            })?;
            (info, Some(id.clone()))
        } else if !has_named_decoders
            && eff.routing.rule(&key).is_none()
            && let Some(dec) = self.codecs.decoder_for(format)
        {
            // Anonymous fallback is permitted ONLY when no named decoders exist AND no
            // routing rule/pin constrains this format.
            let mut job = dec.dyn_job();
            job.set_limits(*eff.resources.limits());
            job.set_pulse(eff.resources.pulse().clone());
            let info = job.probe(bytes).map_err(|e| {
                classify_backend_error(
                    Stage::Inspect,
                    Failure::InvalidData,
                    "decoder header probe failed",
                    e,
                    &eff,
                    None,
                )
            })?;
            (info, None)
        } else {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::NoBackend(format),
                "no eligible registered decoder available for detected image format",
            )));
        };

        // Check probed dimensions against effective limits before returning.
        check_dimensions(&info, eff.resources.limits())?;

        Ok(ProbedInput {
            bytes,
            inspection: Box::new(Inspection {
                envelope: MediaEnvelope::from_image_info(&info),
                image_info: Some(info),
                probed_by,
            }),
        })
    }

    /// Inspect an input byte slice and return its [`Inspection`] and route report.
    pub fn inspect(
        &self,
        request: &Inspect,
        bytes: &[u8],
        run: &Run<'_>,
    ) -> EngineResult<Completion<Inspection>> {
        let probed = self.probe(bytes, run)?;
        if let Some(expected) = request.expected_format
            && probed.inspection.envelope.image_format != Some(expected)
        {
            return Err(at!(EngineError::simple(
                Stage::Inspect,
                Failure::InvalidData,
                "detected format did not match Inspect::expected_format",
            )));
        }
        let report = RouteReport {
            decoder: probed.inspection.probed_by.clone(),
            ..Default::default()
        };
        Ok(Completion {
            output: *probed.inspection,
            decisions: Box::new(OperationReport::default()),
            report,
            trace: None,
        })
    }

    /// Compute deterministically ranked decode offers for a probed image input.
    ///
    /// Checks `DecodeNeeds::select_primary` against animated inputs upfront; workspace bounds
    /// and provider authorization are enforced again at [`Self::prepare_decode`].
    pub fn decode_offers(
        &self,
        src: &ProbedInput<'_>,
        need: &DecodeNeeds,
        run: &Run<'_>,
    ) -> EngineResult<Vec<DecodeOffer>> {
        let eff = self.resolve_run(run)?;
        let format = src.inspection.envelope.image_format.ok_or_else(|| {
            at!(EngineError::simple(
                Stage::Admit,
                Failure::UnsupportedEffect,
                "decode_offers applies to image inputs; use media::route for video containers",
            ))
        })?;
        if src.inspection.envelope.kind == MediaKind::Animation && !need.select_primary {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::UnsupportedEffect,
                "animated input requires sequence decode or explicit primary selection",
            )));
        }
        if !eff.routing.permits_input_format(format) {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::DeniedFormat(format),
                "input format denied by Routing",
            )));
        }
        let key = RuleKey::ImageDecode(format);
        let ranked = eff.routing.rank_candidates(
            &key,
            self.codecs
                .factories::<ImageDecodeRole>(&format)
                .map(|entry| (entry.id.clone(), entry)),
        );
        let env = &src.inspection.envelope;
        let dec_fmt = decode_pixel_format_from_info(
            src.inspection.image_info.as_ref(),
            need.output_format.as_ref(),
            env.has_alpha,
        );
        let offers: Vec<DecodeOffer> = ranked
            .into_iter()
            .map(|(id, entry)| {
                let workspace = qualified_still_decode_workspace(
                    entry.factory.as_ref(),
                    format,
                    env.width,
                    env.height,
                    &dec_fmt,
                );
                DecodeOffer {
                    engine_id: self.engine_id,
                    id,
                    revision: entry.revision,
                    format,
                    config: Arc::clone(&entry.factory),
                    workspace,
                }
            })
            .collect();
        if offers.is_empty() {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::NoBackend(format),
                "no eligible decoder backend for format",
            )));
        }
        Ok(offers)
    }

    /// Compute deterministically ranked encode offers for an [`OutputIntent`] and source envelope.
    pub fn encode_offers(
        &self,
        intent: &OutputIntent,
        media: &MediaEnvelope,
        run: &Run<'_>,
    ) -> EngineResult<Vec<EncodeOffer>> {
        intent.validate()?;
        let eff = self.resolve_run(run)?;
        let candidate_formats: Vec<ImageFormat> = match &intent.target {
            TargetFormat::Exact(fmt) => vec![*fmt],
            TargetFormat::Keep => {
                let src_fmt = media.image_format.ok_or_else(|| {
                    at!(EngineError::simple(
                        Stage::Admit,
                        Failure::InvalidRequest,
                        "TargetFormat::Keep requires a known source image format",
                    ))
                })?;
                vec![src_fmt]
            }
            TargetFormat::Auto(prefs) => prefs.resolve_for(intent, media),
            #[cfg(feature = "media")]
            TargetFormat::Video { .. } => {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnsupportedEffect,
                    "video targets are routed through zencodecs::media::route",
                )));
            }
        };

        let mut offers = Vec::new();
        for format in candidate_formats {
            if !eff.routing.permits_output_format(format) {
                if matches!(intent.target, TargetFormat::Exact(_) | TargetFormat::Keep) {
                    return Err(at!(EngineError::simple(
                        Stage::Admit,
                        Failure::DeniedFormat(format),
                        "target output format is denied by Routing",
                    )));
                }
                continue;
            }
            let key = RuleKey::ImageEncode(format);
            let ranked = eff.routing.rank_candidates(
                &key,
                self.codecs
                    .factories::<ImageEncodeRole>(&format)
                    .map(|entry| (entry.id.clone(), entry)),
            );
            let offer_fmt = if media.has_alpha {
                PixelFormat::RGBA8_SRGB
            } else {
                PixelFormat::RGB8_SRGB
            };
            let offer_fidelity = fidelity_for_coding(&intent.coding);
            for (id, entry) in ranked {
                let workspace = qualified_still_encode_workspace(
                    entry.factory.config(),
                    format,
                    media.width,
                    media.height,
                    &offer_fmt,
                    offer_fidelity,
                );
                offers.push(EncodeOffer {
                    id,
                    revision: entry.revision,
                    format,
                    factory: Arc::clone(&entry.factory),
                    workspace,
                });
            }
        }

        if offers.is_empty() {
            let err_fmt = match &intent.target {
                TargetFormat::Exact(f) => *f,
                TargetFormat::Keep => media.image_format.unwrap_or(ImageFormat::Png),
                TargetFormat::Auto(p) => p.formats()[0],
                #[cfg(feature = "media")]
                TargetFormat::Video { .. } => unreachable!(),
            };
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::NoBackend(err_fmt),
                "no eligible registered encoder matches target format and Routing",
            )));
        }

        // Cap candidate fanout to 64 (matching zencodec PolicySet bitmask bound).
        if offers.len() > 64 {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::PolicyRefusal,
                "candidate encode offer fanout exceeds 64",
            )));
        }
        Ok(offers)
    }

    /// Prepare a decode session from a ranked offer while retaining the untouched lease on capability refusal.
    ///
    /// Revalidates engine identity, input format, active routing ceiling, registry membership,
    /// and workspace admission before constructing a [`PreparedDecode`].
    pub fn prepare_decode<'io>(
        &self,
        offer: DecodeOffer,
        src: ProbedInput<'io>,
        needs: DecodeNeeds,
        run: &Run<'_>,
    ) -> PrepareResult<PreparedDecode<'io>, ProbedInput<'io>> {
        let mut effective = match self.resolve_run(run) {
            Ok(e) => e,
            Err(err) => return Err(PrepareError::Terminal(err)),
        };
        if let Err(err) = effective.check_stop(Stage::Prepare) {
            return Err(PrepareError::Terminal(err));
        }

        // Revalidate offer provenance and active routing ceiling so offers from another Engine
        // or looser Run can never bypass a stricter Run's routing/policy.
        if offer.engine_id != self.engine_id {
            return Err(PrepareError::Terminal(at!(EngineError::simple(
                Stage::Admit,
                Failure::InvalidRequest,
                "DecodeOffer belongs to a different Engine instance",
            ))));
        }
        if src.inspection.envelope.image_format != Some(offer.format) {
            return Err(PrepareError::Terminal(at!(EngineError::simple(
                Stage::Admit,
                Failure::InvalidRequest,
                "DecodeOffer format does not match probed input format",
            ))));
        }
        if !effective.routing.permits_input_format(offer.format) {
            return Err(PrepareError::Terminal(at!(EngineError::simple(
                Stage::Admit,
                Failure::DeniedFormat(offer.format),
                "input format is denied by active Routing",
            ))));
        }
        let decode_key = RuleKey::ImageDecode(offer.format);
        if !effective.routing.permits_provider(&decode_key, &offer.id) {
            return Err(PrepareError::Terminal(at!(EngineError::simple(
                Stage::Admit,
                Failure::PolicyRefusal,
                "DecodeOffer provider is denied or excluded by active Routing",
            ))));
        }
        let Some(entry) = self
            .codecs
            .factories::<ImageDecodeRole>(&offer.format)
            .find(|e| e.id == offer.id)
        else {
            return Err(PrepareError::Terminal(at!(EngineError::simple(
                Stage::Admit,
                Failure::NoBackend(offer.format),
                "DecodeOffer provider is not registered in this Engine",
            ))));
        };
        // Rebind config and canonical workspace directly from the validated registry entry so
        // offer identity, decoder config, and workspace bound can never diverge.
        let env = &src.inspection.envelope;
        let dec_fmt = decode_pixel_format_from_info(
            src.inspection.image_info.as_ref(),
            needs.output_format.as_ref(),
            env.has_alpha,
        );
        let workspace = qualified_still_decode_workspace(
            entry.factory.as_ref(),
            offer.format,
            env.width,
            env.height,
            &dec_fmt,
        );
        let validated_offer = DecodeOffer {
            engine_id: self.engine_id,
            id: entry.id.clone(),
            revision: entry.revision,
            format: offer.format,
            config: Arc::clone(&entry.factory),
            workspace,
        };

        // Refuse multi-frame sequence if caller requested still-only without primary selection.
        if src.inspection.envelope.kind == MediaKind::Animation && !needs.select_primary {
            let err = at!(EngineError::simple(
                Stage::Prepare,
                Failure::UnsupportedEffect,
                "animated input requires sequence decode or explicit primary selection",
            ));
            return Err(PrepareError::Capability {
                cause: err,
                lease: src,
            });
        }

        let mut report = RouteReport {
            decoder: Some(validated_offer.id.clone()),
            ..Default::default()
        };
        // Admit canonical decoder workspace bound against WorkspacePolicy + PolicySet.
        if let Err(err) = effective.admit_workspace(
            validated_offer.id.as_str(),
            validated_offer.workspace,
            &mut report,
        ) {
            return Err(PrepareError::Capability {
                cause: err,
                lease: src,
            });
        }
        effective.trace_event(SelectionEvent::Selected {
            id: validated_offer.id.clone(),
            route: RouteKind::Raster,
        });

        Ok(PreparedDecode {
            offer: validated_offer,
            input: src,
            needs,
            effective,
            report,
        })
    }

    /// Decode an image byte slice through the unified `probe -> decode_offers -> prepare_decode -> run` path.
    pub fn decode(
        &self,
        needs: &DecodeNeeds,
        bytes: &[u8],
        run: &Run<'_>,
    ) -> EngineResult<Completion<DecodeOutput>> {
        let mut probed = self.probe(bytes, run)?;
        let offers = self.decode_offers(&probed, needs, run)?;
        let mut last_err = None;
        for offer in offers {
            match self.prepare_decode(offer, probed, needs.clone(), run) {
                Ok(prepared) => return prepared.run(),
                Err(PrepareError::Capability { cause, lease }) => {
                    last_err = Some(cause);
                    probed = lease;
                }
                Err(PrepareError::Terminal(err)) => return Err(err),
            }
        }
        Err(last_err.unwrap_or_else(|| {
            at!(EngineError::simple(
                Stage::Prepare,
                Failure::UnsupportedEffect,
                "no decoder offer satisfied decode requirements",
            ))
        }))
    }

    /// Encode a pixel buffer view using the unified offer, color, metadata, and verify pipeline.
    pub fn encode_pixels(
        &self,
        intent: &OutputIntent,
        pixels: PixelView<'_>,
        metadata: &Metadata,
        source_format: Option<ImageFormat>,
        run: &Run<'_>,
    ) -> EngineResult<Completion<Encoded>> {
        intent.validate()?;
        let mut eff = self.resolve_run(run)?;
        eff.check_stop(Stage::Prepare)?;

        // For `TargetFormat::Auto` under `AlphaPolicy::Preserve`, an alpha channel only demands an
        // alpha-capable format when it holds translucent samples; an opaque RGBA raster may still
        // resolve to JPEG. Explicit/keep targets skip the scan entirely.
        let has_alpha_channel = pixels.format().color().alpha() != AlphaMode::None;
        let has_alpha = if has_alpha_channel
            && matches!(intent.target, TargetFormat::Auto(_))
            && matches!(intent.alpha, AlphaPolicy::Preserve)
        {
            pixel_view_has_translucent_alpha(&pixels, &eff)?
        } else {
            has_alpha_channel
        };

        let envelope = MediaEnvelope {
            kind: MediaKind::Still,
            image_format: source_format,
            #[cfg(feature = "media")]
            container: None,
            width: pixels.width(),
            height: pixels.height(),
            has_alpha,
            frame_count: Some(1),
            orientation: metadata.orientation,
            has_gain_map: false,
            has_non_video_tracks: false,
        };

        // Enforce Decision 2: `PreserveBytes` refuses any required rewrite (including EXIF orientation rewrite).
        if intent.metadata.requires_byte_exact_payloads()
            && intent.orientation == OrientationMode::Bake
            && metadata.orientation != Orientation::Identity
        {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::UnsupportedEffect,
                "MetadataPolicy::PreserveBytes forbids EXIF orientation rewrite when baking non-identity orientation",
            )));
        }

        // Enforce original still-SDR eligibility for `Coding::Verify` BEFORE any orientation
        // bake, color conversion, or alpha flattening can erase HDR/unknown/invalid evidence!
        if matches!(intent.coding, Coding::Verify(_)) {
            validate_sdr_verify_view(&pixels, "original source")?;
            validate_sdr_verify_metadata(metadata, "original source")?;
        }

        let offers = self.encode_offers(intent, &envelope, run)?;
        let mut report = RouteReport::default();
        let mut live_pre_bytes: u64 = 0;

        let check_pre_alloc = |live: &mut u64, add: u64, eff: &EffectiveRun| -> EngineResult<()> {
            let next = live.saturating_add(add);
            if let Some(max_mem) = eff.resources.limits().max_memory_bytes
                && next > max_mem
            {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::ResourceLimit,
                    "pre-encode pixel transform allocation exceeds max_memory_bytes",
                )));
            }
            *live = next;
            Ok(())
        };

        // Bake D4 orientation onto pixels when `OrientationMode::Bake` is requested on
        // non-identity metadata orientation (and reconcile metadata orientation to Identity).
        let baked_buf: Option<PixelBuf>;
        let mut effective_meta = metadata.clone();
        let oriented_view: PixelView<'_> = if intent.orientation == OrientationMode::Bake
            && metadata.orientation != Orientation::Identity
        {
            let (dw, dh) = metadata
                .orientation
                .output_dimensions(pixels.width(), pixels.height());
            let bake_bytes = u64::from(dw)
                .saturating_mul(u64::from(dh))
                .saturating_mul(pixels.format().layout().bytes_per_pixel() as u64);
            check_pre_alloc(&mut live_pre_bytes, bake_bytes, &eff)?;
            let b = bake_orientation_pixels(pixels.reborrow(), metadata.orientation, &eff)?;
            effective_meta.orientation = Orientation::Identity;
            baked_buf = Some(b);
            baked_buf.as_ref().expect("just set").as_view()
        } else {
            pixels.reborrow()
        };

        let meta_has_color_signal = |m: &Metadata| -> bool {
            m.icc_profile.as_ref().is_some_and(|b| !b.is_empty())
                || m.cicp.is_some()
                || m.content_light_level.is_some()
                || m.mastering_display.is_some()
                || m.diffuse_white.is_some()
        };

        // Resolve authoritative source format (honoring embedded ICC when authoritative) BEFORE
        // any format-equality shortcut, color conversion, alpha flattening, or PreserveBytes check!
        let oriented_eff_fmt =
            effective_format_with_metadata(oriented_view.format(), &effective_meta)?;

        // Prepare color conversion if explicit target format requested.
        let converted_buf: Option<PixelBuf>;
        let (colored_view, colored_eff_fmt): (PixelView<'_>, PixelFormat) = match &intent.color {
            ColorTarget::Preserve => (oriented_view.reborrow(), oriented_eff_fmt),
            ColorTarget::ConvertTo(target_fmt) if *target_fmt == oriented_eff_fmt => {
                (oriented_view.reborrow(), oriented_eff_fmt)
            }
            ColorTarget::ConvertTo(target_fmt) => {
                if intent.metadata.requires_byte_exact_payloads()
                    && (meta_has_color_signal(&effective_meta)
                        || *oriented_view.format() != oriented_eff_fmt)
                {
                    return Err(at!(EngineError::simple(
                        Stage::Admit,
                        Failure::UnsupportedEffect,
                        "MetadataPolicy::PreserveBytes forbids pixel color conversion that alters or drops embedded color profile metadata",
                    )));
                }
                let conv_bytes = u64::from(oriented_view.width())
                    .saturating_mul(u64::from(oriented_view.height()))
                    .saturating_mul(target_fmt.layout().bytes_per_pixel() as u64);
                check_pre_alloc(&mut live_pre_bytes, conv_bytes, &eff)?;
                let buf = convert_pixel_view_with_src_format(
                    oriented_view,
                    &oriented_eff_fmt,
                    target_fmt.clone(),
                    &mut eff,
                    &mut report,
                )?;
                reconcile_converted_metadata(&mut effective_meta, target_fmt);
                converted_buf = Some(buf);
                (
                    converted_buf.as_ref().expect("just set").as_view(),
                    target_fmt.clone(),
                )
            }
        };

        // Enforce explicit AlphaPolicy (`RequireOpaque` or `FlattenSrgb` in linear light).
        let flattened_buf: Option<PixelBuf>;
        let encode_view: PixelView<'_> = match intent.alpha {
            AlphaPolicy::Preserve => colored_view.reborrow(),
            AlphaPolicy::RequireOpaque => {
                if pixel_view_has_translucent_alpha(&colored_view, &eff)? {
                    return Err(at!(EngineError::simple(
                        Stage::Admit,
                        Failure::UnsupportedEffect,
                        "AlphaPolicy::RequireOpaque refused input with non-opaque alpha",
                    )));
                }
                colored_view.reborrow()
            }
            AlphaPolicy::FlattenSrgb(matte) => {
                if matches!(
                    colored_eff_fmt.color().alpha(),
                    AlphaMode::Straight | AlphaMode::Premultiplied
                ) {
                    if intent.metadata.requires_byte_exact_payloads()
                        && (meta_has_color_signal(&effective_meta)
                            || *colored_view.format() != colored_eff_fmt)
                    {
                        return Err(at!(EngineError::simple(
                            Stage::Admit,
                            Failure::UnsupportedEffect,
                            "MetadataPolicy::PreserveBytes forbids AlphaPolicy::FlattenSrgb conversion that alters or drops embedded color profile metadata",
                        )));
                    }
                    let rgba_scratch = if colored_eff_fmt == PixelFormat::RGBA8_SRGB {
                        0u64
                    } else {
                        u64::from(colored_view.width())
                            .saturating_mul(u64::from(colored_view.height()))
                            .saturating_mul(4)
                    };
                    let flat_bytes = u64::from(colored_view.width())
                        .saturating_mul(u64::from(colored_view.height()))
                        .saturating_mul(3);
                    check_pre_alloc(
                        &mut live_pre_bytes,
                        rgba_scratch.saturating_add(flat_bytes),
                        &eff,
                    )?;
                    let b = flatten_alpha_onto_srgb_matte(
                        colored_view,
                        &colored_eff_fmt,
                        matte,
                        &mut eff,
                        &mut report,
                    )?;
                    live_pre_bytes = live_pre_bytes.saturating_sub(rgba_scratch);
                    reconcile_converted_metadata(&mut effective_meta, &PixelFormat::RGB8_SRGB);
                    flattened_buf = Some(b);
                    flattened_buf.as_ref().expect("just set").as_view()
                } else {
                    colored_view.reborrow()
                }
            }
        };

        // Dispatch `Coding::Verify(MetricTarget)` to the bounded score-only search loop.
        if let Coding::Verify(ref target) = intent.coding {
            return self.encode_pixels_verified(
                intent,
                target,
                encode_view,
                &effective_meta,
                live_pre_bytes,
                &offers,
                eff,
                report,
            );
        }

        // Narrow remaining memory budget for ordinary still encode by subtracting live
        // pre-encode buffers, and re-evaluate workspace bounds for the actual emitted raster
        // and resolved fidelity configuration.
        let orig_limits = *eff.resources.limits();
        let orig_storage = eff.resources.storage().clone();
        let orig_pulse = eff.resources.pulse().clone();
        if let Some(max_mem) = orig_limits.max_memory_bytes {
            let Some(rem) = max_mem.checked_sub(live_pre_bytes) else {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::ResourceLimit,
                    "pre-encode pixel working set exceeds max_memory_bytes",
                )));
            };
            let mut narrowed = orig_limits;
            narrowed.max_memory_bytes = Some(rem);
            eff.resources = JobResources::new(narrowed, orig_storage, orig_pulse);
        }

        // Select top admissible offer respecting `WorkspacePolicy` for the actual emitted raster.
        let resolved_fidelity = fidelity_for_coding(&intent.coding);
        let mut selected = None;
        for mut offer in offers {
            offer.workspace = qualified_still_encode_workspace(
                offer.factory.config(),
                offer.format,
                encode_view.width(),
                encode_view.height(),
                encode_view.format(),
                resolved_fidelity,
            );
            let mut probe_report = report.clone();
            match eff.admit_workspace(offer.id.as_str(), offer.workspace, &mut probe_report) {
                Ok(()) => {
                    report = probe_report;
                    selected = Some(offer);
                    break;
                }
                Err(e) => {
                    eff.trace_event(SelectionEvent::Rejected {
                        id: Some(offer.id.clone()),
                        reason: RejectReason::Limits,
                    });
                    if !eff
                        .routing
                        .allows_fallback(&RuleKey::ImageEncode(offer.format))
                    {
                        return Err(e);
                    }
                }
            }
        }
        let offer = selected.ok_or_else(|| {
            at!(EngineError::simple(
                Stage::Admit,
                Failure::PolicyRefusal,
                "no encode offer satisfied workspace policy and limits",
            ))
        })?;

        let out = self.run_single_encode(
            &offer,
            intent,
            encode_view.clone(),
            &effective_meta,
            None,
            &mut eff,
            &mut report,
        )?;

        self.verify_preserve_bytes_readback(
            intent,
            offer.format,
            &effective_meta,
            out.data(),
            &mut eff,
            &mut report,
        )?;
        eff.check_stop(Stage::Verify)?;

        report.route = Some(RouteKind::Raster);
        report.output_format = Some(offer.format);
        report.encoder = Some(offer.id.clone());
        eff.trace_event(SelectionEvent::Selected {
            id: offer.id,
            route: RouteKind::Raster,
        });

        Ok(Completion {
            output: Encoded::image(out.into_vec(), offer.format),
            decisions: Box::new(OperationReport::default()),
            report,
            trace: eff.trace,
        })
    }
}
