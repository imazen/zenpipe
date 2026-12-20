//! Strict canonical JSON v1 wire contract (`P`, `PipelineEnvelopeV1`, `OutputV2`).
//!
//! Shared identically by:
//! - `zenpipe` JSON v1 (`{"zenpipe": 1, "inputs": {...}, "outputs": {...}, "pipeline": P}`),
//! - `imageflow` `v1/execute_zen` & `v2/execute` (`{"inputs": {"main": 0}, "outputs": {"web": 1}, "pipeline": P}`).
//!
//! Enforces strict key validation (unknown keys refused), bounded ingress bytes/nodes,
//! exact rational timestamps & durations, and zero backend crate types on the wire.

use alloc::boxed::Box;
use alloc::collections::BTreeMap;
use alloc::string::{String, ToString};
use alloc::vec::Vec;
use core::num::NonZeroU32;

use serde::{Deserialize, Serialize};
use serde_json::Value;
use whereat::at;
use zencodec::ImageFormat;
use zencodec::time::FrameDuration;
#[cfg(feature = "media")]
use zencodec::time::{TimeBase, Timestamp};
use zencodecs::engine::{
    AlphaPolicy, ChromaPolicy, ChromaSampling, CodecOptions, Coding, ColorTarget,
    DecodeOrientation, Effort, FormatPreferences, GainMapAction, GainMapEncodePolicy,
    GainMapFidelity, GainMapRendition, GamutMode, LoopCount, LoopPolicy, MetadataPolicy, Metric,
    MetricTarget, OptionMode, OptionValue, OrientationMode, OutputIntent, PublicationMode,
    QualityLevel, RouteReport, SequencePolicy, TargetFormat, TimingPolicy, ToneMap, ToneMapMethod,
    ToneMapPolicy, TrackPolicy,
};
use zenlayout::{Constraint, ConstraintMode, Orientation, Rect, Size};
use zenpixels::{ColorSpace, DiffuseWhite, Nits, PeakSource, PixelFormat, Primaries};

#[cfg(feature = "media")]
use zencodec_media::registry::ContainerId;
#[cfg(feature = "media")]
use zencodec_media::track::CodecId as MediaCodecId;
#[cfg(feature = "media")]
use zencodecs::media::select::{DecodeSelection, SeekMode};

use crate::canonical::graph::{
    BlendKind, CanonicalJob, ColorIngestMode, ColorIngestOp, ColorSpaceOp, CompositeOp,
    DecodeNodeOp, EncodeNodeOp, FilterNodeOp, GainMapNodeOp, GeometryOp, Graph, GraphBuilder,
    GraphError, ImageId, ImageOp, MakeGainMapOp, OutputOp, ResizeKernel, SlotName, ToneMapNodeOp,
};
use crate::error::{PipeError, PipeResult};

/// Ingress DoS ceilings enforced BEFORE parsing JSON structures or allocating buffers.
#[derive(Clone, Copy, Debug)]
pub struct WireLimitConfig {
    /// Maximum raw JSON byte length accepted (default 256 KiB).
    pub max_json_bytes: usize,
    /// Maximum steps/nodes accepted (default 256).
    pub max_nodes: usize,
}

impl Default for WireLimitConfig {
    fn default() -> Self {
        Self {
            max_json_bytes: 256 * 1024,
            max_nodes: 256,
        }
    }
}

/// Top-level `zenpipe` JSON v1 envelope (`{"zenpipe": 1, "inputs": ..., "outputs": ..., "pipeline": P}`).
#[derive(Clone, Debug)]
pub struct PipelineEnvelopeV1 {
    /// Declared input slots from the envelope.
    pub inputs: Vec<SlotName>,
    /// Declared output slots from the envelope.
    pub outputs: Vec<SlotName>,
    /// Lowered validated [`CanonicalJob`].
    pub job: CanonicalJob,
}

