#![cfg(all(target_os = "linux", any(feature = "bitmaps-bmp", feature = "tiff")))]

#[cfg(feature = "bitmaps-bmp")]
use std::num::NonZeroU32;
use std::{fs, process::Command};
#[cfg(feature = "bitmaps-bmp")]
use zencodec::decode::SinkError;
use zencodec::decode::{DecodeRowSink, RowStrip};
#[cfg(feature = "bitmaps-bmp")]
use zencodecs::DecodeRequest;
#[cfg(feature = "tiff")]
use zencodecs::TranscodeSink;
use zencodecs::{EncodeRequest, ImageFormat, ResourceEstimate};
#[cfg(feature = "bitmaps-bmp")]
use zenpixels::PixelViewMut;
use zenpixels::{PixelBuf, PixelFormat};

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
fn exercise_both(test: &str, run: impl FnOnce(bool)) {
    const MODE: &str = "ZENCODECS_RSS_TEST_MODE";
    if let Ok(mode) = std::env::var(MODE) {
        run(mode == "stream");
        return;
    }
    for mode in ["one-shot", "stream"] {
        let child = Command::new(std::env::current_exe().unwrap())
            .args(["--exact", test, "--nocapture"])
            .env(MODE, mode)
            .output()
            .unwrap();
        assert!(
            child.status.success(),
            "{mode}: {}{}",
            String::from_utf8_lossy(&child.stdout),
            String::from_utf8_lossy(&child.stderr)
        );
    }
}

#[cfg(feature = "bitmaps-bmp")]
#[test]
fn bmp_decode_is_within_the_peak_bound() {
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
    exercise_both("bmp_decode_is_within_the_peak_bound", |stream| {
        let encoded = EncodeRequest::new(ImageFormat::Bmp)
            .encode(fixture().as_view())
            .unwrap();
        let request = DecodeRequest::new(encoded.data());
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
    });
}

#[cfg(feature = "tiff")]
#[test]
fn tiff_encode_is_within_the_peak_bound() {
    exercise_both("tiff_encode_is_within_the_peak_bound", |stream| {
        let input = fixture();
        let request = EncodeRequest::new(ImageFormat::Tiff).with_quality(75.0);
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
    });
}
