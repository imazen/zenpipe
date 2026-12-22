//! Watermark support for the zen streaming pipeline.
//!
//! Two watermark features:
//!
//! - **WatermarkRedDot**: 3x3 red pixels at the bottom-right corner (debug marker).
//! - **Watermark overlay**: Decode a secondary image (by io_id), resize it to fit
//!   a bounding box on the canvas, and composite with opacity.
//!
//! Both are implemented as custom `NodeInstance` types that carry their data through
//! the zennode/bridge pipeline, then converted to `NodeOp::Materialize` by
//! `WatermarkConverter`.

use std::any::Any;
use std::collections::HashMap;

use crate::bridge::NodeConverter;
use crate::graph::NodeOp;
use imageflow_types::{
    ConstraintGravity, Watermark, WatermarkConstraintBox, WatermarkConstraintMode,
};
#[allow(unused_imports)]
use whereat::at;
use zennode::{NodeInstance, NodeSchema, ParamMap, ParamValue};

use crate::PipeError;

use super::execute::ZenError;

// ─── NodeInstance: WatermarkRedDot ───

/// Schema for the red dot watermark node.
static RED_DOT_SCHEMA: NodeSchema = NodeSchema {
    id: "imageflow.watermark_red_dot",
    label: "Watermark Red Dot",
    description: "3x3 red debug marker at bottom-right corner",
    group: zennode::NodeGroup::Other,
    role: zennode::NodeRole::Filter,
    params: &[],
    tags: &["watermark", "debug"],
    inputs: &[],
    coalesce: None,
    format: zennode::FormatHint {
        preferred: zennode::PixelFormatPreference::Srgb8,
        alpha: zennode::AlphaHandling::Process,
        changes_dimensions: false,
        is_neighborhood: false,
    },
    version: 1,
    compat_version: 1,
    json_key: "",
    deny_unknown_fields: false,
};

/// A no-data node that tells the converter to draw a red dot.
#[derive(Clone)]
pub struct RedDotNode;

impl NodeInstance for RedDotNode {
    fn schema(&self) -> &'static NodeSchema {
        &RED_DOT_SCHEMA
    }
    fn to_params(&self) -> ParamMap {
        ParamMap::new()
    }
    fn get_param(&self, _name: &str) -> Option<ParamValue> {
        None
    }
    fn set_param(&mut self, _name: &str, _value: ParamValue) -> bool {
        false
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn clone_boxed(&self) -> Box<dyn NodeInstance> {
        Box::new(self.clone())
    }
}

// ─── NodeInstance: WatermarkOverlay ───

/// Schema for the watermark overlay node.
static OVERLAY_SCHEMA: NodeSchema = NodeSchema {
    id: "imageflow.watermark_overlay",
    label: "Watermark Overlay",
    description: "Composite a decoded watermark image onto the canvas",
    group: zennode::NodeGroup::Other,
    role: zennode::NodeRole::Filter,
    params: &[],
    tags: &["watermark", "overlay", "composite"],
    inputs: &[],
    coalesce: None,
    format: zennode::FormatHint {
        preferred: zennode::PixelFormatPreference::Srgb8,
        alpha: zennode::AlphaHandling::Process,
        changes_dimensions: false,
        is_neighborhood: false,
    },
    version: 1,
    compat_version: 1,
    json_key: "",
    deny_unknown_fields: false,
};

/// Pre-decoded watermark image data + placement parameters.
///
/// Created during `execute_steps` pre-expansion, carried through translation
/// as a NodeInstance, then consumed by `WatermarkConverter` to produce
/// `NodeOp::Materialize`.
#[derive(Clone)]
pub struct WatermarkOverlayNode {
    /// Decoded RGBA8 pixel data of the watermark image.
    pub pixels: Vec<u8>,
    /// Watermark image width (decoded).
    pub width: u32,
    /// Watermark image height (decoded).
    pub height: u32,
    /// Bounding box specification (how to compute position on canvas).
    pub fit_box: Option<WatermarkConstraintBox>,
    /// How the watermark fits within the box.
    pub fit_mode: Option<WatermarkConstraintMode>,
    /// Gravity for positioning within the box.
    pub gravity: Option<ConstraintGravity>,
    /// Minimum canvas width to apply watermark.
    pub min_canvas_width: Option<u32>,
    /// Minimum canvas height to apply watermark.
    pub min_canvas_height: Option<u32>,
    /// Opacity (0.0 = invisible, 1.0 = full).
    pub opacity: f32,
}

