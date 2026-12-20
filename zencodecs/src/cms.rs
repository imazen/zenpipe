//! Color management: ICC profile analysis, sRGB detection, and profile synthesis.
//!
//! This module provides the tools needed to decide *whether* a color transform
//! is required and to *build* the ICC profile bytes for that transform. It does
//! NOT apply transforms to pixels -- that's the pipeline's job (e.g. zenpipe's
//! `IccTransformSource`).
//!
//! ## Capabilities
//!
//! - **Structural sRGB detection**: Transform probe colors through an ICC
//!   profile with lcms and compare against sRGB. Catches vendor sRGB variants
//!   (Canon, Sony, etc.) that have different bytes but identical color behavior.
//! - **PNG chunk parsing**: Extract gAMA, cHRM, sRGB, and cICP chunks from raw
//!   PNG bytes for color management decisions.
//! - **ICC profile synthesis**: Generate ICC profiles from gAMA+cHRM metadata
//!   or cICP color description values.
//! - **CMS mode**: Configurable strictness for sRGB detection (compat vs strict).
//!
//! ## Feature gate
//!
//! Requires the `cms` feature, which pulls in `lcms` (pure-Rust Little CMS,
//! bit-exact with lcms2 2.20).

use alloc::vec;
use alloc::vec::Vec;

// ─── CMS mode ───

/// Color management strictness mode.
///
/// Controls how aggressively sRGB detection skips transforms.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CmsMode {
    /// Loose sRGB matching (hash lookup + description match).
    /// Vendor-calibrated profiles with "sRGB" in their description are treated
    /// as sRGB -- matches legacy imageflow v2 behavior.
    #[default]
    Compat,

    /// Strict sRGB matching (structural primaries + TRC comparison).
    /// Only skips the transform if the profile's colorimetry actually matches
    /// sRGB within tolerance. More correct, but may apply unnecessary transforms
    /// to vendor profiles that are functionally identical to sRGB.
    SceneReferred,
}

// ─── Default CMS backend ───

/// The CMS backend zencodecs uses wherever a caller has not supplied one:
/// pure-Rust Little CMS ([`zenpixels_convert::Lcms`]).
///
/// Every internal transform site takes its backend from here, so changing the
/// default is a one-line edit.
#[must_use]
pub fn default_backend() -> alloc::sync::Arc<dyn zenpixels_convert::CmsBackend> {
    alloc::sync::Arc::new(zenpixels_convert::Lcms)
}

// ─── Cached sRGB ICC profile ───

fn build_srgb_icc() -> Vec<u8> {
    lcms::api::Profile::srgb().save().unwrap_or_default()
}

/// Get the sRGB ICC profile bytes, as Little CMS builds them.
///
/// Cached after first call.
#[cfg(feature = "std")]
pub fn srgb_icc_profile() -> Vec<u8> {
    use std::sync::OnceLock;
    static SRGB: OnceLock<Vec<u8>> = OnceLock::new();
    SRGB.get_or_init(build_srgb_icc).clone()
}

/// Get the sRGB ICC profile bytes (non-cached, no_std version).
#[cfg(not(feature = "std"))]
pub fn srgb_icc_profile() -> Vec<u8> {
    build_srgb_icc()
}

fn build_display_p3_icc() -> Vec<u8> {
    synthesize_icc_from_cicp(zencodec::Cicp::new(12, 13, 0, true))
        .expect("Display-P3 CICP (12/13/0/full) has a built-in ICC profile")
}

/// Get a canonical Display-P3 matrix+TRC ICC profile (CICP 12/13/0/full).
///
/// Cached after first call.
#[cfg(feature = "std")]
pub fn display_p3_icc_profile() -> Vec<u8> {
    use std::sync::OnceLock;
    static P3: OnceLock<Vec<u8>> = OnceLock::new();
    P3.get_or_init(build_display_p3_icc).clone()
}

