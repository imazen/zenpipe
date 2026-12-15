# Proposal: Sequence & Animated Transcode API for `zencodecs::transcode()`

Tracks: `imazen/zenpipe#111`
Status: **Decision recorded 2026-12-15.** The default is
`AnimationPolicy::Preserve` on `transcode()`. It streams displayed frames with
exact durations and play counts, returns a typed refusal when it cannot
preserve an animation, and retains explicit `Refuse` and `FirstFrame` policies.
See the [animation section](../README.md#animation) for the supported routes
and the behavior of other entry points.

The rest of this document records the original proposal and the behavior
introduced by PR #144.

## Current Behavior (Stop-Gap Landed)

`zencodecs::transcode()` is still-only today, and no longer drops frames or pages silently:

- **`AnimationPolicy::Refuse` (default)** rejects every non-`Single` `zencodec::ImageSequence`
  — `Animation`, `Multi` (multi-page TIFF, PDF, HEIF collections), and any future
  `#[non_exhaustive]` variant — with `CodecError::UnsupportedOperation`, checked at both probe
  and post-decode time.
- **`AnimationPolicy::FirstFrame`** explicitly opts into transcoding frame 0 / the primary image,
  and populates **`TranscodeOutput::source_sequence: zencodec::ImageSequence`** with the source
  sequence kind and known count (`Option<u32>`, never fabricated when unknown).
- Container **`Supplements`** (gain maps, thumbnails, pyramids, depth maps, mattes) remain
  orthogonal to `ImageSequence` and are governed by `TranscodeOptions::supplements`, never
  counted as frames or pages.

## `zencodec::ImageSequence` Taxonomy

`zencodec::ImageSequence` (`#[non_exhaustive]`) distinguishes three sequence kinds:

| Variant | Meaning | Appropriate decoder |
| --- | --- | --- |
| `Single` | One primary image (may carry `Supplements`). | `Decode` |
| `Animation { frame_count, loop_count, random_access }` | Temporal frames on one canvas with `FrameDuration`s and disposal/compositing. `frame_count` may be `None` (e.g. GIF). | `AnimationFrameDecoder` |
| `Multi { image_count, random_access }` | Independent images that may differ in size, pixel format, color space, or metadata (TIFF IFDs, PDF pages, ICO, HEIF collections). `image_count` may be `None`. | Future collection / multi-page API (`ImageId`) — **never** `AnimationFrameDecoder` |

## Proposed Policy Surface (Names Subject to Review)

Replace or evolve `AnimationPolicy` into a sequence-aware policy (`SequencePolicy` or expanded
`AnimationPolicy`) whose variants align directly with `ImageSequence`:

1. **`RequireSingle` (candidate safe default — matches current `Refuse`):**
   - Accepts `ImageSequence::Single` only.
   - Refuses `Animation`, `Multi`, and unknown future variants without inventing counts.
2. **`Primary` (explicit lossy still extraction — matches current `FirstFrame`):**
   - `Single` -> the image; `Animation` -> first displayed composited frame; `Multi` -> primary image.
   - Always reports `TranscodeOutput::source_sequence` (kind + `Option<u32>` count) so callers can
     detect dropped frames/pages.
3. **`PreserveAnimation` (applies to `ImageSequence::Animation` only):**
   - Streams displayed frames through `animation_frame_decoder` -> `animation_frame_encoder`,
     preserving exact rational `FrameDuration`s (no millisecond truncation), `loop_count`, and alpha.
   - Enforces `Limits::max_frames` lazily (does not require `frame_count` up front).
   - Refuses `Multi` (pages are never reinterpreted as animation frames).
   - Refuses still-only targets (e.g. JPEG, BMP) rather than silently flattening.
4. **`Frame(u32)` (n-th displayed frame of an `Animation`):**
   - Refuses `Multi` (flat indices cannot address TIFF SubIFDs, shared children, or raw layers;
     multi-image selection belongs to the collection API's `ImageId` / `Composition`).
   - When `frame_count` is `None`, discovers out-of-range `n` by decoding up to `n` and reports
     both `n` and the frame count found.

## Decisions Needed Before Implementation

1. **Entry point shape:**
   - **Option A (Recommended):** Keep `transcode()` still-only and refusing non-`Single` by default,
     and add a dedicated `transcode_animation()` (or `TranscodeAnimationRequest`) that returns
     animation-specific output metadata (frames encoded, loop count, timing fidelity).
   - **Option B:** Grow `transcode()` itself with `PreserveAnimation` / `Frame(u32)` on
     `TranscodeOptions`. Keeps one entry point, but mixes still-only options (`matte`, gain-map
     passthrough, `TranscodeOutput`) with streaming animation concerns.
2. **Default policy:**
   - **Option A (Recommended):** Keep refusing non-`Single` by default (`RequireSingle` / `Refuse`)
     so callers never drop frames or pages by accident.
   - **Option B:** Default to `Primary` with mandatory loss reporting on `TranscodeOutput`.
3. **One-frame animation containers:**
   - E.g. a 1-frame GIF or animated-WebP container whose decoder knows frame 2 does not exist.
   - Should `RequireSingle` treat a known 1-frame animation (`frame_count == Some(1)`) as `Single`,
     or refuse strictly by variant kind? (Note: `zenwebp` encodes a 1-frame animation as a still.)
4. **Alignment across other entry points:**
   - `transcode_to_quality()`: enforce the same sequence policy before the one-shot picker lands
     (its JPEG/JXL coefficient-domain paths are inherently single-image).
   - `ImageJob`: currently keeps all frames for `Animation -> animated target`, takes frame 0 for
     static targets, and surfaces only `DecodeInfo::has_animation` (no sequence kind or emitted
     frame count). Align `DecodeInfo` to carry `ImageSequence` and encoded frame count.

## Required Test Controls When Animated Transcode Lands

- **Animations:** GIF, WebP, and APNG, including a 1-frame animation and a GIF whose count is
  `None` at probe time. Assert exact frame counts, exact `FrameDuration`s, `loop_count`, and alpha.
- **`Multi` sources:** Multi-page TIFF and PDF must never enter the animation path and must be
  refused by `PreserveAnimation` and `Frame(n)`.
- **`Supplements`:** Gain maps, thumbnails, and pyramids must not count as frames or pages.
- **JXL:** Layered / hidden frames must be excluded from displayed frame count; only composited
  displayed frames are encoded.
- **Targets:** Both still targets (refused under `PreserveAnimation`, never silently flattened) and
  animated targets for every source class above.
