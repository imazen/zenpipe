//! The complete editor state machine.
//!
//! Owns all models, Sessions, and rendering logic. Provides two entry points:
//!
//! - [`dispatch()`] — synchronous command processing (< 0.1ms), updates state,
//!   returns immediate [`ViewUpdate`]s. Never renders pixels.
//!
//! - [`render_if_needed()`] — runs the pipeline when dirty, returns pixel data.
//!   Called by the host on its own schedule (after debouncing).
//!
//! For direct use (testing, native apps), public methods on each model are
//! also available.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use zenpipe::Source;
use zenpipe::format::RGBA8_SRGB;
use zenpipe::orchestrate::ProcessConfig;
use zenpipe::session::Session;
use zenpipe::sources::MaterializedSource;

use crate::command::Command;
#[cfg(feature = "encode")]
use crate::encode::{EncodeResult, encode_rendered_source};
use crate::model::{
    AdjustmentModel, DisplayModel, ExportModel, HistoryModel, RegionModel, SchemaModel,
};
use crate::pipeline::{
    RenderOutput, build_canonical_json, make_source_info_rich, pack_display_rgba,
};
use crate::view_update::ViewUpdate;

/// AtomicBool + optional external `enough::Stop` (e.g. WASM SharedArrayBuffer) token.
struct CombinedStop {
    local: Arc<AtomicBool>,
    external: Option<Arc<dyn enough::Stop>>,
}

impl enough::Stop for CombinedStop {
    fn check(&self) -> Result<(), enough::StopReason> {
        if self.local.load(Ordering::Relaxed) {
            return Err(enough::StopReason::Cancelled);
        }
        if let Some(ref ext) = self.external {
            ext.check()?;
        }
        Ok(())
    }
}

/// Cached rendered native pixels for re-encoding with different codec settings.
#[cfg(feature = "encode")]
struct PreEncodeCache {
    key: u64,
    source: MaterializedSource,
}

/// The complete editor state — owns all models, Sessions, and controllers.
///
/// One instance per editing session. The view layer interacts with it via
/// [`dispatch()`] (for state changes) and [`render_if_needed()`] (for pixels).
pub struct EditorState {
    // ─── Source ───
    source_pixels: Option<MaterializedSource>,
    source_width: u32,
    source_height: u32,
    source_hash: u64,

    // ─── Models ───
    pub adjustments: AdjustmentModel,
    pub geometry: crate::model::GeometryModel,
    pub display: DisplayModel,
    pub region: RegionModel,
    pub export: ExportModel,
    pub history: HistoryModel,
    pub schema: SchemaModel,

    // ─── Metadata ───
    metadata: Option<zencodec::Metadata>,
    source_format: Option<zencodec::ImageFormat>,
    source_is_hdr: bool,
    source_has_gain_map: bool,
    source_exif_orientation: u8,

    // ─── Pipeline ───
    overview_session: Session,
    detail_session: Session,
    overview_max: u32,
    detail_max: u32,

    // ─── Cancellation ───
    overview_cancel: Arc<AtomicBool>,
    detail_cancel: Arc<AtomicBool>,
    external_stop: Option<Arc<dyn enough::Stop>>,

    // ─── Caches ───
    #[cfg(feature = "encode")]
    pre_encode_cache: Option<PreEncodeCache>,

    // ─── Dirty flags ───
    render_needed: bool,
    detail_only: bool,

    // ─── Last safe state (for error recovery) ───
    last_safe: Option<BTreeMap<String, serde_json::Value>>,
}

impl EditorState {
    /// Create a new editor with the given view dimensions.
    ///
    /// `overview_max` controls the max dimension of the overview output.
    /// `detail_max` controls the max dimension of the detail output.
    ///
    /// Call [`init_from_rgba()`] or dispatch `InitFromRgba` to load an image.
    #[cfg(feature = "std")]
    pub fn new(overview_max: u32, detail_max: u32) -> Self {
        let schema = SchemaModel::from_registry();
        let mut adjustments = AdjustmentModel::default();
        adjustments.init_from_schema(&schema);

        Self {
            source_pixels: None,
            source_width: 0,
            source_height: 0,
            source_hash: 0,
            adjustments,
            geometry: crate::model::GeometryModel::default(),
            display: DisplayModel::default(),
            region: RegionModel::default(),
            export: ExportModel::default(),
            history: HistoryModel::default(),
            schema,
            metadata: None,
            source_format: None,
            source_is_hdr: false,
            source_has_gain_map: false,
            source_exif_orientation: 1,
            overview_session: Session::new(128 * 1024 * 1024),
            detail_session: Session::new(128 * 1024 * 1024),
            overview_max,
            detail_max,
            overview_cancel: Arc::new(AtomicBool::new(false)),
            detail_cancel: Arc::new(AtomicBool::new(false)),
            external_stop: None,
            #[cfg(feature = "encode")]
            pre_encode_cache: None,
            render_needed: false,
            detail_only: false,
            last_safe: None,
        }
    }

    /// Initialize from pre-decoded RGBA8 sRGB pixels.
    pub fn init_from_rgba(&mut self, pixels: Vec<u8>, width: u32, height: u32) {
        self.source_pixels = Some(MaterializedSource::from_data(
            pixels, width, height, RGBA8_SRGB,
        ));
        self.source_width = width;
        self.source_height = height;
        self.source_hash = compute_hash(width, height, None);
        self.region.set_source_dims(width, height);
        self.metadata = None;
        self.source_format = None;
        self.source_is_hdr = false;
        self.source_has_gain_map = false;
        self.source_exif_orientation = 1;
        #[cfg(feature = "encode")]
        {
            self.pre_encode_cache = None;
        }
        self.render_needed = true;
        self.detail_only = false;
    }

    /// Upgrade the source with natively-decoded pixels + metadata.
    pub fn upgrade_source(
        &mut self,
        pixels: Vec<u8>,
        width: u32,
        height: u32,
        metadata: zencodec::Metadata,
        format: zencodec::ImageFormat,
    ) {
        let orient = (metadata.orientation as u8).clamp(1, 8);
        self.source_pixels = Some(MaterializedSource::from_data(
            pixels, width, height, RGBA8_SRGB,
        ));
        self.source_width = width;
        self.source_height = height;
        self.metadata = Some(metadata);
        self.source_format = Some(format);
        self.source_is_hdr = false;
        self.source_has_gain_map = false;
        self.source_exif_orientation = orient;
        #[cfg(feature = "encode")]
        {
            self.pre_encode_cache = None;
        }
        self.source_hash = compute_hash(width, height, Some(format));
        self.region.set_source_dims(width, height);
        self.render_needed = true;
        self.detail_only = false;
    }

