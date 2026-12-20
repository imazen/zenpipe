//! Top-level execution: v2 Framewise → zenpipe streaming pipeline → encoded output.
//!
//! Handles two Framewise modes:
//! - **Steps**: Linear `Vec<Node>` — sequential pipeline.
//! - **Graph**: DAG with explicit edges — compositing, fan-out, watermarks.
//!
//! Fully streaming: decode (row batches) → process (strips) → encode (push_rows).
//! No full-frame materialization for JPEG/PNG. Formats that don't support
//! streaming decode (WebP, TIFF) fall back to full-frame + MaterializedSource.

use std::collections::HashMap;

use crate::Source as _;
use imageflow_types::{self as s, Framewise, Node};
use whereat::at;
use zencodecs::{AllowedFormats, CodecPolicy, ImageFacts, select_format_from_intent};

use super::cms::{apply_icc_transform, apply_png_gamma_transform, ensure_srgb_rgba8};
use super::translate::{self, TranslateError, TranslatedPipeline};

// ─── Tracing ───

/// Build a pipeline with optional tracing.
///
/// When `ZENPIPE_TRACE=1` (or `ZENPIPE_TRACE=full`), enables tracing and
/// prints the pipeline trace to stderr after compilation. When
/// `ZENPIPE_TRACE=svg`, also writes an SVG to `/tmp/zenpipe_trace.svg`.
///
/// Zero cost when the env var is unset — `build_pipeline` is called directly.
fn build_pipeline_maybe_traced(
    source: Box<dyn crate::Source>,
    nodes: &[Box<dyn zennode::NodeInstance>],
    converters: &[&dyn crate::bridge::NodeConverter],
) -> crate::PipeResult<crate::PipelineResult> {
    let trace_mode = std::env::var("ZENPIPE_TRACE").unwrap_or_default();
    if trace_mode.is_empty() {
        return crate::bridge::build_pipeline(source, nodes, converters);
    }

    let config = if trace_mode == "full" || trace_mode == "svg" {
        crate::trace::TraceConfig::full()
    } else {
        crate::trace::TraceConfig::metadata_only()
    };

    // Build origin annotations from node schema IDs.
    let origins: Vec<(String, String)> = nodes
        .iter()
        .map(|n| {
            let schema_id = n.schema().id;
            let origin = match schema_id {
                "imageflow.resample2d" => "Ir4Expand:Resample2D",
                "imageflow.crop_whitespace" => "Ir4Expand:CropWhitespace",
                "imageflow.fill_rect" => "Ir4Expand:FillRect",
                "imageflow.round_corners" => "Ir4Expand:RoundImageCorners",
                "imageflow.remove_alpha" => "Ir4Expand:RemoveAlpha",
                id if id.starts_with("zenlayout.") => "Ir4Expand → translate.rs",
                id if id.starts_with("zenresize.") => "Ir4Expand → translate.rs",
                id if id.starts_with("zenfilters.") => "Ir4Expand:ColorFilterSrgb",
                _ => "translate.rs",
            };
            (schema_id.to_string(), origin.to_string())
        })
        .collect();

    let (result, mut trace) =
        crate::bridge::build_pipeline_traced(source, nodes, converters, &config)?;

    // Annotate graph entries with origin info from the node list.
    // Match by node name (schema_id maps to NodeOp name).
    for entry in &mut trace.graph.entries {
        if entry.origin.is_none() && !entry.implicit {
            // Find matching origin by name heuristic.
            let origin = origins.iter().find(|(schema, _)| {
                schema.ends_with(&format!(".{}", entry.name.to_lowercase()))
                    || (entry.name == "Resize" && schema == "imageflow.resample2d")
                    || (entry.name == "Constrain" && schema.contains("constrain"))
                    || (entry.name == "AutoOrient" && schema.contains("orient"))
                    || (entry.name == "Crop" && schema.contains("crop"))
            });
            if let Some((_, orig)) = origin {
                entry.origin = Some(orig.clone());
            }
        }
    }

    // Print full trace to stderr.
    eprintln!("{}", trace.to_text());

    // Write SVG if requested.
    if trace_mode == "svg" {
        let svg = trace.graph.to_svg();
        let _ = std::fs::write("/tmp/zenpipe_trace.svg", &svg);
        eprintln!("[trace] SVG written to /tmp/zenpipe_trace.svg");
    }

    Ok(result)
}

// ─── Error type ───

/// Error from the zen pipeline execution.
#[derive(Debug)]
pub enum ZenError {
    Translate(TranslateError),
    Codec(String),
    /// Pipeline error with preserved source location trace.
    Pipeline(whereat::At<crate::PipeError>),
    Io(String),
    SizeLimit(String),
}

impl std::fmt::Display for ZenError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Translate(e) => write!(f, "translate: {e}"),
            Self::Codec(e) => write!(f, "codec: {e}"),
            Self::Pipeline(e) => write!(f, "pipeline: {}", e.full_trace()),
            Self::Io(e) => write!(f, "io: {e}"),
            Self::SizeLimit(e) => write!(f, "SizeLimitExceeded: {e}"),
        }
    }
}

impl std::error::Error for ZenError {}

impl From<TranslateError> for ZenError {
    fn from(e: TranslateError) -> Self {
        Self::Translate(e)
    }
}

impl From<crate::PipeError> for ZenError {
    fn from(e: crate::PipeError) -> Self {
        Self::Pipeline(at!(e))
    }
}

impl From<whereat::At<crate::PipeError>> for ZenError {
    fn from(e: whereat::At<crate::PipeError>) -> Self {
        Self::Pipeline(e)
    }
}

// ─── Result type ───

/// Output from a single encode operation.
pub struct ZenEncodeResult {
    pub io_id: i32,
    pub bytes: Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub mime_type: &'static str,
    pub extension: &'static str,
}

// ─── Public API ───

/// Probe an image and return metadata without decoding pixels.
///
/// `width`/`height` are **display-oriented**: EXIF/container orientation is
/// applied before returning, so a portrait JPEG stored landscape with EXIF
/// orientation 6 reports the portrait dimensions — matching imageflow's
/// `v1/get_image_info` (`swap_dimensions_by_exif`) so this can back that
/// endpoint as a probe (zenpipe#16). `orientation` is reported as
/// `Identity` because it has already been folded into the dimensions; the
/// raw stored dimensions are available from `zencodecs::from_bytes`.
pub fn zen_get_image_info(data: &[u8]) -> Result<zencodecs::ImageInfo, ZenError> {
    let mut info = zencodecs::from_bytes(data).map_err(|e| ZenError::Codec(format!("{e}")))?;
    let (w, h) = (info.display_width(), info.display_height());
    info.width = w;
    info.height = h;
    info.orientation = zencodec::Orientation::Identity;
    Ok(info)
}

/// Result of executing a framewise pipeline.
pub struct ExecuteResult {
    pub encode_results: Vec<ZenEncodeResult>,
    pub captured_dimensions: CapturedBitmaps,
    /// Source image info from probe, keyed by decode io_id.
    pub decode_infos: Vec<(i32, zencodecs::ImageInfo)>,
}

/// Execute a v2 Framewise pipeline through the zen streaming engine.
///
/// `io_buffers` maps io_id → input bytes. Returns encode results and
/// any dimensions captured by `CaptureBitmapKey` nodes.
pub fn execute_framewise(
    framewise: &Framewise,
    io_buffers: &HashMap<i32, Vec<u8>>,
    security: &imageflow_types::ExecutionSecurity,
    job_options: &imageflow_types::JobOptions,
) -> Result<ExecuteResult, ZenError> {
    // Collect decode info from probing input buffers.
    let decode_infos = collect_decode_infos(framewise, io_buffers);

    // Check decode dimensions against security limits.
    for (_io_id, info) in &decode_infos {
        check_security_limit(info.width, info.height, &security.max_decode_size, "decode")?;

        // ExecutionSecurity::max_total_file_pixels — total decoded pixels
        // across all frames (imageflow: frame_count × width × height).
        if let Some(max_total) = security.max_total_file_pixels {
            let frames = u64::from(info.frame_count().unwrap_or(1).max(1));
            let total = (info.width as u64)
                .saturating_mul(info.height as u64)
                .saturating_mul(frames);
            if total > max_total {
                return Err(ZenError::SizeLimit(format!(
                    "total decoded pixels {total} (w{} × h{} × {frames} frames) exceed \
                     security.max_total_file_pixels {max_total}",
                    info.width, info.height
                )));
            }
        }
    }

    match framewise {
        Framewise::Steps(steps) => {
            let (results, captures) = execute_steps(steps, io_buffers, security, job_options)?;
            Ok(ExecuteResult {
                encode_results: results,
                captured_dimensions: captures,
                decode_infos,
            })
        }
        Framewise::Graph(graph) => {
            let results = execute_graph(graph, io_buffers, security, job_options)?;
            Ok(ExecuteResult {
                encode_results: results,
                captured_dimensions: CapturedBitmaps {
                    captures: HashMap::new(),
                },
                decode_infos,
            })
        }
    }
}

