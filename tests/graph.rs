use hashbrown::HashMap;

use zenpipe::graph::{EdgeKind, NodeOp, PipelineGraph};
use zenpipe::ops::RowConverterOp;
use zenpipe::sources::CallbackSource;
use zenpipe::{PixelFormat, Source, format};

/// Collect all strips from a source into a flat Vec<u8>.
fn drain(source: &mut dyn Source) -> Vec<u8> {
    let mut out = Vec::new();
    while let Ok(Some(strip)) = source.next() {
        out.extend_from_slice(strip.as_strided().unwrap().0);
    }
    out
}

/// Create a solid-color RGBA8 source.
fn solid_source(width: u32, height: u32, pixel: [u8; 4]) -> Box<dyn Source> {
    let row_bytes = width as usize * 4;
    let mut rows_produced = 0u32;
    Box::new(CallbackSource::new(
        width,
        height,
        format::RGBA8_SRGB,
        16,
        move |buf| {
            if rows_produced >= height {
                return Ok(false);
            }
            for px in buf[..row_bytes].as_chunks_mut::<4>().0.iter_mut() {
                px.copy_from_slice(&pixel);
            }
            rows_produced += 1;
            Ok(true)
        },
    ))
}

/// Create a gradient source where pixel[0] = x coord, pixel[1] = y coord.
fn gradient_source(width: u32, height: u32) -> Box<dyn Source> {
    let mut row_idx = 0u32;
    Box::new(CallbackSource::new(
        width,
        height,
        format::RGBA8_SRGB,
        16,
        move |buf| {
            if row_idx >= height {
                return Ok(false);
            }
            for x in 0..width as usize {
                let i = x * 4;
                buf[i] = x as u8;
                buf[i + 1] = row_idx as u8;
                buf[i + 2] = 0;
                buf[i + 3] = 255;
            }
            row_idx += 1;
            Ok(true)
        },
    ))
}

#[test]
fn passthrough_graph() {
    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);
    let out = g.add_node(NodeOp::Output);
    g.add_edge(src, out, EdgeKind::Input);

    let mut sources = HashMap::new();
    sources.insert(src, solid_source(4, 4, [255, 0, 0, 255]));

    let mut pipeline = g.compile(sources).unwrap();
    assert_eq!(pipeline.width(), 4);
    assert_eq!(pipeline.height(), 4);

    let data = drain(pipeline.as_mut());
    assert_eq!(data.len(), 4 * 4 * 4);
    for px in data.as_chunks::<4>().0.iter() {
        assert_eq!(*px, [255, 0, 0, 255]);
    }
}

#[test]
fn crop_graph() {
    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);
    let crop = g.add_node(NodeOp::Crop {
        x: 1,
        y: 1,
        w: 2,
        h: 2,
    });
    let out = g.add_node(NodeOp::Output);
    g.add_edge(src, crop, EdgeKind::Input);
    g.add_edge(crop, out, EdgeKind::Input);

    let mut sources = HashMap::new();
    sources.insert(src, gradient_source(4, 4));

    let mut pipeline = g.compile(sources).unwrap();
    assert_eq!(pipeline.width(), 2);
    assert_eq!(pipeline.height(), 2);

    let data = drain(pipeline.as_mut());
    assert_eq!(data.len(), 2 * 2 * 4);
    assert_eq!(data[0], 1); // x=1
    assert_eq!(data[1], 1); // y=1
    assert_eq!(data[4], 2); // x=2
    assert_eq!(data[5], 1); // y=1
}

