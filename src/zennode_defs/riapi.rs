use super::*;

// ═══════════════════════════════════════════════════════════════════════
//  RIAPI ADAPTERS — multi-value keys that produce different node types
// ═══════════════════════════════════════════════════════════════════════
//
// These implement NodeDef manually because the #[derive(Node)] macro
// can't handle keys that map to multiple different node structs
// (e.g., `flip=h` → FlipH, `flip=v` → FlipV, `flip=both` → both).

use zennode::{KvPairs, NodeDef, NodeError, NodeInstance, ParamMap};

/// RIAPI `flip` key → [`PostFlip`] node (post-resize flip, applied last).
///
/// Values: `h`/`x` (horizontal), `v`/`y` (vertical), `both`/`xy`, `none`.
/// The pre-crop source flip (`sflip`) is handled by [`SFLIP_RIAPI_DEF`],
/// which emits plain FlipH/FlipV nodes that sort into the source phase.
static FLIP_RIAPI_SCHEMA: NodeSchema = NodeSchema {
    id: "zenpipe.riapi.flip",
    label: "Flip (RIAPI)",
    description: "Flip image horizontally and/or vertically via querystring",
    group: zennode::NodeGroup::Geometry,
    role: zennode::NodeRole::Orient,
    params: &[],
    tags: &["flip", "riapi", "adapter"],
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

pub struct FlipRiapiDef;
pub static FLIP_RIAPI_DEF: FlipRiapiDef = FlipRiapiDef;

impl NodeDef for FlipRiapiDef {
    fn schema(&self) -> &'static NodeSchema {
        &FLIP_RIAPI_SCHEMA
    }

    fn create(&self, _params: &ParamMap) -> core::result::Result<Box<dyn NodeInstance>, NodeError> {
        Err(NodeError::Other("use from_kv() for RIAPI flip".into()))
    }

    fn from_kv(
        &self,
        kv: &mut KvPairs,
    ) -> core::result::Result<Option<Box<dyn NodeInstance>>, NodeError> {
        let consumer = "zenpipe.riapi.flip";
        let val = kv.take_owned("flip", consumer);

        let Some(val) = val else {
            return Ok(None);
        };

        match parse_flip_value(&val) {
            Some((h, v)) if h || v => Ok(Some(Box::new(PostFlip {
                horizontal: h,
                vertical: v,
            }))),
            Some(_) => Ok(None), // "none"
            None => {
                kv.warn(
                    "flip",
                    zennode::kv::KvWarningKind::InvalidValue,
                    alloc::format!("unknown flip value '{val}', expected h/v/both/none"),
                );
                Ok(None)
            }
        }
    }
}

/// Parse a RIAPI flip value into (horizontal, vertical). `None` = invalid.
fn parse_flip_value(val: &str) -> Option<(bool, bool)> {
    match val.to_ascii_lowercase().as_str() {
        "h" | "x" => Some((true, false)),
        "v" | "y" => Some((false, true)),
        "both" | "xy" | "hv" => Some((true, true)),
        "none" | "" => Some((false, false)),
        _ => None,
    }
}

/// Parse a RIAPI rotate value: degrees snapped to the nearest multiple of 90.
/// Returns 0/90/180/270; warns when snapping changed the requested angle.
fn parse_rotate_degrees(kv: &mut KvPairs, key: &str, val: &str) -> i32 {
    let degrees = val.parse::<f32>().unwrap_or_else(|_| {
        kv.warn(
            key,
            zennode::kv::KvWarningKind::InvalidValue,
            alloc::format!("cannot parse '{val}' as degrees"),
        );
        0.0
    });
    let normalized = ((degrees % 360.0 + 360.0) % 360.0).round() as i32;
    let snapped = (((normalized + 45) / 90) * 90) % 360;
    if (normalized % 90) != 0 {
        kv.warn(
            key,
            zennode::kv::KvWarningKind::InvalidValue,
            alloc::format!("{key}={val} is not a multiple of 90; snapping to {snapped}"),
        );
    }
    snapped
}

/// Construct the source-phase rotate node for a snapped angle, if any.
fn source_rotate_node(snapped: i32) -> Option<Box<dyn NodeInstance>> {
    match snapped {
        90 => Some(Box::new(Rotate90 {})),
        180 => Some(Box::new(Rotate180 {})),
        270 => Some(Box::new(Rotate270 {})),
        _ => None,
    }
}

/// RIAPI `rotate` key → Rotate90 / Rotate180 / Rotate270 nodes.
///
/// Values: `90`, `180`, `270`, `360`/`0` (no-op).
static ROTATE_RIAPI_SCHEMA: NodeSchema = NodeSchema {
    id: "zenpipe.riapi.rotate",
    label: "Rotate (RIAPI)",
    description: "Rotate image by 90/180/270 degrees via querystring",
    group: zennode::NodeGroup::Geometry,
    role: zennode::NodeRole::Orient,
    params: &[],
    tags: &["rotate", "riapi", "adapter"],
    coalesce: None,
    format: zennode::FormatHint {
        preferred: zennode::PixelFormatPreference::Srgb8,
        alpha: zennode::AlphaHandling::Process,
        changes_dimensions: true,
        is_neighborhood: false,
    },
    version: 1,
    compat_version: 1,
    json_key: "",
    deny_unknown_fields: false,
    inputs: &[],
};

pub struct RotateRiapiDef;
pub static ROTATE_RIAPI_DEF: RotateRiapiDef = RotateRiapiDef;