    /// Initialize from raw image bytes — decode natively via zencodecs.
    ///
    /// Preserves native `zenpixels 0.6` HDR / 16-bit / wide-gamut / ICC pixel format
    /// inside `source_pixels` so edits and 16-bit/HDR exports retain full fidelity.
    #[cfg(feature = "decode")]
    pub fn init_from_bytes(
        &mut self,
        bytes: &[u8],
    ) -> Result<crate::decode::NativeDecodeOutput, String> {
        let decoded = crate::decode::decode_native(bytes)?;
        let output_info = crate::decode::NativeDecodeOutput {
            data: Vec::new(), // don't clone the pixels for the return value
            native_source: None,
            width: decoded.width,
            height: decoded.height,
            pixel_format: decoded.pixel_format.clone(),
            metadata: decoded.metadata.clone(),
            format: decoded.format,
            has_gain_map: decoded.has_gain_map,
            is_hdr: decoded.is_hdr,
            exif_orientation: decoded.exif_orientation,
        };
        let native_src = decoded.native_source.unwrap_or_else(|| {
            MaterializedSource::from_data(decoded.data, decoded.width, decoded.height, RGBA8_SRGB)
        });
        self.source_pixels = Some(native_src);
        self.source_width = decoded.width;
        self.source_height = decoded.height;
        self.metadata = Some(decoded.metadata);
        self.source_format = Some(decoded.format);
        self.source_is_hdr = decoded.is_hdr;
        self.source_has_gain_map = decoded.has_gain_map;
        self.source_exif_orientation = decoded.exif_orientation;
        #[cfg(feature = "encode")]
        {
            self.pre_encode_cache = None;
        }
        self.source_hash = compute_hash(decoded.width, decoded.height, Some(decoded.format));
        self.region.set_source_dims(decoded.width, decoded.height);
        self.render_needed = true;
        self.detail_only = false;
        Ok(output_info)
    }

    // ─── Accessors ───

    pub fn source_width(&self) -> u32 {
        self.source_width
    }

    pub fn source_height(&self) -> u32 {
        self.source_height
    }

    pub fn metadata(&self) -> Option<&zencodec::Metadata> {
        self.metadata.as_ref()
    }

    pub fn source_format(&self) -> Option<zencodec::ImageFormat> {
        self.source_format
    }

    pub fn is_hdr(&self) -> bool {
        self.source_is_hdr
    }

    pub fn has_gain_map(&self) -> bool {
        self.source_has_gain_map
    }

    /// Attach an external cooperative cancellation token (e.g. a WASM `SharedArrayBuffer`
    /// atomic stop) polled alongside the editor's internal cancel flags.
    pub fn set_external_stop(&mut self, stop: Option<Arc<dyn enough::Stop>>) {
        self.external_stop = stop;
    }

    /// Sample the current AgX / display tone-mapping curve for interactive UI plotting.
    pub fn sample_display_curve(&self) -> Vec<[f32; 13]> {
        self.display.sample_curve(self.source_is_hdr)
    }

    /// Export the current edit stack as a portable Canonical JSON v1 document.
    pub fn to_canonical_json(&self) -> String {
        let adj = self.adjustments.to_pipeline_format(&self.schema);
        build_canonical_json(
            &self.geometry,
            &adj,
            self.adjustments.film_preset.as_deref(),
            self.adjustments.film_preset_intensity,
            &self.display,
            &self.export,
            self.source_is_hdr,
        )
    }

    pub fn has_source(&self) -> bool {
        self.source_pixels.is_some()
    }

    pub fn render_needed(&self) -> bool {
        self.render_needed
    }

    pub fn overview_cache_len(&self) -> usize {
        self.overview_session.cache_len()
    }

    pub fn detail_cache_len(&self) -> usize {
        self.detail_session.cache_len()
    }

    // ─── Command dispatch ───