/// Single output artifact entry in the unified modern wire response [`OutputV2`].
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct OutputArtifactV2 {
    /// Output slot name.
    pub slot: String,
    /// Media kind (`"still"`, `"animation"`, `"video"`, `"pixels"`).
    pub kind: String,
    /// MIME type of encoded output (e.g. `"image/webp"`, `"video/mp4"`, `"video/webm"`).
    pub mime: String,
    /// Emitted byte length.
    pub bytes: u64,
    /// Output canvas width in pixels.
    pub width: u32,
    /// Output canvas height in pixels.
    pub height: u32,
    /// Frame count if established.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub frames: Option<u64>,
    /// Selected video codec token (`"av1"`, `"vp8"`, `"vp9"`) for video outputs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub video_codec: Option<String>,
    /// Requested metric token when `Coding::Verify` executed (e.g. `"zensim_a"`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_metric: Option<String>,
    /// Effective scorer revision when `Coding::Verify` executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_revision: Option<String>,
    /// Requested target threshold when `Coding::Verify` executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_target: Option<f32>,
    /// Measured scalar score when `Coding::Verify` executed (score-only, never diffmaps).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub verified_score: Option<f32>,
    /// Native `f64` measured scalar score when `Coding::Verify` executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_score_f64: Option<f64>,
    /// Selected calibrated quality parameter when `Coding::Verify` converged.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verified_quality: Option<f32>,
    /// Number of verification trials executed when `Coding::Verify` ran.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify_attempts: Option<u32>,
    /// Requested metric token when one-shot `Coding::AimFor` executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aim_metric: Option<String>,
    /// Requested target threshold when one-shot `Coding::AimFor` executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aim_target: Option<f32>,
    /// Calibration heuristic revision when `Coding::AimFor` executed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aim_revision: Option<String>,
    /// Heuristic estimated quality selected when `Coding::AimFor` executed (unverified).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aim_estimated_quality: Option<f32>,
    /// Components admitted with unknown native workspace bounds (empty under Strict policy).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unknown_workspace_components: Vec<String>,
}

/// Shared modern wire response returned by `zenpipe` JSON v1 and `imageflow` `v1/execute_zen` & `v2/execute`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct OutputV2 {
    /// Wire contract version (`2`).
    pub version: u32,
    /// Completed output artifacts keyed in declaration order.
    pub outputs: Vec<OutputArtifactV2>,
    /// Non-fatal diagnostics/advisory warnings.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

impl OutputV2 {
    /// Construct a version-2 response.
    #[must_use]
    pub fn new(outputs: Vec<OutputArtifactV2>, warnings: Vec<String>) -> Self {
        Self {
            version: 2,
            outputs,
            warnings,
        }
    }

    /// Build an [`OutputArtifactV2`] summary from a [`RouteReport`].
    #[must_use]
    #[allow(clippy::too_many_arguments)]
    pub fn artifact_from_report(
        slot: String,
        kind: &str,
        mime: String,
        bytes: u64,
        width: u32,
        height: u32,
        frames: Option<u64>,
        video_codec: Option<String>,
        report: &RouteReport,
    ) -> OutputArtifactV2 {
        OutputArtifactV2 {
            slot,
            kind: kind.to_string(),
            mime,
            bytes,
            width,
            height,
            frames,
            video_codec,
            verified_metric: report.verified_metric.map(|m| m.as_token().to_string()),
            verified_revision: report.verified_revision.clone(),
            verified_target: report.verified_target,
            verified_score: report.verified_score,
            verified_score_f64: report.verified_score_f64,
            verified_quality: report.verified_quality,
            verify_attempts: (report.verify_attempts > 0).then_some(report.verify_attempts),
            aim_metric: report.aim_metric.map(|m| m.as_token().to_string()),
            aim_target: report.aim_target,
            aim_revision: report.aim_revision.clone(),
            aim_estimated_quality: report.aim_estimated_quality,
            unknown_workspace_components: report.unknown_workspace_components.clone(),
        }
    }
}

fn bad_json(msg: impl Into<String>) -> whereat::At<PipeError> {
    at!(PipeError::Op(msg.into()))
}

