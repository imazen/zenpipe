//! HDR → SDR tone mapping for targets that carry neither HDR nor CICP
//! (feature `tonemap`).
//!
//! [`crate::color_fit`] converts pixels to sRGB when a target can't carry
//! their colour, but a PQ or HLG source can't be converted that way: the
//! samples go far past SDR white, and `zenpixels-convert` refuses the
//! conversion without a peak (`HdrSourceRequiresPeak`). Writing the HDR code
//! values as they are would show them as sRGB, much too dark and flat. This
//! module tone-maps them instead.
//!
//! # When it runs
//!
//! The request leaves [`ToneMapPolicy::Bt2408`], the default, in place. The source colour is PQ or HLG, read from the metadata's CICP, from an
//! ICC profile that names such a CICP, or (with no colour description at
//! all) from the pixel descriptor's transfer. The target declares neither
//! `EncodeCapabilities::hdr()` nor `cicp()`. That covers JPEG, WebP, GIF,
//! BMP and TIFF; PNG (cICP), AVIF, JPEG XL, HEIC and PNM (which writes
//! float PFM) keep the HDR pixels and their description.
//!
//! # Operator
//!
//! ITU-R BT.2408 EETF ([`zentone::Bt2408`], YRGB space with the
//! source primaries' luma), mapping the content peak onto a 203-nit display
//! peak: BT.2408 HDR reference white is SDR white (sRGB 255). Then the
//! source primaries convert to BT.709 with a hue-preserving soft clip, and
//! the result is sRGB-encoded 8-bit.
//!
//! PQ samples decode to absolute luminance (1.0 = 10 000 nits) and are scaled
//! so that 1.0 is the content peak, the unit the EETF works in. HLG is
//! scene-referred: it goes through the BT.2100 OOTF for the 1000-nit
//! reference display, which then is its content peak.
//!
//! # Content peak (PQ)
//!
//! The source's MaxCLL, else the mastering display's maximum luminance, else
//! 1000 nits, identically for whole images and every streaming strip. Pixel
//! measurements never alter rendering. Peaks are clamped to 203–10,000 nits.

use alloc::string::{String, ToString};
use alloc::sync::Arc;
use alloc::vec::Vec;

use zencodec::Metadata;
use zencodec::encode::EncodeCapabilities;
use zenpixels::{
    AlphaMode, ChannelOrder, Cicp, ColorSpace, DiffuseWhite, HlgMode, HlgRendering, Nits, PixelBuf,
    PixelFormat, PixelView, Primaries, SampleType, SignalRange, Transfer,
};
use zenpixels_convert::{ConvertPolicy, RowPlan};

/// How the HDR content peak luminance is determined when tone-mapping PQ sources.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub enum ToneMapPeak {
    /// Use declared metadata (`MaxCLL`, else mastering display max, else 1000 nits).
    /// Identical across one-shot and streaming strip encodes. Default.
    #[default]
    Declared,
    /// Measure peak luminance from the input pixels on one-shot encodes
    /// (`zenpixels_convert::measure_content_light_level`), falling back to
    /// [`Declared`](Self::Declared) on streaming strips or if measurement fails.
    Measured,
    /// Use an explicit fixed peak luminance in cd/m² (clamped to 203–10,000 nits).
    Fixed(Nits),
}

/// What to do with HDR pixels for an SDR-only target.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum ToneMapPolicy {
    /// Keep the color fitting contract, including its errors: HDR pixels for an
    /// SDR-only target are refused.
    Preserve,
    /// BT.2408 EETF onto 203-nit SDR white, followed by BT.709 gamut
    /// conversion, soft clipping and sRGB 8-bit encoding. PQ peak is MaxCLL,
    /// else mastering-display maximum, else 1000 nits; both encode paths use
    /// the same fallback. HLG uses the 1000-nit BT.2100 reference display.
    /// Strict encode policy still refuses HDR rendering. This is the default.
    #[default]
    Bt2408,
}

