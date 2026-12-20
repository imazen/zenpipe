//! Studio endpoints for the `zentone` AgX Display Lab (`POST /api/agx/compare`),
//! `ImageJob` / RIAPI / `OrientationMode` / `FullPipelineTrace` Lab (`POST /api/job/run`),
//! `TilePyramidSink` Explorer (`POST /api/tiles/run`), and Code Paths & Gap Audit
//! (`GET /api/audit`, `POST /api/audit/probe`).

use std::sync::Arc;
use std::time::Instant;

use serde_json::{Value, json};
use zencodec::ResourceLimits;
use zencodecs::bundles;
use zencodecs::engine::{AgxCustomLook, GamutMode, ToneMap, ToneMapMethod, WorkspacePolicy};
use zenpipe::Sink;
use zenpipe::canonical::{
    Bindings, HostServices, PipelineRuntime, WireLimitConfig, parse_pipeline_json,
};
use zenpipe::job::{GainMapMode, ImageJob, OrientationMode};
use zenpipe::tiles::{
    DziLayout, GoogleMapsLayout, MemoryStore, PyramidWriter, TilePyramidConfig, TilePyramidSink,
};
use zenpipe::trace::TraceConfig;
use zenpixels::{DiffuseWhite, Nits, PeakSource, PixelBuf, PixelFormat, Primaries};
use zenpixels_convert::{ConvertPolicy, PixelPlan};

use super::StudioState;

fn parse_method(s: &str) -> ToneMapMethod {
    match s {
        "bt2408" => ToneMapMethod::Bt2408,
        "bt2446_a" => ToneMapMethod::Bt2446A,
        "bt2446_b" => ToneMapMethod::Bt2446B,
        "bt2446_c" => ToneMapMethod::Bt2446C,
        "mobius" => ToneMapMethod::Mobius,
        "filmic_spline" => ToneMapMethod::FilmicSpline,
        "agx" | "agx_default" => ToneMapMethod::AgxDefault,
        "agx_punchy" => ToneMapMethod::AgxPunchy,
        "agx_golden" => ToneMapMethod::AgxGolden,
        "agx_custom" => ToneMapMethod::AgxCustom,
        "aces_ap1" => ToneMapMethod::AcesAp1,
        "hable" | "hable_filmic" => ToneMapMethod::HableFilmic,
        "narkowicz" => ToneMapMethod::Narkowicz,
        "clamp" => ToneMapMethod::Clamp,
        _ => ToneMapMethod::AgxCustom,
    }
}

fn parse_primaries(s: &str) -> Primaries {
    match s {
        "display_p3" => Primaries::DisplayP3,
        "bt2020" => Primaries::Bt2020,
        _ => Primaries::Bt709,
    }
}

fn parse_gamut(s: &str) -> GamutMode {
    match s {
        "clip" => GamutMode::Clip,
        "preserve" => GamutMode::Preserve,
        _ => GamutMode::Compress,
    }
}

fn parse_rgb3(v: Option<&Value>, def: [f32; 3]) -> [f32; 3] {
    let Some(arr) = v.and_then(Value::as_array) else {
        return def;
    };
    if arr.len() != 3 {
        return def;
    }
    [
        arr[0].as_f64().map(|x| x as f32).unwrap_or(def[0]),
        arr[1].as_f64().map(|x| x as f32).unwrap_or(def[1]),
        arr[2].as_f64().map(|x| x as f32).unwrap_or(def[2]),
    ]
}

fn compute_histogram_and_clips(buf: &PixelBuf) -> (Vec<u32>, Vec<u32>, Vec<u32>, f32) {
    let mut hr = vec![0u32; 64];
    let mut hg = vec![0u32; 64];
    let mut hb = vec![0u32; 64];
    let view = buf.as_view();
    let bpp = view.format().layout().bytes_per_pixel();
    let w = view.width() as usize;
    let h = view.height();
    let mut clipped = 0u64;
    let total = (w as u64) * (h as u64);
    for y in 0..h {
        let row = view.row(y);
        for x in 0..w {
            let off = x * bpp;
            if off + 2 < row.len() {
                let r = row[off];
                let g = row[off + 1];
                let b = row[off + 2];
                hr[(r >> 2) as usize] += 1;
                hg[(g >> 2) as usize] += 1;
                hb[(b >> 2) as usize] += 1;
                if r >= 253 || g >= 253 || b >= 253 {
                    clipped += 1;
                }
            }
        }
    }
    let clip_pct = if total > 0 {
        (clipped as f64 / total as f64 * 100.0) as f32
    } else {
        0.0
    };
    (hr, hg, hb, clip_pct)
}

fn decode_fixture_for_tonemap(bytes: &[u8]) -> Result<(PixelBuf, bool), String> {
    // If UltraHDR gain-map image, try reconstructing HDR linear F32 first!
    if let Ok(info) = zencodecs::from_bytes(bytes)
        && info.supplements.gain_map
    {
        if let Ok(job_res) = ImageJob::new()
            .add_input_ref(0, bytes)
            .with_gain_map_mode(GainMapMode::Reconstruct)
            .with_output_extension("png")
            .run()
        {
            if let Some(enc) = job_res.encode_results.first() {
                if let Ok(dec) = zencodecs::DecodeRequest::new(&enc.bytes).decode_full_frame() {
                    return Ok((dec.into_buffer(), true));
                }
            }
        }
    }
    let dec = zencodecs::DecodeRequest::new(bytes)
        .decode_full_frame()
        .map_err(|e| format!("decode fixture failed: {e}"))?;
    let buf = dec.into_buffer();
    let is_hdr = buf.format().color().is_hdr();
    Ok((buf, is_hdr))
}

