use super::*;

pub(super) fn parse_geometry_node(
    src: ImageId,
    map: &serde_json::Map<String, Value>,
) -> PipeResult<GeometryOp> {
    if map.len() != 1 {
        return Err(bad_json(
            "geometry payload must be a single-key tagged object",
        ));
    }
    let (k, v) = map.iter().next().expect("len == 1");
    match k.as_str() {
        "orient" => {
            let name = v
                .as_str()
                .ok_or_else(|| bad_json("geometry.orient must be a D4 orientation string"))?;
            let orientation = match name {
                "identity" => Orientation::Identity,
                "flip_h" => Orientation::FlipH,
                "rotate180" => Orientation::Rotate180,
                "flip_v" => Orientation::FlipV,
                "transpose" => Orientation::Transpose,
                "rotate90" => Orientation::Rotate90,
                "transverse" => Orientation::Transverse,
                "rotate270" => Orientation::Rotate270,
                other => return Err(bad_json(alloc::format!("unknown orientation '{other}'"))),
            };
            Ok(GeometryOp::Orient { src, orientation })
        }
        "crop" => {
            let m = v
                .as_object()
                .ok_or_else(|| bad_json("geometry.crop must be an object"))?;
            check_allowed_keys(m, &["x", "y", "width", "height"], "geometry.crop")?;
            let rect = Rect::new(
                req_u32(m, "x", "crop")?,
                req_u32(m, "y", "crop")?,
                req_u32(m, "width", "crop")?,
                req_u32(m, "height", "crop")?,
            );
            Ok(GeometryOp::Crop { src, rect })
        }
        "resize" => {
            let m = v
                .as_object()
                .ok_or_else(|| bad_json("geometry.resize must be an object"))?;
            check_allowed_keys(
                m,
                &["width", "height", "kernel", "linear_light"],
                "geometry.resize",
            )?;
            let width = opt_u32(m, "width", "resize")?;
            let height = opt_u32(m, "height", "resize")?;
            let kernel = parse_kernel_opt(m.get("kernel"))?;
            let linear_light = opt_bool(m, "linear_light", "geometry.resize")?.unwrap_or(true);
            Ok(GeometryOp::Resize {
                src,
                width,
                height,
                kernel,
                linear_light,
            })
        }
        "constrain" => {
            let m = v
                .as_object()
                .ok_or_else(|| bad_json("geometry.constrain must be an object"))?;
            check_allowed_keys(
                m,
                &[
                    "mode",
                    "width",
                    "height",
                    "kernel",
                    "linear_light",
                    "canvas_color",
                ],
                "geometry.constrain",
            )?;
            let mode = match opt_str(m, "mode", "geometry.constrain")? {
                None | Some("within") => ConstraintMode::Within,
                Some("fit") => ConstraintMode::Fit,
                Some("fit_crop") => ConstraintMode::FitCrop,
                Some("within_crop") => ConstraintMode::WithinCrop,
                Some("aspect_crop") => ConstraintMode::AspectCrop,
                Some("fit_pad") => ConstraintMode::FitPad,
                Some("within_pad") => ConstraintMode::WithinPad,
                Some("pad_within") => ConstraintMode::PadWithin,
                Some("distort") => ConstraintMode::Distort,
                Some(o) => return Err(bad_json(alloc::format!("unknown constrain mode '{o}'"))),
            };
            let w = opt_u32(m, "width", "constrain")?;
            let h = opt_u32(m, "height", "constrain")?;
            let mut c = match (w, h) {
                (Some(w), Some(h)) => Constraint::new(mode, w, h),
                (Some(w), None) => Constraint::width_only(mode, w),
                (None, Some(h)) => Constraint::height_only(mode, h),
                (None, None) => {
                    return Err(bad_json("geometry.constrain requires width and/or height"));
                }
            };
            if let Some([r, g, b, a]) = parse_rgba_opt(m.get("canvas_color"))? {
                c = c.canvas_color(zenlayout::CanvasColor::Srgb { r, g, b, a });
            }
            let kernel = parse_kernel_opt(m.get("kernel"))?;
            let linear_light = opt_bool(m, "linear_light", "geometry.constrain")?.unwrap_or(true);
            Ok(GeometryOp::Constrain {
                src,
                constraint: c,
                kernel,
                linear_light,
            })
        }
        "canvas" => {
            let m = v
                .as_object()
                .ok_or_else(|| bad_json("geometry.canvas must be an object"))?;
            check_allowed_keys(
                m,
                &["width", "height", "offset_x", "offset_y", "fill"],
                "geometry.canvas",
            )?;
            let canvas = Size::new(
                req_u32(m, "width", "canvas")?,
                req_u32(m, "height", "canvas")?,
            );
            let offset_x = opt_i32(m, "offset_x", "geometry.canvas")?.unwrap_or(0);
            let offset_y = opt_i32(m, "offset_y", "geometry.canvas")?.unwrap_or(0);
            let fill_rgba = parse_rgba_opt(m.get("fill"))?.unwrap_or([0, 0, 0, 255]);
            Ok(GeometryOp::ExtendCanvas {
                src,
                canvas,
                offset_x,
                offset_y,
                fill_rgba,
            })
        }
        other => Err(bad_json(alloc::format!("unknown geometry op '{other}'"))),
    }
}

