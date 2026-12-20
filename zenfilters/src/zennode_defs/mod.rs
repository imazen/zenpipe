//! Zenode node definitions for all zenfilters operations.
//!
//! Each filter's parameters are mirrored as a `#[derive(Node)]` struct that
//! produces a `NodeSchema` with the same field names, types, and ranges as the
//! existing `FilterSchema` / `impl Describe`. These coexist -- the existing
//! `Describe` trait is not replaced (that is a future breaking change).
//!
//! Node IDs follow the pattern `zenfilters.<filter_name>`, matching the
//! `FilterSchema.name` field.
//!
//! Struct names match the existing filter struct names. The generated statics
//! follow the pattern `<SCREAMING_SNAKE>_NODE` (e.g., `EXPOSURE_NODE` for
//! struct `Exposure`). Access via `zenode_defs::EXPOSURE_NODE` etc.

use alloc::string::String;
use zennode::*;

// ═══════════════════════════════════════════════════════════════════
// TONE
// ═══════════════════════════════════════════════════════════════════

/// Exposure adjustment in photographic stops.
///
/// +1 stop doubles linear light, -1 halves it. Preserves hue and saturation
/// by scaling all Oklab channels proportionally.
#[derive(Node, Clone, Debug, Default)]
#[node(id = "zenfilters.exposure", group = Tone, role = Filter)]
#[node(label = "Exposure")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(coalesce = "fused_adjust")]
pub struct Exposure {
    /// Exposure compensation in stops (+/-)
    ///
    /// Note: RIAPI `s.brightness` historically used a -1..1 sRGB offset, not
    /// photographic stops. The kv alias is provided for discoverability; callers
    /// should be aware of the different scale.
    #[param(range(-5.0..=5.0), default = 0.0, identity = 0.0, step = 0.1)]
    #[param(unit = "EV", section = "Main", slider = Linear)]
    #[kv("s.brightness")]
    pub stops: f32,
}

/// Power-curve contrast adjustment pivoted at middle grey.
///
/// Uses a power curve that pivots at the perceptual equivalent of 18.42%
/// middle grey in Oklab space. Positive values increase contrast.
#[derive(Node, Clone, Debug, Default)]
#[node(id = "zenfilters.contrast", group = Tone, role = Filter)]
#[node(label = "Contrast")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(coalesce = "fused_adjust")]
pub struct Contrast {
    /// Contrast strength (positive = increase, negative = flatten)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = SquareFromSlider)]
    #[kv("s.contrast")]
    pub amount: f32,
}

/// Black point adjustment on Oklab L channel.
///
/// Remaps the shadow floor. A black point of 0.05 means values that were
/// L=0.05 become L=0.0, and the range is stretched accordingly.
#[derive(Node, Clone, Debug, Default)]
#[node(id = "zenfilters.black_point", group = ToneRange, role = Filter)]
#[node(label = "Black Point")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(coalesce = "fused_adjust")]
pub struct BlackPoint {
    /// Black point level (0 = no change, 0.1 = crush bottom 10%)
    #[param(range(0.0..=0.5), default = 0.0, identity = 0.0, step = 0.01)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub level: f32,
}

/// White point adjustment on Oklab L channel.
///
/// Scales the L range so that `level` maps to L=1.0. Values < 1.0 brighten
/// highlights; values > 1.0 extend the dynamic range. Optional soft-clip
/// headroom compresses super-whites instead of hard clipping.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.white_point", group = ToneRange, role = Filter)]
#[node(label = "White Point")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(coalesce = "fused_adjust")]
pub struct WhitePoint {
    /// White point level (1.0 = no change, <1 = brighten highlights)
    #[param(range(0.5..=2.0), default = 1.0, identity = 1.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub level: f32,

    /// Soft-clip rolloff fraction above white point
    #[param(range(0.0..=0.5), default = 0.0, identity = 0.0, step = 0.01)]
    #[param(unit = "", section = "Advanced", slider = Linear)]
    pub headroom: f32,
}

impl Default for WhitePoint {
    fn default() -> Self {
        Self {
            level: 1.0,
            headroom: 0.0,
        }
    }
}

/// Whites and Blacks adjustment -- targeted luminance control for the extreme
/// ends of the histogram.
///
/// Unlike BlackPoint/WhitePoint (which remap the entire range), Whites/Blacks
/// apply a smooth, localized adjustment that matches Lightroom's Whites/Blacks
/// sliders.
#[derive(Node, Clone, Debug, Default)]
#[node(id = "zenfilters.whites_blacks", group = ToneRange, role = Filter)]
#[node(label = "Whites / Blacks")]
#[node(format(preferred = OklabF32, alpha = Skip))]
pub struct WhitesBlacks {
    /// Whites adjustment (positive = brighten highlights)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub whites: f32,

    /// Blacks adjustment (positive = lift shadows)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub blacks: f32,
}

/// S-curve tone mapping with skew and chroma compression.
///
/// Uses the generalized sigmoid f(x) = x^c / (x^c + (1-x)^c). Contrast
/// controls steepness, skew shifts the midpoint, and chroma_compression
/// adapts saturation to luminance changes.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.sigmoid", group = Tone, role = Filter)]
#[node(label = "Sigmoid")]
#[node(format(preferred = OklabF32, alpha = Skip))]
pub struct Sigmoid {
    /// S-curve steepness (1 = identity, >1 = more contrast)
    #[param(range(0.5..=3.0), default = 1.0, identity = 1.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub contrast: f32,

    /// Midpoint bias (0.5 = symmetric, <0.5 = darken, >0.5 = brighten)
    #[param(range(0.1..=0.9), default = 0.5, identity = 0.5, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub skew: f32,

