use super::*;

/// Resolve an unset output format to the job API's documented default.
///
/// `CodecIntent::format == None` is "context-dependent" in zencodecs, and the
/// selector treats it like `FormatChoice::Auto`. The job envelope contract
/// (JSON-JOB-SPEC.md, `encode.format`) is: default `keep` (match the source
/// format), or `auto` when a `quality_profile` is set (imageflow-compatible).
/// Without this a JPEG job with no format/extension/encode node came back as
/// whatever the auto-selector liked best (JPEG XL when compiled in).
pub(crate) fn resolve_default_format(intent: &mut zencodecs::CodecIntent) {
    if intent.format.is_none() {
        intent.format = Some(if intent.quality_profile.is_some() {
            zencodecs::FormatChoice::Auto
        } else {
            zencodecs::FormatChoice::Keep
        });
    }
}

/// Fold explicit per-codec encode nodes into the codec intent.
///
/// The node's presence forces the output format (unless the caller already
/// chose one), and its decision-level params flow into the per-codec hint
/// map that `FormatDecision` consumes (`quality`, `effort`, `speed`,
/// `distance`, `min_quality`). Params the decision layer cannot express yet
/// (progressive, subsampling, quant tables, …) require native
/// `CodecConfig` boxes — the W10 remainder tracked in IMAGEFLOW-PARITY.md.
pub(crate) fn apply_encode_node_intent(
    nodes: &[Box<dyn zennode::NodeInstance>],
    intent: &mut zencodecs::CodecIntent,
) {
    use zencodec::ImageFormat as F;

    // Pass 1: a QualityIntentNode in the node list (format=/qp=/quality=/
    // accept.* keys) fills every intent field the builder left unset —
    // previously the node was only honored when the CALLER extracted it.
    for node in nodes {
        if node.schema().id != "zencodecs.quality_intent" {
            continue;
        }
        let Some(qin) = node
            .as_any()
            .downcast_ref::<zencodecs::zennode_defs::QualityIntentNode>()
        else {
            continue;
        };
        let ni = qin.to_codec_intent();
        if intent.format.is_none() {
            intent.format = ni.format;
        }
        if intent.quality_profile.is_none() {
            intent.quality_profile = ni.quality_profile;
        }
        if intent.quality_fallback.is_none() {
            intent.quality_fallback = ni.quality_fallback;
        }
        if intent.quality_dpr.is_none() {
            intent.quality_dpr = ni.quality_dpr;
        }
        if intent.lossless.is_none() {
            intent.lossless = ni.lossless;
        }
        if intent.allowed == zencodecs::CodecIntent::default().allowed {
            intent.allowed = ni.allowed;
        }
        merge_hints(&mut intent.hints, &ni.hints);
    }

    // Pass 2: explicit per-codec encode nodes.
    for node in nodes {
        let (format, hint_params): (F, &[(&str, &str)]) = match node.schema().id {
            "zenjpeg.encode" | "zenjpeg.encode_mozjpeg" => {
                (F::Jpeg, &[("quality", "quality"), ("effort", "effort")])
            }
            "zenpng.encode" => (
                F::Png,
                &[
                    ("png_quality", "quality"),
                    ("min_quality", "min_quality"),
                    ("effort", "effort"),
                ],
            ),
            "zenwebp.encode_lossy" => (F::WebP, &[("quality", "quality"), ("effort", "effort")]),
            "zenwebp.encode_lossless" => (F::WebP, &[("effort", "effort")]),
            "zengif.encode" => (F::Gif, &[("quality", "quality")]),
            "zenavif.encode" => (
                F::Avif,
                &[
                    ("quality", "quality"),
                    ("speed", "speed"),
                    ("effort", "effort"),
                ],
            ),
            "zenjxl.encode" => (
                F::Jxl,
                &[
                    ("jxl_quality", "quality"),
                    ("distance", "distance"),
                    ("effort", "effort"),
                ],
            ),
            "zentiff.encode" => (F::Tiff, &[]),
            "zenbitmaps.encode_bmp" => (F::Bmp, &[]),
            _ => continue,
        };

        if intent.format.is_none() {
            intent.format = Some(zencodecs::FormatChoice::Specific(format));
        }
        if node.schema().id == "zenwebp.encode_lossless" && intent.lossless.is_none() {
            intent.lossless = Some(zencodecs::intent::BoolKeep::True);
        }

        let hints = match format {
            F::Jpeg => &mut intent.hints.jpeg,
            F::Png => &mut intent.hints.png,
            F::WebP => &mut intent.hints.webp,
            F::Avif => &mut intent.hints.avif,
            F::Jxl => &mut intent.hints.jxl,
            F::Gif => &mut intent.hints.gif,
            _ => continue,
        };
        for (param, hint_key) in hint_params {
            let Some(v) = node.get_param(param) else {
                continue;
            };
            let text = match v {
                zennode::ParamValue::F32(f) => alloc::format!("{f}"),
                zennode::ParamValue::I32(i) => alloc::format!("{i}"),
                zennode::ParamValue::U32(u) => alloc::format!("{u}"),
                _ => continue,
            };
            hints.entry((*hint_key).into()).or_insert(text);
        }
    }
}

/// Fill unset entries of `dst` per-codec hint maps from `src`.
pub(super) fn merge_hints(
    dst: &mut zencodecs::intent::PerCodecHints,
    src: &zencodecs::intent::PerCodecHints,
) {
    for (d, s) in [
        (&mut dst.jpeg, &src.jpeg),
        (&mut dst.png, &src.png),
        (&mut dst.webp, &src.webp),
        (&mut dst.avif, &src.avif),
        (&mut dst.jxl, &src.jxl),
        (&mut dst.gif, &src.gif),
    ] {
        for (k, v) in s {
            d.entry(k.clone()).or_insert_with(|| v.clone());
        }
    }
}