pub(super) fn parse_filter_node(
    src: ImageId,
    map: &serde_json::Map<String, Value>,
) -> PipeResult<FilterNodeOp> {
    if map.len() != 1 {
        return Err(bad_json(
            "filter payload must be a single-key tagged object",
        ));
    }
    let (k, v) = map.iter().next().expect("len == 1");
    match k.as_str() {
        "exposure" => {
            let m = v
                .as_object()
                .ok_or_else(|| bad_json("filter.exposure must be an object"))?;
            check_allowed_keys(m, &["stops"], "filter.exposure")?;
            Ok(FilterNodeOp::Exposure {
                src,
                stops: req_f32(m, "stops", "exposure")?,
            })
        }
        "contrast" => {
            let m = v
                .as_object()
                .ok_or_else(|| bad_json("filter.contrast must be an object"))?;
            check_allowed_keys(m, &["amount"], "filter.contrast")?;
            Ok(FilterNodeOp::Contrast {
                src,
                amount: req_f32(m, "amount", "contrast")?,
            })
        }
        "saturation" => {
            let m = v
                .as_object()
                .ok_or_else(|| bad_json("filter.saturation must be an object"))?;
            check_allowed_keys(m, &["amount"], "filter.saturation")?;
            Ok(FilterNodeOp::Saturation {
                src,
                amount: req_f32(m, "amount", "saturation")?,
            })
        }
        "vibrance" => {
            let m = v
                .as_object()
                .ok_or_else(|| bad_json("filter.vibrance must be an object"))?;
            check_allowed_keys(m, &["amount"], "filter.vibrance")?;
            Ok(FilterNodeOp::Vibrance {
                src,
                amount: req_f32(m, "amount", "vibrance")?,
            })
        }
        "blur" => {
            let m = v
                .as_object()
                .ok_or_else(|| bad_json("filter.blur must be an object"))?;
            check_allowed_keys(m, &["sigma"], "filter.blur")?;
            Ok(FilterNodeOp::Blur {
                src,
                sigma: req_f32(m, "sigma", "blur")?,
            })
        }
        "sharpen" => {
            let m = v
                .as_object()
                .ok_or_else(|| bad_json("filter.sharpen must be an object"))?;
            check_allowed_keys(m, &["amount", "radius"], "filter.sharpen")?;
            Ok(FilterNodeOp::Sharpen {
                src,
                amount: req_f32(m, "amount", "sharpen")?,
                radius: opt_f32(m, "radius", "filter.sharpen")?.unwrap_or(1.0),
            })
        }
        "grayscale" => {
            let m = v
                .as_object()
                .ok_or_else(|| bad_json("filter.grayscale must be an empty object"))?;
            check_allowed_keys(m, &[], "filter.grayscale")?;
            Ok(FilterNodeOp::Grayscale { src })
        }
        "sepia" => {
            let m = v
                .as_object()
                .ok_or_else(|| bad_json("filter.sepia must be an object"))?;
            check_allowed_keys(m, &["amount"], "filter.sepia")?;
            let amount = opt_f32(m, "amount", "filter.sepia")?.unwrap_or(1.0);
            Ok(FilterNodeOp::Sepia { src, amount })
        }
        "zennode" => {
            let m = v
                .as_object()
                .ok_or_else(|| bad_json("filter.zennode must be an object"))?;
            check_allowed_keys(m, &["id", "params"], "filter.zennode")?;
            let id = m
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_json("filter.zennode requires string 'id'"))?;
            let params_val = m
                .get("params")
                .cloned()
                .unwrap_or_else(|| Value::Object(Default::default()));
            let params = parse_zennode_filter_params(id, &params_val)?;
            Ok(FilterNodeOp::Zennode {
                src,
                schema_id: id.into(),
                params,
            })
        }
        other if other.starts_with("zenfilters.") => {
            let params = parse_zennode_filter_params(other, v)?;
            Ok(FilterNodeOp::Zennode {
                src,
                schema_id: other.into(),
                params,
            })
        }
        other => Err(bad_json(alloc::format!("unknown filter op '{other}'"))),
    }
}

fn parse_zennode_filter_params(id: &str, v: &Value) -> PipeResult<zennode::ParamMap> {
    let map = v
        .as_object()
        .ok_or_else(|| bad_json(alloc::format!("filter '{id}' params must be an object")))?;
    let mut out = zennode::ParamMap::new();
    for (k, val) in map {
        let pv = match val {
            Value::Bool(b) => zennode::ParamValue::Bool(*b),
            Value::Number(n) => {
                if let Some(i) = n.as_i64() {
                    if let Ok(i32v) = i32::try_from(i) {
                        zennode::ParamValue::I32(i32v)
                    } else {
                        zennode::ParamValue::F32(i as f32)
                    }
                } else if let Some(u) = n.as_u64() {
                    if let Ok(u32v) = u32::try_from(u) {
                        zennode::ParamValue::U32(u32v)
                    } else {
                        zennode::ParamValue::F32(u as f32)
                    }
                } else {
                    let f = n.as_f64().ok_or_else(|| {
                        bad_json(alloc::format!("invalid numeric param '{k}' on '{id}'"))
                    })?;
                    zennode::ParamValue::F32(f as f32)
                }
            }
            Value::String(s) => zennode::ParamValue::Str(s.clone()),
            Value::Array(arr) => {
                let mut floats = Vec::with_capacity(arr.len());
                for item in arr {
                    let f = item.as_f64().ok_or_else(|| {
                        bad_json(alloc::format!(
                            "array param '{k}' on '{id}' must contain numbers"
                        ))
                    })?;
                    floats.push(f as f32);
                }
                zennode::ParamValue::F32Array(floats)
            }
            _ => {
                return Err(bad_json(alloc::format!(
                    "unsupported param value type for '{k}' on '{id}'"
                )));
            }
        };
        out.insert(k.clone(), pv);
    }
    Ok(out)
}

pub(super) fn parse_composite_node(
    canvas: ImageId,
    foreground: ImageId,
    map: &serde_json::Map<String, Value>,
) -> PipeResult<CompositeOp> {
    check_allowed_keys(
        map,
        &["foreground", "x", "y", "opacity", "blend"],
        "composite",
    )?;
    let x = opt_i32(map, "x", "composite")?.unwrap_or(0);
    let y = opt_i32(map, "y", "composite")?.unwrap_or(0);
    let opacity = opt_f32(map, "opacity", "composite")?.unwrap_or(1.0);
    let blend = match opt_str(map, "blend", "composite")? {
        None | Some("source_over") => BlendKind::SourceOver,
        Some("copy") => BlendKind::Copy,
        Some("multiply") => BlendKind::Multiply,
        Some("screen") => BlendKind::Screen,
        Some(o) => return Err(bad_json(alloc::format!("unknown composite.blend '{o}'"))),
    };
    Ok(CompositeOp {
        canvas,
        foreground,
        x,
        y,
        opacity,
        blend,
    })
}

