//! Tile pyramid generation from the streaming strip pipeline (zenpipe#24).
//!
//! [`TilePyramidSink`] consumes full-width strips top to bottom and emits
//! every tile of every pyramid level in that single pass, with RAM bounded
//! by the image *width*, never its height (the libvips `dzsave` shape):
//!
//! 1. Each level keeps a queue of at most `tile_size + 2 × overlap` rows.
//! 2. When the rows a tile row needs have arrived, that tile row is cut
//!    into tiles and handed to the [`TileWriter`]; rows the next tile row
//!    no longer needs are dropped.
//! 3. Every pair of rows is 2×2 box-shrunk into the next level, so one
//!    source strip cascades down to the apex.
//!
//! Buffer bytes ≈ `Σ_levels w_level × (tile_size + 2·overlap) × bpp`
//! ≈ `2 × w × (tile_size + 2·overlap) × bpp` (geometric sum) plus one
//! tile-row scratch — a formula, see
//! [`TilePyramidSink::buffer_bytes_estimate`].
//!
//! Measured (2026-08-28, `examples/tile_pyramid_profile.rs`, release,
//! Apple M4 Pro / macOS 26.5, RGBA8, DZI 254/1, rows generated on the fly
//! so the source holds no frame; the runtime baseline at 256×16 is
//! 0.6 MB peak heap / 2.1 MB RSS). "peak heap" is the high-water mark of
//! live heap from the
//! example's counting global allocator, "max RSS" is `/usr/bin/time -l`:
//!
//! | image         | levels | tiles | peak heap | max RSS  | formula  |
//! |---------------|--------|-------|-----------|----------|----------|
//! | 10 000 × 1000 |   15   |   229 |   29.0 MB |  38.6 MB |  31.1 MB |
//! | 40 000 × 1000 |   17   |   879 |  115.3 MB | 125.4 MB | 123.7 MB |
//! | 100 000 × 600 |   18   |  1785 |  279.8 MB | 298.8 MB | 308.9 MB |
//!
//! Memory tracks the *width*, not the pixel count: the sink never holds
//! more than `tile_size + 2·overlap + 1` rows per level, so a 64 MP
//! 8000 × 8000 image peaks at 25.0 MB while a 60 MP image 100 000 px wide
//! peaks at 280 MB. `heaptrack` on x86_64 Linux agrees with the counting
//! allocator to within 0.1 % on every cell, and attributes 103.29 MB of
//! the 100 000 × 600 peak (36 %) to `row_scratch` alone. Tile size is the
//! memory dial — it is linear, and wall time is flat across it, so
//! halving `tile_size` halves the footprint for free.
//!
//! There is a floor worth knowing: every level's row queue is
//! `tile_size + 2·overlap + 1` rows deep whether or not the level is that
//! tall, so below roughly `2 × tile_size` in both dimensions the pyramid's
//! buffers exceed the frame itself (256 × 256 RGBA8 measures 0.9 MB of
//! sink buffers for a 0.26 MB image). Tiling a thumbnail costs more than
//! decoding it.
//!
//! Re-measure on your platform before quoting a number for a deployment.
//! Full grid, time profile and per-input-class analysis:
//! `benchmarks/tile_pyramid_profile_2026-08-28.md`.
//!
//! # Layouts and stores (`std`)
//!
//! [`PyramidWriter`] is the [`TileWriter`] that turns tiles into files: a
//! [`TileLayout`] names them ([`DziLayout`], [`Iiif3Layout`],
//! [`GoogleMapsLayout`], [`ZoomifyLayout`]) and writes the descriptor
//! (`.dzi`, `info.json`, `ImageProperties.xml`), a [`TileStore`] persists
//! them ([`FsStore`], [`ZipStore`], [`MemoryStore`]), and a caller-supplied
//! encoder turns pixels into bytes (any `zencodecs::EncodeRequest`; the
//! sink has no codec dependency). Tile rows are encoded in parallel with
//! [`PyramidWriter::with_threads`] and near-background tiles skipped with
//! [`PyramidWriter::with_skip_blanks`].
//!
//! Each layout needs a matching [`PyramidGeometry`]: DZI and IIIF halve to
//! 1×1 ([`TilePyramidConfig::dzi`] / [`iiif`](TilePyramidConfig::iiif)),
//! Zoomify stops at the first level that fits one tile
//! ([`zoomify`](TilePyramidConfig::zoomify)), Google Maps pads the image
//! into a `tile × 2^k` square and stops at one tile
//! ([`google_maps`](TilePyramidConfig::google_maps)). [`PyramidWriter`]
//! rejects a mismatched pairing in [`TileWriter::begin`].
//!
//! # Feeding the sink
//!
//! The sink's bounded memory only survives if the *source* streams.
//! [`ImageJob`](crate::job) prefers a row-level decoder and falls back to
//! a whole decoded frame for any codec whose `zencodec` adapter reports
//! `streaming_decoder` unsupported — which today is JXL, TIFF, AVIF
//! and RAW. Measured at 8000 × 8000 RGBA8: 25.0 MB peak heap from a
//! streaming source, 45.2 MB through the real `zenjpeg` row decoder,
//! **280.4 MB** through a full-frame decode.
//! [`TempFileSource`](crate::sources::TempFileSource) replays a
//! materialized frame in 25.0 MB, trading the RAM for disk — but it can
//! only be built once the rows exist, so it does not rescue a codec that
//! had to materialize to produce them.
//!
//! Not yet: tiled-TIFF / mmap input (needs a strip/tile accessor in
//! `zentiff`, which has none on main), group-addressed JXL decode (needs
//! a region or per-group flush in `zenjxl-decoder`, which exposes none),
//! column-parallel execution, PMTiles.
//!
//! # Levels
//!
//! Level numbers count up from the apex: level 0 is the smallest level
//! (1×1 for DZI/IIIF, the one-tile level for Zoomify/Google), `levels - 1`
//! is the full-resolution image; level `k` has `ceil(w / 2^(n-k))` ×
//! `ceil(h / 2^(n-k))` pixels. Tile `(col, row)` of a level covers columns
//! `[col·T − o, (col+1)·T + o)` and the same for rows, clamped to the
//! level — DZI's "overlap on every interior edge".