// Inputs accepted by the tone-map adapter, before the codec's own format
// negotiation. Advertising only native SDR formats would make TranscodeSink
// try HDR-to-SDR conversion before this adapter can apply the request policy.
const fn streaming_input(index: usize) -> PixelFormat {
    match index {
        0 => return PixelFormat::RGB8_SRGB,
        1 => return PixelFormat::RGBA8_SRGB,
        _ => {}
    }
    let layouts = [
        zenpixels::SampleLayout::RGBF32,
        zenpixels::SampleLayout::RGBAF32,
        zenpixels::SampleLayout::RGB16,
        zenpixels::SampleLayout::RGBA16,
    ];
    // Unknown interpretations match exactly. Keep SDR entries before HDR
    // so that an inexact match cannot prefer an HDR transfer over SDR.
    let transfers = [
        Transfer::Unknown,
        Transfer::Srgb,
        Transfer::Linear,
        Transfer::Pq,
        Transfer::Hlg(HlgMode::Scene),
    ];
    let primaries = [
        Primaries::Unknown,
        Primaries::Bt709,
        Primaries::DisplayP3,
        Primaries::Bt2020,
    ];
    let index = index - 2;
    let layout = layouts[index / (transfers.len() * primaries.len())];
    let alpha = if layout.order().has_alpha_slot() {
        AlphaMode::Straight
    } else {
        AlphaMode::None
    };
    PixelFormat::new_const(
        layout,
        ColorSpace::rgb(
            primaries[index % primaries.len()],
            transfers[(index / primaries.len()) % transfers.len()],
            SignalRange::Full,
            alpha,
            None,
        ),
    )
}

macro_rules! streaming_inputs_array {
    ($($idx:literal),* $(,)?) => {
        &[$(streaming_input($idx)),*]
    };
}

pub(crate) const STREAMING_INPUTS: &[PixelFormat] = streaming_inputs_array!(
    0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15, 16, 17, 18, 19, 20, 21, 22, 23, 24, 25,
    26, 27, 28, 29, 30, 31, 32, 33, 34, 35, 36, 37, 38, 39, 40, 41, 42, 43, 44, 45, 46, 47, 48, 49,
    50, 51, 52, 53, 54, 55, 56, 57, 58, 59, 60, 61, 62, 63, 64, 65, 66, 67, 68, 69, 70, 71, 72, 73,
    74, 75, 76, 77, 78, 79, 80, 81,
);

/// SDR white in nits: BT.2408 HDR reference white, mapped to sRGB 255.
pub(crate) const SDR_WHITE_NITS: f32 = 203.0;
/// PQ content peak when nothing better is known: the HDR10 baseline.
pub(crate) const DEFAULT_PQ_PEAK_NITS: f32 = 1000.0;
/// HLG reference display peak (BT.2100), the peak after the OOTF.
pub(crate) const HLG_REFERENCE_PEAK_NITS: f32 = 1000.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HdrTransfer {
    Pq,
    Hlg,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HdrPrimaries {
    Bt709,
    DisplayP3,
    Bt2020,
}

/// The colour an HDR source is in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HdrSource {
    pub(crate) transfer: HdrTransfer,
    pub(crate) primaries: HdrPrimaries,
}

impl HdrSource {
    /// `Some` for a PQ (16) or HLG (18) transfer. Primaries other than
    /// BT.709, Display P3 or BT.2020 are kept as an error for the conversion
    /// to report, so the source is never silently treated as SDR.
    fn from_cicp(c: Cicp) -> Option<Result<Self, String>> {
        let transfer = match c.transfer_characteristics {
            16 => HdrTransfer::Pq,
            18 => HdrTransfer::Hlg,
            _ => return None,
        };
        if c.matrix_coefficients != 0 || !c.full_range {
            return Some(Err(
                "tone mapping needs full-range RGB CICP (matrix 0)".into()
            ));
        }
        Some(match c.color_primaries {
            1 => Ok(Self {
                transfer,
                primaries: HdrPrimaries::Bt709,
            }),
            12 => Ok(Self {
                transfer,
                primaries: HdrPrimaries::DisplayP3,
            }),
            9 => Ok(Self {
                transfer,
                primaries: HdrPrimaries::Bt2020,
            }),
            p => Err(alloc::format!(
                "tone mapping supports BT.709, Display P3 and BT.2020 primaries, not CICP primaries {p}"
            )),
        })
    }