    /// Process a UI command synchronously. Returns immediate view updates.
    ///
    /// **Never renders pixels.** If the command changes state that requires
    /// a render, sets `render_needed = true` and returns a `RenderNeeded`
    /// update. The host should then call [`render_if_needed()`] after debouncing.
    pub fn dispatch(&mut self, cmd: Command) -> Vec<ViewUpdate> {
        match cmd {
            Command::InitFromRgba {
                width,
                height,
                data,
            } => {
                self.init_from_rgba(data, width, height);
                vec![
                    ViewUpdate::SourceLoaded { width, height },
                    ViewUpdate::RenderNeeded,
                ]
            }

            Command::InitFromBytes { data } => {
                #[cfg(feature = "decode")]
                {
                    match self.init_from_bytes(&data) {
                        Ok(info) => {
                            let has_icc = info.metadata.icc_profile.is_some();
                            let has_exif = info.metadata.exif.is_some();
                            let has_xmp = info.metadata.xmp.is_some();
                            vec![
                                ViewUpdate::SourceLoaded {
                                    width: info.width,
                                    height: info.height,
                                },
                                ViewUpdate::MetadataUpgraded {
                                    format: info.format.extension().to_string(),
                                    has_icc,
                                    has_exif,
                                    has_xmp,
                                    has_gain_map: info.has_gain_map,
                                    is_hdr: info.is_hdr,
                                },
                                ViewUpdate::RenderNeeded,
                            ]
                        }
                        Err(e) => vec![ViewUpdate::Error {
                            message: e,
                            recoverable: false,
                        }],
                    }
                }
                #[cfg(not(feature = "decode"))]
                {
                    let _ = data;
                    vec![ViewUpdate::Error {
                        message: "decode feature not enabled".to_string(),
                        recoverable: false,
                    }]
                }
            }

            Command::UpgradeSource {
                width,
                height,
                data,
                metadata,
                format,
            } => {
                if let (Some(meta), Some(fmt)) = (metadata, format) {
                    let has_icc = meta.icc_profile.is_some();
                    let has_exif = meta.exif.is_some();
                    let has_xmp = meta.xmp.is_some();
                    let format_str = fmt.extension().to_string();
                    self.upgrade_source(data, width, height, meta, fmt);
                    vec![
                        ViewUpdate::MetadataUpgraded {
                            format: format_str,
                            has_icc,
                            has_exif,
                            has_xmp,
                            has_gain_map: false,
                            is_hdr: false,
                        },
                        ViewUpdate::RenderNeeded,
                    ]
                } else {
                    vec![]
                }
            }

            Command::SetParam { key, value } => {
                let changed = self.adjustments.set(&key, value);
                if changed {
                    self.render_needed = true;
                    self.detail_only = false;
                    vec![
                        ViewUpdate::ParamChanged { key, value },
                        ViewUpdate::RenderNeeded,
                    ]
                } else {
                    vec![]
                }
            }

            Command::SetParamBool { key, value } => {
                let changed = self.adjustments.set_bool(&key, value);
                if changed {
                    self.render_needed = true;
                    self.detail_only = false;
                    vec![
                        ViewUpdate::ParamBoolChanged { key, value },
                        ViewUpdate::RenderNeeded,
                    ]
                } else {
                    vec![]
                }
            }

            Command::SetFilmPreset { id, intensity } => {
                self.adjustments.film_preset = id.clone();
                self.adjustments.film_preset_intensity = intensity;
                self.render_needed = true;
                self.detail_only = false;
                vec![
                    ViewUpdate::FilmPresetChanged { id, intensity },
                    ViewUpdate::RenderNeeded,
                ]
            }

            Command::ResetParam { key } => {
                self.adjustments.reset(&key, &self.schema);
                let value = self.adjustments.get(&key, &self.schema);
                self.render_needed = true;
                self.detail_only = false;
                vec![
                    ViewUpdate::ParamChanged { key, value },
                    ViewUpdate::RenderNeeded,
                ]
            }

            Command::ResetAll => {
                self.adjustments.reset_all(&self.schema);
                self.render_needed = true;
                self.detail_only = false;
                vec![ViewUpdate::AllParamsReset, ViewUpdate::RenderNeeded]
            }

            Command::SetRegion { x, y, w, h } => {
                self.region.set(x, y, w, h);
                self.render_needed = true;
                self.detail_only = true;
                vec![
                    ViewUpdate::RegionChanged {
                        x: self.region.x,
                        y: self.region.y,
                        w: self.region.w,
                        h: self.region.h,
                    },
                    ViewUpdate::RenderNeeded,
                ]
            }

            Command::DragStart => {
                // Snapshot for potential undo
                vec![]
            }

            Command::DragMove { dx_norm, dy_norm } => {
                self.region.pan(dx_norm, dy_norm);
                self.render_needed = true;
                self.detail_only = true;
                vec![
                    ViewUpdate::RegionChanged {
                        x: self.region.x,
                        y: self.region.y,
                        w: self.region.w,
                        h: self.region.h,
                    },
                    ViewUpdate::RenderNeeded,
                ]
            }

            Command::DragEnd => {
                // Commit the drag — nothing special to do
                vec![]
            }

            Command::Zoom {
                factor,
                center_x,
                center_y,
            } => {
                self.region.zoom(factor, center_x, center_y);
                self.render_needed = true;
                self.detail_only = true;
                vec![
                    ViewUpdate::RegionChanged {
                        x: self.region.x,
                        y: self.region.y,
                        w: self.region.w,
                        h: self.region.h,
                    },
                    ViewUpdate::RenderNeeded,
                ]
            }

            Command::ResetTo1to1 {
                viewport_w,
                viewport_h,
                dpr,
            } => {
                self.region.reset_to_1to1(viewport_w, viewport_h, dpr);
                self.render_needed = true;
                self.detail_only = true;
                vec![
                    ViewUpdate::RegionChanged {
                        x: self.region.x,
                        y: self.region.y,
                        w: self.region.w,
                        h: self.region.h,
                    },
                    ViewUpdate::RenderNeeded,
                ]
            }

            Command::Undo => {
                if let Some(snapshot) = self.history.undo() {
                    self.adjustments.restore(&snapshot);
                    self.render_needed = true;
                    self.detail_only = false;
                    vec![
                        ViewUpdate::AllParamsReset,
                        ViewUpdate::HistoryChanged {
                            can_undo: self.history.can_undo(),
                            can_redo: self.history.can_redo(),
                        },
                        ViewUpdate::RenderNeeded,
                    ]
                } else {
                    vec![]
                }
            }

            Command::Redo => {
                if let Some(snapshot) = self.history.redo() {
                    self.adjustments.restore(&snapshot);
                    self.render_needed = true;
                    self.detail_only = false;
                    vec![
                        ViewUpdate::AllParamsReset,
                        ViewUpdate::HistoryChanged {
                            can_undo: self.history.can_undo(),
                            can_redo: self.history.can_redo(),
                        },
                        ViewUpdate::RenderNeeded,
                    ]
                } else {
                    vec![]
                }
            }

            Command::SetExportFormat { format } => {
                self.export.format = format;
                vec![]
            }

            Command::SetExportDims { width, height } => {
                self.export.width = width;
                self.export.height = height;
                vec![]
            }

            Command::SetExportOption { key, value } => {
                self.export.set_option(&key, value);
                vec![]
            }

            Command::EncodePreview | Command::EncodeFull => {
                // Encoding is handled by dedicated methods, not dispatch.
                // The host calls encode_preview() or encode_full() directly.
                vec![]
            }

            Command::SetHdrMode { mode } => {
                self.export.hdr_mode = mode;
                vec![]
            }

            Command::SetMetadataPolicy { policy } => {
                self.export.metadata_policy = policy;
                vec![]
            }

            Command::SetColorspace { target } => {
                self.export.colorspace = target;
                vec![]
            }

            Command::SetDisplay { display } => {
                self.display = display;
                #[cfg(feature = "encode")]
                {
                    self.pre_encode_cache = None;
                }
                self.render_needed = true;
                self.detail_only = false;
                vec![ViewUpdate::RenderNeeded]
            }

            Command::SetCrop { crop } => {
                self.geometry.crop = crop;
                self.render_needed = true;
                self.detail_only = false;
                vec![ViewUpdate::GeometryChanged, ViewUpdate::RenderNeeded]
            }

            Command::SetRotation { rotation } => {
                self.geometry.rotation = rotation;
                self.render_needed = true;
                self.detail_only = false;
                vec![ViewUpdate::GeometryChanged, ViewUpdate::RenderNeeded]
            }

            Command::SetFlip {
                horizontal,
                vertical,
            } => {
                self.geometry.flip_h = horizontal;
                self.geometry.flip_v = vertical;
                self.render_needed = true;
                self.detail_only = false;
                vec![ViewUpdate::GeometryChanged, ViewUpdate::RenderNeeded]
            }

            Command::SetOrientation { mode } => {
                self.geometry.orientation = mode;
                self.render_needed = true;
                self.detail_only = false;
                vec![ViewUpdate::GeometryChanged, ViewUpdate::RenderNeeded]
            }

            Command::SetAspectRatio { ratio } => {
                self.geometry.aspect_ratio = ratio;
                vec![ViewUpdate::GeometryChanged]
            }

            Command::ShowOriginal => {
                // The host should display the pre-rendered original.
                // No render needed — the original is cached separately.
                vec![]
            }

            Command::ShowEdited => {
                // Return to showing edited image.
                vec![]
            }

            Command::AutoEnhance => {
                // One-tap photo auto-enhance (§18.3): apply mild auto_tone +
                // auto_exposure + clarity + vibrance, pushing history so user
                // can undo with one tap.
                self.history.push(self.adjustments.snapshot());
                self.adjustments.set("zenfilters.auto_tone.strength", 0.65);
                self.adjustments
                    .set("zenfilters.auto_exposure.strength", 0.45);
                self.adjustments.set("zenfilters.clarity.amount", 0.15);
                self.adjustments.set("zenfilters.vibrance.amount", 0.18);
                #[cfg(feature = "encode")]
                {
                    self.pre_encode_cache = None;
                }
                self.render_needed = true;
                self.detail_only = false;
                vec![
                    ViewUpdate::AllParamsReset,
                    ViewUpdate::HistoryChanged {
                        can_undo: self.history.can_undo(),
                        can_redo: self.history.can_redo(),
                    },
                    ViewUpdate::RenderNeeded,
                ]
            }

            Command::CleanDocument => {
                // TODO: run deskew + perspective + auto-crop + auto-levels (§18.6).
                // Requires document analysis nodes from zenfilters.
                vec![]
            }

            Command::SaveRecipe { name } => {
                let recipe = self.save_recipe(name);
                vec![ViewUpdate::RecipeSaved {
                    json: recipe.to_json_pretty(),
                }]
            }

            Command::LoadRecipe { json } => match crate::model::Recipe::from_json(&json) {
                Ok(recipe) => {
                    self.apply_recipe(&recipe);
                    self.render_needed = true;
                    self.detail_only = false;
                    vec![
                        ViewUpdate::RecipeLoaded,
                        ViewUpdate::AllParamsReset,
                        ViewUpdate::GeometryChanged,
                        ViewUpdate::RenderNeeded,
                    ]
                }
                Err(e) => vec![ViewUpdate::Error {
                    message: e,
                    recoverable: false,
                }],
            },

            Command::GetSchema => {
                vec![ViewUpdate::Schema {
                    json: self.schema.schema_json().to_string(),
                }]
            }

            Command::GetPresetList => {
                #[cfg(feature = "std")]
                {
                    vec![ViewUpdate::PresetList {
                        json: Self::preset_list_json(),
                    }]
                }
                #[cfg(not(feature = "std"))]
                {
                    vec![ViewUpdate::PresetList {
                        json: "[]".to_string(),
                    }]
                }
            }

            Command::RenderPresetThumbnails { .. } => {
                // Handled by dedicated method render_preset_thumbnails()
                vec![]
            }
        }
    }