pub(super) fn parse_make_gain_map_node(
    base: ImageId,
    alternate: ImageId,
    map: &serde_json::Map<String, Value>,
) -> PipeResult<MakeGainMapOp> {
    check_allowed_keys(map, &["alternate", "primaries", "white"], "make_gain_map")?;
    let primaries = match opt_str(map, "primaries", "make_gain_map")? {
        None | Some("bt709") | Some("srgb") => Primaries::Bt709,
        Some("display_p3") => Primaries::DisplayP3,
        Some("bt2020") => Primaries::Bt2020,
        Some(o) => return Err(bad_json(alloc::format!("unknown primaries '{o}'"))),
    };
    let white = match opt_f32(map, "white", "make_gain_map")? {
        None => DiffuseWhite::BT2408,
        Some(n) => DiffuseWhite::new(n)
            .ok_or_else(|| bad_json("make_gain_map.white must be positive finite nits"))?,
    };
    Ok(MakeGainMapOp {
        base,
        alternate,
        primaries,
        white,
    })
}

pub(super) fn parse_encode_node(src: ImageId, payload: &Value) -> PipeResult<EncodeNodeOp> {
    let map = payload
        .as_object()
        .ok_or_else(|| bad_json("encode payload must be an object"))?;
    check_allowed_keys(
        map,
        &[
            "output",
            "format",
            "allow",
            "video_codec",
            "coding",
            "effort",
            "chroma",
            "alpha",
            "orientation",
            "color",
            "tone_map",
            "gain_map",
            "metadata",
            "sequence",
            "tracks",
            "publication",
            "codec_options",
        ],
        "encode",
    )?;
    let slot_str = map
        .get("output")
        .and_then(Value::as_str)
        .ok_or_else(|| bad_json("encode requires string 'output' slot"))?;
    let slot = SlotName::new(slot_str).map_err(|e| bad_json(e.to_string()))?;

    let fmt_str = map
        .get("format")
        .and_then(Value::as_str)
        .ok_or_else(|| bad_json("encode requires string 'format'"))?;

    let target = match fmt_str {
        "keep" => {
            if map.contains_key("video_codec") {
                return Err(bad_json("'video_codec' cannot be used with format='keep'"));
            }
            TargetFormat::Keep
        }
        "auto" => {
            let allow = map
                .get("allow")
                .and_then(Value::as_array)
                .ok_or_else(|| bad_json("format='auto' requires non-empty 'allow' list"))?;
            let mut fmts = Vec::with_capacity(allow.len());
            for a in allow {
                let s = a
                    .as_str()
                    .ok_or_else(|| bad_json("encode.allow entries must be format strings"))?;
                fmts.push(parse_image_format_name(s)?);
            }
            TargetFormat::Auto(
                FormatPreferences::ordered(fmts).map_err(|e| bad_json(e.error().message()))?,
            )
        }
        #[cfg(feature = "media")]
        "mp4" | "webm" | "ivf" => {
            let container = match fmt_str {
                "mp4" => ContainerId::Mp4,
                "webm" => ContainerId::Webm,
                "ivf" => ContainerId::Ivf,
                _ => unreachable!(),
            };
            let vc = map
                .get("video_codec")
                .and_then(Value::as_str)
                .ok_or_else(|| {
                    bad_json(alloc::format!(
                        "format='{fmt_str}' requires semantic 'video_codec' ('av1' | 'vp8' | 'vp9')"
                    ))
                })?;
            let codec = match vc {
                "av1" => MediaCodecId::Av1,
                "vp8" => MediaCodecId::Vp8,
                "vp9" => MediaCodecId::Vp9,
                other => {
                    return Err(bad_json(alloc::format!(
                        "unsupported video_codec '{other}'"
                    )));
                }
            };
            TargetFormat::Video { container, codec }
        }
        other => {
            if map.contains_key("video_codec") {
                return Err(bad_json(
                    "'video_codec' is only valid for video container formats ('mp4', 'webm', 'ivf')",
                ));
            }
            TargetFormat::Exact(parse_image_format_name(other)?)
        }
    };

    let mut intent = OutputIntent::new(target);

    if let Some(coding_val) = map.get("coding") {
        intent = intent.with_coding(parse_coding(coding_val)?);
    }
    if let Some(eff_val) = opt_str(map, "effort", "encode")? {
        intent = intent.with_effort(match eff_val {
            "fast" => Effort::Fast,
            "balanced" => Effort::Balanced,
            "thorough" => Effort::Thorough,
            o => return Err(bad_json(alloc::format!("invalid effort '{o}'"))),
        });
    }
    if let Some(ch_val) = map.get("chroma") {
        intent = intent.with_chroma(parse_chroma_policy(ch_val)?);
    }
    if let Some(a_val) = map.get("alpha") {
        intent = intent.with_alpha(parse_alpha_policy(a_val)?);
    }
    if let Some(o_val) = opt_str(map, "orientation", "encode")? {
        intent = intent.with_orientation(match o_val {
            "bake" => OrientationMode::Bake,
            "preserve_stored" => OrientationMode::PreserveStored,
            o => return Err(bad_json(alloc::format!("invalid encode.orientation '{o}'"))),
        });
    }
    if let Some(c_val) = map.get("color") {
        if c_val.as_str() == Some("preserve") {
            intent = intent.with_color(ColorTarget::Preserve);
        } else {
            intent = intent.with_color(ColorTarget::ConvertTo(parse_pixel_format_name(c_val)?));
        }
    }
    if let Some(tm_val) = map.get("tone_map") {
        if tm_val.as_str() == Some("require_compatible") {
            intent = intent.with_tone_map(ToneMapPolicy::RequireCompatible);
        } else if let Some(tm_obj) = tm_val.as_object() {
            check_allowed_keys(tm_obj, &["map_to_sdr"], "encode.tone_map")?;
            if let Some(inner) = tm_obj.get("map_to_sdr").and_then(Value::as_object) {
                intent =
                    intent.with_tone_map(ToneMapPolicy::MapToSdr(parse_tone_map_record(inner)?));
            } else {
                return Err(bad_json(
                    "encode.tone_map must be 'require_compatible' or {'map_to_sdr': {...}}",
                ));
            }
        } else {
            return Err(bad_json("invalid encode.tone_map"));
        }
    }
    if let Some(gm_val) = opt_str(map, "gain_map", "encode")? {
        intent = intent.with_gain_map(match gm_val {
            "preserve" => GainMapEncodePolicy::Preserve,
            "require" => GainMapEncodePolicy::Require,
            "drop" => GainMapEncodePolicy::Drop,
            o => return Err(bad_json(alloc::format!("invalid encode.gain_map '{o}'"))),
        });
    }
    if let Some(m_val) = opt_str(map, "metadata", "encode")? {
        intent = intent.with_metadata(match m_val {
            "web" => MetadataPolicy::Web,
            "preserve" => MetadataPolicy::Preserve,
            "preserve_bytes" => MetadataPolicy::PreserveBytes,
            "color_and_rotation" => MetadataPolicy::ColorAndRotation,
            "strip_all" => MetadataPolicy::StripAll,
            o => return Err(bad_json(alloc::format!("invalid encode.metadata '{o}'"))),
        });
    }
    if let Some(seq_val) = map.get("sequence") {
        intent = intent.with_sequence(parse_sequence_policy(seq_val)?);
    }
    if let Some(tr_val) = map.get("tracks") {
        intent = intent.with_tracks(parse_track_policy(tr_val)?);
    }
    if let Some(pub_val) = opt_str(map, "publication", "encode")? {
        intent = intent.with_publication(match pub_val {
            "verified" => PublicationMode::Verified,
            "incremental" => PublicationMode::Incremental,
            o => return Err(bad_json(alloc::format!("invalid encode.publication '{o}'"))),
        });
    }
    if let Some(opts_val) = map.get("codec_options") {
        intent = intent.with_codec_options(parse_codec_options(opts_val)?);
    }

    intent
        .validate()
        .map_err(|e| bad_json(e.error().message()))?;
    Ok(EncodeNodeOp { src, slot, intent })
}

