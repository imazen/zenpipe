//! Startup fixture synthesis & discovery for `zenpipe serve`.
//!
//! Builds rich, deterministic fixtures covering HDR PQ 4,000-nit imagery,
//! UltraHDR gain-map photos, Display P3 rotated EXIF cards, RGBA watermark overlays,
//! AV1 MP4, VP8 WebM, and animated WebP sequences — all encoded through `zenpipe`.

use std::path::Path;
use std::sync::Arc;

use zencodec::time::FrameDuration;
use zencodecs::engine::{Engine, LoopCount, WorkspacePolicy};
use zenpipe::canonical::{
    Bindings, HostServices, PipelineRuntime, WireLimitConfig, parse_pipeline_json,
};
use zenpixels::{PixelBuf, PixelFormat};

#[derive(Clone)]
pub(crate) struct FixtureEntry {
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) kind: String,
    pub(crate) mime: String,
    pub(crate) width: u32,
    pub(crate) height: u32,
    pub(crate) frames: Option<u32>,
    pub(crate) is_hdr: bool,
    pub(crate) has_gain_map: bool,
    pub(crate) description: String,
    pub(crate) bytes: Arc<Vec<u8>>,
}

impl FixtureEntry {
    pub(crate) fn to_json(&self) -> serde_json::Value {
        serde_json::json!({
            "id": self.id,
            "label": self.label,
            "kind": self.kind,
            "mime": self.mime,
            "width": self.width,
            "height": self.height,
            "frames": self.frames,
            "is_hdr": self.is_hdr,
            "has_gain_map": self.has_gain_map,
            "bytes": self.bytes.len(),
            "description": self.description,
            "url": format!("/api/fixture/{}", self.id),
        })
    }
}

/// Convert linear luminance in nits (`0..=10000`) to ST 2084 PQ code value `[0, 1]`.
fn nits_to_pq(nits: f32) -> f32 {
    let y = (nits / 10_000.0).clamp(0.0, 1.0);
    const M1: f32 = 0.159_301_76;
    const M2: f32 = 78.843_75;
    const C1: f32 = 0.835_937_5;
    const C2: f32 = 18.851_563;
    const C3: f32 = 18.687_5;
    let ym1 = y.powf(M1);
    ((C1 + C2 * ym1) / (1.0 + C3 * ym1)).powf(M2)
}