/// Per-codec `quality`/`effort` hints from the resolved decision, parsed.
///
/// These override the generic calibrated values on the encode request. The
/// per-codec keys apply on the encoder's generic quality scale for now —
/// exact native-unit mapping needs the per-codec `CodecConfig` boxes (the
/// W10 remainder tracked in IMAGEFLOW-PARITY.md).
pub(crate) fn decision_hint_overrides(
    decision: &zencodecs::FormatDecision,
) -> (Option<f32>, Option<u32>) {
    let hints = decision.hints_for_format();
    let q = hints.get("quality").and_then(|s| s.parse::<f32>().ok());
    let e = hints.get("effort").and_then(|s| s.parse::<u32>().ok());
    (q, e)
}

pub(super) fn codec_peak_floor(
    estimate: &zencodecs::ResourceEstimate,
    width: u32,
    height: u32,
    format: &crate::format::PixelFormat,
) -> u64 {
    let frame = (width as u64)
        .saturating_mul(height as u64)
        .saturating_mul(format.layout().bytes_per_pixel().max(4) as u64);
    frame
        .max(estimate.peak_memory_bytes_est().unwrap_or(0))
        .max(estimate.peak_memory_bytes_max().unwrap_or(0))
}

/// Transcode an animated input through a per-frame node pipeline.
///
/// Every frame is decoded (composited to full canvas by the decoder),
/// pushed through a pipeline compiled from `nodes`, and fed to the target
/// format's animation encoder — frame timing and loop count carry over.
///
/// Returns `Ok(None)` when the target format has no animation encoder
/// (static formats like JPEG); callers fall back to single-frame behavior.
/// Shared by [`ImageJob`] and the imageflow-compat executor.
///
/// `control` is the operation's one control. The decoder and encoder jobs hold
/// it, so they stop inside a frame; the route also checks it between frames and
/// in each frame's pipeline. The same Pulse also reaches each native call. A stop anywhere is
/// [`PipeError::Stopped`], and nothing runs after it: not the next frame,
/// not the static fallback.
#[allow(clippy::too_many_arguments)] // crate-internal plumbing
pub(crate) fn transcode_animated_nodes(
    data: &[u8],
    registry: &zencodecs::AllowedFormats,
    codec_limits: Option<&zencodecs::Limits>,
    codec_config: Option<&zencodecs::config::CodecConfig>,
    nodes: &[Box<dyn zennode::NodeInstance>],
    converters: &[&dyn NodeConverter],
    target_format: zencodec::ImageFormat,
    quality: f32,
    lossless: bool,
    effort: Option<u32>,
    control: &zencodec::SharedPulse,
    limits: Option<&Limits>,
) -> crate::PipeResult<Option<(Vec<u8>, u32, u32)>> {
    // Animation decoder (frames arrive composited at canvas size).
    let mut decode_request = zencodecs::DecodeRequest::new(data)
        .with_registry(*registry)
        .with_pulse(control.clone());
    if let Some(cfg) = codec_config {
        decode_request = decode_request.with_codec_config(cfg);
    }
    if let Some(cl) = codec_limits {
        decode_request = decode_request.with_limits(*cl);
    }
    let input_live = (data.len() as u64).saturating_mul(2);
    let mut probed_frames = None;
    let decode_peak = if let Some(max) = limits.and_then(|l| l.max_memory_bytes) {
        let input_info = at_crate!(decode_request.probe()).map_err_at(codec_err_to_pipe)?;
        probed_frames = input_info.frame_count();
        let decode = at_crate!(decode_request.estimate()).map_err_at(codec_err_to_pipe)?;
        let peak = codec_peak_floor(
            &decode,
            input_info.width,
            input_info.height,
            &crate::format::RGBA8_SRGB,
        );
        // Animated AVIF retains separate native color and alpha decoders
        // across the sequence, including their per-worker scratch.
        let peak = if input_info.format == zencodec::ImageFormat::Avif && input_info.has_alpha {
            peak.saturating_mul(2)
        } else {
            peak
        };
        let live = input_live.saturating_add(peak);
        if live > max {
            return Err(at!(PipeError::LimitExceeded(alloc::format!(
                "estimated animation decode peak {live} bytes exceeds limit {max}"
            ))));
        }
        Some(peak)
    } else {
        None
    };
    let decoder =
        at_crate!(decode_request.animation_frame_decoder()).map_err_at(codec_err_to_pipe)?;
    let info = decoder.info().clone();
    let loop_count = decoder.loop_count();
    let (in_w, in_h) = (info.width, info.height);

    // Output dimensions come from the compiled pipeline's estimate, so the
    // encoder canvas matches whatever geometry the nodes apply per frame.
    let crate::bridge::CompileResult { graph, .. } = crate::bridge::compile_nodes(
        nodes,
        converters,
        in_w,
        in_h,
        #[cfg(feature = "std")]
        None,
    )?;
    let mut est_sources = hashbrown::HashMap::new();
    est_sources.insert(
        0,
        crate::graph::SourceInfo {
            width: in_w,
            height: in_h,
            format: crate::format::RGBA8_SRGB,
        },
    );
    let mut estimate = graph.estimate(&est_sources)?;
    let out_w = estimate.output_width.max(1);
    let out_h = estimate.output_height.max(1);

    // Animation encoder for the target — absent (static format) means the
    // caller keeps its single-frame behavior.
    let mut encode_request = zencodecs::EncodeRequest::new(target_format)
        .with_quality(quality)
        .with_registry(*registry)
        .with_loop_count(loop_count)
        .with_pulse(control.clone());
    if lossless {
        encode_request = encode_request.with_lossless(true);
    }
    if let Some(e) = effort {
        encode_request = encode_request.with_effort(e);
    }
    if let Some(cfg) = codec_config {
        encode_request = encode_request.with_codec_config(cfg);
    }
    if let Some(cl) = codec_limits {
        encode_request = encode_request.with_limits(*cl);
    }

    // EncodeRequest's estimate borrows the configured job. Defer any refusal
    // until we know the target actually has an animation encoder.
    let output_format = crate::format::RGBA8_SRGB;
    let encode_estimate =
        decode_peak.map(|_| encode_request.estimate(out_w, out_h, output_format.clone()));
    let encoder = match encode_request.animation_frame_encoder(out_w, out_h) {
        Ok(enc) => enc,
        // A stop is the operation's refusal, not a static target.
        Err(e) => {
            if let Some(reason) = crate::error::codec_stop_reason(e.error()) {
                return Err(at!(PipeError::Stopped(reason)));
            }
            return Ok(None);
        }
    };

    let mut max_frames = limits.and_then(|l| l.max_frames);
    if let Some(cl) = codec_limits {
        if let Some(mf) = cl.max_frames {
            max_frames = Some(max_frames.map_or(mf, |cur| cur.min(mf)));
        }
        if let Some(max_total) = cl.max_total_pixels {
            let per_frame = (in_w as u64).saturating_mul(in_h as u64).max(1);
            let allowed_frames = (max_total / per_frame).min(u32::MAX as u64) as u32;
            max_frames = Some(max_frames.map_or(allowed_frames, |cur| cur.min(allowed_frames)));
        }
    }
    if let Some(limits) = limits {
        if let (Some(decode_peak), Some(encode_estimate)) = (decode_peak, encode_estimate) {
            let frames = info
                .frame_count()
                .max(decoder.frame_count())
                .max(probed_frames)
                .or(max_frames)
                .ok_or_else(|| {
                    at!(PipeError::LimitExceeded(
                    "animation memory admission requires a declared frame count or a frame limit"
                        .into()
                ))
                })?;
            limits.check_frames(frames)?;
            max_frames = Some(frames);
            let encode = at_crate!(encode_estimate).map_err_at(codec_err_to_pipe)?;
            let encode_peak = codec_peak_floor(&encode, out_w, out_h, &output_format);

            // The source retains a native canvas, the per-frame pipeline
            // owns its clone, and conversion can overlap both with the
            // RowSink buffer. JXL can produce four f32 channels.
            let source_bpp = match info.format {
                zencodec::ImageFormat::Jxl => 16,
                zencodec::ImageFormat::Avif | zencodec::ImageFormat::Png => 8,
                _ => 4,
            };
            let source_copies = (in_w as u64 * in_h as u64).saturating_mul(2 * source_bpp);
            let output_canvas = (out_w as u64 * out_h as u64).saturating_mul(4);
            // Allow a whole converted canvas beside the sink canvas. Reserve
            // up to twice the raw frame plus chunk overhead for each encoded
            // frame, including an overlapping copy during muxing.
            let encoded = output_canvas.saturating_mul(2).saturating_add(4096);
            let mut retained = encoded.saturating_mul(2);
            if matches!(
                target_format,
                zencodec::ImageFormat::Avif
                    | zencodec::ImageFormat::Jxl
                    | zencodec::ImageFormat::Png
            ) {
                // These encoders retain raw frames until finish. Allow
                // the original frame and a converted or optimized copy.
                retained = retained.saturating_add(output_canvas.saturating_mul(2));
            }
            let animation_scratch = match target_format {
                // APNG's optimizer can evaluate up to three disposal
                // choices with SOURCE and OVER trials. Keep their canvases
                // and the compressor pool live beside the retained frames.
                // A 32x32 resize used 6,584 KiB beyond the composed plan
                // before this allowance.
                zencodec::ImageFormat::Png => {
                    (8u64 << 20).saturating_add(output_canvas.saturating_mul(16))
                }
                // The native AVIF sequence encoder exceeded the composed
                // still bounds by 2,456 KiB on the 32x32 resize witness.
                zencodec::ImageFormat::Avif => 4 << 20,
                _ => 0,
            };
            estimate.add_streaming(
                input_live
                    .saturating_add(decode_peak)
                    .saturating_add(encode_peak)
                    .saturating_add(source_copies)
                    .saturating_add(output_canvas.saturating_mul(2))
                    .saturating_add(animation_scratch)
                    .saturating_add(retained.saturating_mul(u64::from(frames))),
            );
        }
        estimate.check(limits)?;
    }

    let output = crate::animation::transcode_with_pulse_and_limits(
        decoder,
        encoder,
        out_w,
        out_h,
        output_format,
        |frame_src, _idx| Ok(crate::bridge::build_pipeline(frame_src, nodes, converters)?.source),
        Some(control.as_pulse()),
        max_frames,
    )?;

    Ok(Some((output.into_vec(), out_w, out_h)))
}