use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
#[cfg(feature = "std")]
use std::sync::PoisonError;

use crate::error::{PipeError, PipeResult};
use crate::format::PixelFormat;
use crate::strip::Strip;
use whereat::at;

/// How far the pyramid goes and whether the canvas is padded.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PyramidGeometry {
    /// Ceil-halve until the apex is 1×1 (Deep Zoom, IIIF).
    ToOnePixel,
    /// Ceil-halve until both dimensions fit in one tile (Zoomify).
    ToOneTile,
    /// Pad the image (top-left aligned, `background` fill, `bpp` bytes of
    /// it used) into a `tile_size × 2^k` square that contains it, then halve
    /// until one tile (Google Maps XYZ: every tile is complete).
    PaddedSquare {
        /// Fill bytes for the padding, one per channel (first `bpp` used).
        background: [u8; 4],
    },
}

/// Pyramid geometry: tile size, overlap and level policy (DZI defaults
/// 254 / 1 / to 1×1).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TilePyramidConfig {
    /// Tile edge in pixels, before overlap (DZI: 254 so tiles are ≤ 256).
    pub tile_size: u32,
    /// Extra pixels on every interior tile edge (DZI: 1).
    pub overlap: u32,
    /// Level policy.
    pub geometry: PyramidGeometry,
}

impl Default for TilePyramidConfig {
    fn default() -> Self {
        Self::dzi()
    }
}

impl TilePyramidConfig {
    /// `tile_size` × `tile_size` tiles with `overlap` pixels on interior
    /// edges, halving to 1×1.
    pub fn new(tile_size: u32, overlap: u32) -> Self {
        Self {
            tile_size,
            overlap,
            geometry: PyramidGeometry::ToOnePixel,
        }
    }

    /// Deep Zoom defaults: 254 px tiles, 1 px overlap, levels to 1×1.
    pub fn dzi() -> Self {
        Self::new(254, 1)
    }

    /// IIIF Image API 3.0 static tiles: 512 px, no overlap, levels to 1×1.
    pub fn iiif() -> Self {
        Self::new(512, 0)
    }

    /// Zoomify: 256 px, no overlap, levels down to the first one-tile level.
    pub fn zoomify() -> Self {
        Self {
            tile_size: 256,
            overlap: 0,
            geometry: PyramidGeometry::ToOneTile,
        }
    }

    /// Google Maps XYZ: 256 px, no overlap, image padded into a
    /// `256 × 2^k` square with `background`, levels down to one tile.
    ///
    /// **Pair this with [`PyramidWriter::with_skip_blanks`] unless the image
    /// already is a `256 × 2^k` square.** Everything scales with the *padded*
    /// canvas, so an image that just misses a power of two pays for the
    /// difference in encoded, stored, background-only tiles: measured
    /// 2026-08-28, 5000 × 3000 (15 MP) pads to 8192² (67 MP) and produces
    /// 1 365 tiles in 0.097 s against DZI's 332 in 0.014 s — 4.1× the tiles
    /// and 6.9× the wall time, roughly three quarters of them pure
    /// background. When the image *is* such a square (e.g. 4096²) the
    /// padding is free. See `benchmarks/tile_pyramid_profile_2026-08-28.md`.
    pub fn google_maps(background: [u8; 4]) -> Self {
        Self {
            tile_size: 256,
            overlap: 0,
            geometry: PyramidGeometry::PaddedSquare { background },
        }
    }