/// Synthesize a 640x400 16-bit BT.2100 PQ HDR PNG featuring 4,000-nit neon
/// signage, a 3,500-nit solar disk, BT.2020 saturated swatches, and a 12-stop
/// luminance ramp (`0.5..4000` nits) to showcase AgX highlight path-to-white.
fn build_hdr_neon_sunset_png() -> Result<FixtureEntry, String> {
    let w = 640u32;
    let h = 400u32;
    let mut raw = Vec::with_capacity((w * h * 6) as usize);

    for y in 0..h {
        let fy = y as f32 / h as f32;
        for x in 0..w {
            let fx = x as f32 / w as f32;

            // Deep twilight sky gradient (2..65 nits)
            let mut r = 8.0 + 55.0 * (1.0 - fy).powf(2.2);
            let mut g = 6.0 + 22.0 * (1.0 - fy).powf(2.8);
            let mut b = 18.0 + 48.0 * (0.5 - (fy - 0.35).abs()).max(0.0);

            // Water horizon reflection below y = 0.62
            if fy > 0.62 {
                let wy = (fy - 0.62) / 0.38;
                let ripple = ((fx * 42.0 + wy * 18.0).sin() * 0.5 + 0.5) * 0.4 + 0.6;
                r = (14.0 + 90.0 * (1.0 - wy)) * ripple;
                g = (9.0 + 36.0 * (1.0 - wy)) * ripple;
                b = (24.0 + 60.0 * (1.0 - wy)) * ripple;
            }

            // Blazing 3,500-nit solar core with saturated amber-red corona
            let dx_sun = (fx - 0.50) * (w as f32 / h as f32);
            let dy_sun = fy - 0.34;
            let d_sun = (dx_sun * dx_sun + dy_sun * dy_sun).sqrt();
            if d_sun < 0.24 {
                let core = (1.0 - d_sun / 0.24).max(0.0);
                let burst = core.powf(2.6);
                r += 3600.0 * burst;
                g += 1350.0 * core.powf(3.4);
                b += 380.0 * core.powf(4.6);
            }
            // Sun reflection streak on water
            if fy > 0.62 {
                let sx = (fx - 0.50).abs();
                let wy = (fy - 0.62) / 0.38;
                let spread = 0.04 + 0.14 * wy;
                if sx < spread {
                    let s = (1.0 - sx / spread).powf(2.0) * (1.0 - 0.65 * wy);
                    let glint = ((y as f32 * 0.8 + x as f32 * 0.15).sin() * 0.5 + 0.5).powf(1.5);
                    r += 2400.0 * s * glint;
                    g += 700.0 * s * glint;
                    b += 140.0 * s * glint;
                }
            }

            // Neon magenta-red left tube (4,000 nits)
            let d_left = ((fx - 0.18).abs() * 1.6).max((fy - 0.38).abs() - 0.16);
            if d_left < 0.09 {
                let glow = (1.0 - (d_left.max(0.0) / 0.09)).powf(2.4);
                r += 4000.0 * glow;
                g += 90.0 * glow;
                b += 1650.0 * glow;
            }

            // Neon cyan-blue right tube (3,800 nits)
            let d_right = ((fx - 0.82).abs() * 1.6).max((fy - 0.38).abs() - 0.16);
            if d_right < 0.09 {
                let glow = (1.0 - (d_right.max(0.0) / 0.09)).powf(2.4);
                r += 60.0 * glow;
                g += 2800.0 * glow;
                b += 3900.0 * glow;
            }

            // Bottom strip: 12-stop HDR exposure wedge (0.5 .. 4000 nits) + saturated RGB swatches
            if y >= h - 52 && y < h - 10 && x >= 24 && x < w - 24 {
                let t = (x - 24) as f32 / (w - 48) as f32;
                if y < h - 30 {
                    // Neutral ramp: 0.5 nits to 4000 nits
                    let nits = 0.5 * (8000.0_f32).powf(t);
                    r = nits;
                    g = nits;
                    b = nits;
                } else {
                    // Saturated primary ramps (Red / Green / Blue from 50 to 4000 nits)
                    let seg = (t * 3.0).min(2.999);
                    let local = seg.fract();
                    let nits = 40.0 * (100.0_f32).powf(local);
                    match seg as u32 {
                        0 => {
                            r = nits;
                            g = nits * 0.03;
                            b = nits * 0.03;
                        }
                        1 => {
                            r = nits * 0.03;
                            g = nits;
                            b = nits * 0.03;
                        }
                        _ => {
                            r = nits * 0.03;
                            g = nits * 0.03;
                            b = nits;
                        }
                    }
                }
            }

            let pr = (nits_to_pq(r) * 65535.0 + 0.5).clamp(0.0, 65535.0) as u16;
            let pg = (nits_to_pq(g) * 65535.0 + 0.5).clamp(0.0, 65535.0) as u16;
            let pb = (nits_to_pq(b) * 65535.0 + 0.5).clamp(0.0, 65535.0) as u16;
            raw.extend_from_slice(&pr.to_ne_bytes());
            raw.extend_from_slice(&pg.to_ne_bytes());
            raw.extend_from_slice(&pb.to_ne_bytes());
        }
    }

    let hdr_buf = PixelBuf::from_bytes(raw, w, h, PixelFormat::RGB16_BT2100_PQ)
        .map_err(|e| format!("hdr PixelBuf: {e}"))?;
    let encoded = zencodecs::EncodeRequest::new(zencodec::ImageFormat::Png)
        .encode(hdr_buf.as_view())
        .map_err(|e| format!("hdr PNG encode: {e}"))?;

    Ok(FixtureEntry {
        id: "hdr_neon_sunset".into(),
        label: "HDR Neon Sunset (4000-nit PQ PNG)".into(),
        kind: "still".into(),
        mime: "image/png".into(),
        width: w,
        height: h,
        frames: None,
        is_hdr: true,
        has_gain_map: false,
        description: "640x400 16-bit BT.2100 PQ HDR PNG with 4,000-nit neon tubes, 3,500-nit solar disk, and 12-stop primary ramp.".into(),
        bytes: Arc::new(encoded.into_vec()),
    })
}