impl<'a> ImageJob<'a> {
    /// Decode input bytes to a pixel [`Source`].
    pub(super) fn decode_source(
        &self,
        data: &[u8],
        info: &zencodec::ImageInfo,
    ) -> crate::PipeResult<Box<dyn Source>> {
        let _ = info; // may use for format negotiation later

        // Try streaming decode first, fall back to full-frame.
        match self.decode_request(data).build_streaming_decoder() {
            Ok(decoder) => {
                let decoder_source = crate::codec::DecoderSource::new(decoder)?;
                Ok(Box::new(decoder_source))
            }
            Err(e) => {
                if let Some(reason) = crate::error::codec_stop_reason(e.error()) {
                    return Err(at!(PipeError::Stopped(reason)));
                }
                let decoded = at_crate!(self.decode_request(data).decode_full_frame())
                    .map_err_at(codec_err_to_pipe)?;

                let source =
                    crate::sources::MaterializedSource::from_pixel_buf(decoded.into_buffer())?;
                Ok(Box::new(source))
            }
        }
    }

    /// Decode with HDR reconstruction: apply the gain map at decode time to
    /// produce HDR pixels (RIAPI `hdr=reconstruct`). `target_headroom` in
    /// stops; `None` = full headroom. Supported where the decoder implements
    /// reconstruction (JPEG UltraHDR and HEIC today) — other formats error loudly.
    #[cfg(feature = "job-ultrahdr")]
    pub(super) fn decode_source_reconstruct_hdr(
        &self,
        data: &[u8],
        target_headroom: Option<f32>,
    ) -> crate::PipeResult<(Box<dyn Source>, zencodec::ImageInfo)> {
        let codec_limits = self.limits.as_ref().map(Limits::to_codec_limits);
        let mut request = zencodecs::DecodeRequest::new(data)
            .with_registry(self.registry)
            .reconstruct_gain_map_hdr(target_headroom);
        if let Some(ref config) = self.codec_config {
            request = request.with_codec_config(config);
        }
        if let Some(cl) = codec_limits {
            request = request.with_limits(cl);
        }
        request = request.with_pulse(self.control());
        let decoded = at_crate!(request.decode_full_frame()).map_err_at(codec_err_to_pipe)?;
        let info = decoded.info().clone();
        let source = crate::sources::MaterializedSource::from_pixel_buf(decoded.into_buffer())?;
        Ok((Box::new(source), info))
    }