/// Deserialize JSON bytes into `serde_json::Value` while strictly rejecting duplicate
/// object member keys at every nesting depth (preventing silent overwrite of duplicate
/// output slots, duplicate graph node IDs, or duplicate policy keys).
fn strict_json_from_slice(bytes: &[u8]) -> PipeResult<Value> {
    use core::fmt;
    use serde::de::{Deserialize, DeserializeSeed, Deserializer, MapAccess, SeqAccess, Visitor};

    struct StrictVal(Value);
    struct StrictVisitor;

    impl<'de> Visitor<'de> for StrictVisitor {
        type Value = StrictVal;

        fn expecting(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
            f.write_str("any valid JSON value without duplicate object keys")
        }

        fn visit_bool<E>(self, v: bool) -> Result<Self::Value, E> {
            Ok(StrictVal(Value::Bool(v)))
        }

        fn visit_i64<E>(self, v: i64) -> Result<Self::Value, E> {
            Ok(StrictVal(Value::Number(v.into())))
        }

        fn visit_u64<E>(self, v: u64) -> Result<Self::Value, E> {
            Ok(StrictVal(Value::Number(v.into())))
        }

        fn visit_f64<E: serde::de::Error>(self, v: f64) -> Result<Self::Value, E> {
            let num = serde_json::Number::from_f64(v)
                .ok_or_else(|| E::custom("non-finite JSON number"))?;
            Ok(StrictVal(Value::Number(num)))
        }

        fn visit_str<E>(self, v: &str) -> Result<Self::Value, E> {
            Ok(StrictVal(Value::String(v.to_string())))
        }

        fn visit_string<E>(self, v: String) -> Result<Self::Value, E> {
            Ok(StrictVal(Value::String(v)))
        }

        fn visit_unit<E>(self) -> Result<Self::Value, E> {
            Ok(StrictVal(Value::Null))
        }

        fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
            let mut out = Vec::new();
            while let Some(elem) = seq.next_element_seed(StrictSeed)? {
                out.push(elem.0);
            }
            Ok(StrictVal(Value::Array(out)))
        }

        fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
            let mut out = serde_json::Map::new();
            while let Some(key) = map.next_key::<String>()? {
                if out.contains_key(&key) {
                    return Err(serde::de::Error::custom(alloc::format!(
                        "duplicate JSON object key '{key}'"
                    )));
                }
                let val = map.next_value_seed(StrictSeed)?;
                out.insert(key, val.0);
            }
            Ok(StrictVal(Value::Object(out)))
        }
    }

    struct StrictSeed;
    impl<'de> DeserializeSeed<'de> for StrictSeed {
        type Value = StrictVal;
        fn deserialize<D: Deserializer<'de>>(
            self,
            deserializer: D,
        ) -> Result<Self::Value, D::Error> {
            deserializer.deserialize_any(StrictVisitor)
        }
    }

    impl<'de> Deserialize<'de> for StrictVal {
        fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
            deserializer.deserialize_any(StrictVisitor)
        }
    }

    serde_json::from_slice::<StrictVal>(bytes)
        .map(|s| s.0)
        .map_err(|e| bad_json(alloc::format!("invalid JSON: {e}")))
}

fn check_allowed_keys(
    obj: &serde_json::Map<String, Value>,
    allowed: &[&str],
    ctx: &str,
) -> PipeResult<()> {
    for key in obj.keys() {
        if !allowed.contains(&key.as_str()) {
            return Err(bad_json(alloc::format!("unknown key '{key}' in {ctx}")));
        }
    }
    Ok(())
}

/// Parse a complete `zenpipe` JSON v1 envelope (`{"zenpipe": 1, "inputs": ..., "outputs": ..., "pipeline": P}`)
/// or shorthand with top-level `"steps"`/`"graph"`.
pub fn parse_json_v1(bytes: &[u8], limits: WireLimitConfig) -> PipeResult<PipelineEnvelopeV1> {
    if bytes.len() > limits.max_json_bytes {
        return Err(at!(PipeError::LimitExceeded(alloc::format!(
            "JSON payload {} B exceeds max_json_bytes {}",
            bytes.len(),
            limits.max_json_bytes
        ))));
    }
    let root = strict_json_from_slice(bytes)?;
    let obj = root
        .as_object()
        .ok_or_else(|| bad_json("zenpipe JSON v1 root must be an object"))?;

    check_allowed_keys(
        obj,
        &[
            "zenpipe", "inputs", "outputs", "pipeline", "steps", "graph", "limits", "color",
            "metadata",
        ],
        "zenpipe v1 envelope",
    )?;

    if let Some(ver) = obj.get("zenpipe")
        && ver.as_u64() != Some(1)
    {
        return Err(bad_json(
            "unsupported zenpipe envelope version (expected 1)",
        ));
    }

    let mut inputs = Vec::new();
    if let Some(in_val) = obj.get("inputs") {
        let in_obj = in_val
            .as_object()
            .ok_or_else(|| bad_json("envelope 'inputs' must be an object"))?;
        for k in in_obj.keys() {
            inputs.push(SlotName::new(k).map_err(|e| bad_json(e.to_string()))?);
        }
    }

    let mut outputs = Vec::new();
    if let Some(out_val) = obj.get("outputs") {
        let out_obj = out_val
            .as_object()
            .ok_or_else(|| bad_json("envelope 'outputs' must be an object"))?;
        for k in out_obj.keys() {
            outputs.push(SlotName::new(k).map_err(|e| bad_json(e.to_string()))?);
        }
    }

    let mut job = if let Some(p) = obj.get("pipeline") {
        if obj.contains_key("steps") || obj.contains_key("graph") {
            return Err(bad_json(
                "specify either 'pipeline' or top-level 'steps'/'graph', not both",
            ));
        }
        parse_pipeline_value(p, limits)?
    } else {
        let has_steps = obj.contains_key("steps");
        let has_graph = obj.contains_key("graph");
        if has_steps == has_graph {
            return Err(bad_json(
                "zenpipe v1 envelope must contain 'pipeline' or exactly one of 'steps' or 'graph'",
            ));
        }
        let graph = if has_steps {
            let steps = obj["steps"]
                .as_array()
                .ok_or_else(|| bad_json("'steps' must be an array"))?;
            parse_steps(steps, limits)?
        } else {
            parse_explicit_graph(&obj["graph"], limits)?
        };
        CanonicalJob::from_graph(graph)
    };
    if let Some(lim_val) = obj.get("limits") {
        let lim_obj = lim_val
            .as_object()
            .ok_or_else(|| bad_json("'limits' must be an object"))?;
        check_allowed_keys(lim_obj, &["max_output_bytes", "max_dimension"], "limits")?;
        if let Some(v) = lim_obj.get("max_output_bytes") {
            job.max_output_bytes =
                Some(v.as_u64().ok_or_else(|| {
                    bad_json("limits.max_output_bytes must be an unsigned integer")
                })?);
        }
        if let Some(v) = lim_obj.get("max_dimension") {
            let d = v
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| bad_json("limits.max_dimension must be a u32"))?;
            job.max_dimension = Some(d);
        }
    }

    // Validate declared envelope slots cover graph slots when declared.
    if !inputs.is_empty() {
        for slot in job.graph().input_slots() {
            if !inputs.contains(slot) {
                return Err(bad_json(alloc::format!(
                    "graph references undeclared input slot '{}'",
                    slot.as_str()
                )));
            }
        }
    }
    if !outputs.is_empty() {
        for slot in job.graph().output_slots() {
            if !outputs.contains(slot) {
                return Err(bad_json(alloc::format!(
                    "graph references undeclared output slot '{}'",
                    slot.as_str()
                )));
            }
        }
    }

    Ok(PipelineEnvelopeV1 {
        inputs,
        outputs,
        job,
    })
}