impl NodeDef for RotateRiapiDef {
    fn schema(&self) -> &'static NodeSchema {
        &ROTATE_RIAPI_SCHEMA
    }

    fn create(&self, _params: &ParamMap) -> core::result::Result<Box<dyn NodeInstance>, NodeError> {
        Err(NodeError::Other("use from_kv() for RIAPI rotate".into()))
    }

    fn from_kv(
        &self,
        kv: &mut KvPairs,
    ) -> core::result::Result<Option<Box<dyn NodeInstance>>, NodeError> {
        let consumer = "zenpipe.riapi.rotate";
        let val = kv.take_owned("rotate", consumer);

        let Some(val) = val else {
            return Ok(None);
        };

        // RIAPI `rotate` is a POST-resize rotation (applied after filters and
        // padding, unlike `srotate`). Emits the dedicated PostRotate node so
        // riapi_order can place it at the end of the pipeline.
        match parse_rotate_degrees(kv, "rotate", &val) {
            0 => Ok(None),
            snapped => Ok(Some(Box::new(PostRotate { degrees: snapped }))),
        }
    }
}

/// RIAPI `autorotate` key → Orient node with EXIF auto-orientation.
///
/// `autorotate=true` means "apply EXIF orientation tag". The actual
/// EXIF value is read at decode time, not from the querystring.
/// We emit Orient with orientation=0 as a sentinel meaning "auto".
static AUTOROTATE_RIAPI_SCHEMA: NodeSchema = NodeSchema {
    id: "zenpipe.riapi.autorotate",
    label: "Auto-Rotate (RIAPI)",
    description: "Apply EXIF orientation correction via querystring",
    group: zennode::NodeGroup::Geometry,
    role: zennode::NodeRole::Orient,
    params: &[],
    tags: &["autorotate", "exif", "riapi", "adapter"],
    coalesce: None,
    format: zennode::FormatHint {
        preferred: zennode::PixelFormatPreference::Srgb8,
        alpha: zennode::AlphaHandling::Process,
        changes_dimensions: true,
        is_neighborhood: false,
    },
    version: 1,
    compat_version: 1,
    json_key: "",
    deny_unknown_fields: false,
    inputs: &[],
};

pub struct AutorotateRiapiDef;
pub static AUTOROTATE_RIAPI_DEF: AutorotateRiapiDef = AutorotateRiapiDef;

impl NodeDef for AutorotateRiapiDef {
    fn schema(&self) -> &'static NodeSchema {
        &AUTOROTATE_RIAPI_SCHEMA
    }

    fn create(&self, _params: &ParamMap) -> core::result::Result<Box<dyn NodeInstance>, NodeError> {
        Err(NodeError::Other(
            "use from_kv() for RIAPI autorotate".into(),
        ))
    }

    fn from_kv(
        &self,
        kv: &mut KvPairs,
    ) -> core::result::Result<Option<Box<dyn NodeInstance>>, NodeError> {
        let consumer = "zenpipe.riapi.autorotate";
        let val = kv.take_bool("autorotate", consumer);

        match val {
            Some(true) => {
                // orientation=0 is a sentinel for "use EXIF orientation at decode time"
                Ok(Some(Box::new(Orient { orientation: 0 })))
            }
            Some(false) | None => Ok(None),
        }
    }
}

/// RIAPI `autodeskew` key → [`AutoDeskew`] node (zenpipe#27).
///
/// `autodeskew=true|1|yes|on` straightens with the default 10° budget; a
/// number above 1 (`autodeskew=7`) sets the budget in degrees (≤ 45);
/// `false|0|no|off` disables. Mode and detector keep the node defaults
/// (`inscribed`, `projection`).
static AUTODESKEW_RIAPI_SCHEMA: NodeSchema = NodeSchema {
    id: "zenpipe.riapi.autodeskew",
    label: "Auto-Deskew (RIAPI)",
    description: "Content-adaptive straightening via querystring",
    group: zennode::NodeGroup::Geometry,
    role: zennode::NodeRole::Orient,
    params: &[],
    tags: &["autodeskew", "deskew", "riapi", "adapter"],
    coalesce: None,
    format: zennode::FormatHint {
        preferred: zennode::PixelFormatPreference::Srgb8,
        alpha: zennode::AlphaHandling::Process,
        changes_dimensions: true,
        is_neighborhood: false,
    },
    version: 1,
    compat_version: 1,
    json_key: "",
    deny_unknown_fields: false,
    inputs: &[],
};

pub struct AutodeskewRiapiDef;
pub static AUTODESKEW_RIAPI_DEF: AutodeskewRiapiDef = AutodeskewRiapiDef;

impl NodeDef for AutodeskewRiapiDef {
    fn schema(&self) -> &'static NodeSchema {
        &AUTODESKEW_RIAPI_SCHEMA
    }

    fn create(&self, _params: &ParamMap) -> core::result::Result<Box<dyn NodeInstance>, NodeError> {
        Err(NodeError::Other(
            "use from_kv() for RIAPI autodeskew".into(),
        ))
    }

    fn from_kv(
        &self,
        kv: &mut KvPairs,
    ) -> core::result::Result<Option<Box<dyn NodeInstance>>, NodeError> {
        let consumer = "zenpipe.riapi.autodeskew";
        let Some(val) = kv.take_owned("autodeskew", consumer) else {
            return Ok(None);
        };
        let lowered = val.trim().to_ascii_lowercase();
        let max_angle = match lowered.as_str() {
            "" | "true" | "1" | "yes" | "on" => 10.0,
            "false" | "0" | "no" | "off" => return Ok(None),
            other => match other.parse::<f32>() {
                Ok(d) if d > 1.0 && d <= 45.0 => d,
                _ => {
                    kv.warn(
                        "autodeskew",
                        zennode::kv::KvWarningKind::InvalidValue,
                        alloc::format!(
                            "expected true/false or a max angle in degrees (1, 45], got '{val}'"
                        ),
                    );
                    return Ok(None);
                }
            },
        };
        Ok(Some(Box::new(AutoDeskew {
            max_angle,
            mode: "inscribed".into(),
            method: "projection".into(),
        })))
    }
}