pub(crate) fn handle_agx_compare(state: &StudioState, body: &[u8]) -> (u16, Value) {
    let req: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return (400, json!({"error": format!("invalid JSON: {e}")})),
    };
    let fixture_id = req["fixture_id"].as_str().unwrap_or("hdr_neon_sunset");
    let Some(fixture) = state.get_input(fixture_id) else {
        return (
            404,
            json!({"error": format!("unknown fixture '{fixture_id}'")}),
        );
    };

    let (src_buf, was_hdr) = match decode_fixture_for_tonemap(&fixture.bytes) {
        Ok(x) => x,
        Err(e) => return (400, json!({"error": e})),
    };

    let source_peak_nits = req["source_peak_nits"].as_f64().unwrap_or(4000.0) as f32;
    let white_nits = req["diffuse_white_nits"].as_f64().unwrap_or(203.0) as f32;
    let target_peak_nits = req["target_peak_nits"].as_f64().unwrap_or(203.0) as f32;
    let target_primaries = parse_primaries(req["target_primaries"].as_str().unwrap_or("bt709"));
    let gamut = parse_gamut(req["gamut"].as_str().unwrap_or("compress"));
    let left_method = parse_method(req["left_method"].as_str().unwrap_or("agx_custom"));
    let right_method = parse_method(req["right_method"].as_str().unwrap_or("bt2408"));

    let look_v = req.get("agx_look");
    let look = AgxCustomLook {
        exposure_ev: look_v
            .and_then(|v| v["exposure_ev"].as_f64())
            .unwrap_or(0.0) as f32,
        slope: parse_rgb3(look_v.and_then(|v| v.get("slope")), [1.0, 1.0, 1.0]),
        offset: parse_rgb3(look_v.and_then(|v| v.get("offset")), [0.0, 0.0, 0.0]),
        power: parse_rgb3(look_v.and_then(|v| v.get("power")), [1.0, 1.0, 1.0]),
        saturation: look_v.and_then(|v| v["saturation"].as_f64()).unwrap_or(1.0) as f32,
    };
    if !look.validate() {
        return (400, json!({"error": "invalid AgX CDL parameters"}));
    }

    let white = DiffuseWhite::new(white_nits).unwrap_or(DiffuseWhite::BT2408);
    let target_peak =
        Nits::new_positive(target_peak_nits).unwrap_or_else(|| Nits::new_positive_or_panic(203.0));
    let src_peak = PeakSource::Fixed(
        Nits::new_positive(source_peak_nits).unwrap_or_else(|| Nits::new_positive_or_panic(4000.0)),
    );

    let mut left_tm = match ToneMap::sdr(left_method, src_peak, white, target_peak) {
        Ok(t) => t.with_target_primaries(target_primaries).with_gamut(gamut),
        Err(e) => return (400, json!({"error": format!("left ToneMap: {e}")})),
    };
    if left_method == ToneMapMethod::AgxCustom {
        left_tm = left_tm.with_agx_custom(look);
    }
    let mut right_tm = match ToneMap::sdr(right_method, src_peak, white, target_peak) {
        Ok(t) => t.with_target_primaries(target_primaries).with_gamut(gamut),
        Err(e) => return (400, json!({"error": format!("right ToneMap: {e}")})),
    };
    if right_method == ToneMapMethod::AgxCustom {
        right_tm = right_tm.with_agx_custom(look);
    }

    let cs = bundles::lcms_color_services();
    let t_left = Instant::now();
    let left_buf =
        match zencodecs::tonemap_agx::render_view_with_tonemap(src_buf.as_view(), &left_tm, &cs) {
            Ok(b) => b,
            Err(e) => return (500, json!({"error": format!("left tonemap failed: {e}")})),
        };
    let left_ms = t_left.elapsed().as_secs_f64() * 1000.0;

    let t_right = Instant::now();
    let right_buf =
        match zencodecs::tonemap_agx::render_view_with_tonemap(src_buf.as_view(), &right_tm, &cs) {
            Ok(b) => b,
            Err(e) => return (500, json!({"error": format!("right tonemap failed: {e}")})),
        };
    let right_ms = t_right.elapsed().as_secs_f64() * 1000.0;

    let (lhr, lhg, lhb, lclip) = compute_histogram_and_clips(&left_buf);
    let (rhr, rhg, rhb, rclip) = compute_histogram_and_clips(&right_buf);

    let left_png = match zencodecs::EncodeRequest::new(zencodec::ImageFormat::Png)
        .encode(left_buf.as_view())
    {
        Ok(e) => e.into_vec(),
        Err(e) => return (500, json!({"error": format!("left PNG encode: {e}")})),
    };
    let right_png = match zencodecs::EncodeRequest::new(zencodec::ImageFormat::Png)
        .encode(right_buf.as_view())
    {
        Ok(e) => e.into_vec(),
        Err(e) => return (500, json!({"error": format!("right PNG encode: {e}")})),
    };

    let left_id = state.store_artifact("image/png", left_png);
    let right_id = state.store_artifact("image/png", right_png);
    let left_curve = zencodecs::tonemap_agx::sample_response_curve(&left_tm);
    let right_curve = zencodecs::tonemap_agx::sample_response_curve(&right_tm);

    (
        200,
        json!({
            "ok": true,
            "width": src_buf.width(),
            "height": src_buf.height(),
            "source_format": format!("{:?}", src_buf.format()),
            "was_hdr": was_hdr,
            "left": {
                "url": format!("/api/artifact/{left_id}"),
                "method": format!("{:?}", left_method),
                "ms": left_ms,
                "clip_pct": lclip,
                "hist": {"r": lhr, "g": lhg, "b": lhb},
                "curve": left_curve,
            },
            "right": {
                "url": format!("/api/artifact/{right_id}"),
                "method": format!("{:?}", right_method),
                "ms": right_ms,
                "clip_pct": rclip,
                "hist": {"r": rhr, "g": rhg, "b": rhb},
                "curve": right_curve,
            }
        }),
    )
}

