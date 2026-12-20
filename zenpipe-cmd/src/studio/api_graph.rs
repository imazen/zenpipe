//! Studio endpoints for Node Catalog (`GET /api/catalog`), Upload (`POST /api/upload`),
//! and Canonical DAG Execution with live per-node thumbnails (`POST /api/graph/run`).

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use serde_json::{Value, json};
use zencodec::ResourceLimits;
use zencodecs::engine::{AgxCustomLook, WorkspacePolicy};
use zenpipe::canonical::{
    Bindings, HostServices, PipelineRuntime, WireLimitConfig, parse_pipeline_json,
};

use super::fixtures::FixtureEntry;
use super::{StudioState, base64_decode};

pub(crate) fn handle_catalog(state: &StudioState) -> Value {
    let reg = zenpipe::full_registry();
    let mut nodes = Vec::new();
    for def in reg.all() {
        let s = def.schema();
        let params: Vec<Value> = s
            .params
            .iter()
            .map(|p| {
                let (kind, min, max, default, step, variants) = match &p.kind {
                    zennode::ParamKind::Float {
                        min,
                        max,
                        default,
                        step,
                        ..
                    } => (
                        "float",
                        Some(*min),
                        Some(*max),
                        json!(default),
                        Some(*step),
                        None,
                    ),
                    zennode::ParamKind::Int { min, max, default } => (
                        "int",
                        Some(*min as f32),
                        Some(*max as f32),
                        json!(default),
                        Some(1.0),
                        None,
                    ),
                    zennode::ParamKind::U32 { min, max, default } => (
                        "u32",
                        Some(*min as f32),
                        Some(*max as f32),
                        json!(default),
                        Some(1.0),
                        None,
                    ),
                    zennode::ParamKind::Bool { default } => {
                        ("bool", None, None, json!(default), None, None)
                    }
                    zennode::ParamKind::Str { default } => {
                        ("str", None, None, json!(default), None, None)
                    }
                    zennode::ParamKind::Enum { variants, default } => {
                        let vs: Vec<&str> = variants.iter().map(|v| v.name).collect();
                        ("enum", None, None, json!(default), None, Some(vs))
                    }
                    _ => ("other", None, None, json!(null), None, None),
                };
                json!({
                    "name": p.name,
                    "label": p.label,
                    "description": p.description,
                    "kind": kind,
                    "min": min,
                    "max": max,
                    "default": default,
                    "step": step,
                    "unit": p.unit,
                    "variants": variants,
                })
            })
            .collect();
        nodes.push(json!({
            "id": s.id,
            "label": s.label,
            "group": format!("{:?}", s.group),
            "role": format!("{:?}", s.role),
            "description": s.description,
            "tags": s.tags,
            "params": params,
        }));
    }
    nodes.sort_by(|a, b| a["id"].as_str().cmp(&b["id"].as_str()));

    let agx_presets = json!([
        {"id": "default", "label": "AgX Default (Blender)", "look": agx_look_json(AgxCustomLook::default_agx())},
        {"id": "punchy", "label": "AgX Punchy (High Contrast)", "look": agx_look_json(AgxCustomLook::punchy())},
        {"id": "golden", "label": "AgX Golden (Warm Cinema)", "look": agx_look_json(AgxCustomLook::golden())},
        {"id": "cinema_warm", "label": "AgX Cinema Warm (Teal/Amber)", "look": agx_look_json(AgxCustomLook::cinema_warm())},
        {"id": "neon_cyber", "label": "AgX Neon Cyber (Electric)", "look": agx_look_json(AgxCustomLook::neon_cyber())},
    ]);

    let tonemap_methods = json!([
        {"id": "agx_custom", "label": "AgX Custom (ASC CDL)", "family": "AgX"},
        {"id": "agx_default", "label": "AgX Default (zentone)", "family": "AgX"},
        {"id": "agx_punchy", "label": "AgX Punchy (zentone)", "family": "AgX"},
        {"id": "agx_golden", "label": "AgX Golden (zentone)", "family": "AgX"},
        {"id": "bt2408", "label": "ITU-R BT.2408 / BT.2390 EETF", "family": "Broadcast"},
        {"id": "bt2446_a", "label": "ITU-R BT.2446 Method A", "family": "Broadcast"},
        {"id": "bt2446_b", "label": "ITU-R BT.2446 Method B", "family": "Broadcast"},
        {"id": "bt2446_c", "label": "ITU-R BT.2446 Method C", "family": "Broadcast"},
        {"id": "filmic_spline", "label": "Filmic Spline (darktable/Blender)", "family": "Filmic"},
        {"id": "mobius", "label": "Mobius (mpv/libplacebo)", "family": "Display"},
        {"id": "aces_ap1", "label": "ACES AP1 (Narkowicz/ODT)", "family": "Filmic"},
        {"id": "hable", "label": "Hable / Uncharted 2 Filmic", "family": "Filmic"},
        {"id": "narkowicz", "label": "Narkowicz ACES Approx", "family": "Filmic"},
        {"id": "clamp", "label": "Hard Clamp (Reference Baseline)", "family": "Baseline"},
    ]);

    let fixtures: Vec<Value> = state
        .all_fixtures()
        .iter()
        .map(FixtureEntry::to_json)
        .collect();

    json!({
        "registry_count": nodes.len(),
        "zennodes": nodes,
        "tonemap_methods": tonemap_methods,
        "agx_presets": agx_presets,
        "fixtures": fixtures,
        "still_formats": ["png", "jpeg", "webp", "avif", "jxl", "gif", "tiff", "bmp"],
        "video_targets": [
            {"id": "webm_vp8", "format": "webm", "video_codec": "vp8", "label": "WebM / VP8"},
            {"id": "webm_vp9", "format": "webm", "video_codec": "vp9", "label": "WebM / VP9"},
            {"id": "mp4_av1", "format": "mp4", "video_codec": "av1", "label": "MP4 / AV1"},
            {"id": "ivf_av1", "format": "ivf", "video_codec": "av1", "label": "IVF / AV1"},
            {"id": "anim_webp", "format": "webp", "video_codec": null, "label": "Animated WebP"},
            {"id": "anim_gif", "format": "gif", "video_codec": null, "label": "Animated GIF"},
        ]
    })
}

