//! Display & HDR tone-mapping model (`zentone 0.3` + Custom AgX ASC CDL + Display-P3 canvas).

use serde::{Deserialize, Serialize};

/// Live display transform & HDR tone-mapping configuration for `EditorState`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DisplayModel {
    /// Tone-mapping operator:
    /// - `"auto"`: passthrough for SDR sources, `"agx_default"` for HDR sources
    /// - `"agx_custom"`, `"agx_default"`, `"agx_punchy"`, `"agx_golden"`
    /// - `"bt2408"`, `"bt2446_a"`, `"bt2446_b"`, `"bt2446_c"`, `"mobius"`, `"filmic_spline"`
    /// - `"aces_ap1"`, `"hable"`, `"narkowicz"`, `"clamp"`
    pub method: String,
    /// Pre-exposure in EV stops (`-6.0..=6.0`, used by `agx_custom`).
    pub exposure_ev: f32,
    /// ASC CDL slope RGB (`>= 0.0`).
    pub slope: [f32; 3],
    /// ASC CDL offset RGB.
    pub offset: [f32; 3],
    /// ASC CDL power RGB (`> 0.0`).
    pub power: [f32; 3],
    /// Post-CDL saturation (`>= 0.0`).
    pub saturation: f32,
    /// Source HDR peak luminance in nits (`0.0` = declared/1000-nit fallback).
    pub source_peak_nits: f32,
    /// Diffuse white anchor in nits (default ITU-R BT.2408 203 nits).
    pub diffuse_white_nits: f32,
    /// Target SDR peak luminance in nits (default 203 nits).
    pub target_peak_nits: f32,
    /// Gamut handling (`"compress"`, `"clip"`, `"preserve"`).
    pub gamut: String,
    /// Target browser canvas color space (`"srgb"` or `"display_p3"`).
    pub canvas_color_space: String,
}

impl Default for DisplayModel {
    fn default() -> Self {
        Self {
            method: "auto".to_string(),
            exposure_ev: 0.0,
            slope: [1.0, 1.0, 1.0],
            offset: [0.0, 0.0, 0.0],
            power: [1.0, 1.0, 1.0],
            saturation: 1.0,
            source_peak_nits: 1000.0,
            diffuse_white_nits: 203.0,
            target_peak_nits: 203.0,
            gamut: "compress".to_string(),
            canvas_color_space: "srgb".to_string(),
        }
    }
}

impl DisplayModel {
    /// Whether the viewport targets Display-P3 `<canvas>` output.
    pub fn is_display_p3(&self) -> bool {
        matches!(
            self.canvas_color_space.as_str(),
            "display_p3" | "display-p3" | "p3"
        )
    }

    /// Resolve effective operator name, or `None` when SDR passthrough applies.
    pub fn effective_method(&self, source_is_hdr: bool) -> Option<&str> {
        match self.method.as_str() {
            "" | "none" => None,
            "auto" => {
                if source_is_hdr {
                    Some("agx_default")
                } else {
                    None
                }
            }
            other => Some(other),
        }
    }

    /// Build a `zenpipe::zennode_defs::ToneMapOp` node when tone mapping is active.
    pub fn to_tonemap_node(&self, source_is_hdr: bool) -> Option<zenpipe::zennode_defs::ToneMapOp> {
        let method = self.effective_method(source_is_hdr)?;
        let target_primaries = if self.is_display_p3() {
            "display_p3"
        } else {
            "bt709"
        };
        Some(zenpipe::zennode_defs::ToneMapOp {
            method: method.to_string(),
            target_primaries: target_primaries.to_string(),
            source_peak_nits: self.source_peak_nits,
            diffuse_white_nits: self.diffuse_white_nits,
            target_peak_nits: self.target_peak_nits,
            gamut: self.gamut.clone(),
            exposure_ev: self.exposure_ev,
            slope_r: self.slope[0],
            slope_g: self.slope[1],
            slope_b: self.slope[2],
            offset_r: self.offset[0],
            offset_g: self.offset[1],
            offset_b: self.offset[2],
            power_r: self.power[0],
            power_g: self.power[1],
            power_b: self.power[2],
            saturation: self.saturation,
        })
    }

