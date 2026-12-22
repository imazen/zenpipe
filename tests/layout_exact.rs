//! A `Layout` node whose plan keeps the size moves samples exactly (zenpipe
//! issue 107), and a plan that resizes puts its padding where the plan places
//! it on the final, oriented canvas. Codec-free: every expected canvas is
//! authored here from the EXIF orientation definitions, not taken from zenpipe.

use hashbrown::HashMap;
use zenlayout::{CanvasColor, LayoutPlan, Orientation, Rect, Size};
use zenpipe::graph::{EdgeKind, NodeOp, PipelineGraph};
use zenpipe::sources::MaterializedSource;
use zenpipe::{Source, format};

const ORIENTATIONS: [Orientation; 8] = [
    Orientation::Identity,
    Orientation::FlipH,
    Orientation::Rotate180,
    Orientation::FlipV,
    Orientation::Transpose,
    Orientation::Rotate90,
    Orientation::Transverse,
    Orientation::Rotate270,
];

/// Where sample `(x, y)` of a `w`×`h` raster lands under EXIF orientation `o`.
fn turn(o: Orientation, x: u32, y: u32, w: u32, h: u32) -> (u32, u32) {
    match o {
        Orientation::Identity => (x, y),
        Orientation::FlipH => (w - 1 - x, y),
        Orientation::Rotate180 => (w - 1 - x, h - 1 - y),
        Orientation::FlipV => (x, h - 1 - y),
        Orientation::Transpose => (y, x),
        Orientation::Rotate90 => (h - 1 - y, x),
        Orientation::Transverse => (h - 1 - y, w - 1 - x),
        Orientation::Rotate270 => (y, w - 1 - x),
    }
}

fn turned(o: Orientation, w: u32, h: u32) -> Size {
    if o.swaps_axes() {
        Size::new(h, w)
    } else {
        Size::new(w, h)
    }
}

/// Opaque RGBA8 samples unique per row and column.
fn samples(w: u32, h: u32) -> Vec<u8> {
    let mut out = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            out.extend_from_slice(&[x as u8, y as u8, (x * 7 + y * 13) as u8, 255]);
        }
    }
    out
}

/// Run `plan` through a Source → Layout → Output graph.
fn run_layout(plan: LayoutPlan, w: u32, h: u32, data: Vec<u8>) -> (u32, u32, Vec<u8>) {
    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);
    let layout = g.add_node(NodeOp::Layout {
        plan,
        filter: zenresize::Filter::Robidoux,
    });
    let out = g.add_node(NodeOp::Output);
    g.add_edge(src, layout, EdgeKind::Input);
    g.add_edge(layout, out, EdgeKind::Input);
    let mut sources: HashMap<usize, Box<dyn Source>> = HashMap::new();
    sources.insert(
        src,
        Box::new(MaterializedSource::from_data(
            data,
            w,
            h,
            format::RGBA8_SRGB,
        )),
    );
    let mut pipeline = g.compile(sources).unwrap();
    let (ow, oh) = (pipeline.width(), pipeline.height());
    let mut pixels = Vec::new();
    while let Some(strip) = pipeline.next().unwrap() {
        for r in 0..strip.height() {
            pixels.extend_from_slice(strip.row(r));
        }
    }
    (ow, oh, pixels)
}

/// Trim, orient, then place on a canvas of `bg` (negative offsets cut the
/// content at the top-left edge).
fn authored(
    src: &[u8],
    w: u32,
    trim: Rect,
    o: Orientation,
    canvas: Size,
    place: (i32, i32),
    bg: [u8; 4],
) -> Vec<u8> {
    let mut out = bg.repeat((canvas.width * canvas.height) as usize);
    for ty in 0..trim.height {
        for tx in 0..trim.width {
            let (dx, dy) = turn(o, tx, ty, trim.width, trim.height);
            let (cx, cy) = (dx as i64 + place.0 as i64, dy as i64 + place.1 as i64);
            if cx < 0 || cy < 0 || cx >= canvas.width as i64 || cy >= canvas.height as i64 {
                continue;
            }
            let s = (((trim.y + ty) * w + trim.x + tx) * 4) as usize;
            let d = ((cy as u32 * canvas.width + cx as u32) * 4) as usize;
            out[d..d + 4].copy_from_slice(&src[s..s + 4]);
        }
    }
    out
}