// ─── Steps mode (linear pipeline) ───

use super::captured::CapturedBitmap;

/// Bitmaps captured by CaptureBitmapKey nodes.
pub struct CapturedBitmaps {
    pub captures: HashMap<i32, CapturedBitmap>,
}

fn execute_steps(
    steps: &[Node],
    io_buffers: &HashMap<i32, Vec<u8>>,
    security: &imageflow_types::ExecutionSecurity,
    job_options: &imageflow_types::JobOptions,
) -> Result<(Vec<ZenEncodeResult>, CapturedBitmaps), ZenError> {
    execute_steps_with_overrides(steps, io_buffers, security, job_options, HashMap::new())
}

/// [`execute_steps`] with graph-mode overrides: node positions in `overrides`
/// translate to the given pre-built instances (resolved `input`-edge subtrees
/// as `imageflow.exact_overlay`) instead of their normal translation.
fn execute_steps_with_overrides(
    steps: &[Node],
    io_buffers: &HashMap<i32, Vec<u8>>,
    security: &imageflow_types::ExecutionSecurity,
    job_options: &imageflow_types::JobOptions,
    overrides: HashMap<usize, Box<dyn zennode::NodeInstance>>,
) -> Result<(Vec<ZenEncodeResult>, CapturedBitmaps), ZenError> {
    // Pre-process: expand CommandString nodes using source dimensions from probe.
    // Overrides are positional: they are only ever passed for graph branches,
    // which cannot contain CommandString (imageflow rejects it in graphs), so
    // expansion never shifts an overridden index. Enforced here.
    if !overrides.is_empty()
        && steps
            .iter()
            .any(|n| matches!(n, Node::CommandString { .. }))
    {
        return Err(ZenError::Pipeline(at!(crate::PipeError::Op(
            "graph overrides cannot be combined with CommandString steps".into()
        ))));
    }
    let expanded = expand_command_strings(steps, io_buffers)?;
    let mut steps = expanded.steps;
    let raw_querystring = expanded.raw_querystring;

    // Remove no-op Resample2D nodes where output matches source dimensions.
    // RIAPI expansion inserts Resample2D even for "format=png" (no resize requested).
    // Passing source pixels through a resampling filter at 1:1 introduces rounding
    // errors (delta up to ~49 for Robidoux). V2's graph engine optimizes these away;
    // the zen pipeline must do the same.
    if overrides.is_empty() {
        remove_noop_resample(&mut steps, io_buffers);
    }

    // Probe source once for alpha detection.
    let source_has_alpha = source_has_alpha(&steps, io_buffers);

    // Track whether the pipeline produces meaningful alpha content.
    // When the source has no alpha and no node creates alpha, the zen bitmap's
    // alpha_meaningful flag should be false — matching v2's behavior where
    // normalize_unused_alpha() sets alpha to 255 for opaque sources.
    let alpha_meaningful = source_has_alpha || pipeline_creates_alpha(&steps);

    // Collect capture IDs before translation (CaptureBitmapKey is a no-op in translate).
    let capture_ids: Vec<i32> = steps
        .iter()
        .filter_map(|n| match n {
            Node::CaptureBitmapKey { capture_id } => Some(*capture_id),
            _ => None,
        })
        .collect();

    let mut pipeline = translate::translate_nodes_with_overrides(&steps, io_buffers, overrides)?;

    // Apply c.focus / c.zoom / c.finalmode from the raw RIAPI querystring.
    // This injects SmartCropAnalyze nodes and sets gravity on Constrain nodes.
    if let Some(ref qs) = raw_querystring {
        super::riapi::apply_c_focus_postprocessing(&mut pipeline.nodes, qs);
    }

    let has_encode = pipeline.encode_io_id.is_some();

    // Handle CreateCanvas — create solid-color source instead of decoding.
    if let Some(ref canvas) = pipeline.create_canvas {
        check_security_limit(
            canvas.w,
            canvas.h,
            &security.max_frame_size,
            "max_frame_size",
        )?;
        let source = create_canvas_source(canvas)?;
        let source = ensure_srgb_rgba8(source)?;

        let converters = super::converter::imageflow_converters();
        let converters: &[&dyn crate::bridge::NodeConverter] = &converters;
        let pipe_result = build_pipeline_maybe_traced(source, &pipeline.nodes, converters)?;

        let out_w = pipe_result.source.width();
        let out_h = pipe_result.source.height();

        let mut captures = HashMap::new();
        if has_encode && capture_ids.is_empty() {
            let encode_io_id = pipeline.encode_io_id.unwrap();
            // Use the encoder preset's format, falling back to PNG.
            let codec_intent = pipeline
                .preset
                .as_ref()
                .map(|p| &p.intent)
                .cloned()
                .unwrap_or_default();
            let canvas_facts = zencodecs::ImageFacts::new()
                .with_alpha(true)
                .with_pixel_count(out_w as u64 * out_h as u64);
            let decision = zencodecs::select_format_from_intent(
                &codec_intent,
                &canvas_facts,
                &AllowedFormats::all(),
                &zencodecs::CodecPolicy::default(),
            )
            .unwrap_or_else(|_| zencodecs::FormatDecision::for_format(zencodecs::ImageFormat::Png));
            let results = stream_encode(pipe_result.source, &decision, encode_io_id)?;
            return Ok((results, CapturedBitmaps { captures }));
        } else {
            let materialized = pipe_result.materialize()?;
            let w = materialized.pixels.width();
            let h = materialized.pixels.height();
            let fmt = materialized.pixels.format();
            let data = materialized.pixels.data().to_vec();
            for id in &capture_ids {
                captures.insert(
                    *id,
                    CapturedBitmap {
                        width: w,
                        height: h,
                        pixels: data.clone(),
                        format: fmt.clone(),
                        alpha_meaningful,
                    },
                );
            }
            if has_encode {
                let encode_io_id = pipeline.encode_io_id.unwrap();
                let stride = w as usize * fmt.layout().bytes_per_pixel();
                let ps = zenpixels::PixelView::new(&data, w, h, stride, &fmt)
                    .map_err(|e| ZenError::Codec(format!("pixel slice: {e}")))?;
                let registry = AllowedFormats::all();
                let decision = zencodecs::FormatDecision::for_format(zencodecs::ImageFormat::Png);
                let output = zencodecs::EncodeRequest::new(decision.format)
                    .with_registry(registry)
                    .encode(ps)
                    .map_err(|e| ZenError::Codec(format!("encode: {e}")))?;
                return Ok((
                    vec![ZenEncodeResult {
                        io_id: encode_io_id,
                        bytes: output.into_vec(),
                        width: w,
                        height: h,
                        mime_type: decision.format.mime_type(),
                        extension: decision.format.extension(),
                    }],
                    CapturedBitmaps { captures },
                ));
            }
            return Ok((Vec::new(), CapturedBitmaps { captures }));
        }
    }

    let decode_io_id = pipeline
        .decode_io_id
        .ok_or_else(|| ZenError::Io("no decode node in pipeline".into()))?;
    let input_data = io_buffers
        .get(&decode_io_id)
        .ok_or_else(|| ZenError::Io(format!("no input buffer for io_id {decode_io_id}")))?;

    // ExecutionSecurity::max_input_file_bytes — bound the codec input stream
    // before any parsing (imageflow_types docs: default 256 MB when the field
    // deserializes to its default; None disables).
    if let Some(max_bytes) = security.max_input_file_bytes
        && input_data.len() > max_bytes
    {
        return Err(ZenError::SizeLimit(format!(
            "input is {} bytes; security.max_input_file_bytes is {max_bytes}",
            input_data.len()
        )));
    }

    // Animated inputs run per-frame pipelines (empty node lists degenerate to
    // a frame-for-frame re-encode). Skip when SelectFrame is set — that means
    // single-frame extraction, not animation.
    let has_select_frame = pipeline.decoder_commands.as_ref().is_some_and(|cmds| {
        cmds.iter()
            .any(|c| matches!(c, imageflow_types::DecoderCommand::SelectFrame(_)))
    });
    if has_encode && !has_select_frame {
        let registry = AllowedFormats::all();
        let info = zencodecs::from_bytes(input_data)
            .map_err(|e| ZenError::Codec(format!("probe: {e}")))?;
        if info.is_animation() {
            let encode_io_id = pipeline.encode_io_id.unwrap();
            let codec_intent = pipeline
                .preset
                .as_ref()
                .map(|p| &p.intent)
                .cloned()
                .unwrap_or_default();
            let decision = select_format_from_intent(
                &codec_intent,
                &ImageFacts::from_image_info(&info),
                &registry,
                &CodecPolicy::default(),
            )
            .map_err(|e| ZenError::Codec(format!("format: {e}")))?;

            let converters = super::converter::imageflow_converters();
            let converters: &[&dyn crate::bridge::NodeConverter] = &converters;
            let codec_limits = codec_limits_from_security(security);
            match crate::job::transcode_animated_nodes(
                input_data,
                &registry,
                Some(&codec_limits),
                None,
                &pipeline.nodes,
                converters,
                decision.format,
                decision.quality.quality,
                decision.lossless,
                decision.quality.effort,
                &zencodec::SharedPulse::default(),
                None,
            ) {
                Ok(Some((bytes, out_w, out_h))) => {
                    return Ok((
                        vec![ZenEncodeResult {
                            io_id: encode_io_id,
                            bytes,
                            width: out_w,
                            height: out_h,
                            mime_type: decision.format.mime_type(),
                            extension: decision.format.extension(),
                        }],
                        CapturedBitmaps {
                            captures: HashMap::new(),
                        },
                    ));
                }
                // Static target format: fall through — the standard path
                // encodes the composited first frame (imageflow behavior).
                Ok(None) => {}
                Err(e) => {
                    if let crate::PipeError::LimitExceeded(msg) = e.error() {
                        return Err(ZenError::SizeLimit(msg.clone()));
                    }
                    return Err(ZenError::Pipeline(e));
                }
            }
        }
    }

    // `JobOptions` is an empty reserved struct upstream (cms_mode was removed
    // from imageflow_types); the compat path defaults to v2 sRGB behavior.
    let _ = job_options;
    let codec_limits = codec_limits_from_security(security);
    let (decision, source, exif_flag) = probe_resolve_decode(
        input_data,
        &pipeline,
        &pipeline.decoder_commands,
        super::CompatCmsMode::default(),
        &codec_limits,
    )?;

    // Auto-apply EXIF orientation unless the pipeline already has an explicit orient node.
    // zenjpeg auto-orients by default (exif_flag returns 1/Identity after decode),
    // but other codecs may report orientation without applying it.
    let has_explicit_orient = pipeline
        .nodes
        .iter()
        .any(|n| n.schema().id == "zenlayout.orient");
    if exif_flag > 1 && !has_explicit_orient {
        let registry = super::translate::zen_registry();
        if let Some(def) = registry.get("zenlayout.orient")
            && let Ok(mut node) = def.create_default()
        {
            node.set_param("orientation", zennode::ParamValue::I32(exif_flag as i32));
            pipeline.nodes.insert(0, node);
        }
    }

    let converters = super::converter::imageflow_converters();
    let converters: &[&dyn crate::bridge::NodeConverter] = &converters;
    let pipe_result = build_pipeline_maybe_traced(source, &pipeline.nodes, converters)?;

    // Check encode dimensions against security limits.
    if has_encode {
        let out_w = pipe_result.source.width();
        let out_h = pipe_result.source.height();
        check_security_limit(out_w, out_h, &security.max_encode_size, "max_encode_size")?;
        check_security_limit(out_w, out_h, &security.max_frame_size, "max_frame_size")?;
    }

    let mut captures = HashMap::new();

    let results = if has_encode && capture_ids.is_empty() {
        // Standard path: stream directly to encoder.
        let encode_io_id = pipeline.encode_io_id.unwrap();
        stream_encode(pipe_result.source, &decision, encode_io_id)?
    } else if has_encode {
        // Has both encode and capture: materialize, capture, then one-shot encode.
        let materialized = pipe_result.materialize()?;
        let w = materialized.pixels.width();
        let h = materialized.pixels.height();
        let fmt = materialized.pixels.format();
        let data = materialized.pixels.data().to_vec();

        for id in &capture_ids {
            captures.insert(
                *id,
                CapturedBitmap {
                    width: w,
                    height: h,
                    pixels: data.clone(),
                    format: fmt.clone(),
                    alpha_meaningful,
                },
            );
        }

        // One-shot encode from materialized data.
        let stride = w as usize * fmt.layout().bytes_per_pixel();
        let pixel_slice = zenpixels::PixelView::new(&data, w, h, stride, &fmt)
            .map_err(|e| ZenError::Codec(format!("pixel slice: {e}")))?;

        let encode_io_id = pipeline.encode_io_id.unwrap();
        let registry = AllowedFormats::all();
        let (eff_quality, eff_lossless) = resolve_png_quantization(&decision);
        let output = zencodecs::EncodeRequest::new(decision.format)
            .with_quality(eff_quality)
            .with_lossless(eff_lossless)
            .with_registry(registry)
            .encode(pixel_slice)
            .map_err(|e| ZenError::Codec(format!("encode: {e}")))?;

        vec![ZenEncodeResult {
            io_id: encode_io_id,
            bytes: output.into_vec(),
            width: w,
            height: h,
            mime_type: decision.format.mime_type(),
            extension: decision.format.extension(),
        }]
    } else {
        // No encode — materialize for capture only.
        let materialized = pipe_result.materialize()?;
        let w = materialized.pixels.width();
        let h = materialized.pixels.height();
        let fmt = materialized.pixels.format();
        let data = materialized.pixels.data().to_vec();

        for id in &capture_ids {
            captures.insert(
                *id,
                CapturedBitmap {
                    width: w,
                    height: h,
                    pixels: data.clone(),
                    format: fmt.clone(),
                    alpha_meaningful,
                },
            );
        }
        Vec::new()
    };

    Ok((results, CapturedBitmaps { captures }))
}