    fn from_format(d: &PixelFormat) -> Option<Result<Self, String>> {
        let ColorSpace::Rgb {
            primaries,
            transfer,
            ..
        } = *d.color()
        else {
            return None;
        };
        let transfer = match transfer {
            Transfer::Pq => HdrTransfer::Pq,
            Transfer::Hlg(HlgMode::Scene) => HdrTransfer::Hlg,
            Transfer::Hlg(HlgMode::Display(_)) => {
                return Some(Err(
                    "tone mapping expects scene-referred HLG, not display-rendered HLG".into(),
                ));
            }
            _ => return None,
        };
        Some(match primaries {
            Primaries::Bt709 => Ok(Self {
                transfer,
                primaries: HdrPrimaries::Bt709,
            }),
            Primaries::DisplayP3 => Ok(Self {
                transfer,
                primaries: HdrPrimaries::DisplayP3,
            }),
            Primaries::Bt2020 => Ok(Self {
                transfer,
                primaries: HdrPrimaries::Bt2020,
            }),
            p => Err(alloc::format!(
                "tone mapping supports BT.709, Display P3 and BT.2020 primaries, not {p:?}"
            )),
        })
    }
}

/// A decision to tone-map an encode to sRGB.
#[derive(Clone, Debug)]
pub(crate) struct ToneMapPlan {
    /// The source colour; `None` takes it from the pixels' format (the
    /// metadata describes no colour).
    pub(crate) source: Option<Result<HdrSource, String>>,
    /// The content peak the metadata gives (MaxCLL, else mastering peak).
    pub(crate) metadata_peak_nits: Option<f32>,
    /// Caller's peak-selection policy.
    pub(crate) peak_mode: ToneMapPeak,
    /// The metadata to encode with: the colour description and HDR
    /// luminance metadata removed, since the pixels are sRGB now.
    pub(crate) metadata: Option<Metadata>,
    strict: bool,
    icc_authority: bool,
    native_alpha: bool,
}

impl ToneMapPlan {
    /// Refuses rendered rows that are translucent for a format with no alpha. Encoding
    /// would drop alpha that matters, and a matte would have to follow tone mapping.
    pub(crate) fn check_alpha(&self, rendered: &PixelView<'_>) -> Result<(), String> {
        let translucent = !self.native_alpha
            && rendered.format().layout().order().has_alpha_slot()
            && (0..rendered.height()).any(|y| {
                let row = rendered.row(y).as_chunks::<4>().0;
                row.iter().any(|px| px[3] != 255)
            });
        if translucent {
            return Err("translucent HDR for a format with no alpha needs a matte".to_string());
        }
        Ok(())
    }

    /// The source for `desc`'s pixels, or `None` when they aren't HDR.
    pub(crate) fn source_for(&self, desc: &PixelFormat) -> Option<Result<HdrSource, String>> {
        let source = match &self.source {
            Some(s) => Some(s.clone()),
            None if self.icc_authority => {
                // An unknown ICC remains authoritative. A PQ/HLG format
                // cannot authorize replacing its transform with guessed CICP.
                HdrSource::from_format(desc).map(|_| {
                    Err("HDR ICC profile cannot be rendered by the supported matrix/TRC tone-map path".into())
                })
            }
            None => HdrSource::from_format(desc),
        };
        if source.is_some() && self.strict {
            return Some(Err("strict encode policy refuses HDR tone mapping".into()));
        }
        source
    }

    /// Shared content peak for every encode path and chunk size.
    pub(crate) fn peak(&self, source: HdrSource) -> f32 {
        match source.transfer {
            HdrTransfer::Hlg => HLG_REFERENCE_PEAK_NITS,
            HdrTransfer::Pq => match self.peak_mode {
                ToneMapPeak::Fixed(nits) => sanitize_peak(nits.nits()),
                ToneMapPeak::Declared | ToneMapPeak::Measured => {
                    self.metadata_peak_nits.unwrap_or(DEFAULT_PQ_PEAK_NITS)
                }
            },
        }
    }
}