#[test]
fn pixel_op_fusion() {
    // sRGB → linear premul → unpremul → sRGB roundtrip via graph
    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);
    let to_linear = g.add_node(NodeOp::PixelTransform(Box::new(RowConverterOp::must(
        format::RGBA8_SRGB,
        format::RGBAF32_LINEAR_PREMUL,
    ))));
    let to_srgb = g.add_node(NodeOp::PixelTransform(Box::new(RowConverterOp::must(
        format::RGBAF32_LINEAR_PREMUL,
        format::RGBA8_SRGB,
    ))));
    let out = g.add_node(NodeOp::Output);
    g.add_edge(src, to_linear, EdgeKind::Input);
    g.add_edge(to_linear, to_srgb, EdgeKind::Input);
    g.add_edge(to_srgb, out, EdgeKind::Input);

    let mut sources = HashMap::new();
    sources.insert(src, solid_source(4, 2, [200, 100, 50, 255]));

    let mut pipeline = g.compile(sources).unwrap();
    assert_eq!(pipeline.format(), format::RGBA8_SRGB);

    let data = drain(pipeline.as_mut());
    for px in data.as_chunks::<4>().0.iter() {
        assert!((px[0] as i16 - 200).unsigned_abs() <= 1);
        assert!((px[1] as i16 - 100).unsigned_abs() <= 1);
        assert!((px[2] as i16 - 50).unsigned_abs() <= 1);
        assert_eq!(px[3], 255);
    }
}

#[test]
fn orient_flip_h() {
    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);
    let orient = g.add_node(NodeOp::Orient(zenlayout::Orientation::FlipH));
    let out = g.add_node(NodeOp::Output);
    g.add_edge(src, orient, EdgeKind::Input);
    g.add_edge(orient, out, EdgeKind::Input);

    let mut sources = HashMap::new();
    sources.insert(src, gradient_source(4, 2));

    let mut pipeline = g.compile(sources).unwrap();
    let data = drain(pipeline.as_mut());

    // Row 0: x should be reversed [3,2,1,0]
    assert_eq!(data[0], 3);
    assert_eq!(data[4], 2);
    assert_eq!(data[8], 1);
    assert_eq!(data[12], 0);
    // y should still be 0
    assert_eq!(data[1], 0);
}

#[test]
fn orient_flip_v() {
    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);
    let orient = g.add_node(NodeOp::Orient(zenlayout::Orientation::FlipV));
    let out = g.add_node(NodeOp::Output);
    g.add_edge(src, orient, EdgeKind::Input);
    g.add_edge(orient, out, EdgeKind::Input);

    let mut sources = HashMap::new();
    sources.insert(src, gradient_source(4, 4));

    let mut pipeline = g.compile(sources).unwrap();
    let data = drain(pipeline.as_mut());

    // First row should now be the last row (y=3)
    assert_eq!(data[1], 3);
    let last_row = 4 * 4 * 3;
    assert_eq!(data[last_row + 1], 0);
}

#[test]
fn orient_rotate_90() {
    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);
    let orient = g.add_node(NodeOp::Orient(zenlayout::Orientation::Rotate90));
    let out = g.add_node(NodeOp::Output);
    g.add_edge(src, orient, EdgeKind::Input);
    g.add_edge(orient, out, EdgeKind::Input);

    let mut sources = HashMap::new();
    sources.insert(src, gradient_source(4, 2));

    let pipeline = g.compile(sources).unwrap();
    // 4×2 rotated 90° CW → 2×4
    assert_eq!(pipeline.width(), 2);
    assert_eq!(pipeline.height(), 4);
}

#[test]
fn orient_rotate_180() {
    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);
    let orient = g.add_node(NodeOp::Orient(zenlayout::Orientation::Rotate180));
    let out = g.add_node(NodeOp::Output);
    g.add_edge(src, orient, EdgeKind::Input);
    g.add_edge(orient, out, EdgeKind::Input);

    let mut sources = HashMap::new();
    sources.insert(src, gradient_source(4, 4));

    let mut pipeline = g.compile(sources).unwrap();
    let data = drain(pipeline.as_mut());

    // (0,0) should now be (3,3)
    assert_eq!(data[0], 3);
    assert_eq!(data[1], 3);
    let last = (4 * 4 - 1) * 4;
    assert_eq!(data[last], 0);
    assert_eq!(data[last + 1], 0);
}