pub(super) fn parse_coding(val: &Value) -> PipeResult<Coding> {
    if let Some(s) = val.as_str() {
        return match s {
            "auto" => Ok(Coding::Auto),
            "lossless" => Ok(Coding::Lossless),
            "lossless_or_keep" => Ok(Coding::LosslessOrKeep),
            "keep_bytes" => Ok(Coding::KeepBytes),
            "exact_jpeg_round_trip" => Ok(Coding::ExactJpegRoundTrip),
            other => Err(bad_json(alloc::format!("unknown coding '{other}'"))),
        };
    }
    let obj = val
        .as_object()
        .ok_or_else(|| bad_json("coding must be a string or single-key object"))?;
    if obj.len() != 1 {
        return Err(bad_json("coding object must have exactly 1 key"));
    }
    let (k, v) = obj.iter().next().expect("len == 1");
    match k.as_str() {
        "calibrated_quality" => {
            let q = v
                .as_f64()
                .ok_or_else(|| bad_json("calibrated_quality must be a number"))?
                as f32;
            Ok(Coding::CalibratedQuality(q))
        }
        "quality_profile" => {
            let m = v
                .as_object()
                .ok_or_else(|| bad_json("quality_profile must be an object"))?;
            check_allowed_keys(m, &["level", "dpr"], "quality_profile")?;
            let level = match opt_str(m, "level", "quality_profile")? {
                Some("low") => QualityLevel::Low,
                None | Some("good") => QualityLevel::Good,
                Some("high") => QualityLevel::High,
                Some("visually_lossless") => QualityLevel::VisuallyLossless,
                Some(o) => return Err(bad_json(alloc::format!("unknown quality level '{o}'"))),
            };
            let dpr = opt_f32(m, "dpr", "quality_profile")?.unwrap_or(1.0);
            Ok(Coding::QualityProfile { level, dpr })
        }
        "aim_for" => Ok(Coding::AimFor(parse_metric_target(v)?)),
        "verify" => Ok(Coding::Verify(parse_metric_target(v)?)),
        other => Err(bad_json(alloc::format!("unknown coding key '{other}'"))),
    }
}

pub(super) fn parse_metric_target(val: &Value) -> PipeResult<MetricTarget> {
    let m = val
        .as_object()
        .ok_or_else(|| bad_json("metric target must be an object"))?;
    check_allowed_keys(m, &["metric", "revision", "value"], "metric target")?;
    let metric = match m.get("metric").and_then(Value::as_str) {
        Some("ssimulacra2") => Metric::Ssimulacra2,
        Some("butteraugli_max") => Metric::ButteraugliMax,
        Some("zensim_a") => Metric::ZensimA,
        Some("zensim_b") => Metric::ZensimB,
        _ => return Err(bad_json("invalid or missing metric name")),
    };
    let value = req_f32(m, "value", "metric target")?;
    let mut target = MetricTarget::new(metric, value).map_err(|e| bad_json(e.error().message()))?;
    if let Some(rev) = opt_str(m, "revision", "metric target")? {
        target = target.with_revision(rev);
    }
    Ok(target)
}

