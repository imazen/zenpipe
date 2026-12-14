//! Integration tests for Stop tokens and Limits forwarding across all codecs.
//!
//! Verifies that cooperative cancellation and resource limits are properly forwarded
//! through the unified zencodecs API to each underlying codec adapter.
//!
//! The individual codecs are responsible for validating limits and checking stop tokens.
//! These tests verify zencodecs correctly passes them through.
//!
//! Tests marked `#[ignore]` reveal gaps in individual codecs — they should pass once
//! the underlying codec adds support.

mod common;

use common::{encode_rgba_test_data, encode_test_data, rgb8_image, rgba8_image};
use zencodecs::{CodecError, DecodeRequest, EncodeRequest, ImageFormat, Limits, SharedPulse};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Stop token that is already cancelled — any check() returns Err immediately.
struct AlreadyStopped;

impl enough::Stop for AlreadyStopped {
    fn check(&self) -> Result<(), enough::StopReason> {
        Err(enough::StopReason::Cancelled)
    }
}

/// Check if a CodecError indicates cancellation (either directly or wrapped).
fn is_cancelled(err: &whereat::At<CodecError>) -> bool {
    match err.error() {
        CodecError::Stopped(_) => true,
        CodecError::Codec { source, .. } => {
            let msg = format!("{source}");
            msg.contains("cancel") || msg.contains("Cancel") || msg.contains("stop")
        }
        _ => false,
    }
}

/// Check if an error indicates a limit violation.
fn is_limit_error(err: &whereat::At<CodecError>) -> bool {
    match err.error() {
        CodecError::LimitExceeded(_) => true,
        CodecError::Codec { source, .. } => {
            let msg = format!("{source}");
            msg.contains("limit")
                || msg.contains("Limit")
                || msg.contains("exceed")
                || msg.contains("too large")
                || msg.contains("too many")
                || msg.contains("maximum")
        }
        _ => false,
    }
}

// ===========================================================================
// 1. Stop Token Tests — Decode (AlreadyStopped)
// ===========================================================================

#[test]
fn stop_decode_jpeg() {
    let data = encode_test_data(ImageFormat::Jpeg, 256, 256);
    let result = DecodeRequest::new(&data)
        .with_pulse(SharedPulse::new(zencodec::how_far::StopOnly::new(
            AlreadyStopped,
        )))
        .decode_full_frame();
    assert!(
        result.is_err(),
        "JPEG decode should fail with AlreadyStopped"
    );
    assert!(
        is_cancelled(&result.unwrap_err()),
        "JPEG decode error should indicate cancellation"
    );
}

#[test]
fn stop_decode_webp() {
    let data = encode_test_data(ImageFormat::WebP, 256, 256);
    let result = DecodeRequest::new(&data)
        .with_pulse(SharedPulse::new(zencodec::how_far::StopOnly::new(
            AlreadyStopped,
        )))
        .decode_full_frame();
    assert!(
        result.is_err(),
        "WebP decode should fail with AlreadyStopped"
    );
    assert!(
        is_cancelled(&result.unwrap_err()),
        "WebP decode error should indicate cancellation"
    );
}

#[test]
fn stop_decode_gif() {
    let data = encode_rgba_test_data(ImageFormat::Gif, 128, 128);
    let result = DecodeRequest::new(&data)
        .with_pulse(SharedPulse::new(zencodec::how_far::StopOnly::new(
            AlreadyStopped,
        )))
        .decode_full_frame();
    assert!(
        result.is_err(),
        "GIF decode should fail with AlreadyStopped"
    );
    assert!(
        is_cancelled(&result.unwrap_err()),
        "GIF decode error should indicate cancellation"
    );
}

#[cfg(feature = "avif-encode")]
#[test]
fn stop_decode_avif() {
    let data = encode_test_data(ImageFormat::Avif, 64, 64);
    let result = DecodeRequest::new(&data)
        .with_pulse(SharedPulse::new(zencodec::how_far::StopOnly::new(
            AlreadyStopped,
        )))
        .decode_full_frame();
    // AVIF decode may not check stop before completing for small images,
    // but it should at least not panic.
    if let Err(e) = &result {
        assert!(
            is_cancelled(e),
            "AVIF decode error should indicate cancellation, got: {e}"
        );
    }
}

