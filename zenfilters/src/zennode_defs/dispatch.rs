use super::*;

// ═══════════════════════════════════════════════════════════════════
// Registry helper
// ═══════════════════════════════════════════════════════════════════

/// Register all zenfilters nodes with the given registry.
///
/// Alias: [`register_all`] (same function, kept for backwards compatibility).
pub fn register(registry: &mut NodeRegistry) {
    register_all(registry);
}

/// Register all zenfilters nodes with the given registry.
pub fn register_all(registry: &mut NodeRegistry) {
    registry.register(&EXPOSURE_NODE);
    registry.register(&CONTRAST_NODE);
    registry.register(&BLACK_POINT_NODE);
    registry.register(&WHITE_POINT_NODE);
    registry.register(&WHITES_BLACKS_NODE);
    registry.register(&SIGMOID_NODE);
    registry.register(&PARAMETRIC_CURVE_NODE);
    registry.register(&TONE_CURVE_NODE);
    registry.register(&DT_SIGMOID_NODE);
    registry.register(&BASECURVE_TONE_MAP_NODE);
    registry.register(&LEVELS_NODE);
    registry.register(&HIGHLIGHTS_SHADOWS_NODE);
    registry.register(&SHADOW_LIFT_NODE);
    registry.register(&HIGHLIGHT_RECOVERY_NODE);
    registry.register(&SATURATION_NODE);
    registry.register(&VIBRANCE_NODE);
    registry.register(&TEMPERATURE_NODE);
    registry.register(&TINT_NODE);
    registry.register(&HSL_ADJUST_NODE);
    registry.register(&COLOR_GRADING_NODE);
    registry.register(&CAMERA_CALIBRATION_NODE);
    registry.register(&BW_MIXER_NODE);
    registry.register(&GRAYSCALE_NODE);
    registry.register(&HUE_ROTATE_NODE);
    registry.register(&SEPIA_NODE);
    registry.register(&CLARITY_NODE);
    registry.register(&BRILLIANCE_NODE);
    registry.register(&ADAPTIVE_SHARPEN_NODE);
    registry.register(&SHARPEN_NODE);
    registry.register(&NOISE_REDUCTION_NODE);
    registry.register(&TEXTURE_NODE);
    registry.register(&VIGNETTE_NODE);
    registry.register(&BLOOM_NODE);
    registry.register(&GRAIN_NODE);
    registry.register(&DEHAZE_NODE);
    registry.register(&INVERT_NODE);
    registry.register(&ALPHA_NODE);
    registry.register(&COLOR_MATRIX_NODE);
    registry.register(&AUTO_EXPOSURE_DEF_NODE);
    registry.register(&AUTO_LEVELS_DEF_NODE);
    registry.register(&BILATERAL_DEF_NODE);
    registry.register(&BLUR_DEF_NODE);
    registry.register(&CHANNEL_CURVES_DEF_NODE);
    registry.register(&CHROMATIC_ABERRATION_DEF_NODE);
    registry.register(&DEVIGNETTE_DEF_NODE);
    registry.register(&EDGE_DETECT_DEF_NODE);
    registry.register(&FUSED_ADJUST_DEF_NODE);
    registry.register(&GAMUT_EXPAND_DEF_NODE);
    registry.register(&LOCAL_TONE_MAP_DEF_NODE);
    registry.register(&MEDIAN_BLUR_DEF_NODE);
    registry.register(&TONE_EQUALIZER_DEF_NODE);
    #[cfg(feature = "experimental")]
    {
        registry.register(&ROTATE_DEF_NODE);

        registry.register(&WARP_DEF_NODE);
    }
}

