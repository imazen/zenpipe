use super::*;

// ─── Stores ───

/// Persists named byte blobs (tiles, descriptors).
pub trait TileStore: Send {
    /// Store `bytes` at the `/`-separated relative `path`.
    fn put(&mut self, path: &str, bytes: &[u8]) -> PipeResult<()>;

    /// Flush / close (zip central directory, etc.).
    fn finish(&mut self) -> PipeResult<()> {
        Ok(())
    }
}

/// In-memory store: `path → bytes` (tests, small pyramids).
#[derive(Default)]
pub struct MemoryStore {
    /// Everything stored, by path.
    pub files: alloc::collections::BTreeMap<String, Vec<u8>>,
}

impl TileStore for MemoryStore {
    fn put(&mut self, path: &str, bytes: &[u8]) -> PipeResult<()> {
        self.files.insert(String::from(path), bytes.to_vec());
        Ok(())
    }
}

/// Filesystem store rooted at a directory; parent directories are created
/// on demand.
#[cfg(feature = "std")]
pub struct FsStore {
    root: std::path::PathBuf,
    made: std::collections::HashSet<std::path::PathBuf>,
}

#[cfg(feature = "std")]
impl FsStore {
    /// Store under `root`.
    pub fn new(root: impl Into<std::path::PathBuf>) -> Self {
        Self {
            root: root.into(),
            made: std::collections::HashSet::new(),
        }
    }

    /// The root directory.
    pub fn root(&self) -> &std::path::Path {
        &self.root
    }
}

#[cfg(feature = "std")]
impl TileStore for FsStore {
    fn put(&mut self, path: &str, bytes: &[u8]) -> PipeResult<()> {
        let full = self.root.join(path);
        if let Some(parent) = full.parent()
            && !self.made.contains(parent)
        {
            std::fs::create_dir_all(parent).map_err(|e| {
                at!(PipeError::Op(alloc::format!(
                    "FsStore: create {}: {e}",
                    parent.display()
                )))
            })?;
            self.made.insert(parent.to_path_buf());
        }
        std::fs::write(&full, bytes).map_err(|e| {
            at!(PipeError::Op(alloc::format!(
                "FsStore: write {}: {e}",
                full.display()
            )))
        })
    }
}

/// Streaming zip store (entries stored uncompressed — tiles are already
/// compressed) for single-file CDN / object-storage deployment. Writes
/// sequentially to any [`Write`](std::io::Write); ZIP64 records are emitted
/// when the archive has more than 65 535 entries or exceeds 4 GiB. Entries
/// larger than 4 GiB are rejected.
#[cfg(feature = "std")]
pub struct ZipStore<W: std::io::Write + Send> {
    out: W,
    offset: u64,
    /// `(name, crc32, size, local header offset)`.
    entries: Vec<(String, u32, u32, u64)>,
    finished: bool,
}

#[cfg(feature = "std")]
impl<W: std::io::Write + Send> ZipStore<W> {
    /// Write the archive to `out`.
    pub fn new(out: W) -> Self {
        Self {
            out,
            offset: 0,
            entries: Vec::new(),
            finished: false,
        }
    }

    /// Entries written so far.
    pub fn entry_count(&self) -> usize {
        self.entries.len()
    }

    /// Finish (if not already) and return the writer.
    pub fn into_inner(mut self) -> PipeResult<W> {
        TileStore::finish(&mut self)?;
        Ok(self.out)
    }

    fn io(e: std::io::Error) -> whereat::At<PipeError> {
        at!(PipeError::Op(alloc::format!("ZipStore: {e}")))
    }

    fn write(&mut self, bytes: &[u8]) -> PipeResult<()> {
        self.out.write_all(bytes).map_err(Self::io)?;
        self.offset += bytes.len() as u64;
        Ok(())
    }
}

