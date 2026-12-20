#[cfg(feature = "std")]
use super::*;

// ─── PyramidWriter ───

/// Per-tile encoder used by [`PyramidWriter`]: tile in, encoded bytes out.
/// `Sync` so tile rows can be encoded on several threads.
#[cfg(feature = "std")]
pub type TileEncoder = alloc::sync::Arc<dyn Fn(TileRef<'_>) -> PipeResult<Vec<u8>> + Send + Sync>;

/// [`TileWriter`] that encodes tiles with a caller-supplied encoder and
/// persists them through a [`TileLayout`] into a [`TileStore`].
#[cfg(feature = "std")]
pub struct PyramidWriter<L: TileLayout, S: TileStore> {
    layout: L,
    store: S,
    encode: TileEncoder,
    threads: usize,
    skip_blanks: Option<([u8; 4], u8)>,
    skip_blanks_configured: bool,
    levels: Vec<LevelInfo>,
    config: TilePyramidConfig,
    image: (u32, u32),
    tiles_written: u64,
    tiles_skipped: u64,
}

#[cfg(feature = "std")]
impl<L: TileLayout, S: TileStore> PyramidWriter<L, S> {
    /// Encode every tile with `encode` (e.g. a `zencodecs::EncodeRequest`),
    /// name it by `layout`, persist it in `store`. Sequential by default.
    pub fn new(
        layout: L,
        store: S,
        encode: impl Fn(TileRef<'_>) -> PipeResult<Vec<u8>> + Send + Sync + 'static,
    ) -> Self {
        Self {
            layout,
            store,
            encode: alloc::sync::Arc::new(encode),
            threads: 1,
            skip_blanks: None,
            skip_blanks_configured: false,
            levels: Vec::new(),
            config: TilePyramidConfig::default(),
            image: (0, 0),
            tiles_written: 0,
            tiles_skipped: 0,
        }
    }

    /// Encode each tile row on up to `threads` scoped threads (`0` means
    /// [`std::thread::available_parallelism`]). Store writes stay on the
    /// calling thread, in raster order.
    pub fn with_threads(mut self, threads: usize) -> Self {
        self.threads = if threads == 0 {
            std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(1)
        } else {
            threads
        };
        self
    }

    /// Don't store tiles whose every channel is within `threshold` of
    /// `background` (see [`TileRef::is_blank`]); the viewer shows its own
    /// fill for the missing tile.
    ///
    /// For [`PyramidGeometry::PaddedSquare`] (e.g. [`GoogleMapsLayout`]),
    /// exact-background blank skipping (`threshold = 0`) is enabled by default
    /// unless overridden with this method or [`without_skip_blanks`](Self::without_skip_blanks).
    pub fn with_skip_blanks(mut self, background: [u8; 4], threshold: u8) -> Self {
        self.skip_blanks = Some((background, threshold));
        self.skip_blanks_configured = true;
        self
    }

    /// Explicitly disable blank-tile skipping (including the default
    /// exact-background skipping on [`PyramidGeometry::PaddedSquare`] /
    /// [`GoogleMapsLayout`]).
    pub fn without_skip_blanks(mut self) -> Self {
        self.skip_blanks = None;
        self.skip_blanks_configured = true;
        self
    }

    /// Tiles stored so far.
    pub fn tiles_written(&self) -> u64 {
        self.tiles_written
    }

    /// Tiles skipped as blank so far.
    pub fn tiles_skipped(&self) -> u64 {
        self.tiles_skipped
    }

    /// Borrow the store (read back a [`MemoryStore`], the [`FsStore`] root).
    pub fn store(&self) -> &S {
        &self.store
    }

    /// Take the store out after [`TileWriter::finish`].
    pub fn into_store(self) -> S {
        self.store
    }

    /// The layout.
    pub fn layout(&self) -> &L {
        &self.layout
    }

    fn put_encoded(&mut self, tile: &TileRef<'_>, bytes: &[u8]) -> PipeResult<()> {
        let path = self.layout.tile_path(
            (tile.level, tile.col, tile.row),
            (tile.width, tile.height),
            &self.levels,
            self.config,
            self.image,
        );
        self.store.put(&path, bytes)?;
        self.tiles_written += 1;
        Ok(())
    }
}

#[cfg(feature = "std")]
impl<L: TileLayout, S: TileStore> TileWriter for PyramidWriter<L, S> {
    fn wants_tile_rows(&self) -> bool {
        self.threads > 1
    }

    fn begin(
        &mut self,
        levels: &[LevelInfo],
        config: TilePyramidConfig,
        _format: PixelFormat,
    ) -> PipeResult<()> {
        self.layout.validate(levels, config)?;
        if !self.skip_blanks_configured
            && let PyramidGeometry::PaddedSquare { background } = config.geometry
        {
            self.skip_blanks = Some((background, 0));
        }
        self.levels = levels.to_vec();
        self.config = config;
        Ok(())
    }

    fn write_tile(&mut self, tile: TileRef<'_>) -> PipeResult<()> {
        if let Some((bg, thr)) = self.skip_blanks
            && tile.is_blank(&bg, thr)
        {
            self.tiles_skipped += 1;
            return Ok(());
        }
        let bytes = (self.encode)(tile.clone())?;
        self.put_encoded(&tile, &bytes)
    }

    fn write_tile_row(&mut self, tiles: &[TileRef<'_>]) -> PipeResult<()> {
        // Blank filtering first (cheap, single thread).
        let keep: Vec<&TileRef<'_>> = tiles
            .iter()
            .filter(|t| match self.skip_blanks {
                Some((bg, thr)) if t.is_blank(&bg, thr) => {
                    self.tiles_skipped += 1;
                    false
                }
                _ => true,
            })
            .collect();
        if self.threads <= 1 || keep.len() <= 1 {
            for t in keep {
                let bytes = (self.encode)((*t).clone())?;
                self.put_encoded(t, &bytes)?;
            }
            return Ok(());
        }
        // Parallel encode: `threads` workers pull tiles by index; results
        // land in a per-tile slot so store writes stay in raster order.
        // Encoders run outside the locks. Each slot receives one complete
        // result, and a worker panic unwinds the scope before store writes.
        let workers = self.threads.min(keep.len());
        let next = core::sync::atomic::AtomicUsize::new(0);
        let slots: Vec<std::sync::Mutex<Option<PipeResult<Vec<u8>>>>> = (0..keep.len())
            .map(|_| std::sync::Mutex::new(None))
            .collect();
        let encode = &self.encode;
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                        if i >= keep.len() {
                            break;
                        }
                        let r = encode(keep[i].clone());
                        *slots[i].lock().unwrap_or_else(PoisonError::into_inner) = Some(r);
                    }
                });
            }
        });
        let results = slots
            .into_iter()
            .map(|m| m.into_inner().unwrap_or_else(PoisonError::into_inner));
        for (t, r) in keep.iter().zip(results) {
            let bytes = r.ok_or_else(|| {
                at!(PipeError::Op(String::from(
                    "PyramidWriter: tile encode produced no result"
                )))
            })??;
            self.put_encoded(t, &bytes)?;
        }
        Ok(())
    }

    fn finish(&mut self) -> PipeResult<()> {
        for (path, bytes) in
            self.layout
                .descriptors(&self.levels, self.config, self.image, self.tiles_written)
        {
            self.store.put(&path, &bytes)?;
        }
        self.store.finish()
    }
}

#[cfg(feature = "std")]
impl<L: TileLayout, S: TileStore> PyramidWriter<L, S> {
    /// Record the source image size (before padding) for layouts whose
    /// descriptor / paths need it (IIIF regions, Zoomify properties).
    /// [`TilePyramidSink::with_writer_image_size`] calls this.
    pub fn set_image_size(&mut self, width: u32, height: u32) {
        self.image = (width, height);
    }
}

#[cfg(feature = "std")]
impl<L: TileLayout, S: TileStore> TilePyramidSink<PyramidWriter<L, S>> {
    /// Build a sink whose [`PyramidWriter`] knows the source image size.
    pub fn with_pyramid_writer(
        width: u32,
        height: u32,
        format: PixelFormat,
        config: TilePyramidConfig,
        mut writer: PyramidWriter<L, S>,
    ) -> PipeResult<Self> {
        writer.set_image_size(width, height);
        Self::new(width, height, format, config, writer)
    }
}