/// Tone-map a one-shot encode's `pixels` when [`plan`] says so and they are
/// HDR: the sRGB pixels and the metadata to encode with. `None`: encode as
/// they are.
#[allow(dead_code)]
pub(crate) fn one_shot(
    pixels: &PixelView<'_>,
    metadata: Option<&Metadata>,
    caps: &EncodeCapabilities,
    policy: ToneMapPolicy,
    strict: bool,
) -> Result<Option<(PixelBuf, Option<Metadata>)>, String> {
    one_shot_with_peak(
        pixels,
        metadata,
        caps,
        false,
        policy,
        ToneMapPeak::Declared,
        strict,
    )
}

/// Like [`one_shot`], honoring an explicit [`ToneMapPeak`] strategy and an
/// optional `sdr_only_mode` override for codecs whose static capabilities
/// advertise CICP/HDR (e.g. PNG) when the active mode is 8-bit SDR only
/// (e.g. lossy palette PNG).
pub(crate) fn one_shot_with_peak(
    pixels: &PixelView<'_>,
    metadata: Option<&Metadata>,
    caps: &EncodeCapabilities,
    sdr_only_mode: bool,
    policy: ToneMapPolicy,
    peak_mode: ToneMapPeak,
    strict: bool,
) -> Result<Option<(PixelBuf, Option<Metadata>)>, String> {
    let Some(plan) = plan_with_peak(metadata, caps, sdr_only_mode, policy, peak_mode, strict)
    else {
        return Ok(None);
    };
    let Some(source) = plan.source_for(pixels.format()) else {
        return Ok(None);
    };
    let source = source?;
    let peak = match (source.transfer, peak_mode) {
        (HdrTransfer::Pq, ToneMapPeak::Measured) => {
            let primaries = match source.primaries {
                HdrPrimaries::Bt709 => Primaries::Bt709,
                HdrPrimaries::DisplayP3 => Primaries::DisplayP3,
                HdrPrimaries::Bt2020 => Primaries::Bt2020,
            };
            let src_desc = PixelFormat::new(
                pixels.format().layout(),
                ColorSpace::rgb(
                    primaries,
                    Transfer::Pq,
                    SignalRange::Full,
                    pixels.format().color().alpha(),
                    None,
                ),
            );
            let measured = src_desc
                .ok()
                .and_then(|d| pixels.clone().with_format(d).ok())
                .and_then(|v| {
                    zenpixels_convert::measure_content_light_level(
                        &v,
                        DiffuseWhite::BT2408,
                        Some(HlgRendering::REFERENCE_1000_NIT),
                        zenpixels_convert::LightLevelMethod::MaxRgb,
                    )
                    .ok()
                })
                .map(|cll| cll.max_content_light_level)
                .filter(|&m| m > 0)
                .map(|m| sanitize_peak(f32::from(m)));
            measured.unwrap_or_else(|| plan.peak(source))
        }
        _ => plan.peak(source),
    };
    let buf = tone_map_to_srgb8(pixels, source, peak)?;
    plan.check_alpha(&buf.as_view())?;
    Ok(Some((buf, plan.metadata)))
}

/// Whether a target with `caps` (and optional `sdr_only_mode` override) gets
/// tone-mapped pixels: either it can carry neither HDR nor CICP, or the active
/// encode mode is SDR-only (such as lossy palette PNG).
pub(crate) fn target_needs_tone_map(caps: &EncodeCapabilities, sdr_only_mode: bool) -> bool {
    sdr_only_mode || (!caps.hdr() && !caps.cicp())
}

/// Decide whether to tone-map an encode with `metadata` to a target with
/// `caps`. `None`: the target carries HDR, or the metadata describes a
/// colour that isn't HDR (the pixels' format is then not consulted:
/// the metadata is the authority).
#[allow(dead_code)]
pub(crate) fn plan(
    metadata: Option<&Metadata>,
    caps: &EncodeCapabilities,
    policy: ToneMapPolicy,
    strict: bool,
) -> Option<ToneMapPlan> {
    plan_with_peak(metadata, caps, false, policy, ToneMapPeak::Declared, strict)
}