    /// How much chroma adapts to luminance changes (0 = L-only, 1 = full)
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Advanced", slider = Linear)]
    pub chroma_compression: f32,
}

impl Default for Sigmoid {
    fn default() -> Self {
        Self {
            contrast: 1.0,
            skew: 0.5,
            chroma_compression: 0.0,
        }
    }
}

/// Arbitrary tone curve via control points with cubic spline interpolation
///
/// Control points define an input→output mapping on the L channel.
/// Points are encoded as a comma-separated string of "x:y" pairs,
/// e.g., "0.0:0.0,0.25:0.15,0.75:0.85,1.0:1.0".
/// The execution layer parses this and calls ToneCurve::from_points().
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.tone_curve", group = Tone, role = Filter)]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(tags("tone", "curve"))]
pub struct ToneCurve {
    /// Control points as "x:y" pairs, comma-separated.
    ///
    /// Each point is input_L:output_L in [0,1] range.
    /// Default is identity (diagonal line): "0:0,1:1".
    /// Example S-curve: "0:0,0.25:0.15,0.75:0.85,1:1".
    #[param(default = "0:0,1:1")]
    #[param(section = "Main", label = "Control Points", slider = NotSlider)]
    pub points: String,
}

impl Default for ToneCurve {
    fn default() -> Self {
        Self {
            points: alloc::string::String::from("0:0,1:1"),
        }
    }
}

/// Camera-matched basecurve tone mapping from darktable presets
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.basecurve_tonemap", group = ToneMap, role = Filter)]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(tags("tonemap", "camera", "basecurve"))]
pub struct BasecurveToneMap {
    /// Camera preset name (e.g., "nikon_d7000", "canon_eos_5d_mark_ii")
    #[param(default = "")]
    #[param(section = "Main", label = "Preset")]
    pub preset: String,

    /// Chroma compression strength (0=L-only, 1=full RGB-like desaturation)
    #[param(range(0.0..=1.0), default = 0.4, identity = 0.0, step = 0.05)]
    #[param(section = "Main")]
    pub chroma_compression: f32,
}

impl Default for BasecurveToneMap {
    fn default() -> Self {
        Self {
            preset: String::new(),
            chroma_compression: 0.4,
        }
    }
}

/// Parametric tone curve with 4 zone controls and 3 movable dividers.
///
/// Zone-based control similar to Lightroom's parametric tone curve panel.
/// Each zone slider pushes the curve up or down within its region.
#[derive(Node, Clone, Debug, Default)]
#[node(id = "zenfilters.parametric_curve", group = Tone, role = Filter)]
#[node(label = "Parametric Curve")]
#[node(format(preferred = OklabF32, alpha = Skip))]
pub struct ParametricCurve {
    /// Shadows zone adjustment
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Zones", slider = Linear)]
    pub shadows: f32,

    /// Darks (lower midtones) zone adjustment
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Zones", slider = Linear)]
    pub darks: f32,

    /// Lights (upper midtones) zone adjustment
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Zones", slider = Linear)]
    pub lights: f32,

    /// Highlights zone adjustment
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Zones", slider = Linear)]
    pub highlights: f32,

    /// Boundary between shadows and darks zones
    #[param(range(0.05..=0.45), default = 0.25, identity = 0.25, step = 0.05)]
    #[param(unit = "", section = "Splits", slider = Linear)]
    pub split_shadows: f32,

    /// Boundary between darks and lights zones
    #[param(range(0.30..=0.75), default = 0.50, identity = 0.50, step = 0.05)]
    #[param(unit = "", section = "Splits", slider = Linear)]
    pub split_midtones: f32,

    /// Boundary between lights and highlights zones
    #[param(range(0.55..=0.95), default = 0.75, identity = 0.75, step = 0.05)]
    #[param(unit = "", section = "Splits", slider = Linear)]
    pub split_highlights: f32,
}

// ═══════════════════════════════════════════════════════════════════
// TONEMAP
// ═══════════════════════════════════════════════════════════════════

/// darktable-compatible sigmoid tone mapper.
///
/// Implements the generalized log-logistic sigmoid from darktable's sigmoid
/// module. Operates per-channel in linear RGB space (not Oklab).
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.dt_sigmoid", group = ToneMap, role = Filter)]
#[node(label = "Filmic Sigmoid")]
#[node(format(preferred = LinearF32, alpha = Skip))]
pub struct DtSigmoid {
    /// Middle-grey contrast
    #[param(range(0.1..=10.0), default = 1.5, identity = 1.5, step = 0.1)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub contrast: f32,

    /// Contrast skewness (-1 to 1, 0 = symmetric)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub skew: f32,

    /// Hue preservation (0.0 = per-channel, 1.0 = full hue preservation)
    #[param(range(0.0..=1.0), default = 1.0, identity = 1.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub hue_preservation: f32,
}

impl Default for DtSigmoid {
    fn default() -> Self {
        Self {
            contrast: 1.5,
            skew: 0.0,
            hue_preservation: 1.0,
        }
    }
}

/// Input/output range remapping with gamma correction.
///
/// The classic Photoshop/Lightroom Levels dialog: clip input range, adjust
/// midtone gamma, and remap output range.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.levels", group = ToneMap, role = Filter)]
#[node(label = "Levels")]
#[node(format(preferred = OklabF32, alpha = Skip))]
pub struct Levels {
    /// Input black point (clip shadows)
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.01)]
    #[param(unit = "", section = "Input", slider = Linear)]
    pub in_black: f32,

    /// Input white point (clip highlights)
    #[param(range(0.0..=1.0), default = 1.0, identity = 1.0, step = 0.01)]
    #[param(unit = "", section = "Input", slider = Linear)]
    pub in_white: f32,

    /// Midtone adjustment (1 = linear, >1 = brighten, <1 = darken)
    #[param(range(0.1..=10.0), default = 1.0, identity = 1.0, step = 0.05)]
    #[param(unit = "", section = "Midtone", slider = Linear)]
    pub gamma: f32,

    /// Minimum output luminance
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.01)]
    #[param(unit = "", section = "Output", slider = Linear)]
    pub out_black: f32,

    /// Maximum output luminance
    #[param(range(0.0..=1.0), default = 1.0, identity = 1.0, step = 0.01)]
    #[param(unit = "", section = "Output", slider = Linear)]
    pub out_white: f32,
}

