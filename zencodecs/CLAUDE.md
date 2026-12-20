# zencodecs

Unified image codec abstraction over zenjpeg, zenwebp, zengif, zenavif, png, and ravif.
Optional color management via lcms (pure-Rust Little CMS).

See `/home/lilith/work/codec-design/README.md` for API design guidelines.
See `/home/lilith/work/zendiff/API_COMPARISON.md` for per-codec convergence status.

## Known Bugs

- Fixed Zenpixels 0.6 media profile compilation. Factory registrations use
  the advanced zencodec imports. The video repacker adopts accounted storage
  as `PlaneBuf`, using the declared plane format and tightly packed rows.
  Capture and encode share the same 4:2:0 layout settings.

- TIFF corpus roundtrip can fail while converting decoded pixels to RGBA8
  (`UnsupportedRoute` from `zenpixels-convert`). Reproduced on the baseline
  and with the media compile fix. The TIFF conformance decode gate passed.

- Fixed during native row qualification (2026-10-29): `TranscodeSink` converted
  declaration and row-delivery encoder errors to strings, losing native typed
  timeout causes. Both hooks now propagate the existing boxed error. JPEG/PNG
  failing-first and completion controls plus unchanged row tests pass; buffered
  codecs may observe the stop only at finalization. Scope and receipts:
  `benchmarks/row_consumers_2026-10-29.md` in the workspace root.