/// Build an EXIF Orientation=6 (`Rotate90`) JPEG card to demonstrate
/// `OrientationMode::Bake` vs `OrientationMode::PreserveCarrier` (0 B materialization).
fn build_rotated_exif_jpeg() -> Result<FixtureEntry, String> {
    let w = 480u32;
    let h = 320u32;
    let mut rgb = vec![0u8; (w * h * 3) as usize];
    for y in 0..h {
        for x in 0..w {
            let i = ((y * w + x) * 3) as usize;
            let checker = ((x / 32) + (y / 32)) % 2 == 0;
            // Bright directional marker at top-left so orientation is unmistakable
            if x < 96 && y < 64 {
                rgb[i] = 245;
                rgb[i + 1] = 85;
                rgb[i + 2] = 65;
            } else if y < 24 {
                rgb[i] = 48;
                rgb[i + 1] = 196;
                rgb[i + 2] = 220;
            } else {
                rgb[i] = if checker { 36 } else { 52 } + ((x * 160) / w) as u8;
                rgb[i + 1] = if checker { 48 } else { 66 } + ((y * 120) / h) as u8;
                rgb[i + 2] = 95 + (((w - x) * 110) / w) as u8;
            }
        }
    }
    let buf = PixelBuf::from_bytes(rgb, w, h, PixelFormat::RGB8_SRGB)
        .map_err(|e| format!("p3 card buf: {e}"))?;
    // Minimal valid EXIF payload with TIFF Orientation tag (0x0112) = 6 (Rotate90 CW)
    let exif: Vec<u8> = vec![
        b'M', b'M', 0x00, 0x2A, 0x00, 0x00, 0x00, 0x08, // Big-endian TIFF header, IFD0 at 8
        0x00, 0x01, // 1 entry
        0x01, 0x12, 0x00, 0x03, 0x00, 0x00, 0x00, 0x01, 0x00, 0x06, 0x00,
        0x00, // Orientation = 6
        0x00, 0x00, 0x00, 0x00, // Next IFD = 0
    ];
    let meta = zencodec::Metadata::none().with_exif(exif);
    let encoded = zencodecs::EncodeRequest::new(zencodec::ImageFormat::Jpeg)
        .with_metadata(meta)
        .encode(buf.as_view())
        .map_err(|e| format!("rotated JPEG encode: {e}"))?;

    Ok(FixtureEntry {
        id: "p3_rotated_card".into(),
        label: "EXIF-6 Rotated Card (JPEG)".into(),
        kind: "still".into(),
        mime: "image/jpeg".into(),
        width: w,
        height: h,
        frames: None,
        is_hdr: false,
        has_gain_map: false,
        description: "480x320 JPEG carrying EXIF Orientation=6 (Rotate90) to compare OrientationMode::Bake vs PreserveCarrier.".into(),
        bytes: Arc::new(encoded.into_vec()),
    })
}

/// Translucent RGBA PNG overlay badge for multi-input linear compositing demos.
fn build_badge_rgba_png() -> Result<FixtureEntry, String> {
    let w = 180u32;
    let h = 64u32;
    let mut rgba = vec![0u8; (w * h * 4) as usize];
    for y in 0..h {
        for x in 0..w {
            let dx = (x as f32 - 32.0).abs();
            let dy = (y as f32 - 32.0).abs();
            let in_pill = y >= 6 && y < h - 6 && x >= 6 && x < w - 6;
            let i = ((y * w + x) * 4) as usize;
            if in_pill {
                let d_dot = ((dx * dx + dy * dy).sqrt() - 15.0).max(0.0);
                if d_dot == 0.0 {
                    rgba[i] = 255;
                    rgba[i + 1] = 185;
                    rgba[i + 2] = 60;
                    rgba[i + 3] = 235;
                } else {
                    rgba[i] = 22;
                    rgba[i + 1] = 28;
                    rgba[i + 2] = 44;
                    rgba[i + 3] = 195;
                }
            }
        }
    }
    let buf = PixelBuf::from_bytes(rgba, w, h, PixelFormat::RGBA8_SRGB)
        .map_err(|e| format!("badge buf: {e}"))?;
    let encoded = zencodecs::EncodeRequest::new(zencodec::ImageFormat::Png)
        .encode(buf.as_view())
        .map_err(|e| format!("badge PNG encode: {e}"))?;
    Ok(FixtureEntry {
        id: "badge_rgba_png".into(),
        label: "Translucent Badge Overlay (RGBA PNG)".into(),
        kind: "still".into(),
        mime: "image/png".into(),
        width: w,
        height: h,
        frames: None,
        is_hdr: false,
        has_gain_map: false,
        description:
            "180x64 semi-transparent RGBA PNG for linear-light W3C Porter-Duff composite demos."
                .into(),
        bytes: Arc::new(encoded.into_vec()),
    })
}

