#[cfg(feature = "std")]
use super::stores::crc32;
use super::*;
use crate::Sink;
use crate::strip::StripBuf;

/// Deterministic RGBA image with varying alpha.
fn image(w: u32, h: u32) -> Vec<u8> {
    let mut v = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            v.extend_from_slice(&[
                (x * 7) as u8,
                (y * 13) as u8,
                ((x ^ y) * 3) as u8,
                if (x / 5 + y / 7) % 3 == 0 {
                    0
                } else {
                    255 - ((x + y) % 40) as u8
                },
            ]);
        }
    }
    v
}

/// Reference: full-image shrink chain over `geometry`.
fn reference_levels(
    mut img: Vec<u8>,
    mut w: u32,
    mut h: u32,
    tile: u32,
    geometry: PyramidGeometry,
) -> Vec<StoredTile> {
    let mut out = vec![(w, h, img.clone())];
    loop {
        let done = match geometry {
            PyramidGeometry::ToOnePixel => w == 1 && h == 1,
            _ => w <= tile && h <= tile,
        };
        if done {
            break;
        }
        let (nw, nh) = (w.div_ceil(2), h.div_ceil(2));
        let mut next = Vec::with_capacity((nw * nh * 4) as usize);
        for y in 0..nh {
            let y0 = (2 * y) as usize;
            let y1 = ((2 * y + 1).min(h - 1)) as usize;
            let a = &img[y0 * w as usize * 4..(y0 + 1) * w as usize * 4];
            let b = &img[y1 * w as usize * 4..(y1 + 1) * w as usize * 4];
            next.extend_from_slice(&shrink_rows(a, b, w, 4, true));
        }
        img = next;
        w = nw;
        h = nh;
        out.push((w, h, img.clone()));
    }
    out
}

fn feed<W: TileWriter>(sink: &mut TilePyramidSink<W>, img: &[u8], w: u32, h: u32, strip_rows: u32) {
    let mut y = 0;
    while y < h {
        let rows = strip_rows.min(h - y);
        let mut buf = StripBuf::new(w, rows, crate::format::RGBA8_SRGB);
        for r in 0..rows {
            let s = ((y + r) * w * 4) as usize;
            buf.push_row(&img[s..s + (w * 4) as usize]);
        }
        sink.consume(&buf.as_strip()).unwrap();
        y += rows;
    }
    sink.finish().unwrap();
}

fn run(w: u32, h: u32, cfg: TilePyramidConfig, strip_rows: u32) -> (MemoryTileWriter, Vec<u8>) {
    let img = image(w, h);
    let mut sink = TilePyramidSink::new(
        w,
        h,
        crate::format::RGBA8_SRGB,
        cfg,
        MemoryTileWriter::default(),
    )
    .unwrap();
    feed(&mut sink, &img, w, h, strip_rows);
    (sink.into_writer(), img)
}

/// Pad `img` (w×h) into a canvas `cw×ch` with `bg`.
fn padded(img: &[u8], w: u32, h: u32, cw: u32, ch: u32, bg: [u8; 4]) -> Vec<u8> {
    let mut out = Vec::with_capacity((cw * ch * 4) as usize);
    for y in 0..ch {
        for x in 0..cw {
            if x < w && y < h {
                let i = ((y * w + x) * 4) as usize;
                out.extend_from_slice(&img[i..i + 4]);
            } else {
                out.extend_from_slice(&bg);
            }
        }
    }
    out
}

