//! Pipeline execution — rendering via zenpipe Session, filter conversion,
//! and RGBA packing.
//!
//! Moved from demo/crate/src/editor.rs to be platform-agnostic.

use std::collections::BTreeMap;

use zenpipe::Source;
use zenpipe::format::RGBA8_SRGB;
use zenpipe::orchestrate::SourceImageInfo;
use zenpipe::sources::MaterializedSource;

/// Rendered output: RGBA8 pixels + dimensions.
pub struct RenderOutput {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

/// Emit pipeline nodes from GeometryModel state.
///
/// Translates the editor's geometry representation to zenpipe node instances.
/// Order: orient → crop → rotate → flip → pad. This matches the pipeline
/// stage order in SPEC.md §11.1.
#[cfg(feature = "std")]
pub(crate) fn geometry_to_nodes(
    geo: &crate::model::geometry::GeometryModel,
    metadata: Option<&zencodec::Metadata>,
    nodes: &mut Vec<Box<dyn zennode::NodeInstance>>,
) {
    use crate::model::geometry::*;

    // 1. Orientation (must be first — corrects EXIF rotation before crop applies)
    match geo.orientation {
        OrientMode::Auto => {
            // Extract EXIF orientation from metadata (Orientation repr(u8) = EXIF 1-8)
            let orient_val = metadata.map(|m| m.orientation as i32).unwrap_or(1);
            if orient_val != 1 {
                nodes.push(Box::new(zenpipe::zennode_defs::Orient {
                    orientation: orient_val,
                }));
            }
        }
        OrientMode::Explicit { value } => {
            if value != 1 {
                nodes.push(Box::new(zenpipe::zennode_defs::Orient {
                    orientation: value as i32,
                }));
            }
        }
        OrientMode::None => {}
    }

    // 2. Crop
    match &geo.crop {
        CropMode::None | CropMode::Auto => {}
        CropMode::Pixels { x, y, w, h } => {
            nodes.push(Box::new(zenpipe::zennode_defs::Crop {
                x: *x,
                y: *y,
                w: *w,
                h: *h,
            }));
        }
        CropMode::Percent { x, y, w, h } => {
            nodes.push(Box::new(zenpipe::zennode_defs::CropPercent {
                x: *x,
                y: *y,
                w: *w,
                h: *h,
            }));
        }
    }

    // Auto crop via CropWhitespace node
    if matches!(geo.crop, CropMode::Auto) {
        nodes.push(Box::new(zenpipe::zennode_defs::CropWhitespace {
            threshold: 10,
            percent_padding: 0.0,
        }));
    }

    // 3. Rotation
    match geo.rotation {
        RotationMode::None | RotationMode::AutoDeskew => {}
        RotationMode::Cardinal { degrees } => match degrees {
            90 => nodes.push(Box::new(zenpipe::zennode_defs::Rotate90 {})),
            180 => nodes.push(Box::new(zenpipe::zennode_defs::Rotate180 {})),
            270 => nodes.push(Box::new(zenpipe::zennode_defs::Rotate270 {})),
            _ => {} // invalid cardinal, ignore
        },
        RotationMode::Arbitrary { degrees, border } => {
            if degrees.abs() > 0.001 {
                let mode = match border {
                    RotationBorder::Crop => 0,
                    RotationBorder::Deskew => 1,
                    RotationBorder::FillClamp => 2,
                    RotationBorder::FillBlack => 3,
                };
                nodes.push(Box::new(zenfilters::zennode_defs::RotateDef {
                    angle: degrees,
                    mode,
                }));
            }
        }
    }

    // AutoDeskew: would need analysis pass to detect angle, then emit RotateDef.
    // Deferred to when document analysis pipeline is integrated.

    // 4. Flip
    if geo.flip_h {
        nodes.push(Box::new(zenpipe::zennode_defs::FlipH {}));
    }
    if geo.flip_v {
        nodes.push(Box::new(zenpipe::zennode_defs::FlipV {}));
    }

    // 5. Padding
    if !geo.padding.is_empty() {
        nodes.push(Box::new(zenpipe::zennode_defs::ExpandCanvas {
            left: geo.padding.left,
            top: geo.padding.top,
            right: geo.padding.right,
            bottom: geo.padding.bottom,
            color: geo.padding.bg_color.clone(),
            // The editor's padding model is a solid color; the mirror /
            // replicate / repeat fills have no editor control yet.
            fill: String::from("solid"),
        }));
    }
}

/// NodeConverter that bridges zenfilters zennode definitions to pipeline NodeOps.
#[cfg(feature = "std")]
pub(crate) struct FiltersConverter;

#[cfg(feature = "std")]
impl zenpipe::bridge::NodeConverter for FiltersConverter {
    fn can_convert(&self, schema_id: &str) -> bool {
        zenfilters::zennode_defs::is_zenfilters_node(schema_id)
    }