pub(crate) fn agx_look_json(l: AgxCustomLook) -> Value {
    json!({
        "exposure_ev": l.exposure_ev,
        "slope": l.slope,
        "offset": l.offset,
        "power": l.power,
        "saturation": l.saturation,
    })
}

pub(crate) fn handle_upload(state: &StudioState, body: &[u8]) -> (u16, Value) {
    let req: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return (400, json!({"error": format!("invalid upload JSON: {e}")})),
    };
    let name = req["name"].as_str().unwrap_or("uploaded").to_string();
    let b64 = match req["data_base64"].as_str() {
        Some(s) => s,
        None => return (400, json!({"error": "missing data_base64"})),
    };
    let bytes = match base64_decode(b64) {
        Ok(b) if !b.is_empty() => b,
        Ok(_) => return (400, json!({"error": "empty upload"})),
        Err(e) => return (400, json!({"error": e})),
    };
    let mime = req["mime"]
        .as_str()
        .unwrap_or("application/octet-stream")
        .to_string();

    let (kind, width, height, is_hdr, has_gain_map) = match zencodecs::from_bytes(&bytes) {
        Ok(info) => {
            let hdr = info.source_color.cicp.is_some_and(|c| {
                c.transfer_characteristics == 16 || c.transfer_characteristics == 18
            });
            let gm = info.supplements.gain_map;
            (
                if info.is_animation() {
                    "animation".to_string()
                } else {
                    "still".to_string()
                },
                info.width,
                info.height,
                hdr,
                gm,
            )
        }
        Err(_) => {
            let k = if mime.starts_with("video/") {
                "video".to_string()
            } else {
                "still".to_string()
            };
            (k, 0, 0, false, false)
        }
    };

    let id = state.next_upload_id();
    let entry = FixtureEntry {
        id: id.clone(),
        label: format!("{name} (Uploaded)"),
        kind,
        mime,
        width,
        height,
        frames: None,
        is_hdr,
        has_gain_map,
        description: format!("User-uploaded file ({} bytes)", bytes.len()),
        bytes: Arc::new(bytes),
    };
    let out = entry.to_json();
    state.store_upload(entry);
    (200, json!({"fixture": out}))
}