    // ─── Rendering ───

    /// Render overview and/or detail if the dirty flag is set.
    ///
    /// Returns `None` if nothing to render. Called by the host after debouncing.
    #[cfg(feature = "std")]
    pub fn render_if_needed(&mut self) -> Option<Vec<ViewUpdate>> {
        if !self.render_needed {
            return None;
        }
        self.render_needed = false;

        let start = std::time::Instant::now();
        let mut updates = vec![ViewUpdate::RenderStarted];

        if !self.detail_only {
            match self.render_overview_internal() {
                Ok(out) => updates.push(ViewUpdate::OverviewPixels {
                    data: out.data,
                    width: out.width,
                    height: out.height,
                }),
                Err(e) => updates.push(ViewUpdate::Error {
                    message: format!("Overview: {e}"),
                    recoverable: true,
                }),
            }
        }

        match self.render_detail_internal() {
            Ok(out) => updates.push(ViewUpdate::DetailPixels {
                data: out.data,
                width: out.width,
                height: out.height,
            }),
            Err(e) => updates.push(ViewUpdate::Error {
                message: format!("Detail: {e}"),
                recoverable: true,
            }),
        }

        let elapsed_ms = start.elapsed().as_secs_f64() * 1000.0;
        updates.push(ViewUpdate::RenderComplete { elapsed_ms });

        // Snapshot safe adjustments after successful render
        self.last_safe = Some(self.adjustments.to_pipeline_format(&self.schema));
        self.detail_only = false;

        Some(updates)
    }

    /// Render the overview (small resized image) with current adjustments.
    #[cfg(feature = "std")]
    pub fn render_overview(&mut self) -> Result<RenderOutput, String> {
        self.render_overview_internal()
    }

    /// Render the detail region with current adjustments.
    #[cfg(feature = "std")]
    pub fn render_detail(&mut self) -> Result<RenderOutput, String> {
        self.render_detail_internal()
    }

    /// Render at a specific max dimension, returning display-packed RGBA8 pixels.
    #[cfg(feature = "std")]
    pub fn render_at_size(&mut self, max_dim: u32) -> Result<RenderOutput, String> {
        let mat = self.render_at_size_native(max_dim, true)?;
        Ok(RenderOutput {
            width: mat.width(),
            height: mat.height(),
            data: pack_display_rgba(&mat, self.display.is_display_p3()),
        })
    }

    /// Render at a specific max dimension, retaining the native `zenpixels 0.6` format
    /// (HDR / 16-bit / wide-gamut) for high-fidelity export.
    #[cfg(feature = "std")]
    fn render_at_size_native(
        &mut self,
        max_dim: u32,
        apply_display_tonemap: bool,
    ) -> Result<MaterializedSource, String> {
        let source = self.source_box()?;
        let info = make_source_info_rich(
            &source,
            self.metadata.as_ref(),
            self.source_is_hdr,
            self.source_has_gain_map,
            self.source_exif_orientation,
        );
        let adj = self.adjustments.to_pipeline_format(&self.schema);

        let mut nodes: Vec<Box<dyn zennode::NodeInstance>> = Vec::new();

        // Geometry edits first
        crate::pipeline::geometry_to_nodes(&self.geometry, self.metadata.as_ref(), &mut nodes);

        // Then constrain to export size
        if max_dim > 0 && (self.source_width > max_dim || self.source_height > max_dim) {
            nodes.push(Box::new(zenpipe::zennode_defs::Constrain {
                w: Some(max_dim),
                h: Some(max_dim),
                mode: "within".into(),
                ..Default::default()
            }));
        }

        crate::pipeline::append_film_look(
            &mut nodes,
            &adj,
            self.adjustments.film_preset.as_deref(),
            self.adjustments.film_preset_intensity,
        );
        crate::pipeline::append_filter_nodes(&mut nodes, &adj);
        if apply_display_tonemap {
            if let Some(tm_node) = self.display.to_tonemap_node(self.source_is_hdr) {
                nodes.push(Box::new(tm_node));
            }
        }

        let converters: &[&dyn zenpipe::bridge::NodeConverter] =
            &[&crate::pipeline::FILTERS_CONVERTER];
        let config = ProcessConfig::new(&nodes, &info).with_converters(converters);

        self.overview_cancel.store(true, Ordering::Relaxed);
        let fresh = Arc::new(AtomicBool::new(false));
        self.overview_cancel = Arc::clone(&fresh);
        let stop = CombinedStop {
            local: fresh,
            external: self.external_stop.clone(),
        };

        let output = self
            .overview_session
            .stream_with_pulse(
                source,
                &config,
                None,
                self.source_hash,
                Some(&zencodec::how_far::StopOnly::borrowed(&stop)),
            )
            .map_err(|e| format!("render: {e}"))?;

        MaterializedSource::from_source_with_pulse(
            output.source,
            Some(&zencodec::how_far::StopOnly::borrowed(&stop)),
        )
        .map_err(|e| format!("materialize: {e}"))
    }

    /// Render all film preset thumbnails.
    #[cfg(feature = "std")]
    pub fn render_preset_thumbnails(
        &mut self,
        thumb_size: u32,
    ) -> Vec<(String, String, Result<RenderOutput, String>)> {
        zenfilters::filters::FilmPreset::ALL
            .iter()
            .map(|preset| {
                let result = self.render_single_preset(preset.id(), thumb_size);
                (preset.id().to_string(), preset.name().to_string(), result)
            })
            .collect()
    }