// ─── Graph mode (DAG with compositing, fan-out) ───

fn execute_graph(
    graph: &s::Graph,
    io_buffers: &HashMap<i32, Vec<u8>>,
    security: &imageflow_types::ExecutionSecurity,
    job_options: &imageflow_types::JobOptions,
) -> Result<Vec<ZenEncodeResult>, ZenError> {
    // Decompose the DAG into per-output pipelines.
    //
    // For each encode node, trace backwards along CANVAS edges (the spine —
    // a compositing node's result is its canvas). Each INPUT edge into a
    // two-input node (DrawImageExact, CopyRectToCanvas) is resolved by
    // recursively executing that subtree to an RGBA8 bitmap, which is then
    // spliced into the spine as an `imageflow.exact_overlay` instance at the
    // compositing node's position. Shared subtrees are re-executed per use —
    // correctness first; imageflow graph compatibility is a hard commitment
    // (see JSON-JOB-SPEC.md §13).

    let preds = kinded_predecessors(graph);
    let mut encode_branches: Vec<GraphBranch> = Vec::new();

    for (key, node) in &graph.nodes {
        if let s::Node::Encode { .. } = node {
            let key_i32: i32 = key.parse().map_err(|_| {
                ZenError::Translate(translate::TranslateError::InvalidParam(format!(
                    "non-integer graph key: {key}"
                )))
            })?;
            encode_branches.push(resolve_graph_branch(
                graph, &preds, key_i32, io_buffers, security, 0,
            )?);
        }
    }

    if encode_branches.is_empty() {
        return Err(ZenError::Pipeline(at!(crate::PipeError::Op(
            "graph has no encode nodes".into(),
        ))));
    }

    // Execute each branch as a linear steps pipeline with overlay overrides.
    let mut all_results = Vec::new();

    for branch in encode_branches {
        let (results, _captures) = execute_steps_with_overrides(
            &branch.path,
            io_buffers,
            security,
            job_options,
            branch.overrides,
        )?;
        all_results.extend(results);
    }

    Ok(all_results)
}

/// Predecessor map keyed by edge kind: `to → [(from, kind)]`.
fn kinded_predecessors(graph: &s::Graph) -> HashMap<i32, Vec<(i32, s::EdgeKind)>> {
    let mut preds: HashMap<i32, Vec<(i32, s::EdgeKind)>> = HashMap::new();
    for edge in &graph.edges {
        preds
            .entry(edge.to)
            .or_default()
            .push((edge.from, edge.kind));
    }
    preds
}

/// One executable branch of a decomposed graph: the canvas-edge spine
/// (source → … → encode) plus resolved input-edge overlays keyed by their
/// position in the spine.
struct GraphBranch {
    path: Vec<s::Node>,
    overrides: HashMap<usize, Box<dyn zennode::NodeInstance>>,
}

/// Maximum input-edge recursion depth (nested composites of composites).
const MAX_GRAPH_COMPOSITE_DEPTH: u32 = 16;