fn check(w: u32, h: u32, cfg: TilePyramidConfig, strip_rows: u32) {
    let (writer, img) = run(w, h, cfg, strip_rows);
    assert!(writer.finished());
    let (cw, ch, canvas) = match cfg.geometry {
        PyramidGeometry::PaddedSquare { background } => {
            let mut s = cfg.tile_size;
            while s < w.max(h) {
                s *= 2;
            }
            (s, s, padded(&img, w, h, s, s, background))
        }
        _ => (w, h, img),
    };
    let levels = reference_levels(canvas, cw, ch, cfg.tile_size, cfg.geometry);
    let n = levels.len() as u32 - 1;
    assert_eq!(
        writer.levels.len(),
        levels.len(),
        "level count {w}x{h} {cfg:?}"
    );
    let (aw, ah) = (levels.last().unwrap().0, levels.last().unwrap().1);
    assert_eq!(
        writer.levels[0],
        LevelInfo {
            level: 0,
            width: aw,
            height: ah
        }
    );
    let (t, o) = (cfg.tile_size, cfg.overlap);
    let mut seen = 0;
    for (i, (lw, lh, px)) in levels.iter().enumerate() {
        let level = n - i as u32;
        let (cols, rows) = (lw.div_ceil(t), lh.div_ceil(t));
        for c in 0..cols {
            for r in 0..rows {
                let (tw, th, data) = writer.tiles.get(&(level, c, r)).unwrap_or_else(|| {
                    panic!("missing tile L{level} ({c},{r}) for {w}x{h} {cfg:?}")
                });
                let x0 = (c * t).saturating_sub(o);
                let x1 = ((c + 1) * t + o).min(*lw);
                let y0 = (r * t).saturating_sub(o);
                let y1 = ((r + 1) * t + o).min(*lh);
                assert_eq!((*tw, *th), (x1 - x0, y1 - y0), "L{level} ({c},{r}) dims");
                for yy in y0..y1 {
                    let src = &px[((yy * lw + x0) * 4) as usize..((yy * lw + x1) * 4) as usize];
                    let got =
                        &data[((yy - y0) * tw * 4) as usize..((yy - y0 + 1) * tw * 4) as usize];
                    assert_eq!(got, src, "L{level} ({c},{r}) row {yy} for {w}x{h} {cfg:?}");
                }
                seen += 1;
            }
        }
    }
    assert_eq!(seen, writer.tiles.len(), "no extra tiles");
}

#[test]
fn dzi_pyramid_matches_full_image_reference() {
    check(300, 200, TilePyramidConfig::new(64, 1), 3);
    check(300, 200, TilePyramidConfig::new(64, 0), 16);
    check(257, 129, TilePyramidConfig::new(7, 2), 5);
    check(1, 1, TilePyramidConfig::default(), 1);
    check(2, 3, TilePyramidConfig::new(2, 1), 1);
    check(1000, 40, TilePyramidConfig::new(254, 1), 11);
}

#[test]
fn one_tile_and_padded_square_geometries_match_reference() {
    let zoomify = TilePyramidConfig::zoomify().with_geometry(PyramidGeometry::ToOneTile);
    let small = TilePyramidConfig {
        tile_size: 32,
        ..zoomify
    };
    check(300, 200, small, 7);
    check(31, 31, small, 31); // already one tile: a single level
    check(33, 5, small, 2);
    let google = TilePyramidConfig {
        tile_size: 32,
        overlap: 0,
        geometry: PyramidGeometry::PaddedSquare {
            background: [9, 8, 7, 255],
        },
    };
    check(300, 200, google, 7); // → 512² canvas, 5 levels
    check(32, 32, google, 32); // exactly one tile
    check(33, 1, google, 1); // → 64² canvas
}

#[test]
fn level_numbering_is_deep_zoom() {
    let sink = TilePyramidSink::new(
        1000,
        40,
        crate::format::RGBA8_SRGB,
        TilePyramidConfig::default(),
        MemoryTileWriter::default(),
    )
    .unwrap();
    // ceil(log2(1000)) = 10 → 11 levels, full image is level 10.
    assert_eq!(sink.level_count(), 11);
    let infos = sink.level_infos();
    assert_eq!(
        infos[10],
        LevelInfo {
            level: 10,
            width: 1000,
            height: 40
        }
    );
    assert_eq!(
        infos[9],
        LevelInfo {
            level: 9,
            width: 500,
            height: 20
        }
    );
    assert_eq!(
        infos[0],
        LevelInfo {
            level: 0,
            width: 1,
            height: 1
        }
    );
    assert!(sink.buffer_bytes_estimate() > 0);

    // Zoomify: stop at the first level that fits one 256 tile → 1000×40
    // halves to 500, 250 → 3 levels.
    let z = TilePyramidSink::new(
        1000,
        40,
        crate::format::RGBA8_SRGB,
        TilePyramidConfig::zoomify(),
        MemoryTileWriter::default(),
    )
    .unwrap();
    assert_eq!(z.level_count(), 3);
    assert_eq!(z.level_infos()[0].width, 250);
    // Google: 1000 → 1024 canvas, levels 1024/512/256 → 3 levels.
    let g = TilePyramidSink::new(
        1000,
        40,
        crate::format::RGBA8_SRGB,
        TilePyramidConfig::google_maps([0; 4]),
        MemoryTileWriter::default(),
    )
    .unwrap();
    assert_eq!(g.canvas_size(), (1024, 1024));
    assert_eq!(g.level_count(), 3);
}