impl Default for Levels {
    fn default() -> Self {
        Self {
            in_black: 0.0,
            in_white: 1.0,
            gamma: 1.0,
            out_black: 0.0,
            out_white: 1.0,
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
// TONERANGE
// ═══════════════════════════════════════════════════════════════════

/// Targeted highlight recovery and shadow lift.
///
/// Positive highlights compresses bright areas (recovery). Positive shadows
/// lifts dark areas (fill light). Custom thresholds control where transitions
/// begin.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.highlights_shadows", group = ToneRange, role = Filter)]
#[node(label = "Highlights / Shadows")]
#[node(format(preferred = OklabF32, alpha = Skip))]
pub struct HighlightsShadows {
    /// Highlight recovery (positive = compress, negative = boost)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub highlights: f32,

    /// Shadow recovery (positive = lift, negative = deepen)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub shadows: f32,

    /// L value below which pixels are in the shadow zone
    #[param(range(0.05..=0.5), default = 0.3, identity = 0.3, step = 0.05)]
    #[param(unit = "", section = "Advanced", slider = Linear)]
    pub shadow_threshold: f32,

    /// L value above which pixels are in the highlight zone
    #[param(range(0.5..=0.95), default = 0.7, identity = 0.7, step = 0.05)]
    #[param(unit = "", section = "Advanced", slider = Linear)]
    pub highlight_threshold: f32,
}

impl Default for HighlightsShadows {
    fn default() -> Self {
        Self {
            highlights: 0.0,
            shadows: 0.0,
            shadow_threshold: 0.3,
            highlight_threshold: 0.7,
        }
    }
}

/// Automatic toe-curve recovery for crushed shadows.
///
/// Analyzes the L histogram to detect crushed shadow content, then applies
/// a proportional toe lift curve. Images with properly exposed shadows
/// are barely affected.
#[derive(Node, Clone, Debug, Default)]
#[node(id = "zenfilters.shadow_lift", group = ToneRange, role = Filter)]
#[node(label = "Shadow Lift")]
#[node(format(preferred = OklabF32, alpha = Skip))]
pub struct ShadowLift {
    /// Lift strength (0 = off, 1 = full)
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub strength: f32,
}

/// Automatic soft-clip recovery for blown highlights.
///
/// Analyzes the L histogram to detect blown highlight content, then applies
/// a proportional soft knee compression. Images with properly exposed
/// highlights are barely affected.
#[derive(Node, Clone, Debug, Default)]
#[node(id = "zenfilters.highlight_recovery", group = ToneRange, role = Filter)]
#[node(label = "Highlight Recovery")]
#[node(format(preferred = OklabF32, alpha = Skip))]
pub struct HighlightRecovery {
    /// Recovery strength (0 = off, 1 = full)
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub strength: f32,
}

// ═══════════════════════════════════════════════════════════════════
// COLOR
// ═══════════════════════════════════════════════════════════════════

/// Uniform chroma scaling on Oklab a/b channels.
///
/// Scales chroma by a constant factor. 1.0 = no change, 0.0 = grayscale,
/// 2.0 = double saturation.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.saturation", group = Color, role = Filter)]
#[node(label = "Saturation")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(coalesce = "fused_adjust")]
pub struct Saturation {
    /// Saturation multiplier (0 = grayscale, 1 = unchanged, 2 = double)
    #[param(range(0.0..=2.0), default = 1.0, identity = 1.0, step = 0.05)]
    #[param(unit = "\u{d7}", section = "Main", slider = FactorCentered)]
    #[kv("s.saturation")]
    pub factor: f32,
}

impl Default for Saturation {
    fn default() -> Self {
        Self { factor: 1.0 }
    }
}

/// Smart saturation that protects already-saturated colors.
///
/// Boosts chroma of low-saturation pixels more than high-saturation ones,
/// preventing skin tone and sky clipping.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.vibrance", group = Color, role = Filter)]
#[node(label = "Vibrance")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(coalesce = "fused_adjust")]
pub struct Vibrance {
    /// Vibrance boost (0 = off, 1 = full)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub amount: f32,

    /// Protection exponent for already-saturated colors
    #[param(range(0.5..=4.0), default = 2.0, identity = 2.0, step = 0.1)]
    #[param(unit = "", section = "Advanced", slider = Linear)]
    pub protection: f32,
}

impl Default for Vibrance {
    fn default() -> Self {
        Self {
            amount: 0.0,
            protection: 2.0,
        }
    }
}

/// Color temperature adjustment (warm/cool) via Oklab b shift.
///
/// Positive values warm the image (shift toward yellow/orange).
/// Negative values cool it (shift toward blue).
#[derive(Node, Clone, Debug, Default)]
#[node(id = "zenfilters.temperature", group = Color, role = Filter)]
#[node(label = "Temperature")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(coalesce = "fused_adjust")]
pub struct Temperature {
    /// Color temperature shift (negative = cool, positive = warm)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub shift: f32,
}

/// Green-magenta tint adjustment via Oklab a shift.
///
/// Positive values shift toward magenta, negative toward green.
#[derive(Node, Clone, Debug, Default)]
#[node(id = "zenfilters.tint", group = Color, role = Filter)]
#[node(label = "Tint")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(coalesce = "fused_adjust")]
pub struct Tint {
    /// Tint shift (negative = green, positive = magenta)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub shift: f32,
}

/// Per-color hue, saturation, and luminance adjustment
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.hsl_adjust", group = Color, role = Filter)]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(tags("color", "hsl"))]
pub struct HslAdjust {
    /// Hue shift per color range in degrees
    #[param(range(-180.0..=180.0), default = 0.0, identity = 0.0, step = 1.0)]
    #[param(unit = "°", section = "Hue", slider = NotSlider)]
    #[param(labels(
        "Red", "Orange", "Yellow", "Green", "Cyan", "Blue", "Purple", "Magenta"
    ))]
    pub hue: [f32; 8],