    /// List all available film preset IDs and names.
    #[cfg(feature = "std")]
    pub fn list_presets() -> Vec<(String, String)> {
        zenfilters::filters::FilmPreset::ALL
            .iter()
            .map(|p| (p.id().to_string(), p.name().to_string()))
            .collect()
    }

    #[cfg(feature = "std")]
    fn preset_list_json() -> String {
        let presets = Self::list_presets();
        let entries: Vec<serde_json::Value> = presets
            .into_iter()
            .map(|(id, name)| serde_json::json!({"id": id, "name": name}))
            .collect();
        serde_json::to_string(&entries).unwrap_or_else(|_| "[]".into())
    }

    // ─── Encoding ───

    /// Encode at overview size for inline preview in the export modal.
    #[cfg(feature = "encode")]
    pub fn encode_preview(&mut self) -> Result<EncodeResult, String> {
        self.encode_at_overview_size(&self.export.format.clone(), &self.export.options.clone())
    }

    /// Encode at full resolution for download.
    #[cfg(feature = "encode")]
    pub fn encode_full(&mut self) -> Result<EncodeResult, String> {
        let max_dim = self.export.max_dim();
        let format = self.export.format.clone();
        let options = self.export.options.clone();
        self.encode_at_size(max_dim, &format, &options)
    }

    /// Encode at overview size with specific format and options.
    #[cfg(feature = "encode")]
    pub fn encode_at_overview_size(
        &mut self,
        format: &str,
        options: &serde_json::Value,
    ) -> Result<EncodeResult, String> {
        self.encode_at_size(self.overview_max, format, options)
    }

    /// Encode at requested size with specific format and options.
    #[cfg(feature = "encode")]
    pub fn encode_at_size(
        &mut self,
        max_dim: u32,
        format: &str,
        options: &serde_json::Value,
    ) -> Result<EncodeResult, String> {
        let adj = self.adjustments.to_pipeline_format(&self.schema);
        let key = pre_encode_key(
            &adj,
            self.adjustments.film_preset.as_deref(),
            &self.geometry,
            &self.display,
            max_dim,
        );

        if let Some(ref cache) = self.pre_encode_cache {
            if cache.key == key {
                return encode_rendered_source(
                    &cache.source,
                    &self.export,
                    &self.display,
                    format,
                    options,
                    self.metadata.as_ref(),
                );
            }
        }

        let rendered = self.render_at_size_native(max_dim, false)?;
        let res = encode_rendered_source(
            &rendered,
            &self.export,
            &self.display,
            format,
            options,
            self.metadata.as_ref(),
        );
        self.pre_encode_cache = Some(PreEncodeCache {
            key,
            source: rendered,
        });
        res
    }

    // ─── Cancellation ───

    /// Cancel any in-progress overview render.
    pub fn cancel_overview(&self) {
        self.overview_cancel.store(true, Ordering::Relaxed);
    }

    /// Cancel any in-progress detail render.
    pub fn cancel_detail(&self) {
        self.detail_cancel.store(true, Ordering::Relaxed);
    }

    // ─── History ───

    /// Push the current adjustments onto the undo stack.
    /// Call this after a logical edit completes (e.g. slider release).
    pub fn push_history(&mut self) {
        self.history.push(self.adjustments.snapshot());
    }

    // ─── Recipe ───

    /// Save current state as a recipe.
    pub fn save_recipe(&self, name: Option<String>) -> crate::model::Recipe {
        crate::model::recipe::snapshot_recipe(&self.geometry, &self.adjustments, &self.export, name)
    }

    /// Apply a recipe, overwriting current adjustments, geometry, and export.
    pub fn apply_recipe(&mut self, recipe: &crate::model::Recipe) {
        // Geometry
        self.geometry = recipe.geometry.clone();

        // Adjustments: set from recipe's flat map
        for (key, val) in &recipe.adjustments {
            match val {
                crate::model::adjustment::ParamValue::Number(n) => {
                    self.adjustments.set(key, *n);
                }
                crate::model::adjustment::ParamValue::Bool(b) => {
                    self.adjustments.set_bool(key, *b);
                }
            }
        }

        // Film preset
        self.adjustments.film_preset = recipe.film_preset.clone();
        self.adjustments.film_preset_intensity = recipe.film_preset_intensity;

        // Export (only override fields present in recipe)
        recipe.apply_export(&mut self.export);

        #[cfg(feature = "encode")]
        {
            self.pre_encode_cache = None;
        }
    }

    // ─── Internal rendering methods ───

    #[cfg(feature = "std")]
    fn render_overview_internal(&mut self) -> Result<RenderOutput, String> {
        let mat = self.render_at_size_native(self.overview_max, true)?;
        Ok(RenderOutput {
            width: mat.width(),
            height: mat.height(),
            data: pack_display_rgba(&mat, self.display.is_display_p3()),
        })
    }

    #[cfg(feature = "std")]
    fn render_detail_internal(&mut self) -> Result<RenderOutput, String> {
        let source = self.source_box()?;
        let info = make_source_info_rich(
            &source,
            self.metadata.as_ref(),
            self.source_is_hdr,
            self.source_has_gain_map,
            self.source_exif_orientation,
        );
        let adj = self.adjustments.to_pipeline_format(&self.schema);

        let mut nodes: Vec<Box<dyn zennode::NodeInstance>> = Vec::new();

        // Geometry edits first (orient → crop → rotate → flip → pad)
        crate::pipeline::geometry_to_nodes(&self.geometry, self.metadata.as_ref(), &mut nodes);

        // Then viewport crop (the detail region the user is looking at)
        let (crop_x, crop_y, crop_w, crop_h) = self.region.to_crop_pixels();
        nodes.push(Box::new(zenpipe::zennode_defs::Crop {
            x: crop_x,
            y: crop_y,
            w: crop_w,
            h: crop_h,
        }));

        if crop_w > self.detail_max || crop_h > self.detail_max {
            nodes.push(Box::new(zenpipe::zennode_defs::Constrain {
                w: Some(self.detail_max),
                h: Some(self.detail_max),
                mode: "within".into(),
                ..Default::default()
            }));
        }

        crate::pipeline::append_film_look(
            &mut nodes,
            &adj,
            self.adjustments.film_preset.as_deref(),
            self.adjustments.film_preset_intensity,
        );
        crate::pipeline::append_filter_nodes(&mut nodes, &adj);
        if let Some(tm_node) = self.display.to_tonemap_node(self.source_is_hdr) {
            nodes.push(Box::new(tm_node));
        }

        let converters: &[&dyn zenpipe::bridge::NodeConverter] =
            &[&crate::pipeline::FILTERS_CONVERTER];
        let config = ProcessConfig::new(&nodes, &info).with_converters(converters);

        let region_hash = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            self.source_hash.hash(&mut h);
            crop_x.hash(&mut h);
            crop_y.hash(&mut h);
            crop_w.hash(&mut h);
            crop_h.hash(&mut h);
            h.finish()
        };

