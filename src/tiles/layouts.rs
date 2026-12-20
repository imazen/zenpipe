use super::*;

// ─── Layouts ───

/// Names tiles and writes the descriptor for one viewer format. Paths are
/// `/`-separated and relative to the [`TileStore`] root.
pub trait TileLayout: Send {
    /// Reject a geometry the viewer format cannot read.
    fn validate(&self, _levels: &[LevelInfo], _config: TilePyramidConfig) -> PipeResult<()> {
        Ok(())
    }

    /// Relative path for the tile at `key`. `levels` is apex-first,
    /// `image` the source size (before padding).
    fn tile_path(
        &self,
        key: TileKey,
        tile: (u32, u32),
        levels: &[LevelInfo],
        config: TilePyramidConfig,
        image: (u32, u32),
    ) -> String;

    /// Descriptor file(s) as `(relative path, bytes)`, written at finish.
    fn descriptors(
        &self,
        levels: &[LevelInfo],
        config: TilePyramidConfig,
        image: (u32, u32),
        tiles_written: u64,
    ) -> Vec<(String, Vec<u8>)>;
}

/// Deep Zoom: `{name}.dzi` + `{name}_files/{level}/{col}_{row}.{ext}`
/// (OpenSeadragon). Needs [`PyramidGeometry::ToOnePixel`].
#[derive(Clone, Debug)]
pub struct DziLayout {
    /// Base name (`{name}.dzi`, `{name}_files/`).
    pub name: String,
    /// Tile extension recorded in the descriptor (`jpeg`, `png`, `webp`).
    pub ext: String,
}

impl DziLayout {
    /// `{name}.dzi` with `{ext}` tiles.
    pub fn new(name: impl Into<String>, ext: impl Into<String>) -> Self {
        Self {
            name: name.into(),
            ext: ext.into(),
        }
    }
}

impl TileLayout for DziLayout {
    fn validate(&self, _levels: &[LevelInfo], config: TilePyramidConfig) -> PipeResult<()> {
        if config.geometry != PyramidGeometry::ToOnePixel {
            return Err(at!(PipeError::Op(String::from(
                "DziLayout needs PyramidGeometry::ToOnePixel (TilePyramidConfig::dzi)"
            ))));
        }
        Ok(())
    }

    fn tile_path(
        &self,
        (level, col, row): TileKey,
        _tile: (u32, u32),
        _levels: &[LevelInfo],
        _config: TilePyramidConfig,
        _image: (u32, u32),
    ) -> String {
        alloc::format!("{}_files/{level}/{col}_{row}.{}", self.name, self.ext)
    }

    fn descriptors(
        &self,
        levels: &[LevelInfo],
        config: TilePyramidConfig,
        _image: (u32, u32),
        _tiles_written: u64,
    ) -> Vec<(String, Vec<u8>)> {
        let full = levels.last().copied().unwrap_or(LevelInfo {
            level: 0,
            width: 0,
            height: 0,
        });
        let xml = alloc::format!(
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<Image xmlns=\"http://schemas.microsoft.com/deepzoom/2008\" Format=\"{}\" Overlap=\"{}\" TileSize=\"{}\">\n  <Size Height=\"{}\" Width=\"{}\"/>\n</Image>\n",
            self.ext,
            config.overlap,
            config.tile_size,
            full.height,
            full.width
        );
        vec![(alloc::format!("{}.dzi", self.name), xml.into_bytes())]
    }
}

/// IIIF Image API 3.0 level-0 static tiles:
/// `{id}/{x},{y},{w},{h}/{tw},{th}/0/default.{ext}` + `{id}/info.json`.
/// Region coordinates are full-resolution pixels, size the tile's own
/// pixels (libvips `dzsave --layout iiif3` convention). Needs overlap 0 and
/// [`PyramidGeometry::ToOnePixel`].
#[derive(Clone, Debug)]
pub struct Iiif3Layout {
    /// Directory / service id segment (`{id}/info.json`).
    pub id: String,
    /// Tile extension (`jpg`, `png`, `webp`).
    pub ext: String,
    /// Absolute service id written to `info.json` (`"id"`); defaults to
    /// `id` when `None`.
    pub service_id: Option<String>,
}

