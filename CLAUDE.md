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

## Known Bugs

- `zencodecs::transcode()` handles still images. By default it refuses
  non-single sequences. `AnimationPolicy::FirstFrame` opts into primary-image
  output and reports the source sequence. Animated transcode awaits review of
  [the proposal](docs/animated-transcode-proposal.md) (#111).
- ImageJob resize and filter paths can narrow 16-bit input before lossless
  encoding (#118). The ignored placeholders in
  `tests/wide_gamut_pipeline_gap.rs` leave HDR and wide-gamut routing
  unqualified (#114). See [HDR coverage](docs/hdr-per-codec.md).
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

- `just test-avif-decode` covers AVIF capability, orientation, gain maps,
  Display P3 CICP and corpus decode. Its lossless orientation witnesses use
  the AVIF backend enabled in #149. PR #152 adds stored EXIF and ICC corpus
  round-trip coverage. Run this gate and `just check-pins` when advancing the
  AVIF dependency.
- `just clippy-codec-subsets` builds each `nodes-<codec>` feature in isolation.
- `just semver-against <reviewed-source-export>` compares unpublished API
  surfaces using the workspaces' committed dependency graphs.
- `just test-streaming-seam`, `just test-dispatched-output`, and
  `just streaming-clippy-gate` exercise dispatched row and transport contracts.