/// RIAPI `frame` / `page` key → frame selection hint for the decoder.
///
/// Produces an Orient node with a special sentinel, or a dedicated
/// FrameSelect node if one is defined. For now, we store it as a
/// Decode-phase hint.
static FRAME_RIAPI_SCHEMA: NodeSchema = NodeSchema {
    id: "zenpipe.riapi.frame",
    label: "Frame Select (RIAPI)",
    description: "Select a specific frame from animated/multi-page images",
    group: zennode::NodeGroup::Decode,
    role: zennode::NodeRole::Decode,
    params: &[],
    tags: &["frame", "page", "animation", "riapi", "adapter"],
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

/// Frame selection node — carries the frame index for the decoder.
#[derive(Clone)]
pub struct FrameSelect {
    pub frame: u32,
}

impl NodeInstance for FrameSelect {
    fn schema(&self) -> &'static NodeSchema {
        &FRAME_RIAPI_SCHEMA
    }
    fn to_params(&self) -> ParamMap {
        let mut m = ParamMap::new();
        m.insert("frame".into(), zennode::ParamValue::U32(self.frame));
        m
    }
    fn get_param(&self, name: &str) -> Option<zennode::ParamValue> {
        match name {
            "frame" => Some(zennode::ParamValue::U32(self.frame)),
            _ => None,
        }
    }
    fn set_param(&mut self, name: &str, value: zennode::ParamValue) -> bool {
        match name {
            "frame" => {
                if let Some(v) = value.as_u32() {
                    self.frame = v;
                    true
                } else {
                    false
                }
            }
            _ => false,
        }
    }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn core::any::Any {
        self
    }
    fn clone_boxed(&self) -> Box<dyn NodeInstance> {
        Box::new(self.clone())
    }
}

pub struct FrameRiapiDef;
pub static FRAME_RIAPI_DEF: FrameRiapiDef = FrameRiapiDef;

impl NodeDef for FrameRiapiDef {
    fn schema(&self) -> &'static NodeSchema {
        &FRAME_RIAPI_SCHEMA
    }

    fn create(&self, params: &ParamMap) -> core::result::Result<Box<dyn NodeInstance>, NodeError> {
        let frame = params.get("frame").and_then(|v| v.as_u32()).unwrap_or(0);
        Ok(Box::new(FrameSelect { frame }))
    }

    fn from_kv(
        &self,
        kv: &mut KvPairs,
    ) -> core::result::Result<Option<Box<dyn NodeInstance>>, NodeError> {
        let consumer = "zenpipe.riapi.frame";
        let frame = kv
            .take_u32("frame", consumer)
            .or_else(|| kv.take_u32("page", consumer));

        match frame {
            Some(f) => Ok(Some(Box::new(FrameSelect { frame: f }))),
            None => Ok(None),
        }
    }
}

/// RIAPI `crop` / `c` keys → CropPercent node.
///
/// `crop=x1,y1,x2,y2` — four comma-separated coordinates, interpreted
/// in units defined by `cropxunits` / `cropyunits` (default 100).
/// `c=x1,y1,x2,y2` — strict alias that auto-sets units to 100.
///
/// Coordinates are edge-based: (x1,y1) = top-left, (x2,y2) = bottom-right.
/// Converted to CropPercent (origin + size as fractions of source).
static CROP_RIAPI_SCHEMA: NodeSchema = NodeSchema {
    id: "zenpipe.riapi.crop",
    label: "Crop (RIAPI)",
    description: "Crop image to rectangle via querystring coordinates",
    group: zennode::NodeGroup::Geometry,
    role: zennode::NodeRole::Orient,
    params: &[],
    tags: &["crop", "riapi", "adapter"],
    coalesce: None,
    format: zennode::FormatHint {
        preferred: zennode::PixelFormatPreference::Srgb8,
        alpha: zennode::AlphaHandling::Process,
        changes_dimensions: true,
        is_neighborhood: false,
    },
    version: 1,
    compat_version: 1,
    json_key: "",
    deny_unknown_fields: false,
    inputs: &[],
};

pub struct CropRiapiDef;
pub static CROP_RIAPI_DEF: CropRiapiDef = CropRiapiDef;