    /// Build a `zencodecs::engine::ToneMap` descriptor for direct HDR->SDR rendering or curve sampling.
    #[cfg(any(feature = "encode", feature = "decode"))]
    pub fn to_zencodecs_tonemap(
        &self,
        source_is_hdr: bool,
        force_method: Option<&str>,
    ) -> Option<zencodecs::engine::ToneMap> {
        use zencodecs::engine::{AgxCustomLook, GamutMode, ToneMap, ToneMapMethod};
        use zenpixels::{DiffuseWhite, Nits, PeakSource, Primaries};

        let method_name = force_method.or_else(|| self.effective_method(source_is_hdr))?;
        let method = match method_name {
            "bt2408" => ToneMapMethod::Bt2408,
            "bt2446_a" => ToneMapMethod::Bt2446A,
            "bt2446_b" => ToneMapMethod::Bt2446B,
            "bt2446_c" => ToneMapMethod::Bt2446C,
            "mobius" => ToneMapMethod::Mobius,
            "filmic_spline" => ToneMapMethod::FilmicSpline,
            "agx" | "agx_default" => ToneMapMethod::AgxDefault,
            "agx_punchy" => ToneMapMethod::AgxPunchy,
            "agx_golden" => ToneMapMethod::AgxGolden,
            "agx_custom" => ToneMapMethod::AgxCustom,
            "aces_ap1" => ToneMapMethod::AcesAp1,
            "hable" | "hable_filmic" => ToneMapMethod::HableFilmic,
            "narkowicz" => ToneMapMethod::Narkowicz,
            "clamp" => ToneMapMethod::Clamp,
            _ => ToneMapMethod::AgxDefault,
        };
        let white = DiffuseWhite::new(self.diffuse_white_nits).unwrap_or(DiffuseWhite::BT2408);
        let target_peak = Nits::new_positive(self.target_peak_nits)
            .unwrap_or_else(|| Nits::new_positive_or_panic(white.nits()));
        let source_peak = if self.source_peak_nits > 0.0 {
            Nits::new_positive(self.source_peak_nits)
                .map(PeakSource::Fixed)
                .unwrap_or(PeakSource::Declared)
        } else {
            PeakSource::Declared
        };
        let mut tm = ToneMap::sdr(method, source_peak, white, target_peak).ok()?;
        let primaries = if self.is_display_p3() {
            Primaries::DisplayP3
        } else {
            Primaries::Bt709
        };
        tm = tm
            .with_target_primaries(primaries)
            .with_gamut(match self.gamut.as_str() {
                "clip" => GamutMode::Clip,
                "preserve" => GamutMode::Preserve,
                _ => GamutMode::Compress,
            });
        if method == ToneMapMethod::AgxCustom {
            let look = AgxCustomLook {
                exposure_ev: self.exposure_ev,
                slope: self.slope,
                offset: self.offset,
                power: self.power,
                saturation: self.saturation,
            };
            if look.validate() {
                tm = tm.with_agx_custom(look);
            }
        }
        Some(tm)
    }

    /// Sample 129 EV stops (`-10..+6 EV`) for UI Path-to-White response plotting.
    #[cfg(any(feature = "encode", feature = "decode"))]
    pub fn sample_curve(&self, source_is_hdr: bool) -> Vec<[f32; 13]> {
        let tm = self
            .to_zencodecs_tonemap(source_is_hdr, None)
            .or_else(|| self.to_zencodecs_tonemap(true, Some("agx_default")));
        match tm {
            Some(spec) => zencodecs::tonemap_agx::sample_response_curve(&spec),
            None => Vec::new(),
        }
    }
}