    /// Saturation multiplier per color range
    #[param(range(0.0..=3.0), default = 1.0, identity = 1.0, step = 0.05)]
    #[param(unit = "×", section = "Saturation", slider = NotSlider)]
    #[param(labels(
        "Red", "Orange", "Yellow", "Green", "Cyan", "Blue", "Purple", "Magenta"
    ))]
    pub saturation: [f32; 8],

    /// Luminance offset per color range
    #[param(range(-0.5..=0.5), default = 0.0, identity = 0.0, step = 0.01)]
    #[param(section = "Luminance", slider = NotSlider)]
    #[param(labels(
        "Red", "Orange", "Yellow", "Green", "Cyan", "Blue", "Purple", "Magenta"
    ))]
    pub luminance: [f32; 8],
}

impl Default for HslAdjust {
    fn default() -> Self {
        Self {
            hue: [0.0; 8],
            saturation: [1.0; 8],
            luminance: [0.0; 8],
        }
    }
}

/// Three-way split-toning for shadows, midtones, and highlights.
///
/// Applies different color tints to shadows, midtones, and highlights
/// independently. Colors are specified as Oklab a/b offsets.
#[derive(Node, Clone, Debug, Default)]
#[node(id = "zenfilters.color_grading", group = Color, role = Filter)]
#[node(label = "Color Grading")]
#[node(format(preferred = OklabF32, alpha = Skip))]
pub struct ColorGrading {
    /// Shadow tint: Oklab a offset (green-magenta)
    #[param(range(-0.1..=0.1), default = 0.0, identity = 0.0, step = 0.005)]
    #[param(label = "Green-Magenta", unit = "", section = "Shadows", slider = Linear)]
    pub shadow_a: f32,

    /// Shadow tint: Oklab b offset (blue-yellow)
    #[param(range(-0.1..=0.1), default = 0.0, identity = 0.0, step = 0.005)]
    #[param(label = "Blue-Yellow", unit = "", section = "Shadows", slider = Linear)]
    pub shadow_b: f32,

    /// Midtone tint: Oklab a offset
    #[param(range(-0.1..=0.1), default = 0.0, identity = 0.0, step = 0.005)]
    #[param(label = "Green-Magenta", unit = "", section = "Midtones", slider = Linear)]
    pub midtone_a: f32,

    /// Midtone tint: Oklab b offset
    #[param(range(-0.1..=0.1), default = 0.0, identity = 0.0, step = 0.005)]
    #[param(label = "Blue-Yellow", unit = "", section = "Midtones", slider = Linear)]
    pub midtone_b: f32,

    /// Highlight tint: Oklab a offset
    #[param(range(-0.1..=0.1), default = 0.0, identity = 0.0, step = 0.005)]
    #[param(label = "Green-Magenta", unit = "", section = "Highlights", slider = Linear)]
    pub highlight_a: f32,

    /// Highlight tint: Oklab b offset
    #[param(range(-0.1..=0.1), default = 0.0, identity = 0.0, step = 0.005)]
    #[param(label = "Blue-Yellow", unit = "", section = "Highlights", slider = Linear)]
    pub highlight_b: f32,

    /// Balance: shifts the shadow/highlight boundary
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub balance: f32,
}

/// Camera calibration -- primary color hue and saturation calibration
/// with shadow tint.
///
/// Equivalent to Lightroom's Camera Calibration panel. Adjusts how the
/// camera's RGB primaries map to final color.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.camera_calibration", group = Color, role = Filter)]
#[node(label = "Camera Calibration")]
#[node(format(preferred = OklabF32, alpha = Skip))]
pub struct CameraCalibration {
    /// Red primary hue shift
    #[param(range(-60.0..=60.0), default = 0.0, identity = 0.0, step = 1.0)]
    #[param(unit = "\u{b0}", section = "Red Primary", slider = Linear)]
    pub red_hue: f32,

    /// Red primary saturation scale
    #[param(range(0.0..=3.0), default = 1.0, identity = 1.0, step = 0.05)]
    #[param(unit = "\u{d7}", section = "Red Primary", slider = Linear)]
    pub red_saturation: f32,

    /// Green primary hue shift
    #[param(range(-60.0..=60.0), default = 0.0, identity = 0.0, step = 1.0)]
    #[param(unit = "\u{b0}", section = "Green Primary", slider = Linear)]
    pub green_hue: f32,

    /// Green primary saturation scale
    #[param(range(0.0..=3.0), default = 1.0, identity = 1.0, step = 0.05)]
    #[param(unit = "\u{d7}", section = "Green Primary", slider = Linear)]
    pub green_saturation: f32,

    /// Blue primary hue shift
    #[param(range(-60.0..=60.0), default = 0.0, identity = 0.0, step = 1.0)]
    #[param(unit = "\u{b0}", section = "Blue Primary", slider = Linear)]
    pub blue_hue: f32,