impl NodeDef for CropRiapiDef {
    fn schema(&self) -> &'static NodeSchema {
        &CROP_RIAPI_SCHEMA
    }

    fn create(&self, _params: &ParamMap) -> core::result::Result<Box<dyn NodeInstance>, NodeError> {
        Err(NodeError::Other("use from_kv() for RIAPI crop".into()))
    }

    fn from_kv(
        &self,
        kv: &mut KvPairs,
    ) -> core::result::Result<Option<Box<dyn NodeInstance>>, NodeError> {
        let consumer = "zenpipe.riapi.crop";

        // Try `c` first (strict format, auto-sets units to 100), then `crop`.
        let (val, force_100) = if let Some(v) = kv.take_owned("c", consumer) {
            (v, true)
        } else if let Some(v) = kv.take_owned("crop", consumer) {
            (v, false)
        } else {
            return Ok(None);
        };

        // Parse "x1,y1,x2,y2" — four comma-separated floats.
        let parts: Vec<&str> = val.split(',').collect();
        if parts.len() != 4 {
            kv.warn(
                "crop",
                zennode::kv::KvWarningKind::InvalidValue,
                alloc::format!(
                    "crop requires 4 comma-separated values, got {}",
                    parts.len()
                ),
            );
            return Ok(None);
        }

        let parse_f = |s: &str, idx: usize| -> core::result::Result<f32, NodeError> {
            s.trim().parse::<f32>().map_err(|_| {
                NodeError::Other(alloc::format!(
                    "cannot parse crop coordinate[{idx}] '{s}' as f32"
                ))
            })
        };

        let x1 = parse_f(parts[0], 0)?;
        let y1 = parse_f(parts[1], 1)?;
        let x2 = parse_f(parts[2], 2)?;
        let y2 = parse_f(parts[3], 3)?;

        // Read coordinate units. `c` always uses 100 (percent).
        //
        // RIAPI semantics (matching imageflow_riapi layout.rs:729-775):
        // units of 0 or absent mean SOURCE PIXELS — the coordinate space is
        // the image dimensions, which are unknown at parse time. So the raw
        // coordinates + units are carried in a RiapiCrop node and resolved
        // at the geometry bridge, where source dimensions exist. That is
        // also where negative (bottom-right-relative) coordinates, clamping,
        // and inverted-rect reset are applied.
        let cropxunits = if force_100 {
            // Consume but ignore if present.
            let _ = kv.take_f32("cropxunits", consumer);
            100.0
        } else {
            kv.take_f32("cropxunits", consumer).unwrap_or(0.0)
        };
        let cropyunits = if force_100 {
            let _ = kv.take_f32("cropyunits", consumer);
            100.0
        } else {
            kv.take_f32("cropyunits", consumer).unwrap_or(0.0)
        };

        if !cropxunits.is_finite()
            || !cropyunits.is_finite()
            || cropxunits < 0.0
            || cropyunits < 0.0
        {
            kv.warn(
                "crop",
                zennode::kv::KvWarningKind::InvalidValue,
                "cropxunits and cropyunits must be finite and non-negative",
            );
            return Ok(None);
        }

        Ok(Some(Box::new(RiapiCrop {
            x1,
            y1,
            x2,
            y2,
            xunits: cropxunits,
            yunits: cropyunits,
        })))
    }
}

// ─── RiapiCrop: deferred-units crop carrier ───

/// Raw RIAPI crop coordinates awaiting source dimensions.
///
/// `xunits`/`yunits` of `0.0` mean "source pixels" (the IR4 default when
/// `cropxunits`/`cropyunits` are absent). The geometry bridge resolves this
/// into a pixel window using imageflow's rules: scale by `dim/units`,
/// negative coordinates are bottom/right-relative, values clamp to the
/// image, and an empty/inverted rectangle resets to the full image.
#[derive(Clone, Debug)]
pub struct RiapiCrop {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
    /// Coordinate space width for x1/x2. 0.0 = source width (pixels).
    pub xunits: f32,
    /// Coordinate space height for y1/y2. 0.0 = source height (pixels).
    pub yunits: f32,
}

static RIAPI_CROP_CARRIER_SCHEMA: NodeSchema = NodeSchema {
    id: "zenpipe.riapi_crop",
    label: "Crop (RIAPI, deferred units)",
    description: "Raw RIAPI crop window; units resolved against source dimensions at the bridge",
    group: zennode::NodeGroup::Geometry,
    role: zennode::NodeRole::Orient,
    params: &[],
    tags: &["crop", "riapi", "adapter"],
    // Must join the layout_plan run — geometry fusion is the ONLY place
    // that can resolve the deferred units (it has source dimensions).
    coalesce: Some(zennode::CoalesceInfo {
        group: "layout_plan",
        fusable: true,
        is_target: false,
    }),
    format: zennode::FormatHint {
        preferred: zennode::PixelFormatPreference::Srgb8,
        alpha: zennode::AlphaHandling::Process,
        changes_dimensions: true,
        is_neighborhood: false,
    },
    version: 1,
    compat_version: 1,
    json_key: "",
    deny_unknown_fields: false,
    inputs: &[],
};

impl NodeInstance for RiapiCrop {
    fn schema(&self) -> &'static NodeSchema {
        &RIAPI_CROP_CARRIER_SCHEMA
    }
    fn to_params(&self) -> ParamMap {
        let mut m = ParamMap::new();
        m.insert("x1".into(), zennode::ParamValue::F32(self.x1));
        m.insert("y1".into(), zennode::ParamValue::F32(self.y1));
        m.insert("x2".into(), zennode::ParamValue::F32(self.x2));
        m.insert("y2".into(), zennode::ParamValue::F32(self.y2));
        m.insert("xunits".into(), zennode::ParamValue::F32(self.xunits));
        m.insert("yunits".into(), zennode::ParamValue::F32(self.yunits));
        m
    }
    fn get_param(&self, name: &str) -> Option<zennode::ParamValue> {
        match name {
            "x1" => Some(zennode::ParamValue::F32(self.x1)),
            "y1" => Some(zennode::ParamValue::F32(self.y1)),
            "x2" => Some(zennode::ParamValue::F32(self.x2)),
            "y2" => Some(zennode::ParamValue::F32(self.y2)),
            "xunits" => Some(zennode::ParamValue::F32(self.xunits)),
            "yunits" => Some(zennode::ParamValue::F32(self.yunits)),
            _ => None,
        }
    }
    fn set_param(&mut self, name: &str, value: zennode::ParamValue) -> bool {
        let Some(v) = value.as_f32() else {
            return false;
        };
        match name {
            "x1" => self.x1 = v,
            "y1" => self.y1 = v,
            "x2" => self.x2 = v,
            "y2" => self.y2 = v,
            "xunits" => self.xunits = v,
            "yunits" => self.yunits = v,
            _ => return false,
        }
        true
    }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn core::any::Any {
        self
    }
    fn clone_boxed(&self) -> Box<dyn NodeInstance> {
        Box::new(self.clone())
    }
}