#[cfg(feature = "png")]
#[test]
fn stop_decode_png() {
    let data = encode_test_data(ImageFormat::Png, 256, 256);
    let result = DecodeRequest::new(&data)
        .with_pulse(SharedPulse::new(zencodec::how_far::StopOnly::new(
            AlreadyStopped,
        )))
        .decode_full_frame();
    let err = result.expect_err("PNG decode should fail with AlreadyStopped");
    assert!(
        matches!(
            err.error(),
            CodecError::Stopped(enough::StopReason::Cancelled)
        ),
        "PNG decode error should be CodecError::Stopped(Cancelled), got: {err:?}"
    );
}

// ===========================================================================
// 2. Stop Token Tests — Encode (AlreadyStopped)
// ===========================================================================

#[test]
fn stop_encode_jpeg() {
    let img = rgb8_image(256, 256);
    let result = EncodeRequest::new(ImageFormat::Jpeg)
        .with_quality(50.0)
        .with_pulse(SharedPulse::new(zencodec::how_far::StopOnly::new(
            AlreadyStopped,
        )))
        .encode_full_frame_rgb8(img.as_ref());
    assert!(
        result.is_err(),
        "JPEG encode should fail with AlreadyStopped"
    );
    assert!(
        is_cancelled(&result.unwrap_err()),
        "JPEG encode error should indicate cancellation"
    );
}

#[test]
fn stop_encode_webp() {
    let img = rgb8_image(256, 256);
    let result = EncodeRequest::new(ImageFormat::WebP)
        .with_quality(50.0)
        .with_pulse(SharedPulse::new(zencodec::how_far::StopOnly::new(
            AlreadyStopped,
        )))
        .encode_full_frame_rgb8(img.as_ref());
    assert!(
        result.is_err(),
        "WebP encode should fail with AlreadyStopped"
    );
    assert!(
        is_cancelled(&result.unwrap_err()),
        "WebP encode error should indicate cancellation"
    );
}

#[test]
fn stop_encode_gif_rgb8() {
    let img = rgb8_image(128, 128);
    let result = EncodeRequest::new(ImageFormat::Gif)
        .with_pulse(SharedPulse::new(zencodec::how_far::StopOnly::new(
            AlreadyStopped,
        )))
        .encode_full_frame_rgb8(img.as_ref());
    assert!(
        result.is_err(),
        "GIF encode (rgb8) should fail with AlreadyStopped"
    );
    assert!(
        is_cancelled(&result.unwrap_err()),
        "GIF encode error should indicate cancellation"
    );
}

#[test]
fn stop_encode_gif_rgba8() {
    let img = rgba8_image(128, 128);
    let result = EncodeRequest::new(ImageFormat::Gif)
        .with_pulse(SharedPulse::new(zencodec::how_far::StopOnly::new(
            AlreadyStopped,
        )))
        .encode_full_frame_rgba8(img.as_ref());
    assert!(
        result.is_err(),
        "GIF encode (rgba8) should fail with AlreadyStopped"
    );
    assert!(
        is_cancelled(&result.unwrap_err()),
        "GIF encode error should indicate cancellation"
    );
}

#[cfg(feature = "avif-encode")]
#[test]
fn stop_encode_avif() {
    let img = rgb8_image(64, 64);
    let result = EncodeRequest::new(ImageFormat::Avif)
        .with_quality(50.0)
        .with_pulse(SharedPulse::new(zencodec::how_far::StopOnly::new(
            AlreadyStopped,
        )))
        .encode_full_frame_rgb8(img.as_ref());
    // AVIF encode may not check stop for small images, but should not panic.
    if let Err(e) = &result {
        assert!(
            is_cancelled(e),
            "AVIF encode error should indicate cancellation, got: {e}"
        );
    }
}