        self.detail_cancel.store(true, Ordering::Relaxed);
        let fresh = Arc::new(AtomicBool::new(false));
        self.detail_cancel = Arc::clone(&fresh);
        let stop = CombinedStop {
            local: fresh,
            external: self.external_stop.clone(),
        };

        let output = self
            .detail_session
            .stream_with_pulse(
                source,
                &config,
                None,
                region_hash,
                Some(&zencodec::how_far::StopOnly::borrowed(&stop)),
            )
            .map_err(|e| format!("detail render: {e}"))?;

        let mat = MaterializedSource::from_source_with_pulse(
            output.source,
            Some(&zencodec::how_far::StopOnly::borrowed(&stop)),
        )
        .map_err(|e| format!("detail materialize: {e}"))?;

        Ok(RenderOutput {
            width: mat.width(),
            height: mat.height(),
            data: pack_display_rgba(&mat, self.display.is_display_p3()),
        })
    }

    #[cfg(feature = "std")]
    fn render_single_preset(
        &mut self,
        preset_id: &str,
        thumb_size: u32,
    ) -> Result<RenderOutput, String> {
        let source = self.source_box()?;
        let info = make_source_info_rich(
            &source,
            self.metadata.as_ref(),
            self.source_is_hdr,
            self.source_has_gain_map,
            self.source_exif_orientation,
        );

        let mut nodes: Vec<Box<dyn zennode::NodeInstance>> = vec![
            Box::new(zenpipe::zennode_defs::Constrain {
                w: Some(thumb_size),
                h: Some(thumb_size),
                mode: "within".into(),
                ..Default::default()
            }),
            Box::new(zenfilters::zennode_defs::FilmLook {
                preset: preset_id.to_string(),
                strength: 1.0,
            }),
        ];
        if let Some(tm_node) = self.display.to_tonemap_node(self.source_is_hdr) {
            nodes.push(Box::new(tm_node));
        }

        let converters: &[&dyn zenpipe::bridge::NodeConverter] =
            &[&crate::pipeline::FILTERS_CONVERTER];
        let config = ProcessConfig::new(&nodes, &info).with_converters(converters);

        let output = self
            .overview_session
            .stream(source, &config, None, self.source_hash)
            .map_err(|e| format!("preset {preset_id}: {e}"))?;

        let mat = MaterializedSource::from_source(output.source)
            .map_err(|e| format!("preset {preset_id} materialize: {e}"))?;

        Ok(RenderOutput {
            width: mat.width(),
            height: mat.height(),
            data: pack_display_rgba(&mat, self.display.is_display_p3()),
        })
    }

    fn source_box(&self) -> Result<Box<MaterializedSource>, String> {
        self.source_pixels
            .as_ref()
            .map(|s| Box::new(s.clone()))
            .ok_or_else(|| "No source image loaded".to_string())
    }
}

fn compute_hash(width: u32, height: u32, format: Option<zencodec::ImageFormat>) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    if let Some(f) = format {
        b"native".hash(&mut h);
        f.extension().hash(&mut h);
    }
    width.hash(&mut h);
    height.hash(&mut h);
    h.finish()
}