pub(crate) fn handle_job_run(state: &StudioState, body: &[u8]) -> (u16, Value) {
    let req: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return (400, json!({"error": format!("invalid JSON: {e}")})),
    };
    let fixture_id = req["fixture_id"].as_str().unwrap_or("p3_rotated_card");
    let Some(fixture) = state.get_input(fixture_id) else {
        return (
            404,
            json!({"error": format!("unknown fixture '{fixture_id}'")}),
        );
    };
    let riapi = req["riapi"].as_str().unwrap_or("w=320&mode=max");
    let orient_str = req["orientation_mode"]
        .as_str()
        .unwrap_or("preserve_carrier");
    let orient_mode = match orient_str {
        "bake" => OrientationMode::Bake,
        _ => OrientationMode::PreserveCarrier,
    };
    let gain_str = req["gain_map_mode"].as_str().unwrap_or("preserve");
    let gain_mode = match gain_str {
        "discard" => GainMapMode::Discard,
        "reconstruct" => GainMapMode::Reconstruct,
        _ => GainMapMode::Preserve,
    };
    let ext = match req["format"].as_str().unwrap_or("jpeg") {
        "png" => "png",
        "webp" => "webp",
        "avif" => "avif",
        "jxl" => "jxl",
        _ => "jpg",
    };
    let reg = zenpipe::full_registry();
    let parsed_nodes: Vec<Box<dyn zennode::NodeInstance>> = if !riapi.trim().is_empty() {
        reg.from_querystring(riapi).instances
    } else {
        Vec::new()
    };
    let filter_converter = zenpipe::bridge::ZenFiltersConverter;
    let converters: [&dyn zenpipe::bridge::NodeConverter; 1] = [&filter_converter];

    let run_one = |mode: OrientationMode| -> Result<Value, String> {
        let trace_cfg = TraceConfig::full();
        let t0 = Instant::now();
        let job = ImageJob::new()
            .add_input_ref(0, &fixture.bytes)
            .with_nodes(&parsed_nodes)
            .with_converters(&converters)
            .with_orientation_mode(mode)
            .with_gain_map_mode(gain_mode)
            .with_output_extension(ext)
            .with_trace(&trace_cfg);
        let res = job.run().map_err(|e| format!("ImageJob failed: {e}"))?;
        let ms = t0.elapsed().as_secs_f64() * 1000.0;
        let enc = res
            .encode_results
            .first()
            .ok_or_else(|| "no encode result".to_string())?;
        let mime = match enc.format {
            zencodec::ImageFormat::Png => "image/png",
            zencodec::ImageFormat::WebP => "image/webp",
            zencodec::ImageFormat::Avif => "image/avif",
            zencodec::ImageFormat::Jxl => "image/jxl",
            _ => "image/jpeg",
        };
        let aid = state.store_artifact(mime, enc.bytes.clone());
        let (trace_svg, trace_text, mat_count, mem_peak) = if let Some(ref ft) = res.trace {
            let p = &ft.graph;
            let mats = p.entries.iter().filter(|e| e.materializes).count();
            let peak = p
                .memory
                .as_ref()
                .map(|m| {
                    m.lock()
                        .unwrap_or_else(std::sync::PoisonError::into_inner)
                        .peak_bytes()
                })
                .unwrap_or(0);
            (p.to_svg(), p.to_text(), mats, peak)
        } else {
            (String::new(), String::new(), 0, 0)
        };
        Ok(json!({
            "url": format!("/api/artifact/{aid}"),
            "mime": mime,
            "width": enc.width,
            "height": enc.height,
            "bytes": enc.bytes.len(),
            "ms": ms,
            "materializations": mat_count,
            "peak_memory_bytes": mem_peak,
            "trace_svg": trace_svg,
            "trace_text": trace_text,
        }))
    };

    let primary = match run_one(orient_mode) {
        Ok(v) => v,
        Err(e) => return (400, json!({"error": e})),
    };
    let compare_bake = req["compare_orient"].as_bool().unwrap_or(true);
    let alternate = if compare_bake {
        let other = match orient_mode {
            OrientationMode::Bake => OrientationMode::PreserveCarrier,
            _ => OrientationMode::Bake,
        };
        run_one(other).ok()
    } else {
        None
    };

    (
        200,
        json!({
            "ok": true,
            "orientation_mode": orient_str,
            "primary": primary,
            "alternate": alternate,
        }),
    )
}