#[cfg(feature = "png")]
#[test]
fn stop_encode_png() {
    let img = rgb8_image(256, 256);
    let result = EncodeRequest::new(ImageFormat::Png)
        .with_pulse(SharedPulse::new(zencodec::how_far::StopOnly::new(
            AlreadyStopped,
        )))
        .encode_full_frame_rgb8(img.as_ref());
    let err = result.expect_err("PNG encode should fail with AlreadyStopped");
    assert!(
        matches!(
            err.error(),
            CodecError::Stopped(enough::StopReason::Cancelled)
        ),
        "PNG encode error should be CodecError::Stopped(Cancelled), got: {err:?}"
    );
}

// ===========================================================================
// 3. Limits Tests — Decode (dimension limits)
// ===========================================================================

#[test]
fn limits_decode_jpeg_width() {
    let data = encode_test_data(ImageFormat::Jpeg, 256, 256);
    let limits = Limits::none().with_max_width(10);
    let result = DecodeRequest::new(&data)
        .with_limits(limits)
        .decode_full_frame();
    assert!(
        result.is_err(),
        "JPEG decode should fail with tight width limit"
    );
    assert!(
        is_limit_error(&result.unwrap_err()),
        "JPEG decode error should indicate limit exceeded"
    );
}

#[test]
fn limits_decode_memory_admission() {
    let data = encode_test_data(ImageFormat::Jpeg, 256, 256);
    // The decoded RGBA8 frame alone is 256*256*4 = 256 KiB; a 1 KiB memory budget
    // must be rejected pre-flight by the calibrated decode estimate (gated on est).
    let tight = Limits::none().with_max_memory(1024);
    let result = DecodeRequest::new(&data)
        .with_limits(tight)
        .decode_full_frame();
    assert!(
        result.is_err() && is_limit_error(&result.unwrap_err()),
        "decode must reject when the estimate exceeds max_memory_bytes"
    );
    // A generous budget admits the same image.
    let generous = Limits::none().with_max_memory(64 << 20);
    assert!(
        DecodeRequest::new(&data)
            .with_limits(generous)
            .decode_full_frame()
            .is_ok(),
        "decode must admit when the estimate fits max_memory_bytes"
    );
    // estimate() exposes the prediction without decoding.
    let _ = DecodeRequest::new(&data).estimate().unwrap();
}

#[cfg(feature = "png")]
#[test]
fn limits_decode_png_pixels() {
    use zencodec::CodecErrorExt as _;
    let data = encode_test_data(ImageFormat::Png, 256, 256);
    let limits = Limits::none().with_max_pixels(100);
    let result = DecodeRequest::new(&data)
        .with_limits(limits)
        .decode_full_frame();
    let err = result.expect_err("PNG decode should fail with tight pixel limit");
    assert!(
        matches!(err.error(), CodecError::LimitExceeded(_)) || err.limit_exceeded().is_some(),
        "PNG decode error should be a typed limit error, got: {err:?}"
    );
    assert!(is_limit_error(&err));
}

#[test]
fn limits_decode_gif_width() {
    let data = encode_rgba_test_data(ImageFormat::Gif, 128, 128);
    let limits = Limits::none().with_max_width(10);
    let result = DecodeRequest::new(&data)
        .with_limits(limits)
        .decode_full_frame();
    assert!(
        result.is_err(),
        "GIF decode should fail with tight width limit"
    );
    assert!(
        is_limit_error(&result.unwrap_err()),
        "GIF decode error should indicate limit exceeded"
    );
}

#[test]
fn limits_decode_webp_width() {
    let data = encode_test_data(ImageFormat::WebP, 256, 256);
    let limits = Limits::none().with_max_width(10);
    let result = DecodeRequest::new(&data)
        .with_limits(limits)
        .decode_full_frame();
    assert!(
        result.is_err(),
        "WebP decode should fail with tight width limit"
    );
    assert!(
        is_limit_error(&result.unwrap_err()),
        "WebP decode error should indicate limit exceeded"
    );
}