#[test]
fn shrink_is_alpha_weighted_and_replicates_odd_columns() {
    // Transparent red must not tint an opaque blue neighbour.
    let a = [255, 0, 0, 0, 0, 0, 255, 255, 9, 9, 9, 255];
    let b = [255, 0, 0, 0, 0, 0, 255, 255, 9, 9, 9, 255];
    let out = shrink_rows(&a, &b, 3, 4, true);
    assert_eq!(&out[..4], &[0, 0, 255, 128]);
    // Odd width: last column pairs with itself.
    assert_eq!(&out[4..8], &[9, 9, 9, 255]);
    // Plain mean without alpha.
    let out = shrink_rows(&[10, 20, 30, 40], &[50, 60, 70, 80], 2, 2, false);
    assert_eq!(
        out,
        vec![(10 + 30 + 50 + 70 + 2) / 4, (20 + 40 + 60 + 80 + 2) / 4]
    );
}

#[test]
fn rejects_bad_geometry_and_row_counts() {
    let f = crate::format::RGBA8_SRGB;
    assert!(
        TilePyramidSink::new(
            0,
            5,
            f.clone(),
            TilePyramidConfig::default(),
            MemoryTileWriter::default()
        )
        .is_err()
    );
    assert!(
        TilePyramidSink::new(
            5,
            5,
            f.clone(),
            TilePyramidConfig::new(4, 4),
            MemoryTileWriter::default()
        )
        .is_err()
    );
    assert!(
        TilePyramidSink::new(
            5,
            5,
            crate::format::RGBAF32_LINEAR,
            TilePyramidConfig::default(),
            MemoryTileWriter::default()
        )
        .is_err()
    );
    let mut sink = TilePyramidSink::new(
        4,
        4,
        f,
        TilePyramidConfig::new(2, 0),
        MemoryTileWriter::default(),
    )
    .unwrap();
    assert!(sink.finish().is_err(), "finish before all rows");
}

#[test]
fn blank_detection_compares_first_bpp_channels_within_threshold() {
    let data = [10, 20, 30, 255, 12, 18, 31, 255];
    let t = TileRef {
        level: 0,
        col: 0,
        row: 0,
        width: 2,
        height: 1,
        format: crate::format::RGBA8_SRGB,
        data: &data,
    };
    assert!(t.is_blank(&[11, 19, 30, 255], 2));
    assert!(t.is_blank(&[11, 19, 30, 255], 1));
    assert!(!t.is_blank(&[11, 19, 30, 255], 0));
    assert!(!t.is_blank(&[11, 19, 60, 255], 2));
    assert!(!t.is_blank(&[11, 19], 2), "background shorter than bpp");
}

#[test]
fn zoomify_tile_numbering_is_sequential_from_the_apex() {
    // Apex 1×1 tiles, then a 2×2 level, then a 3×2 level.
    let levels = [
        LevelInfo {
            level: 0,
            width: 200,
            height: 100,
        },
        LevelInfo {
            level: 1,
            width: 400,
            height: 300,
        },
        LevelInfo {
            level: 2,
            width: 700,
            height: 500,
        },
    ];
    let n = |k| ZoomifyLayout::tile_number(k, &levels, 256);
    assert_eq!(n((0, 0, 0)), 0);
    assert_eq!(n((1, 0, 0)), 1);
    assert_eq!(n((1, 1, 0)), 2);
    assert_eq!(n((1, 0, 1)), 3);
    assert_eq!(n((1, 1, 1)), 4);
    assert_eq!(n((2, 0, 0)), 5);
    assert_eq!(n((2, 2, 1)), 5 + 3 + 2);
    let l = ZoomifyLayout::new("jpg");
    let cfg = TilePyramidConfig::zoomify();
    assert_eq!(
        l.tile_path((2, 2, 1), (188, 244), &levels, cfg, (700, 500)),
        "TileGroup0/2-2-1.jpg"
    );
    let (path, xml) = l.descriptors(&levels, cfg, (700, 500), 11).remove(0);
    assert_eq!(path, "ImageProperties.xml");
    let xml = String::from_utf8(xml).unwrap();
    assert!(
        xml.contains("NUMTILES=\"11\"") && xml.contains("WIDTH=\"700\""),
        "{xml}"
    );
}