(none currently — cleared 2026-07-05, one bugfix wave:
- Custom-format registry gating fixed both directions: `decode.rs`'s
  `resolve_format` bypassed `AllowedFormats` entirely for
  `ImageFormat::Custom` (fail-open — even `none()` let RAW/DNG/PDF
  through), while `info.rs`'s registry check fell through `FormatSet`'s
  inability to represent `Custom` at all (fail-closed — even `all()`
  rejected them). Both now gate through a new name-keyed
  `AllowedFormats::custom_decode` side-set (a4000797).
- `transcode_to_quality`'s coefficient-domain fast paths
  (`recompress_jpeg_to_jpeg`/`_to_jxl`, `reconstruct_jpeg_from_jxl`)
  bypassed the registry entirely (no `DecodeRequest`/`EncodeRequest` in
  the loop to enforce it for free) — now checked explicitly (b922108b).
- `estimate_decode`'s PDF arm keyed on the unreachable bare
  `ImageFormat::Pdf` variant instead of `Custom(def) if def.name ==
  "pdf"` — was silent dead code, always fell through to `unknown()`
  (3335303a).
- `CodecPolicy`'s derived `Default` disagreed with `new()` on
  `fallback_on_error` (`false` vs `true`) — every `CodecPolicy::default()`
  call site (4 in zenpipe's own `src/`, 1 in the fuzz target) silently
  got fallback-on-error disabled (61f3548d).
- `select_format_from_intent`'s registry-disabled `Specific` format
  returned `UnsupportedFormat` instead of `DisabledFormat`, contradicting
  both its own doc comments and decode.rs/info.rs's convention
  (faf1a6ca).
- zencodecs-cli's `probe` JSON hand-rolled `{:?}`-formatted `ImageFormat`
  into a string field — produces invalid JSON for any `Custom` format
  (embeds unescaped quotes from the Debug output); now uses the format's
  stable `.definition().name` (608f2446).
- `docs/public-api/zencodecs.txt` had drifted (depthmap/exif modules
  removed 2026-06-25, `Limits` aliased to `zencodec::ResourceLimits`,
  neither ever regenerated) because the `ZEN_API_DOC=check` gate was
  never wired into CI — regenerated + gate added (ad2ab9e1).
- The zengif dependency (Pattern-B `At<zencodec::CodecError>` error
  boundary + `zencodec` promoted from optional feature to required dep,
  imazen/zengif#13) broke every zengif Cargo.toml declaration
  requesting the now-nonexistent `zencodec` feature — fixed + zengif/
  zencodec git-patched at the workspace root for the "bare clone"
  resolution path (d8610292).

Deferred (not a bug, scope decision): the pre-publish API-shape batch
(`EncodeRequest` lifetime removal, `#[non_exhaustive]` markers,
`SelectionRequest` builder, `AnyEncoder` fold) — tracked separately, not
correctness-blocking.)

## Purpose

A codec dispatch layer for image proxies, CLI tools, and batch processors that handle
multiple formats. Provides:

- **Format detection** and codec dispatch
- **Typed pixel buffers** via `ImgVec<Rgb<u8>>`, `ImgVec<Rgba<u8>>`, etc. (rgb + imgref crates)
- **Runtime codec registry** — callers control which codecs are available at runtime
- **Color management** via lcms (feature-gated)
- **Streaming decode/encode** — delegates to codec when supported, buffers when not
- **Animation** — frame iteration for animated formats (GIF, animated WebP)
- **Auto-selection** — pick optimal encoder based on image stats and allowed formats
- **Re-export of codec configs** — callers can use format-specific config types for
  fine-grained control, feature-gated behind each codec's feature

Does NOT do resizing, compositing, or image processing — that's `zenimage`.

## Design Rules

**No backwards compatibility required** — we have no external users. Just bump the 0.x major version for breaking changes. No deprecation shims or legacy aliases — delete old APIs. Prefer one obvious way to do things — no duplicate entry points. Minimize API surface for forwards compatibility. Avoid free functions — use methods on types instead.

**Builder convention**: `with_` prefix for consuming builder setters, bare-name for getters.

**Project standards**: `#![forbid(unsafe_code)]` with default features. no_std+alloc (minimum: wasm32). CI with codecov. README with badges and usage examples. As of Rust 1.92, almost everything is in `core::` (including `Error`) — don't assume `std` is needed. Use `wasmtimer` crate for timing on wasm. Fuzz targets required (decode, roundtrip, limits, streaming). Codecs must be safe for malicious input on real-time image proxies — no amplification, bound memory/CPU, periodic DoS/security audits.

## Architecture

```
zencodecs/
├── src/
│   ├── lib.rs            # Public API, re-exports
│   ├── codec_id.rs       # CodecId — identifies specific codec implementations
│   ├── color.rs          # ICC profile classification, sRGB detection (hash-based)
│   ├── format_set.rs     # FormatSet — bitflag set of ImageFormat values
│   ├── quality.rs        # QualityIntent, QualityProfile, provisional DPR adjustment (codec-owned calibration)
│   ├── policy.rs         # CodecPolicy — per-request killbits/allowlist/preferences
│   ├── select.rs         # Format auto-selection engine (ImageFacts + preferences)
│   ├── trace.rs          # SelectionTrace — audit trail for decisions
│   ├── dyn_dispatch.rs   # Dynamic dispatch via zencodec dyn traits
│   ├── dispatch.rs       # Encoder closure dispatch (BuiltEncoder pattern)
│   ├── error.rs          # CodecError (unified error type)
│   ├── pixel.rs          # Pixel type re-exports (rgb + imgref)
│   ├── config.rs         # CodecConfig struct, format-specific config re-exports
│   ├── limits.rs         # Limits, Stop
│   ├── info.rs           # ImageInfo, probe functions
│   ├── registry.rs       # CodecRegistry — runtime enable/disable + capability queries
│   ├── decode.rs         # DecodeRequest (one-shot, push, animation, gain map, depth map)
│   ├── encode.rs         # EncodeRequest (one-shot, animation, quality profiles, gain map)
│   ├── intent.rs         # CodecIntent — parsed user intent for format selection and quality
│   ├── decision.rs       # FormatDecision — resolved output of codec selection
│   ├── transcode.rs      # Transcode API and streaming decode→encode bridge
│   ├── zennode_defs.rs   # QualityIntentNode for pipeline integration (feature: zennode)
│   ├── gainmap.rs        # Format-agnostic gain map types (DecodedGainMap, GainMapSource)
│   └── codecs/
│       ├── mod.rs        # Codec adapter modules
│       ├── jpeg.rs       # zenjpeg adapter
│       ├── webp.rs       # zenwebp adapter
│       ├── gif.rs        # zengif adapter
│       ├── png.rs        # zenpng adapter
│       ├── avif_dec.rs   # zenavif adapter
│       ├── avif_enc.rs   # ravif adapter
│       ├── jxl_dec.rs    # zenjxl decoder adapter
│       ├── jxl_enc.rs    # jxl-encoder adapter
│       ├── heic.rs       # container-stills decode adapter
│       ├── raw.rs        # zenraw RAW/DNG adapter (feature: raw-decode)
│       ├── tiff.rs       # zentiff adapter (feature: tiff)
│       ├── pnm.rs        # zenbitmaps PNM adapter
│       ├── bmp.rs        # zenbitmaps BMP adapter
│       └── farbfeld.rs   # zenbitmaps Farbfeld adapter
├── DESIGN-v2.md          # Full redesign document
├── Cargo.toml
├── CLAUDE.md
├── justfile
└── README.md
```

## Current Implementation (as of 2026-02-07)

### Pixel Handling
- `rgb` and `imgref` are mandatory dependencies (not feature-gated)
- `PixelBuffer` (from zenpixels) is the pixel container type
- `DecodeOutput` contains `pixels: PixelBuffer` + `info: ImageInfo` (no separate width/height/layout)
- Encode uses typed methods: `encode_rgb8(ImgRef<Rgb<u8>>)`, `encode_rgba8(ImgRef<Rgba<u8>>)`

### Codec Configs
- `config.rs` re-exports format-specific config types behind feature gates
- `CodecConfig` struct with `Option<Box<T>>` for each codec's config
- Passed to `EncodeRequest::with_codec_config(&config)`

### Metadata (ICC/EXIF/XMP)
- `ImageInfo` has `icc_profile`, `exif`, `xmp` fields (all `Option<Vec<u8>>`)
- `ImageInfo::metadata()` returns `ImageMetadata` borrowing from the info (for roundtrip convenience)
- `ImageMetadata<'a>` with `icc_profile`, `exif`, `xmp` fields (all `Option<&'a [u8]>`)
- Passed to `EncodeRequest::with_metadata(meta)`; the **retention policy** is set separately via `EncodeRequest::with_metadata_policy(MetadataPolicy)` (default `PreserveExact`) and applied at the codec boundary with `EncodeJob::with_metadata_policy` (zencodec 0.1.21). See the dated section below.
- **Decode extraction**: JPEG (ICC/EXIF/XMP via zenjpeg extras), WebP (ICC/EXIF/XMP via demuxer), PNG (ICC/EXIF/XMP via iTXt), JXL (ICC from codestream, EXIF/XMP from container Exif/xml boxes), AVIF (ICC/EXIF/XMP — the raw EXIF blob round-trips since the zenavif git-main 0.1.7 re-pin, zenpipe#36 gap 4 closed; orientation from irot/imir; CICP primaries/transfer/range from the nclx `colr` box, `matrix_coefficients` reported as coded = BT.601, see `tests/metadata_conformance.rs` `cicp_color`), GIF (none)
- **Encode embedding**: JPEG (ICC/EXIF/XMP), WebP (ICC/EXIF/XMP via mux), PNG (ICC/EXIF/XMP via iTXt), JXL (ICC/EXIF/XMP via container boxes), AVIF (ICC/EXIF/XMP; orientation via irot/imir; `Metadata::cicp` → nclx `colr` through `zencodec::resolve_color_emit`), GIF (none)
- **Orientation field**: `EncodeRequest` defaults to `EncodeOrientation::Bake` (applies non-identity `Metadata::orientation` to pixels and writes orientation 1 via `src/orient_fit.rs` for universal reader compatibility, imazen/zencodec#132). Callers that want zero-materialization streaming when the target carrier honors EXIF/container orientation opt into `EncodeOrientation::PreserveStored` (`EncodeRequest::with_orientation_mode`).
- **Custom format gating & encoding**: `AllowedFormats` gates custom decoders and encoders symmetrically (`with_registered_custom_decode` / `with_registered_custom_encode`), and `EncodeRequest::with_custom_encoder` accepts any `CustomEncoderConfig` (one-shot or streaming, `no_std`-compatible).
- **Module layout & media streaming**: `engine/` (`mod.rs`, `types.rs`, `ops.rs`, `transcode.rs`, `helpers.rs`, `tests.rs`) and `media/pump/` (`mod.rs`, `driver.rs`, `poster.rs`, `video_encode.rs`, including O(1)-frame `encode_frame_stream_to_video`).

### zencodec 0.1.21 adoption + lossless JPEG↔JXL transcode (2026-06-08)

Caught the dispatch layer up to zencodec 0.1.21 and wired the special-case JPEG/JXL
transcode APIs.

**Metadata retention** (replaces the now-deprecated `EncodeJob::with_metadata`):
- `EncodeRequest::with_metadata_policy(MetadataPolicy)` + `TranscodeOptions::metadata_policy`.
  Default `MetadataPolicy::PreserveExact` (verbatim + EXIF-orientation-tag reconciliation, the
  double-rotation guard — a behavior-preserving migration). Web-publishing callers set
  `MetadataPolicy::Web` (strips GPS/camera/timestamps/XMP, keeps orientation/rights/color).
- Dispatch (`dispatch.rs`, `dyn_dispatch.rs`) now calls `job.with_metadata_policy(meta, policy)`;
  the 4 deprecation warnings are gone. `MetadataPolicy` re-exported at the crate root.

**Color emission**: `EncodeRequest::with_color_emit_policy(ColorEmitPolicy)` merges into
`EncodePolicy.color`; codecs resolve it via `EncodePolicy::resolve_color` + `resolve_color_emit`.
`ColorEmitPolicy` re-exported.

**Special-case transcode APIs** (`transcode.rs`):
- `transcode_to_quality(data, target, target_zq, ..)` — quality-targeted, coefficient-domain:
  JPEG→JPEG via `zenjpeg::recompress`; JPEG→JXL lossy via `zenjxl::jpeg_lossy` (feature
  `transcode-iqa`, zensim Profile-A scorer). Other pairs → `UnsupportedOperation`.
- `transcode_jpeg_to_jxl_lossless(jpeg, effort)` — byte-exact JPEG→JXL (JBRD / brunsli-parity)
  via `zenjxl::LosslessConfig::encode_jpeg_transcode`. Feature `jpeg-jxl-transcode`.
- `reconstruct_jpeg_from_jxl(jxl)` — the inverse, JXL→JPEG, via `zenjxl_decoder::reconstruct_jpeg`.
  Feature `jxl-jpeg-reconstruct` (decode-side only; needs neither zenjpeg nor the JXL encoder).
- New dep: `zenjxl-decoder` (optional, `jpeg` feature for the JBRD box); patched to the local
  0.3.8 at the zenpipe workspace root.

**Verified**: `metadata_conformance` orientation assertions pass against committed `zenpng`/`zenavif`/`zenjpeg`/`zenwebp`/`zenjxl` main (the earlier uncommitted `zenpng` decode-orientation drift noted in zenpipe#36 is resolved).

### Pixel Conversions
- `PixelBuffer` provides pixel format conversion, byte access, and dimension accessors via zenpixels

### v2 Additions (2026-03-16)
- **CodecId**: identifies specific codec implementations for policy targeting
- **FormatSet**: public bitflag set of formats (web_safe, modern_web, custom)
- **QualityIntent + QualityProfile**: named quality presets using codec-owned `Fidelity::codec_quality` calibration (`FormatDecision::effective_quality()` / `effective_effort()`; legacy 8-anchor per-codec tables deleted), plus provisional `adjust_quality_for_dpr` pending CVVDP/zensim calibration (#29, #30, #31)
- **CodecPolicy**: per-request killbits, allowlist, preference ordering, format restrictions, composable via merge()
- **SelectionTrace**: audit trail for format/encoder/decoder selection decisions
- **Format auto-selection engine**: imageflow-derived preference hierarchy (JXL > AVIF > JPEG > WebP > PNG with scenario-specific reordering)
- **DecodeRequest::push_decode(sink)**: zero-copy streaming decode via DecodeRowSink
- **DecodeRequest::animation_frame_decoder()**: animation decode via DynAnimationFrameDecoder ('static, data copied)
- **DecodeRequest::probe()**: header-only metadata extraction
- **EncodeRequest::animation_frame_encoder(w, h)**: animation encode via DynAnimationFrameEncoder (GIF, WebP, PNG)
- **EncodeRequest::with_quality_profile()**: named quality presets instead of raw float
- **EncodeRequest::with_dpr()**: device pixel ratio quality adjustment
- **EncodeRequest::with_policy()**: per-request codec/format filtering
- **EncodeRequest::with_image_facts()**: source image properties for auto-selection
- **EncodeRequest::quality_intent()**: accessor for resolved per-codec quality values
- **CodecRegistry capability queries**: streaming_decode_available, animation_decode/encode_available
- Re-exports: DynAnimationFrameDecoder, DynAnimationFrameEncoder, DynStreamingDecoder, DecodeRowSink, OutputInfo, OwnedAnimationFrame, AnimationFrame

### Gain Map Support (2026-03-18, simplified 2026-03-22)
- **gainmap.rs**: Format-agnostic gain map types (ISO 21496-1)
- **DecodedGainMap**: Thin result struct — `gain_map: GainMap` (ultrahdr-core type) + `metadata: GainMapMetadata` + direction flag (base_is_hdr) + source format
  - `params()`: Convert linear-domain metadata to log2-domain `GainMapParams`
  - `to_gain_map_info()`: Build `GainMapInfo` for zencodec trait layer
  - No reconstruction methods — callers use `ultrahdr_core::apply_gainmap()` directly (LUT-optimized, streaming)
- **GainMapSource**: Pre-computed gain map for encode passthrough
- **params_to_metadata() / metadata_to_params()**: Convert between log2 (GainMapParams) and linear (GainMapMetadata) domains
- **DecodeRequest::decode_gain_map()**: Decode + extract gain map in one call
  - JPEG: UltraHDR XMP + MPF, with Apple MPF fallback for AMPF (iPhone 17 Pro)
  - AVIF: tmap gain map from AV1 auxiliary image
  - JXL: jhgm gain map from JXL codestream
  - DNG/RAW: ISO 21496-1 gain map from embedded preview JPEG's MPF (Apple ProRAW)
  - AMPF: Detected as JPEG, gain map extracted via Apple MPF fallback path
- **EncodeRequest::with_gain_map()**: Builder method to attach gain map source
  - Actual embedding during encode not yet wired (builder only)
- Feature-gated: `jpeg-ultrahdr` (JPEG/AVIF/JXL), `raw-decode-gainmap` (DNG/AMPF)
- 14 unit tests + 7 integration tests + 2 doc-tests + 3 RAW gain map tests

### Depth Map Support — REMOVED 2026-06-25
Depth-map support (`depthmap.rs`, `DecodeRequest::decode_depth_map`, the JPEG/HEIC/AVIF
extractors, the `fuzz_depthmap` target) was deleted (−1,978 LOC) — unused by the
transcoding/selection core. The generic `SupplementSet::DEPTH_MAP` transcode-inventory bit
is retained (it references no depth types). See CHANGELOG.

### RAW/DNG Support (2026-03-18)
- **Feature-gated**: `raw-decode`, `raw-decode-exif`, `raw-decode-xmp` (not in default features — rawloader is LGPL)
- **codecs/raw.rs**: zenraw adapter (decode, probe, preview extraction, metadata)
- **Format detection**: `detect_format()` augmented to check `zenraw::is_raw_file()` after common registry
- **ImageFormat::Custom**: RAW/DNG use `ImageFormat::Custom(&DNG_FORMAT)` / `Custom(&RAW_FORMAT)` — matched via `def.name == "dng" || "raw"` in dispatch
- **CodecId::ZenrawDecode**: New decoder ID for RAW/DNG
- **CodecConfig::raw_decoder**: Optional `Box<RawDecodeConfig>` for demosaic method, gamma, crop, orientation
- **config::raw module**: Re-exports `RawDecodeConfig`, `DemosaicMethod`
- **DecodeRequest::extract_raw_preview()**: Extract embedded JPEG preview from DNG/RAW (feature: raw-decode-exif)
- **DecodeRequest::read_raw_metadata()**: Read structured EXIF+DNG metadata via zenraw's kamadak-exif (feature: raw-decode-exif)
- **DNG/EXIF extraction** (`exif::from_raw_metadata`, the `ExifData` struct, and the
  hand-rolled IFD/DNG-tag parser): **removed 2026-06-25** (see CHANGELOG). `read_raw_metadata`
  above still returns zenraw's native `zenraw::exif::ExifMetadata`; rich EXIF field
  extraction now belongs to `zencodec::exif`.
- Wired into: decode dispatch, info probe, dyn_dispatch (push_decode, animation_frame_decoder), codec_id mapping
- Re-exports: `RawDecodeConfig`, `RawDecoderConfig` from lib.rs
- 4 new DNG EXIF tests (dng_version, unique_camera_model, color_matrix+white_balance, as_shot_white_xy)

### v3 zenpipe-facing API (2026-03-24)
- **Top-level `probe(data, registry)`**: Convenience wrapper for format detection + header parse
- **Top-level `push_decode(data, sink, registry)`**: Primary streaming decode entry point
- **Top-level `streaming_encoder(format, decision, w, h, metadata, registry)`**: Primary streaming encode entry point
- **Top-level `decode_full_frame(data, registry)`**: Convenience for full materialization decode
- **Top-level `decode_gain_map(data, registry)`**: Convenience for decode + gain map extraction
- **Top-level `transcode(data, decision, opts, registry)`**: Convenience for decode→encode
- **`ImageFacts::from_image_info(info)`**: Build facts from probe result for format selection
- **`select_format_from_intent(intent, facts, registry, policy)`**: The oracle — resolves CodecIntent + ImageFacts into FormatDecision
- **`FormatDecision` quality accessors**: `effective_quality()`, `effective_effort()` (codec-agnostic; legacy per-codec 8-anchor table getters deleted in #29)
- **`FormatDecision` constructors**: `Default`, `for_format(fmt)`, `for_format_quality(fmt, q)`
- **`QualityIntentNode`** (feature `zennode`): Node with `to_codec_intent()` for pipeline integration
- **`StreamingEncoder`**: Contains `Box<dyn DynEncoder>` + supported pixel descriptors + format
- All 8 APIs zenpipe needs are confirmed present and tested

### ICC Profile Classification (2026-03-28)
- **color.rs**: Hash-based sRGB ICC profile detection
- **`icc_profile_is_srgb(bytes)`**: FNV-1a 64-bit hash lookup against 22 known sRGB profiles (~100ns)
  - Covers: ICC official (sRGB2014, v4, v5), HP/Lino, Google Android, Facebook, lcms, Ghostscript/Artifex, Kodak, libjxl Compact-ICC
  - Returns `false` for unrecognized profiles (conservative — no false positives)
  - Hash table is sorted with compile-time ordering assertion, uses binary search
- **`SourceColorExt` trait**: Extension trait on `SourceColor` (from zencodec)
  - `is_srgb()`: Tiered detection — CICP check (exact) → ICC hash (fast) → no metadata assumes sRGB
- Re-exports: `SourceColor`, `SourceColorExt`, `icc_profile_is_srgb` from crate root
- 37 tests against real ICC profile files from skcms and Compact-ICC-Profiles

### What's NOT implemented yet
- Pull-based streaming decode for JPEG/PNG (their StreamDec borrows input data so can't be 'static; use push_decode instead). GIF/AVIF streaming decode works via build_streaming_decoder().
- Color management transforms (moxcms) — sRGB detection is done, CMS transforms are not
- Fallback chains (structural pieces ready, needs multi-decoder-per-format registry)
- Registry v2 entries with factories (deferred — current match-based dispatch works)
- Gain map encode embedding (with_gain_map builder exists but doesn't wire to actual encode yet)
- JPEG GDepth XMP depth extraction (requires XMP parsing in zenjpeg)
- JPEG Android DDF depth extraction (requires container directory parsing)
- Auxiliary depth image extraction (requires decoder aux-id support)

## Public API Spec (Design Intent)

### Runtime Codec Registry

Compile-time features control which codecs are *available*. The registry controls
which are *enabled* for a given operation. This lets image proxies restrict codecs
per-request (e.g., disable AVIF for clients that don't support it).

```rust
#[derive(Clone, Debug)]
pub struct CodecRegistry {
    // Bitflags or small vec of enabled formats
    decode_enabled: FormatSet,
    encode_enabled: FormatSet,
}

impl CodecRegistry {
    /// All compiled-in codecs enabled.
    pub fn all() -> Self;

    /// Nothing enabled — caller must opt in.
    pub fn none() -> Self;

    pub fn with_decode(self, format: ImageFormat, enabled: bool) -> Self;
    pub fn with_encode(self, format: ImageFormat, enabled: bool) -> Self;

    /// Is this format available (compiled in) AND enabled?
    pub fn can_decode(&self, format: ImageFormat) -> bool;
    pub fn can_encode(&self, format: ImageFormat) -> bool;

    /// Formats that are both compiled in and enabled.
    pub fn decodable_formats(&self) -> impl Iterator<Item = ImageFormat>;
    pub fn encodable_formats(&self) -> impl Iterator<Item = ImageFormat>;
}

impl Default for CodecRegistry {
    fn default() -> Self { Self::all() }
}
```

Requests accept an optional registry. When omitted, all compiled-in codecs are used.

### Format Detection

```rust
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImageFormat {
    Jpeg,
    WebP,
    Gif,
    Png,
    Avif,
}

impl ImageFormat {
    /// Detect format from magic bytes. Returns None if unrecognized.
    pub fn detect(data: &[u8]) -> Option<Self>;

    /// Detect format from file extension (case-insensitive).
    pub fn from_extension(ext: &str) -> Option<Self>;

    /// MIME type string.
    pub fn mime_type(&self) -> &'static str;

    /// Common file extensions.
    pub fn extensions(&self) -> &'static [&'static str];

    /// Whether this format supports lossy encoding.
    pub fn supports_lossy(&self) -> bool;

    /// Whether this format supports lossless encoding.
    pub fn supports_lossless(&self) -> bool;

    /// Whether this format supports animation.
    pub fn supports_animation(&self) -> bool;

    /// Whether this format supports alpha channel.
    pub fn supports_alpha(&self) -> bool;
}
```

### Probing

```rust
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct ImageInfo {
    pub width: u32,
    pub height: u32,
    pub format: ImageFormat,
    pub has_alpha: bool,
    pub has_animation: bool,
    pub frame_count: Option<u32>,  // None if unknown without full parse
    pub icc_profile: Option<alloc::vec::Vec<u8>>,
}

impl ImageInfo {
    /// Probe image metadata without decoding pixels.
    /// Uses the registry to restrict which formats are attempted.
    pub fn from_bytes(data: &[u8]) -> Result<Self, CodecError>;

    pub fn from_bytes_with_registry(
        data: &[u8],
        registry: &CodecRegistry,
    ) -> Result<Self, CodecError>;
}
```

### Decoding (One-Shot)

**Note: Implemented API differs — no output_layout (decoder returns native format), no color_management yet.**

```rust
pub struct DecodeRequest<'a> {
    data: &'a [u8],
    format: Option<ImageFormat>,   // None = auto-detect
    limits: Option<&'a Limits>,
    stop: Option<&'a dyn Stop>,
    registry: Option<&'a CodecRegistry>,
    // color_management: ColorIntent, // planned
    // Format-specific config overrides (feature-gated)
    #[cfg(feature = "jpeg")]
    jpeg_config: Option<&'a zenjpeg::DecoderConfig>,
    #[cfg(feature = "webp")]
    webp_config: Option<&'a zenwebp::DecodeConfig>,
    // ... etc
}

impl<'a> DecodeRequest<'a> {
    pub fn new(data: &'a [u8]) -> Self;

    pub fn with_format(self, format: ImageFormat) -> Self;
    pub fn with_output_layout(self, layout: PixelLayout) -> Self;
    pub fn with_limits(self, limits: &'a Limits) -> Self;
    pub fn with_stop(self, stop: &'a dyn Stop) -> Self;
    pub fn with_registry(self, registry: &'a CodecRegistry) -> Self;
    pub fn with_color_intent(self, intent: ColorIntent) -> Self;

    /// Use a format-specific decoder config for fine-grained control.
    #[cfg(feature = "jpeg")]
    pub fn with_jpeg_config(self, config: &'a zenjpeg::DecoderConfig) -> Self;
    #[cfg(feature = "webp")]
    pub fn with_webp_config(self, config: &'a zenwebp::DecodeConfig) -> Self;
    // ... etc for each codec

    /// Decode first frame to pixels.
    pub fn decode(self) -> Result<DecodeOutput, CodecError>;

    /// Decode into a pre-allocated buffer.
    pub fn decode_into(self, output: &mut [u8]) -> Result<ImageInfo, CodecError>;

    /// Start streaming decode (for animated or progressive).
    pub fn build(self) -> Result<StreamingDecoder<'a>, CodecError>;
}

pub struct DecodeOutput {
    pub pixels: alloc::vec::Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub layout: PixelLayout,
    pub info: ImageInfo,
}
```

### Streaming Decode

```rust
pub struct StreamingDecoder<'a> {
    // Internal: wraps format-specific decoder or buffers for codecs
    // that don't support streaming
}

impl<'a> StreamingDecoder<'a> {
    /// Image metadata (available after build).
    pub fn info(&self) -> &ImageInfo;

    /// Decode next frame. Returns None when all frames consumed.
    /// For single-frame formats, returns one frame then None.
    pub fn next_frame(&mut self) -> Result<Option<Frame>, CodecError>;
}

pub struct Frame {
    pub pixels: alloc::vec::Vec<u8>,
    pub width: u32,
    pub height: u32,
    pub layout: PixelLayout,
    pub delay_ms: u32,       // 0 for still images
    pub frame_index: u32,
}
```

### Encoding

```rust
pub struct EncodeRequest<'a> {
    format: Option<ImageFormat>,   // None = auto-select
    quality: Option<f32>,          // 0-100, format-mapped
    effort: Option<u32>,           // speed/quality tradeoff
    lossless: bool,
    limits: Option<&'a Limits>,
    stop: Option<&'a dyn Stop>,
    metadata: Option<&'a ImageMetadata<'a>>,
    registry: Option<&'a CodecRegistry>,
    color_management: ColorIntent,
    // Format-specific config overrides (feature-gated)
    #[cfg(feature = "jpeg")]
    jpeg_config: Option<&'a zenjpeg::EncoderConfig>,
    #[cfg(feature = "webp")]
    webp_lossy_config: Option<&'a zenwebp::LossyConfig>,
    #[cfg(feature = "webp")]
    webp_lossless_config: Option<&'a zenwebp::LosslessConfig>,
    // ... etc
}

impl<'a> EncodeRequest<'a> {
    /// Encode to a specific format.
    pub fn new(format: ImageFormat) -> Self;

    /// Auto-select best format based on image stats and allowed encoders.
    /// Uses the registry to determine which formats are candidates.
    pub fn auto() -> Self;

    pub fn with_quality(self, quality: f32) -> Self;
    pub fn with_effort(self, effort: u32) -> Self;
    pub fn with_lossless(self, lossless: bool) -> Self;
    pub fn with_limits(self, limits: &'a Limits) -> Self;
    pub fn with_stop(self, stop: &'a dyn Stop) -> Self;
    pub fn with_metadata(self, meta: &'a ImageMetadata<'a>) -> Self;
    pub fn with_registry(self, registry: &'a CodecRegistry) -> Self;
    pub fn with_color_intent(self, intent: ColorIntent) -> Self;

    /// Format-specific config for fine-grained control.
    #[cfg(feature = "jpeg")]
    pub fn with_jpeg_config(self, config: &'a zenjpeg::EncoderConfig) -> Self;
    #[cfg(feature = "webp")]
    pub fn with_webp_lossy_config(self, config: &'a zenwebp::LossyConfig) -> Self;
    // ... etc

    /// Encode pixels.
    pub fn encode(
        self,
        pixels: &[u8],
        width: u32,
        height: u32,
        layout: PixelLayout,
    ) -> Result<EncodeOutput, CodecError>;

    /// Encode into a pre-allocated buffer.
    pub fn encode_into(
        self,
        pixels: &[u8],
        width: u32,
        height: u32,
        layout: PixelLayout,
        output: &mut alloc::vec::Vec<u8>,
    ) -> Result<EncodeOutput, CodecError>;

    /// Start streaming encode (for animation or row-push).
    pub fn build(self, width: u32, height: u32, layout: PixelLayout)
        -> Result<StreamingEncoder<'a>, CodecError>;
}

pub struct EncodeOutput {
    pub data: alloc::vec::Vec<u8>,
    pub format: ImageFormat,  // Useful when auto-selected
}

pub struct StreamingEncoder<'a> {
    // Wraps format-specific streaming encoder, or buffers internally
    // for codecs that require full image (like WebP)
}

impl<'a> StreamingEncoder<'a> {
    /// Push a frame (for animation encoding).
    pub fn add_frame(&mut self, frame: &Frame) -> Result<(), CodecError>;

    /// Finish and return encoded bytes.
    pub fn finish(self) -> Result<EncodeOutput, CodecError>;

    /// Finish into pre-allocated buffer.
    pub fn finish_into(self, output: &mut alloc::vec::Vec<u8>)
        -> Result<EncodeOutput, CodecError>;
}
```

### Auto-Selection

When `EncodeRequest::auto()` is used, the encoder picks the best format based on:

1. **Registry**: Only formats enabled in the registry are candidates.
2. **Image stats**: Has alpha? → exclude JPEG. Is photographic? → prefer JPEG/WebP/AVIF.
   Is flat color / screenshots? → prefer WebP lossless or PNG.
3. **Lossless flag**: If lossless requested, exclude lossy-only formats.
4. **Quality target**: Some formats are better at low quality (AVIF) vs high (JPEG).

The selection logic should be simple, deterministic, and documented. It is NOT a
quality optimizer — it picks a reasonable default, not the optimal format. Callers
who need optimal selection should use `codec-eval` or their own heuristics.

```rust
// Auto-select: "give me a good lossy encoding"
let output = EncodeRequest::auto()
    .with_quality(80.0)
    .with_registry(&registry)  // only JPEG and WebP allowed
    .encode(&pixels, w, h, PixelLayout::Rgba8)?;
println!("Selected: {:?}", output.format);

// Auto-select with lossless preference
let output = EncodeRequest::auto()
    .with_lossless(true)
    .encode(&pixels, w, h, PixelLayout::Rgba8)?;
```

### Color Management

```rust
/// How to handle ICC profiles during decode/encode.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default)]
pub enum ColorIntent {
    /// Don't touch pixel data. Pass ICC profile through as metadata.
    #[default]
    PreserveBytes,

    /// Convert to sRGB during decode, embed sRGB profile on encode.
    /// Requires the `moxcms` feature.
    #[cfg(feature = "moxcms")]
    ConvertToSrgb,

    /// Convert to a specific ICC profile during decode.
    /// Requires the `moxcms` feature.
    #[cfg(feature = "moxcms")]
    ConvertTo { profile: &'static [u8] }, // TODO: lifetime design
}
```

Color management is opt-in. Default is `PreserveBytes` — pixel bytes are untouched,
ICC profiles are passed through as metadata. When `moxcms` feature is enabled, callers
can request conversion to sRGB or a specific profile.

### Shared Types

```rust
#[non_exhaustive]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PixelLayout {
    Rgb8,
    Rgba8,
    Bgr8,
    Bgra8,
}

#[derive(Clone, Debug, Default)]
pub struct Limits {
    pub max_width: Option<u64>,
    pub max_height: Option<u64>,
    pub max_pixels: Option<u64>,
    pub max_memory_bytes: Option<u64>,
}

#[derive(Clone, Debug, Default)]
pub struct ImageMetadata<'a> {
    pub icc_profile: Option<&'a [u8]>,
    pub exif: Option<&'a [u8]>,
    pub xmp: Option<&'a [u8]>,
}

/// Unified error type.
#[derive(Debug)]
#[non_exhaustive]
pub enum CodecError {
    /// Format not recognized from magic bytes.
    UnrecognizedFormat,
    /// Format recognized but codec not compiled in or not enabled in registry.
    UnsupportedFormat(ImageFormat),
    /// Format doesn't support requested operation.
    UnsupportedOperation { format: ImageFormat, detail: &'static str },
    /// Codec not enabled in the provided registry.
    DisabledFormat(ImageFormat),
    /// Input validation failed.
    InvalidInput(alloc::string::String),
    /// Resource limit exceeded.
    LimitExceeded(alloc::string::String),
    /// Operation cancelled via Stop token.
    Cancelled,
    /// Allocation failure.
    Oom,
    /// No suitable encoder found for auto-selection.
    NoSuitableEncoder,
    /// Color management error.
    #[cfg(feature = "moxcms")]
    ColorManagement(alloc::string::String),
    /// Underlying codec error.
    Codec { format: ImageFormat, source: alloc::boxed::Box<dyn core::error::Error + Send + Sync> },
}
```

### Re-exports (Feature-Gated)

Each codec's public config types are re-exported so callers can use them for
fine-grained control without adding the codec crate as a direct dependency:

```rust
/// Format-specific config types for advanced usage.
/// These are re-exports from the underlying codec crates.
#[cfg(feature = "jpeg")]
pub mod jpeg {
    pub use zenjpeg::{EncoderConfig, DecoderConfig, EncodeRequest, Limits as JpegLimits};
}

#[cfg(feature = "webp")]
pub mod webp {
    pub use zenwebp::{LossyConfig, LosslessConfig, DecodeConfig, PixelLayout as WebpPixelLayout};
}

#[cfg(feature = "gif")]
pub mod gif {
    pub use zengif::{EncoderConfig, EncodeRequest as GifEncodeRequest};
}

#[cfg(feature = "avif-decode")]
pub mod avif {
    pub use zenavif::{DecoderConfig as AvifDecoderConfig};
}

#[cfg(feature = "avif-encode")]
pub mod avif_enc {
    pub use ravif::Encoder as RavifEncoder;
}

#[cfg(feature = "png")]
pub mod png_codec {
    // Relevant png crate types
}
```

## Internal Codec Adapter Pattern

Each `codecs/*.rs` file implements a thin adapter. The adapter is responsible for:

1. **Pixel format conversion**: RGBA8/BGRA8 always works. A=255 on decode for
   alpha-less formats, ignore A on encode.

2. **Quality mapping**: Map 0-100 to codec's native scale. Document the mapping.

3. **Error wrapping**: `CodecError::Codec { format, source }`.

4. **Limits/Stop forwarding**: Pass through to underlying codec.

5. **Streaming**: If codec supports streaming natively, delegate. If not (e.g., WebP
   needs full image), buffer internally in the StreamingEncoder/StreamingDecoder and
   flush on finish. Document which codecs buffer.

6. **Animation**: GIF and animated WebP support frame iteration natively.
   JPEG/PNG/AVIF return a single frame then None.

### Streaming Buffering Policy

| Codec | Decode Streaming | Encode Streaming |
|-------|-----------------|-----------------|
| JPEG (zenjpeg) | Native row-push | Native row-push |
| WebP (zenwebp) | Buffered (needs full data) | Buffered (needs full image) |
| GIF (zengif) | Native frame iteration | Native frame-push |
| PNG (png) | Native row-push | Native row-push |
| AVIF (zenavif) | Buffered | Buffered |

"Buffered" means zencodecs accumulates data/frames internally and dispatches to the
codec's one-shot API when `finish()` is called. This is transparent to the caller.

## Quality Mapping Table

| zencodecs quality | JPEG (zenjpeg) | WebP lossy (zenwebp) | AVIF (ravif) | PNG | GIF |
|-------------------|----------------|----------------------|--------------|-----|-----|
| 0-100 | 0-100 (native) | 0-100 (native) | 0-100 (ravif native) | N/A | N/A |
| lossless=true | Error | WebP lossless | Error (no lossless) | Default | Default |

## Auto-Selection Logic

```
fn select_format(pixels, w, h, layout, quality, lossless, registry) -> ImageFormat:
    if lossless:
        candidates = [WebP, Png].filter(|f| registry.can_encode(f))
        if has_alpha: prefer WebP lossless (better compression)
        else: prefer PNG for screenshots, WebP lossless for photos
        return first available candidate

    candidates = [Jpeg, WebP, Avif, Png].filter(|f| registry.can_encode(f))

    if has_alpha:
        remove Jpeg from candidates
        prefer WebP > Avif > Png

    if is_photographic (high entropy, many colors):
        prefer Avif > WebP > Jpeg (by quality/size)
    else (flat, few colors):
        prefer WebP > Png

    return first match from preference order
```

The `is_photographic` heuristic should be simple — unique color count, edge density,
or similar. Not a full classifier. Document the heuristic precisely.

## Implementation Order

1. **format.rs**: Magic byte detection, format enum — no codec deps
2. **error.rs**: CodecError enum
3. **pixel.rs**: PixelLayout
4. **limits.rs**: Limits, ImageMetadata
5. **registry.rs**: CodecRegistry with compile-time + runtime gating
6. **info.rs**: ImageInfo + probe
7. **decode.rs**: DecodeRequest + DecodeOutput (one-shot first)
8. **encode.rs**: EncodeRequest + EncodeOutput (one-shot first)
9. **codecs/jpeg.rs**: First adapter (zenjpeg closest to target API)
10. **codecs/webp.rs**: Second adapter
11. **codecs/png.rs**: Third adapter
12. **codecs/gif.rs**: Fourth adapter
13. **codecs/avif_dec.rs**: Fifth
14. **codecs/avif_enc.rs**: Sixth
15. **animation.rs**: StreamingDecoder with frame iteration
16. **Streaming encode**: StreamingEncoder with buffering for non-streaming codecs
17. **Auto-selection**: `EncodeRequest::auto()` with simple heuristics
18. **color.rs**: moxcms integration (feature-gated)

## Underlying Codec Status

| Codec | Crate | API Maturity | Streaming | Animation | Notes |
|-------|-------|-------------|-----------|-----------|-------|
| JPEG | zenjpeg | High | Encode: row-push | No | Three-layer, Limits, EncodeStats |
| WebP | zenwebp | High | No (full image) | Encode+Decode | All convergence done 2026-02-06 |
| GIF | zengif | Medium | Encode: frame-push | Yes | EncodeRequest done, modularized |
| PNG | png 0.18 | External | Row-push both | No (APNG?) | Well-maintained |
| AVIF decode | zenavif | Low | No | No | Needs API convergence |
| AVIF encode | ravif 0.13 | External | No | No | Own API, quality mapping needed |

## Fuzzing (2026-03-30)

**9** fuzz targets in `fuzz/` covering all major entry points (was 11 — corrected
2026-08-29):
- `fuzz_probe`, `fuzz_decode`, `fuzz_decode_limits` (HIGH priority)
- `fuzz_gainmap`, `fuzz_push_decode`, `fuzz_animation`, `fuzz_transcode` (MEDIUM)
- `fuzz_roundtrip`, `fuzz_select` (LOW)

`fuzz_exif` and `fuzz_depthmap` are GONE: the hand-rolled exif module (`85ecbb5`)
and depth-map support (`6cfc21b`) were deleted on 2026-06-25 and took their targets
with them. This list, and the `fuzz-ci`/`fuzz-smoke`/`fuzz-deep` justfile recipes,
kept naming them until 2026-08-29 — `cargo fuzz run` on a name with no `[[bin]]`
fails, so those three recipes were unrunnable the whole time.

Uses `cargo-fuzz` + `libfuzzer-sys 0.4`; *fuzzing* needs nightly, but merely
**compiling** the targets does not — `.github/workflows/fuzz.yml` (added 2026-08-29,
`4b82b6dd`) runs `cargo check --all-targets` in this workspace on stable, on every
push and PR, which is what stops the targets bit-rotting between hand-run sessions.
It also replays `fuzz/regression/`'s committed crash seeds via
`zencodecs/tests/fuzz_regression.rs`. Corpus seeded from 1800+ files across sibling
crate corpora + external GitHub repos (dvyukov/go-fuzz-corpus, libjpeg-turbo/fuzz).

Key justfile commands here: `fuzz-seed`, `fuzz-smoke`, `fuzz-deep`, `fuzz-ci`,
`fuzz <target>`. At the repo root: `just fuzz-check` (compile both fuzz workspaces)
and `just fuzz-regression` (replay the seeds) — both are in `just ci`.

**This workspace does not resolve from a bare clone.** It path-patches five sibling
checkouts (`../../../{zenavif,zenbitmaps,zenjpeg,zenanalyze,ultrahdr}`) plus
`codec-corpus/crate`; the CI job clones exactly those six next to the repo.

### DoS fixes (2026-03-30)
- **Fixed**: Integer overflow in JPEG UltraHDR allocation (`codecs/jpeg.rs:190`) — added `checked_mul` + limits enforcement
- **Fixed**: Integer overflow in depth map resize (`depthmap.rs:521`) — added overflow guard with 64MP cap
- **Fixed**: EXIF parser uncapped Vec allocation (`exif.rs:573,612`) — capped `with_capacity` to MAX_VEC_PREALLOC=1024
- **Added**: `Limits::for_fuzz()` and `Limits::for_proxy()` — safe default constructors

### Fuzz run results (2026-03-30, initial 60s runs)

7 findings across 5 targets (3 unique bugs, all in downstream codec crates).
Crash artifacts in `fuzz/artifacts/` (gitignored, not committed).
See private notes for details — do not commit vulnerability specifics.

**Clean targets (no findings in 60s):** fuzz_exif, fuzz_decode_limits, fuzz_select, fuzz_transcode, fuzz_roundtrip.

## Known Issues

(none currently — avif-encode and jxl-encode both compile as of 2026-04-15)

## User Feedback Log

See [FEEDBACK.md](FEEDBACK.md) if it exists.

## Checked-transcode qualification (2026-10-25)

`checked-transcode` couples controlled JPEG interpretation, retained
`zenpixels_convert::OutputPlan`, metadata treatment and a prepared encoder job
under one shared policy question. Qualified destinations are JPEG and PNG.
See `../docs/checked-transcode.md` for limits and `just checked-transcode-check`
for native pixel/metadata, file/range, refusal and cleanup controls.

Known gaps: native codec/CMS workspace and encoded staging have no qualified
upper bounds. Physical resolution is reported on decode but has no shared
encode carrier: the checked route now refuses lost required DPI before returning
output. This was reproduced as false success with an asymmetric JFIF fixture.
Whole-source JPEG, opaque-container discovery and HDR/sequence restrictions
remain explicit; the new operation does not imply native incremental parsing.

The coordinated core pin moves rich metadata services to `zenmeta`. Existing
metadata scrub and gain-map calls use that owner. WebP/GIF/JXL/AVIF adapter pins
include the shared rational-timing signature; the AVIF wrapper moves without
changing `rav1d-safe dfd01e32`. `just check-pins` checks every standalone graph.

CI qualification found additional generic `V::<T>` SIMD constructor aliases in
zenfilters' NEON/WASM helper functions. They also require the explicit-token
method names; `just checked-transcode-arm-clippy` checks those compiled paths.


## Known Bugs: retained input observation (2026-10-28, fixed in review)

The publication proposal initially recorded source length only through len or
len_hint. A driver may already know EOF from a short positional read or a zero
async read and answer the native decoder without another source call. The
observer then falsely refused three existing PNG preservation/density controls.
It now retains that already observed EOF, with a focused no-extra-read control;
nonzero async short reads remain incomplete. All original native assertions
remain, and the isolated 12-unit/35-native qualification passes at 2a78941f.

## Known Bugs: publication browser bootstrap (2026-10-28, source repair pending run)

The frozen final runner omitted the guide's locked shiki dependency and installed
Playwright without its matching Chromium. Core guide controls stopped before
source/browser assertions; the demo had 48 launch failures plus one inherited
skip. These are bootstrap failures, not product assertion results. The proposed
runner now uses the guide's committed npm lock, the same complete Playwright
version for both profiles, and an explicit matching Chromium install. Existing
assertions and skips stay intact; the repair has only shell-syntax validation.

## Fixed: AVIF auxiliary gain-map deadline (2026-10-29)

The precomputed gain-map path replaced the caller's operation control with
Unstoppable while encoding its grayscale or RGB auxiliary image. It now lends
the retained SharedPulse through the native API's StopToken. A native regression
uses invalid base storage to distinguish an auxiliary timeout from cancellation
only after auxiliary work: the old path reached base adaptation, while both
repaired branches retain the original TimedOut cause. This does not add native
progress reporting to the Stop-only low-level encoder. See
`../benchmarks/avif_auxiliary_pulse_2026-10-29.md` and `just avif-gainmap-pulse-check`.

## Known Bugs: strict color-fit native handoff (2026-10-29, fixed)

ARM CI exposed a second admission of pipeline strict color fit by the native
checked setter, making lossless sRGB-to-PNM refuse. Fitted one-shot/streaming
paths now clear only the already-enforced strict field; native emission
requirements remain checked, and unfitted retained jobs keep the full policy.
All original color-fit assertions and new row/emission controls pass. Evidence:
`../benchmarks/strict_color_fit_2026-10-29.md`.