impl Iiif3Layout {
    /// Tiles under `{id}/`, `{ext}` tiles.
    pub fn new(id: impl Into<String>, ext: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            ext: ext.into(),
            service_id: None,
        }
    }

    /// The absolute `id` URL to record in `info.json`.
    pub fn with_service_id(mut self, service_id: impl Into<String>) -> Self {
        self.service_id = Some(service_id.into());
        self
    }
}

impl TileLayout for Iiif3Layout {
    fn validate(&self, _levels: &[LevelInfo], config: TilePyramidConfig) -> PipeResult<()> {
        if config.overlap != 0 || config.geometry != PyramidGeometry::ToOnePixel {
            return Err(at!(PipeError::Op(String::from(
                "Iiif3Layout needs overlap 0 and PyramidGeometry::ToOnePixel (TilePyramidConfig::iiif)"
            ))));
        }
        Ok(())
    }

    fn tile_path(
        &self,
        (level, col, row): TileKey,
        (tw, th): (u32, u32),
        levels: &[LevelInfo],
        config: TilePyramidConfig,
        (img_w, img_h): (u32, u32),
    ) -> String {
        let n = levels.len() as u32 - 1;
        let scale = 1u64 << (n - level);
        let t = u64::from(config.tile_size);
        let x = u64::from(col) * t * scale;
        let y = u64::from(row) * t * scale;
        let w = (t * scale).min(u64::from(img_w).saturating_sub(x));
        let h = (t * scale).min(u64::from(img_h).saturating_sub(y));
        alloc::format!(
            "{}/{x},{y},{w},{h}/{tw},{th}/0/default.{}",
            self.id,
            self.ext
        )
    }

    fn descriptors(
        &self,
        levels: &[LevelInfo],
        config: TilePyramidConfig,
        (img_w, img_h): (u32, u32),
        _tiles_written: u64,
    ) -> Vec<(String, Vec<u8>)> {
        let n = levels.len() as u32 - 1;
        let sizes: Vec<String> = levels
            .iter()
            .map(|l| alloc::format!("{{\"width\":{},\"height\":{}}}", l.width, l.height))
            .collect();
        let scales: Vec<String> = (0..=n).map(|k| alloc::format!("{}", 1u64 << k)).collect();
        let id = self.service_id.as_deref().unwrap_or(&self.id);
        let json = alloc::format!(
            "{{\"@context\":\"http://iiif.io/api/image/3/context.json\",\"id\":\"{}\",\"type\":\"ImageService3\",\"protocol\":\"http://iiif.io/api/image\",\"profile\":\"level0\",\"width\":{},\"height\":{},\"sizes\":[{}],\"tiles\":[{{\"width\":{},\"height\":{},\"scaleFactors\":[{}]}}],\"preferredFormats\":[\"{}\"]}}\n",
            json_escape(id),
            img_w,
            img_h,
            sizes.join(","),
            config.tile_size,
            config.tile_size,
            scales.join(","),
            self.ext
        );
        vec![(alloc::format!("{}/info.json", self.id), json.into_bytes())]
    }
}