#[test]
fn iiif3_paths_are_full_resolution_regions() {
    // 700×500 at 256 tiles → levels 700, 350, 175, 88, 44, 22, 11, 6, 3, 2, 1.
    let dims = level_dims(700, 500, 256, PyramidGeometry::ToOnePixel);
    let n = dims.len() as u32 - 1;
    let levels: Vec<LevelInfo> = dims
        .iter()
        .rev()
        .enumerate()
        .map(|(i, &(w, h))| LevelInfo {
            level: i as u32,
            width: w,
            height: h,
        })
        .collect();
    let l = Iiif3Layout::new("img", "jpg");
    let cfg = TilePyramidConfig {
        tile_size: 256,
        ..TilePyramidConfig::iiif()
    };
    // Full res, second column: x = 256, width clipped to 700 - 512 = 188.
    assert_eq!(
        l.tile_path((n, 2, 1), (188, 244), &levels, cfg, (700, 500)),
        "img/512,256,188,244/188,244/0/default.jpg"
    );
    // One level down (scale 2): tile (1,0) covers 512..700 → w 188 at
    // full res, tile itself 94 px wide.
    assert_eq!(
        l.tile_path((n - 1, 1, 0), (94, 250), &levels, cfg, (700, 500)),
        "img/512,0,188,500/94,250/0/default.jpg"
    );
    let (path, json) = l.descriptors(&levels, cfg, (700, 500), 0).remove(0);
    assert_eq!(path, "img/info.json");
    let json = String::from_utf8(json).unwrap();
    assert!(json.contains("\"width\":700,\"height\":500"), "{json}");
    assert!(
        json.contains("\"scaleFactors\":[1,2,4,8,16,32,64,128,256,512,1024]"),
        "{json}"
    );
    assert!(json.contains("{\"width\":1,\"height\":1}"), "{json}");
}

#[test]
fn layouts_reject_mismatched_geometry() {
    let levels = [LevelInfo {
        level: 0,
        width: 1,
        height: 1,
    }];
    assert!(
        DziLayout::new("a", "png")
            .validate(&levels, TilePyramidConfig::zoomify())
            .is_err()
    );
    assert!(
        Iiif3Layout::new("a", "png")
            .validate(&levels, TilePyramidConfig::dzi())
            .is_err()
    );
    assert!(
        GoogleMapsLayout::new("png")
            .validate(&levels, TilePyramidConfig::iiif())
            .is_err()
    );
    assert!(
        ZoomifyLayout::new("png")
            .validate(&levels, TilePyramidConfig::google_maps([0; 4]))
            .is_err()
    );
    assert!(
        DziLayout::new("a", "png")
            .validate(&levels, TilePyramidConfig::dzi())
            .is_ok()
    );
    assert!(
        Iiif3Layout::new("a", "png")
            .validate(&levels, TilePyramidConfig::iiif())
            .is_ok()
    );
    assert!(
        GoogleMapsLayout::new("png")
            .validate(&levels, TilePyramidConfig::google_maps([0; 4]))
            .is_ok()
    );
    assert!(
        ZoomifyLayout::new("png")
            .validate(&levels, TilePyramidConfig::zoomify())
            .is_ok()
    );
}

#[cfg(feature = "std")]
#[test]
fn crc32_matches_known_vectors() {
    assert_eq!(crc32(b""), 0);
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
}

