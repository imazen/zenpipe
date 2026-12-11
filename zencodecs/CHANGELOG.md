# Changelog

All notable changes to `zencodecs` are documented here. Format follows
[Keep a Changelog](https://keepachangelog.com/); this crate is pre-1.0, so any
0.x bump may break the API.

## [Unreleased]

### QUEUED BREAKING CHANGES

- No registry baseline exists for zencodecs (crates.io API returned 404 on
  2026-10-12). The proposed scrub API now uses zencodec-owned result/service
  types and codec feature gates; no zenmeta types appear in public signatures.

### Fixed

- Format auto-selection no longer sends an animated source to a format
  without an animation encoder. AVIF ranked first for animation and JPEG XL
  first for lossless, but the animation dispatcher had no arm for either, so
  the job fell back to the still path and kept only the first frame. The
  dispatcher now builds animated AVIF and JPEG XL encoders (with
  `avif-encode` / `jxl-encode`). Lossy animation prefers WebP, then AVIF
  (smaller but much slower to encode), then GIF; lossless animation prefers
  WebP, then APNG, JPEG XL and AVIF. A frame-selection request still selects
  as a still.
- Lossless auto-selection keeps sources deeper than 8 bits in JPEG XL, PNG,
  TIFF or PNM, skipping WebP lossless and GIF (8-bit) and AVIF (12-bit).
  `ImageFacts` gains `high_bit_depth`, filled from `SourceColor::bit_depth`.
- Lossy opaque HDR sources rank AVIF ahead of JPEG and WebP, which receive a
  tone-mapped SDR rendition. `ImageFacts::is_hdr` now also reads a PQ/HLG
  CICP named by an ICC profile.
- `DecodeRequest` and `EncodeRequest` built without `with_limits` use bounded
  server defaults (16 384 px per side, 120 MP, 4 GiB, 10 000 frames,
  1 Gpixel in total) instead of no limits. `with_limits(Limits::none())`
  remains the opt-out (from #122).

### Added

- Format auto-selection orders candidates by encoding effort: fast effort
  prefers cheap still encoders (from #124).

- The inventory CLI accepts one `-` input for encoded bytes on stdin, with fallible buffer growth and the same part rows as file input.

- Structural inventory dispatch and the `zencodecs inventory` CLI (from #89). `inventory` is default-enabled in
  zencodecs and weakly enables only the selected codec walkers. Direct codec
  defaults stay unchanged. The proposed convenience API retains `Option` for
  absent capability; codec jobs expose the shared typed unsupported error.
- Add optional `avif-svt` and `avif-aom` forwarding; backend selection is unchanged.
- Add default-off `metadata::ScrubRequest` for bounded, auditable encoded JPEG,
  gain-map JPEG, JXL and PNG/APNG metadata rewrites. Borrow image payloads and
  preserve rendering signals; explicit services handle XMP and compressed
  metadata. JPEG reconstruction removal and known ICC normalization are opt-in.
  No arbitrary ICC sanitization. Container planning delegates to codec crates;
  generic analysis uses zenmeta and shared contracts remain in zencodec.
- Precomputed gain-map encodes now honor metadata retention and coarse privacy
  gates. Forward filtered metadata to JPEG, JXL and AVIF instead of bypassing it.
- JPEG retains EXIF orientation and requested attribution, emits ICC for supported
  CICP, and regenerates gain-map discovery independently of source XMP. Requests
  to preserve arbitrary source XMP refuse rather than silently discarding it.

### QUEUED BREAKING CHANGES

- The checked-transcode dependency follows the shared core's optional borrowed
  Pulse signatures (`059963bb`); zencodecs request entry signatures stay unchanged.
  Forward the original Option and retain operation/job controls, successful
  defaults and required policy obligations. Matching graph pins and native/API
  qualification remain pending; this migration ran source checks only.

### Fixed

- Exercise GIF's advertised rational animation timing in the operation catalog, including exact representable delays, typed rejection and preservation of the accepted frames (f09e9d20).

- The HDR-to-GIF transcode matrix explicitly selects the same sRGB8 clipping for whole images and strips, retaining every cell and pixel-identity assertion. Native over-range float refusal and clipped white pixels have regression coverage and an independent decoder gate (fe99e0ec).

### Changed

- Metadata services and codec adapters use one zencodec `d327434b` source. Gain-map retention preserves the newer strided-input adaptation and explicit HDR policy (e4c1e7d7).

- Require zencodec 0.1.27 for the streaming encode interface; production and fuzz locks share git revision `023a65c7`. WebP `c4b6614e` fixes RGB row/one-shot parity, and the GIF/bitmap locks include their streaming implementations.

### Added
- Feature-gated `ToneMapPolicy` and `EncodeRequest::with_tone_map_policy`
  authorize BT.2408 HDR-to-SDR rendering per still-image request. PQ peak is
  MaxCLL, else mastering luminance, else the same 1000-nit fallback for
  one-shot and streamed rows. Strict policy refuses conversion; the feature
  alone keeps existing behavior. Descriptor-only conversion clears HDR
  luminance metadata and respects explicit opaque/padding alpha. The implementation
  pins zentone 0.1.0 (4bbcf173).
- `EncodeRequest::with_prefer_streaming(bool)` forwards the incremental-output preference to still and animation dispatch while preserving explicit selected-codec encoder settings (6263bd009a3f).
- GIF, WebP and APNG animation files retain identical bytes under uneven and owned-buffer drains (0ad3cee7).
- All dispatched still encoders have complete-file streaming/one-shot byte checks across writer, uneven-prefix and owned-buffer drains. An explicit local-fixtures gate checks independent reader acceptance and dimensions (6709d975). Tiny whole-file caps also bound early refusals (769c1f3a).
- `EncodePolicy::strict` (zencodec) is honoured for colour: with
  `with_encode_policy(EncodePolicy::none().with_strict(true))` an encode
  whose target cannot carry the source colour description fails
  (`UnsupportedOperation`) instead of converting the pixels to sRGB or
  dropping a profile it cannot reproduce. Fits that lose nothing (an sRGB
  description dropped, an ICC replaced by its CICP) still succeed.
- `tests/transcode_matrix.rs`: every compiled-in format (opaque RGB8 and,
  where the format carries alpha, translucent RGBA8 sources) transcoded into
  every encodable format both one-shot and through `TranscodeSink`; outputs
  must decode to identical pixels, and byte identity is reported. With
  `jxl-encode,bitmaps-qoi,bitmaps-tga,bitmaps-hdr`: 22 sources x 12 targets,
  264 cells, 257 byte-identical and 7 pixel-identical (lossless reductions
  only a one-shot encode can choose). CI runs that set in release.
- **`TranscodeSink` streams encoded bytes** (needs zencodec PR 149's
  `OutputTiming`): the decoder's `begin` is forwarded to the encoder
  (`DynEncoder::begin`) with the descriptor the strips are adapted to (found by
  adapting one pixel through the same `adapt_for_encode_cow`, so the two cannot
  disagree); `output_timing()`, `pending_output()` / `consume_output()`,
  `take_pending_output(&mut vec)` (hands over the encoder's buffer when `vec`
  is empty), and `with_writer(..)` (a `TranscodeWriter` receiving every byte as the encoder
  has it, with `finish_encode` then returning an empty output). An encoder
  whose timing streams (zenjpeg with fixed tables, zenpng effort 0 or strips,
  zenbitmaps, IMIJ row groups) now sends bytes while the source is still being
  decoded (`tests/transcode_streaming.rs`).

### Fixed
- Wire JPEG 2000 decoding through zenjp2 and include it in runtime allowlists.
  Encoding remains unsupported.
- Dispatched row encoders enforce declaration/row state, whole-file output budgets, and matching empty-canvas refusal or bytes in both paths. Rotated buffered encodes apply dimension limits to the output canvas (37d6d52a).
- Strict one-shot encodes validate the original color description before pixel negotiation can replace it with sRGB metadata, matching the streaming rejection (23bd26d2).
- One-shot encoding accepts valid strided views without trailing padding after the final row (59df6dda).
- Buffered row fallback rejects one-shot/pull encoding after a declaration or rows, checks dimensions and row-buffer memory before allocation, counts the final output against the whole-file limit, and cannot recover a failed push into a successful file.
- `TranscodeSink` drops its encoder and owned writer after an encode/write failure and cannot finalize that incomplete file. A rejected second declaration leaves the pending decoded strip intact.
- Encoding into a format that cannot carry the source's colour description
  no longer depends on the codec's reaction (zengif now refuses ICC it can't
  keep). zencodecs fits the description first, in the one-shot and streaming
  paths: a format that carries it keeps it; an sRGB description, or a
  profile that describes no colour space, is dropped with the pixels
  unchanged; an ICC profile naming a CICP space the format carries is
  replaced by the CICP; otherwise the pixels are converted to sRGB (the
  closest colour such a format describes) through
  `zenpixels_convert::finalize_for_output_with` and the description is
  dropped. Without the `cms` feature an ICC profile that needs a full CMS is
  dropped instead of converted; `cms` now enables zenpixels-convert's
  moxcms backend for it. `tests/color_fit.rs` checks the P3-to-sRGB pixels
  exactly (PNM) and that streaming gives the one-shot file.
- Streaming encode (`EncodeRequest::build_streaming_encoder`, and so
  `TranscodeSink`) failed with `row_level_encode` for codecs without
  row-level encode (GIF, AVIF, BMP). Such encoders are now wrapped in a
  buffering adapter that collects rows (fallibly allocated) and runs the
  codec's one-shot `encode` at `finish`, so a streaming transcode gives the
  one-shot bytes.
- `AllowedFormats::all()` omitted QOI, TGA and HDR although their codecs
  were compiled in (`bitmaps-qoi`, `bitmaps-tga`, `bitmaps-hdr`), so the
  registry refused them.
- **`AllowedFormats` now gates `ImageFormat::Custom` (RAW/DNG/PDF) decode formats
  correctly in both directions** (1155dac3): `decode.rs::resolve_format` used to
  bypass the registry entirely for Custom formats (fail-open — `none()` still let
  them through); `info.rs`'s registry check fell through `FormatSet`'s inability to
  represent Custom at all (fail-closed — even `all()` rejected them). Added a
  name-keyed `custom_decode` side-set; both call sites now use the same check.
- **`transcode_to_quality`'s coefficient-domain fast paths** (JPEG↔JPEG recompress,
  JPEG→JXL recompress, JXL→JPEG reconstruct) **now respect the `AllowedFormats`
  registry** instead of bypassing it (c9178ecc).
- **`estimate_decode`'s PDF arm keyed on the unreachable bare `ImageFormat::Pdf`
  variant** instead of `Custom(def) if def.name == "pdf"` — was dead code, silently
  fell through to `unknown()` (2ceea55e).
- **`CodecPolicy`'s derived `Default` disagreed with `new()`** on
  `fallback_on_error` (`false` vs `true`) — every `CodecPolicy::default()` call site
  (4 in zenpipe's own `src/`, 1 in the fuzz target) silently got fallback-on-error
  disabled. Hand-written `Default` now delegates to `new()` (53f6e642).
- **Registry-disabled `Specific` format selection returned `UnsupportedFormat`
  instead of `DisabledFormat`**, contradicting both call sites' doc comments and
  decode.rs/info.rs's convention (3213cb0a).
- **zencodecs-cli's `probe` JSON hand-rolled `{:?}`-formatted `ImageFormat`** into a
  string field — produces invalid JSON for any `Custom` format (embeds unescaped
  quotes from the Debug output); now uses `.definition().name` (6ba7f7f3).
- Removed stale "no CMS / no streaming / no animation" crate-doc claims (all three
  are implemented) and corrected `decode()`'s `#[deprecated(since = "0.2.0", ...)]`
  to `"0.1.0"` (the crate has never shipped 0.2.0) (6ba7f7f3).
- Regenerated the stale `docs/public-api/zencodecs.txt`/`.internal.txt` (still
  listed the depthmap/exif modules removed 2026-06-25 and the pre-alias `Limits`
  struct) and wired `ZEN_API_DOC=check` into CI so this can't drift silently again
  (89d86fde).

### Added
- Explicit `TranscodeColor::Srgb8` conversion using the current decoded color
  context (`cms` feature), with HDR/rendering and unchanged-gain-map rejection.
  `Preserve` remains the default. GIF rejects unresolved ICC/P3 color requests;
  descriptive metadata without a carrier may still be dropped.
- **`picker::route_format_from_offer` (the `picker-api` feature)** — a route-based format picker over
  the **shipped cross-codec router** (`zenpicker::default_route`: the f32 6-pairwise-discriminant
  lossy router + i8 auto-gate + lossless), masked to the candidate formats and **quality-aware**
  (takes a `QualityTarget` + an encode-mode/latency budget). Maps the chosen `CodecFamily` back to a
  candidate `ImageFormat` with the same `OfferPick` outcomes as `MlpFormatPicker::pick_from_offer`.
  Use this for the shipped router; the single-model `MlpFormatPicker` path runs a raw argmin and
  **cannot** read the pairwise lossy router (it would misread the per-pair margins). Bumps the
  `zenpicker`/`zenpredict` git dep to the rev that ships `default_route`.

### Removed
- **Hand-rolled `exif` module deleted** (`exif.rs`, 2,085 LOC incl. tests; ~1,000
  production): the rich EXIF/TIFF extraction parser (`parse_exif` → `ExifData` with
  GPS coordinates, exposure rationals, and DNG color-science tags) and its
  `fuzz_exif` target are gone. It was consumed only by that fuzz target — never by
  the decode/encode/transcode paths, which use `zencodec::helpers::parse_exif_orientation`
  and the maintained no_std `zencodec::exif::Exif` parser. EXIF parsing now lives
  entirely in `zencodec` (fuzzed there by `exif_parse`/`exif_filter`/`exif_author`/
  `exif_roundtrip`). This aligns zencodecs with its transcoding/selection core;
  rich field extraction, if wanted, belongs upstream as typed getters on
  `zencodec::exif::Exif`. **BREAKING: the `zencodecs::exif` module is removed.**
- **Depth-map support removed entirely** (`depthmap.rs` + `DecodeRequest::decode_depth_map`
  + the JPEG/HEIC/AVIF depth extractors + the `fuzz_depthmap` target; −1,978 LOC): unused by
  the transcoding/selection core. **BREAKING: `zencodecs::depthmap` and `decode_depth_map` are
  gone.** The generic `SupplementSet::DEPTH_MAP` transcode-inventory bit is retained (it
  references no depth types).

### Changed
- Bumped the `zencodec` dependency floor `0.1.22` → `0.1.25` (the lockfile already
  resolved 0.1.25; this formalizes relying on its surface).
- **`Limits` is now a re-export alias of [`zencodec::ResourceLimits`]** (was a
  field-for-field duplicate struct + a manual `to_resource_limits` converter).
  Construct with the builder methods — the upstream type is `#[non_exhaustive]`,
  so `Limits { .. }` struct-literal syntax is gone; use
  `Limits::none().with_max_width(..)` etc. Deletes the duplicate builders, the
  `check_dimensions`/`check_memory` validators (the upstream ones are used now),
  the unused `Limits::for_proxy()` preset, and the converter + its tests (−331 LOC).
  `to_resource_limits` survives as a `pub(crate)` identity shim. **BREAKING.**

### Added
- **Measured JPEG quality ↔ SSIMULACRA2 ↔ bpp calibration** (`quality_calibration`
  module): `LIBJPEG_TURBO` and `MOZJPEG_EVALCHROMA` anchor tables (24 quality points
  each, median SSIMULACRA2 + median bpp) + `q_to_ssim2` / `ssim2_to_q` / `q_to_bpp`
  piecewise-linear conversions. From an 81,552-cell sweep (codec-corpus 502 images ×
  sizes × q × 2 encoders, fast-ssim2; 2026-06-26). Replaces guessing the libjpeg
  quality→perceptual-quality relationship with measurement. Crate-internal
  (`pub(crate)`) for now — staged until the public quality-conversion surface is
  finalized. Accuracy caveats (content spread; bpp is 5–8× content-bound) documented inline.
- **Content-aware format picker** (`picker` / `picker-api` features, both off by
  default so the publishable core stays dependency-light):
  - `MlpFormatPicker` — a [`FormatPicker`] backed by a zenpicker meta-model (an MLP
    over zenanalyze features). It only re-ranks the already-valid candidates
    auto-selection produced; it can never widen the allowed set (9619da5, 31c3592).
  - `MlpFormatPicker::pick_with_budget` — budget-aware family selection: a
    per-candidate additive penalty (the degradation cost of running a format at a
    cheaper effort than the model was trained at) folds into the MLP's argmin via
    zenpredict's `argmin_masked_with_scorer`, so a feasible-but-degraded format can
    lose to a rival at full effort. Reduces exactly to `pick` at zero penalties.
  - `select_format_with_budget_picker` + `FormatPicker::pick_with_penalties` (a
    trait default method that `MlpFormatPicker` overrides) — thread budget through
    the auto-selection seam with one `Fn(ImageFormat) -> Option<f32>` closure:
    `None` drops an infeasible format (heuristic head included), `Some(p)` is its
    degradation penalty. Honors format limits (registry/policy/lossless) and
    encode-resource limits in one pass.
  - `MlpFormatPicker::pick_from_offer` + `OfferPick` (`picker-api` feature) —
    negotiate feature *reuse* against a `zenanalyze_api::Offer`, so one zenanalyze
    pass feeds the meta-picker and every per-codec picker. Tri-state result:
    `Picked` / `NoCandidate` / `NeedsAnalysis` (the last when the offer can't
    satisfy the model — drift, a missing column, or a pre-`name@hash` bake).
  - New optional deps `zenpicker` / `zenpredict` (with `advanced`) / `zenanalyze-api`,
    all git-sourced from `imazen/zenanalyze` so the `zenanalyze_api` contract types
    resolve to one crate instance across the graph.
- **Metadata retention policy** (zencodec 0.1.21 adoption):
  `EncodeRequest::with_metadata_policy(MetadataPolicy)` and
  `TranscodeOptions::metadata_policy`. Defaults to `MetadataPolicy::PreserveExact`
  (verbatim embed, with a stale EXIF orientation tag reconciled — the
  double-rotation guard); set `MetadataPolicy::Web` to strip
  GPS/camera/timestamps/XMP for web publishing. `MetadataPolicy` is re-exported at
  the crate root.
- **Color-emission policy** convenience:
  `EncodeRequest::with_color_emit_policy(ColorEmitPolicy)` — merges into the encode
  policy's `color` field; codecs resolve it via `EncodePolicy::resolve_color` +
  `resolve_color_emit`. `ColorEmitPolicy` re-exported.
- **Quality-targeted transcode**: `transcode_to_quality(data, target, target_zq, ..)`
  — coefficient-domain, no pixel re-encode. JPEG→JPEG via `zenjpeg::recompress`;
  JPEG→JXL lossy via `zenjxl::jpeg_lossy` driven by a zensim Profile-A scorer
  (feature `transcode-iqa`).
- **Lossless byte-exact JPEG↔JXL transcode** (JBRD / brunsli-parity):
  - `transcode_jpeg_to_jxl_lossless(jpeg, effort)` — JPEG→JXL, byte-exactly
    recoverable (feature `jpeg-jxl-transcode`, via
    `zenjxl::LosslessConfig::encode_jpeg_transcode`).
  - `reconstruct_jpeg_from_jxl(jxl)` — the inverse JXL→JPEG reconstruction (feature
    `jxl-jpeg-reconstruct`, via `zenjxl_decoder::reconstruct_jpeg`; decode-side only,
    needs neither zenjpeg nor the JXL encoder).
  - New optional dependency `zenjxl-decoder` (with its `jpeg` feature for the JBRD box).

### Changed
- Migrated the encode dispatch (`dispatch.rs`, `dyn_dispatch.rs`) off the
  now-deprecated `EncodeJob::with_metadata` to `EncodeJob::with_metadata_policy` —
  eliminates 4 deprecation warnings and routes the retention policy to the codec
  boundary.
- `TranscodeOptions` gained a hand-written `Default` (was derived) because
  `MetadataPolicy` has no `Default` by design (metadata retention is an explicit
  privacy choice).
- **Dependency-equivalence ablation** (see
  `docs/public-api/ABLATION-zencodecs-deps.md`) — local implementations replaced
  by their canonical homes in dependencies (06249ce, b945983):
  - `icc_profile_is_srgb` delegates to `zenpixels::icc::is_common_srgb`
    (normalized-hash, web-corpus table) — drops the local 22-entry exact-byte
    FNV table; detection is now robust to timestamp/padding-only profile
    variants (strict superset).
  - `cms::synthesize_icc_from_cicp` takes `zencodec::Cicp` and delegates to
    `zenpixels_convert::icc_profiles::synthesize_icc_for_cicp` (bundled full
    H.273 grid, no CMS). sRGB-family CICP now answers `None` (never fabricates
    an sRGB profile, matching the codec-sweep convention; callers already
    treat `None` as no-transform), BT.709-transfer inputs no longer get a
    709→sRGB micro-transform, and assigned-but-exotic code points (e.g.
    DCI-P3) now synthesize instead of silently falling through to
    assumed-sRGB. PQ/HLG still never produce a naive ICC→sRGB transform.
  - JPEG probe orientation parses via `zencodec::helpers::parse_exif_orientation`
    (was a zenjpeg::lossless reach-in + manual `Orientation::from_exif`).
  - Both gain-map RGB→gray collapses (JXL extras, Apple ProRAW) decide via
    `zenpixels_convert::PixelSliceLoadBearingExt::determine_load_bearing`;
    the ProRAW path previously sampled only the first 100 pixels before
    discarding chroma for the whole map.

### Removed
- `cms::CicpValues` — use `zencodec::Cicp` (`PngColorInfo.cicp` changed type
  accordingly; crate is unpublished, no external users) (06249ce).
- `gainmap::params_to_metadata` / `gainmap::metadata_to_params` — identity
  clones since ultrahdr-core 0.5 made `GainMapMetadata` an alias for
  `zencodec::GainMapParams`; use the params directly (cc40a83).
- Dead `decode::avif_gain_map_to_params` — unused since zenavif started
  attaching `zencodec::gainmap::GainMapSource` with parsed params (cc40a83).

### Fixed
- `tests/metadata_conformance.rs`: bind the parsed `Exif` before calling
  `copyright()`, which now returns a borrowing `Cow` in zencodec 0.1.21 (was a
  borrow-after-move, E0515).
- **ultrahdr-core 0.5 drift across the `jpeg-ultrahdr` / `raw-decode-gainmap` /
  `avif-encode` feature-gated targets** — these had stopped compiling entirely
  (default-feature CI never builds them): flat `gain_map_max`/`gain_map_min`/
  `gamma`/offset field literals and `GainMapMetadata::new()` against the
  channels-based `#[non_exhaustive]` `zencodec::GainMapParams`;
  `serialize_iso21496` → `serialize_iso21496_fmt(.., Iso21496Format::JxlJhgm)`;
  `UhdrRawImage::from_data` → `ultrahdr_core::pixel_buffer_from_vec`;
  `apply_gainmap` returning a `PixelBuffer` (was `.data`);
  `zenjxl::container::is_container` → `zenjxl::is_container`; dyn decoder
  `decode_full_frame()` → `decode()`; zenwebp configs under
  `zenwebp::zencodec::` (cc40a83).

### RAW gain-map control propagation (unreleased)

- Forward retained Pulse and decode limits to embedded JPEG gain-map decoding,
  and return nested failures rather than treating them as absent gain maps
  (`42342308`). Full codec-profile compilation/strict Clippy and a real JPEG
  timeout/limit/malformed-input control pass; complete Apple DNG coverage remains separate.