#[test]
fn orient_transpose() {
    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);
    let orient = g.add_node(NodeOp::Orient(zenlayout::Orientation::Transpose));
    let out = g.add_node(NodeOp::Output);
    g.add_edge(src, orient, EdgeKind::Input);
    g.add_edge(orient, out, EdgeKind::Input);

    let mut sources = HashMap::new();
    sources.insert(src, gradient_source(8, 2));

    let mut pipeline = g.compile(sources).unwrap();
    // 8×2 transposed → 2×8
    assert_eq!(pipeline.width(), 2);
    assert_eq!(pipeline.height(), 8);

    let data = drain(pipeline.as_mut());
    // Original (0,0) → transposed (0,0): x=0, y=0
    assert_eq!(data[0], 0);
    assert_eq!(data[1], 0);
    // Original (1,0) → transposed (0,1): x=1, y=0
    let stride = 2 * 4;
    assert_eq!(data[stride], 1);
    assert_eq!(data[stride + 1], 0);
}

#[test]
fn orient_identity_passthrough() {
    // Identity orientation should be a no-op (no materialization)
    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);
    let orient = g.add_node(NodeOp::Orient(zenlayout::Orientation::Identity));
    let out = g.add_node(NodeOp::Output);
    g.add_edge(src, orient, EdgeKind::Input);
    g.add_edge(orient, out, EdgeKind::Input);

    let mut sources = HashMap::new();
    sources.insert(src, solid_source(4, 4, [42, 42, 42, 255]));

    let mut pipeline = g.compile(sources).unwrap();
    let data = drain(pipeline.as_mut());
    for px in data.as_chunks::<4>().0.iter() {
        assert_eq!(*px, [42, 42, 42, 255]);
    }
}

#[test]
fn layout_resize_via_zenresize() {
    // Use Layout node to resize via zenresize's full pipeline
    use zenlayout::{DecoderOffer, DecoderRequest, Orientation, Size};

    let in_w = 8u32;
    let in_h = 8u32;
    let out_w = 4u32;
    let out_h = 4u32;

    // Build a LayoutPlan for simple resize (no crop, no orient, no canvas padding)
    let request = DecoderRequest::new(Size::new(out_w, out_h), Orientation::Identity);
    let offer = DecoderOffer::full_decode(in_w, in_h);
    let ideal = zenlayout::Pipeline::new(in_w, in_h)
        .constrain(zenlayout::Constraint::new(
            zenlayout::ConstraintMode::Distort,
            out_w,
            out_h,
        ))
        .plan()
        .unwrap();
    let (ideal, _req) = ideal;
    let plan = ideal.finalize(&request, &offer);

    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);
    let layout = g.add_node(NodeOp::Layout {
        plan,
        filter: zenresize::Filter::Robidoux,
    });
    let out = g.add_node(NodeOp::Output);
    g.add_edge(src, layout, EdgeKind::Input);
    g.add_edge(layout, out, EdgeKind::Input);

    let mut sources = HashMap::new();
    sources.insert(src, solid_source(in_w, in_h, [128, 64, 32, 255]));

    let mut pipeline = g.compile(sources).unwrap();
    assert_eq!(pipeline.width(), out_w);
    assert_eq!(pipeline.height(), out_h);

    let data = drain(pipeline.as_mut());
    assert_eq!(data.len(), out_w as usize * out_h as usize * 4);
    for px in data.as_chunks::<4>().0.iter() {
        assert!((px[0] as i16 - 128).unsigned_abs() <= 2, "R: {}", px[0]);
        assert!((px[1] as i16 - 64).unsigned_abs() <= 2, "G: {}", px[1]);
        assert!((px[2] as i16 - 32).unsigned_abs() <= 2, "B: {}", px[2]);
    }
}