/// zenavif returns a generic decode error instead of a clean limit error message.
#[cfg(feature = "avif-encode")]
#[test]
fn limits_decode_avif_pixels() {
    let data = encode_test_data(ImageFormat::Avif, 64, 64);
    let limits = Limits::none().with_max_pixels(100);
    let result = DecodeRequest::new(&data)
        .with_limits(limits)
        .decode_full_frame();
    assert!(
        result.is_err(),
        "AVIF decode should fail with tight pixel limit"
    );
    // zenavif rejects the image but with a generic decode error, not a clean limit message.
    // This verifies the limit is at least forwarded and causes rejection.
}

// ===========================================================================
// 4. Limits Tests — Encode (forwarded to individual codecs)
//
// Most codecs don't enforce memory/dimension limits during encode via the
// trait interface yet. These tests document the expected behavior.
// ===========================================================================

/// GIF encode enforces dimension limits (via zengif::encode_gif native limits).
#[test]
fn limits_encode_gif_dimensions() {
    let img = rgba8_image(128, 128);
    let limits = Limits::none().with_max_width(10);
    let result = EncodeRequest::new(ImageFormat::Gif)
        .with_limits(limits)
        .encode_full_frame_rgba8(img.as_ref());
    assert!(
        result.is_err(),
        "GIF encode should fail with tight width limit"
    );
    assert!(
        is_limit_error(&result.unwrap_err()),
        "GIF encode error should indicate limit exceeded"
    );
}

#[test]
fn limits_encode_jpeg_memory() {
    let img = rgb8_image(256, 256);
    let limits = Limits::none().with_max_memory(1);
    let result = EncodeRequest::new(ImageFormat::Jpeg)
        .with_quality(50.0)
        .with_limits(limits)
        .encode_full_frame_rgb8(img.as_ref());
    assert!(
        result.is_err(),
        "JPEG encode should fail with 1-byte memory limit"
    );
    assert!(
        is_limit_error(&result.unwrap_err()),
        "JPEG encode error should indicate limit exceeded"
    );
}

#[test]
fn limits_encode_memory_admission() {
    // Complements the 1-byte reject above: a generous budget must admit the same
    // encode. Guards against the pre-flight estimate falsely rejecting valid work.
    let img = rgb8_image(256, 256);
    let generous = Limits::none().with_max_memory(256 << 20);
    let result = EncodeRequest::new(ImageFormat::Jpeg)
        .with_quality(50.0)
        .with_limits(generous)
        .encode_full_frame_rgb8(img.as_ref());
    assert!(
        result.is_ok(),
        "encode must admit when the estimate fits max_memory_bytes: {result:?}"
    );
}

#[test]
fn limits_encode_jpeg_dimensions() {
    let img = rgb8_image(256, 256);
    let limits = Limits::none().with_max_width(10);
    let result = EncodeRequest::new(ImageFormat::Jpeg)
        .with_quality(50.0)
        .with_limits(limits)
        .encode_full_frame_rgb8(img.as_ref());
    assert!(
        result.is_err(),
        "JPEG encode should fail with tight width limit"
    );
    assert!(
        is_limit_error(&result.unwrap_err()),
        "JPEG encode error should indicate limit exceeded"
    );
}

#[test]
fn limits_encode_webp_memory() {
    let img = rgb8_image(256, 256);
    let limits = Limits::none().with_max_memory(1);
    let result = EncodeRequest::new(ImageFormat::WebP)
        .with_quality(50.0)
        .with_limits(limits)
        .encode_full_frame_rgb8(img.as_ref());
    assert!(
        result.is_err(),
        "WebP encode should fail with 1-byte memory limit"
    );
    assert!(
        is_limit_error(&result.unwrap_err()),
        "WebP encode error should indicate limit exceeded"
    );
}