pub(crate) fn handle_tiles_run(state: &StudioState, body: &[u8]) -> (u16, Value) {
    let req: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return (400, json!({"error": format!("invalid JSON: {e}")})),
    };
    let fixture_id = req["fixture_id"].as_str().unwrap_or("p3_rotated_card");
    let Some(fixture) = state.get_input(fixture_id) else {
        return (
            404,
            json!({"error": format!("unknown fixture '{fixture_id}'")}),
        );
    };
    let layout_name = req["layout"].as_str().unwrap_or("dzi");
    let tile_size = req["tile_size"].as_u64().unwrap_or(128).clamp(32, 512) as u32;
    let skip_blanks = req["skip_blanks"].as_bool().unwrap_or(true);

    let dec = match zencodecs::DecodeRequest::new(&fixture.bytes).decode_full_frame() {
        Ok(d) => d.into_buffer(),
        Err(e) => return (400, json!({"error": format!("decode failed: {e}")})),
    };
    let cs = bundles::lcms_color_services();
    let policy = ConvertPolicy::permissive()
        .with_accelerators(zenpipe::format::DEFAULT_ACCELERATORS)
        .with_color_services(&cs);
    let rgba = match PixelPlan::convert(&dec.as_view(), PixelFormat::RGBA8_SRGB, &policy) {
        Ok(b) => b,
        Err(e) => return (500, json!({"error": format!("RGBA8 convert failed: {e}")})),
    };
    let w = rgba.width();
    let h = rgba.height();

    let encode_tile = |tile: zenpipe::tiles::TileRef<'_>| -> zenpipe::PipeResult<Vec<u8>> {
        let pb = PixelBuf::from_bytes(
            tile.data.to_vec(),
            tile.width,
            tile.height,
            PixelFormat::RGBA8_SRGB,
        )
        .map_err(|e| whereat::at!(zenpipe::PipeError::Op(e.to_string())))?;
        let enc = zencodecs::EncodeRequest::new(zencodec::ImageFormat::Png)
            .encode(pb.as_view())
            .map_err(|e| whereat::at!(zenpipe::PipeError::Op(e.to_string())))?;
        Ok(enc.into_vec())
    };

    let t0 = Instant::now();
    let (levels_json, written, skipped, buffer_est, sample_tiles) = if layout_name == "google_maps"
    {
        let cfg = TilePyramidConfig::new(tile_size, 0).with_geometry(
            zenpipe::tiles::PyramidGeometry::PaddedSquare {
                background: [0, 0, 0, 255],
            },
        );
        let layout = GoogleMapsLayout::new("png");
        let mut writer = PyramidWriter::new(layout, MemoryStore::default(), encode_tile);
        if skip_blanks {
            writer = writer.with_skip_blanks([0, 0, 0, 255], 4);
        }
        let mut sink = match TilePyramidSink::with_pyramid_writer(
            w,
            h,
            PixelFormat::RGBA8_SRGB,
            cfg,
            writer,
        ) {
            Ok(s) => s,
            Err(e) => return (500, json!({"error": format!("tile sink init: {e}")})),
        };
        let est = sink.buffer_bytes_estimate();
        let lvls: Vec<Value> = sink
            .level_infos()
            .into_iter()
            .map(|l| {
                let (cols, rows) = l.tile_grid(tile_size);
                json!({"level": l.level, "width": l.width, "height": l.height, "cols": cols, "rows": rows})
            })
            .collect();
        let strip = rgba.as_view();
        if let Err(e) = sink.consume(&strip) {
            return (500, json!({"error": format!("tile push: {e}")}));
        }
        if let Err(e) = sink.finish() {
            return (500, json!({"error": format!("tile finish: {e}")}));
        }
        let wr = sink.into_writer();
        let written = wr.tiles_written();
        let skipped = wr.tiles_skipped();
        let store = wr.into_store();
        let samples = collect_sample_tiles(state, &store);
        (lvls, written, skipped, est, samples)
    } else {
        let cfg = TilePyramidConfig::new(tile_size, 1);
        let layout = DziLayout::new("image", "png");
        let mut writer = PyramidWriter::new(layout, MemoryStore::default(), encode_tile);
        if skip_blanks {
            writer = writer.with_skip_blanks([0, 0, 0, 255], 4);
        }
        let mut sink = match TilePyramidSink::with_pyramid_writer(
            w,
            h,
            PixelFormat::RGBA8_SRGB,
            cfg,
            writer,
        ) {
            Ok(s) => s,
            Err(e) => return (500, json!({"error": format!("tile sink init: {e}")})),
        };
        let est = sink.buffer_bytes_estimate();
        let lvls: Vec<Value> = sink
            .level_infos()
            .into_iter()
            .map(|l| {
                let (cols, rows) = l.tile_grid(tile_size);
                json!({"level": l.level, "width": l.width, "height": l.height, "cols": cols, "rows": rows})
            })
            .collect();
        let strip = rgba.as_view();
        if let Err(e) = sink.consume(&strip) {
            return (500, json!({"error": format!("tile push: {e}")}));
        }
        if let Err(e) = sink.finish() {
            return (500, json!({"error": format!("tile finish: {e}")}));
        }
        let wr = sink.into_writer();
        let written = wr.tiles_written();
        let skipped = wr.tiles_skipped();
        let store = wr.into_store();
        let samples = collect_sample_tiles(state, &store);
        (lvls, written, skipped, est, samples)
    };

    (
        200,
        json!({
            "ok": true,
            "layout": layout_name,
            "tile_size": tile_size,
            "skip_blanks": skip_blanks,
            "width": w,
            "height": h,
            "ms": t0.elapsed().as_secs_f64() * 1000.0,
            "tiles_written": written,
            "tiles_skipped": skipped,
            "buffer_bytes_estimate": buffer_est,
            "levels": levels_json,
            "sample_tiles": sample_tiles,
        }),
    )
}