#[test]
fn streaming_resize_graph() {
    // Direct streaming resize via ResizeSource (no layout plan)
    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);
    let resize = g.add_node(NodeOp::Resize {
        w: 2,
        h: 2,
        filter: None,
        sharpen_percent: None,
    });
    let out = g.add_node(NodeOp::Output);
    g.add_edge(src, resize, EdgeKind::Input);
    g.add_edge(resize, out, EdgeKind::Input);

    let mut sources = HashMap::new();
    sources.insert(src, solid_source(8, 8, [128, 64, 32, 255]));

    let mut pipeline = g.compile(sources).unwrap();
    assert_eq!(pipeline.width(), 2);
    assert_eq!(pipeline.height(), 2);
    assert_eq!(pipeline.format(), format::RGBA8_SRGB);

    let data = drain(pipeline.as_mut());
    assert_eq!(data.len(), 2 * 2 * 4);
    for px in data.as_chunks::<4>().0.iter() {
        assert!((px[0] as i16 - 128).unsigned_abs() <= 2, "R: {}", px[0]);
        assert!((px[1] as i16 - 64).unsigned_abs() <= 2, "G: {}", px[1]);
        assert!((px[2] as i16 - 32).unsigned_abs() <= 2, "B: {}", px[2]);
    }
}

#[test]
fn streaming_composite_graph() {
    let mut g = PipelineGraph::new();
    let bg_src = g.add_node(NodeOp::Source);
    let fg_src = g.add_node(NodeOp::Source);
    let comp = g.add_node(NodeOp::Composite {
        fg_x: 0,
        fg_y: 0,
        blend_mode: None,
    });
    let out = g.add_node(NodeOp::Output);

    g.add_edge(bg_src, comp, EdgeKind::Canvas);
    g.add_edge(fg_src, comp, EdgeKind::Input);
    g.add_edge(comp, out, EdgeKind::Input);

    let mut sources = HashMap::new();
    sources.insert(bg_src, solid_source(4, 4, [0, 0, 0, 255]));
    sources.insert(fg_src, solid_source(4, 4, [255, 0, 0, 255]));

    let mut pipeline = g.compile(sources).unwrap();
    // CompositeSource outputs Rgbaf32LinearPremul
    assert_eq!(pipeline.format(), format::RGBAF32_LINEAR_PREMUL);
    assert_eq!(pipeline.width(), 4);
    assert_eq!(pipeline.height(), 4);

    let data = drain(pipeline.as_mut());
    let f32_data: &[f32] = bytemuck::cast_slice(&data);
    // Opaque red over opaque black = red
    assert!(f32_data[0] > 0.9, "R should be ~1.0, got {}", f32_data[0]);
    assert!(f32_data[1] < 0.01);
    assert!(f32_data[2] < 0.01);
    assert!(f32_data[3] > 0.99);
}

#[test]
fn crop_then_orient_chain() {
    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);
    let crop = g.add_node(NodeOp::Crop {
        x: 0,
        y: 0,
        w: 4,
        h: 2,
    });
    let flip = g.add_node(NodeOp::Orient(zenlayout::Orientation::FlipH));
    let out = g.add_node(NodeOp::Output);
    g.add_edge(src, crop, EdgeKind::Input);
    g.add_edge(crop, flip, EdgeKind::Input);
    g.add_edge(flip, out, EdgeKind::Input);

    let mut sources = HashMap::new();
    sources.insert(src, gradient_source(8, 4));

    let mut pipeline = g.compile(sources).unwrap();
    assert_eq!(pipeline.width(), 4);
    assert_eq!(pipeline.height(), 2);

    let data = drain(pipeline.as_mut());
    // Cropped to [0..4, 0..2], then flipped H: [3,2,1,0]
    assert_eq!(data[0], 3);
    assert_eq!(data[4], 2);
    assert_eq!(data[8], 1);
    assert_eq!(data[12], 0);
}

#[test]
fn materialize_custom_graph() {
    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);
    let mat = g.add_node(NodeOp::Materialize {
        label: "test_invert",
        transform: Box::new(
            |data: &mut Vec<u8>, _w: &mut u32, _h: &mut u32, _fmt: &mut PixelFormat| {
                for byte in data.iter_mut() {
                    *byte = 255 - *byte;
                }
            },
        ),
    });
    let out = g.add_node(NodeOp::Output);
    g.add_edge(src, mat, EdgeKind::Input);
    g.add_edge(mat, out, EdgeKind::Input);

    let mut sources = HashMap::new();
    sources.insert(src, solid_source(2, 2, [100, 150, 200, 255]));

    let mut pipeline = g.compile(sources).unwrap();
    let data = drain(pipeline.as_mut());
    for px in data.as_chunks::<4>().0.iter() {
        assert_eq!(*px, [155, 105, 55, 0]);
    }
}