pub(crate) fn handle_graph_run(state: &StudioState, body: &[u8]) -> (u16, Value) {
    let req: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return (400, json!({"error": format!("invalid request JSON: {e}")})),
    };
    let pipeline_val = match req.get("pipeline") {
        Some(v) => v,
        None => return (400, json!({"error": "missing 'pipeline' field"})),
    };
    let inputs_map = req
        .get("inputs")
        .and_then(Value::as_object)
        .cloned()
        .unwrap_or_default();
    let max_mem = req.get("max_memory_bytes").and_then(Value::as_u64);
    let capture_previews = req
        .get("capture_previews")
        .and_then(Value::as_bool)
        .unwrap_or(true);

    let pipeline_bytes = match serde_json::to_vec(pipeline_val) {
        Ok(b) => b,
        Err(e) => return (400, json!({"error": format!("serialize pipeline: {e}")})),
    };
    let job = match parse_pipeline_json(&pipeline_bytes, WireLimitConfig::default()) {
        Ok(j) => j,
        Err(e) => return (400, json!({"error": format!("pipeline parse failed: {e}")})),
    };

    let mut owned_inputs: Vec<(String, Arc<Vec<u8>>)> = Vec::new();
    let mut video_slots = std::collections::HashSet::new();
    for (slot, fid_val) in &inputs_map {
        if let Some(fid) = fid_val.as_str() {
            match state.get_input(fid) {
                Some(entry) => {
                    if entry.kind == "video" {
                        video_slots.insert(slot.clone());
                    }
                    owned_inputs.push((slot.clone(), Arc::clone(&entry.bytes)));
                }
                None => {
                    return (
                        400,
                        json!({"error": format!("unknown fixture '{fid}' for input slot '{slot}'")}),
                    );
                }
            }
        }
    }

    let mut host = HostServices::new().with_workspace_policy(WorkspacePolicy::BestEffort);
    if let Some(cap) = max_mem {
        host = host.with_limits(ResourceLimits::default().with_max_memory(cap));
    }
    let rt = PipelineRuntime::new(Arc::clone(&state.engine), host);

    let mut bindings = Bindings::new();
    for (slot, bytes) in &owned_inputs {
        bindings = match bindings.with_bytes(slot.as_str(), bytes.as_slice()) {
            Ok(b) => b,
            Err(e) => return (400, json!({"error": format!("bind '{slot}': {e}")})),
        };
    }

    let t0 = Instant::now();
    let prepared = match rt.prepare(&job, bindings) {
        Ok(p) => p,
        Err(e) => return (400, json!({"error": format!("prepare failed: {e}")})),
    };
    let exec_res = match prepared.run() {
        Ok(r) => r,
        Err(e) => {
            return (
                400,
                json!({
                    "error": format!("{e}"),
                    "elapsed_ms": t0.elapsed().as_secs_f64() * 1000.0,
                }),
            );
        }
    };
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let out_v2 = exec_res.output_v2();
    let mut outputs = Vec::new();
    for o in &out_v2.outputs {
        if let Some(art) = exec_res.artifact(&o.slot) {
            let aid = state.store_artifact(&art.mime, art.bytes.clone());
            outputs.push(json!({
                "slot": o.slot,
                "kind": art.kind,
                "mime": art.mime,
                "width": art.width,
                "height": art.height,
                "bytes": art.bytes.len(),
                "frames": art.frames,
                "video_codec": art.video_codec,
                "verified_metric": o.verified_metric,
                "verified_score": o.verified_score_f64,
                "verified_quality": o.verified_quality,
                "url": format!("/api/artifact/{aid}"),
            }));
        }
    }

    // Optional per-node preview thumbnails for `graph` form (best-effort; never fails the run)
    let mut node_previews: HashMap<String, Value> = HashMap::new();
    if capture_previews
        && let Some(graph_obj) = pipeline_val.get("graph").and_then(Value::as_object)
        && let Some(nodes_map) = graph_obj.get("nodes").and_then(Value::as_object)
        && let Some(edges_arr) = graph_obj.get("edges").and_then(Value::as_array)
    {
        for (idx, (nid, node_spec)) in nodes_map.iter().enumerate() {
            if idx >= 12 {
                break;
            }
            if node_spec.get("encode").is_some() {
                continue;
            }
            if let Some(preview) = render_node_prefix_preview(
                state,
                nodes_map,
                edges_arr,
                nid,
                &owned_inputs,
                &video_slots,
            ) {
                node_previews.insert(nid.clone(), preview);
            }
        }
    }

    (
        200,
        json!({
            "ok": true,
            "elapsed_ms": elapsed_ms,
            "outputs": outputs,
            "output_v2": out_v2,
            "node_previews": node_previews,
            "max_memory_bytes": max_mem,
        }),
    )
}

