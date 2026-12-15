#![cfg(all(
    target_os = "linux",
    any(
        feature = "avif-encode",
        feature = "bitmaps",
        feature = "gif-zenquant",
        feature = "jpeg",
        feature = "jxl-encode",
        feature = "png",
        feature = "tiff",
        feature = "webp",
    )
))]

use std::{
    fs,
    io::{self, Read, Write},
    num::NonZeroU32,
    process::{Command, Stdio},
};
use zencodec::decode::{DecodeRowSink, RowStrip, SinkError};
use zencodecs::{DecodeRequest, EncodeRequest, ImageFormat, ResourceEstimate, TranscodeSink};
use zenpixels::{PixelBuf, PixelFormat, PixelViewMut};

const WIDTH: u32 = 1024;
const HEIGHT: u32 = 768;

fn fixture() -> PixelBuf {
    let mut image = PixelBuf::new(WIDTH, HEIGHT, PixelFormat::RGB8_SRGB).unwrap();
    for y in 0..HEIGHT {
        for (x, rgb) in image
            .as_view_mut()
            .row_mut(y)
            .as_chunks_mut::<3>()
            .0
            .iter_mut()
            .enumerate()
        {
            *rgb = [
                (x * 13 + y as usize) as u8,
                (x + y as usize * 37) as u8,
                (x * 3 + y as usize * 7) as u8,
            ];
        }
    }
    image
}

fn rss_kib(field: &str) -> u64 {
    fs::read_to_string("/proc/self/status")
        .unwrap()
        .lines()
        .find_map(|line| {
            line.strip_prefix(field)?
                .split_whitespace()
                .next()?
                .parse()
                .ok()
        })
        .unwrap()
}

fn assert_peak<T>(estimate: ResourceEstimate, run: impl FnOnce() -> T) {
    let bound = estimate.peak_memory_bytes_max().unwrap().div_ceil(1024);
    fs::write("/proc/self/clear_refs", b"5").unwrap();
    let baseline = rss_kib("VmRSS:");
    let result = run();
    let peak = rss_kib("VmHWM:");
    assert!(
        peak <= baseline + bound,
        "peak {peak} KiB, baseline {baseline} KiB, bound {bound} KiB"
    );
    std::hint::black_box(result);
}

// A fresh process gives each path its own RSS high-water mark and allocator state.
fn exercise(test: &str, format: ImageFormat, modes: &[&str]) {
    const MODE: &str = "ZENCODECS_RSS_TEST_MODE";
    if let Ok(mode) = std::env::var(MODE) {
        match mode.as_str() {
            "decode" | "decode-stream" => {
                let mut encoded = Vec::new();
                io::stdin().read_to_end(&mut encoded).unwrap();
                assert_decode(&encoded, mode == "decode-stream");
            }
            "encode" => assert_encode(format, false),
            "encode-stream" => assert_encode(format, true),
            _ => panic!("unknown operation {mode}"),
        }
        return;
    }
    let encoded = modes
        .iter()
        .any(|mode| mode.starts_with("decode"))
        .then(|| {
            EncodeRequest::new(format)
                .with_quality(75.0)
                .encode(fixture().as_view())
                .unwrap()
        });
    for &mode in modes {
        let mut child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(MODE, mode)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        if mode.starts_with("decode") {
            child
                .stdin
                .take()
                .unwrap()
                .write_all(encoded.as_ref().unwrap().data())
                .unwrap();
        }
        let child = child.wait_with_output().unwrap();
        assert!(
            child.status.success(),
            "{mode}: {}{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
    }
}

fn assert_decode(encoded: &[u8], stream: bool) {
    struct Sink {
        bytes: Vec<u8>,
        format: PixelFormat,
    }
    impl DecodeRowSink for Sink {
        fn max_buffer_rows(&self) -> NonZeroU32 {
            NonZeroU32::new(16).unwrap()
        }

        fn provide_next_buffer(
            &mut self,
            strip: RowStrip,
            format: &PixelFormat,
        ) -> Result<PixelViewMut<'_>, SinkError> {
            let stride = strip.width as usize * format.layout().bytes_per_pixel();
            self.bytes.resize(stride * strip.height as usize, 0);
            self.format = format.clone();
            Ok(PixelViewMut::new(
                &mut self.bytes,
                strip.width,
                strip.height,
                stride,
                &self.format,
            )
            .unwrap())
        }
    }
    let request = DecodeRequest::new(encoded);
    let estimate = request.estimate().unwrap();
    assert_peak(estimate, || {
        if stream {
            let mut sink = Sink {
                bytes: Vec::new(),
                format: PixelFormat::RGB8_SRGB,
            };
            let info = request.push_decode(&mut sink).unwrap();
            assert_eq!((info.width, info.height), (WIDTH, HEIGHT));
        } else {
            let output = request.decode_full_frame().unwrap();
            assert_eq!((output.width(), output.height()), (WIDTH, HEIGHT));
            std::hint::black_box(output);
        }
    });
}