/// Like [`plan`], honoring an explicit [`ToneMapPeak`] strategy and an
/// optional `sdr_only_mode` override.
pub(crate) fn plan_with_peak(
    metadata: Option<&Metadata>,
    caps: &EncodeCapabilities,
    sdr_only_mode: bool,
    policy: ToneMapPolicy,
    peak_mode: ToneMapPeak,
    strict: bool,
) -> Option<ToneMapPlan> {
    if policy == ToneMapPolicy::Preserve || !target_needs_tone_map(caps, sdr_only_mode) {
        return None;
    }
    let source = match metadata {
        Some(meta) => match (&meta.icc_profile, meta.cicp) {
            (Some(icc), _) => {
                if zenpixels::icc::IccIdentification::is_common_srgb(icc) {
                    return None;
                }
                #[cfg(feature = "cms")]
                if crate::cms::is_srgb_icc_structural(icc) {
                    return None;
                }
                match zenpixels::icc::IccIdentification::from_icc(icc)
                    .and_then(|id| id.to_cicp().map(|c| (id, c)))
                {
                    Some((id, cicp)) => {
                        let source = HdrSource::from_cicp(cicp)?;
                        if id.valid_use()
                            != zenpixels::icc::IdentificationUse::MatrixTrcSubstitution
                            && meta.cicp != Some(cicp)
                        {
                            Some(Err("HDR ICC profile requires a full color transform; CICP substitution is not valid".into()))
                        } else {
                            Some(source)
                        }
                    }
                    None => {
                        // A CICP tag alone does not prove the ICC transform
                        // is substitutable, unless container metadata carries
                        // the matching authoritative CICP (e.g. PNG cICP
                        // paired with a compatibility iCCP).
                        Cicp::from_icc(icc).and_then(|icc_cicp| {
                            let source = HdrSource::from_cicp(icc_cicp)?;
                            if meta.cicp == Some(icc_cicp) {
                                Some(source)
                            } else {
                                Some(Err("HDR ICC profile requires a full color transform; CICP substitution is not valid".into()))
                            }
                        })
                    }
                }
            }
            (None, Some(cicp)) => Some(HdrSource::from_cicp(cicp)?),
            (None, None) => None,
        },
        None => None,
    };
    let metadata_peak_nits = metadata.and_then(metadata_peak_nits);
    let metadata_has_icc = metadata.is_some_and(|m| m.icc_profile.is_some());
    // With no color description the descriptor is resolved when pixels
    // arrive. Do not retain HDR luminance metadata on the possible SDR result;
    // non-color metadata remains intact.
    let metadata = metadata.map(|m| {
        let mut out = m.clone();
        if source.is_some() {
            out.icc_profile = None;
            out.cicp = None;
        }
        out.content_light_level = None;
        out.mastering_display = None;
        out
    });
    Some(ToneMapPlan {
        source,
        metadata_peak_nits,
        peak_mode,
        metadata,
        strict,
        icc_authority: metadata_has_icc,
        native_alpha: caps.native_alpha(),
    })
}

/// MaxCLL when present and non-zero, else the mastering display's peak.
fn metadata_peak_nits(meta: &Metadata) -> Option<f32> {
    let cll = meta
        .content_light_level
        .map(|c| c.max_content_light_level)
        .filter(|&m| m > 0)
        .map(f32::from);
    let mastering = meta
        .mastering_display
        .map(|m| m.max_luminance)
        .filter(|m| m.is_finite() && *m > 0.0);
    cll.or(mastering).map(sanitize_peak)
}

/// Keep a peak inside the range the EETF handles: at least SDR white (a
/// dimmer peak passes through unchanged anyway) and at most PQ's 10 000.
fn sanitize_peak(nits: f32) -> f32 {
    if nits.is_finite() {
        nits.clamp(SDR_WHITE_NITS, 10_000.0)
    } else {
        DEFAULT_PQ_PEAK_NITS
    }
}

/// Validate that `desc` is an HDR sample layout supported by [`tone_map_to_srgb8`].
fn validate_layout(desc: &PixelFormat) -> Result<bool, String> {
    match desc.layout().sample() {
        SampleType::F32 | SampleType::U16 => {}
        t => {
            return Err(alloc::format!(
                "tone mapping reads f32 or U16 samples, not {t:?}"
            ));
        }
    }
    let alpha = match desc.layout().order() {
        ChannelOrder::Rgb => false,
        ChannelOrder::Rgba | ChannelOrder::Rgbx => true,
        l => {
            return Err(alloc::format!(
                "tone mapping reads RGB, RGBA, or RGBX, not {l:?}"
            ));
        }
    };
    if desc.color().alpha() == AlphaMode::Premultiplied {
        return Err("tone mapping needs straight alpha, not premultiplied".to_string());
    }
    if desc.color().range().unwrap_or(SignalRange::Full) != SignalRange::Full {
        return Err("tone mapping needs full-range samples".to_string());
    }
    Ok(alpha)
}