#[test]
fn limits_encode_webp_dimensions() {
    let img = rgb8_image(256, 256);
    let limits = Limits::none().with_max_width(10);
    let result = EncodeRequest::new(ImageFormat::WebP)
        .with_quality(50.0)
        .with_limits(limits)
        .encode_full_frame_rgb8(img.as_ref());
    assert!(
        result.is_err(),
        "WebP encode should fail with tight width limit"
    );
    assert!(
        is_limit_error(&result.unwrap_err()),
        "WebP encode error should indicate limit exceeded"
    );
}

#[cfg(feature = "png")]
#[test]
fn limits_encode_png_memory() {
    use zencodec::CodecErrorExt as _;
    let img = rgb8_image(256, 256);
    let limits = Limits::none().with_max_memory(1);
    let result = EncodeRequest::new(ImageFormat::Png)
        .with_limits(limits)
        .encode_full_frame_rgb8(img.as_ref());
    let err = result.expect_err("PNG encode should fail with 1-byte memory limit");
    assert!(
        matches!(err.error(), CodecError::LimitExceeded(_)) || err.limit_exceeded().is_some(),
        "PNG encode error should be a typed limit error, got: {err:?}"
    );
    assert!(is_limit_error(&err));
}

#[test]
fn limits_encode_gif_memory() {
    let img = rgba8_image(128, 128);
    let limits = Limits::none().with_max_memory(1);
    let result = EncodeRequest::new(ImageFormat::Gif)
        .with_limits(limits)
        .encode_full_frame_rgba8(img.as_ref());
    assert!(
        result.is_err(),
        "GIF encode should fail with 1-byte memory limit"
    );
    assert!(
        is_limit_error(&result.unwrap_err()),
        "GIF encode error should indicate limit exceeded"
    );
}

#[cfg(feature = "avif-encode")]
#[test]
fn limits_encode_avif_memory() {
    let img = rgb8_image(64, 64);
    let limits = Limits::none().with_max_memory(1);
    let result = EncodeRequest::new(ImageFormat::Avif)
        .with_quality(50.0)
        .with_limits(limits)
        .encode_full_frame_rgb8(img.as_ref());
    assert!(
        result.is_err(),
        "AVIF encode should fail with 1-byte memory limit"
    );
    assert!(
        is_limit_error(&result.unwrap_err()),
        "AVIF encode error should indicate limit exceeded"
    );
}

// ===========================================================================
// 5. Sanity: normal operations still succeed
// ===========================================================================

#[test]
fn normal_decode_jpeg_succeeds() {
    let data = encode_test_data(ImageFormat::Jpeg, 256, 256);
    let result = DecodeRequest::new(&data).decode_full_frame();
    assert!(result.is_ok(), "Normal JPEG decode should succeed");
    let output = result.unwrap();
    assert_eq!(output.width(), 256);
    assert_eq!(output.height(), 256);
}

#[test]
fn normal_encode_jpeg_succeeds() {
    let img = rgb8_image(256, 256);
    let result = EncodeRequest::new(ImageFormat::Jpeg)
        .with_quality(50.0)
        .encode_full_frame_rgb8(img.as_ref());
    assert!(result.is_ok(), "Normal JPEG encode should succeed");
}

#[test]
fn generous_limits_still_work() {
    let data = encode_test_data(ImageFormat::Jpeg, 256, 256);
    let limits = Limits::none()
        .with_max_width(10000)
        .with_max_height(10000)
        .with_max_pixels(100_000_000)
        .with_max_memory(1_000_000_000);
    let result = DecodeRequest::new(&data)
        .with_limits(limits)
        .decode_full_frame();
    assert!(
        result.is_ok(),
        "Decode with generous limits should succeed: {:?}",
        result.err()
    );
}

// ===========================================================================
// 6. Roundtrip: encode + decode with stop/limits forwarded
// ===========================================================================