fn render_node_prefix_preview(
    state: &StudioState,
    nodes_map: &serde_json::Map<String, Value>,
    edges_arr: &[Value],
    target_id: &str,
    owned_inputs: &[(String, Arc<Vec<u8>>)],
    video_slots: &std::collections::HashSet<String>,
) -> Option<Value> {
    let mut keep = std::collections::HashSet::new();
    let mut stack = vec![target_id.to_string()];
    while let Some(cur) = stack.pop() {
        if !keep.insert(cur.clone()) {
            continue;
        }
        for e in edges_arr {
            if e.get("to").and_then(Value::as_str) == Some(cur.as_str())
                && let Some(from) = e.get("from").and_then(Value::as_str)
            {
                stack.push(from.to_string());
            }
        }
    }
    let mut sub_nodes = serde_json::Map::new();
    for id in &keep {
        let mut spec = nodes_map.get(id)?.clone();
        if spec.get("encode").is_some() {
            continue;
        }
        if let Some(dec) = spec.get_mut("decode").and_then(Value::as_object_mut)
            && !dec.contains_key("select")
            && dec
                .get("input")
                .and_then(Value::as_str)
                .is_some_and(|s| video_slots.contains(s))
        {
            dec.insert("select".into(), json!({"frame": 0}));
        }
        sub_nodes.insert(id.clone(), spec);
    }
    let mut sub_edges: Vec<Value> = edges_arr
        .iter()
        .filter(|e| {
            let f = e.get("from").and_then(Value::as_str).unwrap_or("");
            let t = e.get("to").and_then(Value::as_str).unwrap_or("");
            sub_nodes.contains_key(f) && sub_nodes.contains_key(t)
        })
        .cloned()
        .collect();

    sub_nodes.insert(
        "__thumb_resize".into(),
        json!({"geometry": {"constrain": {"mode": "within", "width": 200, "height": 140}}}),
    );
    sub_nodes.insert(
        "__thumb_enc".into(),
        json!({"encode": {"output": "__thumb", "format": "png"}}),
    );
    sub_edges.push(json!({"from": target_id, "to": "__thumb_resize"}));
    sub_edges.push(json!({"from": "__thumb_resize", "to": "__thumb_enc"}));

    let sub_doc = json!({"graph": {"nodes": sub_nodes, "edges": sub_edges}});
    let bytes = serde_json::to_vec(&sub_doc).ok()?;
    let job = parse_pipeline_json(&bytes, WireLimitConfig::default()).ok()?;

    let rt = PipelineRuntime::new(
        Arc::clone(&state.engine),
        HostServices::new().with_workspace_policy(WorkspacePolicy::BestEffort),
    );
    let mut bindings = Bindings::new();
    for (slot, data) in owned_inputs {
        bindings = bindings.with_bytes(slot.as_str(), data.as_slice()).ok()?;
    }
    let t0 = Instant::now();
    let res = rt.prepare(&job, bindings).ok()?.run().ok()?;
    let art = res.artifact("__thumb")?;
    let aid = state.store_artifact(&art.mime, art.bytes.clone());
    Some(json!({
        "url": format!("/api/artifact/{aid}"),
        "width": art.width,
        "height": art.height,
        "ms": t0.elapsed().as_secs_f64() * 1000.0,
    }))
}