pub(super) fn parse_sequence_policy(val: &Value) -> PipeResult<SequencePolicy> {
    if val.as_str() == Some("first_presentation") {
        return Ok(SequencePolicy::FirstPresentation);
    }
    let obj = val
        .as_object()
        .ok_or_else(|| bad_json("sequence must be 'first_presentation' or {'preserve': {...}}"))?;
    check_allowed_keys(obj, &["preserve"], "sequence")?;
    let p = obj
        .get("preserve")
        .and_then(Value::as_object)
        .ok_or_else(|| bad_json("sequence.preserve must be an object"))?;
    check_allowed_keys(p, &["timing", "loops"], "sequence.preserve")?;

    let timing = match p.get("timing") {
        None => TimingPolicy::Exact,
        Some(Value::String(s)) if s == "exact" => TimingPolicy::Exact,
        Some(Value::Object(tm)) => {
            check_allowed_keys(tm, &["quantize_endpoints"], "timing")?;
            let qe = tm
                .get("quantize_endpoints")
                .and_then(Value::as_object)
                .ok_or_else(|| bad_json("quantize_endpoints must be an object"))?;
            check_allowed_keys(qe, &["max_boundary_error"], "quantize_endpoints")?;
            let err = parse_rational_duration(
                qe.get("max_boundary_error")
                    .ok_or_else(|| bad_json("quantize_endpoints requires max_boundary_error"))?,
            )?;
            TimingPolicy::QuantizeEndpoints {
                max_boundary_error: err,
            }
        }
        _ => return Err(bad_json("invalid sequence.preserve.timing")),
    };

    let loops = match p.get("loops") {
        None => LoopPolicy::Preserve,
        Some(Value::String(s)) if s == "preserve" => LoopPolicy::Preserve,
        Some(Value::Object(lm)) => {
            check_allowed_keys(lm, &["set"], "loops")?;
            let set_val = lm
                .get("set")
                .ok_or_else(|| bad_json("loops object requires 'set'"))?;
            let lc = match set_val {
                Value::String(s) if s == "unspecified" => LoopCount::Unspecified,
                Value::String(s) if s == "infinite" => LoopCount::Infinite,
                Value::Object(pm) => {
                    check_allowed_keys(pm, &["plays"], "loops.set")?;
                    let plays = req_u32(pm, "plays", "loops.set")?;
                    let nz = NonZeroU32::new(plays)
                        .ok_or_else(|| bad_json("loops.set.plays must be >= 1"))?;
                    LoopCount::Plays(nz)
                }
                _ => return Err(bad_json("invalid loops.set value")),
            };
            LoopPolicy::Set(lc)
        }
        _ => return Err(bad_json("invalid sequence.preserve.loops")),
    };

    Ok(SequencePolicy::Preserve { timing, loops })
}

pub(super) fn parse_track_policy(val: &Value) -> PipeResult<TrackPolicy> {
    if let Some(s) = val.as_str() {
        return match s {
            "preserve" => Ok(TrackPolicy::Preserve),
            "drop_non_video" => Ok(TrackPolicy::DropNonVideo),
            other => Err(bad_json(alloc::format!("invalid tracks policy '{other}'"))),
        };
    }
    let obj = val.as_object().ok_or_else(|| {
        bad_json("tracks must be 'preserve', 'drop_non_video', or {'select': {...}}")
    })?;
    check_allowed_keys(obj, &["select"], "tracks")?;
    let sel = obj
        .get("select")
        .and_then(Value::as_object)
        .ok_or_else(|| bad_json("tracks.select must be an object"))?;
    check_allowed_keys(sel, &["video", "copy"], "tracks.select")?;
    let video = req_u32(sel, "video", "tracks.select")?;
    let mut copy = Vec::new();
    if let Some(copy_val) = sel.get("copy") {
        let arr = copy_val
            .as_array()
            .ok_or_else(|| bad_json("tracks.select.copy must be an array of u32 indices"))?;
        for c in arr {
            let idx = c
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| bad_json("tracks.select.copy must contain u32 indices"))?;
            copy.push(idx);
        }
    }
    Ok(TrackPolicy::Select { video, copy })
}

pub(super) fn parse_codec_options(val: &Value) -> PipeResult<CodecOptions> {
    let obj = val
        .as_object()
        .ok_or_else(|| bad_json("codec_options must be an object keyed by versioned namespace"))?;
    let mut opts = CodecOptions::new();
    for (ns, ns_val) in obj {
        if !ns.contains('/') {
            return Err(bad_json(alloc::format!(
                "codec_options namespace '{ns}' must be versioned (e.g. 'org.imazen.jpeg/v1')"
            )));
        }
        let ns_obj = ns_val
            .as_object()
            .ok_or_else(|| bad_json("codec_options namespace value must be an object"))?;
        check_allowed_keys(ns_obj, &["mode", "values"], "codec_options namespace")?;
        if let Some(mode_s) = opt_str(ns_obj, "mode", "codec_options")? {
            opts.mode = match mode_s {
                "advisory" => OptionMode::Advisory,
                "strict" => OptionMode::Strict,
                o => return Err(bad_json(alloc::format!("invalid codec_options mode '{o}'"))),
            };
        }
        if let Some(vals_v) = ns_obj.get("values") {
            let vals = vals_v
                .as_object()
                .ok_or_else(|| bad_json("codec_options.values must be an object"))?;
            for (k, v) in vals {
                let ov = match v {
                    Value::Bool(b) => OptionValue::Bool(*b),
                    Value::Number(n) => {
                        if let Some(i) = n.as_i64() {
                            OptionValue::Int(i)
                        } else if let Some(f) = n.as_f64() {
                            if !f.is_finite() {
                                return Err(bad_json("codec_options float must be finite"));
                            }
                            OptionValue::Float(f)
                        } else {
                            return Err(bad_json("unsupported number in codec_options"));
                        }
                    }
                    Value::String(s) => OptionValue::Text(s.clone()),
                    _ => return Err(bad_json("codec_options values must be scalar")),
                };
                opts = opts.set(ns.clone(), k.clone(), ov);
            }
        }
    }
    Ok(opts)
}