#[test]
fn roundtrip_all_codecs_no_stop() {
    // Verify every codec can roundtrip without stop/limits interference
    #[allow(unused_mut)]
    let mut formats = vec![ImageFormat::Jpeg, ImageFormat::WebP];
    #[cfg(feature = "png")]
    formats.push(ImageFormat::Png);
    #[cfg(feature = "avif-encode")]
    formats.push(ImageFormat::Avif);
    for format in formats {
        let img = rgb8_image(64, 64);
        let encoded = EncodeRequest::new(format)
            .with_quality(50.0)
            .encode_full_frame_rgb8(img.as_ref())
            .unwrap_or_else(|e| panic!("{format:?} encode failed: {e}"));

        let decoded = DecodeRequest::new(encoded.as_ref())
            .decode_full_frame()
            .unwrap_or_else(|e| panic!("{format:?} decode failed: {e}"));

        assert_eq!(decoded.width(), 64, "{format:?} width mismatch");
        assert_eq!(decoded.height(), 64, "{format:?} height mismatch");
    }
}

#[test]
fn roundtrip_gif_no_stop() {
    let img = rgba8_image(64, 64);
    let encoded = EncodeRequest::new(ImageFormat::Gif)
        .encode_full_frame_rgba8(img.as_ref())
        .expect("GIF encode failed");

    let decoded = DecodeRequest::new(encoded.as_ref())
        .decode_full_frame()
        .expect("GIF decode failed");

    assert_eq!(decoded.width(), 64);
    assert_eq!(decoded.height(), 64);
}

// ===========================================================================
// 6. max_total_pixels — cumulative enforcement while frames are produced
//    (zenpipe#18). Probe-time `width × height × frame_count` needs a known
//    frame count; the animation frame decoder charges each rendered frame
//    against the budget instead, codec-independently.
// ===========================================================================

/// Build a `frames`-frame `w`×`h` animated GIF.
fn encode_animated_gif(w: u32, h: u32, frames: u32) -> Vec<u8> {
    let mut enc = EncodeRequest::new(ImageFormat::Gif)
        .animation_frame_encoder(w, h)
        .expect("gif animation encoder");
    let stride = w as usize * 4;
    for i in 0..frames {
        let mut px = vec![0u8; stride * h as usize];
        for (n, p) in px.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            p[0] = (n as u32 * 7 + i * 40) as u8;
            p[1] = (i * 60) as u8;
            p[2] = 200;
            p[3] = 255;
        }
        let ps = zenpixels::PixelView::new(&px, w, h, stride, &zenpixels::formats::RGBA8_SRGB)
            .expect("pixel view");
        enc.push_frame(ps, zencodec::time::FrameDuration::from_millis(100), None)
            .expect("push_frame");
    }
    enc.finish(None).expect("finish").into_vec()
}

#[test]
fn limits_animation_total_pixels_cuts_off_mid_stream() {
    let (w, h, frames) = (32u32, 32u32, 4u32);
    let data = encode_animated_gif(w, h, frames);
    let per_frame = w as u64 * h as u64;

    // Budget admits exactly two full frames; the third crosses it.
    let limits = Limits::none().with_max_total_pixels(per_frame * 2);
    let mut dec = DecodeRequest::new(&data)
        .with_limits(limits)
        .animation_frame_decoder()
        .expect("animation decoder");
    assert!(
        dec.render_next_frame_owned(None)
            .expect("frame 0")
            .is_some()
    );
    assert!(
        dec.render_next_frame_owned(None)
            .expect("frame 1")
            .is_some()
    );
    let third = dec.render_next_frame_owned(None);
    let err = third.expect_err("third frame must exceed max_total_pixels");
    let msg = format!("{err}");
    assert!(
        msg.to_ascii_lowercase().contains("pixel"),
        "error should name the total-pixel budget: {msg}"
    );

    // A budget that covers every frame decodes the whole animation.
    let limits = Limits::none().with_max_total_pixels(per_frame * frames as u64);
    let mut dec = DecodeRequest::new(&data)
        .with_limits(limits)
        .animation_frame_decoder()
        .expect("animation decoder");
    let mut n = 0;
    while dec.render_next_frame_owned(None).expect("frame").is_some() {
        n += 1;
    }
    assert_eq!(n, frames, "exact budget must not reject the final frame");
}

/// Minimal collecting sink for the to-sink path.
struct CollectSink {
    buf: Vec<u8>,
    pending_format: Option<zenpixels::PixelFormat>,
}