/// Tone-map HDR `pixels` in `source` colour with content peak `peak_nits`
/// to sRGB 8-bit (RGB8, or RGBA8 with straight alpha).
pub(crate) fn tone_map_to_srgb8(
    pixels: &PixelView<'_>,
    source: HdrSource,
    peak_nits: f32,
) -> Result<PixelBuf, String> {
    let has_alpha = validate_layout(pixels.format())?;
    let width = pixels.width() as usize;
    let rows = pixels.height();
    let out_ch = if has_alpha { 4 } else { 3 };
    let out_desc = if has_alpha {
        PixelFormat::RGBA8_SRGB
    } else {
        PixelFormat::RGB8_SRGB
    };
    let len = width
        .checked_mul(rows as usize)
        .and_then(|n| n.checked_mul(out_ch))
        .ok_or_else(|| "tone-mapped image size overflows".to_string())?;
    let mut out: Vec<u8> = Vec::new();
    out.try_reserve_exact(len)
        .map_err(|_| alloc::format!("allocating {len} bytes for the tone-mapped image"))?;
    out.resize(len, 0);

    let peak = match source.transfer {
        HdrTransfer::Pq => sanitize_peak(peak_nits),
        HdrTransfer::Hlg => HLG_REFERENCE_PEAK_NITS,
    };
    let primaries = match source.primaries {
        HdrPrimaries::Bt709 => Primaries::Bt709,
        HdrPrimaries::DisplayP3 => Primaries::DisplayP3,
        HdrPrimaries::Bt2020 => Primaries::Bt2020,
    };
    let transfer = match source.transfer {
        HdrTransfer::Pq => Transfer::Pq,
        HdrTransfer::Hlg => Transfer::Hlg(HlgMode::Scene),
    };
    let src_alpha = pixels.format().color().alpha();
    let src_desc = PixelFormat::new(
        pixels.format().layout(),
        ColorSpace::rgb(primaries, transfer, SignalRange::Full, src_alpha, None),
    )
    .map_err(|e| e.to_string())?;

    let policy = ConvertPolicy::display_sdr(
        DiffuseWhite::BT2408,
        Nits::new_positive_or_panic(SDR_WHITE_NITS),
    )
    .with_gamut(zenpixels_convert::GamutPolicy::SoftCompress)
    .with_hlg_rendering(HlgRendering::REFERENCE_1000_NIT)
    .with_tone_mapper(Arc::new(
        zentone::Bt2408::pipeline_managed()
            .with_space(zentone::EetfSpace::Yrgb)
            .with_primaries(primaries),
    ))
    .with_accelerators(zenpixels_convert::accelerators::Accelerators::ALL);

    let plan = RowPlan::build(
        &src_desc,
        &out_desc,
        &policy,
        Some(Nits::new_positive_or_panic(peak)),
    )
    .map_err(|e| e.to_string())?;

    let row_bytes = width * out_ch;
    for (y, dst) in (0..rows).zip(out.chunks_exact_mut(row_bytes)) {
        plan.convert_row_at(y, pixels.row(y), dst, pixels.width())
            .map_err(|e| e.to_string())?;
    }
    PixelBuf::from_bytes(out, pixels.width(), rows, out_desc).map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use alloc::vec;

    fn pq_code(nits: f32) -> f32 {
        linear_srgb::default::linear_to_pq(nits / 10_000.0)
    }

    fn gray_pq_row(nits: &[f32]) -> Vec<u8> {
        nits.iter()
            .flat_map(|&n| {
                let c = pq_code(n);
                [c, c, c]
            })
            .flat_map(f32::to_ne_bytes)
            .collect()
    }

    fn tone_map_gray(nits: &[f32], peak: f32) -> Vec<u8> {
        let bytes = gray_pq_row(nits);
        let desc = PixelFormat::RGBF32_LINEAR
            .with_transfer(Transfer::Pq)
            .unwrap();
        let slice = PixelView::new(&bytes, nits.len() as u32, 1, bytes.len(), &desc).unwrap();
        let src = HdrSource {
            transfer: HdrTransfer::Pq,
            primaries: HdrPrimaries::Bt709,
        };
        let out = tone_map_to_srgb8(&slice, src, peak).unwrap();
        out.as_view().row(0).to_vec()
    }

    #[test]
    fn pq_gray_ramp_is_monotonic_and_reaches_white_at_the_peak() {
        let nits = [0.0, 1.0, 10.0, 50.0, 100.0, 203.0, 400.0, 1000.0];
        let out = tone_map_gray(&nits, 1000.0);
        let grays: Vec<u8> = out.as_chunks::<3>().0.iter().map(|p| p[0]).collect();
        for p in out.as_chunks::<3>().0 {
            assert!(p[0] == p[1] && p[1] == p[2], "gray stays neutral: {p:?}");
        }
        for w in grays.windows(2) {
            assert!(w[0] < w[1], "ramp must increase: {grays:?}");
        }
        assert_eq!(grays[0], 0);
        assert_eq!(grays[7], 255, "the content peak maps to SDR white");
        assert!(
            grays[5] >= 200,
            "203-nit reference white is near 255: {grays:?}"
        );
    }

    #[test]
    fn a_peak_above_the_content_is_respected() {
        // With a 4000-nit peak, 1000 nits is no longer white.
        let out = tone_map_gray(&[1000.0, 4000.0], 4000.0);
        assert!(out[0] < 255 && out[3] == 255, "{out:?}");
    }

    #[test]
    fn unsupported_samples_are_refused() {
        let bytes = [0u8; 12];
        let desc = PixelFormat::RGB8_SRGB.with_transfer(Transfer::Pq).unwrap();
        let slice = PixelView::new(&bytes, 4, 1, 12, &desc).unwrap();
        let src = HdrSource {
            transfer: HdrTransfer::Pq,
            primaries: HdrPrimaries::Bt2020,
        };
        assert!(tone_map_to_srgb8(&slice, src, 1000.0).is_err());
    }
    #[test]
    fn descriptor_only_conversion_clears_hdr_metadata() {
        let bytes = gray_pq_row(&[203.0, 400.0]);
        let desc = PixelFormat::RGBF32_LINEAR
            .with_transfer(Transfer::Pq)
            .unwrap();
        let slice = PixelView::new(&bytes, 2, 1, bytes.len(), &desc).unwrap();
        for described in [false, true] {
            let mut meta = Metadata::none();
            meta.content_light_level = Some(zenpixels::hdr::ContentLightLevel::new(400, 100));
            meta.mastering_display = Some(zenpixels::hdr::MasteringDisplay::HDR10_REFERENCE);
            meta.xmp = Some(alloc::sync::Arc::from(&b"keep this XMP"[..]));
            if described {
                meta.cicp = Some(Cicp::new(1, 16, 0, true));
            }
            let caps = EncodeCapabilities::new();
            let (_, output) = one_shot(&slice, Some(&meta), &caps, ToneMapPolicy::Bt2408, false)
                .unwrap()
                .unwrap();
            let output = output.unwrap();
            assert!(output.icc_profile.is_none());
            assert!(output.cicp.is_none());
            assert!(output.content_light_level.is_none());
            assert!(output.mastering_display.is_none());
            assert_eq!(output.xmp, meta.xmp);
            // This is the metadata stamped onto the streaming codec job.
            let streamed = plan(Some(&meta), &caps, ToneMapPolicy::Bt2408, false)
                .unwrap()
                .metadata
                .unwrap();
            assert!(streamed.content_light_level.is_none());
            assert!(streamed.mastering_display.is_none());
            assert_eq!(streamed.xmp, meta.xmp);
        }
    }
    #[cfg(feature = "cms")]
    #[test]
    fn authoritative_icc_prevents_descriptor_hdr_fallback() {
        let mut meta = Metadata::none().with_icc(crate::cms::srgb_icc_profile());
        meta.cicp = Some(Cicp::new(9, 16, 0, true));
        assert!(
            plan(
                Some(&meta),
                &EncodeCapabilities::new(),
                ToneMapPolicy::Bt2408,
                false
            )
            .is_none()
        );
    }
    #[test]
    fn u16_rgba_and_float_rgb_respect_stride_and_strip_boundaries() {
        let source = HdrSource {
            transfer: HdrTransfer::Pq,
            primaries: HdrPrimaries::Bt2020,
        };
        for rgba_u16 in [false, true] {
            let desc = if rgba_u16 {
                PixelFormat::RGBA16_SRGB
                    .with_transfer(Transfer::Pq)
                    .unwrap()
            } else {
                PixelFormat::RGBF32_LINEAR
                    .with_transfer(Transfer::Pq)
                    .unwrap()
            }
            .with_primaries(Primaries::Bt2020)
            .unwrap();
            let row: Vec<u8> = [50.0, 203.0, 400.0, 2000.0]
                .into_iter()
                .flat_map(|n| {
                    let c = pq_code(n);
                    if rgba_u16 {
                        [
                            ((c * 65535.0).round() as u16),
                            ((c * 65535.0).round() as u16),
                            ((c * 65535.0).round() as u16),
                            32768,
                        ]
                        .into_iter()
                        .flat_map(u16::to_ne_bytes)
                        .collect::<Vec<_>>()
                    } else {
                        [c; 3]
                            .into_iter()
                            .flat_map(f32::to_ne_bytes)
                            .collect::<Vec<_>>()
                    }
                })
                .collect();
            let padding = 2 * desc.layout().bytes_per_pixel();
            let stride = row.len() + padding;
            let mut padded = row.clone();
            padded.extend_from_slice(&vec![0xab; padding]);
            padded.extend_from_slice(&row); // final row has no padding
            let pixels = PixelView::new(&padded, 4, 2, stride, &desc).unwrap();
            let whole = tone_map_to_srgb8(&pixels, source, 1000.0).unwrap();
            let single = PixelView::new(&row, 4, 1, row.len(), &desc).unwrap();
            let strip = tone_map_to_srgb8(&single, source, 1000.0).unwrap();
            for y in 0..2 {
                assert_eq!(whole.as_view().row(y), strip.as_view().row(0));
            }
            if rgba_u16 {
                for p in whole.as_view().row(0).as_chunks::<4>().0 {
                    assert_eq!(p[3], 128);
                }
            }
            if rgba_u16 {
                let rgbx_desc = PixelFormat::new(
                    zenpixels::SampleLayout::new(SampleType::U16, ChannelOrder::Rgbx),
                    desc.color().clone().with_alpha(AlphaMode::Undefined),
                )
                .unwrap();
                let opaque_desc = desc.clone().with_alpha(AlphaMode::Opaque).unwrap();
                for ignored_desc in [rgbx_desc, opaque_desc] {
                    let ignored = PixelView::new(&padded, 4, 2, stride, &ignored_desc).unwrap();
                    let opaque = tone_map_to_srgb8(&ignored, source, 1000.0).unwrap();
                    for y in 0..2 {
                        for p in opaque.as_view().row(y).as_chunks::<4>().0 {
                            assert_eq!(p[3], 255);
                        }
                    }
                }
            }
        }
    }
    #[test]
    fn unknown_icc_never_authorizes_descriptor_hdr_substitution() {
        let mut meta = Metadata::none().with_icc(b"unidentified ICC".to_vec());
        meta.cicp = Some(Cicp::new(9, 16, 0, true));
        let plan = plan(
            Some(&meta),
            &EncodeCapabilities::new(),
            ToneMapPolicy::Bt2408,
            false,
        )
        .unwrap();
        assert!(
            plan.source_for(
                &PixelFormat::RGBF32_LINEAR
                    .with_transfer(Transfer::Pq)
                    .unwrap()
            )
            .unwrap()
            .is_err()
        );
        // Secondary HDR CICP does not override the unknown ICC for SDR pixels.
        assert!(plan.source_for(&PixelFormat::RGB8_SRGB).is_none());
    }
}
