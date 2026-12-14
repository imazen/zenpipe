//! Regression tests for zenpipe#104: debug-build stack usage in `PipelineGraph`
//! compilation/estimation and `Session::stream` must stay far below the 1 MiB
//! Windows default main-thread stack without spawning a larger worker thread.

#![cfg(all(feature = "std", feature = "zennode"))]

use std::borrow::Cow;

use enough::Unstoppable;
use zencodec::decode::{DecodeJob, DecoderConfig};
use zenjpeg::JpegDecoderConfig;
use zenjpeg::encoder::{ChromaSubsampling, EncoderConfig, PixelLayout};
use zenlayout::ConstraintMode;
use zenpipe::Source;
use zenpipe::codec::DecoderSource;
use zenpipe::format::RGBA8_SRGB;
use zenpipe::graph::{EdgeKind, NodeOp, PipelineGraph, SourceInfo};
use zenpipe::orchestrate::{ProcessConfig, SourceImageInfo};
use zenpipe::session::Session;
use zenpipe::sources::MaterializedSource;
use zenpixels::PixelFormat;

fn drain(mut source: Box<dyn Source>) -> u32 {
    let mut total = 0u32;
    while let Some(strip) = source.next().expect("strip next") {
        total += strip.height();
    }
    total
}

#[test]
fn deep_pipeline_graph_compiles_and_estimates_on_512k_stack() {
    // Previously `compile_node_inner` allocated 144 KiB per recursive frame in
    // debug builds, overflowing even a 1 MiB stack at depth ~6-7. With
    // iterative compilation/estimation and out-of-line per-op helpers, a
    // 32-node graph fits comfortably inside a 512 KiB stack.
    let handle = std::thread::Builder::new()
        .name("deep-graph-512k".into())
        .stack_size(512 * 1024)
        .spawn(|| {
            let mut g = PipelineGraph::new();
            let src = g.add_node(NodeOp::Source);
            let mut cur = src;

            // Chain 32 varied geometry / pixel / alpha / canvas nodes.
            for i in 0..8u32 {
                let c = g.add_node(NodeOp::Crop {
                    x: 0,
                    y: 0,
                    w: 64,
                    h: 64,
                });
                g.add_edge(cur, c, EdgeKind::Input);

                let r = g.add_node(NodeOp::Constrain {
                    mode: ConstraintMode::Within,
                    w: Some(64),
                    h: Some(64),
                    orientation: None,
                    filter: None,
                    unsharp_percent: None,
                    gravity: None,
                    canvas_color: None,
                    matte_color: None,
                    scaling_linear: None,
                    kernel_width_scale: None,
                    kernel_lobe_ratio: None,
                    post_blur: None,
                    up_filter: None,
                    resample_when: None,
                    sharpen_when: None,
                });
                g.add_edge(c, r, EdgeKind::Input);

                let ra = g.add_node(NodeOp::RemoveAlpha {
                    matte: [(i * 30) as u8, 128, 255],
                });
                g.add_edge(r, ra, EdgeKind::Input);

                let aa = g.add_node(NodeOp::AddAlpha);
                g.add_edge(ra, aa, EdgeKind::Input);
                cur = aa;
            }

            let out = g.add_node(NodeOp::Output);
            g.add_edge(cur, out, EdgeKind::Input);

            let mut info_map = hashbrown::HashMap::new();
            info_map.insert(
                src,
                SourceInfo {
                    width: 64,
                    height: 64,
                    format: RGBA8_SRGB,
                },
            );
            let est = g.estimate(&info_map).expect("estimate 32-node graph");
            assert_eq!((est.output_width, est.output_height), (64, 64));

            let pixels = vec![128u8; 64 * 64 * 4];
            let mat = MaterializedSource::from_data(pixels, 64, 64, RGBA8_SRGB);
            let mut sources: hashbrown::HashMap<usize, Box<dyn Source>> = hashbrown::HashMap::new();
            sources.insert(src, Box::new(mat));

            let compiled = g.compile(sources).expect("compile 32-node graph");
            assert_eq!(drain(compiled), 64);
        })
        .expect("spawn 512 KiB stack worker");

    handle
        .join()
        .expect("32-node graph compilation/estimation must not overflow a 512 KiB stack");
}