    fn convert(
        &self,
        node: &dyn zennode::NodeInstance,
    ) -> zenpipe::PipeResult<zenpipe::graph::NodeOp> {
        let filter = zenfilters::zennode_defs::node_to_filter(node).ok_or_else(|| {
            zenpipe::PipeError::Op(format!(
                "unrecognized zenfilters node '{}'",
                node.schema().id
            ))
        })?;

        let mut pipeline = zenfilters::Pipeline::new(zenfilters::PipelineConfig::default())
            .map_err(|e| zenpipe::PipeError::Op(format!("pipeline creation: {e:?}")))?;
        pipeline.push(filter);
        Ok(zenpipe::graph::NodeOp::Filter(pipeline))
    }

    fn convert_group(
        &self,
        nodes: &[&dyn zennode::NodeInstance],
    ) -> zenpipe::PipeResult<zenpipe::graph::NodeOp> {
        let mut pipeline = zenfilters::Pipeline::new(zenfilters::PipelineConfig::default())
            .map_err(|e| zenpipe::PipeError::Op(format!("pipeline creation: {e:?}")))?;

        for node in nodes {
            let filter = zenfilters::zennode_defs::node_to_filter(*node).ok_or_else(|| {
                zenpipe::PipeError::Op(format!(
                    "unrecognized zenfilters node '{}'",
                    node.schema().id
                ))
            })?;
            pipeline.push(filter);
        }
        Ok(zenpipe::graph::NodeOp::Filter(pipeline))
    }