/// Trace the spine ending at `tail`, resolving input-edge subtrees.
fn resolve_graph_branch(
    graph: &s::Graph,
    preds: &HashMap<i32, Vec<(i32, s::EdgeKind)>>,
    tail: i32,
    io_buffers: &HashMap<i32, Vec<u8>>,
    security: &imageflow_types::ExecutionSecurity,
    depth: u32,
) -> Result<GraphBranch, ZenError> {
    if depth > MAX_GRAPH_COMPOSITE_DEPTH {
        return Err(ZenError::Pipeline(at!(crate::PipeError::Op(format!(
            "graph composite nesting exceeds {MAX_GRAPH_COMPOSITE_DEPTH} levels"
        )))));
    }

    // Built back-to-front: (node, optional resolved overlay override).
    let mut rev_path: Vec<(s::Node, Option<Box<dyn zennode::NodeInstance>>)> = Vec::new();
    let mut current = tail;
    let mut visited = std::collections::HashSet::new();

    loop {
        if !visited.insert(current) {
            return Err(ZenError::Pipeline(at!(crate::PipeError::Op(format!(
                "cycle detected in graph at node {current}"
            )))));
        }
        let node = graph.nodes.get(&current.to_string()).ok_or_else(|| {
            ZenError::Pipeline(at!(crate::PipeError::Op(format!(
                "graph references missing node {current}"
            ))))
        })?;

        let node_preds = preds.get(&current).map(Vec::as_slice).unwrap_or(&[]);
        match node_preds {
            [] => {
                rev_path.push((node.clone(), None));
                break; // Source node (Decode / CreateCanvas).
            }
            [(pred, _kind)] => {
                rev_path.push((node.clone(), None));
                current = *pred;
            }
            [a, b] => {
                // Two-input compositing node: exactly one canvas + one input.
                let (canvas_pred, input_pred) = match (a.1, b.1) {
                    (s::EdgeKind::Canvas, s::EdgeKind::Input) => (a.0, b.0),
                    (s::EdgeKind::Input, s::EdgeKind::Canvas) => (b.0, a.0),
                    _ => {
                        return Err(ZenError::Pipeline(at!(crate::PipeError::Op(format!(
                            "node {current} has two edges of the same kind; expected \
                             one canvas + one input"
                        )))));
                    }
                };
                let overlay = resolve_input_overlay(
                    graph, preds, node, input_pred, io_buffers, security, depth,
                )?;
                rev_path.push((node.clone(), Some(overlay)));
                current = canvas_pred;
            }
            more => {
                return Err(ZenError::Pipeline(at!(crate::PipeError::Op(format!(
                    "node {current} has {} input edges; at most 2 (canvas + input) \
                     are supported",
                    more.len()
                )))));
            }
        }
    }

    // Reverse to source-first order; map override positions to final indices.
    let len = rev_path.len();
    let mut path = Vec::with_capacity(len);
    let mut overrides = HashMap::new();
    for (rev_idx, (node, overlay)) in rev_path.into_iter().enumerate() {
        let final_idx = len - 1 - rev_idx;
        if let Some(ov) = overlay {
            overrides.insert(final_idx, ov);
        }
        path.push(node);
    }
    path.reverse();

    Ok(GraphBranch { path, overrides })
}

/// Execute the subtree feeding a compositing node's INPUT edge and wrap the
/// resulting bitmap as an `imageflow.exact_overlay` instance carrying the
/// node's placement semantics.
fn resolve_input_overlay(
    graph: &s::Graph,
    preds: &HashMap<i32, Vec<(i32, s::EdgeKind)>>,
    composite_node: &s::Node,
    input_pred: i32,
    io_buffers: &HashMap<i32, Vec<u8>>,
    security: &imageflow_types::ExecutionSecurity,
    depth: u32,
) -> Result<Box<dyn zennode::NodeInstance>, ZenError> {
    let branch = resolve_graph_branch(graph, preds, input_pred, io_buffers, security, depth + 1)?;
    let (mut pixels, mut width, mut height) =
        execute_branch_to_rgba8(&branch, io_buffers, security)?;

    let overlay = match composite_node {
        s::Node::DrawImageExact {
            x,
            y,
            w,
            h,
            blend,
            hints: _,
        } => super::watermark::ExactOverlayNode {
            pixels,
            width,
            height,
            x: *x,
            y: *y,
            target_w: Some(*w),
            target_h: Some(*h),
            overwrite: matches!(blend, Some(s::CompositingMode::Overwrite)),
        },
        s::Node::CopyRectToCanvas {
            from_x,
            from_y,
            w,
            h,
            x,
            y,
        } => {
            // Crop the source window first (clipped to the bitmap), then
            // overwrite at (x, y) — imageflow copies pixels, no blending.
            (pixels, width, height) = crop_rgba8(&pixels, width, height, *from_x, *from_y, *w, *h);
            super::watermark::ExactOverlayNode {
                pixels,
                width,
                height,
                x: *x,
                y: *y,
                target_w: None,
                target_h: None,
                overwrite: true,
            }
        }
        other => {
            return Err(ZenError::Pipeline(at!(crate::PipeError::Op(format!(
                "graph node {other:?} has canvas+input edges but is not a \
                 compositing node (DrawImageExact / CopyRectToCanvas)"
            )))));
        }
    };
    Ok(Box::new(overlay))
}

/// Execute a resolved branch (no encode required) to tightly-packed RGBA8.
fn execute_branch_to_rgba8(
    branch: &GraphBranch,
    io_buffers: &HashMap<i32, Vec<u8>>,
    security: &imageflow_types::ExecutionSecurity,
) -> Result<(Vec<u8>, u32, u32), ZenError> {
    let pipeline = translate::translate_nodes_with_overrides(
        &branch.path,
        io_buffers,
        branch
            .overrides
            .iter()
            .map(|(k, v)| (*k, v.clone_boxed()))
            .collect(),
    )?;

    // Build the source: solid canvas or decode.
    let mut nodes = pipeline.nodes;
    let source: Box<dyn crate::Source> = if let Some(ref canvas) = pipeline.create_canvas {
        check_security_limit(
            canvas.w,
            canvas.h,
            &security.max_frame_size,
            "max_frame_size",
        )?;
        ensure_srgb_rgba8(create_canvas_source(canvas)?)?
    } else if let Some(decode_io) = pipeline.decode_io_id {
        let input_data = io_buffers
            .get(&decode_io)
            .ok_or_else(|| ZenError::Io(format!("no input buffer for io_id {decode_io}")))?;
        if let Some(max_bytes) = security.max_input_file_bytes
            && input_data.len() > max_bytes
        {
            return Err(ZenError::SizeLimit(format!(
                "input is {} bytes; security.max_input_file_bytes is {max_bytes}",
                input_data.len()
            )));
        }
        // Preset is irrelevant for a subtree (never encoded) — format
        // selection inside probe_resolve_decode falls back to defaults.
        let translated_ref = TranslatedPipeline {
            nodes: Vec::new(),
            preset: None,
            decode_io_id: Some(decode_io),
            encode_io_id: None,
            decoder_commands: pipeline.decoder_commands.clone(),
            create_canvas: None,
        };
        let codec_limits = codec_limits_from_security(security);
        let (_decision, source, exif_flag) = probe_resolve_decode(
            input_data,
            &translated_ref,
            &pipeline.decoder_commands,
            super::CompatCmsMode::default(),
            &codec_limits,
        )?;
        // Auto-orient like the steps path.
        let has_explicit_orient = nodes.iter().any(|n| n.schema().id == "zenlayout.orient");
        if exif_flag > 1 && !has_explicit_orient {
            let registry = super::translate::zen_registry();
            if let Some(def) = registry.get("zenlayout.orient")
                && let Ok(mut node) = def.create_default()
            {
                node.set_param("orientation", zennode::ParamValue::I32(exif_flag as i32));
                nodes.insert(0, node);
            }
        }
        source
    } else {
        return Err(ZenError::Pipeline(at!(crate::PipeError::Op(
            "graph input subtree has neither a decode nor a create_canvas source".into()
        ))));
    };

    let converters = super::converter::imageflow_converters();
    let converters: &[&dyn crate::bridge::NodeConverter] = &converters;
    let pipe_result = build_pipeline_maybe_traced(source, &nodes, converters)?;

    // Materialize as tightly-packed RGBA8.
    let rgba_source = ensure_srgb_rgba8(pipe_result.source)?;
    let mat =
        crate::sources::MaterializedSource::from_source(rgba_source).map_err(ZenError::Pipeline)?;
    let (w, h, stride) = (mat.width(), mat.height(), mat.stride());
    let data = mat.data();
    let tight_stride = w as usize * 4;
    let mut pixels = Vec::with_capacity(tight_stride * h as usize);
    for y in 0..h as usize {
        let row = &data[y * stride..y * stride + tight_stride];
        pixels.extend_from_slice(row);
    }
    Ok((pixels, w, h))
}