// ─── PostRotate / PostFlip: post-resize orientation (RIAPI `rotate`/`flip`) ───

/// Post-resize rotation in degrees (90/180/270). RIAPI `rotate=`.
///
/// Applied at the END of the pipeline (after filters and padding), unlike
/// `srotate` which rotates the source before cropping.
#[derive(Clone, Debug)]
pub struct PostRotate {
    /// Normalized to 90, 180, or 270.
    pub degrees: i32,
}

static POST_ROTATE_SCHEMA: NodeSchema = NodeSchema {
    id: "zenpipe.post_rotate",
    label: "Rotate (post-resize)",
    description: "Rotate the final image by 90/180/270 degrees (RIAPI `rotate`)",
    group: zennode::NodeGroup::Geometry,
    role: zennode::NodeRole::Orient,
    params: &[],
    tags: &["rotate", "riapi", "post"],
    coalesce: Some(zennode::CoalesceInfo {
        group: "layout_plan",
        fusable: true,
        is_target: false,
    }),
    format: zennode::FormatHint {
        preferred: zennode::PixelFormatPreference::Srgb8,
        alpha: zennode::AlphaHandling::Process,
        changes_dimensions: true,
        is_neighborhood: false,
    },
    version: 1,
    compat_version: 1,
    json_key: "",
    deny_unknown_fields: false,
    inputs: &[],
};

impl NodeInstance for PostRotate {
    fn schema(&self) -> &'static NodeSchema {
        &POST_ROTATE_SCHEMA
    }
    fn to_params(&self) -> ParamMap {
        let mut m = ParamMap::new();
        m.insert("degrees".into(), zennode::ParamValue::I32(self.degrees));
        m
    }
    fn get_param(&self, name: &str) -> Option<zennode::ParamValue> {
        match name {
            "degrees" => Some(zennode::ParamValue::I32(self.degrees)),
            _ => None,
        }
    }
    fn set_param(&mut self, name: &str, value: zennode::ParamValue) -> bool {
        if name == "degrees"
            && let Some(v) = value.as_i32()
        {
            self.degrees = v;
            return true;
        }
        false
    }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn core::any::Any {
        self
    }
    fn clone_boxed(&self) -> Box<dyn NodeInstance> {
        Box::new(self.clone())
    }
}

/// Post-resize flip. RIAPI `flip=`.
#[derive(Clone, Debug)]
pub struct PostFlip {
    pub horizontal: bool,
    pub vertical: bool,
}

static POST_FLIP_SCHEMA: NodeSchema = NodeSchema {
    id: "zenpipe.post_flip",
    label: "Flip (post-resize)",
    description: "Flip the final image horizontally and/or vertically (RIAPI `flip`)",
    group: zennode::NodeGroup::Geometry,
    role: zennode::NodeRole::Orient,
    params: &[],
    tags: &["flip", "riapi", "post"],
    coalesce: Some(zennode::CoalesceInfo {
        group: "layout_plan",
        fusable: true,
        is_target: false,
    }),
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

impl NodeInstance for PostFlip {
    fn schema(&self) -> &'static NodeSchema {
        &POST_FLIP_SCHEMA
    }
    fn to_params(&self) -> ParamMap {
        let mut m = ParamMap::new();
        m.insert(
            "horizontal".into(),
            zennode::ParamValue::Bool(self.horizontal),
        );
        m.insert("vertical".into(), zennode::ParamValue::Bool(self.vertical));
        m
    }
    fn get_param(&self, name: &str) -> Option<zennode::ParamValue> {
        match name {
            "horizontal" => Some(zennode::ParamValue::Bool(self.horizontal)),
            "vertical" => Some(zennode::ParamValue::Bool(self.vertical)),
            _ => None,
        }
    }
    fn set_param(&mut self, name: &str, value: zennode::ParamValue) -> bool {
        let Some(v) = value.as_bool() else {
            return false;
        };
        match name {
            "horizontal" => self.horizontal = v,
            "vertical" => self.vertical = v,
            _ => return false,
        }
        true
    }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn core::any::Any {
        self
    }
    fn clone_boxed(&self) -> Box<dyn NodeInstance> {
        Box::new(self.clone())
    }
}

// ─── srotate / sflip adapters (SOURCE rotate/flip, pre-crop) ───

/// RIAPI `srotate` key → source-phase Rotate90/180/270 nodes.
static SROTATE_RIAPI_SCHEMA: NodeSchema = NodeSchema {
    id: "zenpipe.riapi.srotate",
    label: "Source Rotate (RIAPI)",
    description: "Rotate the source by 90/180/270 degrees before cropping (RIAPI `srotate`)",
    group: zennode::NodeGroup::Geometry,
    role: zennode::NodeRole::Orient,
    params: &[],
    tags: &["rotate", "riapi", "adapter", "source"],
    coalesce: None,
    format: zennode::FormatHint {
        preferred: zennode::PixelFormatPreference::Srgb8,
        alpha: zennode::AlphaHandling::Process,
        changes_dimensions: true,
        is_neighborhood: false,
    },
    version: 1,
    compat_version: 1,
    json_key: "",
    deny_unknown_fields: false,
    inputs: &[],
};