    /// Decode source AND extract gain map in one call.
    ///
    /// Returns `(base_source, Option<SidecarStream>)`. The gain map is
    /// wrapped as a SidecarStream for the orchestration layer to track
    /// through geometry transforms.
    #[cfg(feature = "job-ultrahdr")]
    pub(super) fn decode_source_with_gainmap(
        &self,
        data: &[u8],
    ) -> crate::PipeResult<(Box<dyn Source>, Option<crate::sidecar::SidecarStream>)> {
        let codec_limits = self.limits.as_ref().map(Limits::to_codec_limits);
        let mut request = zencodecs::DecodeRequest::new(data)
            .with_registry(self.registry)
            .with_gain_map_extraction(true);

        if let Some(ref config) = self.codec_config {
            request = request.with_codec_config(config);
        }
        if let Some(cl) = codec_limits {
            request = request.with_limits(cl);
        }
        request = request.with_pulse(self.control());

        let (decoded, gain_map) =
            at_crate!(request.decode_gain_map()).map_err_at(codec_err_to_pipe)?;

        // Convert base image to Source.
        let source = crate::sources::MaterializedSource::from_pixel_buf(decoded.into_buffer())?;

        // Convert gain map to SidecarStream.
        let sidecar = gain_map
            .map(
                |gm| -> Result<crate::sidecar::SidecarStream, whereat::At<PipeError>> {
                    let gm_w = gm.gain_map.width;
                    let gm_h = gm.gain_map.height;
                    let gm_channels = gm.gain_map.channels;
                    let params = gm.params(); // extract before moving data

                    // Determine pixel format from channel count. The transfer is
                    // **Linear**, not Srgb (#41): gain-map bytes are log2-quantized
                    // gain, not color samples (ultrahdr-core's own GainMap doc), and
                    // the layout pipeline is transfer-aware — an Srgb tag would run
                    // the sidecar resize through the sRGB EOTF/OETF round-trip,
                    // resampling gain values in the wrong space and corrupting them
                    // on every resized Preserve job. Linear means the resampler
                    // interpolates the encoded values directly, matching how the
                    // reference implementations (Skia SkGainmapShader, libultrahdr)
                    // sample gain maps.
                    let gm_format = if gm_channels == 1 {
                        crate::format::PixelFormat::new(
                            zenpixels::SampleLayout::GRAY8,
                            zenpixels::ColorSpace::GRAY_LINEAR,
                        )
                        .map_err(|error| at!(PipeError::Op(error.to_string())))?
                    } else {
                        crate::format::PixelFormat::new(
                            zenpixels::SampleLayout::RGB8,
                            zenpixels::ColorSpace::LINEAR_SRGB,
                        )
                        .map_err(|error| at!(PipeError::Op(error.to_string())))?
                    };

                    let gm_source = crate::sources::MaterializedSource::from_data(
                        gm.gain_map.data,
                        gm_w,
                        gm_h,
                        gm_format,
                    );

                    Ok(crate::sidecar::SidecarStream {
                        source: Box::new(gm_source),
                        width: gm_w,
                        height: gm_h,
                        kind: crate::sidecar::SidecarKind::GainMap { params },
                    })
                },
            )
            .transpose()?;

        Ok((Box::new(source), sidecar))
    }

    /// Whether the nodes re-orient the pixels: a `zenlayout.orient` node with a
    /// concrete non-identity EXIF value (2-8). The identity value `1` and the
    /// autorotate sentinel `0` leave the stored pixels as they are (the sentinel
    /// is not resolved when the geometry is compiled), so the source
    /// orientation still has to reach the encoder.
    pub(super) fn renders_orientation(&self) -> bool {
        self.nodes.iter().any(|n| {
            n.schema().id == "zenlayout.orient"
                && n.get_param("orientation")
                    .and_then(|v| v.as_i32())
                    .is_some_and(|o| (2..=8).contains(&o))
        })
    }