    /// Blue primary saturation scale
    #[param(range(0.0..=3.0), default = 1.0, identity = 1.0, step = 0.05)]
    #[param(unit = "\u{d7}", section = "Blue Primary", slider = Linear)]
    pub blue_saturation: f32,

    /// Shadow tint: green-magenta balance in shadows
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Shadow", slider = Linear)]
    pub shadow_tint: f32,
}

impl Default for CameraCalibration {
    fn default() -> Self {
        Self {
            red_hue: 0.0,
            red_saturation: 1.0,
            green_hue: 0.0,
            green_saturation: 1.0,
            blue_hue: 0.0,
            blue_saturation: 1.0,
            shadow_tint: 0.0,
        }
    }
}

/// ASC CDL (Color Decision List) -- industry-standard per-channel
/// slope/offset/power correction with global saturation.
///
/// Formula per channel: `out = clamp(pow(max(slope * in + offset, 0), power), 0, 1)`
/// Applied in linear RGB space with Oklab round-trip.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.asc_cdl", group = Color, role = Filter)]
#[node(label = "ASC CDL")]
#[node(format(preferred = OklabF32, alpha = Skip))]
pub struct AscCdl {
    /// Red channel gain
    #[param(range(0.0..=4.0), default = 1.0, identity = 1.0, step = 0.01)]
    #[param(unit = "×", section = "Slope", slider = Linear)]
    pub slope_r: f32,

    /// Green channel gain
    #[param(range(0.0..=4.0), default = 1.0, identity = 1.0, step = 0.01)]
    #[param(unit = "×", section = "Slope", slider = Linear)]
    pub slope_g: f32,

    /// Blue channel gain
    #[param(range(0.0..=4.0), default = 1.0, identity = 1.0, step = 0.01)]
    #[param(unit = "×", section = "Slope", slider = Linear)]
    pub slope_b: f32,

    /// Red channel offset (lift)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.005)]
    #[param(unit = "", section = "Offset", slider = Linear)]
    pub offset_r: f32,

    /// Green channel offset (lift)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.005)]
    #[param(unit = "", section = "Offset", slider = Linear)]
    pub offset_g: f32,

    /// Blue channel offset (lift)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.005)]
    #[param(unit = "", section = "Offset", slider = Linear)]
    pub offset_b: f32,

    /// Red channel gamma
    #[param(range(0.1..=4.0), default = 1.0, identity = 1.0, step = 0.01)]
    #[param(unit = "", section = "Power", slider = Linear)]
    pub power_r: f32,

    /// Green channel gamma
    #[param(range(0.1..=4.0), default = 1.0, identity = 1.0, step = 0.01)]
    #[param(unit = "", section = "Power", slider = Linear)]
    pub power_g: f32,

    /// Blue channel gamma
    #[param(range(0.1..=4.0), default = 1.0, identity = 1.0, step = 0.01)]
    #[param(unit = "", section = "Power", slider = Linear)]
    pub power_b: f32,

    /// Global saturation (0 = mono, 1 = unchanged)
    #[param(range(0.0..=4.0), default = 1.0, identity = 1.0, step = 0.05)]
    #[param(unit = "×", section = "Main", slider = Linear)]
    pub saturation: f32,
}

impl Default for AscCdl {
    fn default() -> Self {
        Self {
            slope_r: 1.0,
            slope_g: 1.0,
            slope_b: 1.0,
            offset_r: 0.0,
            offset_g: 0.0,
            offset_b: 0.0,
            power_r: 1.0,
            power_g: 1.0,
            power_b: 1.0,
            saturation: 1.0,
        }
    }
}

/// 3D color lookup table loaded from Adobe .cube format.
///
/// The universal LUT exchange format. Maps linear RGB → linear RGB via
/// trilinear interpolation on a uniform 3D grid. Typical sizes: 17³, 33³, 65³.
///
/// The LUT data itself is loaded via `CubeLut::parse()` or `CubeLut::identity()`.
/// This node exposes only the blend strength parameter.
#[derive(Node, Clone, Debug, Default)]
#[node(id = "zenfilters.cube_lut", group = Color, role = Filter)]
#[node(label = "Cube LUT")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(tags("color", "lut", "grading"))]
pub struct CubeLut {
    /// Blend strength (0 = bypass, 1 = full LUT)
    #[param(range(0.0..=1.0), default = 1.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub strength: f32,
}

/// DaVinci Resolve-style hue-qualified curves.
///
/// Four independent 1D curves for targeted per-hue and per-luminance control:
/// - Hue vs Saturation: per-hue chroma multiplier
/// - Hue vs Hue: per-hue hue offset
/// - Hue vs Luminance: per-hue luminance offset
/// - Luminance vs Saturation: per-luminance chroma multiplier
///
/// Curves are set programmatically via control points or raw LUTs.
/// Oklab's perceptually uniform hue eliminates the skew artifacts
/// inherent in HSL-based implementations.
#[derive(Node, Clone, Debug, Default)]
#[node(id = "zenfilters.hue_curves", group = Color, role = Filter)]
#[node(label = "Hue Curves")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(tags("color", "curves", "grading", "hue"))]
pub struct HueCurves {}

/// Film look presets using tensor-compressed 3D LUTs.
///
/// 10 built-in mathematical film emulations, each ~5 KB. Select by
/// preset name; strength blends between original and graded result.
///
/// Presets: bleach_bypass, cross_process, teal_orange, faded_film,
/// golden_hour, cool_chrome, print_film, noir, technicolor, matte.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.film_look", group = Color, role = Filter)]
#[node(label = "Film Look")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(tags("color", "grading", "film", "lut"))]
pub struct FilmLook {
    /// Preset name (e.g. "teal_orange", "bleach_bypass")
    #[param(default = "faded_film", section = "Main")]
    pub preset: String,