fn render_motion_frames(w: u32, h: u32, count: u32) -> Vec<PixelBuf> {
    let mut frames = Vec::with_capacity(count as usize);
    for f in 0..count {
        let t = f as f32 / count as f32;
        let phase = t * std::f32::consts::TAU;
        let cx = w as f32 * (0.5 + 0.30 * phase.cos());
        let cy = h as f32 * (0.5 + 0.25 * (phase * 2.0).sin());
        let mut rgb = vec![0u8; (w * h * 3) as usize];
        for y in 0..h {
            for x in 0..w {
                let i = ((y * w + x) * 3) as usize;
                let dx = x as f32 - cx;
                let dy = y as f32 - cy;
                let dist = (dx * dx + dy * dy).sqrt();
                let ring = ((dist * 0.14 - phase * 2.0).sin() * 0.5 + 0.5) * 90.0;
                let orb = (1.0 - dist / 46.0).max(0.0).powf(1.8);
                let bg_r = 22.0 + (x as f32 / w as f32) * 70.0;
                let bg_g = 18.0 + (y as f32 / h as f32) * 64.0;
                let bg_b = 46.0 + ring;
                rgb[i] = (bg_r + 230.0 * orb).min(255.0) as u8;
                rgb[i + 1] =
                    (bg_g + 120.0 * orb + 45.0 * (phase.sin() * 0.5 + 0.5)).min(255.0) as u8;
                rgb[i + 2] = (bg_b + 170.0 * orb).min(255.0) as u8;
            }
        }
        if let Ok(pb) = PixelBuf::from_bytes(rgb, w, h, PixelFormat::RGB8_SRGB) {
            frames.push(pb);
        }
    }
    frames
}

#[allow(clippy::too_many_arguments)]
fn encode_sequence_fixture(
    engine: &Arc<Engine>,
    id: &str,
    label: &str,
    kind: &str,
    mime: &str,
    desc: &str,
    w: u32,
    h: u32,
    count: u32,
    pipeline_json: &[u8],
) -> Result<FixtureEntry, String> {
    let frames = render_motion_frames(w, h, count);
    let dur = FrameDuration::from_millis(66);
    let views: Vec<_> = frames.iter().map(|b| (b.as_view(), dur)).collect();
    let rt = PipelineRuntime::new(
        Arc::clone(engine),
        HostServices::new().with_workspace_policy(WorkspacePolicy::BestEffort),
    );
    let job = parse_pipeline_json(pipeline_json, WireLimitConfig::default())
        .map_err(|e| format!("fixture {id} parse: {e}"))?;
    let res = rt
        .prepare(
            &job,
            Bindings::new()
                .with_frames("anim", views, LoopCount::once())
                .map_err(|e| format!("fixture {id} bind: {e}"))?,
        )
        .map_err(|e| format!("fixture {id} prepare: {e}"))?
        .run()
        .map_err(|e| format!("fixture {id} run: {e}"))?;
    let art = res
        .artifact("out")
        .ok_or_else(|| format!("fixture {id}: missing output artifact"))?;
    Ok(FixtureEntry {
        id: id.into(),
        label: label.into(),
        kind: kind.into(),
        mime: mime.into(),
        width: w,
        height: h,
        frames: Some(count),
        is_hdr: false,
        has_gain_map: false,
        description: desc.into(),
        bytes: Arc::new(art.bytes.clone()),
    })
}