#[test]
fn a_size_preserving_layout_moves_every_sample_exactly() {
    // Odd sizes: the last 16-row source strip is short, and a trim starts
    // and ends inside strips.
    let (w, h) = (29u32, 19u32);
    let data = samples(w, h);
    let bg = [10, 20, 30, 40];
    let mut wrong = Vec::new();
    for o in ORIENTATIONS {
        let full = Rect::new(0, 0, w, h);
        let trim = Rect::new(3, 5, 17, 11);
        let t = turned(o, trim.width, trim.height);
        let cases = [
            ("orientation", full, None, turned(o, w, h), (0, 0)),
            ("trim", trim, Some(trim), t, (0, 0)),
            (
                "trim+pad",
                trim,
                Some(trim),
                Size::new(t.width + 5, t.height + 3),
                (1, 2),
            ),
            ("trim+negative placement", trim, Some(trim), t, (-2, -1)),
        ];
        for (name, region, plan_trim, canvas, place) in cases {
            let mut plan = LayoutPlan::identity(turned(o, region.width, region.height))
                .with_remaining_orientation(o)
                .with_canvas(canvas)
                .with_placement(place.0, place.1)
                .with_canvas_color(CanvasColor::Srgb {
                    r: bg[0],
                    g: bg[1],
                    b: bg[2],
                    a: bg[3],
                });
            if let Some(r) = plan_trim {
                plan = plan.with_trim(r);
            }
            let expected = authored(&data, w, region, o, canvas, place, bg);
            let (ow, oh, got) = run_layout(plan, w, h, data.clone());
            if (ow, oh) != (canvas.width, canvas.height) {
                wrong.push(format!(
                    "{o:?} {name}: {ow}x{oh}, expected {}x{}",
                    canvas.width, canvas.height
                ));
                continue;
            }
            let differ = got.iter().zip(&expected).filter(|(a, b)| a != b).count();
            let max = got
                .iter()
                .zip(&expected)
                .map(|(a, b)| a.abs_diff(*b))
                .max()
                .unwrap_or(0);
            if got.len() != expected.len() || differ != 0 {
                wrong.push(format!(
                    "{o:?} {name}: {differ}/{} samples differ (max {max}), {} bytes for {}",
                    expected.len(),
                    got.len(),
                    expected.len()
                ));
            }
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

#[test]
fn a_resizing_layout_pads_where_the_plan_places_the_content() {
    // Opaque content on a transparent canvas: resampling keeps the content
    // opaque, so alpha alone says where the resizer put the content.
    let (w, h) = (40u32, 24u32);
    let data = [200u8, 100, 50, 255].repeat((w * h) as usize);
    let mut wrong = Vec::new();
    for o in ORIENTATIONS {
        let content = turned(o, w / 2, h / 2);
        // Uneven margins: left 2, right 5, top 1, bottom 3.
        let canvas = Size::new(content.width + 7, content.height + 4);
        let (px, py) = (2u32, 1u32);
        let plan = LayoutPlan::identity(canvas)
            .with_resize_to(content)
            .with_remaining_orientation(o)
            .with_canvas(canvas)
            .with_placement(px as i32, py as i32)
            .with_canvas_color(CanvasColor::Transparent);
        let (ow, oh, got) = run_layout(plan, w, h, data.clone());
        if (ow, oh) != (canvas.width, canvas.height) {
            wrong.push(format!(
                "{o:?}: {ow}x{oh}, expected {}x{}",
                canvas.width, canvas.height
            ));
            continue;
        }
        let mut misplaced = 0;
        let mut first = None;
        for y in 0..oh {
            for x in 0..ow {
                let inside =
                    (px..px + content.width).contains(&x) && (py..py + content.height).contains(&y);
                let i = ((y * ow + x) * 4) as usize;
                let ok = if inside {
                    got[i + 3] == 255
                } else {
                    got[i..i + 4] == [0, 0, 0, 0]
                };
                if !ok {
                    misplaced += 1;
                    first.get_or_insert((x, y));
                }
            }
        }
        if misplaced != 0 {
            wrong.push(format!(
                "{o:?}: {misplaced}/{} pixels misplaced, first at {:?}",
                ow * oh,
                first.unwrap()
            ));
        }
    }
    assert!(wrong.is_empty(), "{}", wrong.join("\n"));
}

/// Run `plan` through Source -> Layout -> Output at an arbitrary PixelFormat.
fn run_layout_fmt(
    plan: LayoutPlan,
    w: u32,
    h: u32,
    fmt: zenpipe::PixelFormat,
    data: Vec<u8>,
) -> (u32, u32, zenpipe::PixelFormat, Vec<u8>) {
    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);
    let layout = g.add_node(NodeOp::Layout {
        plan,
        filter: zenresize::Filter::Lanczos,
    });
    let out = g.add_node(NodeOp::Output);
    g.add_edge(src, layout, EdgeKind::Input);
    g.add_edge(layout, out, EdgeKind::Input);
    let mut sources: HashMap<usize, Box<dyn Source>> = HashMap::new();
    sources.insert(
        src,
        Box::new(MaterializedSource::from_data(data, w, h, fmt)),
    );
    let mut pipeline = g.compile(sources).unwrap();
    let (ow, oh, ofmt) = (pipeline.width(), pipeline.height(), pipeline.format());
    let mut pixels = Vec::new();
    while let Some(strip) = pipeline.next().unwrap() {
        for r in 0..strip.height() {
            pixels.extend_from_slice(strip.row(r));
        }
    }
    (ow, oh, ofmt, pixels)
}

fn orient_bytes(src: &[u8], w: u32, h: u32, bpp: usize, o: Orientation) -> Vec<u8> {
    let out_sz = turned(o, w, h);
    let mut out = vec![0u8; out_sz.width as usize * out_sz.height as usize * bpp];
    for y in 0..h {
        for x in 0..w {
            let (dx, dy) = turn(o, x, y, w, h);
            let s = (y as usize * w as usize + x as usize) * bpp;
            let d = (dy as usize * out_sz.width as usize + dx as usize) * bpp;
            out[d..d + bpp].copy_from_slice(&src[s..s + bpp]);
        }
    }
    out
}

#[test]
fn u16_and_f32_rotated_padded_layout_and_constrain_match_reference() {
    let (w, h) = (32u32, 20u32);
    let (rw, rh) = (18u32, 12u32);
    let mut u16_pixels = Vec::with_capacity((w * h * 4) as usize);
    let mut f32_pixels = Vec::with_capacity((w * h * 4) as usize);
    for y in 0..h {
        for x in 0..w {
            u16_pixels.extend_from_slice(&[
                (x * 1900) as u16,
                (y * 3000) as u16,
                ((x * 7 + y * 13) * 200) as u16,
                65535,
            ]);
            f32_pixels.extend_from_slice(&[
                x as f32 / w as f32,
                y as f32 / h as f32,
                ((x + y) as f32) / (w + h) as f32,
                1.0,
            ]);
        }
    }
    let u16_bytes: Vec<u8> = bytemuck::cast_slice(&u16_pixels).to_vec();
    let f32_bytes: Vec<u8> = bytemuck::cast_slice(&f32_pixels).to_vec();

    let test_orients = [
        Orientation::FlipH,
        Orientation::Rotate180,
        Orientation::FlipV,
        Orientation::Rotate90,
        Orientation::Rotate270,
    ];

    for (fmt, bytes, bpp) in [
        (zenpipe::PixelFormat::RGBA16_SRGB, u16_bytes, 8usize),
        (format::RGBAF32_LINEAR, f32_bytes, 16usize),
    ] {
        // Reference: unoriented resize without padding, then exact byte orientation.
        let base_plan = LayoutPlan::identity(Size::new(rw, rh)).with_resize_to(Size::new(rw, rh));
        let (bw, bh, bfmt, base) = run_layout_fmt(base_plan, w, h, fmt.clone(), bytes.clone());
        assert_eq!((bw, bh), (rw, rh));
        assert_eq!(bfmt, fmt);

        for o in test_orients {
            let content = turned(o, rw, rh);
            // Layout without padding: must match orient_bytes(base, o) bit-for-bit.
            let plan = LayoutPlan::identity(content)
                .with_resize_to(content)
                .with_remaining_orientation(o)
                .with_canvas(content);
            let (ow, oh, ofmt, got) = run_layout_fmt(plan, w, h, fmt.clone(), bytes.clone());
            assert_eq!((ow, oh), (content.width, content.height));
            assert_eq!(ofmt, fmt);
            assert_eq!(
                got,
                orient_bytes(&base, rw, rh, bpp, o),
                "Layout {fmt:?} {o:?}"
            );

            // Layout with asymmetric padding: content region must match bit-for-bit.
            let canvas = Size::new(content.width + 5, content.height + 3);
            let (px, py) = (2u32, 1u32);
            let padded_plan = LayoutPlan::identity(canvas)
                .with_resize_to(content)
                .with_remaining_orientation(o)
                .with_canvas(canvas)
                .with_placement(px as i32, py as i32)
                .with_canvas_color(CanvasColor::Transparent);
            let (pw, ph, pfmt, pgot) =
                run_layout_fmt(padded_plan, w, h, fmt.clone(), bytes.clone());
            assert_eq!((pw, ph), (canvas.width, canvas.height));
            assert_eq!(pfmt, fmt);
            let expected = orient_bytes(&base, rw, rh, bpp, o);
            for y in 0..content.height as usize {
                let src_row = &expected
                    [y * content.width as usize * bpp..(y + 1) * content.width as usize * bpp];
                let dst_start = ((y + py as usize) * pw as usize + px as usize) * bpp;
                assert_eq!(
                    &pgot[dst_start..dst_start + src_row.len()],
                    src_row,
                    "padded Layout {fmt:?} {o:?} row {y}"
                );
            }
        }

        // Constrain with Rotate90 (EXIF 6) + advanced knob (kernel_width_scale)
        let mut g = PipelineGraph::new();
        let src = g.add_node(NodeOp::Source);
        let c = g.add_node(NodeOp::Constrain {
            mode: zenlayout::ConstraintMode::Distort,
            w: Some(rh),
            h: Some(rw),
            orientation: Some(6),
            filter: Some(zenresize::Filter::Lanczos),
            unsharp_percent: None,
            gravity: None,
            canvas_color: None,
            matte_color: None,
            scaling_linear: None,
            kernel_width_scale: Some(1.0),
            kernel_lobe_ratio: None,
            post_blur: None,
            up_filter: None,
            resample_when: None,
            sharpen_when: None,
        });
        let out = g.add_node(NodeOp::Output);
        g.add_edge(src, c, EdgeKind::Input);
        g.add_edge(c, out, EdgeKind::Input);
        let mut sources: HashMap<usize, Box<dyn Source>> = HashMap::new();
        sources.insert(
            src,
            Box::new(MaterializedSource::from_data(bytes, w, h, fmt.clone())),
        );
        let mut pipe = g.compile(sources).unwrap();
        assert_eq!((pipe.width(), pipe.height()), (rh, rw));
        assert_eq!(pipe.format(), fmt);
        let mut cgot = Vec::new();
        while let Some(strip) = pipe.next().unwrap() {
            for r in 0..strip.height() {
                cgot.extend_from_slice(strip.row(r));
            }
        }
        assert_eq!(
            cgot,
            orient_bytes(&base, rw, rh, bpp, Orientation::Rotate90),
            "Constrain {fmt:?} Rotate90"
        );
    }
}

#[test]
fn hdr_rotated_layout_composite_preserves_values_above_one() {
    let (fg_w, fg_h) = (24u32, 16u32);
    let fg_pixels: Vec<f32> = [2.5f32, 1.5, 0.5, 1.0].repeat((fg_w * fg_h) as usize);
    let (bg_w, bg_h) = (12u32, 16u32);
    let bg_pixels: Vec<f32> = [0.1f32, 0.2, 0.3, 1.0].repeat((bg_w * bg_h) as usize);

    // Rotate90 turns 16x12 pre-orient resize into 12x16 canvas.
    let plan = LayoutPlan::identity(Size::new(bg_w, bg_h))
        .with_resize_to(Size::new(bg_w, bg_h))
        .with_remaining_orientation(Orientation::Rotate90)
        .with_canvas(Size::new(bg_w, bg_h));

    let mut g = PipelineGraph::new();
    let fg_src = g.add_node(NodeOp::Source);
    let bg_src = g.add_node(NodeOp::Source);
    let comp = g.add_node(NodeOp::LayoutComposite {
        plan,
        filter: zenresize::Filter::Lanczos,
    });
    let out = g.add_node(NodeOp::Output);
    g.add_edge(fg_src, comp, EdgeKind::Input);
    g.add_edge(bg_src, comp, EdgeKind::Canvas);
    g.add_edge(comp, out, EdgeKind::Input);

    let mut sources: HashMap<usize, Box<dyn Source>> = HashMap::new();
    sources.insert(
        fg_src,
        Box::new(MaterializedSource::from_data(
            bytemuck::cast_slice(&fg_pixels).to_vec(),
            fg_w,
            fg_h,
            format::RGBAF32_LINEAR_PREMUL,
        )),
    );
    sources.insert(
        bg_src,
        Box::new(MaterializedSource::from_data(
            bytemuck::cast_slice(&bg_pixels).to_vec(),
            bg_w,
            bg_h,
            format::RGBAF32_LINEAR_PREMUL,
        )),
    );

    let mut pipe = g.compile(sources).unwrap();
    assert_eq!((pipe.width(), pipe.height()), (bg_w, bg_h));
    let mut out_bytes = Vec::new();
    while let Some(strip) = pipe.next().unwrap() {
        for r in 0..strip.height() {
            out_bytes.extend_from_slice(strip.row(r));
        }
    }
    let out_f32: &[f32] = bytemuck::cast_slice(&out_bytes);
    for px in out_f32.as_chunks::<4>().0 {
        assert!((px[0] - 2.5).abs() < 1e-3, "HDR R clamped: {}", px[0]);
        assert!((px[1] - 1.5).abs() < 1e-3, "HDR G clamped: {}", px[1]);
        assert!((px[2] - 0.5).abs() < 1e-3, "HDR B mismatch: {}", px[2]);
        assert!((px[3] - 1.0).abs() < 1e-3, "alpha mismatch: {}", px[3]);
    }
}

#[test]
fn native_gray_alpha_streams_without_rgba_widening() {
    let graya8 = zenpipe::PixelFormat::GRAYA8_SRGB;
    let graya16 = zenpipe::PixelFormat::GRAYA8_SRGB
        .with_layout(zenpipe::SampleLayout::GRAYA16)
        .unwrap();
    assert!(zenpipe::sources::is_zenresize_native(&graya8));
    assert!(zenpipe::sources::is_zenresize_native(&graya16));

    let (w, h, ow, oh) = (20u32, 16u32, 10u32, 8u32);
    let data8: Vec<u8> = (0..(w * h * 2) as usize)
        .map(|i| ((i * 37) & 0xff) as u8)
        .collect();
    let plan = LayoutPlan::identity(Size::new(oh, ow))
        .with_resize_to(Size::new(oh, ow))
        .with_remaining_orientation(Orientation::Rotate90)
        .with_canvas(Size::new(oh, ow));
    let (rw, rh, rfmt, got8) = run_layout_fmt(plan.clone(), w, h, graya8.clone(), data8);
    assert_eq!((rw, rh), (oh, ow));
    assert_eq!(rfmt, graya8);
    assert_eq!(got8.len(), (oh * ow * 2) as usize);

    let data16: Vec<u16> = (0..(w * h * 2) as usize)
        .map(|i| ((i * 257) & 0xffff) as u16)
        .collect();
    let (rw16, rh16, rfmt16, got16) = run_layout_fmt(
        plan,
        w,
        h,
        graya16.clone(),
        bytemuck::cast_slice(&data16).to_vec(),
    );
    assert_eq!((rw16, rh16), (oh, ow));
    assert_eq!(rfmt16, graya16);
    assert_eq!(got16.len(), (oh * ow * 4) as usize);
}