/// Get a canonical Display-P3 matrix+TRC ICC profile (non-cached, `no_std` version).
#[cfg(not(feature = "std"))]
pub fn display_p3_icc_profile() -> Vec<u8> {
    build_display_p3_icc()
}

// ─── Structural sRGB detection ───

/// Largest per-channel difference, in 16-bit code values, for an RGB profile
/// to count as sRGB-equivalent: 0.002 of full scale (131 of 65535). Vendor
/// sRGB variants round their colorants and curves well inside this.
const SRGB_EQUIVALENCE_TOLERANCE: u16 = 131;

/// Check if an ICC profile is sRGB-equivalent by transforming probe colors.
///
/// Parses the profile with Little CMS, builds a transform to sRGB, and runs a
/// 6×6×6 grid of RGB colors through it. The profile is sRGB-equivalent when
/// every channel of every probe lands within 0.002 of full scale of its input,
/// which tests primaries and tone curves together. Catches vendor sRGB
/// variants (Canon, Sony, etc.) that have different bytes but identical color
/// behavior. Non-RGB and unparseable profiles return `false`.
pub fn is_srgb_icc_structural(icc_bytes: &[u8]) -> bool {
    use lcms::api::{ColorSpace, Format, Plan, Profile};
    let Ok(src) = Profile::open(icc_bytes) else {
        return false;
    };
    if src.color_space() != ColorSpace::Rgb {
        return false;
    }
    let Ok(plan) = Plan::new(&src, &Profile::srgb(), Format::RGB_16, Format::RGB_16) else {
        return false;
    };
    const STEPS: [u16; 6] = [0, 13107, 26214, 39321, 52428, 65535];
    let mut input = Vec::with_capacity(STEPS.len().pow(3) * 6);
    for &r in &STEPS {
        for &g in &STEPS {
            for &b in &STEPS {
                for v in [r, g, b] {
                    input.extend_from_slice(&v.to_ne_bytes());
                }
            }
        }
    }
    let mut output = vec![0u8; input.len()];
    plan.transform(&input, &mut output);
    input
        .as_chunks::<2>()
        .0
        .iter()
        .zip(output.as_chunks::<2>().0.iter())
        .all(|(&a, &b)| {
            let a = u16::from_ne_bytes(a);
            let b = u16::from_ne_bytes(b);
            a.abs_diff(b) <= SRGB_EQUIVALENCE_TOLERANCE
        })
}

/// Determine whether an ICC profile should be treated as sRGB based on CMS mode.
///
/// - `Compat`: normalized-hash lookup of known sRGB profiles (fast).
/// - `SceneReferred`: structural comparison of primaries + TRC curves.
pub fn is_srgb_for_mode(icc_bytes: &[u8], mode: CmsMode) -> bool {
    match mode {
        CmsMode::Compat => crate::icc_profile_is_srgb(icc_bytes),
        CmsMode::SceneReferred => is_srgb_icc_structural(icc_bytes),
    }
}

// ─── PNG color chunk parsing ───

/// Color metadata extracted from PNG chunks.
#[derive(Clone, Debug, Default)]
pub struct PngColorInfo {
    /// gAMA value (scaled by 100000). E.g., 45455 = gamma 0.45455.
    pub gamma: Option<u32>,
    /// cHRM chromaticities [white_x, white_y, red_x, red_y, green_x, green_y, blue_x, blue_y],
    /// each scaled by 100000.
    pub chromaticities: Option<[u32; 8]>,
    /// Whether an sRGB chunk is present.
    pub has_srgb_chunk: bool,
    /// cICP chunk values, if present.
    pub cicp: Option<zencodec::Cicp>,
    /// Whether an iCCP chunk is present (ICC profile handled separately).
    pub has_iccp_chunk: bool,
}

