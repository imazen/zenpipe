# <img src="https://raw.githubusercontent.com/imazen/zenpipe/main/assets/icon.svg" width="32" height="32" align="absmiddle" alt=""> zenpipe

<!-- crates.io:skip-start -->
[![MSRV](https://img.shields.io/badge/MSRV-1.93-52525b?style=flat-square)](https://github.com/imazen/zenpipe/blob/main/Cargo.toml)
<!-- crates.io:skip-end -->

<a href="#license--support">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="https://www.imazen.io/badges/zenpipe-dark.svg">
    <source media="(prefers-color-scheme: light)" srcset="https://www.imazen.io/badges/zenpipe-light.svg">
    <img alt="Imazen-Supported zenpipe spec plate" src="https://www.imazen.io/badges/zenpipe.svg">
  </picture>
</a>

Streaming pixel pipeline with zero-materialization execution. A pull-based DAG of
image operations — decode, resize, filter, composite, encode — that keeps only the
rows the current kernel needs in memory at any moment. Pure Rust,
`#![forbid(unsafe_code)]`, `no_std + alloc` for the core pipeline.

This is the canonical monorepo for the zenpipe pipeline plus the
[`zencodecs`](https://github.com/imazen/zenpipe/tree/main/zencodecs),
[`zenfilters`](https://github.com/imazen/zenpipe/tree/main/zenfilters), and
[`zenlayout`](https://github.com/imazen/zenpipe/tree/main/zenlayout)
member crates (whose standalone repositories now redirect here).

## Browser editor

[JPEG XL Photo Studio](tools/jxl-editor/) opens, edits, and saves layered
JPEG XL projects in the browser using a Rust WebAssembly codec worker.

## Quick start

```toml
[dependencies]
# High-level bytes-in -> bytes-out job API + JPEG decode / WebP encode:
zenpipe = { version = "0.1.0", features = ["job", "nodes-jpeg", "nodes-webp"] }
```

[`ImageJob`](https://docs.rs/zenpipe/latest/zenpipe/job/struct.ImageJob.html) is the
high-level path: hand it input bytes, optional processing nodes, and an encode
intent, and it runs the whole **probe → decode → CMS → pipeline → encode** chain.

```rust,ignore
use zenpipe::job::ImageJob;
use zencodecs::CodecIntent;

let jpeg_bytes: Vec<u8> = std::fs::read("photo.jpg")?;

let result = ImageJob::new()
    .add_input(0, jpeg_bytes)             // input slot 0
    .add_output(1)                         // output slot 1 receives encoded bytes
    // .with_nodes(&nodes)                 // optional: resize / filter / composite nodes
    .with_intent(CodecIntent::default())   // target format + quality intent
    .run()?;

let encoded = &result.encode_results[0];
println!("encoded {} bytes ({})", encoded.bytes.len(), encoded.mime_type);
# Ok::<(), whereat::At<zenpipe::PipeError>>(())
```

For fine-grained control, build a [`PipelineGraph`](#pipeline-graph) and drive it
with [`zenpipe::execute`](https://docs.rs/zenpipe/latest/zenpipe/fn.execute.html)
(or `execute_with_pulse(..., Some(pulse))` for cooperative control) over the `Source`/`Sink`
traits — see below.

<!-- crates.io:skip-start -->
## Architecture

```mermaid
graph LR
    subgraph Input
        A[Compressed bytes] --> B[zencodec decoder]
    end
    subgraph Pipeline
        B --> C[DecoderSource]
        C --> D[Layout / Resize]
        D --> E[Format convert]
        E --> F[Filters]
        F --> G[Composite]
        G --> H[Output]
    end
    subgraph Output
        H --> I[EncoderSink]
        I --> J[zencodec encoder]
        J --> K[Encoded bytes]
    end
```

### Pull model

The sink pulls strips from the output source. Each source pulls from its
upstream source on demand. Only the rows currently needed exist in memory.

```mermaid
sequenceDiagram
    participant Sink as EncoderSink
    participant Resize as ResizeSource
    participant Decode as DecoderSource
    participant Codec as zencodec

    loop for each output strip
        Sink->>Resize: next()?
        loop fill ring buffer
            Resize->>Decode: next()?
            Decode->>Codec: next_batch()
            Codec-->>Decode: decoded rows
            Decode-->>Resize: Strip (16 rows)
        end
        Resize-->>Sink: Strip (output rows)
        Sink->>Sink: push rows to encoder
    end
    Sink->>Sink: finish()
```

### Memory model

Most operations stream — only resize ring buffers and neighborhood
filter windows allocate beyond the current strip.

```mermaid
graph TD
    subgraph "Zero materialization (streaming)"
        Crop[Crop]
        Resize[Resize — ring buffer ≈21 rows]
        Composite[Composite — synced strip pull]
        PixelOps[Per-pixel transforms]
        Filters[Per-pixel filters]
        ICC[ICC transform]
        Flip[Horizontal flip]
    end
    subgraph "Windowed materialization"
        Blur[Neighborhood filters — strip + 2×overlap rows]
    end
    subgraph "Full materialization"
        Orient[Axis-swap orientation]
        Analyze[Content analysis]
        CropWS[Whitespace crop]
        Custom[Materialize barrier]
    end
```
<!-- crates.io:skip-end -->

## Pipeline graph

Build a DAG of operations, validate, estimate memory, compile to a
pull chain, execute.

```rust,ignore
use zenpipe::graph::{PipelineGraph, NodeOp, EdgeKind};
use zenpipe::codec::EncoderSink;

let mut graph = PipelineGraph::new();
let src = graph.add_node(NodeOp::Source);
let resize = graph.add_node(NodeOp::Resize {
    w: 800,
    h: 600,
    filter: Some(zenresize::Filter::Robidoux),
    sharpen_percent: None,
});
let out = graph.add_node(NodeOp::Output);

graph.add_edge(src, resize, EdgeKind::Input);
graph.add_edge(resize, out, EdgeKind::Input);

// Check the resource budget before executing
let estimate = graph.estimate(&source_info)?;
estimate.check(&limits)?;

// Compile (NodeId -> decoded Source) and execute into an encoder sink
let mut sources = hashbrown::HashMap::new();
sources.insert(src, decoded_source);
let mut pipeline = graph.compile(sources)?;

let mut sink = EncoderSink::new(encoder, output_format);
zenpipe::execute(pipeline.as_mut(), &mut sink)?;
```

## Node types

Node definitions are distributed across crates. Each crate owns the nodes
for its domain; `full_registry()` aggregates them all.

| Owner | Nodes | Count |
|-------|-------|------:|
| **zenpipe** | Geometry + layout (crop/orient/flip/rotate/region/expand-canvas), Constrain, Resize, CropWhitespace, SmartCrop, FillRect, RemoveAlpha, RoundCorners, Composite, Overlay + RIAPI adapters | 26 |
| **zencodecs** | JPEG/PNG/WebP/GIF/AVIF/JXL/TIFF/BMP encode+decode, Quantize, QualityIntentNode | 16 |
| **zenfilters** | Photo adjustment filter nodes | 61 |

<!-- crates.io:skip-start -->
### zenpipe-owned nodes

```mermaid
graph TD
    zenpipe[zenpipe nodes]

    zenpipe --> Constrain["Constrain — 17-param fit/resize/sharpen"]
    zenpipe --> ResizeN["Resize"]
    zenpipe --> CropWS["CropWhitespace"]
    zenpipe --> FillRect["FillRect"]
    zenpipe --> RemoveAlpha["RemoveAlpha — composite on matte"]
    zenpipe --> RoundCorners["RoundCorners"]
```
<!-- crates.io:skip-end -->

### Constrain node

The Constrain node is the primary geometry entry point with 17 parameters:

- **Dimensions** — `w`, `h`
- **Layout** — `mode` (10 modes including `LargerThan`), `gravity`, `canvas_color`, `matte_color`
- **Resampling** — separate `down_filter` and `up_filter` (31 filter variants, selected by net area change)
- **Post-processing** — `unsharp_percent`, `post_blur` (real cost)
- **Kernel shape** — `kernel_lobe_ratio`, `kernel_width_scale` (zero cost)
- **Scaling colorspace** — linear or sRGB
- **Conditional execution** — `resample_when`, `sharpen_when`

## Zen crate integration

<!-- crates.io:skip-start -->
```mermaid
graph TB
    zenpipe((zenpipe))

    zencodec[zencodec — decode/encode]
    zenresize[zenresize — streaming resize + layout]
    zenblend[zenblend — Porter-Duff + artistic blend modes]
    zenfilters[zenfilters — photo filters on Oklab f32]
    zenpixels[zenpixels — pixel buffers + color context]
    zenpixels_convert[zenpixels-convert — row format conversion]
    zennode[zennode — declarative node definitions]
    lcms[lcms — ICC color management]

    zenpipe --> zencodec
    zenpipe --> zenresize
    zenpipe --> zenblend
    zenpipe --> zenfilters
    zenpipe --> zenpixels
    zenpipe --> zenpixels_convert
    zenpipe --> zennode
    zenpipe --> lcms
```
<!-- crates.io:skip-end -->

| Crate | Role in pipeline |
|-------|-----------------|
| zencodec | DecoderSource wraps streaming decoder; EncoderSink wraps encoder |
| zenresize | Layout, Resize, Constrain nodes — streaming ring-buffer resize |
| zenblend | Composite node — blend modes on premultiplied linear f32 RGBA |
| zenfilters | Filter node — photo adjustments on Oklab f32 (per-pixel streams, neighborhood windows) |
| zenpixels | Strip type, ColorContext (ICC/CICP), metadata propagation |
| zenpixels-convert | Automatic row-level format conversion between nodes |
| zennode | Bridge: declarative node instances → PipelineGraph; node definitions owned by zencodecs (16), zenfilters (61), and zenpipe (26); `full_registry()` aggregates all three |
| lcms | IccTransform node — row-by-row ICC profile conversion (optional, via `zenpixels-convert/cms-lcms`) |

## Bridge layer (zennode → PipelineGraph)

When the `zennode` feature is enabled, declarative node definitions compile
into an executable pipeline graph with automatic fusion. Node definitions
are distributed: zencodecs owns 16 codec/quantize/quality-intent nodes,
zenfilters owns 61 filter nodes, and zenpipe owns 26 geometry/resize/pipeline/RIAPI-adapter
nodes (Constrain, Resize, CropWhitespace, FillRect, RemoveAlpha,
RoundCorners). Call `full_registry()` to aggregate all three.

<!-- crates.io:skip-start -->
```mermaid
flowchart LR
    A["zennode instances
    (zencodecs: 16, zenfilters: 61, zenpipe: 26)"] --> B["separate by role
    (decode / process / encode)"]
    B --> C["coalesce adjacent
    same-group nodes"]
    C --> D["geometry fusion
    (crop+orient+flip → LayoutPlan)"]
    D --> E["filter fusion
    (exposure+contrast+... → FusedAdjust)"]
    E --> F["PipelineGraph"]
    F --> G["compile()"]
    G --> H["Box&lt;dyn Source&gt;"]
```
<!-- crates.io:skip-end -->

## Format conversion

Pixel format conversions happen automatically between nodes. Adjacent
PixelTransform nodes fuse into a single pass with ping-pong buffers.

Formats flow through the pipeline as `PixelDescriptor` values carrying
channel type (U8/U16/F32), layout (RGB/RGBA), alpha mode
(straight/premultiplied), transfer function (sRGB/linear/PQ/HLG),
and color primaries (BT.709/P3/BT.2020).

What third-party decoders, browsers and OS image stacks do with the
orientation, colour and gain-map signals we write is measured in
[docs/reader-compat.md](docs/reader-compat.md).

## Animation

For direct file-to-file conversion, `zencodecs::transcode()` preserves
displayed frames, exact frame durations, play count, canvas, alpha, and color
signaling by default. GIF, WebP, APNG, AVIF sequences, and JPEG XL animations
are supported with the corresponding decode and encode features. The call returns a typed refusal when the target cannot carry
the animation, such as a 15 ms frame in GIF or an APNG frame with more colors
than a GIF palette can hold. Animations use lossless WebP by default. To request
lossy WebP, set the decision's `lossless` hint to `"false"` and supply a quality.
Use `AnimationPolicy::FirstFrame` to request a still. Default transcode refuses
multi-page inputs. The transcode reads one displayed frame at a time. The AVIF
and JPEG XL encoders retain decoded frames within their memory limits until
finalization. Use `estimate_animation_transcode` to estimate memory and codec time.

`ImageJob` and its Imageflow compatibility route continue to process each
frame for an animated target. Their static fallback emits the first displayed
frame. Those routes use the target encoder's timing conversion and
`ImageJob` supports explicit RIAPI frame selection. `transcode_to_quality()`
handles still images and refuses animations before quality selection.

Frame-by-frame processing for animated GIF/WebP/PNG, via
[`zenpipe::animation::transcode`](https://docs.rs/zenpipe/latest/zenpipe/animation/fn.transcode.html):

1. Decode one composited frame
2. Process through a per-frame pipeline (resize, filter, etc.)
3. Encode the processed frame
4. Repeat

```rust,ignore
use zenpipe::animation::transcode;

let output = transcode(
    gif_decoder,          // Box<dyn DynAnimationFrameDecoder>
    webp_encoder,         // Box<dyn DynAnimationFrameEncoder>
    out_width,
    out_height,
    out_format,           // PixelFormat
    |frame_source, _idx| {
        // Build a per-frame pipeline, return the compiled Source
        Ok(frame_source)
    },
)?;
```

`transcode_with_stop` and `transcode_with_stop_and_limits` add cooperative
cancellation and resource limits.

## Resource estimation

```rust,ignore
let estimate = graph.estimate(&source_info)?;
println!("streaming: {} bytes", estimate.streaming_bytes);
println!("materialized: {} bytes", estimate.materialization_bytes);
println!("peak: {} bytes", estimate.peak_memory_bytes());

// Enforce limits before execution
estimate.check(&Limits {
    max_pixels: Some(120_000_000), // 120 MP — admits 108 MP phone photos
    max_memory_bytes: Some(512 * 1024 * 1024),
    ..Default::default()
})?;
```

### JPEG XL decode limits

Still JPEG XL decoding through zenpipe and zencodecs defaults to Level 5.
It rejects codestreams that require Level 10, including zenpipe's 32-bit
float/HDR JXL output and 16-bit files that declare 32-bit Modular buffers.
The file's level marker cannot raise the limit. With `zencodecs/jxl-decode`
enabled, opt in per request for a still image.

```rust
use zencodecs::config::CodecConfig;
use zencodecs::{DecodeRequest, ImageFormat, JxlCodestreamLevel, JxlDecoderConfig};

fn decode_level10(bytes: &[u8]) -> zencodecs::Result<zencodecs::DecodeOutput> {
    let decoder =
        JxlDecoderConfig::new().with_max_still_codestream_level(JxlCodestreamLevel::Level10);
    let config = CodecConfig::default().with_jxl_decoder(decoder);
    DecodeRequest::new(bytes)
        .with_format(ImageFormat::Jxl)
        .with_codec_config(&config)
        .decode_full_frame()
}
```

Build the [complete example](zencodecs/examples/jxl_level10.rs) with
`cargo build --locked -p zencodecs --features std,jxl-decode --example jxl_level10`.
On `ImageJob`, pass the same configuration by value to
`ImageJob::with_codec_config(config)`.

Decoder, adapter and request budgets can impose tighter caps than the native
codestream limits. `P` is the relevant image or frame area in pixels.
[Native limits](https://github.com/imazen/zenjxl-decoder/blob/f5dcf69d59b80fe185d58d0eab72319f47c3ddd2/zenjxl-decoder/src/api/options.rs#L59-L174)

| Native limit | Level 5 | Level 10 |
|---|---:|---:|
| Width or height | 2¹⁸ | 2³⁰ |
| Pixels per image or frame | 2²⁸ | 2⁴⁰ |
| Bits per main or extra sample | 16 | 32 (integer format max 31) |
| Modular buffers | 16-bit declaration required | 16-bit or 32-bit |
| Extra channels | 4, no Black | 256, Black with CMYK ICC |
| Reconstructed ICC profile | 4 MiB | 256 MiB |
| Signed high-frequency coefficients | 16 bits | 32 bits |
| Modular tree depth | 64 edges | 2,048 edges |
| Modular channels after transforms | 256 | 65,536 |
| Transforms per Modular list | 8 | 512 |
| Spline area estimate | `min(8P + 2^25, 2^30)` | `min(1024P + 2^32, 2^42)` |
| Summed patch placement area | `max(8P, 2^20)` | `max(1024P, 2^20)` |
| Shortest nonzero animation frame | 1/120 s | No level minimum |
| Coded pixels in consecutive zero-duration frames | 2²⁸ | No level cap |

- Both levels allow up to four stored reference frames and 11 passes per
  frame. The native decoder has an optional frame-header budget independent
  of the level. The coded dimensions determine the group counts, using
  256-pixel sides for VarDCT and 128, 256, 512 or 1,024-pixel sides for Modular.
  Both levels use node caps of
  `min(1024 + coded_samples/16, 2^22)` per global Modular tree and
  `min(1024 + local_samples, 2^20)` per local tree. The global sample count
  is coded width × height × channel count. Modular entropy contexts follow
  the leaf count, with one additional context when LZ77 is enabled.
  VarDCT block contexts cap at 16 and entropy histogram clusters cap at 256
  for both levels. Both also share a 2²⁰ spline control-point cap and patch count
  limits of `1024 + floor(P/4)` reference patches and four times that many placements.
- The zenjxl adapter keeps still canvases and previews within Level 5
  geometry, with caps of
  2¹⁸ on either axis, 2²⁸ pixels, four extra channels and 4 MiB of ICC.
  Level 10 adds 32-bit float, Modular and coefficient decoding, Black/CMYK
  handling, and deeper trees and larger transform, spline and patch workloads.
  Animation has a separate opt-in with a finite frame-header count.
  Recursive auxiliary streams use Level 5.
  [Adapter limits](https://github.com/imazen/zenjxl/blob/ab788bac3b026a8bf884ba0ebe6ee3047b8b88d7/src/decode/mod.rs#L394-L466)
- `DecodeRequest` defaults to 16,384 px per side, 120 MP per frame, 4 GiB of
  memory, 10,000 reported frames and 1 Gpixel across reported frames. An
  explicit `with_limits` replaces the request defaults. The tighter applicable
  request or decoder cap applies. The decoder checks tracked allocations
  against at most 4 GiB on 64-bit and 2 GiB on 32-bit, and the one-shot request
  checks its estimate before pixel decoding. A caller's input-byte limit
  applies independently.
- The estimator models typical peak RAM as `(24 + output bytes per pixel) × P + 16 MiB`
  and serial wall time at 60 MP/s. It supplies no worst-case RAM or CPU
  figure. On 64-bit with default limits, a 120 MP RGBA16
  Level 5 image estimates at 3.59 GiB and 2.0 s. At 120 MP, RGBA32F Level 10
  estimates at 4.49 GiB and 2.0 s and fails the 4 GiB preflight. The same
  model reaches 4 GiB at 106,954,752 RGBA32F pixels and estimates 1.783 s.
  These are admission estimates. Data-dependent work and allocations can
  differ, and allocation accounting is narrower than process RSS.
  [Estimate model](https://github.com/imazen/zenjxl/blob/ab788bac3b026a8bf884ba0ebe6ee3047b8b88d7/src/codec/decoding/mod.rs#L243-L278)
- For the same 4,096 × 3,072 RGB image encoded at 16-bit integer Level 5 and
  32-bit float Level 10, the highest peak RSS over three single-threaded
  decodes was 91,100 KiB and 165,280 KiB, respectively. Elapsed times were
  0.24–0.26 s and 0.29–0.31 s on a Ryzen 9 7950X. The runs used `run-heavy`
  and a dev build with optimized dependencies (`zenjxl` `2787aad8`,
  `zenjxl-decoder` `2d858b5f`). Encoding ran separately.

## Incremental re-render (`Session`)

For editors that re-run the same pipeline with tweaked downstream nodes,
`Session` (feature `zennode`) caches the post-geometry pixels and resumes from
them. Node lists are hashed as a Merkle chain (source identity → each node's
schema + params), so only an unchanged prefix hits; a partial hit re-runs just
the appended geometry nodes from the cached pixels.

```rust,ignore
use zenpipe::Session;

let mut session = Session::new(64 * 1024 * 1024); // byte budget, LRU-evicted
let source_hash = hash_of(path, mtime, size);      // caller-owned identity

// Full render: decode + geometry run, post-geometry pixels are cached.
let out = session.stream(decode(path)?, &config_exposure_0_5, None, source_hash)?;

// Slider moved: same source + geometry → decoder dropped unread, only the
// filter + encode nodes execute. `config.limits` is enforced on every run.
let out = session.stream(decode(path)?, &config_exposure_1_0, None, source_hash)?;
```

## Smart crop (`c.focus`)

zenpipe supports content-aware cropping via the `c.focus` RIAPI parameter, back-compatible with ImageResizer's CropAround plugin.

```text
?w=800&h=600&mode=crop&c.focus=20,30,80,90          # keep this region visible
?w=400&h=400&mode=crop&c.focus=50,30                 # focal point (like c.gravity)
?w=800&h=600&mode=crop&c.focus=20,30,80,90&c.zoom=true  # tight crop around region
?w=800&h=600&mode=crop&c.focus=faces                 # face detection (when available)
```

| Parameter | Effect |
|-----------|--------|
| `c.focus=x1,y1,x2,y2` | Focus rect in percentages (0-100). Crop shifts to keep it visible. |
| `c.focus=x1,y1,x2,y2;x3,y3,x4,y4` | Multiple rects (semicolon or flat comma groups). |
| `c.focus=x,y` | Focal point — sets crop gravity. |
| `c.focus=faces\|saliency\|auto` | Detection keywords — silently ignored without `nodes-faces` feature. |
| `c.zoom=true` | Maximal (tight) crop. Default `false` = minimal (loose). |
| `c.finalmode=pad\|crop\|max` | Override constraint mode after smart crop. |

Manual focus rects work with zero additional dependencies — just zenlayout geometry. The detection keywords (`faces`, `saliency`, `auto`) activate when the `nodes-faces` feature is enabled, bringing in zensally for ML-based face detection and saliency maps.

## Features

- `std` — enables zenfilters + lcms ICC CMS; `lossless-jpeg` is a fast orient-only JPEG path (`default = []`)
- `job` — high-level bytes-in/bytes-out [`ImageJob`] API (implies `zennode` + `std`)
- `zennode` — bridge from declarative node definitions into `PipelineGraph`
- `nodes-all` — all codec node converters (jpeg, png, webp, gif, avif, jxl, tiff, bmp, resize, filters, quant)
- `nodes-faces` — face detection + saliency via zensally (optional, adds ML models)
- `json-schema` — JSON Schema / OpenAPI export from the node registry
- `imageflow-compat` — translate Imageflow v2 jobs into zen pipelines

The core pipeline (resize, blend, codec bridge, animation, format conversion,
limits) builds in a `no_std + alloc` environment without `std`.
`#![forbid(unsafe_code)]` — pure safe Rust throughout.

## Crates in this repo

| Crate | What it does |
|-------|--------------|
| [`zenpipe`](https://crates.io/crates/zenpipe) | This crate — the streaming pixel pipeline and graph executor |
| [`zencodecs`](https://github.com/imazen/zenpipe/tree/main/zencodecs) | Unified format detection + codec dispatch over the zen codecs |
| [`zenfilters`](https://github.com/imazen/zenpipe/tree/main/zenfilters) | Photo adjustment filters on planar Oklab f32 with SIMD |
| [`zenlayout`](https://github.com/imazen/zenpipe/tree/main/zenlayout) | Resize/crop/canvas geometry with constraint modes + orientation |

## AVIF auto-tuning (`avif-autotune`, off by default)

Given a frame, a target quality and an optional time budget, pick the AV1
**backend** and its **knobs** — then encode with them.

```rust,ignore
use zenpipe::avif_autotune::{AvifAutotune, AvifIntent};

// Hold one for the process. Swap `stub()` for `from_bake(&bytes)` when a
// trained bake exists; nothing below this line changes.
let tuner = AvifAutotune::stub();

let plan = tuner.plan(&rgb8, w, h, AvifIntent::new(82.0).within_ms(250.0))?;
tracing::info!("{}", plan.explain());   // cell=… source=stub|model expected_wall=… 
let avif = tuner.encode(&rgb8, w, h, &plan)?;
```

**The tuning logic is not here.** It lives in
[`zenavif::backend_tuner`](https://github.com/imazen/zenavif) — a codec
owns its own tuning code. This module is the consumer seam: intent in,
config out, encode.

**No bundled model weights.** zenavif ships none, and neither does this.
`from_bake` takes bytes the caller supplies; the contract a bake must
declare is zenavif's `docs/AUTOTUNE_CONTRACT.md`. A malformed bake fails
loudly rather than falling back to defaults — a pipeline that asked for a
model and silently got a table would log predictions it never made, which
is why `AvifPlan::explain()` always states `source=stub` or `source=model`.

**It flips no default.** The ordinary `CodecIntent` → `zencodecs` encode
path does not consult it; you opt in by holding an `AvifAutotune`.

**Build requirement.** The feature takes zenavif **0.2.x** as a
separately-named path dependency (`zenavif_tuner`) alongside the 0.1.x
crate zenpipe and `zencodecs` already use — the two are
semver-incompatible, so they coexist, and no 0.2 type is ever handed to a
0.1 API. It is a path dep because zenavif's `auto-tune` feature path-pins
its own zenanalyze/zenpredict deps, which a git dep cannot resolve. So
`--features avif-autotune` needs a `../zenavif` sibling checkout at or
past `cdfe7b46`. Every other feature builds without one.

**⛔ The feature does not resolve on `main` today — a pre-existing graph
knot, not a defect in this module.** `--features avif-autotune` needs one
`zenanalyze-api` instance, and the graph already wants three sources of
it: the `[patch.crates-io]` git entry, `zenpicker` from a *different*
zenanalyze git rev (`7b84d53c`) via `zencodecs`, and the sibling **path**
that zenavif's `auto-tune` deps pin. Cargo reports
`failed to select a version for zenanalyze-api ... all possible versions
conflict with previously selected packages`. Patching the git source to
the path does not fix it — the `zenpicker` rev still disagrees.
Unifying those three is a zenpipe dependency-graph decision, not
additive consumer wiring, so it is left to that owner. Everything else
here is verified: the module compiles and its four unit tests pass on a
graph where `zenanalyze-api` resolves once, and zenpipe's **default**
build is unaffected (`cargo check -p zenpipe --lib` clean).

**imageflow is not wired to this.** zenpipe is the intended forward
backend for imageflow v3 but is not wired into it today, so this lands on
the zenpipe side only.

## License & Support
Dual-licensed: [AGPL-3.0](https://github.com/imazen/zenpipe/blob/main/LICENSE-AGPL3) or [commercial](https://github.com/imazen/zenpipe/blob/main/LICENSE-COMMERCIAL).

I've maintained and developed open-source image server software — and the 40+
library ecosystem it depends on — full-time since 2011. Fifteen years of
continual maintenance, backwards compatibility, support, and the (very rare)
security patch. That kind of stability requires sustainable funding, and
dual-licensing is how we make it work without venture capital or rug-pulls.
Support sustainable and secure software; swap patch tuesday for patch leap-year.

[Our open-source products](https://www.imazen.io/open-source)

**Your options:**

- **Startup license** — $1 if your company has under $1M revenue and fewer
  than 5 employees. [Get a key →](https://www.imazen.io/pricing)
- **Commercial subscription** — Governed by the Imazen Site-wide Subscription
  License v1.1 or later. Apache 2.0-like terms, no source-sharing requirement.
  Sliding scale by company size.
  [Pricing & 60-day free trial →](https://www.imazen.io/pricing)
- **AGPL v3** — Free and open. Share your source if you distribute.

See [LICENSE-COMMERCIAL](https://github.com/imazen/zenpipe/blob/main/LICENSE-COMMERCIAL) for details.

## Part of the Imazen Ecosystem

| | |
|:--|:--|
| **Codecs** ¹ | [zenjpeg] · [zenpng] · [zenwebp] · [zengif] · [zenavif] · [zenjxl] · [zenjxl-decoder] · [jxl-encoder] · [zenbitmaps] · [zentiff] · [ultrahdr] |
| Internals & compression | [rav1d-safe] · [zenavif-parse] · [zenavif-serialize] · [zenav1-svt] · [zenflate] · [zenzstd] · [zenhash] |
| Processing & color | [zenresize] · [zenquant] · [zenblend] · [zenfilters] · [zensally] · [zentone] · [zenpixels] · [zenpixels-convert] · [linear-srgb] · [garb] · [zenyuv] · [lcms] |
| Pipeline, metrics & ML | **zenpipe** · [zencodec] · [zencodecs] · [zenlayout] · [zennode] · [zenwasm] · [zensim] · [zensim-regress] · [fast-ssim2] · [butteraugli] · [zenanalyze] · [zenpredict] · [zenpicker] · [zenanalyze-api] · [imazen-26] |
| Rust foundations | [archmage] · [magetypes] · [magemath] · [enough] · [how-far] · [how-far-really] · [whereat] · [zenbench] · [winarm-cpufeatures] · [cargo-copter] · [cargo-read] |
| Products & catalog | [Imageflow] ([.NET][imageflow-dotnet] · [Node][imageflow-node] · [Go][imageflow-go]) · [Imageflow Server] · [ImageResizer] (C#) · [All 80+ crates & support tiers](https://www.imazen.io/open-source) · [All Products Pack](https://www.imazen.io/pricing) |

<sub>¹ 100% safe, pure-Rust codecs</sub>

[Imazen Open Source](https://www.imazen.io/open-source) · [All Products Pack ($1+)](https://www.imazen.io/pricing) · [@imazen](https://github.com/imazen) · [@lilith](https://github.com/lilith) · [lib.rs/~lilith](https://lib.rs/~lilith)

[zenjpeg]: https://github.com/imazen/zenjpeg
[zenpng]: https://github.com/imazen/zenpng
[zenwebp]: https://github.com/imazen/zenwebp
[zengif]: https://github.com/imazen/zengif
[zenavif]: https://github.com/imazen/zenavif
[zenjxl]: https://github.com/imazen/zenjxl
[zenjxl-decoder]: https://github.com/imazen/zenjxl-decoder
[jxl-encoder]: https://github.com/imazen/jxl-encoder
[zenbitmaps]: https://github.com/imazen/zenbitmaps
[zentiff]: https://github.com/imazen/zenextras
[ultrahdr]: https://github.com/imazen/ultrahdr
[rav1d-safe]: https://github.com/imazen/rav1d-safe
[zenavif-parse]: https://github.com/imazen/zenavif
[zenavif-serialize]: https://github.com/imazen/zenavif
[zenav1-svt]: https://github.com/imazen/zenav1-svt
[zenflate]: https://github.com/imazen/zenflate
[zenzstd]: https://github.com/imazen/zenzstd
[zenhash]: https://github.com/imazen/zenhash
[zenresize]: https://github.com/imazen/zenresize
[zenquant]: https://github.com/imazen/zenquant
[zenblend]: https://github.com/imazen/zenblend
[zenfilters]: https://github.com/imazen/zenpipe
[zensally]: https://github.com/imazen/zensally
[zentone]: https://github.com/imazen/zentone
[zenpixels]: https://github.com/imazen/zenpixels
[zenpixels-convert]: https://github.com/imazen/zenpixels
[linear-srgb]: https://github.com/imazen/linear-srgb
[garb]: https://github.com/imazen/garb
[zenyuv]: https://github.com/imazen/zenjpeg
[lcms]: https://github.com/imazen/lcms
[zencodec]: https://github.com/imazen/zencodec
[zencodecs]: https://github.com/imazen/zenpipe
[zenlayout]: https://github.com/imazen/zenpipe
[zennode]: https://github.com/imazen/zennode
[zenwasm]: https://github.com/imazen/zenwasm
[zensim]: https://github.com/imazen/zensim
[zensim-regress]: https://github.com/imazen/zensim
[fast-ssim2]: https://github.com/imazen/fast-ssim2
[butteraugli]: https://github.com/imazen/butteraugli
[zenanalyze]: https://github.com/imazen/zenanalyze
[zenpredict]: https://github.com/imazen/zenanalyze
[zenpicker]: https://github.com/imazen/zenanalyze
[zenanalyze-api]: https://github.com/imazen/zenanalyze
[imazen-26]: https://github.com/imazen/imazen-26
[archmage]: https://github.com/imazen/archmage
[magetypes]: https://github.com/imazen/archmage
[magemath]: https://github.com/imazen/archmage
[enough]: https://github.com/imazen/enough
[how-far]: https://github.com/imazen/how-far
[how-far-really]: https://github.com/imazen/how-far
[whereat]: https://github.com/lilith/whereat
[zenbench]: https://github.com/imazen/zenbench
[winarm-cpufeatures]: https://github.com/imazen/winarm-cpufeatures
[cargo-copter]: https://github.com/imazen/cargo-copter
[cargo-read]: https://github.com/imazen/cargo-read
[Imageflow]: https://github.com/imazen/imageflow
[Imageflow Server]: https://github.com/imazen/imageflow-dotnet-server
[ImageResizer]: https://github.com/imazen/resizer
[imageflow-dotnet]: https://github.com/imazen/imageflow-dotnet
[imageflow-node]: https://github.com/imazen/imageflow-node
[imageflow-go]: https://github.com/imazen/imageflow-go