#[test]
fn no_output_node_error() {
    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);

    let mut sources = HashMap::new();
    sources.insert(src, solid_source(4, 4, [0, 0, 0, 255]));

    let result = g.compile(sources);
    assert!(result.is_err());
}

#[test]
fn missing_source_error() {
    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);
    let out = g.add_node(NodeOp::Output);
    g.add_edge(src, out, EdgeKind::Input);

    let sources = HashMap::new();
    let result = g.compile(sources);
    assert!(result.is_err());
}

#[test]
fn auto_format_conversion_for_composite() {
    let mut g = PipelineGraph::new();
    let bg = g.add_node(NodeOp::Source);
    let fg = g.add_node(NodeOp::Source);
    let comp = g.add_node(NodeOp::Composite {
        fg_x: 0,
        fg_y: 0,
        blend_mode: None,
    });
    let out = g.add_node(NodeOp::Output);

    g.add_edge(bg, comp, EdgeKind::Canvas);
    g.add_edge(fg, comp, EdgeKind::Input);
    g.add_edge(comp, out, EdgeKind::Input);

    let mut sources = HashMap::new();
    sources.insert(bg, solid_source(2, 2, [0, 0, 0, 255]));
    sources.insert(fg, solid_source(2, 2, [0, 0, 0, 0])); // fully transparent

    let mut pipeline = g.compile(sources).unwrap();
    assert_eq!(pipeline.format(), format::RGBAF32_LINEAR_PREMUL);

    let data = drain(pipeline.as_mut());
    let f32_data: &[f32] = bytemuck::cast_slice(&data);
    // Transparent fg over black bg = black bg (0, 0, 0, 1) in premul linear
    for px in f32_data.as_chunks::<4>().0.iter() {
        assert!(px[0].abs() < 0.01);
        assert!(px[1].abs() < 0.01);
        assert!(px[2].abs() < 0.01);
        assert!((px[3] - 1.0).abs() < 0.01);
    }
}

// ==========================================================================
// ensure_format direct path tests
// ==========================================================================

#[test]
fn layout_composite_streaming() {
    // LayoutComposite should stream (not materialize) — composite fg over bg
    use zenlayout::{Constraint, ConstraintMode, DecoderOffer, DecoderRequest, Orientation, Size};

    let request = DecoderRequest::new(Size::new(4, 4), Orientation::Identity);
    let offer = DecoderOffer::full_decode(8, 8);
    let (ideal, _req) = zenlayout::Pipeline::new(8, 8)
        .constrain(Constraint::new(ConstraintMode::Distort, 4, 4))
        .plan()
        .unwrap();
    let plan = ideal.finalize(&request, &offer);

    let mut g = PipelineGraph::new();
    let fg_src = g.add_node(NodeOp::Source);
    let bg_src = g.add_node(NodeOp::Source);
    let layout_comp = g.add_node(NodeOp::LayoutComposite {
        plan,
        filter: zenresize::Filter::Robidoux,
    });
    let out = g.add_node(NodeOp::Output);
    g.add_edge(fg_src, layout_comp, EdgeKind::Input);
    g.add_edge(bg_src, layout_comp, EdgeKind::Canvas);
    g.add_edge(layout_comp, out, EdgeKind::Input);

    let mut sources = HashMap::new();
    // Opaque red foreground (8×8, will be resized to 4×4)
    sources.insert(fg_src, solid_source(8, 8, [255, 0, 0, 255]));
    // Opaque blue background (4×4, canvas size)
    sources.insert(bg_src, solid_source(4, 4, [0, 0, 255, 255]));

    let mut pipeline = g.compile(sources).unwrap();
    // CompositeSource outputs Rgbaf32LinearPremul
    assert_eq!(pipeline.format(), format::RGBAF32_LINEAR_PREMUL);
    assert_eq!(pipeline.width(), 4);
    assert_eq!(pipeline.height(), 4);

    let data = drain(pipeline.as_mut());
    let f32_data: &[f32] = bytemuck::cast_slice(&data);
    // Opaque red fg over opaque blue bg = red (fg is opaque, fully covers bg)
    for px in f32_data.as_chunks::<4>().0.iter() {
        assert!(px[0] > 0.9, "R should be ~1.0 (red fg), got {}", px[0]);
        assert!(px[1] < 0.01, "G should be ~0, got {}", px[1]);
        assert!(px[2] < 0.01, "B should be ~0 (fg covers bg), got {}", px[2]);
        assert!(px[3] > 0.99, "A should be ~1.0, got {}", px[3]);
    }
}