/// Parse PNG color-related chunks from raw PNG bytes.
///
/// Scans for gAMA, cHRM, sRGB, cICP, and iCCP chunks before the first IDAT.
/// Does not parse the full PNG -- stops at IDAT/IEND.
pub fn parse_png_color_chunks(data: &[u8]) -> PngColorInfo {
    let mut info = PngColorInfo::default();

    if data.len() < 8 || &data[0..8] != b"\x89PNG\r\n\x1a\n" {
        return info;
    }
    let mut pos = 8;
    while pos + 8 <= data.len() {
        let len =
            u32::from_be_bytes([data[pos], data[pos + 1], data[pos + 2], data[pos + 3]]) as usize;
        let chunk_type = &data[pos + 4..pos + 8];
        let chunk_data_start = pos + 8;
        let chunk_end = chunk_data_start + len + 4; // +4 for CRC
        if chunk_end > data.len() {
            break;
        }

        match chunk_type {
            b"gAMA" if len == 4 => {
                info.gamma = Some(u32::from_be_bytes([
                    data[chunk_data_start],
                    data[chunk_data_start + 1],
                    data[chunk_data_start + 2],
                    data[chunk_data_start + 3],
                ]));
            }
            b"cHRM" if len == 32 => {
                let d = &data[chunk_data_start..];
                let r =
                    |off: usize| u32::from_be_bytes([d[off], d[off + 1], d[off + 2], d[off + 3]]);
                info.chromaticities = Some([r(0), r(4), r(8), r(12), r(16), r(20), r(24), r(28)]);
            }
            b"sRGB" => {
                info.has_srgb_chunk = true;
            }
            b"iCCP" => {
                info.has_iccp_chunk = true;
            }
            b"cICP" if len == 4 => {
                info.cicp = Some(zencodec::Cicp::new(
                    data[chunk_data_start],
                    data[chunk_data_start + 1],
                    data[chunk_data_start + 2],
                    data[chunk_data_start + 3] != 0,
                ));
            }
            b"IDAT" | b"IEND" => break,
            _ => {}
        }
        pos = chunk_end;
    }
    info
}

// ─── ICC profile synthesis ───

/// Synthesize an ICC profile from PNG gAMA and optional cHRM metadata.
///
/// Returns `None` if:
/// - The gamma value is in the neutral sRGB range (0.4318..0.4773) with sRGB primaries
///   (no transform needed -- the image is effectively sRGB).
/// - The profile cannot be encoded.
///
/// The neutral range is Chrome/Skia's threshold: `gamma * 2.2` within +/-0.05 of 1.0.
pub fn synthesize_icc_from_gama(
    gamma_scaled: u32,
    chromaticities: &Option<[u32; 8]>,
) -> Option<Vec<u8>> {
    let gamma_f = gamma_scaled as f64 / 100000.0;
    let neutral_low = 0.4318;
    let neutral_high = 0.4773;

    let chrm_is_srgb = chromaticities.is_none_or(|c| {
        let srgb = [31270u32, 32900, 64000, 33000, 30000, 60000, 15000, 6000];
        c.iter()
            .zip(srgb.iter())
            .all(|(a, b)| (*a as i64 - *b as i64).unsigned_abs() < 1000)
    });

    if gamma_f >= neutral_low && gamma_f <= neutral_high && chrm_is_srgb {
        return None;
    }

    use lcms::api::{CiexyY, CiexyYTriple, D65, Profile, REC709_PRIMARIES, ToneCurve};

    let display_gamma = 1.0 / gamma_f;
    let (white, primaries) = match chromaticities {
        Some(c) if !chrm_is_srgb => {
            let xy = |x: u32, y: u32| CiexyY {
                x: x as f64 / 100000.0,
                y: y as f64 / 100000.0,
                Y: 1.0,
            };
            (
                xy(c[0], c[1]),
                CiexyYTriple {
                    Red: xy(c[2], c[3]),
                    Green: xy(c[4], c[5]),
                    Blue: xy(c[6], c[7]),
                },
            )
        }
        _ => (D65, REC709_PRIMARIES),
    };
    let trc = ToneCurve::gamma(display_gamma).ok()?;
    Profile::rgb(&white, &primaries, [&trc, &trc, &trc])
        .ok()?
        .save()
        .ok()
}