pub struct SrotateRiapiDef;
pub static SROTATE_RIAPI_DEF: SrotateRiapiDef = SrotateRiapiDef;

impl NodeDef for SrotateRiapiDef {
    fn schema(&self) -> &'static NodeSchema {
        &SROTATE_RIAPI_SCHEMA
    }

    fn create(&self, _params: &ParamMap) -> core::result::Result<Box<dyn NodeInstance>, NodeError> {
        Err(NodeError::Other("use from_kv() for RIAPI srotate".into()))
    }

    fn from_kv(
        &self,
        kv: &mut KvPairs,
    ) -> core::result::Result<Option<Box<dyn NodeInstance>>, NodeError> {
        let consumer = "zenpipe.riapi.srotate";
        let val = kv.take_owned("srotate", consumer);
        let Some(val) = val else {
            return Ok(None);
        };
        Ok(source_rotate_node(parse_rotate_degrees(
            kv, "srotate", &val,
        )))
    }
}

/// RIAPI `sflip` key → source-phase FlipH/FlipV nodes (pre-crop).
static SFLIP_RIAPI_SCHEMA: NodeSchema = NodeSchema {
    id: "zenpipe.riapi.sflip",
    label: "Source Flip (RIAPI)",
    description: "Flip the source before cropping (RIAPI `sflip`)",
    group: zennode::NodeGroup::Geometry,
    role: zennode::NodeRole::Orient,
    params: &[],
    tags: &["flip", "riapi", "adapter", "source"],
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

pub struct SflipRiapiDef;
pub static SFLIP_RIAPI_DEF: SflipRiapiDef = SflipRiapiDef;

impl NodeDef for SflipRiapiDef {
    fn schema(&self) -> &'static NodeSchema {
        &SFLIP_RIAPI_SCHEMA
    }

    fn create(&self, _params: &ParamMap) -> core::result::Result<Box<dyn NodeInstance>, NodeError> {
        Err(NodeError::Other("use from_kv() for RIAPI sflip".into()))
    }

    fn from_kv(
        &self,
        kv: &mut KvPairs,
    ) -> core::result::Result<Option<Box<dyn NodeInstance>>, NodeError> {
        let consumer = "zenpipe.riapi.sflip";
        let val = kv
            .take_owned("sflip", consumer)
            .or_else(|| kv.take_owned("sourceflip", consumer));
        let Some(val) = val else {
            return Ok(None);
        };
        match parse_flip_value(&val) {
            Some((true, false)) => Ok(Some(Box::new(FlipH {}))),
            Some((false, true)) => Ok(Some(Box::new(FlipV {}))),
            // flip-H + flip-V = rotate 180° (pixel-identical, one pass).
            Some((true, true)) => Ok(Some(Box::new(Rotate180 {}))),
            Some((false, false)) => Ok(None),
            None => {
                kv.warn(
                    "sflip",
                    zennode::kv::KvWarningKind::InvalidValue,
                    alloc::format!("unknown sflip value '{val}', expected h/v/both/none"),
                );
                Ok(None)
            }
        }
    }
}

// ─── s.roundcorners adapter (percentage semantics, 1 or 4 values) ───

/// RIAPI `s.roundcorners` → [`RoundCorners`] with PERCENTAGE semantics.
///
/// ImageResizer/imageflow treat the value as a percentage (100 = full
/// rounding); one value applies to all corners, four values are
/// TL,TR,BR,BL. See `imageflow_riapi` layout.rs (RoundCornersMode::
/// Percentage / PercentageCustom).
static ROUNDCORNERS_RIAPI_SCHEMA: NodeSchema = NodeSchema {
    id: "zenpipe.riapi.roundcorners",
    label: "Round Corners (RIAPI)",
    description: "Rounded corners via querystring (percentage semantics, 1 or 4 values)",
    group: zennode::NodeGroup::Canvas,
    role: zennode::NodeRole::Filter,
    params: &[],
    tags: &["corners", "riapi", "adapter"],
    coalesce: None,
    format: zennode::FormatHint {
        preferred: zennode::PixelFormatPreference::Srgb8,
        alpha: zennode::AlphaHandling::ModifyAlpha,
        changes_dimensions: false,
        is_neighborhood: false,
    },
    version: 1,
    compat_version: 1,
    json_key: "",
    deny_unknown_fields: false,
    inputs: &[],
};

pub struct RoundcornersRiapiDef;
pub static ROUNDCORNERS_RIAPI_DEF: RoundcornersRiapiDef = RoundcornersRiapiDef;