/// Parse the shared canonical pipeline payload `P` (`{"steps": [...]}` or `{"graph": {"nodes": ..., "edges": ...}}`).
///
/// Used verbatim by both `zenpipe` JSON v1 AND `imageflow` `v1/execute_zen` & `v2/execute`.
pub fn parse_pipeline_json(bytes: &[u8], limits: WireLimitConfig) -> PipeResult<CanonicalJob> {
    if bytes.len() > limits.max_json_bytes {
        return Err(at!(PipeError::LimitExceeded(alloc::format!(
            "pipeline JSON {} B exceeds max_json_bytes {}",
            bytes.len(),
            limits.max_json_bytes
        ))));
    }
    let val = strict_json_from_slice(bytes)?;
    parse_pipeline_value(&val, limits)
}

/// Parse an already-deserialized JSON [`Value`] representing `P` (`steps` or `graph`).
pub fn parse_pipeline_value(val: &Value, limits: WireLimitConfig) -> PipeResult<CanonicalJob> {
    let obj = val
        .as_object()
        .ok_or_else(|| bad_json("pipeline value must be a JSON object"))?;

    let has_steps = obj.contains_key("steps");
    let has_graph = obj.contains_key("graph");
    if has_steps == has_graph {
        return Err(bad_json(
            "pipeline object must contain exactly one of 'steps' or 'graph'",
        ));
    }

    let graph = if has_steps {
        check_allowed_keys(obj, &["steps"], "pipeline")?;
        let steps = obj["steps"]
            .as_array()
            .ok_or_else(|| bad_json("'steps' must be an array"))?;
        parse_steps(steps, limits)?
    } else {
        check_allowed_keys(obj, &["graph"], "pipeline")?;
        parse_explicit_graph(&obj["graph"], limits)?
    };
    Ok(CanonicalJob::from_graph(graph))
}