/// Synthesize an ICC profile for CICP code points.
///
/// Delegates to [`zenpixels_convert::icc_profiles::SynthesizedIcc::for_cicp`] —
/// the bundled, transfer-aware profile set covering the full assigned H.273
/// grid with no CMS.
///
/// Returns `None` when no source profile should be used for an ICC→sRGB
/// transform:
/// - PQ (16) / HLG (18) transfers — HDR needs scene-referred handling
///   (tone-mapping), not a naive ICC-to-ICC transform to SDR sRGB, even
///   though the bundle carries PQ/HLG profiles for *tagging* output.
/// - The sRGB/BT.709 default family (primaries 1/2 × transfer 1/2/13) —
///   already sRGB for transform purposes, no profile needed.
/// - Code points outside the assigned H.273 grid.
pub fn synthesize_icc_from_cicp(cicp: zencodec::Cicp) -> Option<Vec<u8>> {
    if matches!(cicp.transfer_characteristics, 16 | 18) {
        return None;
    }
    match zenpixels_convert::icc_profiles::SynthesizedIcc::for_cicp(cicp) {
        zenpixels_convert::icc_profiles::SynthesizedIcc::Profile(bytes) => Some(bytes.into_owned()),
        _ => None,
    }
}

// ─── Transform decision helpers ───

/// Determine the ICC transform needed to convert a source to sRGB.
///
/// Returns `Some((src_icc, dst_icc))` when a transform is needed, or `None`
/// when the source is already sRGB (no transform needed).
///
/// When both an ICC profile and CICP are present, the decoder's
/// [`color_authority`](zencodec::decode::SourceColor::color_authority) decides
/// which one describes the pixels: a PNG's cICP outranks its iCCP (PNG 3rd
/// edition §4.3), as Chromium, Firefox, ImageIO and zen's decode do
/// (reader-compatibility matrix, imazen/zencodec#132).
///
/// For PNG sources, also checks gAMA/cHRM/cICP chunks if no ICC profile is
/// embedded.
pub fn srgb_transform_icc(
    source_color: &zencodec::decode::SourceColor,
    raw_data: Option<&[u8]>,
    mode: CmsMode,
) -> Option<(Vec<u8>, Vec<u8>)> {
    let dst_icc = srgb_icc_profile();

    // 0. Resolve CICP vs ICC using ColorAuthority::select (imazen/zenpipe#115).
    // When CICP is authoritative, check it first; if no ICC profile can be
    // synthesized for that CICP (e.g. PQ/HLG or unknown code points), fall back
    // to any embedded ICC profile.
    enum PrimaryColor<'a> {
        Cicp(zencodec::Cicp),
        Icc(&'a [u8]),
    }

    let icc_non_empty = source_color
        .icc_profile
        .as_deref()
        .filter(|b| !b.is_empty());
    match source_color.color_authority.select(
        icc_non_empty.map(PrimaryColor::Icc),
        source_color.cicp.map(PrimaryColor::Cicp),
    ) {
        Some(PrimaryColor::Cicp(cicp_val)) => {
            if cicp_val.color_primaries == 1 && cicp_val.transfer_characteristics == 13 {
                return None; // sRGB via CICP
            }
            if let Some(src_icc) = synthesize_icc_from_cicp(cicp_val) {
                return Some((src_icc, dst_icc));
            }
            // A CICP no profile can be built for: fall back to the ICC.
            if let Some(icc) = icc_non_empty {
                if is_srgb_for_mode(icc, mode) {
                    return None;
                }
                return Some((icc.to_vec(), dst_icc));
            }
        }
        Some(PrimaryColor::Icc(icc)) => {
            if is_srgb_for_mode(icc, mode) {
                return None; // Already sRGB
            }
            return Some((icc.to_vec(), dst_icc));
        }
        None => {}
    }

    // 3. For PNG: parse raw bytes for gAMA/cHRM/cICP chunks.
    if let Some(data) = raw_data {
        return png_srgb_transform_icc(data, mode);
    }

    // 4. No color info -- assume sRGB.
    None
}