    /// Apply CMS transform if configured and needed.
    ///
    /// - `Preserve`: skip transform for wide gamut (P3, Rec.2020 via CICP).
    ///   Only convert unknown vendor ICC profiles to sRGB.
    /// - `SrgbCompat`: convert non-sRGB to sRGB (loose matching).
    /// - `SceneReferred`: convert non-sRGB to sRGB (strict matching).
    /// - `None`: no CMS at all.
    #[cfg(feature = "std")]
    pub(super) fn apply_cms(
        &self,
        source: Box<dyn Source>,
        info: &zencodec::ImageInfo,
        raw_data: &[u8],
    ) -> crate::PipeResult<Box<dyn Source>> {
        let cms_mode = match self.cms_mode {
            CmsMode::None => return Ok(source),
            CmsMode::Preserve => {
                // In Preserve mode, keep wide-gamut CICP (BT.2020 / Display-P3)
                // and any embedded ICC profile untouched so pixels and embedded
                // color metadata stay consistent through the pipeline (and
                // `zencodecs::color_fit` converts for ICC-less targets).
                if let Some(cicp) = info.source_color.cicp {
                    match cicp.color_primaries {
                        9 | 12 => return Ok(source), // BT.2020 or Display P3
                        _ => {}
                    }
                }
                if info
                    .source_color
                    .icc_profile
                    .as_deref()
                    .is_some_and(|b| !b.is_empty())
                {
                    return Ok(source);
                }
                zencodecs::CmsMode::SceneReferred
            }
            CmsMode::SrgbCompat => zencodecs::CmsMode::Compat,
            CmsMode::SceneReferred => zencodecs::CmsMode::SceneReferred,
        };

        // Check if transform is needed via zencodecs CMS module.
        let transform_icc = if info.format == zencodec::ImageFormat::Png {
            // PNG: the decoded colour (cICP over iCCP when both are present,
            // PNG-3 §4.3, decided by the decoder's colour authority) first;
            // the gAMA/cHRM/cICP chunks in the raw data are the fallback.
            let from_icc = zencodecs::cms::srgb_transform_icc(&info.source_color, None, cms_mode);
            let from_png = zencodecs::cms::png_srgb_transform_icc(raw_data, cms_mode);
            from_icc.or(from_png)
        } else {
            zencodecs::cms::srgb_transform_icc(&info.source_color, None, cms_mode)
        };

        let Some((src_icc, dst_icc)) = transform_icc else {
            return Ok(source); // Already sRGB
        };

        // Build and apply the transform.
        let format = source.format();
        let layout = format.layout();
        let alpha = format.color().alpha();
        let dst_icc_arc: std::sync::Arc<[u8]> = std::sync::Arc::from(dst_icc.as_slice());
        let icc_format = |profile| {
            zenpixels::ColorSpace::from_icc(profile, alpha, zenpixels::RenderingIntent::Perceptual)
                .and_then(|color| crate::format::PixelFormat::new(layout, color))
        };
        let Ok(src_fmt) = icc_format(std::sync::Arc::from(src_icc.as_slice())) else {
            return Ok(source);
        };
        let Ok(dst_fmt) = icc_format(std::sync::Arc::clone(&dst_icc_arc)) else {
            return Ok(source);
        };

        let transform = {
            use crate::CmsBackend as _;
            crate::Lcms.build_transform(&src_fmt, &dst_fmt, None)
        };

        match transform {
            Ok(row_transform) => {
                let transformed = crate::sources::IccTransformSource::from_transform(
                    source,
                    row_transform,
                    dst_icc_arc,
                );
                Ok(Box::new(transformed))
            }
            Err(e) => Err(at!(PipeError::Op(alloc::format!(
                "CMS transform failed: {e:?}"
            )))),
        }
    }

