# zenpipe

Streaming pixel pipeline monorepo (zenpipe + zencodecs + zenfilters + zenlayout
+ zenpipe-cmd + zeneditor). See README.md for architecture; zencodecs has its
own `zencodecs/CLAUDE.md`.

**Design docs (read before touching the job/JSON/RIAPI surface):**

- `JSON-JOB-SPEC.md` — the zenpipe-native JSON job envelope v1 (design,
  pre-0.1) and the compatibility/lifecycle policy.
- `IMAGEFLOW-PARITY.md` — verified imageflow gap analysis: RIAPI key
  matrix, JSON node matrix, envelope/endpoint coverage, divergence log,
  workstreams W1–W10. Provenance: zenpipe @ da8d8da, imageflow @ 0ba1c9ea.
- `ORDERING-DESIGN.md` — node ordering/coalescing/fusion semantics.

**Architectural note (RIAPI parsers):** there are TWO RIAPI parser
implementations in this repo: the zennode registry (`#[kv]`/`from_kv` via
`full_registry().from_querystring` — CLI `--qs`, `expand_zen`) and the legacy
`imageflow_riapi` engine (`imageflow-compat` feature, which also wires
`src/srcset.rs` via `src/imageflow_compat/riapi.rs`). The previously dead
`zenlayout::riapi` and `zencodecs::riapi_parse` modules have been deleted. Do
not add another RIAPI parser.

**Decoder pin:** this repo decodes AVIF through `zenavif → rav1d-safe`, and the
rev that decides *which decoder* is the **zenavif** one — rav1d-safe hangs off
zenavif's own dep line, so a `[patch.crates-io] rav1d-safe` here substitutes
nothing. Every manifest that references `imazen/zenavif` must carry the
*same* rev: cargo treats `git+URL` and `git+URL?rev=X` as
different sources, so a mismatch puts two copies of the zenavif workspace in one
graph and `At<Error>` stops unifying. `just check-pins` enforces it (and
self-tests itself first). Note also that a `[patch."<git-url>"]` cannot re-pin a
git dep to another rev of the *same* repo at all — cargo rejects it outright:
`patch for X points to the same source, but patches must point to different
sources`.

## zenpixels 0.6 & Streaming Architecture

- **Native streaming geometry & filters**: `OrientSource` is layout-polymorphic
  across `U8`/`U16`/`F32` and channel orders; `ImageJob::with_orientation_mode`
  supports `OrientationMode::Bake` (default) and `OrientationMode::PreserveCarrier`
  (rewrites geometry into stored coordinates via D4 inverse transforms and passes
  `EncodeOrientation::PreserveStored` to carriers, avoiding materialization on
  rotated JPEG/AVIF/JXL/WebP/PNG).
- **Precision- and gamut-preserving resize/filters**: `ResizeSource` runs natively
  on `zenresize 0.4` (`U8`/`U16`/`F32`, Display-P3/BT.2020/HDR transfers) with
  zero-copy matrix+TRC ICC relabeling and a BT.2020 linear F32 `Lcms` bracket for
  general LUT ICC profiles. `FilterSource` preserves source RGB primaries and
  bit depth (`zenfilters::Pipeline::set_primaries`). `MatteFlattenOp` /
  `RemoveAlpha` composite in linear light by default (`MatteBlend::Linear`, opt-in
  `MatteBlend::Srgb`).
- **HDR / gain maps / tiles**: `ToneMapPeak` (`zenpixels_convert::PeakSource`),
  `GainMapMode::Reconstruct`, `ToneMappingEncoder::with_rendered` (skipping
  redundant SDR re-conversion), and `TileWriter::wants_tile_rows` (1-tile scratch
  for sequential writers + default exact-background blank skipping on
  `PyramidGeometry::PaddedSquare`).
- **Frame-by-frame video streaming**: `PlanarStripSource` (`src/sources/planar.rs`)
  preserves decoded video CICP primaries/transfer/bit depth over `zencodec-media`
  + `zencodec-render`, and canonical `VideoStream` unary op chains stream one
  frame at a time via `zencodecs::media::pump::encode_frame_stream_to_video`.

## Known Bugs

- Animated `ImageJob` runs with a memory limit need a bound on the frame count.
  For sources such as animated JPEG XL that discover the count during decode,
  set `Limits::with_max_frames`. Without a known count or a caller cap, the job
  returns `LimitExceeded` before rendering frames.
- The RIAPI decoder downscale hints are parsed without changing JPEG or WebP
  decode resolution (W6). Some codec-specific RIAPI quality and effort keys
  still use the generic calibrated scale, and native encoder knobs need
  dispatch wiring (W10). See [RIAPI parity](IMAGEFLOW-PARITY.md).
- Imageflow compatibility enforces image dimensions, input bytes and total
  file pixels. The compatibility path lacks enforcement of `max_threads`,
  `max_json_bytes` and `mem_budget_policy`. It receives parsed jobs.
- The zennode RIAPI parser maps `mode=crop&scale=canvas` to `WithinCrop` and
  `mode=stretch&scale=canvas` to `Distort` without canvas padding. The
  [generated querystring reference](docs/querystring.md) omits keys handled by
  the handwritten adapters and still lists `srotate` for the Orient node.
- CI leaves stop latency unmeasured. `just stop-latency` runs the benchmarks.
  The Rust CI extra steps stop at their first failed command.

## Validation

- `just test-avif-decode` covers orientation, gain maps, Display P3 CICP,
  conformance corpus decoding, and stored EXIF and ICC corpus round trips.
  Run it with `just check-pins` when advancing the AVIF dependency.
- `just clippy-codec-subsets` builds each `nodes-<codec>` feature in isolation.
- `just semver-against <reviewed-source-export>` compares unpublished API
  surfaces using the workspaces' committed dependency graphs.
- `just test-streaming-seam`, `just test-dispatched-output`, and
  `just streaming-clippy-gate` exercise dispatched row and transport contracts.