pub(super) fn parse_chroma_policy(val: &Value) -> PipeResult<ChromaPolicy> {
    if let Some(s) = val.as_str() {
        return match s {
            "auto" => Ok(ChromaPolicy::Auto),
            "preserve" => Ok(ChromaPolicy::Preserve),
            o => Err(bad_json(alloc::format!("invalid chroma '{o}'"))),
        };
    }
    let m = val
        .as_object()
        .ok_or_else(|| bad_json("chroma must be string or {'require': ...}"))?;
    check_allowed_keys(m, &["require"], "chroma")?;
    let s = m
        .get("require")
        .and_then(Value::as_str)
        .ok_or_else(|| bad_json("chroma.require must be string"))?;
    let cs = match s {
        "444" => ChromaSampling::Cs444,
        "422" => ChromaSampling::Cs422,
        "420" => ChromaSampling::Cs420,
        o => return Err(bad_json(alloc::format!("invalid chroma sampling '{o}'"))),
    };
    Ok(ChromaPolicy::Require(cs))
}

pub(super) fn parse_alpha_policy(val: &Value) -> PipeResult<AlphaPolicy> {
    if let Some(s) = val.as_str() {
        return match s {
            "preserve" => Ok(AlphaPolicy::Preserve),
            "require_opaque" => Ok(AlphaPolicy::RequireOpaque),
            o => Err(bad_json(alloc::format!("invalid alpha '{o}'"))),
        };
    }
    let m = val
        .as_object()
        .ok_or_else(|| bad_json("alpha must be string or {'flatten_srgb': [r,g,b]}"))?;
    check_allowed_keys(m, &["flatten_srgb"], "alpha")?;
    let arr = m
        .get("flatten_srgb")
        .and_then(Value::as_array)
        .ok_or_else(|| bad_json("flatten_srgb must be [r, g, b]"))?;
    if arr.len() != 3 {
        return Err(bad_json("flatten_srgb requires 3 u8 values"));
    }
    let mut rgb = [0u8; 3];
    for (i, v) in arr.iter().enumerate() {
        rgb[i] = v
            .as_u64()
            .and_then(|n| u8::try_from(n).ok())
            .ok_or_else(|| bad_json("flatten_srgb elements must be u8"))?;
    }
    Ok(AlphaPolicy::FlattenSrgb(rgb))
}

pub(super) fn parse_tone_map_record(m: &serde_json::Map<String, Value>) -> PipeResult<ToneMap> {
    check_allowed_keys(
        m,
        &[
            "method",
            "target",
            "source_peak",
            "white",
            "target_peak",
            "gamut",
            "agx_look",
        ],
        "tone_map",
    )?;
    let method = match opt_str(m, "method", "tone_map")? {
        None | Some("bt2408") => ToneMapMethod::Bt2408,
        Some("bt2446_a") => ToneMapMethod::Bt2446A,
        Some("bt2446_b") => ToneMapMethod::Bt2446B,
        Some("bt2446_c") => ToneMapMethod::Bt2446C,
        Some("mobius") => ToneMapMethod::Mobius,
        Some("filmic_spline") => ToneMapMethod::FilmicSpline,
        Some("agx") | Some("agx_default") => ToneMapMethod::AgxDefault,
        Some("agx_punchy") => ToneMapMethod::AgxPunchy,
        Some("agx_golden") => ToneMapMethod::AgxGolden,
        Some("agx_custom") => ToneMapMethod::AgxCustom,
        Some("aces_ap1") => ToneMapMethod::AcesAp1,
        Some("hable") | Some("hable_filmic") => ToneMapMethod::HableFilmic,
        Some("narkowicz") => ToneMapMethod::Narkowicz,
        Some("clamp") => ToneMapMethod::Clamp,
        Some(o) => return Err(bad_json(alloc::format!("unknown tone_map method '{o}'"))),
    };
    let source_peak = match m.get("source_peak") {
        None => PeakSource::Declared,
        Some(Value::String(s)) if s == "declared" => PeakSource::Declared,
        Some(Value::String(s)) if s == "measured" => PeakSource::Measured,
        Some(Value::Object(pm)) => {
            check_allowed_keys(pm, &["fixed"], "source_peak")?;
            let n = req_f32(pm, "fixed", "source_peak")?;
            PeakSource::Fixed(
                Nits::new_positive(n).ok_or_else(|| bad_json("source_peak.fixed must be > 0"))?,
            )
        }
        _ => return Err(bad_json("invalid tone_map.source_peak")),
    };
    let white = match opt_f32(m, "white", "tone_map")? {
        None => DiffuseWhite::BT2408,
        Some(w) => DiffuseWhite::new(w).ok_or_else(|| bad_json("invalid white nits"))?,
    };
    let target_peak = match opt_f32(m, "target_peak", "tone_map")? {
        None => Nits::new_positive(white.nits()).expect("positive"),
        Some(p) => Nits::new_positive(p).ok_or_else(|| bad_json("invalid target_peak nits"))?,
    };
    let mut tm = ToneMap::sdr(method, source_peak, white, target_peak)
        .map_err(|e| bad_json(e.error().message()))?;
    if let Some(t) = opt_str(m, "target", "tone_map")? {
        let p = match t {
            "bt709" | "srgb" => Primaries::Bt709,
            "display_p3" => Primaries::DisplayP3,
            "bt2020" => Primaries::Bt2020,
            o => return Err(bad_json(alloc::format!("unknown tone_map target '{o}'"))),
        };
        tm = tm.with_target_primaries(p);
    }
    if let Some(g) = opt_str(m, "gamut", "tone_map")? {
        tm = tm.with_gamut(match g {
            "preserve" => GamutMode::Preserve,
            "clip" => GamutMode::Clip,
            "compress" => GamutMode::Compress,
            o => return Err(bad_json(alloc::format!("unknown gamut '{o}'"))),
        });
    }
    if let Some(look_val) = m.get("agx_look") {
        let lm = look_val
            .as_object()
            .ok_or_else(|| bad_json("tone_map.agx_look must be an object"))?;
        check_allowed_keys(
            lm,
            &["exposure_ev", "slope", "offset", "power", "saturation"],
            "tone_map.agx_look",
        )?;
        let parse_rgb = |key: &str, default: [f32; 3]| -> PipeResult<[f32; 3]> {
            match lm.get(key) {
                None => Ok(default),
                Some(Value::Array(arr)) if arr.len() == 3 => {
                    let mut out = [0.0_f32; 3];
                    for (i, item) in arr.iter().enumerate() {
                        let f = item.as_f64().ok_or_else(|| {
                            bad_json(alloc::format!(
                                "tone_map.agx_look.{key}[{i}] must be number"
                            ))
                        })?;
                        out[i] = f as f32;
                    }
                    Ok(out)
                }
                _ => Err(bad_json(alloc::format!(
                    "tone_map.agx_look.{key} must be [r, g, b]"
                ))),
            }
        };
        let mut look = zencodecs::engine::AgxCustomLook::default_agx();
        if let Some(ev) = opt_f32(lm, "exposure_ev", "tone_map.agx_look")? {
            look.exposure_ev = ev;
        }
        look.slope = parse_rgb("slope", look.slope)?;
        look.offset = parse_rgb("offset", look.offset)?;
        look.power = parse_rgb("power", look.power)?;
        if let Some(sat) = opt_f32(lm, "saturation", "tone_map.agx_look")? {
            look.saturation = sat;
        }
        if !look.validate() {
            return Err(bad_json(
                "tone_map.agx_look parameters must be finite with slope >= 0, power > 0, saturation >= 0",
            ));
        }
        tm = tm.with_agx_custom(look);
    }
    Ok(tm)
}