    /// Encode the streaming pipeline output.
    pub(super) fn stream_encode(
        &self,
        mut output: crate::orchestrate::StreamingOutput,
        decision: &zencodecs::FormatDecision,
        preserve_carrier_orientation: bool,
        reconstructed_hdr: bool,
    ) -> crate::PipeResult<EncodeResult> {
        let mut source = output.source;
        let w = source.width();
        let h = source.height();
        let format = source.format();

        // Handle alpha removal for formats that don't support it (JPEG).
        let target_format = decision.format;
        // Reconstructed linear-float HDR targeted at integer-PQ HDR formats
        // (PNG / AVIF) encodes as 16-bit BT.2100 PQ (CICP 9/16/0/full).
        if reconstructed_hdr
            && format.layout().sample() == zenpixels::SampleType::F32
            && crate::format::format_transfer(&format) == crate::Transfer::Linear
            && matches!(
                target_format,
                zencodec::ImageFormat::Png | zencodec::ImageFormat::Avif
            )
        {
            let white = format
                .diffuse_white()
                .unwrap_or(zenpixels::DiffuseWhite::BT2408);
            let (pq_layout, pq_alpha) = if crate::format::format_has_alpha(&format) {
                (
                    zenpixels::SampleLayout::RGBA16,
                    zenpixels::AlphaMode::Straight,
                )
            } else {
                (zenpixels::SampleLayout::RGB16, zenpixels::AlphaMode::None)
            };
            let pq_fmt = zenpixels::PixelFormat::new(
                pq_layout,
                zenpixels::ColorSpace::rgb(
                    zenpixels::Primaries::Bt2020,
                    zenpixels::Transfer::Pq,
                    zenpixels::SignalRange::Full,
                    pq_alpha,
                    None,
                ),
            )
            .map_err(|e| at!(PipeError::Op(e.to_string())))?;
            if let Some(conv) =
                crate::ops::RowConverterOp::with_diffuse_white(format.clone(), pq_fmt, white)
            {
                source = Box::new(
                    crate::sources::TransformSource::new(source).push_boxed(Box::new(conv)),
                );
                let meta = output.metadata.get_or_insert_with(zencodec::Metadata::none);
                meta.icc_profile = None;
                meta.cicp = Some(zencodec::Cicp::new(9, 16, 0, true));
            }
        }
        let format = source.format();
        // HDR keeps its alpha for now. zencodecs tone-maps inside the encoder, and a matte
        // only means something after that. Opaque HDR encodes, translucent HDR refuses.
        let hdr = matches!(
            crate::format::format_transfer(&format),
            crate::Transfer::Pq | crate::Transfer::Hlg(_)
        );
        let format_has_alpha = crate::format::format_has_alpha(&format);
        let has_alpha_slot = format.layout().order().has_alpha_slot();
        let needs_alpha_removal =
            !target_format.supports_alpha() && (format_has_alpha || has_alpha_slot) && !hdr;

        if needs_alpha_removal {
            let matte = decision.matte.unwrap_or([255, 255, 255]);
            if format_has_alpha {
                // Composite onto the requested matte color in linear light while
                // preserving native bit depth and primaries when possible.
                if let Some(op) = crate::ops::MatteFlattenOp::for_format(
                    format.clone(),
                    matte,
                    crate::ops::MatteBlend::Linear,
                ) {
                    source = Box::new(crate::sources::TransformSource::new(source).push(op));
                } else {
                    if format != crate::format::RGBA8_SRGB {
                        let conv = crate::ops::RowConverterOp::new(
                            format.clone(),
                            crate::format::RGBA8_SRGB,
                        )
                        .ok_or_else(|| {
                            at!(PipeError::Op(alloc::format!(
                                "no conversion from {format:?} to composite on a matte"
                            )))
                        })?;
                        source = Box::new(
                            crate::sources::TransformSource::new(source).push_boxed(Box::new(conv)),
                        );
                    }
                    let op = crate::ops::MatteFlattenOp::new(matte[0], matte[1], matte[2]);
                    source = Box::new(crate::sources::TransformSource::new(source).push(op));
                }
            } else {
                // Opaque 4-channel pixels (AlphaMode::Opaque): strip the unused
                // alpha slot while preserving the source color space (including
                // opaque ICC profiles under CmsMode::Preserve).
                let rgb_same_color = crate::format::PixelFormat::new(
                    zenpixels::SampleLayout::new(
                        format.layout().sample(),
                        zenpixels::ChannelOrder::Rgb,
                    ),
                    format
                        .color()
                        .clone()
                        .with_alpha(zenpixels::AlphaMode::None),
                )
                .map_err(|error| at!(PipeError::Op(error.to_string())))?;
                if let Some(conv) = crate::ops::RowConverterOp::new(format.clone(), rgb_same_color)
                    .or_else(|| {
                        crate::ops::RowConverterOp::new(format.clone(), crate::format::RGB8_SRGB)
                    })
                {
                    source = Box::new(
                        crate::sources::TransformSource::new(source).push_boxed(Box::new(conv)),
                    );
                }
            }
        }

        let src_format = source.format();
        let control = self.control();

        let mut encode_request = self.encode_request(decision, preserve_carrier_orientation);
        if let Some(meta) = output.metadata.clone() {
            encode_request = encode_request.with_metadata(meta);
        }

        #[cfg(feature = "io")]
        if let Some(policy) = self.output_policy {
            if output.sidecar.is_some() {
                // A gain map is assembled from the whole image (MPF/tmap/jhgm).
                return Err(at!(PipeError::Codec(Box::new(
                    zencodec::UnsupportedOperation::GainMapEncode
                ))));
            }
            return self.planned_encode(
                encode_request,
                source,
                (w, h),
                target_format,
                policy,
                output.metadata.as_ref(),
            );
        }

        // Prepare gain map data for re-embedding (if sidecar was preserved).
        // These live outside the encode_request borrow scope. Gated on
        // `job-ultrahdr`: without it there is never a gain-map sidecar.
        #[cfg(feature = "job-ultrahdr")]
        let gain_map_data = output.sidecar.map(|sidecar| {
            let crate::sidecar::SidecarKind::GainMap { ref params } = sidecar.kind;
            // GainMapMetadata is a type alias for zencodec::GainMapParams
            // since ultrahdr-core 0.5 — the sidecar params ARE the metadata.
            let metadata = params.clone();
            // Repack to the tight 1- or 3-channel layout GainMap consumers
            // expect. The channel count follows the ISO 21496-1 metadata,
            // not pixel inspection; a resized sidecar comes out of the
            // layout pipeline expanded to RGBA with stride padding.
            let (width, height) = (sidecar.width(), sidecar.height());
            let src_ch = sidecar.format().layout().channels();
            let channels: u8 = if metadata.channels().is_multichannel() {
                3
            } else {
                1
            };
            let out_ch = channels as usize;
            let mut data =
                alloc::vec::Vec::with_capacity(width as usize * height as usize * out_ch);
            for y in 0..height as usize {
                let row_start = y * sidecar.stride();
                let row = &sidecar.data()[row_start..row_start + width as usize * src_ch];
                for px in row.chunks_exact(src_ch) {
                    for c in 0..out_ch {
                        data.push(px[c.min(src_ch - 1)]);
                    }
                }
            }
            let gain_map = zencodecs::GainMap {
                data,
                width,
                height,
                channels,
            };
            (gain_map, metadata)
        });

        // Attach gain map to encoder if the target format supports it.
        // Formats without gain map support (PNG, WebP, GIF, BMP, etc.)
        // silently drop the gain map — no error.
        let target_supports_gainmap = matches!(
            target_format,
            zencodec::ImageFormat::Jpeg | zencodec::ImageFormat::Avif | zencodec::ImageFormat::Jxl
        );
        #[cfg(feature = "job-ultrahdr")]
        if target_supports_gainmap && let Some((ref gm, ref meta)) = gain_map_data {
            encode_request = encode_request.with_gain_map(zencodecs::GainMapSource::Precomputed {
                gain_map: gm,
                metadata: meta,
            });
        }

        // When a gain map is present, use one-shot encode (gain map embedding
        // requires full-frame access for MPF/tmap/jhgm assembly).
        // Otherwise, try streaming encode with one-shot fallback.
        #[cfg(feature = "job-ultrahdr")]
        let has_gain_map_data = gain_map_data.is_some();
        #[cfg(not(feature = "job-ultrahdr"))]
        let has_gain_map_data = {
            let _ = target_supports_gainmap;
            false
        };
        let streaming_result = if has_gain_map_data {
            None // Force one-shot path
        } else {
            match encode_request.build_streaming_encoder(w, h) {
                Ok(enc) => Some(enc),
                Err(e) => {
                    if let Some(reason) = crate::error::codec_stop_reason(e.error()) {
                        return Err(at!(PipeError::Stopped(reason)));
                    }
                    None
                }
            }
        };
        match streaming_result {
            Some(streaming_enc) => {
                let mut sink =
                    crate::codec::EncoderSink::from_streaming(streaming_enc.encoder, src_format);
                crate::execute_with_pulse(source.as_mut(), &mut sink, Some(control.as_pulse()))?;
                let encode_output = sink
                    .take_output()
                    .ok_or_else(|| at!(PipeError::Op("encoder produced no output".to_string())))?;

                Ok(EncodeResult {
                    io_id: self.encode_io_id,
                    bytes: encode_output.data().to_vec(),
                    width: w,
                    height: h,
                    format: target_format,
                    mime_type: target_format.mime_type().to_string(),
                    extension: target_format.extension().to_string(),
                })
            }
            None => {
                // One-shot encode (full-frame materialize), preserving lossless,
                // effort, metadata, metadata_policy, codec_config, limits, and pulse.
                let materialized = crate::sources::MaterializedSource::from_source_with_pulse(
                    source,
                    Some(control.as_pulse()),
                )?;
                let pixels = at_crate!(zenpixels::PixelView::new(
                    materialized.data(),
                    materialized.width(),
                    materialized.height(),
                    materialized.stride(),
                    &src_format,
                ))
                .map_err_at(|e| PipeError::Codec(Box::new(e)))?;

                let mut oneshot_request =
                    self.encode_request(decision, preserve_carrier_orientation);
                if let Some(meta) = output.metadata {
                    oneshot_request = oneshot_request.with_metadata(meta);
                }

                // Re-attach gain map for one-shot encode (only if format supports it).
                #[cfg(feature = "job-ultrahdr")]
                if target_supports_gainmap && let Some((ref gm, ref meta)) = gain_map_data {
                    oneshot_request =
                        oneshot_request.with_gain_map(zencodecs::GainMapSource::Precomputed {
                            gain_map: gm,
                            metadata: meta,
                        });
                }

                let encode_output =
                    at_crate!(oneshot_request.encode(pixels)).map_err_at(codec_err_to_pipe)?;

                Ok(EncodeResult {
                    io_id: self.encode_io_id,
                    bytes: encode_output.data().to_vec(),
                    width: materialized.width(),
                    height: materialized.height(),
                    format: target_format,
                    mime_type: target_format.mime_type().to_string(),
                    extension: target_format.extension().to_string(),
                })
            }
        }
    }
}