impl NodeDef for RoundcornersRiapiDef {
    fn schema(&self) -> &'static NodeSchema {
        &ROUNDCORNERS_RIAPI_SCHEMA
    }

    fn create(&self, _params: &ParamMap) -> core::result::Result<Box<dyn NodeInstance>, NodeError> {
        Err(NodeError::Other(
            "use from_kv() for RIAPI s.roundcorners".into(),
        ))
    }

    fn from_kv(
        &self,
        kv: &mut KvPairs,
    ) -> core::result::Result<Option<Box<dyn NodeInstance>>, NodeError> {
        let consumer = "zenpipe.riapi.roundcorners";
        let Some(val) = kv.take_owned("s.roundcorners", consumer) else {
            return Ok(None);
        };

        let parts: Vec<f32> = val
            .split(',')
            .map(|p| p.trim().parse::<f32>())
            .collect::<Result<_, _>>()
            .unwrap_or_default();

        let clamp = |v: f32| v.clamp(0.0, 100.0);
        match parts.as_slice() {
            [v] if *v > 0.0 => {
                let rc = RoundCorners {
                    mode: "percentage".into(),
                    radius: clamp(*v),
                    ..RoundCorners::default()
                };
                Ok(Some(Box::new(rc)))
            }
            // IR4 order: top-left, top-right, bottom-right, bottom-left.
            [tl, tr, br, bl] => {
                let rc = RoundCorners {
                    mode: "percentage_custom".into(),
                    radius_tl: clamp(*tl),
                    radius_tr: clamp(*tr),
                    radius_br: clamp(*br),
                    radius_bl: clamp(*bl),
                    ..RoundCorners::default()
                };
                Ok(Some(Box::new(rc)))
            }
            [v] if *v <= 0.0 => Ok(None),
            _ => {
                kv.warn(
                    "s.roundcorners",
                    zennode::kv::KvWarningKind::InvalidValue,
                    alloc::format!(
                        "s.roundcorners expects 1 or 4 comma-separated numbers, got '{val}'"
                    ),
                );
                Ok(None)
            }
        }
    }
}

// ─── ignoreicc / ignore_icc_errors adapter (decode-side directives) ───

/// Decode-side ICC directives from the querystring.
///
/// `ignoreicc=true` discards the embedded color profile (decode as sRGB,
/// no CMS transform, no ICC in the output) — imageflow's
/// `DecoderCommand::DiscardColorProfile`. `ignore_icc_errors=true` tolerates
/// malformed profiles; the zen-native CMS path already degrades to
/// passthrough on transform failure, so this is accepted for compatibility
/// and recorded for hosts that want strictness.
#[derive(Clone, Debug, Default)]
pub struct IccDirectives {
    pub discard_profile: bool,
    pub ignore_errors: bool,
}

static ICC_RIAPI_SCHEMA: NodeSchema = NodeSchema {
    id: "zenpipe.riapi.icc",
    label: "ICC Directives (RIAPI)",
    description: "Discard or tolerate embedded ICC profiles via querystring",
    group: zennode::NodeGroup::Decode,
    role: zennode::NodeRole::Decode,
    params: &[],
    tags: &["icc", "cms", "riapi", "adapter"],
    coalesce: None,
    format: zennode::FormatHint {
        preferred: zennode::PixelFormatPreference::Any,
        alpha: zennode::AlphaHandling::Skip,
        changes_dimensions: false,
        is_neighborhood: false,
    },
    version: 1,
    compat_version: 1,
    json_key: "",
    deny_unknown_fields: false,
    inputs: &[],
};

impl NodeInstance for IccDirectives {
    fn schema(&self) -> &'static NodeSchema {
        &ICC_RIAPI_SCHEMA
    }
    fn to_params(&self) -> ParamMap {
        let mut m = ParamMap::new();
        m.insert(
            "discard_profile".into(),
            zennode::ParamValue::Bool(self.discard_profile),
        );
        m.insert(
            "ignore_errors".into(),
            zennode::ParamValue::Bool(self.ignore_errors),
        );
        m
    }
    fn get_param(&self, name: &str) -> Option<zennode::ParamValue> {
        match name {
            "discard_profile" => Some(zennode::ParamValue::Bool(self.discard_profile)),
            "ignore_errors" => Some(zennode::ParamValue::Bool(self.ignore_errors)),
            _ => None,
        }
    }
    fn set_param(&mut self, name: &str, value: zennode::ParamValue) -> bool {
        let Some(v) = value.as_bool() else {
            return false;
        };
        match name {
            "discard_profile" => self.discard_profile = v,
            "ignore_errors" => self.ignore_errors = v,
            _ => return false,
        }
        true
    }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn core::any::Any {
        self
    }
    fn clone_boxed(&self) -> Box<dyn NodeInstance> {
        Box::new(self.clone())
    }
}

// ─── hdr / gain-map directives adapter (decode-side) ───

/// Decode-side HDR / gain-map policy from the querystring.
///
/// - `hdr=preserve` (default): keep the gain map; it rides through geometry
///   as a sidecar and re-embeds on supporting formats (JPEG/AVIF/JXL).
/// - `hdr=strip` (alias `sdr`): decode the SDR base image only and drop the
///   gain map from the output.
/// - `hdr=reconstruct`: apply the gain map at decode to produce HDR pixels
///   (`hdr.headroom` limits the target headroom in stops; 0 = full).
///   Requires the `job-ultrahdr` feature and a decoder that supports
///   reconstruction (JPEG UltraHDR today) — otherwise the job errors.
/// - `gainmap=preserve|discard` is accepted as a legacy alias.
#[derive(Clone, Debug)]
pub struct HdrDirectives {
    /// "preserve" | "strip" | "reconstruct"
    pub mode: alloc::string::String,
    /// Target headroom in stops for reconstruct mode. 0.0 = full headroom.
    pub headroom: f32,
}

static HDR_RIAPI_SCHEMA: NodeSchema = NodeSchema {
    id: "zenpipe.riapi.hdr",
    label: "HDR / Gain Map (RIAPI)",
    description: "Gain-map policy via querystring: preserve, strip, or reconstruct HDR",
    group: zennode::NodeGroup::Hdr,
    role: zennode::NodeRole::Decode,
    params: &[],
    tags: &["hdr", "gainmap", "riapi", "adapter"],
    coalesce: None,
    format: zennode::FormatHint {
        preferred: zennode::PixelFormatPreference::Any,
        alpha: zennode::AlphaHandling::Skip,
        changes_dimensions: false,
        is_neighborhood: false,
    },
    version: 1,
    compat_version: 1,
    json_key: "",
    deny_unknown_fields: false,
    inputs: &[],
};