    /// Blend strength (0 = bypass, 1 = full effect)
    #[param(range(0.0..=1.0), default = 1.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub strength: f32,
}

impl Default for FilmLook {
    fn default() -> Self {
        Self {
            preset: String::from("faded_film"),
            strength: 1.0,
        }
    }
}

/// Grayscale conversion with per-color luminance weights
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.bw_mixer", group = Color, role = Filter)]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(tags("color", "grayscale", "bw"))]
pub struct BwMixer {
    /// Weight per color range (proportional to chroma)
    #[param(range(0.0..=2.0), default = 1.0, identity = 1.0, step = 0.05)]
    #[param(unit = "×", section = "Main", slider = NotSlider)]
    #[param(labels(
        "Red", "Orange", "Yellow", "Green", "Cyan", "Blue", "Purple", "Magenta"
    ))]
    pub weights: [f32; 8],
}

impl Default for BwMixer {
    fn default() -> Self {
        Self { weights: [1.0; 8] }
    }
}

/// Convert to grayscale by zeroing chroma channels.
///
/// In Oklab, grayscale means a=0, b=0. The perceived luminance is already
/// encoded in the L channel, so there is no information loss.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.grayscale", group = Color, role = Filter)]
#[node(label = "Grayscale")]
#[node(format(preferred = OklabF32, alpha = Skip))]
pub struct Grayscale {
    /// Grayscale algorithm. All produce identical results in Oklab space
    /// (zero chroma), but different luma coefficients when applied in sRGB.
    /// Values: "oklab" (default), "ntsc", "bt709", "flat", "ry"
    #[param(default = "oklab")]
    #[param(section = "Main", label = "Algorithm")]
    #[kv("s.grayscale")]
    pub algorithm: String,
}

impl Default for Grayscale {
    fn default() -> Self {
        Self {
            algorithm: String::from("oklab"),
        }
    }
}

/// Hue rotation in Oklab a/b plane.
///
/// Rotates colors around the hue circle by the specified angle in degrees.
/// Preserves lightness and chroma.
#[derive(Node, Clone, Debug, Default)]
#[node(id = "zenfilters.hue_rotate", group = Color, role = Filter)]
#[node(label = "Hue Rotate")]
#[node(format(preferred = OklabF32, alpha = Skip))]
pub struct HueRotate {
    /// Rotation angle in degrees
    #[param(range(-180.0..=180.0), default = 0.0, identity = 0.0, step = 5.0)]
    #[param(unit = "\u{b0}", section = "Main", slider = Linear)]
    pub degrees: f32,
}

/// Sepia tone effect in perceptual Oklab space.
///
/// Desaturates the image, then applies a warm brown tint by shifting
/// the a and b channels toward the sepia point.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.sepia", group = Color, role = Filter)]
#[node(label = "Sepia")]
#[node(format(preferred = OklabF32, alpha = Skip))]
pub struct Sepia {
    /// Sepia strength (0 = grayscale, 1 = full sepia)
    #[param(range(0.0..=1.0), default = 1.0, identity = 1.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    #[kv("s.sepia")]
    pub amount: f32,
}

impl Default for Sepia {
    fn default() -> Self {
        Self { amount: 1.0 }
    }
}

// ═══════════════════════════════════════════════════════════════════
// DETAIL
// ═══════════════════════════════════════════════════════════════════

/// Multi-scale local contrast enhancement on L channel.
///
/// Uses a two-band decomposition to isolate the mid-frequency "clarity"
/// band, avoiding both noise amplification and halos.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.clarity", group = Detail, role = Filter)]
#[node(label = "Clarity")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(neighborhood)]
pub struct Clarity {
    /// Fine-scale blur sigma (coarse blur is 4x this)
    #[param(range(1.0..=16.0), default = 4.0, identity = 4.0, step = 0.5)]
    #[param(unit = "px", section = "Main", slider = Linear)]
    pub sigma: f32,

    /// Enhancement amount (positive = enhance, negative = soften)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub amount: f32,
}

impl Default for Clarity {
    fn default() -> Self {
        Self {
            sigma: 4.0,
            amount: 0.0,
        }
    }
}

/// Adaptive local contrast based on local average luminance.
///
/// Unlike clarity, brilliance adjusts each pixel relative to its local
/// average -- lifting shadows and compressing highlights selectively.
/// Produces natural dynamic range compression similar to the Brilliance
/// slider in Apple Photos.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.brilliance", group = Detail, role = Filter)]
#[node(label = "Brilliance")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(neighborhood)]
pub struct Brilliance {
    /// Blur sigma for computing local average
    #[param(range(2.0..=50.0), default = 10.0, identity = 10.0, step = 1.0)]
    #[param(unit = "px", section = "Main", slider = Linear)]
    pub sigma: f32,

    /// Overall effect strength
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub amount: f32,

    /// Shadow lift strength
    #[param(range(0.0..=1.0), default = 0.6, identity = 0.6, step = 0.05)]
    #[param(unit = "", section = "Advanced", slider = Linear)]
    pub shadow_strength: f32,

    /// Highlight compression strength
    #[param(range(0.0..=1.0), default = 0.4, identity = 0.4, step = 0.05)]
    #[param(unit = "", section = "Advanced", slider = Linear)]
    pub highlight_strength: f32,
}

impl Default for Brilliance {
    fn default() -> Self {
        Self {
            sigma: 10.0,
            amount: 0.0,
            shadow_strength: 0.6,
            highlight_strength: 0.4,
        }
    }
}