/// The slicing-by-8 CRC must equal the textbook byte-at-a-time form at
/// every length, including the 0..8-byte tails either side of a block.
#[cfg(feature = "std")]
#[test]
fn crc32_matches_byte_at_a_time_at_every_length() {
    fn reference(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &b in data {
            let mut c = (crc ^ u32::from(b)) & 0xFF;
            for _ in 0..8 {
                c = if c & 1 != 0 {
                    0xEDB8_8320 ^ (c >> 1)
                } else {
                    c >> 1
                };
            }
            crc = c ^ (crc >> 8);
        }
        !crc
    }
    let mut state = 0x1234_5678_9ABC_DEF0u64;
    let data: Vec<u8> = (0..300)
        .map(|_| {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            (state >> 32) as u8
        })
        .collect();
    for len in 0..=data.len() {
        assert_eq!(
            crc32(&data[..len]),
            reference(&data[..len]),
            "crc32 diverged at len {len}"
        );
    }
}

/// The straightforward per-output-pixel form `shrink_rows` was before the
/// fixed-array rewrite. Kept as the oracle for
/// [`shrink_rows_matches_reference_bit_for_bit`] — the fast paths must be
/// byte-identical, not merely close.
fn shrink_rows_reference(a: &[u8], b: &[u8], w: u32, bpp: usize, alpha: bool) -> Vec<u8> {
    let out_w = w.div_ceil(2) as usize;
    let mut out = vec![0u8; out_w * bpp];
    let last = w as usize - 1;
    for x in 0..out_w {
        let x0 = 2 * x;
        let x1 = (2 * x + 1).min(last);
        let p = [
            &a[x0 * bpp..x0 * bpp + bpp],
            &a[x1 * bpp..x1 * bpp + bpp],
            &b[x0 * bpp..x0 * bpp + bpp],
            &b[x1 * bpp..x1 * bpp + bpp],
        ];
        let dst = &mut out[x * bpp..x * bpp + bpp];
        if alpha && bpp == 4 {
            let a_sum: u32 = p.iter().map(|q| u32::from(q[3])).sum();
            for c in 0..3 {
                let num: u32 = p.iter().map(|q| u32::from(q[c]) * u32::from(q[3])).sum();
                dst[c] = (num + a_sum / 2).checked_div(a_sum).unwrap_or(0) as u8;
            }
            dst[3] = ((a_sum + 2) / 4) as u8;
        } else {
            for c in 0..bpp {
                let sum: u32 = p.iter().map(|q| u32::from(q[c])).sum();
                dst[c] = ((sum + 2) / 4) as u8;
            }
        }
    }
    out
}

/// Every (width, bpp, alpha) the sink can hand `shrink_rows` must produce
/// exactly the reference bytes — including the odd-width replicated
/// column, fully transparent blocks (`a_sum == 0`), and saturated alpha.
#[test]
fn shrink_rows_matches_reference_bit_for_bit() {
    // Deterministic pseudo-random bytes, plus the 0 / 255 corners that
    // exercise the alpha-weighted divide.
    let mut state = 0x2545_F491_4F6C_DD1Du64;
    let mut byte = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        match state % 16 {
            0 => 0u8,
            1 => 255,
            _ => (state >> 24) as u8,
        }
    };
    // `opaque` forces every alpha byte to 255 so the RGBA8 fast path (which
    // is only reached when both rows are fully opaque) is exercised too.
    for &bpp in &[1usize, 2, 3, 4] {
        for alpha in [false, true] {
            for opaque in [false, true] {
                for w in 1u32..=33 {
                    let n = w as usize * bpp;
                    let mut a: Vec<u8> = (0..n).map(|_| byte()).collect();
                    let mut b: Vec<u8> = (0..n).map(|_| byte()).collect();
                    if opaque && bpp == 4 {
                        for px in a.as_chunks_mut::<4>().0 {
                            px[3] = 255;
                        }
                        for px in b.as_chunks_mut::<4>().0 {
                            px[3] = 255;
                        }
                    }
                    assert_eq!(
                        shrink_rows(&a, &b, w, bpp, alpha),
                        shrink_rows_reference(&a, &b, w, bpp, alpha),
                        "shrink_rows diverged at w={w} bpp={bpp} alpha={alpha} opaque={opaque}"
                    );
                }
            }
            // A wide row so the chunked path runs many iterations.
            let w = 1024u32;
            let n = w as usize * bpp;
            let a: Vec<u8> = (0..n).map(|_| byte()).collect();
            let b: Vec<u8> = (0..n).map(|_| byte()).collect();
            assert_eq!(
                shrink_rows(&a, &b, w, bpp, alpha),
                shrink_rows_reference(&a, &b, w, bpp, alpha),
                "shrink_rows diverged at w=1024 bpp={bpp} alpha={alpha}"
            );
        }
    }
}