impl NodeInstance for HdrDirectives {
    fn schema(&self) -> &'static NodeSchema {
        &HDR_RIAPI_SCHEMA
    }
    fn to_params(&self) -> ParamMap {
        let mut m = ParamMap::new();
        m.insert("mode".into(), zennode::ParamValue::Str(self.mode.clone()));
        m.insert("headroom".into(), zennode::ParamValue::F32(self.headroom));
        m
    }
    fn get_param(&self, name: &str) -> Option<zennode::ParamValue> {
        match name {
            "mode" => Some(zennode::ParamValue::Str(self.mode.clone())),
            "headroom" => Some(zennode::ParamValue::F32(self.headroom)),
            _ => None,
        }
    }
    fn set_param(&mut self, name: &str, value: zennode::ParamValue) -> bool {
        match name {
            "mode" => {
                if let Some(v) = value.as_str() {
                    self.mode = v.into();
                    return true;
                }
                false
            }
            "headroom" => {
                if let Some(v) = value.as_f32() {
                    self.headroom = v;
                    return true;
                }
                false
            }
            _ => false,
        }
    }
    fn as_any(&self) -> &dyn core::any::Any {
        self
    }
    fn as_any_mut(&mut self) -> &mut dyn core::any::Any {
        self
    }
    fn clone_boxed(&self) -> Box<dyn NodeInstance> {
        Box::new(self.clone())
    }
}

pub struct HdrRiapiDef;
pub static HDR_RIAPI_DEF: HdrRiapiDef = HdrRiapiDef;

impl NodeDef for HdrRiapiDef {
    fn schema(&self) -> &'static NodeSchema {
        &HDR_RIAPI_SCHEMA
    }

    fn create(&self, params: &ParamMap) -> core::result::Result<Box<dyn NodeInstance>, NodeError> {
        Ok(Box::new(HdrDirectives {
            mode: params
                .get("mode")
                .and_then(|v| v.as_str().map(alloc::string::String::from))
                .unwrap_or_else(|| "preserve".into()),
            headroom: params
                .get("headroom")
                .and_then(|v| v.as_f32())
                .unwrap_or(0.0),
        }))
    }

    fn from_kv(
        &self,
        kv: &mut KvPairs,
    ) -> core::result::Result<Option<Box<dyn NodeInstance>>, NodeError> {
        let consumer = "zenpipe.riapi.hdr";
        let hdr_val = kv.take_owned("hdr", consumer);
        let gainmap_val = kv.take_owned("gainmap", consumer);
        let headroom = kv.take_f32("hdr.headroom", consumer).unwrap_or(0.0);

        let mode = match (hdr_val, gainmap_val) {
            (Some(v), _) => match v.to_ascii_lowercase().as_str() {
                "preserve" | "keep" => "preserve",
                "strip" | "sdr" | "discard" => "strip",
                "reconstruct" | "hdr" => "reconstruct",
                other => {
                    kv.warn(
                        "hdr",
                        zennode::kv::KvWarningKind::InvalidValue,
                        alloc::format!(
                            "unknown hdr value '{other}', expected preserve/strip/reconstruct"
                        ),
                    );
                    return Ok(None);
                }
            },
            (None, Some(v)) => match v.to_ascii_lowercase().as_str() {
                "preserve" | "keep" | "true" => "preserve",
                "discard" | "strip" | "false" => "strip",
                other => {
                    kv.warn(
                        "gainmap",
                        zennode::kv::KvWarningKind::InvalidValue,
                        alloc::format!(
                            "unknown gainmap value '{other}', expected preserve/discard"
                        ),
                    );
                    return Ok(None);
                }
            },
            (None, None) => return Ok(None),
        };

        Ok(Some(Box::new(HdrDirectives {
            mode: mode.into(),
            headroom,
        })))
    }
}

pub struct IccRiapiDef;
pub static ICC_RIAPI_DEF: IccRiapiDef = IccRiapiDef;

impl NodeDef for IccRiapiDef {
    fn schema(&self) -> &'static NodeSchema {
        &ICC_RIAPI_SCHEMA
    }

    fn create(&self, params: &ParamMap) -> core::result::Result<Box<dyn NodeInstance>, NodeError> {
        Ok(Box::new(IccDirectives {
            discard_profile: params
                .get("discard_profile")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
            ignore_errors: params
                .get("ignore_errors")
                .and_then(|v| v.as_bool())
                .unwrap_or(false),
        }))
    }

    fn from_kv(
        &self,
        kv: &mut KvPairs,
    ) -> core::result::Result<Option<Box<dyn NodeInstance>>, NodeError> {
        let consumer = "zenpipe.riapi.icc";
        let discard = kv.take_bool("ignoreicc", consumer).unwrap_or(false);
        let ignore_errors = kv.take_bool("ignore_icc_errors", consumer).unwrap_or(false);
        if discard || ignore_errors {
            Ok(Some(Box::new(IccDirectives {
                discard_profile: discard,
                ignore_errors,
            })))
        } else {
            Ok(None)
        }
    }
}

// ═══════════════════════════════════════════════════════════════════════
//  REGISTRATION
// ═══════════════════════════════════════════════════════════════════════