/// All zenfilters node definitions.
pub static ALL: &[&dyn NodeDef] = &[
    &EXPOSURE_NODE,
    &CONTRAST_NODE,
    &BLACK_POINT_NODE,
    &WHITE_POINT_NODE,
    &WHITES_BLACKS_NODE,
    &SIGMOID_NODE,
    &PARAMETRIC_CURVE_NODE,
    &TONE_CURVE_NODE,
    &DT_SIGMOID_NODE,
    &BASECURVE_TONE_MAP_NODE,
    &LEVELS_NODE,
    &HIGHLIGHTS_SHADOWS_NODE,
    &SHADOW_LIFT_NODE,
    &HIGHLIGHT_RECOVERY_NODE,
    &SATURATION_NODE,
    &VIBRANCE_NODE,
    &TEMPERATURE_NODE,
    &TINT_NODE,
    &HSL_ADJUST_NODE,
    &COLOR_GRADING_NODE,
    &CAMERA_CALIBRATION_NODE,
    &BW_MIXER_NODE,
    &GRAYSCALE_NODE,
    &HUE_ROTATE_NODE,
    &SEPIA_NODE,
    &CLARITY_NODE,
    &BRILLIANCE_NODE,
    &ADAPTIVE_SHARPEN_NODE,
    &SHARPEN_NODE,
    &NOISE_REDUCTION_NODE,
    &TEXTURE_NODE,
    &VIGNETTE_NODE,
    &BLOOM_NODE,
    &GRAIN_NODE,
    &DEHAZE_NODE,
    &INVERT_NODE,
    &ALPHA_NODE,
    &COLOR_MATRIX_NODE,
    &AUTO_EXPOSURE_DEF_NODE,
    &AUTO_LEVELS_DEF_NODE,
    &BILATERAL_DEF_NODE,
    &BLUR_DEF_NODE,
    &CHANNEL_CURVES_DEF_NODE,
    &CHROMATIC_ABERRATION_DEF_NODE,
    &DEVIGNETTE_DEF_NODE,
    &EDGE_DETECT_DEF_NODE,
    &FUSED_ADJUST_DEF_NODE,
    &GAMUT_EXPAND_DEF_NODE,
    &LOCAL_TONE_MAP_DEF_NODE,
    &MEDIAN_BLUR_DEF_NODE,
    &TONE_EQUALIZER_DEF_NODE,
];

/// Geometry node definitions (requires `experimental` feature).
#[cfg(feature = "experimental")]
pub static GEOMETRY: &[&dyn NodeDef] = &[&ROTATE_DEF_NODE, &WARP_DEF_NODE];

// ═══════════════════════════════════════════════════════════════════
// NodeInstance → Filter bridge
// ═══════════════════════════════════════════════════════════════════