/// Crop tightly-packed RGBA8 to a window, clipped to the image bounds.
/// Empty windows collapse to a 1×1 transparent pixel.
fn crop_rgba8(
    pixels: &[u8],
    width: u32,
    height: u32,
    from_x: u32,
    from_y: u32,
    w: u32,
    h: u32,
) -> (Vec<u8>, u32, u32) {
    let x0 = from_x.min(width);
    let y0 = from_y.min(height);
    let cw = w.min(width.saturating_sub(x0));
    let ch = h.min(height.saturating_sub(y0));
    if cw == 0 || ch == 0 {
        return (vec![0, 0, 0, 0], 1, 1);
    }
    let src_stride = width as usize * 4;
    let dst_stride = cw as usize * 4;
    let mut out = Vec::with_capacity(dst_stride * ch as usize);
    for y in 0..ch as usize {
        let src_off = (y0 as usize + y) * src_stride + x0 as usize * 4;
        out.extend_from_slice(&pixels[src_off..src_off + dst_stride]);
    }
    (out, cw, ch)
}

// ─── Decode ───

/// Translate `imageflow_types::ExecutionSecurity` into codec-level [`zencodecs::Limits`].
fn codec_limits_from_security(security: &imageflow_types::ExecutionSecurity) -> zencodecs::Limits {
    let mut limits = zencodecs::Limits::none();
    if let Some(ref lim) = security.max_decode_size {
        limits.max_width = Some(lim.w);
        limits.max_height = Some(lim.h);
        if lim.megapixels.is_finite() && lim.megapixels > 0.0 {
            let px = (f64::from(lim.megapixels) * 1_000_000.0).ceil();
            limits.max_pixels = Some(px.min(u64::MAX as f64) as u64);
        }
    }
    if let Some(max_bytes) = security.max_input_file_bytes {
        limits.max_input_bytes = Some(max_bytes as u64);
    }
    if let Some(max_total) = security.max_total_file_pixels {
        limits.max_total_pixels = Some(max_total);
    }
    limits
}

fn map_codec_decode_err(label: &str, err: whereat::At<zencodecs::CodecError>) -> ZenError {
    if matches!(err.error(), zencodecs::CodecError::LimitExceeded(_)) {
        ZenError::SizeLimit(format!("{label}: {err}"))
    } else {
        ZenError::Codec(format!("{label}: {err}"))
    }
}

/// Probe, resolve format/quality, and build a streaming decode source.
/// Return type includes EXIF orientation flag (1-8, 1=identity) for auto-orient.
fn probe_resolve_decode(
    input_data: &[u8],
    pipeline: &TranslatedPipeline,
    decoder_commands: &Option<Vec<imageflow_types::DecoderCommand>>,
    cms_mode: super::CompatCmsMode,
    codec_limits: &zencodecs::Limits,
) -> Result<(zencodecs::FormatDecision, Box<dyn crate::Source>, u8), ZenError> {
    let registry = AllowedFormats::all();
    let info =
        zencodecs::from_bytes(input_data).map_err(|e| ZenError::Codec(format!("probe: {e}")))?;

    let codec_intent = pipeline
        .preset
        .as_ref()
        .map(|p| &p.intent)
        .cloned()
        .unwrap_or_default();

    let decision = select_format_from_intent(
        &codec_intent,
        &ImageFacts::from_image_info(&info),
        &registry,
        &CodecPolicy::default(),
    )
    .map_err(|e| ZenError::Codec(format!("format selection: {e}")))?;

    // Check for frame selection command.
    let frame_index = decoder_commands.as_ref().and_then(|cmds| {
        cmds.iter().find_map(|c| match c {
            imageflow_types::DecoderCommand::SelectFrame(i) => Some(*i as usize),
            _ => None,
        })
    });

    let mut source = if let Some(frame_idx) = frame_index {
        // Frame selection: use full-frame decode and select the requested frame.
        decode_to_source_frame(input_data, &registry, frame_idx, codec_limits)?
    } else {
        decode_to_source(input_data, &registry, codec_limits)?
    };

    // ICC color management: if the source has an embedded ICC profile that
    // isn't sRGB, transform to sRGB using the CMS. This matches v2 behavior.
    // NOTE: zenjpeg has correct_color(Srgb) support via its own moxcms, but it
    // doesn't pass allow_use_cicp_transfer:false, causing CICP-override mismatches
    // for some ICC profiles. Keep imageflow's CMS until zenjpeg's moxcms settings
    // are aligned.
    source = apply_icc_transform(source, &info, cms_mode)?;

    // PNG gAMA/cHRM: if no ICC profile, try to synthesize from PNG metadata.
    if info.source_color.icc_profile.is_none() && info.format == zencodecs::ImageFormat::Png {
        let honor_gama_only = decoder_commands
            .as_ref()
            .and_then(|cmds| {
                cmds.iter().find_map(|c| match c {
                    imageflow_types::DecoderCommand::HonorGamaOnly(v) => Some(*v),
                    _ => None,
                })
            })
            .unwrap_or(false);
        // HonorGamaChrm(false) disables gAMA+cHRM transforms entirely.
        let honor_gama_chrm = decoder_commands
            .as_ref()
            .and_then(|cmds| {
                cmds.iter().find_map(|c| match c {
                    imageflow_types::DecoderCommand::HonorGamaChrm(v) => Some(*v),
                    _ => None,
                })
            })
            .unwrap_or(true); // default: honor gAMA+cHRM
        if honor_gama_chrm {
            source = apply_png_gamma_transform(source, input_data, honor_gama_only)?;
        }
    }

    // Format conversion: ensure RGBA8 sRGB pixel format for downstream.
    source = ensure_srgb_rgba8(source)?;

    let exif_flag = info.orientation.to_exif();
    Ok((decision, source, exif_flag))
}

/// Decode a specific frame from an animated/multi-frame image.
fn decode_to_source_frame(
    data: &[u8],
    registry: &AllowedFormats,
    frame_index: usize,
    codec_limits: &zencodecs::Limits,
) -> Result<Box<dyn crate::Source>, ZenError> {
    let codec_config = jpeg_decode_codec_config();
    let mut decoder = zencodecs::DecodeRequest::new(data)
        .with_registry(*registry)
        .with_limits(*codec_limits)
        .with_codec_config(&codec_config)
        .animation_frame_decoder()
        .map_err(|e| map_codec_decode_err("frame decoder", e))?;

    // Iterate to the requested frame.
    for i in 0..=frame_index {
        let frame = decoder
            .render_next_frame_owned(None)
            .map_err(|e| ZenError::Codec(format!("decode frame {i}: {e}")))?
            .ok_or_else(|| {
                ZenError::Codec(format!(
                    "frame index {frame_index} out of range (only {i} frames)"
                ))
            })?;

        if i == frame_index {
            let buf = frame.into_buffer();
            let w = buf.width();
            let h = buf.height();
            let format = buf.format().clone();
            let bytes = buf
                .into_vec::<u8>()
                .map_err(|e| ZenError::Codec(format!("frame buffer: {e}")))?;
            return Ok(Box::new(crate::sources::MaterializedSource::from_data(
                bytes, w, h, format,
            )));
        }
    }
    unreachable!()
}

/// Build a streaming decode source. Tries row-level streaming first
/// (JPEG, PNG, GIF, AVIF), falls back to full-frame + MaterializedSource.
/// JPEG decode config: use libjpeg-compatible chroma upsampling for v2 parity.
///
/// zenjpeg defaults to Triangle (jpegli-style) upsampling which produces
/// different pixel values from mozjpeg/libjpeg-turbo. LibjpegCompat mode
/// matches the v2 pipeline's mozjpeg decoder output.
fn jpeg_decode_codec_config() -> zencodecs::config::CodecConfig {
    #[cfg(feature = "nodes-jpeg")]
    {
        use zencodecs::config::jpeg::{ChromaUpsampling, DecodeConfig};
        let cfg = DecodeConfig::default().chroma_upsampling(ChromaUpsampling::Triangle);
        zencodecs::config::CodecConfig::default().with_jpeg_decoder(cfg)
    }
    #[cfg(not(feature = "nodes-jpeg"))]
    {
        zencodecs::config::CodecConfig::default()
    }
}