    fn fuse_group(
        &self,
        nodes: &[&dyn zennode::NodeInstance],
    ) -> zenpipe::PipeResult<Option<zenpipe::graph::NodeOp>> {
        if nodes.len() < 2 {
            return Ok(None);
        }
        Ok(Some(self.convert_group(nodes)?))
    }
}

/// Static converter instance for passing to ProcessConfig.
#[cfg(feature = "std")]
pub(crate) static FILTERS_CONVERTER: FiltersConverter = FiltersConverter;

/// Append a film look node if a preset is specified.
///
/// `film_look_strength` is extracted from the adjustments map if present;
/// defaults to the given intensity. The preset is applied before individual
/// filter nodes.
#[cfg(feature = "std")]
pub(crate) fn append_film_look(
    nodes: &mut Vec<Box<dyn zennode::NodeInstance>>,
    adjustments: &BTreeMap<String, serde_json::Value>,
    film_look_preset: Option<&str>,
    intensity: f32,
) {
    if let Some(preset) = film_look_preset {
        if !preset.is_empty() && preset != "none" {
            let strength = adjustments
                .get("film_look_strength")
                .and_then(|v| v.as_f64())
                .map(|s| s as f32)
                .unwrap_or(intensity);
            if strength > 0.001 {
                nodes.push(Box::new(zenfilters::zennode_defs::FilmLook {
                    preset: preset.to_string(),
                    strength,
                }));
            }
        }
    }
}

/// Create filter node instances from the adjustments map using the node registry.
///
/// Keys are full node IDs (e.g., `"zenfilters.exposure"`), values are JSON
/// objects of param name → value. Non-zenfilters keys and `film_look` keys
/// are skipped. Unknown nodes are silently ignored.
#[cfg(feature = "std")]
pub(crate) fn append_filter_nodes(
    nodes: &mut Vec<Box<dyn zennode::NodeInstance>>,
    adjustments: &BTreeMap<String, serde_json::Value>,
) {
    let registry = zenpipe::full_registry();

    for (node_id, params_json) in adjustments {
        if !node_id.starts_with("zenfilters.") || node_id == "zenfilters.film_look" {
            continue;
        }
        if !params_json.is_object() {
            continue;
        }

        let mut wrapper = serde_json::Map::new();
        wrapper.insert(node_id.clone(), params_json.clone());
        let wrapped = serde_json::Value::Object(wrapper);
        match registry.node_from_json(&wrapped) {
            Ok(node) => nodes.push(node),
            Err(_e) => {
                #[cfg(test)]
                eprintln!("skipping node {node_id}: {_e}");
            }
        }
    }
}

/// Create a SourceImageInfo for pipeline configuration (legacy sRGB fallback).
#[allow(dead_code)]
pub(crate) fn make_source_info(width: u32, height: u32) -> SourceImageInfo {
    SourceImageInfo {
        width,
        height,
        format: RGBA8_SRGB,
        has_alpha: true,
        has_animation: false,
        has_gain_map: false,
        is_hdr: false,
        exif_orientation: 1,
        metadata: None,
    }
}

/// Create an accurate `SourceImageInfo` from the live `MaterializedSource` & metadata.
pub(crate) fn make_source_info_rich(
    source: &MaterializedSource,
    metadata: Option<&zencodec::Metadata>,
    is_hdr: bool,
    has_gain_map: bool,
    exif_orientation: u8,
) -> SourceImageInfo {
    let fmt = source.format();
    SourceImageInfo {
        width: source.width(),
        height: source.height(),
        has_alpha: fmt.layout().order().has_alpha_slot(),
        format: fmt,
        has_animation: false,
        has_gain_map,
        is_hdr,
        exif_orientation: exif_orientation.clamp(1, 8),
        metadata: metadata.cloned(),
    }
}

/// Convert a MaterializedSource to tightly-packed RGBA8 display pixels (sRGB or Display P3)
/// using zenpixels-convert's SIMD-accelerated `PixelPlan` + pure-Rust `lcms` CMS.
pub(crate) fn pack_display_rgba(mat: &MaterializedSource, display_p3: bool) -> Vec<u8> {
    use zenpixels::{
        AlphaMode, ColorSpace, PixelFormat, PixelView, Primaries, SampleLayout, SignalRange,
        Transfer,
    };
    use zenpixels_convert::{ConvertPolicy, PixelPlan};

    let w = mat.width() as usize;
    let h = mat.height() as usize;
    let src_stride = mat.stride();
    let dst_row_bytes = w * 4;

    let src_desc = mat.format();
    let dst_desc = if display_p3 {
        PixelFormat::new(
            SampleLayout::RGBA8,
            ColorSpace::rgb(
                Primaries::DisplayP3,
                Transfer::Srgb,
                SignalRange::Full,
                AlphaMode::Straight,
                None,
            ),
        )
        .unwrap_or(RGBA8_SRGB)
    } else {
        RGBA8_SRGB
    };

    if src_desc == dst_desc {
        if src_stride == dst_row_bytes {
            return mat.data()[..dst_row_bytes * h].to_vec();
        }
        let mut packed = Vec::with_capacity(dst_row_bytes * h);
        for y in 0..h {
            let start = y * src_stride;
            packed.extend_from_slice(&mat.data()[start..start + dst_row_bytes]);
        }
        return packed;
    }

    let Ok(view) = PixelView::new(mat.data(), mat.width(), mat.height(), src_stride, &src_desc)
    else {
        return vec![0u8; dst_row_bytes * h];
    };
    #[cfg(any(feature = "encode", feature = "decode"))]
    let cs = zencodecs::bundles::lcms_color_services();
    #[cfg(not(any(feature = "encode", feature = "decode")))]
    let cs = zenpixels_convert::ColorServices::default();

    let policy = ConvertPolicy::canvas_render()
        .with_accelerators(zenpipe::format::DEFAULT_ACCELERATORS)
        .with_color_services(&cs);

    match PixelPlan::convert(&view, dst_desc, &policy) {
        Ok(buf) => buf
            .into_vec()
            .unwrap_or_else(|_| vec![0u8; dst_row_bytes * h]),
        Err(_) => vec![0u8; dst_row_bytes * h],
    }
}

/// Legacy sRGB RGBA8 packer.
#[allow(dead_code)]
pub(crate) fn pack_rgba(mat: &MaterializedSource) -> Vec<u8> {
    pack_display_rgba(mat, false)
}

/// Export the current editor state as a portable Canonical JSON v1 (`{"steps": [...]}`) document.
pub(crate) fn build_canonical_json(
    geometry: &crate::model::geometry::GeometryModel,
    adjustments: &BTreeMap<String, serde_json::Value>,
    film_preset: Option<&str>,
    film_intensity: f32,
    display: &crate::model::display::DisplayModel,
    export: &crate::model::export::ExportModel,
    source_is_hdr: bool,
) -> String {
    use crate::model::geometry::{CropMode, RotationMode};
    use serde_json::{Value, json};
    let mut steps: Vec<Value> = vec![json!({"decode": {"input": "source"}})];

    if let CropMode::Pixels { x, y, w, h } = geometry.crop {
        if w > 0 && h > 0 {
            steps.push(json!({"geometry": {"crop": {"x": x, "y": y, "width": w, "height": h}}}));
        }
    }
    if let RotationMode::Cardinal { degrees } = geometry.rotation {
        let orient = match degrees {
            90 => Some("rotate_90"),
            180 => Some("rotate_180"),
            270 => Some("rotate_270"),
            _ => None,
        };
        if let Some(o) = orient {
            steps.push(json!({"geometry": {"orient": o}}));
        }
    } else if let RotationMode::Arbitrary { degrees, border } = geometry.rotation {
        if degrees.abs() > 0.001 {
            let mode = match border {
                crate::model::geometry::RotationBorder::Crop => 0,
                crate::model::geometry::RotationBorder::Deskew => 1,
                crate::model::geometry::RotationBorder::FillClamp => 2,
                crate::model::geometry::RotationBorder::FillBlack => 3,
            };
            steps.push(json!({
                "filter": {
                    "zenfilters.rotate": {
                        "angle": degrees,
                        "mode": mode,
                    }
                }
            }));
        }
    }
    if geometry.flip_h {
        steps.push(json!({"geometry": {"orient": "flip_h"}}));
    }
    if geometry.flip_v {
        steps.push(json!({"geometry": {"orient": "flip_v"}}));
    }
    if export.width > 0 || export.height > 0 {
        let mut c = serde_json::Map::new();
        c.insert("mode".into(), json!("within"));
        if export.width > 0 {
            c.insert("width".into(), json!(export.width));
        }
        if export.height > 0 {
            c.insert("height".into(), json!(export.height));
        }
        steps.push(json!({"geometry": {"constrain": Value::Object(c)}}));
    }

    if let Some(preset) = film_preset {
        if !preset.is_empty() && preset != "none" && film_intensity > 0.001 {
            steps.push(json!({
                "filter": {
                    "zenfilters.film_look": {
                        "preset": preset,
                        "strength": film_intensity,
                    }
                }
            }));
        }
    }
    for (node_id, params) in adjustments {
        if node_id.starts_with("zenfilters.")
            && node_id != "zenfilters.film_look"
            && params.is_object()
        {
            steps.push(json!({"filter": { node_id: params }}));
        }
    }

    if let Some(method) = display.effective_method(source_is_hdr) {
        let mut tm = serde_json::Map::new();
        tm.insert("method".into(), json!(method));
        tm.insert(
            "target".into(),
            json!(if display.is_display_p3() {
                "display_p3"
            } else {
                "bt709"
            }),
        );
        if display.source_peak_nits > 0.0 {
            tm.insert(
                "source_peak".into(),
                json!({"fixed": display.source_peak_nits}),
            );
        }
        tm.insert("white".into(), json!(display.diffuse_white_nits));
        tm.insert("target_peak".into(), json!(display.target_peak_nits));
        tm.insert("gamut".into(), json!(display.gamut));
        if method == "agx_custom" {
            tm.insert(
                "agx_look".into(),
                json!({
                    "exposure_ev": display.exposure_ev,
                    "slope": display.slope,
                    "offset": display.offset,
                    "power": display.power,
                    "saturation": display.saturation,
                }),
            );
        }
        steps.push(json!({"tone_map": Value::Object(tm)}));
    }

    let mut enc = serde_json::Map::new();
    enc.insert("output".into(), json!("out"));
    enc.insert("format".into(), json!(export.format));
    steps.push(json!({"encode": Value::Object(enc)}));

    serde_json::to_string_pretty(&json!({"steps": steps})).unwrap_or_else(|_| "{}".into())
}