#[cfg(feature = "std")]
#[test]
fn sequential_pyramid_writer_uses_single_tile_scratch_and_matches_parallel() {
    let (w, h) = (1024u32, 300u32);
    let img = image(w, h);
    let cfg = TilePyramidConfig::new(64, 1);

    let seq_writer =
        PyramidWriter::new(DziLayout::new("seq", "raw"), MemoryStore::default(), |t| {
            Ok(t.data.to_vec())
        });
    let par_writer =
        PyramidWriter::new(DziLayout::new("seq", "raw"), MemoryStore::default(), |t| {
            Ok(t.data.to_vec())
        })
        .with_threads(4);

    let mut seq_sink =
        TilePyramidSink::with_pyramid_writer(w, h, crate::format::RGBA8_SRGB, cfg, seq_writer)
            .unwrap();
    let mut par_sink =
        TilePyramidSink::with_pyramid_writer(w, h, crate::format::RGBA8_SRGB, cfg, par_writer)
            .unwrap();

    // 16 tile columns wide: single-tile scratch is 15 tiles smaller than full-row scratch.
    let edge = (cfg.tile_size + 2 * cfg.overlap) as u64;
    let one_tile = edge * edge * 4;
    let expected_saving = one_tile * (w.div_ceil(cfg.tile_size) as u64 - 1);
    assert_eq!(
        par_sink.buffer_bytes_estimate() - seq_sink.buffer_bytes_estimate(),
        expected_saving,
        "sequential PyramidWriter must allocate 1-tile scratch instead of full-row scratch"
    );

    feed(&mut seq_sink, &img, w, h, 16);
    feed(&mut par_sink, &img, w, h, 16);
    assert_eq!(
        seq_sink.into_writer().into_store().files,
        par_sink.into_writer().into_store().files
    );
}

#[cfg(feature = "std")]
#[test]
fn google_maps_skips_blank_padded_tiles_by_default_and_allows_opt_out() {
    let (w, h) = (300u32, 200u32);
    let img = image(w, h);
    let bg = [1, 2, 3, 255];
    let cfg = TilePyramidConfig {
        tile_size: 128,
        ..TilePyramidConfig::google_maps(bg)
    };

    // Default: skips pure-background padded tiles automatically.
    let default_writer =
        PyramidWriter::new(GoogleMapsLayout::new("raw"), MemoryStore::default(), |t| {
            Ok(t.data.to_vec())
        });
    let mut default_sink =
        TilePyramidSink::with_pyramid_writer(w, h, crate::format::RGBA8_SRGB, cfg, default_writer)
            .unwrap();
    feed(&mut default_sink, &img, w, h, 16);
    let default_w = default_sink.into_writer();
    assert_eq!(default_w.tiles_skipped(), 12);
    assert_eq!(default_w.tiles_written(), 9);

    // Explicit opt-out: emits all 21 tiles (16 + 4 + 1).
    let full_writer =
        PyramidWriter::new(GoogleMapsLayout::new("raw"), MemoryStore::default(), |t| {
            Ok(t.data.to_vec())
        })
        .without_skip_blanks();
    let mut full_sink =
        TilePyramidSink::with_pyramid_writer(w, h, crate::format::RGBA8_SRGB, cfg, full_writer)
            .unwrap();
    feed(&mut full_sink, &img, w, h, 16);
    let full_w = full_sink.into_writer();
    assert_eq!(full_w.tiles_skipped(), 0);
    assert_eq!(full_w.tiles_written(), 21);
}
