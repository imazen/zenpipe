use super::*;

impl Engine {
    /// Transcode an image byte slice through the unified `probe -> route -> decode -> convert -> encode -> verify` pipeline.
    pub fn transcode(
        &self,
        intent: &OutputIntent,
        bytes: &[u8],
        run: &Run<'_>,
    ) -> EngineResult<Completion<Encoded>> {
        intent.validate()?;
        let mut eff = self.resolve_run(run)?;
        eff.check_stop(Stage::Inspect)?;

        let probed = self.probe(bytes, run)?;
        let src_format = probed.inspection.envelope.image_format.ok_or_else(|| {
            at!(EngineError::simple(
                Stage::Admit,
                Failure::UnsupportedEffect,
                "video container transcode runs via zencodecs::media::pump",
            ))
        })?;

        // Handle `Coding::KeepBytes` passthrough with strict metadata & orientation checks.
        if matches!(intent.coding, Coding::KeepBytes) {
            let target_fmt = match &intent.target {
                TargetFormat::Exact(f) => *f,
                TargetFormat::Keep => src_format,
                TargetFormat::Auto(p) => {
                    if p.formats().contains(&src_format) {
                        src_format
                    } else {
                        return Err(at!(EngineError::simple(
                            Stage::Admit,
                            Failure::UnsupportedEffect,
                            "KeepBytes requires target format to match detected source format",
                        )));
                    }
                }
                #[cfg(feature = "media")]
                TargetFormat::Video { .. } => {
                    return Err(at!(EngineError::simple(
                        Stage::Admit,
                        Failure::UnsupportedEffect,
                        "KeepBytes cannot target a video container from an image input",
                    )));
                }
            };
            if target_fmt != src_format {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnsupportedEffect,
                    "KeepBytes requires identical source and target format",
                )));
            }
            if !eff.routing.permits_output_format(target_fmt) {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::DeniedFormat(target_fmt),
                    "target format denied by Routing",
                )));
            }
            // Do not bypass metadata stripping (EXIF, XMP, ICC, CICP, HDR) or orientation bake on passthrough.
            let info = probed.inspection.image_info.as_ref();
            let strips_present_metadata = info.is_some_and(|i| {
                let has_exif_or_xmp =
                    i.embedded_metadata.exif.is_some() || i.embedded_metadata.xmp.is_some();
                let has_color_or_hdr = i.source_color.icc_profile.is_some()
                    || i.source_color.cicp.is_some()
                    || i.source_color.content_light_level.is_some()
                    || i.source_color.mastering_display.is_some();
                match intent.metadata {
                    MetadataPolicy::StripAll => {
                        has_exif_or_xmp
                            || has_color_or_hdr
                            || i.orientation != Orientation::Identity
                    }
                    MetadataPolicy::Web | MetadataPolicy::ColorAndRotation => has_exif_or_xmp,
                    MetadataPolicy::Preserve | MetadataPolicy::PreserveBytes => false,
                    MetadataPolicy::Custom(fields) => {
                        let orig = Metadata::from(i);
                        let filt = zenmeta::metadata::filter(
                            &orig,
                            &zencodec::MetadataPolicy::Custom(fields),
                        );
                        orig.exif != filt.exif
                            || orig.xmp != filt.xmp
                            || orig.icc_profile != filt.icc_profile
                            || orig.cicp != filt.cicp
                            || orig.content_light_level != filt.content_light_level
                            || orig.mastering_display != filt.mastering_display
                            || orig.orientation != filt.orientation
                    }
                }
            });
            if strips_present_metadata {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnsupportedEffect,
                    "KeepBytes conflicts with metadata stripping on metadata-bearing input",
                )));
            }
            if intent.orientation == OrientationMode::Bake
                && info.is_some_and(|i| i.orientation != Orientation::Identity)
            {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnsupportedEffect,
                    "KeepBytes conflicts with baking non-identity EXIF orientation",
                )));
            }
            let report = RouteReport {
                route: Some(RouteKind::Passthrough),
                output_format: Some(target_fmt),
                ..Default::default()
            };
            return Ok(Completion {
                output: Encoded::image(bytes.to_vec(), target_fmt),
                decisions: Box::new(OperationReport::default()),
                report,
                trace: eff.trace,
            });
        }

        // Check registered EncodedTransformRole for `ExactJpegRoundTrip`.
        if matches!(intent.coding, Coding::ExactJpegRoundTrip) {
            let target_fmt = match &intent.target {
                TargetFormat::Exact(f) => *f,
                _ => {
                    return Err(at!(EngineError::simple(
                        Stage::Admit,
                        Failure::InvalidRequest,
                        "ExactJpegRoundTrip requires TargetFormat::Exact(Jxl | Jpeg)",
                    )));
                }
            };
            if !eff.routing.permits_output_format(target_fmt) {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::DeniedFormat(target_fmt),
                    "target format denied by Routing for ExactJpegRoundTrip",
                )));
            }
            let pair = (src_format, target_fmt);
            let key = RuleKey::EncodedTransform(src_format, target_fmt);
            let ranked = eff.routing.rank_candidates(
                &key,
                self.codecs
                    .factories::<EncodedTransformRole>(&pair)
                    .map(|entry| (entry.id.clone(), entry)),
            );
            let Some((id, entry)) = ranked.into_iter().next() else {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::NoBackend(target_fmt),
                    "no registered EncodedTransformRole backend for exact JPEG round-trip pair",
                )));
            };
            let mut report = RouteReport {
                route: Some(RouteKind::Encoded),
                output_format: Some(target_fmt),
                encoder: Some(id.clone()),
                ..Default::default()
            };
            eff.admit_workspace(id.as_str(), NativeBound::Unknown, &mut report)?;
            let encoded = entry
                .factory
                .transform_bytes(bytes, Some(eff.resources.pulse()))
                .map_err(|e| {
                    at!(EngineError::simple(
                        Stage::Execute,
                        Failure::BackendFailure,
                        "encoded transform execution failed",
                    )
                    .with_boxed_cause(e))
                })?;
            eff.trace_event(SelectionEvent::Selected {
                id,
                route: RouteKind::Encoded,
            });
            return Ok(Completion {
                output: Encoded::image(encoded, target_fmt),
                decisions: Box::new(OperationReport::default()),
                report,
                trace: eff.trace,
            });
        }

        // Standard pixel transcode: validate original still-SDR eligibility for Coding::Verify
        // BEFORE decoding or converting pixels so HDR/gain-map evidence cannot be lost!
        if matches!(intent.coding, Coding::Verify(_)) {
            if probed.inspection.envelope.has_gain_map {
                return Err(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::UnsupportedEffect,
                    "Coding::Verify refuses HDR gain-map inputs",
                )));
            }
            if let Some(info) = probed.inspection.image_info.as_ref() {
                validate_sdr_verify_source_color(&info.source_color, "probed source")?;
            }
        }

        // Standard pixel transcode: decode -> encode_pixels using exact same metadata & orientation.
        let decode_needs = DecodeNeeds {
            output_format: None,
            orientation: match intent.orientation {
                OrientationMode::Bake => DecodeOrientation::Apply,
                OrientationMode::PreserveStored => DecodeOrientation::KeepStored,
            },
            select_primary: matches!(intent.sequence, SequencePolicy::FirstPresentation),
            extract_gain_map: matches!(
                intent.gain_map,
                GainMapEncodePolicy::Preserve | GainMapEncodePolicy::Require
            ),
        };
        let decoded = self.decode(&decode_needs, bytes, run)?;
        let decoder_id = decoded.report.decoder.clone();
        let meta = decoded.output.metadata();
        let view = decoded.output.pixels();

        // Note: if PreserveBytes was requested AND orientation was non-identity with Bake,
        // `probed` preserves the original orientation fact before decode baked it!
        if intent.metadata.requires_byte_exact_payloads()
            && intent.orientation == OrientationMode::Bake
            && probed.inspection.envelope.orientation != Orientation::Identity
        {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::UnsupportedEffect,
                "MetadataPolicy::PreserveBytes forbids EXIF orientation rewrite when baking non-identity orientation",
            )));
        }

        let mut encoded = self.encode_pixels(intent, view, &meta, Some(src_format), run)?;
        encoded.report.decoder = decoder_id;
        encoded.report.selected_primary =
            matches!(intent.sequence, SequencePolicy::FirstPresentation)
                && probed.inspection.envelope.kind != MediaKind::Still;
        Ok(encoded)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn run_single_encode(
        &self,
        offer: &EncodeOffer,
        intent: &OutputIntent,
        pixels: PixelView<'_>,
        metadata: &Metadata,
        quality_override: Option<f32>,
        eff: &mut EffectiveRun,
        report: &mut RouteReport,
    ) -> EngineResult<EncodeOutput> {
        eff.check_stop(Stage::Execute)?;
        let fidelity = match quality_override {
            Some(q) => Some(Fidelity::codec_quality(q)),
            None => match &intent.coding {
                Coding::Auto => None,
                Coding::CalibratedQuality(q) => Some(Fidelity::codec_quality(*q)),
                Coding::QualityProfile { level, dpr } => {
                    Some(Fidelity::codec_quality(level.calibrated_quality(*dpr)))
                }
                Coding::AimFor(t) => {
                    t.validate()?;
                    if let Some(ref expected_rev) = t.revision
                        && expected_rev != AIM_SEED_REVISION
                    {
                        return Err(at!(EngineError::simple(
                            Stage::Admit,
                            Failure::UnsupportedEffect,
                            "Coding::AimFor calibration revision does not match pinned target revision",
                        )));
                    }
                    let est_q = calibrated_aim_seed(t);
                    report.aim_metric = Some(t.metric);
                    report.aim_target = Some(t.value);
                    report.aim_revision = Some(AIM_SEED_REVISION.to_string());
                    report.aim_estimated_quality = Some(est_q);
                    Some(Fidelity::codec_quality(est_q))
                }
                Coding::Verify(t) => Some(Fidelity::codec_quality(calibrated_aim_seed(t))),
                Coding::Lossless => Some(Fidelity::Lossless),
                Coding::LosslessOrKeep => Some(Fidelity::codec_quality(
                    QualityLevel::Good.calibrated_quality(1.0),
                )),
                Coding::KeepBytes | Coding::ExactJpegRoundTrip => None,
            },
        };
        let mut job = match fidelity {
            Some(f) => offer.factory.config().try_fidelity_job(f).map_err(|e| {
                at!(EngineError::simple(
                    Stage::Prepare,
                    Failure::UnsupportedEffect,
                    "encoder refused requested fidelity",
                )
                .with_cause(e))
            })?,
            None => offer.factory.config().dyn_job(),
        };
        job.set_limits(*eff.resources.limits());
        job.set_pulse(eff.resources.pulse().clone());

        let filtered_meta = zenmeta::metadata::filter(metadata, &intent.metadata.to_zencodec());
        job.set_unfiltered_metadata(filtered_meta);

        let encoder = job.into_encoder().map_err(|e| {
            classify_backend_error(
                Stage::Prepare,
                Failure::BackendFailure,
                "encoder instantiation failed",
                e,
                eff,
                Some(report),
            )
        })?;
        eff.check_stop(Stage::Execute)?;
        let encoded = encoder.encode(pixels).map_err(|e| {
            classify_backend_error(
                Stage::Execute,
                Failure::BackendFailure,
                "encode execution failed",
                e,
                eff,
                Some(report),
            )
        })?;
        eff.check_stop(Stage::Execute)?;

        if let Some(max_out) = eff.resources.limits().max_output_bytes
            && (encoded.data().len() as u64) > max_out
        {
            return Err(at!(EngineError::simple(
                Stage::Verify,
                Failure::ResourceLimit,
                "encoded output exceeds max_output_bytes",
            )));
        }

        Ok(encoded)
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn encode_pixels_verified(
        &self,
        intent: &OutputIntent,
        target: &MetricTarget,
        pixels: PixelView<'_>,
        metadata: &Metadata,
        live_pre_bytes: u64,
        offers: &[EncodeOffer],
        mut eff: EffectiveRun,
        mut report: RouteReport,
    ) -> EngineResult<Completion<Encoded>> {
        const Q_MIN: f32 = 5.0;
        const Q_MAX: f32 = 100.0;
        const Q_TOL: f32 = 0.5;

        target.validate()?;
        eff.check_stop(Stage::Admit)?;

        // 1. Validate emitted SDR interpretation, HDR view signaling, and metadata BEFORE any shortcut.
        validate_sdr_verify_view(&pixels, "emitted")?;
        validate_sdr_verify_metadata(metadata, "emitted")?;

        let reg = self.scorers.get(&target.metric).ok_or_else(|| {
            at!(EngineError::simple(
                Stage::Admit,
                Failure::UnsupportedEffect,
                "no registered MetricScorer for requested Metric",
            ))
        })?;
        if let Some(expected_rev) = &target.revision
            && reg.scorer.revision() != expected_rev
        {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::UnsupportedEffect,
                "registered MetricScorer revision does not match pinned target revision",
            )));
        }

        // Compute upright reference dimensions upfront before any allocation or readback selection.
        let cmp_fmt = reg.scorer.comparison_format();
        let needs_upright_bake = intent.orientation == OrientationMode::PreserveStored
            && metadata.orientation != Orientation::Identity;
        let (ref_w, ref_h) = if needs_upright_bake {
            metadata
                .orientation
                .output_dimensions(pixels.width(), pixels.height())
        } else {
            (pixels.width(), pixels.height())
        };
        // Resolve authoritative reference format (honoring embedded ICC profile if authoritative).
        let ref_src_fmt = effective_format_with_metadata(pixels.format(), metadata)?;
        validate_sdr_verify_interpretation(&ref_src_fmt, "authoritative reference")?;

        // 2. Qualify still-SDR encoder across quality-resolved configurations, calibrated quality
        //    dial endpoints, AND exact bound workspace-admissible readback decoder BEFORE allocating.
        type SelectedVerifyRoute<'a> = (
            &'a EncodeOffer,
            NativeBound<u64>,
            RegistrationId,
            Arc<dyn DynDecoderConfig>,
            NativeBound<u64>,
        );
        let mut selected: Option<SelectedVerifyRoute<'_>> = None;
        let mut last_admit_err: Option<At<EngineError>> = None;

        // Readback decode expects `cmp_fmt` (or native emitted layout if wider); pick the wider
        // descriptor for upfront decode workspace admission so sample depth is never under-estimated.
        let upfront_dec_fmt =
            if pixels.format().layout().bytes_per_pixel() > cmp_fmt.layout().bytes_per_pixel() {
                pixels.format().clone()
            } else {
                cmp_fmt.clone()
            };

        for candidate in offers {
            let mut probe_report = report.clone();
            let mut probe_eff = EffectiveRun {
                routing: eff.routing.clone(),
                resources: eff.resources.clone(),
                color_services: eff.color_services.clone(),
                workspace_policy: eff.workspace_policy,
                policy: eff.policy,
                admitted_workspace_bytes: eff.admitted_workspace_bytes,
                trace: None,
            };
            // Qualify calibrated quality dial across endpoints AND midpoint AND take the worst-case
            // quality-resolved encoder workspace bound across those configurations.
            let mut dial_ok = true;
            let mut worst_enc_ws: Option<NativeBound<u64>> = None;
            for test_q in [Q_MIN, 50.0, Q_MAX] {
                if let Err(e) = resolve_effective_verify_setting(candidate.factory.config(), test_q)
                {
                    eff.trace_event(SelectionEvent::Rejected {
                        id: Some(candidate.id.clone()),
                        reason: RejectReason::MissingCapability,
                    });
                    last_admit_err = Some(e);
                    dial_ok = false;
                    break;
                }
                let q_ws = qualified_still_encode_workspace(
                    candidate.factory.config(),
                    candidate.format,
                    pixels.width(),
                    pixels.height(),
                    pixels.format(),
                    Some(Fidelity::codec_quality(test_q)),
                );
                worst_enc_ws = Some(match (worst_enc_ws, q_ws) {
                    (None, b) => b,
                    (Some(NativeBound::Unknown), _) | (_, NativeBound::Unknown) => {
                        NativeBound::Unknown
                    }
                    (Some(a), b) => {
                        let av = match a {
                            NativeBound::Exact(v) | NativeBound::UpperBound(v) => v,
                            _ => 0,
                        };
                        let bv = match b {
                            NativeBound::Exact(v) | NativeBound::UpperBound(v) => v,
                            _ => 0,
                        };
                        NativeBound::UpperBound(av.max(bv))
                    }
                });
            }
            if !dial_ok {
                if !eff
                    .routing
                    .allows_fallback(&RuleKey::ImageEncode(candidate.format))
                {
                    return Err(last_admit_err.unwrap());
                }
                continue;
            }
            let enc_ws = worst_enc_ws.unwrap_or(NativeBound::Unknown);
            if let Err(e) =
                probe_eff.admit_workspace(candidate.id.as_str(), enc_ws, &mut probe_report)
            {
                eff.trace_event(SelectionEvent::Rejected {
                    id: Some(candidate.id.clone()),
                    reason: RejectReason::Limits,
                });
                last_admit_err = Some(e);
                if !eff
                    .routing
                    .allows_fallback(&RuleKey::ImageEncode(candidate.format))
                {
                    return Err(last_admit_err.unwrap());
                }
                continue;
            }
            // Verify matching routed readback decoder exists, satisfies WorkspacePolicy,
            // and bind that exact decoder for every Verify readback probe + decode.
            if !eff.routing.permits_input_format(candidate.format) {
                last_admit_err = Some(at!(EngineError::simple(
                    Stage::Admit,
                    Failure::PolicyRefusal,
                    "Coding::Verify readback format is denied by active Routing",
                )));
                if !eff
                    .routing
                    .allows_fallback(&RuleKey::ImageEncode(candidate.format))
                {
                    return Err(last_admit_err.unwrap());
                }
                continue;
            }
            let dec_key = RuleKey::ImageDecode(candidate.format);
            let dec_ranked = eff.routing.rank_candidates(
                &dec_key,
                self.codecs
                    .factories::<ImageDecodeRole>(&candidate.format)
                    .map(|entry| (entry.id.clone(), entry)),
            );
            let mut dec_bound: Option<(
                RegistrationId,
                Arc<dyn DynDecoderConfig>,
                NativeBound<u64>,
            )> = None;
            let mut dec_admit_err: Option<At<EngineError>> = None;
            for (dec_id, dec_entry) in dec_ranked {
                let pb = qualified_still_probe_bound(dec_entry.factory.as_ref(), 0);
                let db = qualified_still_decode_workspace(
                    dec_entry.factory.as_ref(),
                    candidate.format,
                    ref_w,
                    ref_h,
                    &upfront_dec_fmt,
                );
                let mut dec_probe_report = probe_report.clone();
                let mut dec_probe_eff = EffectiveRun {
                    routing: eff.routing.clone(),
                    resources: eff.resources.clone(),
                    color_services: eff.color_services.clone(),
                    workspace_policy: eff.workspace_policy,
                    policy: eff.policy,
                    admitted_workspace_bytes: probe_eff.admitted_workspace_bytes,
                    trace: None,
                };
                match dec_probe_eff
                    .admit_workspace(dec_id.as_str(), pb, &mut dec_probe_report)
                    .and_then(|()| {
                        dec_probe_eff.admit_workspace(dec_id.as_str(), db, &mut dec_probe_report)
                    }) {
                    Ok(()) => {
                        probe_report = dec_probe_report;
                        dec_bound = Some((dec_id, Arc::clone(&dec_entry.factory), db));
                        break;
                    }
                    Err(e) => {
                        dec_admit_err = Some(e);
                        if !eff.routing.allows_fallback(&dec_key) {
                            break;
                        }
                    }
                }
            }
            let Some((dec_id, dec_cfg, db)) = dec_bound else {
                eff.trace_event(SelectionEvent::Rejected {
                    id: Some(candidate.id.clone()),
                    reason: RejectReason::MissingCapability,
                });
                last_admit_err = Some(dec_admit_err.unwrap_or_else(|| {
                    at!(EngineError::simple(
                        Stage::Admit,
                        Failure::UnsupportedEffect,
                        "Coding::Verify requires an eligible workspace-admissible readback decoder",
                    ))
                }));
                if !eff
                    .routing
                    .allows_fallback(&RuleKey::ImageEncode(candidate.format))
                {
                    return Err(last_admit_err.unwrap());
                }
                continue;
            };
            report = probe_report;
            eff.admitted_workspace_bytes = probe_eff.admitted_workspace_bytes;
            selected = Some((candidate, enc_ws, dec_id, dec_cfg, db));
            break;
        }
        let (offer, enc_ws_bound, readback_dec_id, readback_dec_cfg, readback_dec_bound) = selected
            .ok_or_else(|| {
                last_admit_err.unwrap_or_else(|| {
                    at!(EngineError::simple(
                        Stage::Admit,
                        Failure::NoBackend(ImageFormat::Jpeg),
                        "no eligible encoder/decoder route satisfied Coding::Verify admission",
                    ))
                })
            })?;

        // Refuse opaque-only target formats when non-opaque alpha is present without FlattenSrgb.
        if matches!(intent.alpha, AlphaPolicy::Preserve)
            && matches!(offer.format, ImageFormat::Jpeg | ImageFormat::Bmp)
            && pixel_view_has_translucent_alpha(&pixels, &eff)?
        {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::UnsupportedEffect,
                "opaque-only output format cannot preserve non-opaque alpha without AlphaPolicy::FlattenSrgb",
            )));
        }

        // 3. Admit combined peak memory BEFORE allocating upright reference, normalized reference,
        //    prepared scorer reference, or executing any encode/readback trial.
        let orig_limits = *eff.resources.limits();
        let orig_storage = eff.resources.storage().clone();
        let orig_pulse = eff.resources.pulse().clone();

        let upright_bytes = if needs_upright_bake {
            u64::from(ref_w)
                .saturating_mul(u64::from(ref_h))
                .saturating_mul(pixels.format().layout().bytes_per_pixel() as u64)
        } else {
            0
        };
        let cmp_bpp = cmp_fmt.layout().bytes_per_pixel() as u64;
        let cmp_raster_bytes = u64::from(ref_w)
            .saturating_mul(u64::from(ref_h))
            .saturating_mul(cmp_bpp);
        let ref_conv_bytes = if ref_src_fmt == cmp_fmt {
            0
        } else {
            cmp_raster_bytes
        };
        let scorer_scratch = reg.scorer.estimated_scratch_bytes(ref_w, ref_h);
        let enc_ws_bytes = match enc_ws_bound {
            NativeBound::Exact(b) | NativeBound::UpperBound(b) => b,
            _ => 0,
        };
        let readback_ws_bytes = match readback_dec_bound {
            NativeBound::Exact(b) | NativeBound::UpperBound(b) => b,
            _ => 0,
        };
        let live_ref_hold = live_pre_bytes
            .saturating_add(upright_bytes)
            .saturating_add(ref_conv_bytes);
        let trial_stage_peak = enc_ws_bytes.max(readback_ws_bytes.saturating_add(cmp_raster_bytes));
        let base_peak_bytes = live_ref_hold
            .saturating_add(scorer_scratch)
            .saturating_add(trial_stage_peak);
        if let Some(max_mem) = orig_limits.max_memory_bytes
            && base_peak_bytes > max_mem
        {
            return Err(at!(EngineError::simple(
                Stage::Admit,
                Failure::ResourceLimit,
                alloc::format!(
                    "Coding::Verify combined peak memory ({base_peak_bytes} B) exceeds max_memory_bytes ({max_mem} B)"
                ),
            )));
        }

        let make_remaining_resources =
            |held_bytes: u64, cap_output: bool| -> EngineResult<JobResources> {
                let mut limits = orig_limits;
                if let Some(max_mem) = orig_limits.max_memory_bytes {
                    let Some(rem) = max_mem.checked_sub(held_bytes) else {
                        return Err(at!(EngineError::simple(
                            Stage::Verify,
                            Failure::ResourceLimit,
                            "Coding::Verify live working set exceeds max_memory_bytes",
                        )));
                    };
                    limits.max_memory_bytes = Some(rem);
                    if cap_output {
                        limits.max_output_bytes =
                            intersect_opt_u64(orig_limits.max_output_bytes, Some(rem));
                    }
                }
                Ok(JobResources::new(
                    limits,
                    orig_storage.clone(),
                    orig_pulse.clone(),
                ))
            };

        // Run upright preparation, warm scorer preparation, and bounded trial search inside an
        // explicit inner block so `prepared`, `ref_buf`, and `upright_buf` are unconditionally
        // released BEFORE the final `verify_preserve_bytes_readback` probe executes.
        let (accepted, score_f64, selected_q) = {
            // 4. Build upright reference view matching actual emitted presentation orientation
            //    (with cooperative cancellation polling inside the orientation loop).
            let upright_buf: Option<PixelBuf>;
            let upright_ref: PixelView<'_> = if needs_upright_bake {
                let b = bake_orientation_pixels(pixels.reborrow(), metadata.orientation, &eff)?;
                upright_buf = Some(b);
                upright_buf.as_ref().expect("just set").as_view()
            } else {
                pixels.reborrow()
            };

            // 5. Normalize reference raster once (honoring authoritative ICC if present) and prepare
            //    reusable metric reference once with remaining memory budget.
            let ref_buf: Option<PixelBuf>;
            let ref_view = if ref_src_fmt == cmp_fmt {
                upright_ref.reborrow()
            } else {
                let b = convert_pixel_view_with_src_format(
                    upright_ref,
                    &ref_src_fmt,
                    cmp_fmt.clone(),
                    &mut eff,
                    &mut report,
                )?;
                ref_buf = Some(b);
                ref_buf.as_ref().expect("just set").as_view()
            };
            eff.check_stop(Stage::Prepare)?;
            let prep_resources = make_remaining_resources(live_ref_hold, false)?;
            let mut prepared = reg
                .scorer
                .prepare_reference(ref_view.clone(), &prep_resources)?;

            // 6. Bracket-and-bisect bounded search over calibrated quality [5.0, 100.0],
            //    keyed by post-quantization effective encoder setting.
            let max_attempts = reg.max_attempts.get();
            let target_f64 = f64::from(target.value);
            let mut attempts: u32 = 0;
            let mut tested_keys: Vec<u32> = Vec::with_capacity(max_attempts as usize);
            let mut best_passing: Option<(EncodeOutput, f64, f32)> = None;
            let mut best_observed: Option<(f64, f32)> = None;

            report.verified_metric = Some(target.metric);
            report.verified_revision = Some(reg.scorer.revision().to_string());
            report.verified_target = Some(target.value);

            let mut run_trial = |req_q: f32,
                                 eff_q: f32,
                                 attempts: &mut u32,
                                 best_passing: &mut Option<(EncodeOutput, f64, f32)>,
                                 best_observed: &mut Option<(f64, f32)>,
                                 eff: &mut EffectiveRun,
                                 report: &mut RouteReport|
             -> EngineResult<bool> {
                eff.check_stop(Stage::Verify)?;
                *attempts = attempts.saturating_add(1);
                let attempt = *attempts;

                // Re-admit the exact trial quality-resolved encoder configuration through
                // `admit_workspace` so WorkspacePolicy (Strict) AND PolicySet both apply!
                let retained_bytes = best_passing
                    .as_ref()
                    .map_or(0u64, |(b, _, _)| b.data().len() as u64);
                let pre_enc_live = live_ref_hold
                    .saturating_add(scorer_scratch)
                    .saturating_add(retained_bytes);
                let trial_enc_bound = qualified_still_encode_workspace(
                    offer.factory.config(),
                    offer.format,
                    pixels.width(),
                    pixels.height(),
                    pixels.format(),
                    Some(Fidelity::codec_quality(req_q)),
                );
                let trial_enc_resources = make_remaining_resources(pre_enc_live, true)?;
                let mut trial_enc_check = EffectiveRun {
                    routing: eff.routing.clone(),
                    resources: trial_enc_resources.clone(),
                    color_services: eff.color_services.clone(),
                    workspace_policy: eff.workspace_policy,
                    policy: eff.policy,
                    admitted_workspace_bytes: 0,
                    trace: None,
                };
                trial_enc_check.admit_workspace(offer.id.as_str(), trial_enc_bound, report)?;

                eff.resources = trial_enc_resources;
                let encoded_res = self.run_single_encode(
                    offer,
                    intent,
                    pixels.clone(),
                    metadata,
                    Some(req_q),
                    eff,
                    report,
                );
                eff.resources =
                    JobResources::new(orig_limits, orig_storage.clone(), orig_pulse.clone());
                let encoded = encoded_res?;

                // Admit provider-specific header-probe workspace bound BEFORE calling `probe`.
                let trial_bytes = encoded.data().len() as u64;
                let pre_dec_live = pre_enc_live.saturating_add(trial_bytes);
                let dec_resources = make_remaining_resources(pre_dec_live, false)?;
                let probe_bound =
                    qualified_still_probe_bound(readback_dec_cfg.as_ref(), trial_bytes);
                let mut probe_check_eff = EffectiveRun {
                    routing: eff.routing.clone(),
                    resources: dec_resources.clone(),
                    color_services: eff.color_services.clone(),
                    workspace_policy: eff.workspace_policy,
                    policy: eff.policy,
                    admitted_workspace_bytes: 0,
                    trace: None,
                };
                probe_check_eff.admit_workspace(readback_dec_id.as_str(), probe_bound, report)?;

                // Probe via the exact admitted readback decoder BEFORE decoding.
                let mut probe_job = readback_dec_cfg.dyn_job();
                probe_job.set_limits(*dec_resources.limits());
                probe_job.set_pulse(dec_resources.pulse().clone());
                let probe_info = probe_job.probe(encoded.data()).map_err(|e| {
                    classify_backend_error(
                        Stage::Verify,
                        Failure::CorruptOutput,
                        "Coding::Verify readback header probe failed",
                        e,
                        eff,
                        Some(report),
                    )
                })?;
                eff.check_stop(Stage::Verify)?;

                if probe_info.supplements.gain_map {
                    return Err(at!(EngineError::simple(
                        Stage::Verify,
                        Failure::UnsupportedEffect,
                        "Coding::Verify readback output unexpectedly contains HDR gain map",
                    )));
                }
                if probe_info.is_animation() {
                    return Err(at!(EngineError::simple(
                        Stage::Verify,
                        Failure::CorruptOutput,
                        "Coding::Verify readback output unexpectedly probed as animation",
                    )));
                }
                let (probe_up_w, probe_up_h) = probe_info
                    .orientation
                    .output_dimensions(probe_info.width, probe_info.height);
                if probe_up_w != ref_w || probe_up_h != ref_h {
                    return Err(at!(EngineError::simple(
                        Stage::Verify,
                        Failure::CorruptOutput,
                        alloc::format!(
                            "Coding::Verify readback probed upright dimensions {probe_up_w}x{probe_up_h} do not match reference {ref_w}x{ref_h}",
                        ),
                    )));
                }
                validate_sdr_verify_source_color(&probe_info.source_color, "readback candidate")?;

                // Re-admit full readback decode workspace using probed sample depth/channels +
                // requested output format before constructing the decoder.
                let probed_native_fmt =
                    decode_pixel_format_from_info(Some(&probe_info), None, probe_info.has_alpha);
                let probed_dec_fmt = if probed_native_fmt.layout().bytes_per_pixel()
                    > cmp_fmt.layout().bytes_per_pixel()
                {
                    probed_native_fmt
                } else {
                    cmp_fmt.clone()
                };
                let probed_dec_bound = qualified_still_decode_workspace(
                    readback_dec_cfg.as_ref(),
                    offer.format,
                    probe_info.width,
                    probe_info.height,
                    &probed_dec_fmt,
                );
                let mut dec_check_eff = EffectiveRun {
                    routing: eff.routing.clone(),
                    resources: dec_resources.clone(),
                    color_services: eff.color_services.clone(),
                    workspace_policy: eff.workspace_policy,
                    policy: eff.policy,
                    admitted_workspace_bytes: 0,
                    trace: None,
                };
                dec_check_eff.admit_workspace(
                    readback_dec_id.as_str(),
                    probed_dec_bound,
                    report,
                )?;

                // Decode candidate back to upright pixels through the exact admitted readback decoder.
                let mut dec_job = readback_dec_cfg.dyn_job();
                dec_job.set_limits(*dec_resources.limits());
                dec_job.set_pulse(dec_resources.pulse().clone());
                dec_job.set_orientation(zencodec::OrientationHint::Correct);
                let preferred = [cmp_fmt.clone()];
                let decoder = dec_job
                    .into_decoder(Cow::Borrowed(encoded.data()), &preferred)
                    .map_err(|e| {
                        classify_backend_error(
                            Stage::Verify,
                            Failure::BackendFailure,
                            "Coding::Verify readback decoder construction failed",
                            e,
                            eff,
                            Some(report),
                        )
                    })?;
                eff.check_stop(Stage::Verify)?;
                let decoded = decoder.decode().map_err(|e| {
                    classify_backend_error(
                        Stage::Verify,
                        Failure::BackendFailure,
                        "Coding::Verify readback decode execution failed",
                        e,
                        eff,
                        Some(report),
                    )
                })?;
                eff.check_stop(Stage::Verify)?;
                let cand_raw = decoded.pixels();

                // Verify upright dimensions, view HDR signaling, and SDR interpretation BEFORE shortcut.
                if cand_raw.width() != ref_w || cand_raw.height() != ref_h {
                    return Err(at!(EngineError::simple(
                        Stage::Verify,
                        Failure::CorruptOutput,
                        alloc::format!(
                            "Coding::Verify readback upright dimensions {}x{} do not match reference {}x{}",
                            cand_raw.width(),
                            cand_raw.height(),
                            ref_w,
                            ref_h,
                        ),
                    )));
                }
                validate_sdr_verify_view(&cand_raw, "decoded candidate")?;
                let cand_src_fmt = effective_format_with_source_color(
                    cand_raw.format(),
                    &probe_info.source_color,
                )?;
                validate_sdr_verify_interpretation(&cand_src_fmt, "authoritative candidate")?;

                let cand_raw_bytes =
                    (cand_raw.row_bytes() as u64).saturating_mul(u64::from(cand_raw.height()));
                let cand_conv_bytes = if cand_src_fmt == cmp_fmt {
                    0
                } else {
                    cmp_raster_bytes
                };
                if let Some(max_mem) = orig_limits.max_memory_bytes
                    && pre_dec_live
                        .saturating_add(cand_raw_bytes)
                        .saturating_add(cand_conv_bytes)
                        > max_mem
                {
                    return Err(at!(EngineError::simple(
                        Stage::Verify,
                        Failure::ResourceLimit,
                        "Coding::Verify decoded candidate conversion exceeds max_memory_bytes",
                    )));
                }

                let cand_buf: Option<PixelBuf>;
                let cand_view = if cand_src_fmt == cmp_fmt {
                    cand_raw
                } else {
                    let b = convert_pixel_view_with_src_format(
                        cand_raw,
                        &cand_src_fmt,
                        cmp_fmt.clone(),
                        eff,
                        report,
                    )?;
                    cand_buf = Some(b);
                    cand_buf.as_ref().expect("just set").as_view()
                };

                let score_held = live_ref_hold
                    .saturating_add(retained_bytes)
                    .saturating_add(trial_bytes)
                    .saturating_add(cand_raw_bytes)
                    .saturating_add(cand_conv_bytes);
                let score_resources = make_remaining_resources(score_held, false)?;

                let observed = match prepared.as_mut() {
                    Some(p) => p.score_candidate_f64(cand_view, &score_resources)?,
                    None => reg
                        .scorer
                        .score_f64(ref_view.clone(), cand_view, &score_resources)?,
                };
                if !observed.is_finite() {
                    return Err(at!(EngineError::simple(
                        Stage::Verify,
                        Failure::BackendFailure,
                        "MetricScorer returned non-finite scalar score",
                    )));
                }

                eff.trace_event(SelectionEvent::MetricMeasured {
                    metric: target.metric,
                    target: target.value,
                    observed: observed as f32,
                    attempt,
                });
                report.verify_attempts = attempt;

                let better_obs = match best_observed {
                    None => true,
                    Some((prev_obs, _)) => match target.metric {
                        Metric::ButteraugliMax => observed < *prev_obs,
                        Metric::Ssimulacra2 | Metric::ZensimA | Metric::ZensimB => {
                            observed > *prev_obs
                        }
                    },
                };
                if better_obs {
                    *best_observed = Some((observed, eff_q));
                }

                let passed = target.metric.satisfies_f64(observed, target_f64);
                if passed {
                    let replace = match best_passing {
                        None => true,
                        Some((prev_enc, _, prev_q)) => {
                            eff_q < *prev_q
                                || ((eff_q - *prev_q).abs() < 1e-6
                                    && encoded.data().len() < prev_enc.data().len())
                        }
                    };
                    if replace {
                        *best_passing = Some((encoded, observed, eff_q));
                    }
                }
                Ok(passed)
            };

            let mut fail_lo: Option<(f32, u32)> = None;
            let mut pass_hi: Option<(f32, u32)> = None;

            // Probe 1: calibrated seed.
            let seed_q = calibrated_aim_seed(target).clamp(Q_MIN, Q_MAX);
            let (seed_key, seed_eff_q) =
                resolve_effective_verify_setting(offer.factory.config(), seed_q)?;
            tested_keys.push(seed_key);
            if run_trial(
                seed_q,
                seed_eff_q,
                &mut attempts,
                &mut best_passing,
                &mut best_observed,
                &mut eff,
                &mut report,
            )? {
                pass_hi = Some((seed_q, seed_key));
            } else {
                fail_lo = Some((seed_q, seed_key));
            }

            // Probe 2: endpoint bracketing while budget remains, deduplicated by effective setting.
            if attempts < max_attempts {
                if let Some((hi, _)) = pass_hi {
                    if (hi - Q_MIN) >= Q_TOL {
                        let (min_key, min_eff_q) =
                            resolve_effective_verify_setting(offer.factory.config(), Q_MIN)?;
                        if !tested_keys.contains(&min_key) {
                            tested_keys.push(min_key);
                            if run_trial(
                                Q_MIN,
                                min_eff_q,
                                &mut attempts,
                                &mut best_passing,
                                &mut best_observed,
                                &mut eff,
                                &mut report,
                            )? {
                                pass_hi = Some((Q_MIN, min_key));
                            } else {
                                fail_lo = Some((Q_MIN, min_key));
                            }
                        }
                    }
                } else if let Some((lo, _)) = fail_lo
                    && (Q_MAX - lo) >= Q_TOL
                {
                    let (max_key, max_eff_q) =
                        resolve_effective_verify_setting(offer.factory.config(), Q_MAX)?;
                    if !tested_keys.contains(&max_key) {
                        tested_keys.push(max_key);
                        if run_trial(
                            Q_MAX,
                            max_eff_q,
                            &mut attempts,
                            &mut best_passing,
                            &mut best_observed,
                            &mut eff,
                            &mut report,
                        )? {
                            pass_hi = Some((Q_MAX, max_key));
                        } else {
                            fail_lo = Some((Q_MAX, max_key));
                        }
                    }
                }
            }

            // Probes 3..=max_attempts: bisect observed [fail_lo, pass_hi] bracket without ever
            // spending a trial on an already-evaluated effective encoder setting.
            while attempts < max_attempts {
                let (Some((lo, lo_key)), Some((hi, hi_key))) = (fail_lo, pass_hi) else {
                    break;
                };
                if (hi - lo) < Q_TOL {
                    break;
                }
                let mid = (0.5 * (lo + hi)).clamp(Q_MIN, Q_MAX);
                let (mid_key, mid_eff_q) =
                    resolve_effective_verify_setting(offer.factory.config(), mid)?;
                if mid_key == lo_key {
                    fail_lo = Some((mid, lo_key));
                    continue;
                }
                if mid_key == hi_key {
                    pass_hi = Some((mid, hi_key));
                    continue;
                }
                if tested_keys.contains(&mid_key) {
                    break;
                }
                tested_keys.push(mid_key);
                if run_trial(
                    mid,
                    mid_eff_q,
                    &mut attempts,
                    &mut best_passing,
                    &mut best_observed,
                    &mut eff,
                    &mut report,
                )? {
                    pass_hi = Some((mid, mid_key));
                } else {
                    fail_lo = Some((mid, mid_key));
                }
            }

            // Check cancellation before committing/returning the selected candidate.
            eff.check_stop(Stage::Verify)?;

            best_passing.ok_or_else(|| {
                let obs_note = match best_observed {
                    Some((obs, q)) => alloc::format!(" (best observed {obs:.4} at q={q:.1})"),
                    None => alloc::string::String::new(),
                };
                at!(EngineError::simple(
                    Stage::Verify,
                    Failure::TargetUnmet,
                    alloc::format!(
                        "Coding::Verify exhausted {} attempt(s) without meeting {} target {}{}",
                        attempts,
                        target.metric.as_token(),
                        target.value,
                        obs_note,
                    ),
                )
                .with_diagnostics(report.clone(), eff.trace.clone()))
            })?
        };
        // `prepared`, `ref_buf`, and `upright_buf` are now explicitly dropped!

        let preserve_resources = make_remaining_resources(
            live_pre_bytes.saturating_add(accepted.data().len() as u64),
            false,
        )?;
        eff.resources = preserve_resources;
        self.verify_preserve_bytes_readback(
            intent,
            offer.format,
            metadata,
            accepted.data(),
            &mut eff,
            &mut report,
        )?;
        eff.check_stop(Stage::Verify)?;

        report.route = Some(RouteKind::Raster);
        report.output_format = Some(offer.format);
        report.encoder = Some(offer.id.clone());
        report.verified_score = Some(score_f64 as f32);
        report.verified_score_f64 = Some(score_f64);
        report.verified_quality = Some(selected_q);
        eff.trace_event(SelectionEvent::Selected {
            id: offer.id.clone(),
            route: RouteKind::Raster,
        });

        Ok(Completion {
            output: Encoded::image(accepted.into_vec(), offer.format),
            decisions: Box::new(OperationReport::default()),
            report,
            trace: eff.trace,
        })
    }

    /// Enforce Decision 2 postcondition shared across both ordinary and `Verify` still encode paths:
    /// selects a decoder with a proven header-probe bound through active `Routing`, binds its exact
    /// probe execution, and verifies every requested EXIF/XMP/ICC byte payload survived verbatim.
    #[allow(clippy::too_many_arguments)]
    pub(super) fn verify_preserve_bytes_readback(
        &self,
        intent: &OutputIntent,
        format: ImageFormat,
        effective_meta: &Metadata,
        encoded_bytes: &[u8],
        eff: &mut EffectiveRun,
        report: &mut RouteReport,
    ) -> EngineResult<()> {
        if !intent.metadata.requires_byte_exact_payloads() {
            return Ok(());
        }
        let needs_verify = effective_meta.exif.as_ref().is_some_and(|b| !b.is_empty())
            || effective_meta.xmp.as_ref().is_some_and(|b| !b.is_empty())
            || effective_meta
                .icc_profile
                .as_ref()
                .is_some_and(|b| !b.is_empty());
        if !needs_verify {
            return Ok(());
        }
        eff.check_stop(Stage::Verify)?;
        if !eff.routing.permits_input_format(format) {
            return Err(at!(EngineError::simple(
                Stage::Verify,
                Failure::PolicyRefusal,
                "MetadataPolicy::PreserveBytes readback format is denied by active Routing",
            )));
        }
        let key = RuleKey::ImageDecode(format);
        let ranked = eff.routing.rank_candidates(
            &key,
            self.codecs
                .factories::<ImageDecodeRole>(&format)
                .map(|entry| (entry.id.clone(), entry)),
        );
        let mut selected_dec = None;
        let mut last_err = None;
        for (dec_id, dec_entry) in ranked {
            let pb =
                qualified_still_probe_bound(dec_entry.factory.as_ref(), encoded_bytes.len() as u64);
            let mut probe_report = report.clone();
            match eff.admit_workspace(dec_id.as_str(), pb, &mut probe_report) {
                Ok(()) => {
                    *report = probe_report;
                    selected_dec = Some(Arc::clone(&dec_entry.factory));
                    break;
                }
                Err(e) => {
                    last_err = Some(e);
                    if !eff.routing.allows_fallback(&key) {
                        return Err(last_err.unwrap());
                    }
                }
            }
        }
        let dec_cfg = selected_dec.ok_or_else(|| {
            last_err.unwrap_or_else(|| {
                at!(EngineError::simple(
                    Stage::Verify,
                    Failure::UnsupportedEffect,
                    "MetadataPolicy::PreserveBytes requires an eligible workspace-admissible decoder to verify byte-exact metadata retention",
                ))
            })
        })?;
        let mut probe_job = dec_cfg.dyn_job();
        probe_job.set_limits(*eff.resources.limits());
        probe_job.set_pulse(eff.resources.pulse().clone());
        let readback = probe_job.probe(encoded_bytes).map_err(|e| {
            classify_backend_error(
                Stage::Verify,
                Failure::CorruptOutput,
                "encoded output failed MetadataPolicy::PreserveBytes readback probe",
                e,
                eff,
                Some(report),
            )
        })?;
        eff.check_stop(Stage::Verify)?;
        if let Some(expected) = effective_meta.exif.as_deref().filter(|b| !b.is_empty())
            && readback.embedded_metadata.exif.as_deref() != Some(expected)
        {
            return Err(at!(EngineError::simple(
                Stage::Verify,
                Failure::UnsupportedEffect,
                "encoder did not preserve EXIF bytes verbatim under MetadataPolicy::PreserveBytes",
            )));
        }
        if let Some(expected) = effective_meta.xmp.as_deref().filter(|b| !b.is_empty())
            && readback.embedded_metadata.xmp.as_deref() != Some(expected)
        {
            return Err(at!(EngineError::simple(
                Stage::Verify,
                Failure::UnsupportedEffect,
                "encoder did not preserve XMP bytes verbatim under MetadataPolicy::PreserveBytes",
            )));
        }
        if let Some(expected) = effective_meta
            .icc_profile
            .as_deref()
            .filter(|b| !b.is_empty())
            && readback.source_color.icc_profile.as_deref() != Some(expected)
        {
            return Err(at!(EngineError::simple(
                Stage::Verify,
                Failure::UnsupportedEffect,
                "encoder did not preserve ICC profile bytes verbatim under MetadataPolicy::PreserveBytes",
            )));
        }
        Ok(())
    }
}