fn parse_steps(steps: &[Value], limits: WireLimitConfig) -> PipeResult<Graph> {
    if steps.len() > limits.max_nodes {
        return Err(at!(PipeError::LimitExceeded(
            "steps length exceeds max_nodes".into()
        )));
    }
    let mut b = GraphBuilder::new();
    let mut cursor: Option<ImageId> = None;
    let mut checkpoints: BTreeMap<String, ImageId> = BTreeMap::new();

    for (idx, step) in steps.iter().enumerate() {
        let obj = step
            .as_object()
            .ok_or_else(|| bad_json(alloc::format!("step[{idx}] must be a single-key object")))?;
        if obj.len() != 1 {
            return Err(bad_json(alloc::format!(
                "step[{idx}] must have exactly 1 operation key, found {}",
                obj.len()
            )));
        }
        let (key, payload) = obj.iter().next().expect("len == 1");
        match key.as_str() {
            "checkpoint" => {
                let name = payload
                    .as_str()
                    .ok_or_else(|| bad_json("checkpoint payload must be a string name"))?;
                let cur = cursor
                    .ok_or_else(|| bad_json("checkpoint requires an active upstream image"))?;
                if checkpoints.insert(name.to_string(), cur).is_some() {
                    return Err(bad_json(alloc::format!("duplicate checkpoint '{name}'")));
                }
            }
            "resume" => {
                let name = payload
                    .as_str()
                    .ok_or_else(|| bad_json("resume payload must be a checkpoint name"))?;
                let id = *checkpoints
                    .get(name)
                    .ok_or_else(|| bad_json(alloc::format!("unknown checkpoint '{name}'")))?;
                cursor = Some(id);
            }
            "encode" => {
                let src = cursor.ok_or_else(|| bad_json("encode requires an upstream image"))?;
                let op = parse_encode_node(src, payload)?;
                b.output(OutputOp::Encode(Box::new(op)))
                    .map_err(|e| bad_json(e.to_string()))?;
            }
            "composite" => {
                let canvas =
                    cursor.ok_or_else(|| bad_json("composite requires an active canvas"))?;
                let map = payload
                    .as_object()
                    .ok_or_else(|| bad_json("composite payload must be an object"))?;
                let fg_ref = map
                    .get("foreground")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        bad_json("composite in steps requires 'foreground' checkpoint name")
                    })?;
                let fg = *checkpoints.get(fg_ref).ok_or_else(|| {
                    bad_json(alloc::format!("unknown foreground checkpoint '{fg_ref}'"))
                })?;
                let op = parse_composite_node(canvas, fg, map)?;
                let id = b
                    .image(ImageOp::Composite(op))
                    .map_err(|e| bad_json(e.to_string()))?;
                cursor = Some(id);
            }
            "make_gain_map" => {
                let base = cursor.ok_or_else(|| bad_json("make_gain_map requires active base"))?;
                let map = payload
                    .as_object()
                    .ok_or_else(|| bad_json("make_gain_map payload must be an object"))?;
                let alt_ref = map
                    .get("alternate")
                    .and_then(Value::as_str)
                    .ok_or_else(|| {
                        bad_json("make_gain_map in steps requires 'alternate' checkpoint")
                    })?;
                let alt = *checkpoints.get(alt_ref).ok_or_else(|| {
                    bad_json(alloc::format!("unknown alternate checkpoint '{alt_ref}'"))
                })?;
                let op = parse_make_gain_map_node(base, alt, map)?;
                let id = b
                    .image(ImageOp::MakeGainMap(op))
                    .map_err(|e| bad_json(e.to_string()))?;
                cursor = Some(id);
            }
            other => {
                let op = parse_unary_or_root_node(other, cursor, payload)?;
                let id = b.image(op).map_err(|e| bad_json(e.to_string()))?;
                cursor = Some(id);
            }
        }
    }

    b.finish().map_err(|e| bad_json(e.to_string()))
}