#[cfg(feature = "std")]
impl<W: std::io::Write + Send> TileStore for ZipStore<W> {
    fn put(&mut self, path: &str, bytes: &[u8]) -> PipeResult<()> {
        if self.finished {
            return Err(at!(PipeError::Op(String::from(
                "ZipStore: put after finish"
            ))));
        }
        let size = u32::try_from(bytes.len()).map_err(|_| {
            at!(PipeError::LimitExceeded(alloc::format!(
                "ZipStore: entry {path} is {} bytes; entries over 4 GiB are not supported",
                bytes.len()
            )))
        })?;
        let name = path.as_bytes();
        if name.len() > u16::MAX as usize {
            return Err(at!(PipeError::Op(String::from(
                "ZipStore: path longer than 65535 bytes"
            ))));
        }
        let crc = crc32(bytes);
        let header_offset = self.offset;
        let mut h = Vec::with_capacity(30 + name.len());
        h.extend_from_slice(&0x0403_4b50u32.to_le_bytes()); // local file header
        h.extend_from_slice(&20u16.to_le_bytes()); // version needed
        h.extend_from_slice(&0x0800u16.to_le_bytes()); // flags: UTF-8 names
        h.extend_from_slice(&0u16.to_le_bytes()); // method: stored
        h.extend_from_slice(&0u16.to_le_bytes()); // mod time
        h.extend_from_slice(&0x21u16.to_le_bytes()); // mod date (1980-01-01)
        h.extend_from_slice(&crc.to_le_bytes());
        h.extend_from_slice(&size.to_le_bytes()); // compressed
        h.extend_from_slice(&size.to_le_bytes()); // uncompressed
        h.extend_from_slice(&(name.len() as u16).to_le_bytes());
        h.extend_from_slice(&0u16.to_le_bytes()); // extra len
        h.extend_from_slice(name);
        self.write(&h)?;
        self.write(bytes)?;
        self.entries
            .push((String::from(path), crc, size, header_offset));
        Ok(())
    }

    fn finish(&mut self) -> PipeResult<()> {
        if self.finished {
            return Ok(());
        }
        self.finished = true;
        let cd_start = self.offset;
        let entries = core::mem::take(&mut self.entries);
        for (name, crc, size, off) in &entries {
            let name = name.as_bytes();
            let zip64 = *off >= 0xFFFF_FFFF;
            let mut c = Vec::with_capacity(46 + name.len() + 12);
            c.extend_from_slice(&0x0201_4b50u32.to_le_bytes()); // central dir header
            c.extend_from_slice(&(if zip64 { 45u16 } else { 20u16 }).to_le_bytes()); // made by
            c.extend_from_slice(&(if zip64 { 45u16 } else { 20u16 }).to_le_bytes()); // needed
            c.extend_from_slice(&0x0800u16.to_le_bytes());
            c.extend_from_slice(&0u16.to_le_bytes());
            c.extend_from_slice(&0u16.to_le_bytes());
            c.extend_from_slice(&0x21u16.to_le_bytes());
            c.extend_from_slice(&crc.to_le_bytes());
            c.extend_from_slice(&size.to_le_bytes());
            c.extend_from_slice(&size.to_le_bytes());
            c.extend_from_slice(&(name.len() as u16).to_le_bytes());
            c.extend_from_slice(&(if zip64 { 12u16 } else { 0u16 }).to_le_bytes()); // extra len
            c.extend_from_slice(&0u16.to_le_bytes()); // comment len
            c.extend_from_slice(&0u16.to_le_bytes()); // disk
            c.extend_from_slice(&0u16.to_le_bytes()); // internal attrs
            c.extend_from_slice(&0u32.to_le_bytes()); // external attrs
            c.extend_from_slice(&(if zip64 { 0xFFFF_FFFFu32 } else { *off as u32 }).to_le_bytes());
            c.extend_from_slice(name);
            if zip64 {
                c.extend_from_slice(&0x0001u16.to_le_bytes()); // zip64 extra
                c.extend_from_slice(&8u16.to_le_bytes());
                c.extend_from_slice(&off.to_le_bytes());
            }
            self.write(&c)?;
        }
        let cd_size = self.offset - cd_start;
        let count = entries.len() as u64;
        let need64 = count > 0xFFFF || cd_size >= 0xFFFF_FFFF || cd_start >= 0xFFFF_FFFF;
        if need64 {
            let z64_off = self.offset;
            let mut z = Vec::with_capacity(56 + 20);
            z.extend_from_slice(&0x0606_4b50u32.to_le_bytes()); // zip64 EOCD
            z.extend_from_slice(&44u64.to_le_bytes()); // size of remaining record
            z.extend_from_slice(&45u16.to_le_bytes());
            z.extend_from_slice(&45u16.to_le_bytes());
            z.extend_from_slice(&0u32.to_le_bytes()); // this disk
            z.extend_from_slice(&0u32.to_le_bytes()); // cd disk
            z.extend_from_slice(&count.to_le_bytes());
            z.extend_from_slice(&count.to_le_bytes());
            z.extend_from_slice(&cd_size.to_le_bytes());
            z.extend_from_slice(&cd_start.to_le_bytes());
            z.extend_from_slice(&0x0706_4b50u32.to_le_bytes()); // zip64 EOCD locator
            z.extend_from_slice(&0u32.to_le_bytes());
            z.extend_from_slice(&z64_off.to_le_bytes());
            z.extend_from_slice(&1u32.to_le_bytes());
            self.write(&z)?;
        }
        let mut e = Vec::with_capacity(22);
        e.extend_from_slice(&0x0605_4b50u32.to_le_bytes()); // EOCD
        e.extend_from_slice(&0u16.to_le_bytes());
        e.extend_from_slice(&0u16.to_le_bytes());
        let c16 = if count > 0xFFFF {
            0xFFFFu16
        } else {
            count as u16
        };
        e.extend_from_slice(&c16.to_le_bytes());
        e.extend_from_slice(&c16.to_le_bytes());
        e.extend_from_slice(&(cd_size.min(0xFFFF_FFFF) as u32).to_le_bytes());
        e.extend_from_slice(&(cd_start.min(0xFFFF_FFFF) as u32).to_le_bytes());
        e.extend_from_slice(&0u16.to_le_bytes());
        self.write(&e)?;
        self.out.flush().map_err(Self::io)
    }
}