pub(super) fn parse_gain_map_action(
    m: &serde_json::Map<String, Value>,
) -> PipeResult<GainMapAction> {
    if m.len() != 1 {
        return Err(bad_json("gain_map must be a single-key object"));
    }
    let (k, v) = m.iter().next().expect("len == 1");
    match k.as_str() {
        "base_only" => {
            let bm = v
                .as_object()
                .ok_or_else(|| bad_json("gain_map.base_only must be an empty object"))?;
            check_allowed_keys(bm, &[], "gain_map.base_only")?;
            Ok(GainMapAction::BaseOnly)
        }
        "reconstruct" => {
            let rm = v
                .as_object()
                .ok_or_else(|| bad_json("reconstruct must be object"))?;
            check_allowed_keys(rm, &["rendition", "headroom_stops"], "gain_map.reconstruct")?;
            let stops_opt = opt_f32(rm, "headroom_stops", "gain_map.reconstruct")?;
            let rend_opt = opt_str(rm, "rendition", "gain_map.reconstruct")?;
            if stops_opt.is_some() && rend_opt.is_some() {
                return Err(bad_json(
                    "gain_map.reconstruct cannot specify both 'headroom_stops' and 'rendition'",
                ));
            }
            let rendition = if let Some(s) = stops_opt {
                if !s.is_finite() || s < 0.0 {
                    return Err(bad_json("headroom_stops must be finite >= 0"));
                }
                GainMapRendition::DisplayHeadroomStops(s)
            } else {
                match rend_opt {
                    Some("base") => GainMapRendition::Base,
                    None | Some("alternate") | Some("hdr") => GainMapRendition::Alternate,
                    Some(o) => return Err(bad_json(alloc::format!("unknown rendition '{o}'"))),
                }
            };
            Ok(GainMapAction::Reconstruct { rendition })
        }
        "carry" => {
            let cm = v
                .as_object()
                .ok_or_else(|| bad_json("gain_map.carry must be an object"))?;
            check_allowed_keys(cm, &["fidelity"], "gain_map.carry")?;
            let fidelity = match opt_str(cm, "fidelity", "gain_map.carry")? {
                None | Some("exact_registration") => GainMapFidelity::ExactRegistration,
                Some("resample") => GainMapFidelity::Resample,
                Some(o) => return Err(bad_json(alloc::format!("unknown gain_map fidelity '{o}'"))),
            };
            Ok(GainMapAction::Carry { fidelity })
        }
        other => Err(bad_json(alloc::format!(
            "unknown gain_map action '{other}'"
        ))),
    }
}

pub(super) fn parse_image_format_name(s: &str) -> PipeResult<ImageFormat> {
    match s {
        "jpeg" | "jpg" => Ok(ImageFormat::Jpeg),
        "png" => Ok(ImageFormat::Png),
        "webp" => Ok(ImageFormat::WebP),
        "gif" => Ok(ImageFormat::Gif),
        "avif" => Ok(ImageFormat::Avif),
        "jxl" => Ok(ImageFormat::Jxl),
        "bmp" => Ok(ImageFormat::Bmp),
        "tiff" | "tif" => Ok(ImageFormat::Tiff),
        "heic" => Ok(ImageFormat::Heic),
        other => Err(bad_json(alloc::format!("unknown image format '{other}'"))),
    }
}

pub(super) fn parse_color_space_name(val: &Value) -> PipeResult<ColorSpace> {
    match val.as_str() {
        Some("srgb") => Ok(ColorSpace::SRGB),
        Some("display_p3") => Ok(ColorSpace::DISPLAY_P3),
        Some("bt2020_pq") | Some("bt2100_pq") => Ok(ColorSpace::BT2100_PQ),
        Some("bt2020_hlg") | Some("bt2100_hlg") => Ok(ColorSpace::BT2100_HLG_1000),
        Some("linear_srgb") => Ok(ColorSpace::LINEAR_SRGB),
        _ => Err(bad_json("unknown color space token")),
    }
}