fn parse_explicit_graph(val: &Value, limits: WireLimitConfig) -> PipeResult<Graph> {
    let obj = val
        .as_object()
        .ok_or_else(|| bad_json("'graph' must be an object with 'nodes' and 'edges'"))?;
    check_allowed_keys(obj, &["nodes", "edges"], "graph")?;
    let nodes_map = obj
        .get("nodes")
        .and_then(Value::as_object)
        .ok_or_else(|| bad_json("graph.nodes must be an object map"))?;
    let edges_arr = obj
        .get("edges")
        .and_then(Value::as_array)
        .ok_or_else(|| bad_json("graph.edges must be an array"))?;

    if nodes_map.len() > limits.max_nodes {
        return Err(at!(PipeError::LimitExceeded(
            "graph.nodes exceeds max_nodes".into()
        )));
    }

    // Collect incoming edges keyed by target node name -> (port -> from node name).
    let mut incoming: BTreeMap<String, BTreeMap<String, String>> = BTreeMap::new();
    let mut out_edges: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut in_degree: BTreeMap<String, usize> = BTreeMap::new();
    for k in nodes_map.keys() {
        in_degree.insert(k.clone(), 0);
    }

    for (ei, edge) in edges_arr.iter().enumerate() {
        let eo = edge
            .as_object()
            .ok_or_else(|| bad_json(alloc::format!("graph.edges[{ei}] must be an object")))?;
        check_allowed_keys(eo, &["from", "to", "port"], "graph edge")?;
        let from = eo
            .get("from")
            .and_then(Value::as_str)
            .ok_or_else(|| bad_json("edge missing string 'from'"))?;
        let to = eo
            .get("to")
            .and_then(Value::as_str)
            .ok_or_else(|| bad_json("edge missing string 'to'"))?;
        let port = match eo.get("port") {
            None => "input",
            Some(v) => v
                .as_str()
                .ok_or_else(|| bad_json("edge 'port' must be a string"))?,
        };
        if !nodes_map.contains_key(from) || !nodes_map.contains_key(to) {
            return Err(bad_json(alloc::format!(
                "edge '{from}' -> '{to}' references unknown node"
            )));
        }
        let ports = incoming.entry(to.to_string()).or_default();
        if ports.insert(port.to_string(), from.to_string()).is_some() {
            return Err(bad_json(alloc::format!(
                "duplicate incoming edge on node '{to}' port '{port}'"
            )));
        }
        out_edges
            .entry(from.to_string())
            .or_default()
            .push(to.to_string());
        *in_degree.get_mut(to).expect("checked") += 1;
    }

    // Deterministic Kahn topological sort (BTreeMap keys sorted lexicographically).
    let mut ready: Vec<String> = in_degree
        .iter()
        .filter(|&(_, &deg)| deg == 0)
        .map(|(k, _)| k.clone())
        .collect();
    let mut order: Vec<String> = Vec::with_capacity(nodes_map.len());
    while let Some(node_name) = ready.first().cloned() {
        ready.remove(0);
        order.push(node_name.clone());
        if let Some(nexts) = out_edges.get(&node_name) {
            for nxt in nexts {
                let d = in_degree.get_mut(nxt).expect("exists");
                *d -= 1;
                if *d == 0 {
                    ready.push(nxt.clone());
                    ready.sort();
                }
            }
        }
    }
    if order.len() != nodes_map.len() {
        return Err(bad_json(GraphError::CycleDetected.to_string()));
    }

    let mut b = GraphBuilder::new();
    let mut handles: BTreeMap<String, ImageId> = BTreeMap::new();

    for name in order {
        let node_val = &nodes_map[&name];
        let node_obj = node_val
            .as_object()
            .ok_or_else(|| bad_json(alloc::format!("node '{name}' must be a single-key object")))?;
        if node_obj.len() != 1 {
            return Err(bad_json(alloc::format!(
                "node '{name}' must have exactly 1 operation key"
            )));
        }
        let (op_key, payload) = node_obj.iter().next().expect("len == 1");
        let ports = incoming.get(&name);
        let check_exact_ports = |expected: &[&str]| -> PipeResult<()> {
            if let Some(m) = ports {
                for k in m.keys() {
                    if !expected.contains(&k.as_str()) {
                        return Err(bad_json(alloc::format!(
                            "unexpected incoming port '{k}' on node '{name}'"
                        )));
                    }
                }
            }
            Ok(())
        };
        let get_port = |p: &str| -> PipeResult<ImageId> {
            let from = ports.and_then(|m| m.get(p)).ok_or_else(|| {
                bad_json(alloc::format!("node '{name}' missing incoming port '{p}'"))
            })?;
            handles.get(from).copied().ok_or_else(|| {
                bad_json(alloc::format!("upstream node '{from}' is not image-valued"))
            })
        };

        match op_key.as_str() {
            "encode" => {
                check_exact_ports(&["input"])?;
                let src = get_port("input")?;
                let op = parse_encode_node(src, payload)?;
                b.output(OutputOp::Encode(Box::new(op)))
                    .map_err(|e| bad_json(e.to_string()))?;
            }
            "composite" => {
                check_exact_ports(&["canvas", "foreground"])?;
                let canvas = get_port("canvas")?;
                let fg = get_port("foreground")?;
                let map = payload
                    .as_object()
                    .ok_or_else(|| bad_json("composite payload must be an object"))?;
                let op = parse_composite_node(canvas, fg, map)?;
                let id = b
                    .image(ImageOp::Composite(op))
                    .map_err(|e| bad_json(e.to_string()))?;
                handles.insert(name, id);
            }
            "make_gain_map" => {
                check_exact_ports(&["base", "alternate"])?;
                let base = get_port("base")?;
                let alt = get_port("alternate")?;
                let map = payload
                    .as_object()
                    .ok_or_else(|| bad_json("make_gain_map payload must be an object"))?;
                let op = parse_make_gain_map_node(base, alt, map)?;
                let id = b
                    .image(ImageOp::MakeGainMap(op))
                    .map_err(|e| bad_json(e.to_string()))?;
                handles.insert(name, id);
            }
            "decode" | "canvas" => {
                check_exact_ports(&[])?;
                let op = parse_unary_or_root_node(op_key, None, payload)?;
                let id = b.image(op).map_err(|e| bad_json(e.to_string()))?;
                handles.insert(name, id);
            }
            other => {
                check_exact_ports(&["input"])?;
                let src = get_port("input")?;
                let op = parse_unary_or_root_node(other, Some(src), payload)?;
                let id = b.image(op).map_err(|e| bad_json(e.to_string()))?;
                handles.insert(name, id);
            }
        }
    }

    b.finish().map_err(|e| bad_json(e.to_string()))
}