fn decode_to_source(
    data: &[u8],
    registry: &AllowedFormats,
    codec_limits: &zencodecs::Limits,
) -> Result<Box<dyn crate::Source>, ZenError> {
    // Reject truncated/corrupt files (v2 compat) but allow everything else.
    let mut policy = zencodecs::DecodePolicy::none();
    policy.allow_truncated = Some(false);
    let codec_config = jpeg_decode_codec_config();
    match zencodecs::DecodeRequest::new(data)
        .with_registry(*registry)
        .with_limits(*codec_limits)
        .with_decode_policy(policy)
        .with_codec_config(&codec_config)
        .build_streaming_decoder()
    {
        Ok(streaming) => {
            let source = crate::codec::DecoderSource::new(streaming)?;
            Ok(Box::new(source))
        }
        Err(e) if matches!(e.error(), zencodecs::CodecError::LimitExceeded(_)) => {
            Err(ZenError::SizeLimit(format!("decode: {e}")))
        }
        Err(_) => {
            let decoded = zencodecs::DecodeRequest::new(data)
                .with_registry(*registry)
                .with_limits(*codec_limits)
                .with_decode_policy(policy)
                .with_codec_config(&codec_config)
                .decode_full_frame()
                .map_err(|e| map_codec_decode_err("decode", e))?;

            let w = decoded.width();
            let h = decoded.height();
            let format = decoded.pixel_format().clone();
            let bytes = decoded
                .into_buffer()
                .into_vec::<u8>()
                .map_err(|e| ZenError::Codec(format!("decode buffer: {e}")))?;
            Ok(Box::new(crate::sources::MaterializedSource::from_data(
                bytes, w, h, format,
            )))
        }
    }
}

// ─── Encode ───

/// Stream pipeline output into an encoder via EncoderSink.
/// Falls back to one-shot materialized encode if streaming isn't supported (e.g., GIF).
/// Build a `CodecConfig` from `FormatDecision.hints` when format-specific
/// encoder configuration is needed (e.g., mozjpeg preset for JPEG).
fn build_codec_config_from_hints(
    decision: &zencodecs::FormatDecision,
) -> Option<zencodecs::config::CodecConfig> {
    let preset_hint = decision.hints.get("preset")?;
    let quality = decision.quality.quality;
    #[cfg(feature = "nodes-jpeg")]
    {
        zencodecs::jpeg_codec_config_for_preset(preset_hint, quality)
    }
    #[cfg(not(feature = "nodes-jpeg"))]
    {
        let _ = (preset_hint, quality);
        None
    }
}

/// Derive the effective quality and lossless flag for PNG encoding,
/// handling pngquant-style quantization hints.
///
/// When PNG hints contain `quality` and/or `min_quality`, this indicates
/// the user wants palette quantization (lossy PNG), mirroring v2's pngquant
/// behavior.
///
/// V2 pngquant semantics:
///   - `quality` = max quality target for the quantizer (0-100)
///   - `min_quality` = minimum acceptable quality; if quantization can't meet
///     this threshold, fall back to lossless PNG
///
/// Zenpng semantics:
///   - quality < 100 + lossless=false → triggers quantization
///   - quality maps to an MPE threshold: lower quality = more permissive gate
///   - If MPE exceeds the threshold, falls back to lossless
///
/// Mapping:
///   - When `min_quality` is set, use it as zenpng quality (controls the gate)
///   - When only `quality` is set, use it directly as zenpng quality
///   - Ensure quality < 100 so zenpng enters the quantization path
///
/// For non-PNG formats or PNG without quantization hints, returns the
/// decision's original quality and lossless values unchanged.
fn resolve_png_quantization(decision: &zencodecs::FormatDecision) -> (f32, bool) {
    if decision.format != zencodecs::ImageFormat::Png {
        return (decision.quality.quality, decision.lossless);
    }

    let has_quality_hint = decision.hints.contains_key("quality");
    let has_min_quality_hint = decision.hints.contains_key("min_quality");

    if !has_quality_hint && !has_min_quality_hint {
        // No pngquant hints — use the decision as-is.
        return (decision.quality.quality, decision.lossless);
    }

    // PNG with quantization hints: force lossy mode.
    let lossless = false;

    // Derive the effective quality for zenpng's MPE gate.
    let quality = if has_min_quality_hint {
        // min_quality explicitly sets the gate threshold. Lower min_quality =
        // more permissive (always quantizes). Higher = stricter (may fall back).
        let mq = decision
            .hints
            .get("min_quality")
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(0.0);
        // Ensure < 100 so zenpng enters the quantization path.
        mq.clamp(0.0, 99.99)
    } else {
        // Only quality hint, no min_quality → use quality as the gate.
        // This means quality=75 → MPE gate at 0.026 (moderate).
        let q = decision
            .hints
            .get("quality")
            .and_then(|v| v.parse::<f32>().ok())
            .unwrap_or(decision.quality.quality);
        // Ensure < 100 so zenpng enters the quantization path.
        q.min(99.99)
    };

    (quality, lossless)
}

fn stream_encode(
    mut source: Box<dyn crate::Source>,
    decision: &zencodecs::FormatDecision,
    encode_io_id: i32,
) -> Result<Vec<ZenEncodeResult>, ZenError> {
    // If encoding to a format that doesn't support alpha (JPEG) and the
    // source has alpha, apply matte compositing first. V2's mozjpeg encoder
    // does this internally; zen needs it explicitly.
    if !decision.format.supports_alpha() && crate::format::format_has_alpha(&source.format()) {
        let matte = decision.matte.unwrap_or([255, 255, 255]);
        let policy = zenpixels_convert::ConvertPolicy::permissive()
            .with_accelerators(crate::format::DEFAULT_ACCELERATORS)
            .with_alpha(zenpixels_convert::AlphaPolicy::CompositeOnto(
                zenpixels::Color::linear(
                    [
                        linear_srgb::default::srgb_u8_to_linear(matte[0]),
                        linear_srgb::default::srgb_u8_to_linear(matte[1]),
                        linear_srgb::default::srgb_u8_to_linear(matte[2]),
                    ],
                    zenpixels::Primaries::Bt709,
                ),
            ));
        let from = source.format();
        let to = crate::format::RGB8_SRGB;
        if let Some(op) = crate::ops::RowConverterOp::new_explicit(from, to, &policy) {
            source = Box::new(crate::sources::TransformSource::new(source).push(op));
        }
    }

    let out_w = source.width();
    let out_h = source.height();
    let out_format = source.format();
    let registry = AllowedFormats::all();

    // GIF doesn't support streaming row-level encode — always use one-shot.
    let use_oneshot = matches!(decision.format, zencodecs::ImageFormat::Gif);

    // Build codec config from hints (e.g., mozjpeg preset for JPEG).
    let codec_config = build_codec_config_from_hints(decision);

    // Derive effective quality and lossless for the encoder.
    // For PNG with quantization hints (quality/min_quality from pngquant-style
    // commands), we need to translate to zenpng semantics:
    //  - zenpng requires quality < 100 AND lossless=false to enter quantization
    //  - The quality value maps to an MPE threshold: lower quality = more permissive
    //  - v2's min_quality maps to zenpng's quality (it controls the quality gate)
    //  - v2's quality is the quantizer's target max; zenpng doesn't have a separate setting
    let (effective_quality, effective_lossless) = resolve_png_quantization(decision);

    let output = if !use_oneshot {
        // Try streaming encode first.
        let mut req = zencodecs::EncodeRequest::new(decision.format)
            .with_quality(effective_quality)
            .with_lossless(effective_lossless)
            .with_registry(registry);
        if let Some(ref cfg) = codec_config {
            req = req.with_codec_config(cfg);
        }
        let streaming_enc = req
            .build_streaming_encoder(out_w, out_h)
            .map_err(|e| ZenError::Codec(format!("encoder: {e}")))?;

        let mut sink = crate::codec::EncoderSink::from_streaming(streaming_enc.encoder, out_format);
        crate::execute(source.as_mut(), &mut sink)?;
        sink.take_output()
            .ok_or_else(|| ZenError::Codec("encoder produced no output".into()))?
    } else {
        // One-shot encode: materialize and encode in one pass.
        let mat = crate::sources::MaterializedSource::from_source(source)?;
        let w = mat.width();
        let h = mat.height();
        let fmt = mat.format();
        let data = mat.data();
        let stride = w as usize * fmt.layout().bytes_per_pixel();
        let pixel_slice = zenpixels::PixelView::new(data, w, h, stride, &fmt)
            .map_err(|e| ZenError::Codec(format!("pixel slice: {e}")))?;

        let mut req = zencodecs::EncodeRequest::new(decision.format)
            .with_quality(effective_quality)
            .with_lossless(effective_lossless)
            .with_registry(registry);
        if let Some(ref cfg) = codec_config {
            req = req.with_codec_config(cfg);
        }
        req.encode(pixel_slice)
            .map_err(|e| ZenError::Codec(format!("one-shot encode: {e}")))?
    };

    // Ensure GIF trailer byte is present (workaround for gif crate not writing it).
    let mut output_bytes = output.into_vec();
    if matches!(decision.format, zencodecs::ImageFormat::Gif) && output_bytes.last() != Some(&0x3B)
    {
        output_bytes.push(0x3B);
    }

    Ok(vec![ZenEncodeResult {
        io_id: encode_io_id,
        bytes: output_bytes,
        width: out_w,
        height: out_h,
        mime_type: decision.format.mime_type(),
        extension: decision.format.extension(),
    }])
}