impl NodeInstance for WatermarkOverlayNode {
    fn schema(&self) -> &'static NodeSchema {
        &OVERLAY_SCHEMA
    }
    fn to_params(&self) -> ParamMap {
        ParamMap::new()
    }
    fn get_param(&self, _name: &str) -> Option<ParamValue> {
        None
    }
    fn set_param(&mut self, _name: &str, _value: ParamValue) -> bool {
        false
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn clone_boxed(&self) -> Box<dyn NodeInstance> {
        Box::new(self.clone())
    }
}

// ─── Exact overlay (graph-mode composites: DrawImageExact / CopyRectToCanvas) ───

static EXACT_OVERLAY_SCHEMA: NodeSchema = NodeSchema {
    id: "imageflow.exact_overlay",
    label: "Exact Overlay (graph compositing)",
    description: "Draw a pre-materialized image at an exact position (graph input-edge resolved)",
    group: zennode::NodeGroup::Composite,
    role: zennode::NodeRole::Composite,
    params: &[],
    tags: &["composite", "imageflow", "graph"],
    coalesce: None,
    format: zennode::FormatHint {
        preferred: zennode::PixelFormatPreference::Srgb8,
        alpha: zennode::AlphaHandling::Process,
        changes_dimensions: false,
        is_neighborhood: false,
    },
    version: 1,
    compat_version: 1,
    json_key: "",
    deny_unknown_fields: false,
    inputs: &[],
};

/// A resolved graph `input` edge: the subtree's materialized RGBA8 pixels
/// plus exact placement on the canvas chain.
///
/// Carries the semantics of `DrawImageExact` (resize to `target_w`×`target_h`,
/// then compose or overwrite at (`x`,`y`)) and `CopyRectToCanvas` (pre-cropped
/// pixels, no resize, overwrite at (`x`,`y`)).
#[derive(Clone)]
pub struct ExactOverlayNode {
    /// RGBA8 pixels of the resolved input subtree (tightly packed).
    pub pixels: Vec<u8>,
    /// Pixel width of `pixels`.
    pub width: u32,
    /// Pixel height of `pixels`.
    pub height: u32,
    /// Destination X on the canvas.
    pub x: u32,
    /// Destination Y on the canvas.
    pub y: u32,
    /// Resize the overlay to this width before drawing. None = native width.
    pub target_w: Option<u32>,
    /// Resize the overlay to this height before drawing. None = native height.
    pub target_h: Option<u32>,
    /// `true` = overwrite pixels (imageflow `CompositingMode::Overwrite` /
    /// CopyRectToCanvas). `false` = Porter-Duff source-over in linear space.
    pub overwrite: bool,
}

impl NodeInstance for ExactOverlayNode {
    fn schema(&self) -> &'static NodeSchema {
        &EXACT_OVERLAY_SCHEMA
    }
    fn to_params(&self) -> ParamMap {
        ParamMap::new()
    }
    fn get_param(&self, _name: &str) -> Option<ParamValue> {
        None
    }
    fn set_param(&mut self, _name: &str, _value: ParamValue) -> bool {
        false
    }
    fn as_any(&self) -> &dyn Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }
    fn clone_boxed(&self) -> Box<dyn NodeInstance> {
        Box::new(self.clone())
    }
}