fn json_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if (c as u32) < 0x20 => out.push_str(&alloc::format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

/// Google Maps XYZ: `{z}/{y}/{x}.{ext}`, `z = 0` the single apex tile.
/// Needs [`PyramidGeometry::PaddedSquare`] and overlap 0 (every tile is a
/// complete `tile_size` square). No descriptor.
#[derive(Clone, Debug)]
pub struct GoogleMapsLayout {
    /// Tile extension.
    pub ext: String,
}

impl GoogleMapsLayout {
    /// `{z}/{y}/{x}.{ext}` tiles.
    pub fn new(ext: impl Into<String>) -> Self {
        Self { ext: ext.into() }
    }
}

impl TileLayout for GoogleMapsLayout {
    fn validate(&self, _levels: &[LevelInfo], config: TilePyramidConfig) -> PipeResult<()> {
        if config.overlap != 0 || !matches!(config.geometry, PyramidGeometry::PaddedSquare { .. }) {
            return Err(at!(PipeError::Op(String::from(
                "GoogleMapsLayout needs overlap 0 and PyramidGeometry::PaddedSquare (TilePyramidConfig::google_maps)"
            ))));
        }
        Ok(())
    }

    fn tile_path(
        &self,
        (level, col, row): TileKey,
        _tile: (u32, u32),
        _levels: &[LevelInfo],
        _config: TilePyramidConfig,
        _image: (u32, u32),
    ) -> String {
        alloc::format!("{level}/{row}/{col}.{}", self.ext)
    }

    fn descriptors(
        &self,
        _levels: &[LevelInfo],
        _config: TilePyramidConfig,
        _image: (u32, u32),
        _tiles_written: u64,
    ) -> Vec<(String, Vec<u8>)> {
        Vec::new()
    }
}

/// Zoomify: `TileGroup{n}/{level}-{col}-{row}.{ext}` + `ImageProperties.xml`,
/// tiles numbered sequentially from the apex level in raster order and
/// grouped 256 per `TileGroup`. Needs overlap 0 and
/// [`PyramidGeometry::ToOneTile`].
#[derive(Clone, Debug)]
pub struct ZoomifyLayout {
    /// Tile extension.
    pub ext: String,
}

impl ZoomifyLayout {
    /// `TileGroup{n}/{level}-{col}-{row}.{ext}` tiles.
    pub fn new(ext: impl Into<String>) -> Self {
        Self { ext: ext.into() }
    }

    /// Sequential tile number: every tile of the levels below `level`, then
    /// raster order within the level.
    pub(super) fn tile_number((level, col, row): TileKey, levels: &[LevelInfo], tile: u32) -> u64 {
        let mut n = 0u64;
        for l in levels {
            let (cols, rows) = l.tile_grid(tile);
            if l.level < level {
                n += u64::from(cols) * u64::from(rows);
            } else if l.level == level {
                n += u64::from(row) * u64::from(cols) + u64::from(col);
            }
        }
        n
    }
}

impl TileLayout for ZoomifyLayout {
    fn validate(&self, _levels: &[LevelInfo], config: TilePyramidConfig) -> PipeResult<()> {
        if config.overlap != 0 || config.geometry != PyramidGeometry::ToOneTile {
            return Err(at!(PipeError::Op(String::from(
                "ZoomifyLayout needs overlap 0 and PyramidGeometry::ToOneTile (TilePyramidConfig::zoomify)"
            ))));
        }
        Ok(())
    }

    fn tile_path(
        &self,
        key: TileKey,
        _tile: (u32, u32),
        levels: &[LevelInfo],
        config: TilePyramidConfig,
        _image: (u32, u32),
    ) -> String {
        let n = Self::tile_number(key, levels, config.tile_size);
        let (level, col, row) = key;
        alloc::format!("TileGroup{}/{level}-{col}-{row}.{}", n / 256, self.ext)
    }

    fn descriptors(
        &self,
        levels: &[LevelInfo],
        config: TilePyramidConfig,
        (img_w, img_h): (u32, u32),
        _tiles_written: u64,
    ) -> Vec<(String, Vec<u8>)> {
        let total: u64 = levels
            .iter()
            .map(|l| {
                let (c, r) = l.tile_grid(config.tile_size);
                u64::from(c) * u64::from(r)
            })
            .sum();
        let xml = alloc::format!(
            "<IMAGE_PROPERTIES WIDTH=\"{img_w}\" HEIGHT=\"{img_h}\" NUMTILES=\"{total}\" NUMIMAGES=\"1\" VERSION=\"1.8\" TILESIZE=\"{}\"/>\n",
            config.tile_size
        );
        vec![(String::from("ImageProperties.xml"), xml.into_bytes())]
    }
}