    /// Override the level policy.
    pub fn with_geometry(mut self, geometry: PyramidGeometry) -> Self {
        self.geometry = geometry;
        self
    }
}

/// One tile handed to a [`TileWriter`]: packed pixels (stride = `width × bpp`).
#[derive(Clone, Debug)]
pub struct TileRef<'a> {
    /// Level number (0 = apex, `levels - 1` = full resolution).
    pub level: u32,
    /// Tile column within the level.
    pub col: u32,
    /// Tile row within the level.
    pub row: u32,
    /// Tile width in pixels (edge tiles are smaller; includes overlap).
    pub width: u32,
    /// Tile height in pixels.
    pub height: u32,
    /// Pixel format of `data`.
    pub format: PixelFormat,
    /// Packed pixel bytes, `width × height × bpp`.
    pub data: &'a [u8],
}

impl TileRef<'_> {
    /// Whether every channel of every pixel is within `threshold` of
    /// `background` (the first `bpp` bytes are compared) — a tile a viewer
    /// can substitute with a flat fill.
    pub fn is_blank(&self, background: &[u8], threshold: u8) -> bool {
        let bpp = self.format.layout().bytes_per_pixel();
        if background.len() < bpp {
            return false;
        }
        let bg = &background[..bpp];
        self.data
            .chunks_exact(bpp)
            .all(|px| px.iter().zip(bg).all(|(&a, &b)| a.abs_diff(b) <= threshold))
    }
}

/// Dimensions of one pyramid level.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LevelInfo {
    /// Level number (0 = apex).
    pub level: u32,
    /// Level width in pixels.
    pub width: u32,
    /// Level height in pixels.
    pub height: u32,
}

impl LevelInfo {
    /// Tile columns × rows at `tile_size`.
    pub fn tile_grid(&self, tile_size: u32) -> (u32, u32) {
        (
            self.width.div_ceil(tile_size.max(1)),
            self.height.div_ceil(tile_size.max(1)),
        )
    }
}

/// Receives tiles as the pyramid is generated.
pub trait TileWriter: Send {
    /// Called once before the first tile with the pyramid geometry
    /// (`levels[0]` is the apex, the last entry the full image).
    fn begin(
        &mut self,
        _levels: &[LevelInfo],
        _config: TilePyramidConfig,
        _format: PixelFormat,
    ) -> PipeResult<()> {
        Ok(())
    }

    /// Whether the writer benefits from receiving an entire tile row at once
    /// via [`write_tile_row`](Self::write_tile_row) (for example, to encode
    /// tiles in parallel).
    ///
    /// Returning `false` lets [`TilePyramidSink`] allocate a single-tile
    /// scratch buffer instead of a full tile-row scratch buffer and invoke
    /// [`write_tile`](Self::write_tile) directly — cutting peak heap usage
    /// significantly on wide images (`#24`).
    fn wants_tile_rows(&self) -> bool {
        true
    }