// ─── Helpers ───

/// Collect decode info by probing input buffers for each Decode node.
fn collect_decode_infos(
    framewise: &Framewise,
    io_buffers: &HashMap<i32, Vec<u8>>,
) -> Vec<(i32, zencodecs::ImageInfo)> {
    let nodes: Vec<&Node> = match framewise {
        Framewise::Steps(steps) => steps.iter().collect(),
        Framewise::Graph(g) => g.nodes.values().collect(),
    };

    let mut infos = Vec::new();
    for node in nodes {
        let io_id = match node {
            Node::Decode { io_id, .. } => Some(*io_id),
            Node::CommandString {
                decode: Some(io_id),
                ..
            } => Some(*io_id),
            _ => None,
        };
        if let Some(io_id) = io_id
            && let Some(data) = io_buffers.get(&io_id)
            && let Ok(info) = zencodecs::from_bytes(data)
        {
            infos.push((io_id, info));
        }
    }
    infos
}

/// Maximum pixel count for a canvas (120 megapixels — admits 108 MP phone photos).
const MAX_CANVAS_PIXELS: u64 = 120_000_000;

/// Check dimensions against a security FrameSizeLimit.
fn check_security_limit(
    w: u32,
    h: u32,
    limit: &Option<imageflow_types::FrameSizeLimit>,
    label: &str,
) -> Result<(), ZenError> {
    if let Some(lim) = limit {
        if w > lim.w {
            return Err(ZenError::SizeLimit(format!(
                "Frame width {w} exceeds {label}.w {}",
                lim.w
            )));
        }
        if h > lim.h {
            return Err(ZenError::SizeLimit(format!(
                "Frame height {h} exceeds {label}.h {}",
                lim.h
            )));
        }
        let mp = w as f32 * h as f32 / 1_000_000.0;
        if mp > lim.megapixels {
            return Err(ZenError::SizeLimit(format!(
                "Frame dimensions {w}x{h} ({mp:.1}MP) exceed {label}.megapixels {:.1}MP",
                lim.megapixels
            )));
        }
    }
    Ok(())
}

/// Check that image dimensions are within safe limits.
fn check_dimensions(w: u32, h: u32) -> Result<(), ZenError> {
    let pixels = w as u64 * h as u64;
    if pixels > MAX_CANVAS_PIXELS {
        return Err(ZenError::SizeLimit(format!(
            "canvas dimensions {w}x{h} ({pixels} pixels) exceed limit ({MAX_CANVAS_PIXELS} pixels)"
        )));
    }
    // Check for i32 overflow in pixel product (v2 compat)
    if w as i64 * h as i64 > i32::MAX as i64 {
        return Err(ZenError::SizeLimit(format!(
            "canvas dimensions {w}x{h} would overflow i32 in pixel product"
        )));
    }
    Ok(())
}

/// Create a solid-color image source from CreateCanvas parameters.
fn create_canvas_source(
    canvas: &translate::CreateCanvasParams,
) -> Result<Box<dyn crate::Source>, ZenError> {
    let w = canvas.w;
    let h = canvas.h;
    check_dimensions(w, h)?;
    let bpp = 4usize; // RGBA8
    let format = crate::format::RGBA8_SRGB;

    // Parse color to RGBA bytes.
    let [r, g, b, a] = super::color::color_to_rgba(&canvas.color);

    // Create pixel buffer filled with the color.
    let row_bytes = w as usize * bpp;
    let mut pixels = vec![0u8; h as usize * row_bytes];
    for y in 0..h as usize {
        for x in 0..w as usize {
            let offset = y * row_bytes + x * bpp;
            pixels[offset] = r;
            pixels[offset + 1] = g;
            pixels[offset + 2] = b;
            pixels[offset + 3] = a;
        }
    }

    Ok(Box::new(crate::sources::MaterializedSource::from_data(
        pixels, w, h, format,
    )))
}

/// Remove Resample2D nodes that match the source dimensions (no-op resamples).
///
/// RIAPI expansion produces Resample2D even when no resize is requested (e.g.,
/// `format=png`). At 1:1 scale, the resampling filter introduces rounding errors
/// (delta ~49 for Robidoux). V2's graph engine optimizes these away during node
/// expansion; the zen pipeline must strip them explicitly.
fn remove_noop_resample(steps: &mut Vec<Node>, io_buffers: &HashMap<i32, Vec<u8>>) {
    let decode_io_id = steps.iter().find_map(|n| match n {
        Node::Decode { io_id, .. } => Some(*io_id),
        _ => None,
    });
    let (src_w, src_h) = decode_io_id
        .and_then(|id| io_buffers.get(&id))
        .and_then(|data| zencodecs::from_bytes(data).ok())
        .map(|info| (info.width, info.height))
        .unwrap_or((0, 0));

    if src_w == 0 || src_h == 0 {
        return;
    }

    steps.retain(|n| {
        if let Node::Resample2D { w, h, .. } = n {
            // Keep only if dimensions actually change.
            *w != src_w || *h != src_h
        } else {
            true
        }
    });
}

/// Probe whether the source image has an alpha channel.
fn source_has_alpha(steps: &[Node], io_buffers: &HashMap<i32, Vec<u8>>) -> bool {
    let decode_io_id = steps.iter().find_map(|n| match n {
        Node::Decode { io_id, .. } => Some(*io_id),
        _ => None,
    });
    decode_io_id
        .and_then(|id| io_buffers.get(&id))
        .and_then(|data| zencodecs::from_bytes(data).ok())
        .map(|info| info.has_alpha)
        .unwrap_or(true) // default: assume alpha present (don't modify)
}

/// Check whether the pipeline contains nodes that create alpha channel content
/// from an opaque source (e.g., RoundImageCorners adds transparent corners).
///
/// When such nodes are present, transparent ExpandCanvas fill is intentional
/// and should NOT be replaced with white.
fn pipeline_creates_alpha(steps: &[Node]) -> bool {
    steps.iter().any(|n| match n {
        Node::RoundImageCorners { .. } => true,
        Node::ExpandCanvas { color, .. } => matches!(color, imageflow_types::Color::Transparent),
        Node::Constrain(c) => {
            matches!(
                c.mode,
                imageflow_types::ConstraintMode::FitPad
                    | imageflow_types::ConstraintMode::WithinPad
            ) && c
                .canvas_color
                .as_ref()
                .is_none_or(|c| matches!(c, imageflow_types::Color::Transparent))
        }
        _ => false,
    })
}

/// Expand CommandString nodes into concrete steps using RIAPI parsing.
///
/// CommandString needs source dimensions for layout computation. We probe
/// the decode source to get dimensions, then use `Ir4Expand::expand_steps()`
/// to produce concrete v2 Node steps.
/// Result of command string expansion: expanded Node steps + raw querystring (if any).
struct ExpandedSteps {
    steps: Vec<Node>,
    /// Raw RIAPI querystring from the CommandString node, if present.
    /// Used for c.focus/c.zoom/c.finalmode post-processing after translate_nodes.
    raw_querystring: Option<String>,
}