/// Noise-gated sharpening with detail and masking controls.
///
/// Measures local texture energy and only sharpens where there is actual
/// detail to enhance, leaving flat areas (sky, skin) unaffected.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.adaptive_sharpen", group = Detail, role = Filter)]
#[node(label = "Adaptive Sharpen")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(neighborhood)]
pub struct AdaptiveSharpen {
    /// Sharpening strength
    #[param(range(0.0..=2.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "\u{d7}", section = "Main", slider = Linear)]
    pub amount: f32,

    /// Detail extraction scale (smaller = finer detail)
    #[param(range(0.5..=3.0), default = 1.0, identity = 1.0, step = 0.1)]
    #[param(unit = "px", section = "Main", slider = Linear)]
    pub sigma: f32,

    /// Edge-only (0) to full detail (1) sharpening
    #[param(range(0.0..=1.0), default = 0.5, identity = 0.5, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub detail: f32,

    /// Restrict sharpening to stronger edges
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Masking", slider = Linear)]
    pub masking: f32,

    /// Threshold below which detail is treated as noise
    #[param(range(0.001..=0.02), default = 0.005, identity = 0.005, step = 0.001)]
    #[param(unit = "", section = "Advanced", slider = SquareFromSlider)]
    pub noise_floor: f32,
}

impl Default for AdaptiveSharpen {
    fn default() -> Self {
        Self {
            amount: 0.0,
            sigma: 1.0,
            detail: 0.5,
            masking: 0.0,
            noise_floor: 0.005,
        }
    }
}

/// Unsharp mask sharpening on L channel.
///
/// Like clarity but with a smaller sigma for fine detail enhancement.
/// Sharpening in Oklab L avoids color fringing at high-contrast edges.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.sharpen", group = Detail, role = Filter)]
#[node(label = "Sharpen")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(neighborhood)]
pub struct Sharpen {
    /// Blur sigma for detail extraction
    #[param(range(0.5..=3.0), default = 1.0, identity = 1.0, step = 0.1)]
    #[param(unit = "px", section = "Main", slider = Linear)]
    pub sigma: f32,

    /// Sharpening strength
    #[param(range(0.0..=2.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "\u{d7}", section = "Main", slider = Linear)]
    pub amount: f32,
}

impl Default for Sharpen {
    fn default() -> Self {
        Self {
            sigma: 1.0,
            amount: 0.0,
        }
    }
}

/// Wavelet-based luminance and chroma noise reduction.
///
/// Uses an a trous wavelet decomposition with soft thresholding. Chroma
/// denoising uses a higher effective threshold since chroma noise is
/// typically more objectionable.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.noise_reduction", group = Detail, role = Filter)]
#[node(label = "Noise Reduction")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(neighborhood)]
pub struct NoiseReduction {
    /// Luminance noise reduction strength
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = SquareFromSlider)]
    pub luminance: f32,

    /// Chroma noise reduction strength
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = SquareFromSlider)]
    pub chroma: f32,

    /// Luminance detail preservation (higher = keep more detail)
    #[param(range(0.0..=1.0), default = 0.5, identity = 0.5, step = 0.05)]
    #[param(unit = "", section = "Advanced", slider = Linear)]
    pub detail: f32,

    /// Luminance contrast preservation in denoised areas
    #[param(range(0.0..=1.0), default = 0.5, identity = 0.5, step = 0.05)]
    #[param(unit = "", section = "Advanced", slider = Linear)]
    pub luminance_contrast: f32,

    /// Chroma detail preservation (higher = keep more color detail)
    #[param(range(0.0..=1.0), default = 0.5, identity = 0.5, step = 0.05)]
    #[param(unit = "", section = "Advanced", slider = Linear)]
    pub chroma_detail: f32,

    /// Number of wavelet scales
    #[param(range(1..=6), default = 4)]
    #[param(unit = "", section = "Advanced", slider = NotSlider)]
    pub scales: i32,
}

impl Default for NoiseReduction {
    fn default() -> Self {
        Self {
            luminance: 0.0,
            chroma: 0.0,
            detail: 0.5,
            luminance_contrast: 0.5,
            chroma_detail: 0.5,
            scales: 4,
        }
    }
}

/// Fine detail contrast enhancement (smaller scale than clarity).
///
/// Similar to Clarity but targets higher-frequency detail like skin pores,
/// fabric weave, and individual leaves. Mirrors Lightroom's Texture slider.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.texture", group = Detail, role = Filter)]
#[node(label = "Texture")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(neighborhood)]
pub struct Texture {
    /// Fine-scale blur sigma (coarse blur is 2x this)
    #[param(range(0.5..=8.0), default = 1.5, identity = 1.5, step = 0.5)]
    #[param(unit = "px", section = "Main", slider = Linear)]
    pub sigma: f32,

    /// Enhancement amount (positive = sharpen, negative = soften)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub amount: f32,
}

