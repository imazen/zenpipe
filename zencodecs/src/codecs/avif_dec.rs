//! AVIF decode adapter using zenavif via trait interface.

use alloc::borrow::Cow;

use crate::dyn_dispatch::DecodeParams;
use crate::error::Result;
use crate::limits::to_resource_limits;
use crate::{CodecError, DecodeJob, DecodeOutput, DecoderConfig, ImageFormat, ImageInfo};
use whereat::{ResultAtExt, at_crate};
use zencodec::decode::Decode;
use zencodec::estimate::{ComputeEnvironment, ImageCharacteristics, ResourceEstimate};

/// Probe AVIF metadata without decoding pixels.
pub(crate) fn probe(data: &[u8]) -> Result<ImageInfo> {
    probe_with_threading(data, zencodec::ThreadingPolicy::Parallel, true)
}

pub(crate) fn probe_with_threading(
    data: &[u8],
    policy: zencodec::ThreadingPolicy,
    apply_crop: bool,
) -> Result<ImageInfo> {
    let config = zenavif::AvifDecoderConfig::new()
        .with_threads(policy.resolve_thread_count())
        .with_apply_clean_aperture(apply_crop);
    at_crate!(config.probe_header(data))
        .map_err_at(|e| CodecError::from_codec(ImageFormat::Avif, e))
}

/// Decode AVIF to pixels.
pub(crate) fn decode(
    params: &DecodeParams<'_>,
    gain_map_render: zencodec::gainmap::GainMapRender,
    orientation: zencodec::OrientationHint,
) -> Result<DecodeOutput> {
    let mut dec = zenavif::AvifDecoderConfig::new();
    // Apply codec config if provided
    if let Some(cfg) = params.codec_config.and_then(|c| c.avif_decoder.as_ref()) {
        *dec.inner_mut() = cfg.as_ref().clone();
    }
    // AvifDecoderConfig has inherent with_limits
    if let Some(lim) = params.limits {
        dec = dec.with_limits(to_resource_limits(lim));
    }
    let mut job = dec
        .job()
        .with_orientation(orientation)
        .with_gain_map_render(gain_map_render);
    if let Some(lim) = params.limits {
        job = job.with_limits(to_resource_limits(lim));
    }
    if params.extract_gain_map {
        job = job.with_extract_gain_map(true);
    }
    job = job.with_pulse(params.pulse.clone());
    if let Some(dp) = params.decode_policy {
        // Refuse a policy the codec cannot enforce instead of ignoring it.
        job.try_set_policy(dp)
            .map_err(|e| whereat::at!(CodecError::from_codec(ImageFormat::Avif, e)))?;
    }
    let decoder = at_crate!(job.decoder(Cow::Borrowed(params.data), params.preferred))
        .map_err_at(|e| CodecError::from_codec(ImageFormat::Avif, e))?;
    at_crate!(decoder.decode()).map_err_at(|e| CodecError::from_codec(ImageFormat::Avif, e))
}

pub(crate) fn estimate(
    image: &ImageCharacteristics,
    compute: &ComputeEnvironment,
    policy: zencodec::ThreadingPolicy,
    has_custom_config: bool,
    has_alpha: bool,
) -> ResourceEstimate {
    // rav1d-safe 0.7 accepts up to 256 explicit threads and clamps its
    // automatic count to the same limit. An opaque custom config can
    // request more threads than the host's available parallelism.
    const NATIVE_THREAD_CAP: usize = 256;
    let workers = if cfg!(target_family = "wasm") || !policy.is_parallel() {
        1
    } else if has_custom_config {
        NATIVE_THREAD_CAP
    } else {
        compute.cores().clamp(1, NATIVE_THREAD_CAP)
    };
    // The native TaskContextScratch used 8.01 MB across 96 workers in
    // Heaptrack. Cold RSS for the AVIF conformance witness grew by up to
    // 15,096 KiB between one and 32 CPUs. Include the task context and
    // resident thread stack and allocator pages in the per-worker bound.
    const WORKER_BYTES: u64 = 512 * 1024;
    let estimate = zenavif::AvifDecoderConfig::new().estimate_decode_resources(image, compute);
    // Hold native and converted canvases during packing or a clean-aperture
    // crop. An auxiliary alpha item can leave a second native working set
    // live while the color item and composite output are still resident.
    let canvas_copies = image.uncompressed_frame_bytes().saturating_mul(2);
    let alpha_work = if has_alpha {
        image.pixels().saturating_mul(24)
    } else {
        0
    };
    let bound = estimate
        .peak_memory_bytes_max()
        .unwrap_or_else(|| {
            estimate
                .peak_memory_bytes_est()
                .unwrap_or_else(|| image.uncompressed_frame_bytes())
        })
        .saturating_add(WORKER_BYTES.saturating_mul(workers as u64))
        .saturating_add(canvas_copies)
        .saturating_add(alpha_work);
    estimate.with_peak_memory_bytes_max(bound)
}