pub(super) fn parse_pixel_format_name(val: &Value) -> PipeResult<PixelFormat> {
    match val.as_str() {
        Some("rgb8_srgb") | Some("srgb") => Ok(PixelFormat::RGB8_SRGB),
        Some("rgba8_srgb") => Ok(PixelFormat::RGBA8_SRGB),
        Some("rgb16_srgb") => Ok(PixelFormat::RGB16_SRGB),
        Some("rgba16_srgb") => Ok(PixelFormat::RGBA16_SRGB),
        Some("rgba_f32_linear") => Ok(PixelFormat::RGBAF32_LINEAR),
        _ => Err(bad_json("unknown pixel format token")),
    }
}

pub(super) fn parse_kernel_opt(val: Option<&Value>) -> PipeResult<ResizeKernel> {
    let Some(v) = val else {
        return Ok(ResizeKernel::Robidoux);
    };
    let s = v
        .as_str()
        .ok_or_else(|| bad_json("resize kernel must be a string"))?;
    match s {
        "robidoux" => Ok(ResizeKernel::Robidoux),
        "lanczos3" => Ok(ResizeKernel::Lanczos3),
        "catmull_rom" => Ok(ResizeKernel::CatmullRom),
        "linear" => Ok(ResizeKernel::Linear),
        "nearest" => Ok(ResizeKernel::Nearest),
        o => Err(bad_json(alloc::format!("unknown resize kernel '{o}'"))),
    }
}

pub(super) fn parse_rgba_opt(val: Option<&Value>) -> PipeResult<Option<[u8; 4]>> {
    let Some(v) = val else { return Ok(None) };
    let arr = v
        .as_array()
        .ok_or_else(|| bad_json("fill color must be [r, g, b, a]"))?;
    if arr.len() != 4 {
        return Err(bad_json("fill color requires 4 u8 components"));
    }
    let mut out = [0u8; 4];
    for (i, item) in arr.iter().enumerate() {
        out[i] = item
            .as_u64()
            .and_then(|n| u8::try_from(n).ok())
            .ok_or_else(|| bad_json("fill color components must be u8"))?;
    }
    Ok(Some(out))
}

pub(super) fn opt_str<'a>(
    m: &'a serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> PipeResult<Option<&'a str>> {
    match m.get(key) {
        None => Ok(None),
        Some(v) => v
            .as_str()
            .map(Some)
            .ok_or_else(|| bad_json(alloc::format!("{ctx}.{key} must be a string"))),
    }
}

pub(super) fn opt_bool(
    m: &serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> PipeResult<Option<bool>> {
    match m.get(key) {
        None => Ok(None),
        Some(v) => v
            .as_bool()
            .map(Some)
            .ok_or_else(|| bad_json(alloc::format!("{ctx}.{key} must be a boolean"))),
    }
}

pub(super) fn opt_i32(
    m: &serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> PipeResult<Option<i32>> {
    match m.get(key) {
        None => Ok(None),
        Some(v) => v
            .as_i64()
            .and_then(|n| i32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| bad_json(alloc::format!("{ctx}.{key} must be an i32"))),
    }
}

pub(super) fn opt_f32(
    m: &serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> PipeResult<Option<f32>> {
    match m.get(key) {
        None => Ok(None),
        Some(v) => {
            let f = v
                .as_f64()
                .ok_or_else(|| bad_json(alloc::format!("{ctx}.{key} must be a finite number")))?
                as f32;
            if !f.is_finite() {
                return Err(bad_json(alloc::format!("{ctx}.{key} must be finite")));
            }
            Ok(Some(f))
        }
    }
}

pub(super) fn req_u32(m: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> PipeResult<u32> {
    m.get(key)
        .and_then(Value::as_u64)
        .and_then(|n| u32::try_from(n).ok())
        .ok_or_else(|| bad_json(alloc::format!("{ctx}.{key} must be a u32")))
}

pub(super) fn opt_u32(
    m: &serde_json::Map<String, Value>,
    key: &str,
    ctx: &str,
) -> PipeResult<Option<u32>> {
    match m.get(key) {
        None => Ok(None),
        Some(v) => v
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .map(Some)
            .ok_or_else(|| bad_json(alloc::format!("{ctx}.{key} must be a u32"))),
    }
}

pub(super) fn req_f32(m: &serde_json::Map<String, Value>, key: &str, ctx: &str) -> PipeResult<f32> {
    let f = m
        .get(key)
        .and_then(Value::as_f64)
        .ok_or_else(|| bad_json(alloc::format!("{ctx}.{key} must be a finite number")))?
        as f32;
    if !f.is_finite() {
        return Err(bad_json(alloc::format!("{ctx}.{key} must be finite")));
    }
    Ok(f)
}

pub(super) fn parse_u32_or_str(val: Option<&Value>, ctx: &str) -> PipeResult<u32> {
    match val {
        Some(Value::Number(n)) => n
            .as_u64()
            .and_then(|x| u32::try_from(x).ok())
            .ok_or_else(|| bad_json(alloc::format!("{ctx} must be u32"))),
        Some(Value::String(s)) => s
            .parse::<u32>()
            .map_err(|_| bad_json(alloc::format!("{ctx} must be u32"))),
        _ => Err(bad_json(alloc::format!("{ctx} is required"))),
    }
}

pub(super) fn parse_u64_or_str(val: Option<&Value>, ctx: &str) -> PipeResult<u64> {
    match val {
        Some(Value::Number(n)) => n
            .as_u64()
            .ok_or_else(|| bad_json(alloc::format!("{ctx} must be u64"))),
        Some(Value::String(s)) => s
            .parse::<u64>()
            .map_err(|_| bad_json(alloc::format!("{ctx} must be u64"))),
        _ => Err(bad_json(alloc::format!("{ctx} is required"))),
    }
}