fn assert_encode(format: ImageFormat, stream: bool) {
    let input = fixture();
    let request = EncodeRequest::new(format).with_quality(75.0);
    let estimate = request
        .estimate(WIDTH, HEIGHT, PixelFormat::RGB8_SRGB)
        .unwrap();
    assert_peak(estimate, || {
        if !stream {
            return request.encode(input.as_view()).unwrap();
        }
        let encoder = request.build_streaming_encoder(WIDTH, HEIGHT).unwrap();
        let mut sink = TranscodeSink::new(encoder.encoder, encoder.supported);
        let pixels = input.as_view();
        sink.begin(WIDTH, HEIGHT, pixels.format().clone()).unwrap();
        for y in (0..HEIGHT).step_by(16) {
            let n = 16.min(HEIGHT - y);
            let mut rows = sink
                .provide_next_buffer(RowStrip::new(y, WIDTH, n), pixels.format())
                .unwrap();
            for r in 0..n {
                rows.row_mut(r).copy_from_slice(pixels.row(y + r));
            }
        }
        sink.finish().unwrap();
        sink.finish_encode().unwrap()
    });
}

#[cfg(feature = "avif-encode")]
#[test]
fn avif_encode_is_within_the_peak_bound() {
    exercise(
        "avif_encode_is_within_the_peak_bound",
        ImageFormat::Avif,
        &["encode", "encode-stream"],
    );
}

#[cfg(feature = "bitmaps-bmp")]
#[test]
fn bmp_is_within_the_peak_bound() {
    exercise(
        "bmp_is_within_the_peak_bound",
        ImageFormat::Bmp,
        &["encode", "encode-stream", "decode", "decode-stream"],
    );
}

#[cfg(feature = "bitmaps")]
#[test]
fn farbfeld_is_within_the_peak_bound() {
    exercise(
        "farbfeld_is_within_the_peak_bound",
        ImageFormat::Farbfeld,
        &["encode", "encode-stream", "decode", "decode-stream"],
    );
}

#[cfg(feature = "gif-zenquant")]
#[test]
fn gif_decode_is_within_the_peak_bound() {
    exercise(
        "gif_decode_is_within_the_peak_bound",
        ImageFormat::Gif,
        &["decode", "decode-stream"],
    );
}

#[cfg(feature = "bitmaps-hdr")]
#[test]
fn hdr_is_within_the_peak_bound() {
    exercise(
        "hdr_is_within_the_peak_bound",
        ImageFormat::Hdr,
        &["encode", "encode-stream", "decode", "decode-stream"],
    );
}

#[cfg(feature = "jpeg")]
#[test]
fn jpeg_is_within_the_peak_bound() {
    exercise(
        "jpeg_is_within_the_peak_bound",
        ImageFormat::Jpeg,
        &["encode", "encode-stream", "decode", "decode-stream"],
    );
}

#[cfg(feature = "jxl-encode")]
#[test]
fn jxl_encode_is_within_the_peak_bound() {
    exercise(
        "jxl_encode_is_within_the_peak_bound",
        ImageFormat::Jxl,
        &["encode", "encode-stream"],
    );
}

#[cfg(feature = "png")]
#[test]
fn png_is_within_the_peak_bound() {
    exercise(
        "png_is_within_the_peak_bound",
        ImageFormat::Png,
        &["encode", "encode-stream", "decode", "decode-stream"],
    );
}

#[cfg(feature = "bitmaps")]
#[test]
fn pnm_is_within_the_peak_bound() {
    exercise(
        "pnm_is_within_the_peak_bound",
        ImageFormat::Pnm,
        &["encode", "encode-stream", "decode", "decode-stream"],
    );
}

#[cfg(feature = "bitmaps-qoi")]
#[test]
fn qoi_is_within_the_peak_bound() {
    exercise(
        "qoi_is_within_the_peak_bound",
        ImageFormat::Qoi,
        &["encode", "encode-stream", "decode", "decode-stream"],
    );
}

#[cfg(feature = "bitmaps-tga")]
#[test]
fn tga_is_within_the_peak_bound() {
    exercise(
        "tga_is_within_the_peak_bound",
        ImageFormat::Tga,
        &["encode", "encode-stream", "decode", "decode-stream"],
    );
}

#[cfg(feature = "tiff")]
#[test]
fn tiff_is_within_the_peak_bound() {
    exercise(
        "tiff_is_within_the_peak_bound",
        ImageFormat::Tiff,
        &["encode", "encode-stream", "decode", "decode-stream"],
    );
}

#[cfg(feature = "webp")]
#[test]
fn webp_encode_is_within_the_peak_bound() {
    exercise(
        "webp_encode_is_within_the_peak_bound",
        ImageFormat::WebP,
        &["encode", "encode-stream"],
    );
}