#[test]
fn auto_format_rgba8_to_linear_direct() {
    // Verify Rgba8 → Rgbaf32Linear uses the direct path (not multi-hop via premul)
    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);
    // Composite requires Rgbaf32LinearPremul, but we test direct linear via
    // a PixelTransform that expects Rgbaf32Linear input
    let to_linear = g.add_node(NodeOp::PixelTransform(Box::new(RowConverterOp::must(
        format::RGBA8_SRGB,
        format::RGBAF32_LINEAR,
    ))));
    let back = g.add_node(NodeOp::PixelTransform(Box::new(RowConverterOp::must(
        format::RGBAF32_LINEAR,
        format::RGBA8_SRGB,
    ))));
    let out = g.add_node(NodeOp::Output);
    g.add_edge(src, to_linear, EdgeKind::Input);
    g.add_edge(to_linear, back, EdgeKind::Input);
    g.add_edge(back, out, EdgeKind::Input);

    let mut sources = HashMap::new();
    sources.insert(src, solid_source(4, 2, [200, 100, 50, 180]));

    let mut pipeline = g.compile(sources).unwrap();
    assert_eq!(pipeline.format(), format::RGBA8_SRGB);

    let data = drain(pipeline.as_mut());
    for px in data.as_chunks::<4>().0.iter() {
        assert!((px[0] as i16 - 200).unsigned_abs() <= 1, "R: {}", px[0]);
        assert!((px[1] as i16 - 100).unsigned_abs() <= 1, "G: {}", px[1]);
        assert!((px[2] as i16 - 50).unsigned_abs() <= 1, "B: {}", px[2]);
        assert_eq!(px[3], 180); // alpha preserved exactly
    }
}

#[test]
fn layout_composite_preserves_hdr_above_one() {
    use zenlayout::{Constraint, ConstraintMode, DecoderOffer, DecoderRequest, Orientation, Size};

    let request = DecoderRequest::new(Size::new(4, 4), Orientation::Identity);
    let offer = DecoderOffer::full_decode(8, 8);
    let (ideal, _req) = zenlayout::Pipeline::new(8, 8)
        .constrain(Constraint::new(ConstraintMode::Distort, 4, 4))
        .plan()
        .unwrap();
    let plan = ideal.finalize(&request, &offer);

    let mut g = PipelineGraph::new();
    let fg_src = g.add_node(NodeOp::Source);
    let bg_src = g.add_node(NodeOp::Source);
    let layout_comp = g.add_node(NodeOp::LayoutComposite {
        plan,
        filter: zenresize::Filter::Robidoux,
    });
    let out = g.add_node(NodeOp::Output);
    g.add_edge(fg_src, layout_comp, EdgeKind::Input);
    g.add_edge(bg_src, layout_comp, EdgeKind::Canvas);
    g.add_edge(layout_comp, out, EdgeKind::Input);

    // Opaque HDR foreground (r = 4.0 linear > 1.0 SDR white).
    let fg_pixels: Vec<f32> = [4.0f32, 0.25, 0.0, 1.0].repeat(8 * 8);
    let fg: Box<dyn Source> = Box::new(zenpipe::sources::MaterializedSource::from_data(
        bytemuck::cast_slice(&fg_pixels).to_vec(),
        8,
        8,
        format::RGBAF32_LINEAR_PREMUL,
    ));
    let bg = solid_source(4, 4, [0, 0, 255, 255]);

    let mut sources = HashMap::new();
    sources.insert(fg_src, fg);
    sources.insert(bg_src, bg);

    let mut pipeline = g.compile(sources).unwrap();
    assert_eq!(pipeline.format(), format::RGBAF32_LINEAR_PREMUL);
    let data = drain(pipeline.as_mut());
    let f32_data: &[f32] = bytemuck::cast_slice(&data);
    for px in f32_data.as_chunks::<4>().0.iter() {
        assert!(
            px[0] > 3.5,
            "HDR R channel (4.0) must not be clamped to 1.0 through LayoutComposite, got {}",
            px[0]
        );
    }
}