/// Convert a zenfilters `NodeInstance` to a `Box<dyn Filter>`.
///
/// Reads params from the node and constructs the corresponding filter type.
/// Returns `None` if the node's schema_id is not recognized.
pub fn node_to_filter(
    node: &dyn zennode::traits::NodeInstance,
) -> Option<alloc::boxed::Box<dyn crate::Filter>> {
    use crate::filters::*;

    fn f32_param(node: &dyn zennode::traits::NodeInstance, name: &str) -> f32 {
        node.get_param(name)
            .and_then(|p| match p {
                ParamValue::F32(v) => Some(v),
                _ => None,
            })
            .unwrap_or(0.0)
    }

    match node.schema().id {
        // Tone
        "zenfilters.exposure" => Some(alloc::boxed::Box::new(Exposure {
            stops: f32_param(node, "stops"),
        })),
        "zenfilters.contrast" => Some(alloc::boxed::Box::new(Contrast {
            amount: f32_param(node, "amount"),
        })),
        "zenfilters.black_point" => Some(alloc::boxed::Box::new(BlackPoint {
            level: f32_param(node, "level"),
        })),
        "zenfilters.white_point" => Some(alloc::boxed::Box::new(WhitePoint {
            level: f32_param(node, "level"),
            headroom: f32_param(node, "headroom"),
        })),
        "zenfilters.sigmoid" => Some(alloc::boxed::Box::new(Sigmoid {
            contrast: f32_param(node, "contrast"),
            skew: f32_param(node, "skew"),
            chroma_compression: f32_param(node, "chroma_compression"),
        })),
        // Color
        "zenfilters.saturation" => {
            let factor = f32_param(node, "factor");
            let amount = f32_param(node, "amount");
            // translate.rs uses "amount" param, but the filter uses "factor"
            let val = if factor != 0.0 { factor } else { amount + 1.0 };
            Some(alloc::boxed::Box::new(Saturation { factor: val }))
        }
        "zenfilters.vibrance" => Some(alloc::boxed::Box::new(Vibrance {
            amount: f32_param(node, "amount"),
            protection: f32_param(node, "protection"),
        })),
        "zenfilters.temperature" => Some(alloc::boxed::Box::new(Temperature {
            shift: f32_param(node, "amount"),
        })),
        "zenfilters.tint" => Some(alloc::boxed::Box::new(Tint {
            shift: f32_param(node, "amount"),
        })),
        "zenfilters.hue_rotate" => Some(alloc::boxed::Box::new(HueRotate {
            degrees: f32_param(node, "degrees"),
        })),
        "zenfilters.grayscale" => Some(alloc::boxed::Box::new(Grayscale::default())),
        "zenfilters.sepia" => Some(alloc::boxed::Box::new(Sepia {
            amount: f32_param(node, "amount"),
        })),
        "zenfilters.invert" => Some(alloc::boxed::Box::new(Invert)),
        // Detail
        "zenfilters.clarity" => Some(alloc::boxed::Box::new(Clarity {
            amount: f32_param(node, "amount"),
            sigma: f32_param(node, "sigma"),
            adaptive: false,
        })),
        "zenfilters.sharpen" => Some(alloc::boxed::Box::new(Sharpen {
            amount: f32_param(node, "amount"),
            sigma: f32_param(node, "sigma"),
        })),
        "zenfilters.dehaze" => Some(alloc::boxed::Box::new(Dehaze {
            strength: f32_param(node, "strength"),
            auto_strength: false,
        })),
        "zenfilters.bloom" => Some(alloc::boxed::Box::new(Bloom {
            amount: f32_param(node, "amount"),
            sigma: f32_param(node, "sigma"),
            threshold: f32_param(node, "threshold"),
            auto_threshold: false,
        })),
        "zenfilters.grain" => Some(alloc::boxed::Box::new(Grain {
            amount: f32_param(node, "amount"),
            size: f32_param(node, "size"),
            seed: 0,
        })),
        "zenfilters.alpha" => Some(alloc::boxed::Box::new(crate::filters::Alpha {
            factor: f32_param(node, "factor"),
        })),
        "zenfilters.color_matrix" => {
            let matrix = match node.get_param("matrix") {
                Some(ParamValue::F32Array(arr)) if arr.len() == 25 => {
                    let mut m = [0.0f32; 25];
                    m.copy_from_slice(&arr);
                    m
                }
                _ => crate::filters::ColorMatrix::IDENTITY,
            };
            Some(alloc::boxed::Box::new(crate::filters::ColorMatrix {
                matrix,
            }))
        }
        // Auto
        "zenfilters.auto_exposure" => Some(alloc::boxed::Box::new(AutoExposure {
            strength: f32_param(node, "strength"),
            target: f32_param(node, "target"),
            max_correction: f32_param(node, "max_correction"),
        })),
        "zenfilters.auto_levels" => {
            fn bool_param(node: &dyn zennode::traits::NodeInstance, name: &str) -> bool {
                node.get_param(name)
                    .and_then(|p| match p {
                        ParamValue::Bool(v) => Some(v),
                        _ => None,
                    })
                    .unwrap_or(false)
            }
            Some(alloc::boxed::Box::new(AutoLevels {
                clip_low: f32_param(node, "clip_low"),
                clip_high: f32_param(node, "clip_high"),
                target_midpoint: f32_param(node, "target_midpoint"),
                scale_chroma: bool_param(node, "scale_chroma"),
                remove_cast: bool_param(node, "remove_cast"),
                strength: {
                    let v = f32_param(node, "strength");
                    if v > 0.0 { v } else { 1.0 }
                },
            }))
        }
        "zenfilters.auto_tone" => Some(alloc::boxed::Box::new(AutoTone {
            strength: f32_param(node, "strength"),
            preserve_intent: f32_param(node, "preserve_intent"),
        })),
        "zenfilters.auto_white_balance" => Some(alloc::boxed::Box::new(AutoWhiteBalance {
            strength: f32_param(node, "strength"),
        })),
        "zenfilters.auto_contrast" => Some(alloc::boxed::Box::new(AutoContrast {
            strength: f32_param(node, "strength"),
        })),
        "zenfilters.auto_vibrance" => Some(alloc::boxed::Box::new(AutoVibrance {
            strength: f32_param(node, "strength"),
        })),
        // Additional Detail
        "zenfilters.bilateral" => Some(alloc::boxed::Box::new(Bilateral {
            spatial_sigma: f32_param(node, "spatial_sigma"),
            range_sigma: f32_param(node, "range_sigma"),
            strength: f32_param(node, "strength"),
            auto_range: false,
        })),
        "zenfilters.blur" => Some(alloc::boxed::Box::new(Blur {
            sigma: f32_param(node, "sigma"),
        })),
        "zenfilters.channel_curves" => {
            fn parse_curve_points(s: &str) -> alloc::vec::Vec<(f32, f32)> {
                s.split(',')
                    .filter_map(|pair| {
                        let mut parts = pair.trim().split(':');
                        let x = parts.next()?.trim().parse::<f32>().ok()?;
                        let y = parts.next()?.trim().parse::<f32>().ok()?;
                        Some((x, y))
                    })
                    .collect()
            }
            fn str_param(
                node: &dyn zennode::traits::NodeInstance,
                name: &str,
            ) -> alloc::string::String {
                node.get_param(name)
                    .and_then(|p| match p {
                        ParamValue::Str(s) => Some(s),
                        _ => None,
                    })
                    .unwrap_or_else(|| alloc::string::String::from("0:0,1:1"))
            }
            let r_pts = parse_curve_points(&str_param(node, "red_points"));
            let g_pts = parse_curve_points(&str_param(node, "green_points"));
            let b_pts = parse_curve_points(&str_param(node, "blue_points"));
            if r_pts.len() >= 2 && g_pts.len() >= 2 && b_pts.len() >= 2 {
                Some(alloc::boxed::Box::new(ChannelCurves::from_points(
                    &r_pts, &g_pts, &b_pts,
                )))
            } else {
                Some(alloc::boxed::Box::new(ChannelCurves::default()))
            }
        }
        "zenfilters.chromatic_aberration" => Some(alloc::boxed::Box::new(ChromaticAberration {
            shift_a: f32_param(node, "shift_a"),
            shift_b: f32_param(node, "shift_b"),
        })),
        "zenfilters.devignette" => Some(alloc::boxed::Box::new(Devignette {
            strength: f32_param(node, "strength"),
            exponent: {
                let v = f32_param(node, "exponent");
                if v > 0.0 { v } else { 4.0 }
            },
        })),
        "zenfilters.edge_detect" => {
            let mode_int = node
                .get_param("mode")
                .and_then(|p| match p {
                    ParamValue::I32(v) => Some(v),
                    _ => None,
                })
                .unwrap_or(0);
            let mode = match mode_int {
                1 => EdgeMode::Laplacian,
                2 => EdgeMode::Canny,
                _ => EdgeMode::Sobel,
            };
            Some(alloc::boxed::Box::new(EdgeDetect {
                mode,
                strength: f32_param(node, "strength"),
            }))
        }
        "zenfilters.fused_adjust" => Some(alloc::boxed::Box::new(FusedAdjust {
            exposure: f32_param(node, "exposure"),
            contrast: f32_param(node, "contrast"),
            highlights: f32_param(node, "highlights"),
            shadows: f32_param(node, "shadows"),
            vibrance: f32_param(node, "vibrance"),
            vibrance_protection: {
                let v = f32_param(node, "vibrance_protection");
                if v > 0.0 { v } else { 2.0 }
            },
            saturation: {
                let v = f32_param(node, "saturation");
                if v > 0.0 { v } else { 1.0 }
            },
            temperature: f32_param(node, "temperature"),
            tint: f32_param(node, "tint"),
            dehaze: f32_param(node, "dehaze"),
            black_point: f32_param(node, "black_point"),
            white_point: {
                let v = f32_param(node, "white_point");
                if v > 0.0 { v } else { 1.0 }
            },
        })),
        "zenfilters.gamut_expand" => Some(alloc::boxed::Box::new(GamutExpand {
            strength: f32_param(node, "strength"),
        })),
        "zenfilters.local_tone_map" => Some(alloc::boxed::Box::new(LocalToneMap {
            compression: f32_param(node, "compression"),
            detail_boost: {
                let v = f32_param(node, "detail_boost");
                if v > 0.0 { v } else { 1.0 }
            },
            sigma: {
                let v = f32_param(node, "sigma");
                if v > 0.0 { v } else { 30.0 }
            },
        })),
        "zenfilters.median_blur" => {
            let radius = node
                .get_param("radius")
                .and_then(|p| match p {
                    ParamValue::I32(v) => Some(v as u32),
                    _ => None,
                })
                .unwrap_or(1);
            let filter_chroma = node
                .get_param("filter_chroma")
                .and_then(|p| match p {
                    ParamValue::Bool(v) => Some(v),
                    _ => None,
                })
                .unwrap_or(false);
            Some(alloc::boxed::Box::new(MedianBlur {
                radius,
                filter_chroma,
            }))
        }
        "zenfilters.tone_equalizer" => {
            let zones = match node.get_param("zones") {
                Some(ParamValue::F32Array(arr)) if arr.len() == 9 => {
                    let mut z = [0.0f32; 9];
                    z.copy_from_slice(&arr);
                    z
                }
                _ => [0.0; 9],
            };
            Some(alloc::boxed::Box::new(ToneEqualizer {
                zones,
                smoothing: f32_param(node, "smoothing"),
                edge_preservation: {
                    let v = f32_param(node, "edge_preservation");
                    if v > 0.0 { v } else { 0.01 }
                },
            }))
        }
        // Geometry (experimental)
        #[cfg(feature = "experimental")]
        "zenfilters.rotate" => {
            let angle = f32_param(node, "angle");
            let mode = match node
                .get_param("mode")
                .and_then(|p| match p {
                    ParamValue::I32(v) => Some(v),
                    _ => None,
                })
                .unwrap_or(0)
            {
                1 => RotateMode::Deskew,
                2 => RotateMode::FillClamp,
                3 => RotateMode::black(),
                _ => RotateMode::Crop,
            };
            Some(alloc::boxed::Box::new(crate::filters::Rotate {
                angle_degrees: angle,
                mode,
            }))
        }
        #[cfg(feature = "experimental")]
        "zenfilters.warp" => {
            let matrix = match node.get_param("matrix") {
                Some(ParamValue::F32Array(arr)) if arr.len() == 9 => {
                    let mut m = [0.0f32; 9];
                    m.copy_from_slice(&arr);
                    m
                }
                _ => [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            };
            let bg = match node
                .get_param("background")
                .and_then(|p| match p {
                    ParamValue::I32(v) => Some(v),
                    _ => None,
                })
                .unwrap_or(0)
            {
                1 => WarpBackground::black(),
                _ => WarpBackground::Clamp,
            };
            let interp = match node
                .get_param("interpolation")
                .and_then(|p| match p {
                    ParamValue::I32(v) => Some(v),
                    _ => None,
                })
                .unwrap_or(1)
            {
                0 => WarpInterpolation::Bilinear,
                1 => WarpInterpolation::Bicubic,
                2 => WarpInterpolation::Robidoux,
                3 => WarpInterpolation::Lanczos3,
                _ => WarpInterpolation::Robidoux,
            };
            {
                let mut warp = crate::filters::Warp::projective(matrix);
                warp.background = bg;
                warp.interpolation = interp;
                Some(alloc::boxed::Box::new(warp))
            }
        }
        // Tone
        "zenfilters.whites_blacks" => Some(alloc::boxed::Box::new(WhitesBlacks {
            whites: f32_param(node, "whites"),
            blacks: f32_param(node, "blacks"),
            auto_range: false,
        })),
        "zenfilters.parametric_curve" => {
            let split_shadows = {
                let v = f32_param(node, "split_shadows");
                if v > 0.0 { v } else { 0.25 }
            };
            let split_midtones = {
                let v = f32_param(node, "split_midtones");
                if v > 0.0 { v } else { 0.50 }
            };
            let split_highlights = {
                let v = f32_param(node, "split_highlights");
                if v > 0.0 { v } else { 0.75 }
            };
            Some(alloc::boxed::Box::new(ParametricCurve::new(
                f32_param(node, "shadows"),
                f32_param(node, "darks"),
                f32_param(node, "lights"),
                f32_param(node, "highlights"),
                split_shadows,
                split_midtones,
                split_highlights,
            )))
        }
        // ToneMap
        "zenfilters.basecurve_tonemap" => {
            let chroma_compression = {
                let v = f32_param(node, "chroma_compression");
                if v > 0.0 { v } else { 0.4 }
            };
            Some(alloc::boxed::Box::new(BasecurveToneMap::from_preset(
                &NEUTRAL_CURVE,
                chroma_compression,
            )))
        }
        // NOTE: zenfilters.dt_sigmoid node exists but DtSigmoid does not
        // implement Filter yet (it only provides DtSigmoidParams + apply fn).
        // Bridge will be added once a Filter wrapper is created.
        "zenfilters.levels" => Some(alloc::boxed::Box::new(Levels {
            in_black: f32_param(node, "in_black"),
            in_white: {
                let v = f32_param(node, "in_white");
                if v > 0.0 { v } else { 1.0 }
            },
            gamma: {
                let v = f32_param(node, "gamma");
                if v > 0.0 { v } else { 1.0 }
            },
            out_black: f32_param(node, "out_black"),
            out_white: {
                let v = f32_param(node, "out_white");
                if v > 0.0 { v } else { 1.0 }
            },
        })),
        // ToneRange
        "zenfilters.highlights_shadows" => Some(alloc::boxed::Box::new(HighlightsShadows {
            highlights: f32_param(node, "highlights"),
            shadows: f32_param(node, "shadows"),
            shadow_threshold: {
                let v = f32_param(node, "shadow_threshold");
                if v > 0.0 { v } else { 0.3 }
            },
            highlight_threshold: {
                let v = f32_param(node, "highlight_threshold");
                if v > 0.0 { v } else { 0.7 }
            },
        })),
        "zenfilters.shadow_lift" => Some(alloc::boxed::Box::new(ShadowLift {
            strength: f32_param(node, "strength"),
        })),
        "zenfilters.highlight_recovery" => Some(alloc::boxed::Box::new(HighlightRecovery {
            strength: f32_param(node, "strength"),
        })),
        // Color
        "zenfilters.brilliance" => Some(alloc::boxed::Box::new(Brilliance {
            sigma: {
                let v = f32_param(node, "sigma");
                if v > 0.0 { v } else { 10.0 }
            },
            amount: f32_param(node, "amount"),
            shadow_strength: {
                let v = f32_param(node, "shadow_strength");
                if v > 0.0 { v } else { 0.6 }
            },
            highlight_strength: {
                let v = f32_param(node, "highlight_strength");
                if v > 0.0 { v } else { 0.4 }
            },
        })),
        "zenfilters.color_grading" => Some(alloc::boxed::Box::new(ColorGrading {
            shadow_a: f32_param(node, "shadow_a"),
            shadow_b: f32_param(node, "shadow_b"),
            midtone_a: f32_param(node, "midtone_a"),
            midtone_b: f32_param(node, "midtone_b"),
            highlight_a: f32_param(node, "highlight_a"),
            highlight_b: f32_param(node, "highlight_b"),
            balance: f32_param(node, "balance"),
        })),
        "zenfilters.camera_calibration" => Some(alloc::boxed::Box::new(CameraCalibration {
            red_hue: f32_param(node, "red_hue"),
            red_saturation: {
                let v = f32_param(node, "red_saturation");
                if v > 0.0 { v } else { 1.0 }
            },
            green_hue: f32_param(node, "green_hue"),
            green_saturation: {
                let v = f32_param(node, "green_saturation");
                if v > 0.0 { v } else { 1.0 }
            },
            blue_hue: f32_param(node, "blue_hue"),
            blue_saturation: {
                let v = f32_param(node, "blue_saturation");
                if v > 0.0 { v } else { 1.0 }
            },
            shadow_tint: f32_param(node, "shadow_tint"),
        })),
        // Detail
        "zenfilters.adaptive_sharpen" => Some(alloc::boxed::Box::new(AdaptiveSharpen {
            amount: f32_param(node, "amount"),
            sigma: {
                let v = f32_param(node, "sigma");
                if v > 0.0 { v } else { 1.0 }
            },
            noise_floor: {
                let v = f32_param(node, "noise_floor");
                if v > 0.0 { v } else { 0.005 }
            },
            detail: {
                let v = f32_param(node, "detail");
                if v > 0.0 { v } else { 0.5 }
            },
            masking: f32_param(node, "masking"),
        })),
        "zenfilters.noise_reduction" => {
            let scales = node
                .get_param("scales")
                .and_then(|p| match p {
                    ParamValue::I32(v) => Some(v as u32),
                    _ => None,
                })
                .unwrap_or(4);
            Some(alloc::boxed::Box::new(NoiseReduction {
                luminance: f32_param(node, "luminance"),
                chroma: f32_param(node, "chroma"),
                detail: {
                    let v = f32_param(node, "detail");
                    if v > 0.0 { v } else { 0.5 }
                },
                luminance_contrast: {
                    let v = f32_param(node, "luminance_contrast");
                    if v > 0.0 { v } else { 0.5 }
                },
                chroma_detail: {
                    let v = f32_param(node, "chroma_detail");
                    if v > 0.0 { v } else { 0.5 }
                },
                scales,
                content_aware: false,
            }))
        }
        "zenfilters.texture" => Some(alloc::boxed::Box::new(Texture {
            sigma: {
                let v = f32_param(node, "sigma");
                if v > 0.0 { v } else { 1.5 }
            },
            amount: f32_param(node, "amount"),
        })),
        // Effects
        "zenfilters.vignette" => Some(alloc::boxed::Box::new(Vignette {
            strength: f32_param(node, "strength"),
            midpoint: {
                let v = f32_param(node, "midpoint");
                if v > 0.0 { v } else { 0.5 }
            },
            feather: {
                let v = f32_param(node, "feather");
                if v > 0.0 { v } else { 0.5 }
            },
            roundness: {
                let v = f32_param(node, "roundness");
                if v > 0.0 { v } else { 1.0 }
            },
        })),
        // Film Looks
        "zenfilters.film_look" => {
            let preset_id = node
                .get_param("preset")
                .and_then(|p| match p {
                    ParamValue::Str(s) => Some(s),
                    _ => None,
                })
                .unwrap_or_else(|| alloc::string::String::from("faded_film"));
            let preset = crate::filters::FilmPreset::from_id(&preset_id)
                .unwrap_or(crate::filters::FilmPreset::FadedFilm);
            let mut look = crate::filters::FilmLook::new(preset);
            look.strength = f32_param(node, "strength");
            if look.strength <= 0.0 {
                look.strength = 1.0;
            }
            Some(alloc::boxed::Box::new(look))
        }
        _ => None,
    }
}

/// Returns true if the given schema ID is a zenfilters node.
pub fn is_zenfilters_node(schema_id: &str) -> bool {
    schema_id.starts_with("zenfilters.")
}

// ═══════════════════════════════════════════════════════════════════
// Tests
// ═══════════════════════════════════════════════════════════════════