fn load_optional_gainmap_fixture(
    path: &str,
    id: &str,
    label: &str,
    mime: &str,
    is_hdr: bool,
    desc: &str,
) -> Option<FixtureEntry> {
    let bytes = std::fs::read(Path::new(path)).ok()?;
    let info = zencodecs::from_bytes(&bytes).ok()?;
    Some(FixtureEntry {
        id: id.into(),
        label: label.into(),
        kind: "still".into(),
        mime: mime.into(),
        width: info.width,
        height: info.height,
        frames: None,
        is_hdr,
        has_gain_map: true,
        description: desc.into(),
        bytes: Arc::new(bytes),
    })
}

pub(crate) fn build_builtin_fixtures(engine: &Arc<Engine>) -> Result<Vec<FixtureEntry>, String> {
    let mut out = Vec::new();
    out.push(build_hdr_neon_sunset_png()?);

    if let Some(uhdr) = load_optional_gainmap_fixture(
        "target/test-fixtures/gainmap/seine_sdr_gainmap_srgb.jpg",
        "seine_ultrahdr_jpg",
        "Seine UltraHDR Photo (JPEG + Gain Map)",
        "image/jpeg",
        false,
        "Real ISO 21496-1 / UltraHDR JPEG with embedded HDR gain map (reconstructable to HDR linear).",
    ) {
        out.push(uhdr);
    }
    if let Some(avif) = load_optional_gainmap_fixture(
        "target/test-fixtures/gainmap/seine_hdr_gainmap_srgb.avif",
        "seine_hdr_avif",
        "Seine HDR Gain-Map Photo (AVIF)",
        "image/avif",
        true,
        "Real AVIF with HDR base and ISO 21496-1 tmap gain-map metadata.",
    ) {
        out.push(avif);
    }

    out.push(build_rotated_exif_jpeg()?);
    out.push(build_badge_rgba_png()?);

    out.push(encode_sequence_fixture(
        engine,
        "video_neon_motion_webm",
        "Neon Orbit Video (24f VP8 WebM)",
        "video",
        "video/webm",
        "24-frame 320x200 VP8 WebM clip for O(1)-frame streaming transcode, poster scrub, and AgX grading.",
        320,
        200,
        24,
        br#"{
            "steps": [
                {"decode": {"input": "anim"}},
                {"encode": {
                    "output": "out",
                    "format": "webm",
                    "video_codec": "vp8",
                    "sequence": {"preserve": {
                        "timing": {"quantize_endpoints": {"max_boundary_error": {"numerator": 1, "denominator": 1000}}},
                        "loops": {"set": {"plays": 1}}
                    }},
                    "publication": "verified"
                }}
            ]
        }"#,
    )?);

    out.push(encode_sequence_fixture(
        engine,
        "video_av1_mp4",
        "Neon Orbit Video (12f AV1 MP4)",
        "video",
        "video/mp4",
        "12-frame 320x200 AV1 MP4 clip encoded via zenrav1e/zenmp4 for container & codec exploration.",
        320,
        200,
        12,
        br#"{
            "steps": [
                {"decode": {"input": "anim"}},
                {"encode": {
                    "output": "out",
                    "format": "mp4",
                    "video_codec": "av1",
                    "sequence": {"preserve": {
                        "timing": {"quantize_endpoints": {"max_boundary_error": {"numerator": 1, "denominator": 1000}}},
                        "loops": {"set": {"plays": 1}}
                    }},
                    "publication": "verified"
                }}
            ]
        }"#,
    )?);

    out.push(encode_sequence_fixture(
        engine,
        "anim_clock_webp",
        "Neon Orbit Animation (12f WebP)",
        "animation",
        "image/webp",
        "12-frame 240x240 animated WebP sequence for animation <-> video conversion testing.",
        240,
        240,
        12,
        br#"{
            "steps": [
                {"decode": {"input": "anim"}},
                {"encode": {
                    "output": "out",
                    "format": "webp",
                    "sequence": {"preserve": {"loops": "preserve"}},
                    "publication": "verified"
                }}
            ]
        }"#,
    )?);

    Ok(out)
}