/// Determine the ICC transform needed for a PNG source based on its chunks.
///
/// PNG 3rd Ed precedence: cICP > iCCP > sRGB > gAMA+cHRM > assume sRGB.
/// iCCP is handled by the ICC profile path. This handles cICP and gAMA+cHRM.
///
/// `honor_gama_only` controls whether gAMA without cHRM triggers a transform.
/// When false (default), gAMA-only is ignored (matching Chrome/Firefox behavior
/// for most PNGs). When true, gAMA-only uses assumed sRGB primaries.
pub fn png_srgb_transform_icc(data: &[u8], _mode: CmsMode) -> Option<(Vec<u8>, Vec<u8>)> {
    png_srgb_transform_icc_ex(data, false)
}

/// Extended PNG transform with control over gAMA-only behavior.
pub fn png_srgb_transform_icc_ex(data: &[u8], honor_gama_only: bool) -> Option<(Vec<u8>, Vec<u8>)> {
    let info = parse_png_color_chunks(data);
    let dst_icc = srgb_icc_profile();

    // cICP takes highest precedence.
    if let Some(cicp) = info.cicp {
        if cicp.transfer_characteristics == 13 && cicp.color_primaries == 1 {
            return None; // sRGB
        }
        if let Some(src_icc) = synthesize_icc_from_cicp(cicp) {
            return Some((src_icc, dst_icc));
        }
        return None; // Unrecognized CICP -- skip
    }

    // iCCP chunk present means ICC profile handled by the caller.
    if info.has_iccp_chunk {
        return None;
    }

    // sRGB chunk -> already sRGB.
    if info.has_srgb_chunk {
        return None;
    }

    let gamma = match info.gamma {
        Some(g) if g > 0 => g,
        _ => return None,
    };

    // Validate cHRM: reject degenerate chromaticities (y=0 causes division by zero).
    if let Some(ref c) = info.chromaticities
        && c.iter().enumerate().any(|(i, v)| i % 2 == 1 && *v == 0)
    {
        return None;
    }

    // gAMA-only without cHRM is ignored unless honor_gama_only is set.
    if info.chromaticities.is_none() && !honor_gama_only {
        return None;
    }

    let src_icc = synthesize_icc_from_gama(gamma, &info.chromaticities)?;
    Some((src_icc, dst_icc))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A PNG whose cICP (Display P3) and iCCP (Adobe RGB) disagree converts
    /// from the cICP, as PNG-3 §4.3 orders and zen's decode reports through
    /// the colour authority; with ICC authority the ICC is used.
    #[test]
    fn cicp_authority_outranks_a_disagreeing_icc() {
        use zencodec::Cicp;
        use zencodec::decode::ColorAuthority;
        let adobe = zenpixels_convert::icc_profiles::ADOBE_RGB.to_vec();
        let both = zencodec::decode::SourceColor::default()
            .with_cicp(Cicp::DISPLAY_P3)
            .with_icc_profile(adobe.clone());
        let (src, _) = srgb_transform_icc(
            &both.clone().with_color_authority(ColorAuthority::Cicp),
            None,
            CmsMode::SceneReferred,
        )
        .expect("P3 needs a transform");
        assert_eq!(src, synthesize_icc_from_cicp(Cicp::DISPLAY_P3).unwrap());
        assert_ne!(src, adobe);
        let (src, _) = srgb_transform_icc(
            &both.with_color_authority(ColorAuthority::Icc),
            None,
            CmsMode::SceneReferred,
        )
        .expect("Adobe RGB needs a transform");
        assert_eq!(src, adobe);
        // A CICP authority that says sRGB needs no transform, whatever the ICC.
        let srgb = zencodec::decode::SourceColor::default()
            .with_cicp(Cicp::SRGB)
            .with_icc_profile(zenpixels_convert::icc_profiles::ADOBE_RGB.to_vec())
            .with_color_authority(ColorAuthority::Cicp);
        assert!(srgb_transform_icc(&srgb, None, CmsMode::SceneReferred).is_none());
    }

    #[test]
    fn srgb_icc_profile_is_valid() {
        let profile = srgb_icc_profile();
        assert!(!profile.is_empty());
        // Should parse back as an RGB profile.
        let parsed = lcms::api::Profile::open(&profile).unwrap();
        assert_eq!(parsed.color_space(), lcms::api::ColorSpace::Rgb);
    }

    #[test]
    fn srgb_icc_detected_structurally() {
        let profile = srgb_icc_profile();
        assert!(is_srgb_icc_structural(&profile));
    }

    #[test]
    fn non_srgb_not_detected() {
        // Empty profile
        assert!(!is_srgb_icc_structural(&[]));
        // Random bytes
        assert!(!is_srgb_icc_structural(&[1, 2, 3, 4]));
    }

    #[test]
    fn neutral_gamma_returns_none() {
        // gamma = 0.45455 (sRGB neutral), no cHRM
        let result = synthesize_icc_from_gama(45455, &None);
        assert!(result.is_none());
    }

    #[test]
    fn non_neutral_gamma_returns_profile() {
        // gamma = 0.22727 (2.2 display gamma)
        let result = synthesize_icc_from_gama(22727, &None);
        assert!(result.is_some());
        let profile = result.unwrap();
        assert!(!profile.is_empty());
    }

    #[test]
    fn cicp_srgb_synthesizes_nothing() {
        // The bundled synthesis never fabricates an sRGB profile (the
        // sRGB/BT.709 default family answers NotNeeded) — callers treat
        // None as "no transform needed".
        let result = synthesize_icc_from_cicp(zencodec::Cicp::new(1, 13, 0, true));
        assert!(result.is_none());
    }

    #[test]
    fn cicp_bt2020_returns_profile() {
        let result = synthesize_icc_from_cicp(zencodec::Cicp::new(9, 1, 0, true));
        assert!(result.is_some());
    }

    #[test]
    fn cicp_pq_returns_none() {
        // PQ needs scene-referred handling, never a naive ICC transform.
        let result = synthesize_icc_from_cicp(zencodec::Cicp::new(9, 16, 0, true));
        assert!(result.is_none());
    }

    #[test]
    fn png_parsing_minimal() {
        // Valid PNG header + IHDR + IEND, no color chunks
        let mut png = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
        // IHDR chunk (13 bytes data)
        png.extend_from_slice(&[0, 0, 0, 13]); // length
        png.extend_from_slice(b"IHDR");
        png.extend_from_slice(&[0, 0, 0, 1]); // width=1
        png.extend_from_slice(&[0, 0, 0, 1]); // height=1
        png.push(8); // bit depth
        png.push(2); // color type (RGB)
        png.extend_from_slice(&[0, 0, 0]); // compression, filter, interlace
        png.extend_from_slice(&[0, 0, 0, 0]); // CRC (fake)
        // IEND
        png.extend_from_slice(&[0, 0, 0, 0]);
        png.extend_from_slice(b"IEND");
        png.extend_from_slice(&[0, 0, 0, 0]); // CRC

        let info = parse_png_color_chunks(&png);
        assert!(info.gamma.is_none());
        assert!(info.chromaticities.is_none());
        assert!(!info.has_srgb_chunk);
        assert!(info.cicp.is_none());
    }

    #[test]
    fn cms_mode_default_is_compat() {
        assert_eq!(CmsMode::default(), CmsMode::Compat);
    }
}