/// CRC-32 (IEEE 802.3), as zip needs.
///
/// Slicing-by-8: consumes 8 bytes per iteration from eight 256-entry tables
/// instead of one byte from one. Tile bytes are the whole payload of a
/// [`ZipStore`] pyramid, and the byte-at-a-time form was measured as *all* of
/// zip's overhead over [`FsStore`] (10 000 × 1000 DZI: 0.105 s vs 0.024 s for
/// the same 229 tiles). The 8 KiB of tables is built once, on first use.
#[cfg(feature = "std")]
pub(super) fn crc32(data: &[u8]) -> u32 {
    static TABLE: std::sync::OnceLock<[[u32; 256]; 8]> = std::sync::OnceLock::new();
    let t = TABLE.get_or_init(|| {
        let mut t = [[0u32; 256]; 8];
        for (i, e) in t[0].iter_mut().enumerate() {
            let mut c = i as u32;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            *e = c;
        }
        for n in 1..8 {
            for i in 0..256 {
                let prev = t[n - 1][i];
                t[n][i] = (prev >> 8) ^ t[0][(prev & 0xFF) as usize];
            }
        }
        t
    });
    let mut crc = 0xFFFF_FFFFu32;
    let (blocks, tail) = data.as_chunks::<8>();
    for b in blocks {
        crc ^= u32::from_le_bytes([b[0], b[1], b[2], b[3]]);
        crc = t[7][(crc & 0xFF) as usize]
            ^ t[6][((crc >> 8) & 0xFF) as usize]
            ^ t[5][((crc >> 16) & 0xFF) as usize]
            ^ t[4][(crc >> 24) as usize]
            ^ t[3][b[4] as usize]
            ^ t[2][b[5] as usize]
            ^ t[1][b[6] as usize]
            ^ t[0][b[7] as usize];
    }
    for &b in tail {
        crc = t[0][((crc ^ u32::from(b)) & 0xFF) as usize] ^ (crc >> 8);
    }
    !crc
}