fn expand_command_strings(
    steps: &[Node],
    io_buffers: &HashMap<i32, Vec<u8>>,
) -> Result<ExpandedSteps, ZenError> {
    // Check if any CommandString nodes exist.
    let has_command_string = steps
        .iter()
        .any(|n| matches!(n, Node::CommandString { .. }));
    if !has_command_string {
        return Ok(ExpandedSteps {
            steps: steps.to_vec(),
            raw_querystring: None,
        });
    }

    // Find decode io_id to probe source dimensions.
    // Check both explicit Decode nodes and CommandString's decode field.
    let decode_io_id = steps.iter().find_map(|n| match n {
        Node::Decode { io_id, .. } => Some(*io_id),
        Node::CommandString {
            decode: Some(io_id),
            ..
        } => Some(*io_id),
        _ => None,
    });

    let (source_w, source_h, source_mime, source_lossless) = if let Some(io_id) = decode_io_id {
        if let Some(data) = io_buffers.get(&io_id) {
            let info = zencodecs::from_bytes(data)
                .map_err(|e| ZenError::Codec(format!("probe for CommandString: {e}")))?;
            (
                info.width as i32,
                info.height as i32,
                Some(info.format.mime_type().to_string()),
                info.source_encoding
                    .as_ref()
                    .is_some_and(|se| se.is_lossless()),
            )
        } else {
            (0, 0, None, false)
        }
    } else {
        (0, 0, None, false)
    };

    // Expand each CommandString into concrete steps.
    let mut result = Vec::new();
    let mut raw_querystring: Option<String> = None;
    for node in steps {
        match node {
            Node::CommandString {
                kind: _,
                value,
                decode,
                encode,
                watermarks,
            } => {
                // Capture raw querystring for c.focus/c.zoom/c.finalmode post-processing.
                raw_querystring = Some(value.clone());
                use imageflow_riapi::ir4::*;

                // Inject Decode node if CommandString specifies a decode io_id.
                // Parse `frame=N` from querystring for frame selection.
                if let Some(dec_id) = decode {
                    let mut commands: Option<Vec<imageflow_types::DecoderCommand>> = None;
                    if let Ok(parsed) = Ir4Command::QueryString(value.clone()).parse()
                        && let Some(frame) = parsed.parsed.frame
                    {
                        commands = Some(vec![imageflow_types::DecoderCommand::SelectFrame(frame)]);
                    }
                    result.push(Node::Decode {
                        io_id: *dec_id,
                        commands,
                    });
                }

                let expand = Ir4Expand {
                    i: Ir4Command::QueryString(value.clone()),
                    source: Ir4SourceFrameInfo {
                        w: source_w,
                        h: source_h,
                        fmt: imageflow_types::PixelFormat::Bgra32,
                        original_mime: source_mime.clone(),
                        lossless: source_lossless,
                    },
                    reference_width: source_w,
                    reference_height: source_h,
                    encode_id: *encode,
                    watermarks: watermarks.clone(),
                };

                match expand.expand_steps() {
                    Ok(ir4_result) => {
                        if let Some(expanded_steps) = ir4_result.steps {
                            result.extend(expanded_steps);
                        }
                    }
                    Err(e) => {
                        // ContentDependent means trim_whitespace is in the querystring.
                        // Strip trim keys and retry, adding CropWhitespace node before layout.
                        let parsed = Ir4Command::QueryString(value.clone()).parse();
                        if let Ok(ref ir4_result) = parsed
                            && ir4_result.parsed.trim_whitespace_threshold.is_some()
                        {
                            // Retry without trim by building a new querystring
                            let qs_without_trim = strip_trim_from_qs(value);
                            let expand2 = Ir4Expand {
                                i: Ir4Command::QueryString(qs_without_trim),
                                source: Ir4SourceFrameInfo {
                                    w: source_w,
                                    h: source_h,
                                    fmt: imageflow_types::PixelFormat::Bgra32,
                                    original_mime: source_mime.clone(),
                                    lossless: source_lossless,
                                },
                                reference_width: source_w,
                                reference_height: source_h,
                                encode_id: *encode,
                                watermarks: watermarks.clone(),
                            };
                            // Add CropWhitespace before any resize.
                            let threshold =
                                ir4_result.parsed.trim_whitespace_threshold.unwrap_or(80) as u32;
                            let padding = ir4_result
                                .parsed
                                .trim_whitespace_padding_percent
                                .unwrap_or(0.0);
                            result.push(Node::CropWhitespace {
                                threshold,
                                percent_padding: padding,
                            });
                            match expand2.expand_steps() {
                                Ok(ir4_result) => {
                                    if let Some(expanded_steps) = ir4_result.steps {
                                        result.extend(expanded_steps);
                                    }
                                }
                                Err(e2) => {
                                    return Err(ZenError::Translate(TranslateError::InvalidParam(
                                        format!("RIAPI expansion (post-trim strip): {e2:?}"),
                                    )));
                                }
                            }
                            continue;
                        }
                        return Err(ZenError::Translate(TranslateError::InvalidParam(format!(
                            "RIAPI expansion: {e:?}"
                        ))));
                    }
                }
            }
            other => result.push(other.clone()),
        }
    }

    Ok(ExpandedSteps {
        steps: result,
        raw_querystring,
    })
}

/// Strip trim-related keys from a RIAPI querystring so expansion can proceed.
///
/// The RIAPI parser returns `ContentDependent` when trim params are present
/// because v2 needs content-aware detection during expansion. The zen pipeline
/// handles trim via a dedicated `CropWhitespace` node instead, so we strip
/// the trim params and inject the node before the remaining layout steps.
fn strip_trim_from_qs(qs: &str) -> String {
    qs.split('&')
        .filter(|part| {
            let key = part.split('=').next().unwrap_or("");
            !key.eq_ignore_ascii_case("s.trimwhitespace")
                && !key.eq_ignore_ascii_case("s.trim.threshold")
                && !key.eq_ignore_ascii_case("s.trim.percentpadding")
                && !key.eq_ignore_ascii_case("trim.threshold")
                && !key.eq_ignore_ascii_case("trim.percentpadding")
        })
        .collect::<Vec<_>>()
        .join("&")
}

#[cfg(all(test, feature = "nodes-gif"))]
mod security_tests {
    use super::*;

    fn make_animated_gif(w: u32, h: u32, frames: u32) -> Vec<u8> {
        let mut enc = zencodecs::EncodeRequest::new(zencodecs::ImageFormat::Gif)
            .with_registry(zencodecs::AllowedFormats::all())
            .animation_frame_encoder(w, h)
            .expect("gif animation encoder");
        let fmt = crate::format::RGBA8_SRGB;
        let _ = enc.begin(w, h, fmt.clone(), Some(frames));
        let stride = w as usize * 4;
        for f in 0..frames {
            let mut px = vec![0u8; stride * h as usize];
            for chunk in px.as_chunks_mut::<4>().0 {
                chunk[0] = ((f * 25) & 0xff) as u8;
                chunk[1] = 100;
                chunk[2] = 200;
                chunk[3] = 255;
            }
            let view = zenpixels::PixelView::new(&px, w, h, stride, &fmt).unwrap();
            enc.push_frame(
                view,
                zencodec::animation::FrameDuration::from_millis(50),
                None,
            )
            .unwrap();
        }
        enc.finish(None).unwrap().into_vec()
    }

    #[test]
    fn animated_gif_exceeding_max_total_file_pixels_is_rejected_in_steps_and_graph() {
        // 8x8 x 10 frames = 640 total pixels.
        let gif = make_animated_gif(8, 8, 10);
        let info = zencodecs::from_bytes(&gif).unwrap();
        assert!(info.is_animation());

        let mut io = HashMap::new();
        io.insert(0, gif);

        let mut security = imageflow_types::ExecutionSecurity::sane_defaults();
        security.max_total_file_pixels = Some(300); // allows at most 4 frames of 8x8 (256 px)
        let opts = imageflow_types::JobOptions::default();

        // 1. Steps mode: animated transcode must reject with SizeLimit.
        let steps = s::Framewise::Steps(vec![
            s::Node::Decode {
                io_id: 0,
                commands: None,
            },
            s::Node::Encode {
                io_id: 1,
                preset: s::EncoderPreset::Gif,
            },
        ]);
        let err = execute_framewise(&steps, &io, &security, &opts)
            .err()
            .expect("steps mode must reject animated GIF over max_total_file_pixels");
        assert!(
            matches!(err, ZenError::SizeLimit(_)),
            "steps mode should reject animated GIF over max_total_file_pixels with SizeLimit, got {err:?}"
        );

        // 2. Graph mode: calling execute_graph directly proves caller ExecutionSecurity
        //    is threaded into graph branches & transcode_animated_nodes (not sane_defaults).
        let mut nodes = HashMap::new();
        nodes.insert(
            "0".to_string(),
            s::Node::Decode {
                io_id: 0,
                commands: None,
            },
        );
        nodes.insert(
            "1".to_string(),
            s::Node::Encode {
                io_id: 1,
                preset: s::EncoderPreset::Gif,
            },
        );
        let graph = s::Graph {
            nodes,
            edges: vec![s::Edge {
                from: 0,
                to: 1,
                kind: s::EdgeKind::Canvas,
            }],
        };
        let err = execute_graph(&graph, &io, &security, &opts)
            .err()
            .expect("execute_graph must reject animated GIF over max_total_file_pixels");
        assert!(
            matches!(err, ZenError::SizeLimit(_)),
            "execute_graph should reject animated GIF over max_total_file_pixels with SizeLimit, got {err:?}"
        );
        let fw_graph = s::Framewise::Graph(graph);
        let err = execute_framewise(&fw_graph, &io, &security, &opts)
            .err()
            .expect("framewise graph mode must reject animated GIF over max_total_file_pixels");
        assert!(
            matches!(err, ZenError::SizeLimit(_)),
            "framewise graph mode should reject animated GIF over max_total_file_pixels with SizeLimit, got {err:?}"
        );
    }
}