fn collect_sample_tiles(state: &StudioState, store: &MemoryStore) -> Vec<Value> {
    let mut entries: Vec<(&String, &Vec<u8>)> = store
        .files
        .iter()
        .filter(|(k, _)| k.ends_with(".png"))
        .collect();
    entries.sort_by(|a, b| b.0.cmp(a.0));
    entries
        .into_iter()
        .take(16)
        .map(|(path, bytes)| {
            let aid = state.store_artifact("image/png", bytes.clone());
            json!({
                "path": path,
                "bytes": bytes.len(),
                "url": format!("/api/artifact/{aid}"),
            })
        })
        .collect()
}

pub(crate) fn handle_audit() -> Value {
    json!({
        "summary": {
            "newly_wired": 6,
            "wired": 6,
            "open_gaps": 8,
        },
        "items": [
            {
                "id": "agx_zentone_canonical",
                "title": "zentone 0.3 + Custom AgX CDL across Canonical DAG, zencodecs & Streaming ToneMapSource",
                "status": "newly_wired",
                "location": "zencodecs/src/tonemap_agx.rs, src/canonical/runtime/ops.rs, src/sources/tonemap.rs",
                "detail": "Replaced the 'HDR tone_map execution is not yet implemented' stub. Wired all 14 zentone/BT.2446A operators + custom ASC CDL AgX look into Canonical DAG, streaming ToneMapSource, NodeOp::ToneMap, and zenpipe.tonemap zennode.",
                "probe_id": "probe_agx_hdr",
            },
            {
                "id": "canonical_zenfilters_all",
                "title": "All 55+ zenfilters zennodes unlocked inside Canonical DAG & Streaming Video",
                "status": "newly_wired",
                "location": "src/canonical/graph.rs, src/canonical/json/parse_ops.rs, src/canonical/runtime/ops.rs",
                "detail": "Added FilterNodeOp::Zennode accepting both 'zenfilters.<name>' and {'zennode': {'id', 'params'}} so clarity, vignette, film_look, asc_cdl, dehaze, bilateral, bloom, etc. run in Oklab linear light on stills and video.",
                "probe_id": "probe_zennode_filter",
            },
            {
                "id": "zeneditor_crop_auto",
                "title": "zeneditor CropMode::Auto -> CropWhitespace",
                "status": "newly_wired",
                "location": "zeneditor/src/pipeline.rs:75",
                "detail": "Replaced dead TODO stub with zenpipe::zennode_defs::CropWhitespace { threshold: 0.02 }.",
                "probe_id": null,
            },
            {
                "id": "cmd_gainmap_reconstruct",
                "title": "zenpipe-cmd job JSON hdr='reconstruct' -> GainMapMode::Reconstruct",
                "status": "newly_wired",
                "location": "zenpipe-cmd/src/job_json.rs:219",
                "detail": "Previously only mapped 'strip' vs default 'preserve', silently ignoring 'reconstruct'.",
                "probe_id": null,
            },
            {
                "id": "cmd_full_features",
                "title": "zenpipe-cmd full codec + HDR + AV1/VP8/VP9 media + IQA + Studio UI",
                "status": "newly_wired",
                "location": "zenpipe-cmd/Cargo.toml, zenpipe-cmd/src/studio/",
                "detail": "Enabled nodes-avif, nodes-heic, nodes-tiff, job-ultrahdr, canonical-json, all-media, iqa, imageflow-compat, and added `zenpipe serve` interactive studio.",
                "probe_id": null,
            },
            {
                "id": "streaming_tonemap_node",
                "title": "Streaming ToneMapSource + NodeOp::ToneMap + zenpipe.tonemap",
                "status": "newly_wired",
                "location": "src/sources/tonemap.rs, src/graph/compile.rs, src/zennode_defs/mod.rs",
                "detail": "Pointwise HDR->SDR tone mapping streams row-by-row via RowPlan without full-frame materialization.",
                "probe_id": "probe_agx_hdr",
            },
            {
                "id": "video_o1_streaming",
                "title": "O(1)-Frame Streaming Video Transcode (PlanarStripSource + VideoStream)",
                "status": "wired",
                "location": "src/sources/planar.rs, zencodecs/src/media/pump/video_encode.rs",
                "detail": "Streams decoded YUV frames through deferred geometry/filter/tonemap ops and encodes frame-by-frame within a single-frame max_memory_bytes cap.",
                "probe_id": "probe_video_streaming",
            },
            {
                "id": "orient_preserve_carrier",
                "title": "OrientationMode::PreserveCarrier (0-Byte Rotation Materialization)",
                "status": "wired",
                "location": "src/orchestrate.rs, src/job/mod.rs",
                "detail": "Keeps stored scanline order and propagates EXIF/container orientation tag instead of materializing full frame for 90/270-degree rotation.",
                "probe_id": "probe_orient_carrier",
            },
            {
                "id": "linear_matte_default",
                "title": "Linear-Light Matte Compositing Default (MatteBlend::Linear)",
                "status": "wired",
                "location": "src/ops.rs:175, src/canonical/runtime/ops.rs",
                "detail": "Composites alpha onto matte/background in linear premultiplied light by default.",
                "probe_id": null,
            },
            {
                "id": "tile_pyramid_streaming",
                "title": "Single-Pass Streaming TilePyramidSink (DZI / IIIF / GoogleMaps / Zoomify)",
                "status": "wired",
                "location": "src/tiles/mod.rs, src/tiles/writer.rs",
                "detail": "Memory scales with image width, not height; supports parallel row encoding and blank-tile skip.",
                "probe_id": null,
            },
            {
                "id": "iqa_verify_loop",
                "title": "Perceptual Coding::Verify Loop (ZensimA / SSIMULACRA2 / Butteraugli)",
                "status": "wired",
                "location": "zencodecs/src/iqa.rs, src/canonical/runtime/",
                "detail": "Binary-searches encoder quality to satisfy target perceptual metric score with full provenance in OutputV2.",
                "probe_id": "probe_iqa_verify",
            },
            {
                "id": "simd_accelerators",
                "title": "zenpixels-convert + zenfilters SIMD Accelerators (attune + magemath)",
                "status": "wired",
                "location": "src/format/mod.rs, zenfilters/src/simd/",
                "detail": "Unified AVX2/AVX-512/NEON/WASM SIMD dispatch with safe scalar parity.",
                "probe_id": null,
            },
            {
                "id": "gap_make_gain_map",
                "title": "Canonical MakeGainMap derivation & container attachment",
                "status": "open_gap",
                "location": "src/canonical/runtime/exec.rs:85",
                "detail": "Canonical runtime still returns an error for MakeGainMap even though zentone::gainmap::LumaGainMapSplitter graduated to stable zentone 0.3.0; container sidecar attachment in Engine is not wired yet.",
                "probe_id": "probe_gap_make_gain_map",
            },
            {
                "id": "gap_video_8bit_encode",
                "title": "Video encode path converts to 8-bit 4:2:0 BT.709 (10-bit/HDR video encode pending)",
                "status": "open_gap",
                "location": "zencodecs/src/media/pump/video_encode.rs",
                "detail": "PlanarStripSource preserves 10/16-bit & wide-gamut CICP on decode/transform, but encode_frame_stream_to_video currently quantizes output frames to 8-bit 4:2:0 BT.709; non-video tracks also require TrackPolicy::DropOther when rewriting video.",
                "probe_id": null,
            },
            {
                "id": "gap_bridge_convert_single",
                "title": "bridge::convert_single fallback omits 5 zenlayout nodes when unfused",
                "status": "open_gap",
                "location": "src/bridge/convert.rs:215-240",
                "detail": "zenlayout.crop_percent, crop_margins, expand_canvas, region_viewport, and auto_deskew succeed when fused via compile_geometry_run(source_w>0), but fail in convert_single if source dims are unknown or in a mixed non-geometry group.",
                "probe_id": "probe_gap_bridge_single",
            },
            {
                "id": "gap_zeneditor_stubs",
                "title": "zeneditor RotationMode::Arbitrary no-op & hardcoded make_source_info",
                "status": "open_gap",
                "location": "zeneditor/src/pipeline.rs:95, 252",
                "detail": "RotationMode::Arbitrary ignores degrees (waiting on stable zenfilters RotateDef); make_source_info hardcodes RGBA8_SRGB, is_hdr=false, has_gain_map=false, exif_orientation=1.",
                "probe_id": null,
            },
            {
                "id": "gap_riapi_decoder_hints",
                "title": "RIAPI decoder downscale hints (W6) & codec-specific effort keys (W10)",
                "status": "open_gap",
                "location": "src/riapi/, src/job/mod.rs",
                "detail": "RIAPI decode hints do not yet trigger JPEG 1/2/4/8 IDCT downscale or WebP decode-time scaling; some codec-specific RIAPI quality/effort keys fall back to generic scale.",
                "probe_id": null,
            },
            {
                "id": "gap_riapi_canvas_divergence",
                "title": "zennode RIAPI mode=crop/stretch & scale=canvas omits canvas padding",
                "status": "open_gap",
                "location": "src/zennode_defs/riapi.rs",
                "detail": "Maps mode=crop&scale=canvas -> WithinCrop and mode=stretch&scale=canvas -> Distort without canvas padding, diverging from imageflow_compat.",
                "probe_id": null,
            },
            {
                "id": "gap_avif_autotune_stub",
                "title": "AvifAutotune defaults to stub(); zensim+zenanalyze per-codec auto-tune (#30) & CVVDP DPR (#31) deferred",
                "status": "open_gap",
                "location": "src/avif_autotune.rs, docs/issues",
                "detail": "AvifAutotune requires an external bake file; unified zenanalyze + zensim-b/c codec tuning and CVVDP DPR quality curve remain deferred upstream.",
                "probe_id": null,
            },
            {
                "id": "gap_stale_avif_doc",
                "title": "Stale doc comment in zencodecs/src/encode.rs:438 claiming AVIF tmap embed is unimplemented",
                "status": "open_gap",
                "location": "zencodecs/src/encode.rs:438 vs avif_enc.rs:133",
                "detail": "AVIF tmap gain-map embedding is implemented in avif_enc.rs:133, but the encode.rs doc comment still states otherwise.",
                "probe_id": null,
            }
        ]
    })
}