fn parse_unary_or_root_node(
    op_key: &str,
    upstream: Option<ImageId>,
    payload: &Value,
) -> PipeResult<ImageOp> {
    let map = payload
        .as_object()
        .ok_or_else(|| bad_json(alloc::format!("'{op_key}' payload must be an object")))?;
    match op_key {
        "decode" => {
            check_allowed_keys(map, &["input", "orientation", "select"], "decode")?;
            let slot_str = map
                .get("input")
                .and_then(Value::as_str)
                .ok_or_else(|| bad_json("decode requires string 'input' slot"))?;
            let slot = SlotName::new(slot_str).map_err(|e| bad_json(e.to_string()))?;
            let orientation = match opt_str(map, "orientation", "decode")? {
                None | Some("apply") => DecodeOrientation::Apply,
                Some("keep_stored") => DecodeOrientation::KeepStored,
                Some("ignore") => DecodeOrientation::Ignore,
                Some(other) => {
                    return Err(bad_json(alloc::format!(
                        "invalid decode.orientation '{other}'"
                    )));
                }
            };
            #[cfg(feature = "media")]
            let select = match map.get("select") {
                None => None,
                Some(v) => Some(parse_decode_selection(v)?),
            };
            #[cfg(not(feature = "media"))]
            if map.contains_key("select") {
                return Err(bad_json(
                    "decode.select requires the 'media' feature to be enabled",
                ));
            }
            Ok(ImageOp::Decode(DecodeNodeOp {
                slot,
                orientation,
                #[cfg(feature = "media")]
                select,
                #[cfg(not(feature = "media"))]
                select_frame: None,
            }))
        }
        "canvas" => {
            check_allowed_keys(map, &["width", "height", "fill"], "canvas")?;
            let w = req_u32(map, "width", "canvas")?;
            let h = req_u32(map, "height", "canvas")?;
            let fill = parse_rgba_opt(map.get("fill"))?.unwrap_or([0, 0, 0, 255]);
            Ok(ImageOp::Canvas {
                size: Size::new(w, h),
                fill_rgba: fill,
            })
        }
        "color_ingest" => {
            let src =
                upstream.ok_or_else(|| bad_json("color_ingest requires an upstream image"))?;
            check_allowed_keys(
                map,
                &["mode", "target", "strict_invalid_icc"],
                "color_ingest",
            )?;
            let mode = match opt_str(map, "mode", "color_ingest")? {
                None | Some("keep_tagged") => ColorIngestMode::KeepTagged,
                Some("assign") => ColorIngestMode::Assign,
                Some("convert") => ColorIngestMode::Convert,
                Some(o) => return Err(bad_json(alloc::format!("invalid color_ingest.mode '{o}'"))),
            };
            let target = map.get("target").map(parse_color_space_name).transpose()?;
            let strict_invalid_icc =
                opt_bool(map, "strict_invalid_icc", "color_ingest")?.unwrap_or(true);
            Ok(ImageOp::ColorIngest(ColorIngestOp {
                src,
                mode,
                target,
                strict_invalid_icc,
            }))
        }
        "color_space" => {
            let src = upstream.ok_or_else(|| bad_json("color_space requires an upstream image"))?;
            check_allowed_keys(map, &["to"], "color_space")?;
            let to = map
                .get("to")
                .ok_or_else(|| bad_json("color_space requires 'to'"))
                .and_then(parse_pixel_format_name)?;
            Ok(ImageOp::ColorSpace(ColorSpaceOp { src, to }))
        }
        "tone_map" => {
            let src = upstream.ok_or_else(|| bad_json("tone_map requires an upstream image"))?;
            let render = parse_tone_map_record(map)?;
            Ok(ImageOp::ToneMap(ToneMapNodeOp { src, render }))
        }
        "gain_map" => {
            let src = upstream.ok_or_else(|| bad_json("gain_map requires an upstream image"))?;
            let action = parse_gain_map_action(map)?;
            Ok(ImageOp::GainMap(GainMapNodeOp { src, action }))
        }
        "geometry" => {
            let src = upstream.ok_or_else(|| bad_json("geometry requires an upstream image"))?;
            Ok(ImageOp::Geometry(parse_geometry_node(src, map)?))
        }
        "filter" => {
            let src = upstream.ok_or_else(|| bad_json("filter requires an upstream image"))?;
            Ok(ImageOp::Filter(parse_filter_node(src, map)?))
        }
        other => Err(bad_json(alloc::format!("unknown canonical node '{other}'"))),
    }
}