#[cfg(feature = "encode")]
fn pre_encode_key(
    adjustments: &BTreeMap<String, serde_json::Value>,
    film_preset: Option<&str>,
    geometry: &crate::model::GeometryModel,
    display: &DisplayModel,
    max_dim: u32,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    for (k, v) in adjustments {
        k.hash(&mut h);
        v.to_string().hash(&mut h);
    }
    film_preset.hash(&mut h);
    serde_json::to_string(geometry)
        .unwrap_or_default()
        .hash(&mut h);
    serde_json::to_string(display)
        .unwrap_or_default()
        .hash(&mut h);
    max_dim.hash(&mut h);
    h.finish()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn solid_rgba(w: u32, h: u32, r: u8, g: u8, b: u8) -> Vec<u8> {
        let mut data = vec![0u8; (w * h * 4) as usize];
        for pixel in data.chunks_exact_mut(4) {
            pixel[0] = r;
            pixel[1] = g;
            pixel[2] = b;
            pixel[3] = 255;
        }
        data
    }

    #[test]
    fn editor_init_and_render() {
        let pixels = solid_rgba(200, 150, 128, 128, 128);
        let mut state = EditorState::new(512, 800);
        state.init_from_rgba(pixels, 200, 150);
        assert_eq!(state.source_width(), 200);
        assert_eq!(state.source_height(), 150);
        assert!(state.has_source());

        let out = state.render_overview().unwrap();
        assert!(out.width <= 200);
        assert!(out.height <= 200);
        assert_eq!(out.data.len(), (out.width * out.height * 4) as usize);
    }

    #[test]
    fn dispatch_set_param_marks_dirty() {
        let pixels = solid_rgba(100, 100, 128, 128, 128);
        let mut state = EditorState::new(100, 100);
        state.init_from_rgba(pixels, 100, 100);

        // Clear the initial dirty flag
        let _ = state.render_if_needed();
        assert!(!state.render_needed());

        let updates = state.dispatch(Command::SetParam {
            key: "zenfilters.exposure.stops".into(),
            value: 1.0,
        });

        assert!(state.render_needed());
        assert!(
            updates
                .iter()
                .any(|u| matches!(u, ViewUpdate::RenderNeeded))
        );
    }

    #[test]
    fn render_with_filter() {
        let pixels = solid_rgba(400, 300, 128, 128, 128);
        let mut state = EditorState::new(200, 400);
        state.init_from_rgba(pixels, 400, 300);

        state.adjustments.set("zenfilters.exposure.stops", 1.0);
        state.render_needed = true;

        let updates = state.render_if_needed().unwrap();
        assert!(
            updates
                .iter()
                .any(|u| matches!(u, ViewUpdate::OverviewPixels { .. }))
        );
        assert!(
            updates
                .iter()
                .any(|u| matches!(u, ViewUpdate::DetailPixels { .. }))
        );
    }

    #[test]
    fn render_overview_cache_hit() {
        let pixels = solid_rgba(400, 300, 128, 128, 128);
        let mut state = EditorState::new(200, 400);
        state.init_from_rgba(pixels, 400, 300);

        state.adjustments.set("zenfilters.exposure.stops", 0.5);
        let _out1 = state.render_overview().unwrap();
        assert_eq!(state.overview_session.cache_len(), 1);

        state.adjustments.set("zenfilters.exposure.stops", 1.0);
        let _out2 = state.render_overview().unwrap();
        assert_eq!(state.overview_session.cache_len(), 1);
    }

    #[test]
    fn render_detail_default_region() {
        let pixels = solid_rgba(400, 300, 128, 128, 128);
        let mut state = EditorState::new(200, 400);
        state.init_from_rgba(pixels, 400, 300);

        let out = state.render_detail().unwrap();
        assert!(out.width > 0);
        assert!(out.height > 0);
    }

    #[test]
    fn cancel_then_render_succeeds() {
        let pixels = solid_rgba(400, 300, 128, 128, 128);
        let mut state = EditorState::new(200, 400);
        state.init_from_rgba(pixels, 400, 300);

        state.adjustments.set("zenfilters.exposure.stops", 0.5);
        state.cancel_overview();

        let result = state.render_overview();
        assert!(result.is_ok(), "render after cancel should succeed");
    }

    #[test]
    fn dispatch_reset_all() {
        let mut state = EditorState::new(100, 100);
        state.init_from_rgba(solid_rgba(100, 100, 128, 128, 128), 100, 100);
        state.adjustments.set("zenfilters.exposure.stops", 1.5);

        let updates = state.dispatch(Command::ResetAll);
        assert!(
            updates
                .iter()
                .any(|u| matches!(u, ViewUpdate::AllParamsReset))
        );
    }

    #[test]
    fn dispatch_set_region() {
        let mut state = EditorState::new(100, 100);
        state.init_from_rgba(solid_rgba(100, 100, 128, 128, 128), 100, 100);

        let updates = state.dispatch(Command::SetRegion {
            x: 0.1,
            y: 0.2,
            w: 0.3,
            h: 0.4,
        });

        assert!(
            updates
                .iter()
                .any(|u| matches!(u, ViewUpdate::RegionChanged { .. }))
        );
        assert!((state.region.x - 0.1).abs() < 1e-6);
    }

    #[test]
    fn undo_redo() {
        let mut state = EditorState::new(100, 100);
        state.init_from_rgba(solid_rgba(100, 100, 128, 128, 128), 100, 100);

        // Push initial state, then modify and push again
        state.push_history(); // snapshot 0: initial
        state.adjustments.set("zenfilters.exposure.stops", 1.0);
        state.push_history(); // snapshot 1: with exposure

        // Undo should revert to snapshot 0
        let updates = state.dispatch(Command::Undo);
        assert!(updates.iter().any(|u| matches!(
            u,
            ViewUpdate::HistoryChanged {
                can_undo: false,
                can_redo: true,
            }
        )));

        // Redo should restore snapshot 1
        let updates = state.dispatch(Command::Redo);
        assert!(updates.iter().any(|u| matches!(
            u,
            ViewUpdate::HistoryChanged {
                can_undo: true,
                can_redo: false,
            }
        )));
    }

    #[cfg(feature = "encode")]
    #[test]
    fn encode_jpeg() {
        let mut state = EditorState::new(100, 100);
        state.init_from_rgba(solid_rgba(64, 48, 128, 64, 200), 64, 48);

        state.export.format = "jpeg".to_string();
        state.export.options = serde_json::json!({"quality": 85});

        let result = state.encode_preview().unwrap();
        assert_eq!(&result.data[..2], &[0xFF, 0xD8]);
    }

    #[test]
    fn recipe_save_load_round_trip() {
        let mut state = EditorState::new(100, 100);
        state.init_from_rgba(solid_rgba(100, 100, 128, 128, 128), 100, 100);

        // Set some adjustments
        state.adjustments.set("zenfilters.exposure.stops", 1.5);
        state.adjustments.film_preset = Some("portra".into());
        state.adjustments.film_preset_intensity = 0.8;
        state.geometry.flip_h = true;
        state.export.hdr_mode = crate::model::export::HdrMode::Tonemap;

        // Save recipe
        let updates = state.dispatch(Command::SaveRecipe {
            name: Some("test".into()),
        });
        let json = match &updates[0] {
            ViewUpdate::RecipeSaved { json } => json.clone(),
            other => panic!("expected RecipeSaved, got {other:?}"),
        };

        // Reset everything
        state.dispatch(Command::ResetAll);
        state.geometry = crate::model::GeometryModel::default();
        state.export.hdr_mode = crate::model::export::HdrMode::Preserve;

        // Load recipe
        let updates = state.dispatch(Command::LoadRecipe { json });
        assert!(
            updates
                .iter()
                .any(|u| matches!(u, ViewUpdate::RecipeLoaded))
        );

        // Verify state was restored
        assert!(state.geometry.flip_h);
        assert_eq!(state.adjustments.film_preset.as_deref(), Some("portra"));
        assert_eq!(
            state.export.hdr_mode,
            crate::model::export::HdrMode::Tonemap
        );
    }

    #[test]
    fn dispatch_geometry_commands() {
        let mut state = EditorState::new(100, 100);
        state.init_from_rgba(solid_rgba(100, 100, 128, 128, 128), 100, 100);

        let updates = state.dispatch(Command::SetCrop {
            crop: crate::model::geometry::CropMode::Percent {
                x: 0.1,
                y: 0.1,
                w: 0.8,
                h: 0.8,
            },
        });
        assert!(
            updates
                .iter()
                .any(|u| matches!(u, ViewUpdate::GeometryChanged))
        );
        assert!(state.render_needed());

        let updates = state.dispatch(Command::SetFlip {
            horizontal: true,
            vertical: false,
        });
        assert!(
            updates
                .iter()
                .any(|u| matches!(u, ViewUpdate::GeometryChanged))
        );
        assert!(state.geometry.flip_h);
        assert!(!state.geometry.flip_v);
    }

    #[test]
    fn geometry_flows_through_pipeline() {
        // Verify that geometry edits actually affect the rendered output.
        // A 200x100 image with flip_h + cardinal rotation 90 should produce
        // a different pixel layout than without geometry.
        let mut state = EditorState::new(200, 200);
        state.init_from_rgba(solid_rgba(200, 100, 128, 128, 128), 200, 100);

        // Render without geometry
        let out_plain = state.render_overview().unwrap();
        let plain_w = out_plain.width;
        let plain_h = out_plain.height;

        // Apply 90° rotation — should swap dimensions
        state.geometry.rotation = crate::model::geometry::RotationMode::Cardinal { degrees: 90 };
        let out_rotated = state.render_overview().unwrap();

        // After 90° rotation of 200x100, the image is 100x200.
        // Constrained to 200x200, it stays 100x200.
        assert_ne!(
            (plain_w, plain_h),
            (out_rotated.width, out_rotated.height),
            "90° rotation should change output dimensions"
        );
    }

    #[cfg(all(feature = "decode", feature = "encode"))]
    #[test]
    fn hdr_pq_png_roundtrip_agx_p3_ultrahdr_and_canonical_json() {
        use zenpixels::{
            AlphaMode, ColorSpace, DiffuseWhite, PixelBuf, PixelFormat, Primaries, SampleLayout,
            SignalRange, Transfer,
        };

        // Build a 16-bit BT.2020 PQ HDR PNG with a bright highlight ramp.
        let pq_fmt = PixelFormat::new(
            SampleLayout::RGB16,
            ColorSpace::rgb(
                Primaries::Bt2020,
                Transfer::Pq,
                SignalRange::Full,
                AlphaMode::None,
                Some(DiffuseWhite::BT2408),
            ),
        )
        .unwrap();
        let mut buf = PixelBuf::new_raw_zeroed(32, 16, pq_fmt).unwrap();
        let mut view = buf.as_view_mut();
        for y in 0..16 {
            let row = view.row_as_mut::<[u16; 3]>(y).unwrap();
            for (x, px) in row.iter_mut().enumerate() {
                // PQ ~0.58 is ~203 nits, ~0.75 is ~1000 nits
                let v = (20000 + x * 1000).min(60000) as u16;
                *px = [v, (v as u32 * 8 / 10) as u16, (v as u32 * 5 / 10) as u16];
            }
        }
        let mut meta = zencodec::Metadata::default();
        meta.exif = Some(Arc::from(b"Exif\0\0MM\0*\0\0\0\x08\0\0".as_slice()));
        let png_bytes = zencodecs::EncodeRequest::new(zencodec::ImageFormat::Png)
            .with_metadata(meta)
            .encode(buf.as_view())
            .unwrap()
            .into_vec();

        let mut state = EditorState::new(64, 64);
        let info = state.init_from_bytes(&png_bytes).unwrap();
        assert!(info.is_hdr, "PQ PNG should decode with is_hdr = true");
        assert!(state.is_hdr());

        // Render with custom AgX to sRGB and Display P3
        let mut disp = DisplayModel {
            method: "agx_custom".into(),
            power: [1.25; 3],
            saturation: 1.15,
            ..Default::default()
        };
        state.dispatch(Command::SetDisplay {
            display: disp.clone(),
        });
        let srgb_out = state.render_overview().unwrap();
        assert_eq!(
            srgb_out.data.len(),
            (srgb_out.width * srgb_out.height * 4) as usize
        );

        disp.canvas_color_space = "display_p3".into();
        state.dispatch(Command::SetDisplay { display: disp });
        let p3_out = state.render_overview().unwrap();
        assert_eq!(p3_out.data.len(), srgb_out.data.len());
        assert_ne!(
            p3_out.data, srgb_out.data,
            "Display P3 canvas conversion should differ from sRGB for saturated BT.2020 colors"
        );

        // Curve sampler returns finite 13-channel entries
        let curve = state.sample_display_curve();
        assert!(!curve.is_empty());
        assert!(curve.iter().all(|row| row.iter().all(|v| v.is_finite())));

        // Export SDR tone-mapped JPEG with EXIF stripped
        state.export.format = "jpeg".into();
        state.export.hdr_mode = crate::model::export::HdrMode::Tonemap;
        state.export.metadata_policy = crate::model::export::MetadataPolicy::Strip(vec![
            crate::model::export::MetadataKind::Exif,
        ]);
        let jpeg = state.encode_preview().unwrap();
        assert_eq!(&jpeg.data[..2], &[0xFF, 0xD8]);
        let decoded_jpeg = crate::decode::decode_native(&jpeg.data).unwrap();
        assert!(
            decoded_jpeg.metadata.exif.is_none(),
            "EXIF should be stripped by MetadataPolicy::Strip([Exif])"
        );

        // Export HDR 16-bit PNG preserving HDR
        state.export.format = "png".into();
        state.export.hdr_mode = crate::model::export::HdrMode::Preserve;
        state.export.colorspace = crate::model::export::ColorspaceTarget::Rec2020;
        state.export.transfer_function = crate::model::export::TransferFunction::Pq;
        state.export.bit_depth = 16;
        let hdr_png = state.encode_preview().unwrap();
        let decoded_hdr = crate::decode::decode_native(&hdr_png.data).unwrap();
        assert!(
            decoded_hdr.is_hdr,
            "exported 16-bit PQ PNG should remain HDR"
        );

        // Export UltraHDR JPEG via zentone LumaGainMapSplitter
        state.export.format = "jpeg".into();
        state.export.hdr_mode = crate::model::export::HdrMode::Reconstruct;
        let uhdr = state.encode_preview().unwrap();
        assert_eq!(&uhdr.data[..2], &[0xFF, 0xD8]);
        let decoded_uhdr = crate::decode::decode_native(&uhdr.data).unwrap();
        assert!(
            decoded_uhdr.has_gain_map,
            "HdrMode::Reconstruct JPEG should embed an ISO 21496-1 gain map"
        );

        // Canonical JSON v1 export
        let canonical = state.to_canonical_json();
        let parsed: serde_json::Value = serde_json::from_str(&canonical).unwrap();
        let steps = parsed["steps"].as_array().unwrap();
        assert!(steps.iter().any(|s| s.get("tone_map").is_some()));
    }

    #[test]
    fn external_stop_cancels_render() {
        struct AlwaysCancel;
        impl enough::Stop for AlwaysCancel {
            fn check(&self) -> Result<(), enough::StopReason> {
                Err(enough::StopReason::Cancelled)
            }
        }
        let mut state = EditorState::new(128, 128);
        state.init_from_rgba(solid_rgba(128, 128, 100, 120, 140), 128, 128);
        state.adjustments.set("zenfilters.exposure.stops", 0.5);
        state.set_external_stop(Some(Arc::new(AlwaysCancel)));
        let res = state.render_overview();
        assert!(res.is_err(), "pre-tripped external stop must cancel render");
    }

    #[test]
    fn arbitrary_rotation_crops_cleanly_and_auto_enhance_renders() {
        let mut pixels = vec![0u8; 160 * 120 * 4];
        for y in 0..120u32 {
            for x in 0..160u32 {
                let i = ((y * 160 + x) * 4) as usize;
                pixels[i] = ((x * 255) / 159) as u8;
                pixels[i + 1] = ((y * 200) / 119) as u8;
                pixels[i + 2] = 90;
                pixels[i + 3] = 255;
            }
        }
        let mut state = EditorState::new(160, 160);
        state.init_from_rgba(pixels, 160, 120);
        let plain = state.render_overview().unwrap();
        assert_eq!((plain.width, plain.height), (160, 120));

        // Arbitrary 7.5° straighten with Crop border shrinks to largest inscribed rect
        state.dispatch(Command::SetRotation {
            rotation: crate::model::geometry::RotationMode::Arbitrary {
                degrees: 7.5,
                border: crate::model::geometry::RotationBorder::Crop,
            },
        });
        let rotated = state.render_overview().unwrap();
        assert!(
            rotated.width < plain.width && rotated.height < plain.height,
            "7.5° Crop rotation should shrink to inscribed rect, got {}x{}",
            rotated.width,
            rotated.height
        );

        let canonical = state.to_canonical_json();
        assert!(
            canonical.contains("zenfilters.rotate"),
            "canonical JSON should include zenfilters.rotate step"
        );

        // One-tap AutoEnhance sets adjustments and renders distinct pixels
        let before = rotated.data.clone();
        let updates = state.dispatch(Command::AutoEnhance);
        assert!(
            updates
                .iter()
                .any(|u| matches!(u, ViewUpdate::RenderNeeded))
        );
        let enhanced = state.render_overview().unwrap();
        assert_ne!(
            enhanced.data, before,
            "AutoEnhance should change rendered pixels"
        );
    }
}