#[test]
fn session_cache_pipeline_runs_on_1mib_windows_main_stack() {
    // Mirrors `benches/session_cache.rs` (JPEG decode + Crop + Constrain +
    // RemoveAlpha through both `orchestrate::stream` and `Session::stream`
    // miss + cache hit) inside a 1 MiB stack — the exact Windows default
    // main-thread stack size where #104 previously hit STATUS_STACK_OVERFLOW.
    let (w, h) = (512u32, 384u32);
    let stride = w as usize * 4;
    let pixels = vec![180u8; stride * h as usize];
    let config = EncoderConfig::ycbcr(85.0, ChromaSubsampling::Quarter)
        .progressive(false)
        .optimize_huffman(false);
    let mut enc = config
        .request()
        .encode_from_bytes(w, h, PixelLayout::Rgba8Srgb)
        .expect("jpeg encoder");
    enc.push(&pixels, h as usize, stride, Unstoppable)
        .expect("push jpeg rows");
    let jpeg = enc.finish().expect("finish jpeg");

    let handle = std::thread::Builder::new()
        .name("session-cache-1mib".into())
        .stack_size(1024 * 1024)
        .spawn(move || {
            let decode_jpeg = || -> Box<dyn Source> {
                let decoder = JpegDecoderConfig::default()
                    .job()
                    .dyn_streaming_decoder(Cow::Owned(jpeg.clone()), &[PixelFormat::RGBA8_SRGB])
                    .expect("streaming jpeg decoder");
                Box::new(DecoderSource::new(decoder).expect("DecoderSource"))
            };

            let make_nodes = |r: u32| -> Vec<Box<dyn zennode::NodeInstance>> {
                vec![
                    Box::new(zenpipe::zennode_defs::Crop {
                        x: 64,
                        y: 48,
                        w: 384,
                        h: 288,
                    }),
                    Box::new(zenpipe::zennode_defs::Constrain {
                        w: Some(192),
                        h: Some(144),
                        mode: "fit".into(),
                        ..Default::default()
                    }),
                    Box::new(zenpipe::zennode_defs::RemoveAlpha {
                        matte_r: r,
                        matte_g: 128,
                        matte_b: 255 - r,
                    }),
                ]
            };

            let info = SourceImageInfo {
                width: w,
                height: h,
                format: RGBA8_SRGB,
                has_alpha: true,
                has_animation: false,
                has_gain_map: false,
                is_hdr: false,
                exif_orientation: 1,
                metadata: None,
            };

            // 1. Direct orchestrate::stream (full_pipeline)
            let nodes = make_nodes(255);
            let cfg = ProcessConfig::new(&nodes, &info);
            let out = zenpipe::orchestrate::stream(decode_jpeg(), &cfg, None)
                .expect("orchestrate::stream");
            assert_eq!(drain(out.source), 144);

            // 2. Session::stream miss (prime) + hit (cached suffix)
            let mut session = Session::new(64 * 1024 * 1024);
            let out_prime = session
                .stream(decode_jpeg(), &cfg, None, 0xBE4C)
                .expect("session prime");
            assert_eq!(drain(out_prime.source), 144);
            assert_eq!(session.cache_len(), 1);

            let nodes2 = make_nodes(42);
            let cfg2 = ProcessConfig::new(&nodes2, &info);
            let out_hit = session
                .stream(decode_jpeg(), &cfg2, None, 0xBE4C)
                .expect("session hit");
            assert_eq!(drain(out_hit.source), 144);
        })
        .expect("spawn 1 MiB stack worker");

    handle
        .join()
        .expect("session_cache pipeline must fit inside Windows' 1 MiB main-thread stack");
}