/// Normalize to RGBA while retaining channel precision and color interpretation.
///
/// Adding alpha must not quantize an identity job before the encoder receives it.
/// Processing nodes remain responsible for their own format negotiation.
/// Whether `format` carries an orientation tag (`EXIF` / container transform)
/// so [`OrientationMode::PreserveCarrier`] can avoid raster rotation.
pub(super) fn target_supports_orientation_carrier(format: zencodec::ImageFormat) -> bool {
    matches!(
        format,
        zencodec::ImageFormat::Jpeg
            | zencodec::ImageFormat::Png
            | zencodec::ImageFormat::WebP
            | zencodec::ImageFormat::Avif
            | zencodec::ImageFormat::Jxl
            | zencodec::ImageFormat::Tiff
    )
}

/// Map an upright pixel coordinate `(x, y)` back to stored raster coordinates
/// for a stored image of size `(stored_w, stored_h)`.
pub(super) fn upright_to_stored_pos(
    o: zencodec::Orientation,
    x: u32,
    y: u32,
    stored_w: u32,
    stored_h: u32,
) -> (u32, u32) {
    match o {
        zencodec::Orientation::FlipH => (stored_w - 1 - x, y),
        zencodec::Orientation::Rotate180 => (stored_w - 1 - x, stored_h - 1 - y),
        zencodec::Orientation::FlipV => (x, stored_h - 1 - y),
        zencodec::Orientation::Transpose => (y, x),
        zencodec::Orientation::Rotate90 => (y, stored_h - 1 - x),
        zencodec::Orientation::Rotate270 => (stored_w - 1 - y, x),
        zencodec::Orientation::Transverse => (stored_w - 1 - y, stored_h - 1 - x),
        _ => (x, y),
    }
}