#[test]
fn add_alpha_preserves_hdr_f32_and_u16_wide_gamut() {
    // 1. HDR linear f32 RGB -> must stay f32 linear RGBA, preserving r = 4.0.
    let mut g = PipelineGraph::new();
    let src = g.add_node(NodeOp::Source);
    let add = g.add_node(NodeOp::AddAlpha);
    let out = g.add_node(NodeOp::Output);
    g.add_edge(src, add, EdgeKind::Input);
    g.add_edge(add, out, EdgeKind::Input);

    let hdr_fmt = PixelFormat::RGBF32_LINEAR
        .with_primaries(zenpixels::Primaries::DisplayP3)
        .unwrap();
    let rgb_f32: Vec<f32> = [4.0f32, 0.5, 0.25].repeat(4 * 2);
    let mut sources = HashMap::new();
    sources.insert(
        src,
        Box::new(zenpipe::sources::MaterializedSource::from_data(
            bytemuck::cast_slice(&rgb_f32).to_vec(),
            4,
            2,
            hdr_fmt,
        )) as Box<dyn Source>,
    );
    let mut pipeline = g.compile(sources).unwrap();
    assert_eq!(
        pipeline.format().layout().sample(),
        zenpixels::SampleType::F32
    );
    assert_eq!(
        pipeline.format().primaries(),
        Some(zenpixels::Primaries::DisplayP3)
    );
    let data = drain(pipeline.as_mut());
    let f32_data: &[f32] = bytemuck::cast_slice(&data);
    for px in f32_data.as_chunks::<4>().0.iter() {
        assert!((px[0] - 4.0).abs() < 1e-4, "HDR R={}", px[0]);
        assert!((px[3] - 1.0).abs() < 1e-4, "opaque A={}", px[3]);
    }

    // 2. U16 BT.2020 PQ RGB -> must stay U16 BT.2020 PQ RGBA.
    let mut g2 = PipelineGraph::new();
    let src2 = g2.add_node(NodeOp::Source);
    let add2 = g2.add_node(NodeOp::AddAlpha);
    let out2 = g2.add_node(NodeOp::Output);
    g2.add_edge(src2, add2, EdgeKind::Input);
    g2.add_edge(add2, out2, EdgeKind::Input);

    let pq_fmt = PixelFormat::RGB16_BT2100_PQ;
    let rgb_u16: Vec<u16> = [40000u16, 20000, 10000].repeat(4 * 2);
    let mut sources2 = HashMap::new();
    sources2.insert(
        src2,
        Box::new(zenpipe::sources::MaterializedSource::from_data(
            bytemuck::cast_slice(&rgb_u16).to_vec(),
            4,
            2,
            pq_fmt,
        )) as Box<dyn Source>,
    );
    let pipeline2 = g2.compile(sources2).unwrap();
    assert_eq!(
        pipeline2.format().layout().sample(),
        zenpixels::SampleType::U16
    );
    assert_eq!(
        pipeline2.format().primaries(),
        Some(zenpixels::Primaries::Bt2020)
    );
    assert_eq!(pipeline2.format().transfer(), Some(zenpixels::Transfer::Pq));
}