    /// Store / encode one tile. Tiles arrive in raster order within a tile
    /// row; tile rows of different levels interleave as the cascade fires.
    fn write_tile(&mut self, tile: TileRef<'_>) -> PipeResult<()>;

    /// Store / encode one complete tile row (all columns of one `(level,
    /// row)`, left to right). The default forwards to
    /// [`write_tile`](Self::write_tile); writers that encode tiles in
    /// parallel override this.
    fn write_tile_row(&mut self, tiles: &[TileRef<'_>]) -> PipeResult<()> {
        for t in tiles {
            self.write_tile(t.clone())?;
        }
        Ok(())
    }

    /// Called once after the last tile.
    fn finish(&mut self) -> PipeResult<()> {
        Ok(())
    }
}

/// `(level, col, row)` tile address.
pub type TileKey = (u32, u32, u32);
/// `(width, height, packed pixels)` as stored by [`MemoryTileWriter`].
pub type StoredTile = (u32, u32, Vec<u8>);

/// Collects every tile in memory, keyed `(level, col, row)` — for tests
/// and small pyramids.
#[derive(Default)]
pub struct MemoryTileWriter {
    /// `(level, col, row)` → `(width, height, packed pixels)`.
    pub tiles: alloc::collections::BTreeMap<TileKey, StoredTile>,
    /// Geometry from [`TileWriter::begin`].
    pub levels: Vec<LevelInfo>,
    finished: bool,
}

impl MemoryTileWriter {
    /// Whether [`TileWriter::finish`] ran.
    pub fn finished(&self) -> bool {
        self.finished
    }
}

impl TileWriter for MemoryTileWriter {
    fn wants_tile_rows(&self) -> bool {
        false
    }

    fn begin(
        &mut self,
        levels: &[LevelInfo],
        _config: TilePyramidConfig,
        _format: PixelFormat,
    ) -> PipeResult<()> {
        self.levels = levels.to_vec();
        Ok(())
    }

    fn write_tile(&mut self, tile: TileRef<'_>) -> PipeResult<()> {
        self.tiles.insert(
            (tile.level, tile.col, tile.row),
            (tile.width, tile.height, tile.data.to_vec()),
        );
        Ok(())
    }

    fn finish(&mut self) -> PipeResult<()> {
        self.finished = true;
        Ok(())
    }
}

/// Per-level rolling state.
struct Level {
    info: LevelInfo,
    /// Queued rows (packed), `rows[0]` is absolute row `first_row`.
    rows: VecDeque<Vec<u8>>,
    first_row: u32,
    /// Absolute index of the next row to arrive.
    next_row: u32,
    /// Next tile row to emit.
    next_tile_row: u32,
}

/// Streaming tile pyramid [`Sink`](crate::Sink). See the [module docs](self).
pub struct TilePyramidSink<W: TileWriter> {
    /// `levels[0]` is the full-resolution level; the cascade flows to the end.
    levels: Vec<Level>,
    writer: W,
    config: TilePyramidConfig,
    format: PixelFormat,
    bpp: usize,
    /// Source image size.
    width: u32,
    height: u32,
    /// Canvas size (== image size unless the geometry pads).
    canvas_w: u32,
    canvas_h: u32,
    rows_consumed: u32,
    /// Scratch for one complete tile row: `cols` tiles of the largest size.
    row_scratch: Vec<u8>,
    finished: bool,
}

/// Level dimensions, full resolution first, for `(w, h)` under `geometry`.
fn level_dims(w: u32, h: u32, tile: u32, geometry: PyramidGeometry) -> Vec<(u32, u32)> {
    let mut dims = vec![(w, h)];
    loop {
        let &(cw, ch) = dims.last().unwrap();
        let done = match geometry {
            PyramidGeometry::ToOnePixel => cw == 1 && ch == 1,
            PyramidGeometry::ToOneTile | PyramidGeometry::PaddedSquare { .. } => {
                cw <= tile && ch <= tile
            }
        };
        if done {
            break;
        }
        dims.push((cw.div_ceil(2), ch.div_ceil(2)));
    }
    dims
}

impl<W: TileWriter> TilePyramidSink<W> {
    /// Build a sink for a `width × height` image in `format` (8-bit
    /// channels, 1–4 bytes per pixel).
    ///
    /// Errors: zero dimensions, `tile_size == 0`, `overlap >= tile_size`,
    /// a non-8-bit format, or a padded canvas that would overflow `u32`.
    pub fn new(
        width: u32,
        height: u32,
        format: PixelFormat,
        config: TilePyramidConfig,
        writer: W,
    ) -> PipeResult<Self> {
        if width == 0 || height == 0 {
            return Err(at!(PipeError::DimensionMismatch(alloc::format!(
                "TilePyramidSink: empty image {width}x{height}"
            ))));
        }
        if config.tile_size == 0 || config.overlap >= config.tile_size {
            return Err(at!(PipeError::Op(alloc::format!(
                "TilePyramidSink: tile_size {} must be > overlap {}",
                config.tile_size,
                config.overlap
            ))));
        }
        let bpp = format.layout().bytes_per_pixel();
        if !(1..=4).contains(&bpp) {
            return Err(at!(PipeError::Op(alloc::format!(
                "TilePyramidSink: only 8-bit-channel formats (1-4 bytes/pixel) are supported, got {bpp} bytes/pixel"
            ))));
        }

        let (canvas_w, canvas_h) = match config.geometry {
            PyramidGeometry::PaddedSquare { .. } => {
                let mut s = config.tile_size;
                while s < width.max(height) {
                    s = s.checked_mul(2).ok_or_else(|| {
                        at!(PipeError::LimitExceeded(alloc::format!(
                            "TilePyramidSink: padded square for {width}x{height} overflows u32"
                        )))
                    })?;
                }
                (s, s)
            }
            _ => (width, height),
        };

        let dims = level_dims(canvas_w, canvas_h, config.tile_size, config.geometry);
        let n = dims.len() as u32 - 1;
        let levels = dims
            .iter()
            .enumerate()
            .map(|(i, &(w, h))| Level {
                info: LevelInfo {
                    level: n - i as u32,
                    width: w,
                    height: h,
                },
                rows: VecDeque::new(),
                first_row: 0,
                next_row: 0,
                next_tile_row: 0,
            })
            .collect();

        let edge = config.tile_size as usize + 2 * config.overlap as usize;
        let tile_bytes = crate::limits::checked_buffer_size(edge as u32, edge as u32, bpp)?;
        let scratch_len = if writer.wants_tile_rows() {
            let cols = canvas_w.div_ceil(config.tile_size) as usize;
            tile_bytes.checked_mul(cols).ok_or_else(|| {
                at!(PipeError::LimitExceeded(String::from(
                    "TilePyramidSink: tile-row scratch overflows usize"
                )))
            })?
        } else {
            tile_bytes
        };
        let row_scratch =
            crate::format::try_alloc_bytes(scratch_len, "TilePyramidSink::row_scratch")?;

        Ok(Self {
            levels,
            writer,
            config,
            format,
            bpp,
            width,
            height,
            canvas_w,
            canvas_h,
            rows_consumed: 0,
            row_scratch,
            finished: false,
        })
    }

    /// Level geometry, apex first.
    pub fn level_infos(&self) -> Vec<LevelInfo> {
        self.levels.iter().rev().map(|l| l.info).collect()
    }

    /// Number of levels.
    pub fn level_count(&self) -> u32 {
        self.levels.len() as u32
    }

    /// Canvas size the pyramid is built from — the image size, or the
    /// padded square for [`PyramidGeometry::PaddedSquare`].
    pub fn canvas_size(&self) -> (u32, u32) {
        (self.canvas_w, self.canvas_h)
    }

    /// Upper bound on the bytes this sink keeps queued, from the formula in
    /// the [module docs](self) (row queues + pending rows + tile-row
    /// scratch). A formula, not a measurement.
    pub fn buffer_bytes_estimate(&self) -> u64 {
        let rows = u64::from(self.config.tile_size) + 2 * u64::from(self.config.overlap) + 1;
        let queues: u64 = self
            .levels
            .iter()
            .map(|l| u64::from(l.info.width) * rows * self.bpp as u64)
            .sum();
        queues + self.row_scratch.len() as u64
    }

    /// Borrow the writer (e.g. to read back an in-memory writer's tiles).
    pub fn writer(&self) -> &W {
        &self.writer
    }

    /// Take the writer out after [`finish`](crate::Sink::finish).
    pub fn into_writer(self) -> W {
        self.writer
    }

    /// Push one packed row into level `li`, emit any tile rows that
    /// became complete, and cascade the shrink into level `li + 1`.
    fn push_row(&mut self, li: usize, row: Vec<u8>) -> PipeResult<()> {
        let bpp = self.bpp;
        let has_next = li + 1 < self.levels.len();
        let alpha = crate::format::format_has_alpha(&self.format);
        let lw = self.levels[li].info.width;
        debug_assert_eq!(row.len(), lw as usize * bpp);
        {
            let level = &self.levels[li];
            if level.next_row >= level.info.height {
                return Err(at!(PipeError::DimensionMismatch(alloc::format!(
                    "TilePyramidSink: level {} received more than {} rows",
                    level.info.level,
                    level.info.height
                ))));
            }
        }
        let idx = self.levels[li].next_row;
        // Rows pair (0,1), (2,3), … into the next level: the odd row of a pair
        // shrinks with its predecessor, read straight out of the queue.
        // `emit_ready_tile_rows` never drops the newest row, which is what
        // makes that predecessor still be there — so no copy of every even row
        // is needed (it used to cost one full-width allocation + memcpy per
        // even row per level).
        let mut shrunk = if has_next && !idx.is_multiple_of(2) {
            Some(vec![0u8; lw.div_ceil(2) as usize * bpp])
        } else {
            None
        };
        {
            let level = &mut self.levels[li];
            let base = level.first_row;
            level.rows.push_back(row);
            level.next_row += 1;
            if let Some(out) = shrunk.as_mut() {
                debug_assert!(idx > base, "shrink pair dropped: {idx} <= {base}");
                let prev = &level.rows[(idx - 1 - base) as usize];
                let cur = &level.rows[(idx - base) as usize];
                shrink_rows_into(out, prev, cur, lw, bpp, alpha);
            }
        }

        self.emit_ready_tile_rows(li)?;

        if let Some(s) = shrunk {
            self.push_row(li + 1, s)?;
        }
        Ok(())
    }

    /// Emit every tile row of level `li` whose rows have all arrived.
    fn emit_ready_tile_rows(&mut self, li: usize) -> PipeResult<()> {
        let t = self.config.tile_size;
        let o = self.config.overlap;
        loop {
            let level = &self.levels[li];
            let lh = level.info.height;
            let r = level.next_tile_row;
            if r.saturating_mul(t) >= lh {
                break;
            }
            let row_end = (r + 1).saturating_mul(t).saturating_add(o).min(lh);
            if level.next_row < row_end {
                break;
            }
            self.emit_tile_row(li, r)?;
            // Drop rows the next tile row can't reference — but never the
            // newest one: `push_row` pairs it with the row that follows to
            // shrink into the next level without copying it (and `finish`
            // pairs it with itself when the level's height is odd).
            let level = &mut self.levels[li];
            let keep_from = (r + 1)
                .saturating_mul(t)
                .saturating_sub(o)
                .min(level.next_row.saturating_sub(1));
            while level.first_row < keep_from && !level.rows.is_empty() {
                level.rows.pop_front();
                level.first_row += 1;
            }
            level.next_tile_row += 1;
        }
        Ok(())
    }

    /// Cut tile row `r` of level `li` into tiles and hand them to the writer.
    ///
    /// When [`TileWriter::wants_tile_rows`] is `false` (the default for
    /// sequential writers), packs one tile at a time into a single-tile scratch
    /// buffer and calls [`TileWriter::write_tile`], avoiding a full-width
    /// tile-row allocation (`#24`).
    fn emit_tile_row(&mut self, li: usize, r: u32) -> PipeResult<()> {
        let t = self.config.tile_size;
        let o = self.config.overlap;
        let bpp = self.bpp;
        let (lw, lh, lvl) = {
            let l = &self.levels[li].info;
            (l.width, l.height, l.level)
        };
        let y0 = r.saturating_mul(t).saturating_sub(o);
        let y1 = (r + 1).saturating_mul(t).saturating_add(o).min(lh);
        let th = y1 - y0;
        let cols = lw.div_ceil(t);
        let mut scratch = core::mem::take(&mut self.row_scratch);

        if !self.writer.wants_tile_rows() {
            let mut result = Ok(());
            for c in 0..cols {
                let x0 = c.saturating_mul(t).saturating_sub(o);
                let x1 = (c + 1).saturating_mul(t).saturating_add(o).min(lw);
                let tw = x1 - x0;
                let row_bytes = tw as usize * bpp;
                let mut pos = 0usize;
                {
                    let level = &self.levels[li];
                    for y in y0..y1 {
                        let src = &level.rows[(y - level.first_row) as usize];
                        let s = x0 as usize * bpp;
                        scratch[pos..pos + row_bytes].copy_from_slice(&src[s..s + row_bytes]);
                        pos += row_bytes;
                    }
                }
                let tile = TileRef {
                    level: lvl,
                    col: c,
                    row: r,
                    width: tw,
                    height: th,
                    format: self.format.clone(),
                    data: &scratch[..pos],
                };
                if let Err(e) = self.writer.write_tile(tile) {
                    result = Err(e);
                    break;
                }
            }
            self.row_scratch = scratch;
            return result;
        }

        // Pack every tile of the row back to back in the scratch.
        let mut spans: Vec<(u32, u32, usize, usize)> = Vec::with_capacity(cols as usize);
        let mut pos = 0usize;
        {
            let level = &self.levels[li];
            for c in 0..cols {
                let x0 = c.saturating_mul(t).saturating_sub(o);
                let x1 = (c + 1).saturating_mul(t).saturating_add(o).min(lw);
                let tw = x1 - x0;
                let row_bytes = tw as usize * bpp;
                let start = pos;
                for y in y0..y1 {
                    let src = &level.rows[(y - level.first_row) as usize];
                    let s = x0 as usize * bpp;
                    scratch[pos..pos + row_bytes].copy_from_slice(&src[s..s + row_bytes]);
                    pos += row_bytes;
                }
                spans.push((c, tw, start, pos));
            }
        }
        let tiles: Vec<TileRef<'_>> = spans
            .iter()
            .map(|&(c, tw, start, end)| TileRef {
                level: lvl,
                col: c,
                row: r,
                width: tw,
                height: th,
                format: self.format.clone(),
                data: &scratch[start..end],
            })
            .collect();
        let written = self.writer.write_tile_row(&tiles);
        drop(tiles);
        self.row_scratch = scratch;
        written
    }

    /// A packed canvas row for image row `y` (padded on the right when the
    /// geometry pads).
    fn canvas_row(&self, src: &[u8]) -> Vec<u8> {
        let bpp = self.bpp;
        let img = self.width as usize * bpp;
        if self.canvas_w == self.width {
            // `to_vec` allocates without zeroing first — the copy is the
            // only pass over the bytes.
            return src[..img].to_vec();
        }
        let mut row = self.background_row();
        row[..img].copy_from_slice(&src[..img]);
        row
    }

    fn background_row(&self) -> Vec<u8> {
        let bpp = self.bpp;
        let bg = match self.config.geometry {
            PyramidGeometry::PaddedSquare { background } => background,
            _ => [0; 4],
        };
        let mut row = vec![0u8; self.canvas_w as usize * bpp];
        for px in row.chunks_exact_mut(bpp) {
            px.copy_from_slice(&bg[..bpp]);
        }
        row
    }
}

/// 2×2 box shrink of two adjacent rows into one row of `ceil(w / 2)`
/// pixels. Odd widths replicate the last column. RGBA with alpha is
/// averaged alpha-weighted (color premultiplied, alpha plain mean) so
/// transparent pixels don't bleed their color; other layouts are a plain
/// per-channel rounded mean.
fn shrink_rows_into(out: &mut [u8], a: &[u8], b: &[u8], w: u32, bpp: usize, alpha: bool) {
    let w = w as usize;
    let out_w = w.div_ceil(2);
    debug_assert_eq!(out.len(), out_w * bpp);
    // Output pixels backed by a real 2-wide pair. Only an odd `w` leaves a
    // tail pixel, which replicates the last column.
    let full = w / 2;
    if full > 0 {
        let (head, tail_a, tail_b) = (
            &mut out[..full * bpp],
            &a[..full * 2 * bpp],
            &b[..full * 2 * bpp],
        );
        match (alpha, bpp) {
            // Fully opaque rows take the plain path: it is *bit-identical*
            // there (with every alpha 255, `a_sum` is 1020 and
            // `(255·S + 510) / 1020` reduces exactly to `(S + 2) / 4`), and it
            // skips three integer divides per output pixel — the alpha-
            // weighted path's dominant cost. One linear scan of two rows buys
            // that for the common case; see the equivalence test.
            (true, 4) if rows_are_opaque(tail_a, tail_b) => {
                shrink_pairs_plain::<4>(head, tail_a, tail_b);
            }
            (true, 4) => shrink_pairs_rgba(head, tail_a, tail_b),
            (_, 1) => shrink_pairs_plain::<1>(head, tail_a, tail_b),
            (_, 2) => shrink_pairs_plain::<2>(head, tail_a, tail_b),
            (_, 3) => shrink_pairs_plain::<3>(head, tail_a, tail_b),
            (_, 4) => shrink_pairs_plain::<4>(head, tail_a, tail_b),
            // `TilePyramidSink::new` rejects everything outside 1..=4 bpp.
            _ => unreachable!("bpp {bpp} outside 1..=4"),
        }
    }
    if w % 2 == 1 {
        // The last column is replicated, so both samples of the pair are it.
        let s = (w - 1) * bpp;
        let (pa, pb) = (&a[s..s + bpp], &b[s..s + bpp]);
        let dst = &mut out[(out_w - 1) * bpp..];
        if alpha && bpp == 4 {
            let q = [pa, pa, pb, pb];
            let a_sum: u32 = q.iter().map(|p| u32::from(p[3])).sum();
            for c in 0..3 {
                let num: u32 = q.iter().map(|p| u32::from(p[c]) * u32::from(p[3])).sum();
                dst[c] = (num + a_sum / 2).checked_div(a_sum).unwrap_or(0) as u8;
            }
            dst[3] = ((a_sum + 2) / 4) as u8;
        } else {
            for c in 0..bpp {
                let sum = 2 * u32::from(pa[c]) + 2 * u32::from(pb[c]);
                dst[c] = ((sum + 2) / 4) as u8;
            }
        }
    }
}

/// Allocating wrapper around [`shrink_rows_into`] — tests and the
/// non-recycled paths.
#[cfg(test)]
fn shrink_rows(a: &[u8], b: &[u8], w: u32, bpp: usize, alpha: bool) -> Vec<u8> {
    let mut out = vec![0u8; w.div_ceil(2) as usize * bpp];
    shrink_rows_into(&mut out, a, b, w, bpp, alpha);
    out
}

/// Every RGBA8 pixel of both rows has alpha 255.
fn rows_are_opaque(a: &[u8], b: &[u8]) -> bool {
    let (apx, _) = a.as_chunks::<4>();
    let (bpx, _) = b.as_chunks::<4>();
    apx.iter().chain(bpx).all(|p| p[3] == 255)
}

/// Plain per-channel rounded mean of a 2×2 block, `N` bytes per pixel.
///
/// `N` is a const so every index is inside a fixed-size array — no bounds
/// checks in the loop body, and the channel loop unrolls into something LLVM
/// can vectorize.
fn shrink_pairs_plain<const N: usize>(out: &mut [u8], a: &[u8], b: &[u8]) {
    let (dsts, _) = out.as_chunks_mut::<N>();
    let (apx, _) = a.as_chunks::<N>();
    let (bpx, _) = b.as_chunks::<N>();
    let (apairs, _) = apx.as_chunks::<2>();
    let (bpairs, _) = bpx.as_chunks::<2>();
    for ((dst, ap), bp) in dsts.iter_mut().zip(apairs).zip(bpairs) {
        for c in 0..N {
            let sum = u32::from(ap[0][c])
                + u32::from(ap[1][c])
                + u32::from(bp[0][c])
                + u32::from(bp[1][c]);
            dst[c] = ((sum + 2) / 4) as u8;
        }
    }
}

/// Alpha-weighted mean of a 2×2 RGBA block: color is averaged premultiplied
/// and alpha plainly, so fully transparent pixels don't bleed their color.
fn shrink_pairs_rgba(out: &mut [u8], a: &[u8], b: &[u8]) {
    let (dsts, _) = out.as_chunks_mut::<4>();
    let (apx, _) = a.as_chunks::<4>();
    let (bpx, _) = b.as_chunks::<4>();
    let (apairs, _) = apx.as_chunks::<2>();
    let (bpairs, _) = bpx.as_chunks::<2>();
    for ((dst, ap), bp) in dsts.iter_mut().zip(apairs).zip(bpairs) {
        let q = [ap[0], ap[1], bp[0], bp[1]];
        let a_sum =
            u32::from(q[0][3]) + u32::from(q[1][3]) + u32::from(q[2][3]) + u32::from(q[3][3]);
        let half = a_sum / 2;
        for c in 0..3 {
            let num = u32::from(q[0][c]) * u32::from(q[0][3])
                + u32::from(q[1][c]) * u32::from(q[1][3])
                + u32::from(q[2][c]) * u32::from(q[2][3])
                + u32::from(q[3][c]) * u32::from(q[3][3]);
            dst[c] = (num + half).checked_div(a_sum).unwrap_or(0) as u8;
        }
        dst[3] = ((a_sum + 2) / 4) as u8;
    }
}

impl<W: TileWriter> crate::Sink for TilePyramidSink<W> {
    fn consume(&mut self, strip: &Strip<'_>) -> PipeResult<()> {
        if self.finished {
            return Err(at!(PipeError::Op(String::from(
                "TilePyramidSink: consume after finish"
            ))));
        }
        if strip.width() != self.width || strip.format() != &self.format {
            return Err(at!(PipeError::DimensionMismatch(alloc::format!(
                "TilePyramidSink: strip {}x? {:?} does not match {}x{} {:?}",
                strip.width(),
                strip.format(),
                self.width,
                self.height,
                self.format
            ))));
        }
        if self.rows_consumed == 0 && strip.height() > 0 {
            let infos = self.level_infos();
            self.writer
                .begin(&infos, self.config, self.format.clone())?;
        }
        for r in 0..strip.height() {
            if self.rows_consumed >= self.height {
                return Err(at!(PipeError::DimensionMismatch(alloc::format!(
                    "TilePyramidSink: more than {} rows received",
                    self.height
                ))));
            }
            let row = self.canvas_row(strip.row(r));
            self.push_row(0, row)?;
            self.rows_consumed += 1;
        }
        Ok(())
    }

    fn finish(&mut self) -> PipeResult<()> {
        if self.finished {
            return Ok(());
        }
        if self.rows_consumed != self.height {
            return Err(at!(PipeError::DimensionMismatch(alloc::format!(
                "TilePyramidSink: finished after {} of {} rows",
                self.rows_consumed,
                self.height
            ))));
        }
        // Padded geometry: the rows below the image are background.
        if self.canvas_h > self.height {
            let bg = self.background_row();
            for _ in self.height..self.canvas_h {
                self.push_row(0, bg.clone())?;
            }
        }
        // Odd heights: the last row pairs with itself, level by level (each
        // flush may leave an unpaired row one level down). Levels are walked
        // top down so level `li` has received all its rows before it is read.
        for li in 0..self.levels.len().saturating_sub(1) {
            let level = &self.levels[li];
            if level.next_row.is_multiple_of(2) {
                continue;
            }
            let (lw, base, idx) = (level.info.width, level.first_row, level.next_row - 1);
            let mut s = vec![0u8; lw.div_ceil(2) as usize * self.bpp];
            {
                let last = &self.levels[li].rows[(idx - base) as usize];
                shrink_rows_into(
                    &mut s,
                    last,
                    last,
                    lw,
                    self.bpp,
                    crate::format::format_has_alpha(&self.format),
                );
            }
            self.push_row(li + 1, s)?;
        }
        // Every level must have emitted all its tile rows.
        for l in &self.levels {
            let expected = l.info.height.div_ceil(self.config.tile_size);
            if l.next_tile_row != expected || l.next_row != l.info.height {
                return Err(at!(PipeError::Op(alloc::format!(
                    "TilePyramidSink: level {} incomplete ({} of {} rows, {} of {} tile rows)",
                    l.info.level,
                    l.next_row,
                    l.info.height,
                    l.next_tile_row,
                    expected
                ))));
            }
        }
        self.finished = true;
        self.writer.finish()
    }
}

mod layouts;
mod stores;
mod writer;

pub use layouts::{DziLayout, GoogleMapsLayout, Iiif3Layout, TileLayout, ZoomifyLayout};
#[cfg(feature = "std")]
pub use stores::{FsStore, ZipStore};
pub use stores::{MemoryStore, TileStore};
#[cfg(feature = "std")]
pub use writer::{PyramidWriter, TileEncoder};

#[cfg(test)]
mod tests;