/// Create a `NodeOp::Materialize` that draws an [`ExactOverlayNode`].
fn make_exact_overlay_materialize(overlay: ExactOverlayNode) -> NodeOp {
    NodeOp::Materialize {
        label: "exact_overlay",
        transform: Box::new(
            move |data: &mut Vec<u8>, w: &mut u32, h: &mut u32, fmt: &mut crate::PixelFormat| {
                let canvas_w = *w;
                let canvas_h = *h;
                let target_w = overlay.target_w.unwrap_or(overlay.width);
                let target_h = overlay.target_h.unwrap_or(overlay.height);
                if target_w == 0 || target_h == 0 {
                    return;
                }

                let resized: alloc::borrow::Cow<'_, [u8]> =
                    if target_w == overlay.width && target_h == overlay.height {
                        alloc::borrow::Cow::Borrowed(&overlay.pixels)
                    } else {
                        alloc::borrow::Cow::Owned(resize_rgba8(
                            &overlay.pixels,
                            overlay.width,
                            overlay.height,
                            target_w,
                            target_h,
                        ))
                    };

                let bpp = fmt.layout().bytes_per_pixel();
                let canvas_stride = crate::format::aligned_stride(fmt, canvas_w);
                let ov_stride = target_w as usize * 4;

                for oy in 0..target_h {
                    let cy = overlay.y as i64 + oy as i64;
                    if cy < 0 || cy >= canvas_h as i64 {
                        continue;
                    }
                    for ox in 0..target_w {
                        let cx = overlay.x as i64 + ox as i64;
                        if cx < 0 || cx >= canvas_w as i64 {
                            continue;
                        }
                        let ov_off = oy as usize * ov_stride + ox as usize * 4;
                        let canvas_off = cy as usize * canvas_stride + cx as usize * bpp;
                        if ov_off + 4 > resized.len() || canvas_off + bpp > data.len() {
                            continue;
                        }

                        if overlay.overwrite {
                            // Straight pixel copy (imageflow Overwrite): no
                            // blending, alpha replaced where the format has it.
                            let n = bpp.min(4);
                            data[canvas_off..canvas_off + n]
                                .copy_from_slice(&resized[ov_off..ov_off + n]);
                            continue;
                        }

                        // Porter-Duff source-over in linear space (matches the
                        // watermark path and imageflow v2 compositing).
                        let sa = resized[ov_off + 3] as f32 / 255.0;
                        let sr_lin = srgb_to_linear(resized[ov_off]) * sa;
                        let sg_lin = srgb_to_linear(resized[ov_off + 1]) * sa;
                        let sb_lin = srgb_to_linear(resized[ov_off + 2]) * sa;

                        let da = if bpp >= 4 {
                            data[canvas_off + 3] as f32 / 255.0
                        } else {
                            1.0
                        };
                        let dest_coeff = (1.0 - sa) * da;
                        let dr_lin = srgb_to_linear(data[canvas_off]) * dest_coeff;
                        let dg_lin = srgb_to_linear(data[canvas_off + 1]) * dest_coeff;
                        let db_lin = srgb_to_linear(data[canvas_off + 2]) * dest_coeff;

                        let out_a = sa + dest_coeff;
                        if out_a > 0.0 {
                            data[canvas_off] = linear_to_srgb((sr_lin + dr_lin) / out_a);
                            data[canvas_off + 1] = linear_to_srgb((sg_lin + dg_lin) / out_a);
                            data[canvas_off + 2] = linear_to_srgb((sb_lin + db_lin) / out_a);
                        } else {
                            data[canvas_off] = 0;
                            data[canvas_off + 1] = 0;
                            data[canvas_off + 2] = 0;
                        }
                        if bpp >= 4 {
                            data[canvas_off + 3] = (out_a * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                        }
                    }
                }
            },
        ),
    }
}

// ─── NodeConverter ───

/// Converter for `imageflow.watermark_red_dot`, `imageflow.watermark_overlay`,
/// and `imageflow.exact_overlay`.
pub struct WatermarkConverter;

impl NodeConverter for WatermarkConverter {
    fn can_convert(&self, schema_id: &str) -> bool {
        schema_id == "imageflow.watermark_red_dot"
            || schema_id == "imageflow.watermark_overlay"
            || schema_id == "imageflow.exact_overlay"
    }

    fn convert(&self, node: &dyn NodeInstance) -> crate::PipeResult<NodeOp> {
        let schema_id = node.schema().id;
        match schema_id {
            "imageflow.watermark_red_dot" => Ok(make_red_dot_materialize()),
            "imageflow.watermark_overlay" => {
                let overlay = node
                    .as_any()
                    .downcast_ref::<WatermarkOverlayNode>()
                    .ok_or_else(|| {
                        PipeError::Op("watermark overlay: wrong NodeInstance type".into())
                    })?;
                Ok(make_watermark_materialize(overlay.clone()))
            }
            "imageflow.exact_overlay" => {
                let overlay = node
                    .as_any()
                    .downcast_ref::<ExactOverlayNode>()
                    .ok_or_else(|| {
                        PipeError::Op("exact overlay: wrong NodeInstance type".into())
                    })?;
                Ok(make_exact_overlay_materialize(overlay.clone()))
            }
            _ => Err(at!(PipeError::Op(format!(
                "WatermarkConverter: unknown schema '{schema_id}'"
            )))),
        }
    }

    fn convert_group(&self, nodes: &[&dyn NodeInstance]) -> crate::PipeResult<NodeOp> {
        if let Some(node) = nodes.first() {
            self.convert(*node)
        } else {
            Err(at!(PipeError::Op("empty watermark group".into())))
        }
    }
}

// ─── Red dot Materialize ───

/// Create a `NodeOp::Materialize` that draws a 3x3 red rectangle at the
/// bottom-right corner of the image.
fn make_red_dot_materialize() -> NodeOp {
    NodeOp::Materialize {
        label: "red_dot",
        transform: Box::new(
            move |data: &mut Vec<u8>, w: &mut u32, h: &mut u32, fmt: &mut crate::PixelFormat| {
                let iw = *w;
                let ih = *h;
                if iw < 3 || ih < 3 {
                    return; // Canvas too small for the dot.
                }
                let bpp = fmt.layout().bytes_per_pixel();
                let stride = crate::format::aligned_stride(fmt, iw);

                // Red color: RGBA = (255, 0, 0, 255)
                let red: [u8; 4] = [255, 0, 0, 255];

                for dy in 0..3u32 {
                    for dx in 0..3u32 {
                        let x = (iw - 3 + dx) as usize;
                        let y = (ih - 3 + dy) as usize;
                        let off = y * stride + x * bpp;
                        if off + bpp <= data.len() {
                            // Write as many bytes as the format has per pixel.
                            let n = bpp.min(4);
                            data[off..off + n].copy_from_slice(&red[..n]);
                        }
                    }
                }
            },
        ),
    }
}

// ─── Watermark overlay Materialize ───

/// Create a `NodeOp::Materialize` that composites the watermark image onto
/// the canvas at the computed position with opacity.
///
/// Uses `crate::watermark::WatermarkLayout` for geometry (bounding box,
/// sizing, gravity) and keeps the pixel compositing inline.
fn make_watermark_materialize(overlay: WatermarkOverlayNode) -> NodeOp {
    NodeOp::Materialize {
        label: "watermark_overlay",
        transform: Box::new(
            move |data: &mut Vec<u8>, w: &mut u32, h: &mut u32, fmt: &mut crate::PixelFormat| {
                let canvas_w = *w;
                let canvas_h = *h;

                // Use WatermarkLayout for geometry resolution.
                let layout = to_watermark_layout(&overlay, canvas_w, canvas_h);
                let Some(placement) = layout.resolve(canvas_w, canvas_h) else {
                    return; // Canvas too small or invalid box.
                };

                let target_w = placement.width;
                let target_h = placement.height;
                let place_x = placement.x;
                let place_y = placement.y;

                // Resize the watermark to target dimensions.
                let resized = resize_rgba8(
                    &overlay.pixels,
                    overlay.width,
                    overlay.height,
                    target_w,
                    target_h,
                );

                // Composite the watermark onto the canvas.
                let bpp = fmt.layout().bytes_per_pixel();
                let canvas_stride = crate::format::aligned_stride(fmt, canvas_w);
                let wm_stride = target_w as usize * 4; // Watermark is always RGBA8.
                let opacity = overlay.opacity;

                for wy in 0..target_h {
                    let cy = place_y + wy as i32;
                    if cy < 0 || cy >= canvas_h as i32 {
                        continue;
                    }
                    for wx in 0..target_w {
                        let cx = place_x + wx as i32;
                        if cx < 0 || cx >= canvas_w as i32 {
                            continue;
                        }
                        let wm_off = wy as usize * wm_stride + wx as usize * 4;
                        let canvas_off = cy as usize * canvas_stride + cx as usize * bpp;

                        if wm_off + 4 > resized.len() || canvas_off + bpp > data.len() {
                            continue;
                        }

                        // Source pixel (RGBA8 from watermark) → linear.
                        let sa = resized[wm_off + 3] as f32 / 255.0 * opacity;
                        let sr_lin = srgb_to_linear(resized[wm_off]) * sa; // premultiply
                        let sg_lin = srgb_to_linear(resized[wm_off + 1]) * sa;
                        let sb_lin = srgb_to_linear(resized[wm_off + 2]) * sa;

                        // Dest pixel (from canvas) → linear.
                        let da = if bpp >= 4 {
                            data[canvas_off + 3] as f32 / 255.0
                        } else {
                            1.0
                        };
                        let dest_coeff = (1.0 - sa) * da;
                        let dr_lin = srgb_to_linear(data[canvas_off]) * dest_coeff;
                        let dg_lin = srgb_to_linear(data[canvas_off + 1]) * dest_coeff;
                        let db_lin = srgb_to_linear(data[canvas_off + 2]) * dest_coeff;

                        // Porter-Duff source-over in linear space (matches v2).
                        let out_a = sa + dest_coeff;
                        if out_a > 0.0 {
                            data[canvas_off] = linear_to_srgb((sr_lin + dr_lin) / out_a);
                            data[canvas_off + 1] = linear_to_srgb((sg_lin + dg_lin) / out_a);
                            data[canvas_off + 2] = linear_to_srgb((sb_lin + db_lin) / out_a);
                        } else {
                            data[canvas_off] = 0;
                            data[canvas_off + 1] = 0;
                            data[canvas_off + 2] = 0;
                        }
                        if bpp >= 4 {
                            data[canvas_off + 3] = (out_a * 255.0 + 0.5).clamp(0.0, 255.0) as u8;
                        }
                    }
                }
            },
        ),
    }
}

// ─── V2 type → WatermarkLayout adapter ───

/// Convert a WatermarkOverlayNode's constraints to a zenpipe WatermarkLayout.
fn to_watermark_layout(
    overlay: &WatermarkOverlayNode,
    _canvas_w: u32,
    _canvas_h: u32,
) -> crate::watermark::WatermarkLayout {
    use crate::watermark::{FitBox, FitMode, Gravity, WatermarkLayout};

    let fit_box = match overlay.fit_box.as_ref() {
        None => FitBox::FullCanvas,
        Some(WatermarkConstraintBox::ImageMargins {
            left,
            top,
            right,
            bottom,
        })
        | Some(WatermarkConstraintBox::CanvasMargins {
            left,
            top,
            right,
            bottom,
        }) => FitBox::Margins {
            left: *left,
            top: *top,
            right: *right,
            bottom: *bottom,
        },
        Some(WatermarkConstraintBox::ImagePercentage { x1, y1, x2, y2 })
        | Some(WatermarkConstraintBox::CanvasPercentage { x1, y1, x2, y2 }) => FitBox::Percentage {
            x1: *x1,
            y1: *y1,
            x2: *x2,
            y2: *y2,
        },
    };

    let fit_mode = match overlay.fit_mode {
        None | Some(WatermarkConstraintMode::Within) => FitMode::Within,
        Some(WatermarkConstraintMode::Distort) => FitMode::Distort,
        Some(WatermarkConstraintMode::Fit) => FitMode::Fit,
        Some(WatermarkConstraintMode::FitCrop) => FitMode::FitCrop,
        Some(WatermarkConstraintMode::WithinCrop) => FitMode::WithinCrop,
    };

    let gravity = match overlay.gravity.as_ref() {
        None | Some(ConstraintGravity::Center) => Gravity::Center,
        Some(ConstraintGravity::Percentage { x, y }) => Gravity::Percentage(*x, *y),
    };

    WatermarkLayout {
        wm_width: overlay.width,
        wm_height: overlay.height,
        fit_box,
        fit_mode,
        gravity,
        min_canvas_width: overlay.min_canvas_width,
        min_canvas_height: overlay.min_canvas_height,
    }
}

// ─── Watermark image resize ───

/// Resize RGBA8 pixel data using zenresize (Robidoux filter, linear-light).
///
/// Uses the same high-quality resampling pipeline as the main resize path,
/// ensuring watermark quality matches v2 output.
fn resize_rgba8(src: &[u8], src_w: u32, src_h: u32, dst_w: u32, dst_h: u32) -> Vec<u8> {
    if src_w == dst_w && src_h == dst_h {
        return src.to_vec();
    }

    let config = zenresize::ResizeConfig::builder(src_w, src_h, dst_w, dst_h)
        .filter(zenresize::Filter::Robidoux)
        .format(zenresize::PixelFormat::RGBA8_SRGB)
        .build();

    zenresize::Resizer::new(&config).resize_u8(src)
}

// ─── Pre-expansion: decode watermark from io_buffers ───

/// Decode a watermark image from `io_buffers` and return a `WatermarkOverlayNode`.
///
/// Decodes to full frame, converts to RGBA8 sRGB, and stores as raw pixel data.
pub fn decode_watermark(
    wm: &Watermark,
    io_buffers: &HashMap<i32, Vec<u8>>,
) -> Result<WatermarkOverlayNode, ZenError> {
    let input_data = io_buffers
        .get(&wm.io_id)
        .ok_or_else(|| ZenError::Io(format!("no input buffer for watermark io_id {}", wm.io_id)))?;

    // Decode the watermark image to full frame.
    let registry = zencodecs::AllowedFormats::all();
    let decoded = zencodecs::decode_full_frame(input_data, &registry)
        .map_err(|e| ZenError::Codec(format!("watermark decode: {e}")))?;

    let w = decoded.width();
    let h = decoded.height();
    let descriptor = decoded.pixel_format().clone();
    let raw_bytes = decoded
        .into_buffer()
        .into_vec::<u8>()
        .map_err(|e| ZenError::Codec(format!("watermark buffer: {e}")))?;

    // Convert to RGBA8 sRGB using zenpipe's format conversion.
    let target_format = crate::format::RGBA8_SRGB;
    let pixels = if descriptor == target_format {
        raw_bytes
    } else {
        // Use MaterializedSource + RowConverterOp to get RGBA8.
        let source: Box<dyn crate::Source> = Box::new(
            crate::sources::MaterializedSource::from_data(raw_bytes, w, h, descriptor),
        );
        let src_format = source.format();
        let converter = crate::ops::RowConverterOp::new(src_format.clone(), target_format.clone())
            .ok_or_else(|| {
                ZenError::Codec(format!(
                    "watermark pixel format conversion not supported: {src_format:?} -> {target_format:?}"
                ))
            })?;
        let transform =
            crate::sources::TransformSource::new(source).push_boxed(Box::new(converter));
        let mat_source: Box<dyn crate::Source> = Box::new(transform);
        let mat =
            crate::sources::MaterializedSource::from_source(mat_source).map_err(ZenError::from)?;
        mat.data().to_vec()
    };

    Ok(WatermarkOverlayNode {
        pixels,
        width: w,
        height: h,
        fit_box: wm.fit_box,
        fit_mode: wm.fit_mode,
        gravity: wm.gravity,
        min_canvas_width: wm.min_canvas_width,
        min_canvas_height: wm.min_canvas_height,
        opacity: wm.opacity.unwrap_or(1.0).clamp(0.0, 1.0),
    })
}

// ─── sRGB ↔ linear conversion ───

/// Convert an sRGB byte value to linear float (IEC 61966-2-1).
fn srgb_to_linear(b: u8) -> f32 {
    let s = b as f32 / 255.0;
    if s <= 0.04045 {
        s / 12.92
    } else {
        ((s + 0.055) / 1.055).powf(2.4)
    }
}

/// Convert a linear float to sRGB byte (IEC 61966-2-1).
fn linear_to_srgb(l: f32) -> u8 {
    let s = if l <= 0.0031308 {
        l * 12.92
    } else {
        1.055 * l.powf(1.0 / 2.4) - 0.055
    };
    (s * 255.0 + 0.5).clamp(0.0, 255.0) as u8
}