#[cfg(feature = "media")]
fn parse_decode_selection(val: &Value) -> PipeResult<DecodeSelection> {
    if let Some(s) = val.as_str() {
        return match s {
            "all" => Ok(DecodeSelection::All),
            other => Err(bad_json(alloc::format!("invalid decode.select '{other}'"))),
        };
    }
    let obj = val
        .as_object()
        .ok_or_else(|| bad_json("decode.select must be 'all' or a single-key object"))?;
    if obj.len() != 1 {
        return Err(bad_json("decode.select object must have exactly 1 key"));
    }
    let (k, v) = obj.iter().next().expect("len == 1");
    match k.as_str() {
        "presentation_index" => {
            let m = v
                .as_object()
                .ok_or_else(|| bad_json("presentation_index must be an object"))?;
            check_allowed_keys(m, &["track", "index"], "presentation_index")?;
            let track = m
                .get("track")
                .map(|t| {
                    t.as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .ok_or_else(|| bad_json("track must be u32"))
                })
                .transpose()?;
            let index = m
                .get("index")
                .and_then(Value::as_u64)
                .ok_or_else(|| bad_json("presentation_index requires u64 'index'"))?;
            Ok(DecodeSelection::PresentationIndex { track, index })
        }
        "presentation_time" => {
            let m = v
                .as_object()
                .ok_or_else(|| bad_json("presentation_time must be an object"))?;
            check_allowed_keys(m, &["track", "time", "mode"], "presentation_time")?;
            let track = m
                .get("track")
                .map(|t| {
                    t.as_u64()
                        .and_then(|n| u32::try_from(n).ok())
                        .ok_or_else(|| bad_json("track must be u32"))
                })
                .transpose()?;
            let time = parse_rational_timestamp(
                m.get("time")
                    .ok_or_else(|| bad_json("presentation_time requires 'time'"))?,
            )?;
            let mode = match opt_str(m, "mode", "presentation_time")? {
                None | Some("at_or_before") => SeekMode::AtOrBefore,
                Some("at_or_after") => SeekMode::AtOrAfter,
                Some("nearest") => SeekMode::Nearest,
                Some(o) => return Err(bad_json(alloc::format!("invalid seek mode '{o}'"))),
            };
            Ok(DecodeSelection::PresentationTime { track, time, mode })
        }
        "page" => {
            let p = v
                .as_u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| bad_json("page must be u32"))?;
            Ok(DecodeSelection::Page(p))
        }
        other => Err(bad_json(alloc::format!(
            "unknown decode.select key '{other}'"
        ))),
    }
}

#[cfg(feature = "media")]
fn parse_rational_timestamp(val: &Value) -> PipeResult<Timestamp> {
    let m = val
        .as_object()
        .ok_or_else(|| bad_json("timestamp must be an object with 'ticks' and 'base'"))?;
    check_allowed_keys(m, &["ticks", "base"], "timestamp")?;
    let ticks = match m.get("ticks") {
        Some(Value::String(s)) => s
            .parse::<i64>()
            .map_err(|_| bad_json("timestamp.ticks must be a signed decimal integer"))?,
        Some(Value::Number(n)) => n
            .as_i64()
            .ok_or_else(|| bad_json("timestamp.ticks must be i64"))?,
        _ => return Err(bad_json("timestamp requires 'ticks'")),
    };
    let base_m = m
        .get("base")
        .and_then(Value::as_object)
        .ok_or_else(|| bad_json("timestamp.base must be an object"))?;
    check_allowed_keys(base_m, &["numerator", "denominator"], "timestamp.base")?;
    let num = parse_u32_or_str(base_m.get("numerator"), "base.numerator")?;
    let den = parse_u32_or_str(base_m.get("denominator"), "base.denominator")?;
    let tb = TimeBase::new(num, den).map_err(|_| bad_json("invalid rational TimeBase"))?;
    Ok(Timestamp::new(ticks, tb))
}

fn parse_rational_duration(val: &Value) -> PipeResult<FrameDuration> {
    let m = val
        .as_object()
        .ok_or_else(|| bad_json("duration must be {numerator, denominator}"))?;
    check_allowed_keys(m, &["numerator", "denominator"], "duration")?;
    let num = parse_u64_or_str(m.get("numerator"), "duration.numerator")?;
    let den = parse_u32_or_str(m.get("denominator"), "duration.denominator")?;
    FrameDuration::new(num, den).map_err(|_| bad_json("invalid rational FrameDuration"))
}

mod parse_ops;
use parse_ops::*;