pub(crate) fn handle_audit_probe(state: &StudioState, body: &[u8]) -> (u16, Value) {
    let req: Value = match serde_json::from_slice(body) {
        Ok(v) => v,
        Err(e) => return (400, json!({"error": format!("invalid JSON: {e}")})),
    };
    let probe_id = req["probe_id"].as_str().unwrap_or("");
    let t0 = Instant::now();

    match probe_id {
        "probe_agx_hdr" => {
            let Some(f) = state.get_input("hdr_neon_sunset") else {
                return (500, json!({"error": "missing hdr_neon_sunset"}));
            };
            let json_pipe = br#"{
                "steps": [
                    {"decode": {"input": "hdr"}},
                    {"tone_map": {
                        "method": "agx_custom",
                        "source_peak": {"fixed": 4000.0},
                        "agx_look": {"exposure_ev": 0.15, "slope": [1.04, 1.0, 0.96], "offset": [0.0, 0.0, 0.0], "power": [1.22, 1.22, 1.22], "saturation": 1.18}
                    }},
                    {"encode": {"output": "out", "format": "png"}}
                ]
            }"#;
            let job = parse_pipeline_json(json_pipe, WireLimitConfig::default()).unwrap();
            let rt = PipelineRuntime::new(Arc::clone(&state.engine), HostServices::new());
            let b = Bindings::new().with_bytes("hdr", &f.bytes).unwrap();
            match rt.prepare(&job, b).and_then(|p| p.run()) {
                Ok(res) => {
                    let art = res.artifact("out").unwrap();
                    let aid = state.store_artifact(&art.mime, art.bytes.clone());
                    (
                        200,
                        json!({
                            "probe_id": probe_id,
                            "passed": true,
                            "ms": t0.elapsed().as_secs_f64() * 1000.0,
                            "summary": format!("HDR 16-bit PQ 640x400 -> AgX Custom CDL -> SDR PNG ({} bytes)", art.bytes.len()),
                            "preview_url": format!("/api/artifact/{aid}"),
                        }),
                    )
                }
                Err(e) => (
                    200,
                    json!({"probe_id": probe_id, "passed": false, "summary": format!("{e}")}),
                ),
            }
        }
        "probe_zennode_filter" => {
            let json_pipe = br#"{
                "steps": [
                    {"canvas": {"width": 160, "height": 100, "fill": [210, 155, 110, 255]}},
                    {"filter": {"zenfilters.vignette": {"strength": 0.8, "midpoint": 0.35}}},
                    {"filter": {"zennode": {"id": "zenfilters.clarity", "params": {"amount": 0.35}}}},
                    {"encode": {"output": "out", "format": "png"}}
                ]
            }"#;
            let job = parse_pipeline_json(json_pipe, WireLimitConfig::default()).unwrap();
            let rt = PipelineRuntime::new(
                Arc::clone(&state.engine),
                HostServices::new().with_workspace_policy(WorkspacePolicy::BestEffort),
            );
            match rt.prepare(&job, Bindings::new()).and_then(|p| p.run()) {
                Ok(res) => {
                    let art = res.artifact("out").unwrap();
                    let aid = state.store_artifact(&art.mime, art.bytes.clone());
                    (
                        200,
                        json!({
                            "probe_id": probe_id,
                            "passed": true,
                            "ms": t0.elapsed().as_secs_f64() * 1000.0,
                            "summary": format!("Executed zenfilters.vignette + zenfilters.clarity via FilterNodeOp::Zennode ({} bytes PNG)", art.bytes.len()),
                            "preview_url": format!("/api/artifact/{aid}"),
                        }),
                    )
                }
                Err(e) => (
                    200,
                    json!({"probe_id": probe_id, "passed": false, "summary": format!("{e}")}),
                ),
            }
        }
        "probe_video_streaming" => {
            let Some(f) = state.get_input("video_neon_motion_webm") else {
                return (500, json!({"error": "missing video_neon_motion_webm"}));
            };
            let cap = 2_000_000u64; // 2 MB cap for 24-frame clip (4.6 MB materialized)
            let json_pipe = br#"{
                "steps": [
                    {"decode": {"input": "clip"}},
                    {"geometry": {"resize": {"width": 160, "height": 100, "kernel": "robidoux"}}},
                    {"encode": {
                        "output": "out",
                        "format": "webm",
                        "video_codec": "vp8",
                        "sequence": {"preserve": {
                            "timing": {"quantize_endpoints": {"max_boundary_error": {"numerator": 1, "denominator": 1000}}},
                            "loops": {"set": {"plays": 1}}
                        }}
                    }}
                ]
            }"#;
            let job = parse_pipeline_json(json_pipe, WireLimitConfig::default()).unwrap();
            let rt = PipelineRuntime::new(
                Arc::clone(&state.engine),
                HostServices::new()
                    .with_workspace_policy(WorkspacePolicy::BestEffort)
                    .with_limits(ResourceLimits::default().with_max_memory(cap)),
            );
            let b = Bindings::new().with_bytes("clip", &f.bytes).unwrap();
            match rt.prepare(&job, b).and_then(|p| p.run()) {
                Ok(res) => {
                    let art = res.artifact("out").unwrap();
                    (
                        200,
                        json!({
                            "probe_id": probe_id,
                            "passed": true,
                            "ms": t0.elapsed().as_secs_f64() * 1000.0,
                            "summary": format!("Streamed 24f VP8 WebM -> 160x100 within 2.0 MB budget (materialized 24 frames = 4.6 MB); output {} bytes", art.bytes.len()),
                        }),
                    )
                }
                Err(e) => (
                    200,
                    json!({"probe_id": probe_id, "passed": false, "summary": format!("{e}")}),
                ),
            }
        }
        "probe_orient_carrier" => {
            let Some(f) = state.get_input("p3_rotated_card") else {
                return (500, json!({"error": "missing p3_rotated_card"}));
            };
            let tc = TraceConfig::full();
            let reg = zenpipe::full_registry();
            let nodes = reg.from_querystring("w=240&mode=max").instances;
            let carrier = ImageJob::new()
                .add_input_ref(0, &f.bytes)
                .with_nodes(&nodes)
                .with_orientation_mode(OrientationMode::PreserveCarrier)
                .with_output_extension("jpg")
                .with_trace(&tc)
                .run();
            let bake = ImageJob::new()
                .add_input_ref(0, &f.bytes)
                .with_nodes(&nodes)
                .with_orientation_mode(OrientationMode::Bake)
                .with_output_extension("jpg")
                .with_trace(&tc)
                .run();
            match (carrier, bake) {
                (Ok(c), Ok(b)) => {
                    let cm = c
                        .trace
                        .as_ref()
                        .map(|t| t.graph.entries.iter().filter(|e| e.materializes).count())
                        .unwrap_or(0);
                    let bm = b
                        .trace
                        .as_ref()
                        .map(|t| t.graph.entries.iter().filter(|e| e.materializes).count())
                        .unwrap_or(0);
                    let cp = c
                        .trace
                        .as_ref()
                        .and_then(|t| t.graph.memory.as_ref())
                        .map(|m| {
                            m.lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .peak_bytes()
                        })
                        .unwrap_or(0);
                    let bp = b
                        .trace
                        .as_ref()
                        .and_then(|t| t.graph.memory.as_ref())
                        .map(|m| {
                            m.lock()
                                .unwrap_or_else(std::sync::PoisonError::into_inner)
                                .peak_bytes()
                        })
                        .unwrap_or(0);
                    (
                        200,
                        json!({
                            "probe_id": probe_id,
                            "passed": true,
                            "ms": t0.elapsed().as_secs_f64() * 1000.0,
                            "summary": format!("PreserveCarrier: {cm} materializations ({cp} B peak) vs Bake: {bm} materializations ({bp} B peak)"),
                        }),
                    )
                }
                (Err(e), _) | (_, Err(e)) => (
                    200,
                    json!({"probe_id": probe_id, "passed": false, "summary": format!("{e}")}),
                ),
            }
        }
        "probe_iqa_verify" => {
            let json_pipe = br#"{
                "steps": [
                    {"canvas": {"width": 96, "height": 96, "fill": [130, 175, 215, 255]}},
                    {"encode": {"output": "out", "format": "jpeg", "coding": {"verify": {"metric": "zensim_a", "value": 85.0}}}}
                ]
            }"#;
            let job = parse_pipeline_json(json_pipe, WireLimitConfig::default()).unwrap();
            let rt = PipelineRuntime::new(Arc::clone(&state.engine), HostServices::new());
            match rt.prepare(&job, Bindings::new()).and_then(|p| p.run()) {
                Ok(res) => {
                    let o = &res.output_v2().outputs[0];
                    (
                        200,
                        json!({
                            "probe_id": probe_id,
                            "passed": true,
                            "ms": t0.elapsed().as_secs_f64() * 1000.0,
                            "summary": format!("ZensimA verified: score={:.2} (target 85.0), quality={:?}, attempts={:?}",
                                o.verified_score_f64.unwrap_or(0.0), o.verified_quality, o.verify_attempts),
                        }),
                    )
                }
                Err(e) => (
                    200,
                    json!({"probe_id": probe_id, "passed": false, "summary": format!("{e}")}),
                ),
            }
        }
        "probe_gap_make_gain_map" => {
            let json_pipe = br#"{
                "graph": {
                    "nodes": {
                        "base": {"canvas": {"width": 32, "height": 32, "fill": [128, 128, 128, 255]}},
                        "alt": {"canvas": {"width": 32, "height": 32, "fill": [255, 200, 180, 255]}},
                        "gm": {"make_gain_map": {}},
                        "enc": {"encode": {"output": "out", "format": "jpeg"}}
                    },
                    "edges": [
                        {"from": "base", "to": "gm", "port": "base"},
                        {"from": "alt", "to": "gm", "port": "alternate"},
                        {"from": "gm", "to": "enc"}
                    ]
                }
            }"#;
            let job = parse_pipeline_json(json_pipe, WireLimitConfig::default()).unwrap();
            let rt = PipelineRuntime::new(Arc::clone(&state.engine), HostServices::new());
            let err_str = match rt.prepare(&job, Bindings::new()).and_then(|p| p.run()) {
                Ok(_) => "Unexpectedly succeeded!".to_string(),
                Err(e) => format!("Confirmed open gap error: {e}"),
            };
            (
                200,
                json!({
                    "probe_id": probe_id,
                    "passed": true,
                    "is_gap_repro": true,
                    "ms": t0.elapsed().as_secs_f64() * 1000.0,
                    "summary": err_str,
                }),
            )
        }
        "probe_gap_bridge_single" => {
            let node: Box<dyn zennode::NodeInstance> =
                Box::new(zenpipe::zennode_defs::CropPercent {
                    x: 0.1,
                    y: 0.1,
                    w: 0.8,
                    h: 0.8,
                });
            let nodes = [node];
            let err_str = match zenpipe::bridge::compile_nodes(&nodes, &[], 0, 0, None) {
                Ok(_) => "Unexpectedly succeeded with unknown source dims!".to_string(),
                Err(e) => format!("Confirmed open gap (source_w=0 fallback): {e}"),
            };
            (
                200,
                json!({
                    "probe_id": probe_id,
                    "passed": true,
                    "is_gap_repro": true,
                    "ms": t0.elapsed().as_secs_f64() * 1000.0,
                    "summary": err_str,
                }),
            )
        }
        _ => (
            404,
            json!({"error": format!("unknown probe_id '{probe_id}'")}),
        ),
    }
}