/// Transpose transposable nodes from upright display coordinates into stored-row
/// coordinates for [`OrientationMode::PreserveCarrier`].
///
/// Returns `None` if any node cannot cleanly commute with `orientation` (e.g.
/// overlays, watermarks, asymmetric spatial ops, or explicit orientation nodes),
/// causing the job to fall back transparently to [`OrientationMode::Bake`].
pub(super) fn transpose_nodes_for_stored_orientation(
    nodes: &[Box<dyn zennode::NodeInstance>],
    orientation: zencodec::Orientation,
    mut cur_stored_w: u32,
    mut cur_stored_h: u32,
) -> Option<Vec<Box<dyn zennode::NodeInstance>>> {
    let swaps = orientation.swaps_axes();
    let mut out = Vec::with_capacity(nodes.len());

    for node in nodes {
        let id = node.schema().id;
        let mut cloned = node.clone_boxed();

        match id {
            // Pure resize / constrain: swap target width/height when orientation swaps axes.
            "zenresize.resize" | "zenresize.constrain" | "zenlayout.constrain" => {
                // Non-default asymmetric gravity or padding cannot commute cleanly without
                // transforming gravity; only commute plain resize/constrain without gravity.
                if cloned
                    .get_param("gravity")
                    .as_ref()
                    .and_then(|v| v.as_str())
                    .is_some_and(|s| !s.is_empty())
                {
                    return None;
                }
                if swaps {
                    for (wk, hk) in [("w", "h"), ("width", "height"), ("maxwidth", "maxheight")] {
                        let w = cloned.get_param(wk);
                        let h = cloned.get_param(hk);
                        if w.is_some() || h.is_some() {
                            if let Some(hv) = h {
                                cloned.set_param(wk, hv);
                            }
                            if let Some(wv) = w {
                                cloned.set_param(hk, wv);
                            }
                        }
                    }
                }
                if let Some(w) = cloned
                    .get_param("w")
                    .or_else(|| cloned.get_param("width"))
                    .and_then(|v| v.as_u32())
                    .filter(|&v| v > 0)
                {
                    cur_stored_w = w;
                }
                if let Some(h) = cloned
                    .get_param("h")
                    .or_else(|| cloned.get_param("height"))
                    .and_then(|v| v.as_u32())
                    .filter(|&v| v > 0)
                {
                    cur_stored_h = h;
                }
            }
            // Pixel-unit crop: map upright rect into stored coordinates via D4 inverse.
            "zenlayout.crop" => {
                let units_param = cloned.get_param("units");
                let units_is_px = units_param
                    .as_ref()
                    .and_then(|v| v.as_str())
                    .is_none_or(|u| u.is_empty() || u == "px" || u == "pixels");
                if !units_is_px {
                    return None;
                }
                let x_param = cloned.get_param("x")?;
                let y_param = cloned.get_param("y")?;
                let ux = x_param
                    .as_u32()
                    .or_else(|| x_param.as_i32().and_then(|v| u32::try_from(v).ok()))?;
                let uy = y_param
                    .as_u32()
                    .or_else(|| y_param.as_i32().and_then(|v| u32::try_from(v).ok()))?;
                let (w_key, w) = if let Some(v) = cloned.get_param("w").and_then(|v| v.as_u32()) {
                    ("w", v)
                } else {
                    ("width", cloned.get_param("width").and_then(|v| v.as_u32())?)
                };
                let (h_key, h) = if let Some(v) = cloned.get_param("h").and_then(|v| v.as_u32()) {
                    ("h", v)
                } else {
                    (
                        "height",
                        cloned.get_param("height").and_then(|v| v.as_u32())?,
                    )
                };
                if w == 0 || h == 0 || cur_stored_w == 0 || cur_stored_h == 0 {
                    return None;
                }
                let (up_w, up_h) = orientation.output_dimensions(cur_stored_w, cur_stored_h);
                if ux.checked_add(w)? > up_w || uy.checked_add(h)? > up_h {
                    return None;
                }
                let p0 = upright_to_stored_pos(orientation, ux, uy, cur_stored_w, cur_stored_h);
                let p1 = upright_to_stored_pos(
                    orientation,
                    ux + w - 1,
                    uy + h - 1,
                    cur_stored_w,
                    cur_stored_h,
                );
                let sx = p0.0.min(p1.0);
                let sy = p0.1.min(p1.1);
                let sw = p0.0.abs_diff(p1.0) + 1;
                let sh = p0.1.abs_diff(p1.1) + 1;
                if x_param.as_u32().is_some() {
                    cloned.set_param("x", zennode::ParamValue::U32(sx));
                    cloned.set_param("y", zennode::ParamValue::U32(sy));
                } else {
                    cloned.set_param("x", zennode::ParamValue::I32(sx as i32));
                    cloned.set_param("y", zennode::ParamValue::I32(sy as i32));
                }
                cloned.set_param(w_key, zennode::ParamValue::U32(sw));
                cloned.set_param(h_key, zennode::ParamValue::U32(sh));
                cur_stored_w = sw;
                cur_stored_h = sh;
            }
            // Per-pixel / codec / directive nodes commute freely with orientation.
            "zenpipe.remove_alpha"
            | "zenpipe.add_alpha"
            | "zenpipe.riapi.icc"
            | "zenpipe.riapi.hdr"
            | "zenpipe.riapi.frame"
            | "zenjpeg.encode"
            | "zenpng.encode"
            | "zenwebp.encode"
            | "zenwebp.encode_lossy"
            | "zenwebp.encode_lossless"
            | "zenavif.encode"
            | "zenjxl.encode"
            | "zentiff.encode" => {}
            // Any other node (orient, overlay, watermark, asymmetric spatial filter,
            // canvas extend, etc.) falls back cleanly to Bake.
            _ => return None,
        }

        out.push(cloned);
    }

    Some(out)
}

pub(super) fn ensure_rgba(source: Box<dyn Source>) -> crate::PipeResult<Box<dyn Source>> {
    let src_format = source.format();

    // Build a target that matches the source primaries and transfer function
    // with RGBA layout at the same channel precision. Sources with no active
    // transparency keep `AlphaMode::Opaque` so opaque wide-gamut / ICC images
    // aren't misclassified as translucent downstream.
    let target_alpha = if crate::format::format_has_alpha(&src_format) {
        src_format.color().alpha()
    } else {
        zenpixels::AlphaMode::Opaque
    };
    let target_layout =
        zenpixels::SampleLayout::new(src_format.layout().sample(), zenpixels::ChannelOrder::Rgba);
    let target_color = match src_format.color() {
        zenpixels::ColorSpace::Gray {
            transfer,
            range,
            diffuse_white: white,
            ..
        } => zenpixels::ColorSpace::rgb(
            zenpixels::Primaries::Bt709,
            *transfer,
            *range,
            target_alpha,
            *white,
        ),
        other => other.clone().with_alpha(target_alpha),
    };
    let target = crate::format::PixelFormat::new(target_layout, target_color)
        .map_err(|error| at!(PipeError::Op(error.to_string())))?;

    if src_format == target {
        return Ok(source);
    }
    if let Some(converter) = crate::ops::RowConverterOp::new(src_format, target) {
        let transform =
            crate::sources::TransformSource::new(source).push_boxed(Box::new(converter));
        Ok(Box::new(transform))
    } else {
        Ok(source)
    }
}

/// Get raw bytes for an io_id from the IO map.
pub fn get_io_bytes(io: &HashMap<i32, IoSlot>, io_id: i32) -> Option<&[u8]> {
    match io.get(&io_id) {
        Some(IoSlot::Input(data)) => Some(data.as_slice()),
        _ => None,
    }
}