impl Default for Texture {
    fn default() -> Self {
        Self {
            sigma: 1.5,
            amount: 0.0,
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
// EFFECTS
// ═══════════════════════════════════════════════════════════════════

/// Post-crop vignette: darken or lighten image edges.
///
/// Applies a radial falloff from center to edges. Positive strength darkens
/// edges (classic vignette), negative brightens.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.vignette", group = Effects, role = Filter)]
#[node(label = "Vignette")]
#[node(format(preferred = OklabF32, alpha = Skip))]
pub struct Vignette {
    /// Vignette strength (positive = darken edges, negative = brighten)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub strength: f32,

    /// Distance from center where effect starts (0 = center, 1 = corners)
    #[param(range(0.0..=1.0), default = 0.5, identity = 0.5, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub midpoint: f32,

    /// Transition softness (0 = hard, 1 = very soft)
    #[param(range(0.0..=1.0), default = 0.5, identity = 0.5, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub feather: f32,

    /// Shape (1 = circular, 0 = rectangular)
    #[param(range(0.0..=1.0), default = 1.0, identity = 1.0, step = 0.05)]
    #[param(unit = "", section = "Shape", slider = Linear)]
    pub roundness: f32,
}

impl Default for Vignette {
    fn default() -> Self {
        Self {
            strength: 0.0,
            midpoint: 0.5,
            feather: 0.5,
            roundness: 1.0,
        }
    }
}

/// Soft glow from bright areas via screen blending.
///
/// Extracts pixels above a luminance threshold, blurs them with a large
/// Gaussian kernel, and adds the result back. Produces natural-looking
/// soft glow around bright light sources.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.bloom", group = Effects, role = Filter)]
#[node(label = "Bloom")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(neighborhood)]
pub struct Bloom {
    /// Luminance threshold for bloom contribution
    #[param(range(0.0..=1.0), default = 0.7, identity = 0.7, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub threshold: f32,

    /// Bloom spread (larger = softer, wider glow)
    #[param(range(2.0..=100.0), default = 20.0, identity = 20.0, step = 1.0)]
    #[param(unit = "px", section = "Main", slider = Linear)]
    pub sigma: f32,

    /// Bloom intensity (0 = off, 1 = full)
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub amount: f32,
}

impl Default for Bloom {
    fn default() -> Self {
        Self {
            threshold: 0.7,
            sigma: 20.0,
            amount: 0.0,
        }
    }
}

/// Film grain simulation with luminance-adaptive response.
///
/// Adds synthetic grain to the luminance channel. Grain intensity varies
/// with luminance: stronger in midtones, weaker in deep shadows and bright
/// highlights, like real film.
#[derive(Node, Clone, Debug, Default)]
#[node(id = "zenfilters.grain", group = Effects, role = Filter)]
#[node(label = "Grain")]
#[node(format(preferred = OklabF32, alpha = Skip))]
pub struct Grain {
    /// Grain intensity (0 = none, 1 = heavy)
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub amount: f32,

    /// Grain spatial frequency (1 = fine, 2+ = coarser)
    #[param(range(1.0..=5.0), default = 1.0, identity = 1.0, step = 0.5)]
    #[param(unit = "px", section = "Main", slider = Linear)]
    pub size: f32,

    /// Random seed for grain pattern
    #[param(range(0..=65535), default = 0)]
    #[param(unit = "", section = "Main", slider = NotSlider)]
    pub seed: i32,
}

/// Spatially-adaptive haze removal using dark channel prior.
///
/// Uses a dark channel prior analog in Oklab space to estimate and
/// remove atmospheric haze. Hazy regions get strong correction while
/// clear regions are barely affected.
#[derive(Node, Clone, Debug, Default)]
#[node(id = "zenfilters.dehaze", group = Effects, role = Filter)]
#[node(label = "Dehaze")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(coalesce = "fused_adjust")]
#[node(neighborhood)]
pub struct Dehaze {
    /// Dehaze correction strength
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = SquareFromSlider)]
    pub strength: f32,
}

/// Color inversion in Oklab space.
///
/// Inverts lightness (L' = 1.0 - L) and negates chroma (a' = -a, b' = -b).
/// Produces a perceptually correct negative.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.invert", group = Effects, role = Filter)]
#[node(label = "Invert")]
#[node(format(preferred = OklabF32, alpha = Skip))]
pub struct Invert {
    /// Enable/disable. Always true when the node is present.
    /// Exists to enable RIAPI s.invert=true querystring support.
    #[param(default = true)]
    #[param(section = "Main", label = "Enable")]
    #[kv("s.invert")]
    pub enabled: bool,
}

impl Default for Invert {
    fn default() -> Self {
        Self { enabled: true }
    }
}

/// Alpha channel scaling for transparency adjustment.
///
/// Multiplies all alpha values by a constant factor. Useful for fade effects
/// or global opacity changes. If no alpha channel exists, this is a no-op.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.alpha", group = Effects, role = Filter)]
#[node(label = "Alpha")]
#[node(format(preferred = OklabF32, alpha = ModifyAlpha))]
pub struct Alpha {
    /// Alpha multiplier (0 = fully transparent, 1 = unchanged)
    #[param(range(0.0..=1.0), default = 1.0, identity = 1.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    #[kv("s.alpha")]
    pub factor: f32,
}

impl Default for Alpha {
    fn default() -> Self {
        Self { factor: 1.0 }
    }
}

/// 5x5 color matrix applied in linear RGB space.
///
/// Transforms `[R, G, B, A, 1]` -> `[R', G', B', A', 1]` using a row-major
/// 5x5 matrix (25 elements). The 5th column is the bias/offset. The filter
/// converts Oklab -> linear RGB, applies the matrix, then converts back.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.color_matrix", group = Color, role = Filter)]
#[node(label = "Color Matrix")]
#[node(format(preferred = OklabF32, alpha = Process))]
pub struct ColorMatrix {
    /// Row-major 5x5 color matrix (25 floats)
    #[param(range(-10.0..=10.0), default = 0.0, identity = 0.0, step = 0.01)]
    #[param(unit = "", section = "Main", slider = NotSlider)]
    pub matrix: [f32; 25],
}

impl Default for ColorMatrix {
    fn default() -> Self {
        Self {
            matrix: crate::filters::ColorMatrix::IDENTITY,
        }
    }
}

mod dispatch;
mod extra;
#[cfg(feature = "experimental")]
pub use dispatch::GEOMETRY;
pub use dispatch::{ALL, is_zenfilters_node, node_to_filter, register, register_all};
pub use extra::*;

#[cfg(test)]
mod tests;