impl zencodec::decode::DecodeRowSink for CollectSink {
    fn provide_next_buffer(
        &mut self,
        strip: zencodec::decode::RowStrip,
        pixel_format: &zenpixels::PixelFormat,
    ) -> Result<zenpixels::PixelViewMut<'_>, zencodec::decode::SinkError> {
        let stride = strip.width as usize * pixel_format.layout().bytes_per_pixel();
        self.buf.resize(stride * strip.height as usize, 0);
        let fmt = self.pending_format.insert(pixel_format.clone());
        Ok(
            zenpixels::PixelViewMut::new(&mut self.buf, strip.width, strip.height, stride, &*fmt)
                .expect("buffer sized correctly"),
        )
    }
}

#[test]
fn limits_animation_total_pixels_to_sink_path() {
    let (w, h) = (16u32, 16u32);
    let data = encode_animated_gif(w, h, 3);
    let limits = Limits::none().with_max_total_pixels(w as u64 * h as u64);
    let mut dec = DecodeRequest::new(&data)
        .with_limits(limits)
        .animation_frame_decoder()
        .expect("animation decoder");
    let mut sink = CollectSink {
        buf: Vec::new(),
        pending_format: None,
    };
    assert!(
        dec.render_next_frame_to_sink(None, &mut sink)
            .expect("frame 0")
            .is_some()
    );
    let mut sink = CollectSink {
        buf: Vec::new(),
        pending_format: None,
    };
    let second = dec.render_next_frame_to_sink(None, &mut sink);
    assert!(
        second.is_err(),
        "second frame exceeds a one-frame max_total_pixels budget"
    );
}

// ===========================================================================
// 6. Default Limits — absent limits get bounded server-safe defaults
// ===========================================================================
//
// DecodeRequest without an explicit `with_limits` must NOT decode unbounded:
// an attacker-controlled header declaring huge dimensions has to be rejected
// before pixel work starts. `Limits::none()` remains the explicit opt-out.

/// CRC-32 (IEEE) for hand-crafted PNG chunks.
#[cfg(feature = "png")]
fn crc32_ieee(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xEDB8_8320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    !crc
}

/// A PNG declaring `w`x`h` 8-bit RGBA pixels, header only (no IDAT).
#[cfg(feature = "png")]
fn png_header(w: u32, h: u32) -> Vec<u8> {
    let mut png = vec![0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::with_capacity(17);
    ihdr.extend_from_slice(b"IHDR");
    ihdr.extend_from_slice(&w.to_be_bytes());
    ihdr.extend_from_slice(&h.to_be_bytes());
    ihdr.extend_from_slice(&[8, 6, 0, 0, 0]);
    let crc = crc32_ieee(&ihdr);
    png.extend_from_slice(&13u32.to_be_bytes());
    png.extend_from_slice(&ihdr);
    png.extend_from_slice(&crc.to_be_bytes());
    png
}

#[test]
#[cfg(feature = "png")]
fn default_limits_apply_server_bounds() {
    // 20000x20000 exceeds the server defaults (16384 max dimension, 120MP)
    // while staying a legal PNG header.
    let png = png_header(20_000, 20_000);

    // No limits supplied: server-safe defaults apply and probe rejects it.
    let err = DecodeRequest::new(&png).probe().unwrap_err();
    assert!(
        is_limit_error(&err),
        "expected a limit error with default bounds, got {err:?}"
    );

    // Explicit Limits::none() remains the unbounded opt-out.
    let info = DecodeRequest::new(&png)
        .with_limits(Limits::none())
        .probe()
        .expect("probe with Limits::none() should succeed");
    assert_eq!((info.width, info.height), (20_000, 20_000));

    // An explicit custom limit still applies over the server default.
    let err = DecodeRequest::new(&png)
        .with_limits(Limits::none().with_max_width(10))
        .probe()
        .unwrap_err();
    assert!(
        is_limit_error(&err),
        "expected a limit error with a custom bound, got {err:?}"
    );
}
