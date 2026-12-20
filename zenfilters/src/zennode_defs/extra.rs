use super::*;

// ═══════════════════════════════════════════════════════════════════
// AUTO
// ═══════════════════════════════════════════════════════════════════

/// Automatic exposure correction by normalizing to a target middle grey.
///
/// Measures the geometric mean of L (log-average luminance) and applies
/// exposure correction to bring it to the target. The geometric mean is
/// robust against small bright areas that would bias an arithmetic mean.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.auto_exposure", group = Auto, role = Filter)]
#[node(label = "Auto Exposure")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(tags("auto", "exposure", "normalize"))]
pub struct AutoExposureDef {
    /// Correction strength (0 = off, 1 = full correction to target)
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub strength: f32,

    /// Target middle grey in Oklab L
    #[param(range(0.2..=0.8), default = 0.5, identity = 0.5, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub target: f32,

    /// Maximum correction in stops (prevents extreme adjustments)
    #[param(range(0.5..=5.0), default = 2.0, identity = 2.0, step = 0.5)]
    #[param(unit = "EV", section = "Advanced", slider = Linear)]
    pub max_correction: f32,
}

impl Default for AutoExposureDef {
    fn default() -> Self {
        Self {
            strength: 0.0,
            target: 0.5,
            max_correction: 2.0,
        }
    }
}

/// Auto levels: stretch the luminance histogram to fill [0, 1].
///
/// Scans the L plane to find cutoff points, then remaps luminance so the
/// low cutoff maps to 0 and the high cutoff maps to 1. Equivalent to
/// ImageMagick `-auto-level`, with smart outlier-resistant plateau detection,
/// optional midpoint gamma correction, chroma scaling, and cast removal.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.auto_levels", group = Auto, role = Filter)]
#[node(label = "Auto Levels")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(tags("auto", "levels", "normalize", "histogram", "stretch"))]
pub struct AutoLevelsDef {
    /// Fraction of pixels to clip at the dark end (0 = smart plateau detection)
    #[param(range(0.0..=0.1), default = 0.0, identity = 0.0, step = 0.005)]
    #[param(unit = "", section = "Range", slider = Linear)]
    pub clip_low: f32,

    /// Fraction of pixels to clip at the bright end (0 = smart plateau detection)
    #[param(range(0.0..=0.1), default = 0.0, identity = 0.0, step = 0.005)]
    #[param(unit = "", section = "Range", slider = Linear)]
    pub clip_high: f32,

    /// Move the median luminance to this value via gamma correction (0 = off)
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Tone", slider = Linear)]
    pub target_midpoint: f32,

    /// Scale a/b channels by the same factor as L (raises saturation on stretch)
    #[param(default = false)]
    #[param(section = "Color", label = "Scale Chroma")]
    pub scale_chroma: bool,

    /// Subtract mean(a) and mean(b) to neutralize color cast
    #[param(default = false)]
    #[param(section = "Color", label = "Remove Color Cast")]
    pub remove_cast: bool,

    /// Blend strength (0 = off, 1 = full stretch)
    #[param(range(0.0..=1.0), default = 1.0, identity = 1.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub strength: f32,
}

impl Default for AutoLevelsDef {
    fn default() -> Self {
        Self {
            clip_low: 0.0,
            clip_high: 0.0,
            target_midpoint: 0.0,
            scale_chroma: false,
            remove_cast: false,
            strength: 1.0,
        }
    }
}

/// One-button automatic tone and color correction.
///
/// Analyzes the image and applies exposure, highlight recovery, shadow lift,
/// contrast, and color cast corrections as needed. Each sub-correction
/// activates only when the image statistics warrant it.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.auto_tone", group = Auto, role = Filter)]
#[node(label = "Auto Tone")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(tags("auto", "tone", "exposure", "contrast", "cast"))]
pub struct AutoToneDef {
    /// Master correction strength (0 = off, 1 = full)
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub strength: f32,

    /// Respect intentional exposure (0 = correct everything, 1 = only severe problems)
    #[param(range(0.0..=1.0), default = 0.3, identity = 0.3, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub preserve_intent: f32,
}

impl Default for AutoToneDef {
    fn default() -> Self {
        Self {
            strength: 0.0,
            preserve_intent: 0.3,
        }
    }
}

/// Automatic white balance: removes color cast by neutralizing mean a/b.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.auto_white_balance", group = Auto, role = Filter)]
#[node(label = "Auto White Balance")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(tags("auto", "white-balance", "cast", "color"))]
pub struct AutoWhiteBalanceDef {
    /// Cast correction strength (0 = off, 1 = full)
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub strength: f32,
}

impl Default for AutoWhiteBalanceDef {
    fn default() -> Self {
        Self { strength: 0.0 }
    }
}

/// Automatic contrast adjustment based on image statistics.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.auto_contrast", group = Auto, role = Filter)]
#[node(label = "Auto Contrast")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(tags("auto", "contrast"))]
pub struct AutoContrastDef {
    /// Correction strength (0 = off, 1 = full adaptive correction)
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub strength: f32,
}

impl Default for AutoContrastDef {
    fn default() -> Self {
        Self { strength: 0.0 }
    }
}

/// Per-hue-sector adaptive saturation boost.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.auto_vibrance", group = Auto, role = Filter)]
#[node(label = "Auto Vibrance")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(tags("auto", "vibrance", "saturation", "hue"))]
pub struct AutoVibranceDef {
    /// Adaptive boost strength (0 = off, 1 = full)
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub strength: f32,
}

impl Default for AutoVibranceDef {
    fn default() -> Self {
        Self { strength: 0.0 }
    }
}

// ═══════════════════════════════════════════════════════════════════
// ADDITIONAL DETAIL
// ═══════════════════════════════════════════════════════════════════

/// Edge-preserving smoothing via guided filter.
///
/// Uses a guided filter (He et al., TPAMI 2013) with L as the guide image.
/// O(1) per pixel regardless of radius. Produces locally-linear output that
/// preserves edges from the luminance channel while smoothing noise in all
/// three channels.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.bilateral", group = Detail, role = Filter)]
#[node(label = "Bilateral Filter")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(neighborhood)]
#[node(tags("smooth", "denoise", "edge-preserving"))]
pub struct BilateralDef {
    /// Smoothing window size (spatial sigma)
    #[param(range(0.5..=20.0), default = 2.0, identity = 2.0, step = 0.5)]
    #[param(unit = "px", section = "Main", slider = Linear)]
    pub spatial_sigma: f32,

    /// Edge preservation parameter (smaller = sharper edges)
    #[param(range(0.001..=0.5), default = 0.1, identity = 0.1, step = 0.01)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub range_sigma: f32,

    /// Blend strength (0 = off, 1 = full smoothing)
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub strength: f32,
}

impl Default for BilateralDef {
    fn default() -> Self {
        Self {
            spatial_sigma: 2.0,
            range_sigma: 0.1,
            strength: 0.0,
        }
    }
}

/// Full-image Gaussian blur across all Oklab channels.
///
/// Unlike the L-only blur used internally by clarity/sharpen, this blurs
/// the entire image (L, a, b, and alpha). Blurring in Oklab avoids the
/// darkening artifacts that sRGB gamma-space blurs produce at color boundaries.
#[derive(Node, Clone, Debug, Default)]
#[node(id = "zenfilters.blur", group = Detail, role = Filter)]
#[node(label = "Blur")]
#[node(format(preferred = OklabF32, alpha = Process))]
#[node(neighborhood)]
#[node(tags("blur", "smooth", "gaussian"))]
pub struct BlurDef {
    /// Gaussian sigma in pixels (larger = more blur)
    #[param(range(0.0..=100.0), default = 0.0, identity = 0.0, step = 0.5)]
    #[param(unit = "\u{3c3}", section = "Main", slider = Linear)]
    pub sigma: f32,
}

/// Per-channel tone curves applied independently to R, G, B in sRGB space.
///
/// Unlike ToneCurve which operates on Oklab L (preserving color ratios),
/// ChannelCurves enables independent tonal correction of each color channel.
/// Each channel has its own 256-entry LUT mapping sRGB [0,1] to [0,1].
///
/// The node accepts control points as comma-separated "x:y" pairs per channel.
/// Default is identity: "0:0,1:1".
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.channel_curves", group = Color, role = Filter)]
#[node(label = "Channel Curves")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(tags("color", "curves", "channel", "rgb"))]
pub struct ChannelCurvesDef {
    /// Red channel control points as "x:y" pairs, comma-separated
    #[param(default = "0:0,1:1")]
    #[param(section = "Red", label = "Red Curve", slider = NotSlider)]
    pub red_points: String,

    /// Green channel control points as "x:y" pairs, comma-separated
    #[param(default = "0:0,1:1")]
    #[param(section = "Green", label = "Green Curve", slider = NotSlider)]
    pub green_points: String,

    /// Blue channel control points as "x:y" pairs, comma-separated
    #[param(default = "0:0,1:1")]
    #[param(section = "Blue", label = "Blue Curve", slider = NotSlider)]
    pub blue_points: String,
}

impl Default for ChannelCurvesDef {
    fn default() -> Self {
        Self {
            red_points: String::from("0:0,1:1"),
            green_points: String::from("0:0,1:1"),
            blue_points: String::from("0:0,1:1"),
        }
    }
}

/// Lateral chromatic aberration correction.
///
/// Corrects color fringing at image edges caused by lens dispersion.
/// In Oklab, CA manifests as radial displacement of the a (green-red)
/// and b (blue-yellow) planes relative to L. Shifts chroma planes
/// radially to re-align them with luminance.
#[derive(Node, Clone, Debug, Default)]
#[node(id = "zenfilters.chromatic_aberration", group = Effects, role = Filter)]
#[node(label = "Chromatic Aberration")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(tags("lens", "correction", "fringing"))]
pub struct ChromaticAberrationDef {
    /// Radial shift for the a (green-red) channel
    #[param(range(-0.02..=0.02), default = 0.0, identity = 0.0, step = 0.001)]
    #[param(unit = "", section = "Main", label = "Green-Red Shift", slider = Linear)]
    pub shift_a: f32,

    /// Radial shift for the b (blue-yellow) channel
    #[param(range(-0.02..=0.02), default = 0.0, identity = 0.0, step = 0.001)]
    #[param(unit = "", section = "Main", label = "Blue-Yellow Shift", slider = Linear)]
    pub shift_b: f32,
}

/// Lens vignetting correction (devignette).
///
/// Compensates for the natural light falloff at the edges of a lens.
/// Applies a radial brightness correction that increases toward the corners,
/// based on the cos^4 law of illumination falloff.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.devignette", group = Effects, role = Filter)]
#[node(label = "Devignette")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(tags("lens", "correction", "vignette"))]
pub struct DevignetteDef {
    /// Correction strength (1 = full cos^4 compensation)
    #[param(range(0.0..=2.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub strength: f32,

    /// Falloff exponent (4 = cos^4 law, higher = corners only)
    #[param(range(1.0..=8.0), default = 4.0, identity = 4.0, step = 0.5)]
    #[param(unit = "", section = "Advanced", slider = Linear)]
    pub exponent: f32,
}

impl Default for DevignetteDef {
    fn default() -> Self {
        Self {
            strength: 0.0,
            exponent: 4.0,
        }
    }
}

/// Edge detection on the L (lightness) channel.
///
/// Replaces L with gradient magnitude (Sobel/Laplacian) or binary edges (Canny),
/// normalized to [0, 1]. Chroma channels are zeroed to produce a grayscale
/// edge map.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.edge_detect", group = Detail, role = Filter)]
#[node(label = "Edge Detect")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(neighborhood)]
#[node(tags("edge", "detect", "sobel", "canny"))]
pub struct EdgeDetectDef {
    /// Detection mode (0 = Sobel, 1 = Laplacian, 2 = Canny)
    #[param(range(0..=2), default = 0)]
    #[param(unit = "", section = "Main", slider = NotSlider)]
    pub mode: i32,

    /// Sobel/Laplacian: output scaling. Canny: Gaussian blur sigma.
    #[param(range(0.1..=5.0), default = 1.0, identity = 1.0, step = 0.1)]
    #[param(unit = "\u{d7}", section = "Main", slider = Linear)]
    pub strength: f32,
}

impl Default for EdgeDetectDef {
    fn default() -> Self {
        Self {
            mode: 0,
            strength: 1.0,
        }
    }
}

/// Fused per-pixel adjustment: applies all per-pixel operations in a single
/// pass over the data, avoiding repeated plane traversal.
///
/// Equivalent to chaining Exposure + Contrast + BlackPoint + WhitePoint +
/// Saturation + Temperature + Tint + HighlightsShadows + Dehaze + Vibrance,
/// but runs ~3x faster because it only scans the planes once.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.fused_adjust", group = Tone, role = Filter)]
#[node(label = "Fused Adjust")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(coalesce = "fused_adjust")]
#[node(tags("fused", "adjust", "exposure", "contrast", "saturation"))]
pub struct FusedAdjustDef {
    /// Exposure in stops
    #[param(range(-5.0..=5.0), default = 0.0, identity = 0.0, step = 0.1)]
    #[param(unit = "EV", section = "Tone", slider = Linear)]
    pub exposure: f32,

    /// Contrast (-1 to 1)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Tone", slider = Linear)]
    pub contrast: f32,

    /// Highlights recovery
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Tone", slider = Linear)]
    pub highlights: f32,

    /// Shadows recovery
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Tone", slider = Linear)]
    pub shadows: f32,

    /// Vibrance (smart saturation)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Color", slider = Linear)]
    pub vibrance: f32,

    /// Vibrance protection exponent
    #[param(range(0.5..=4.0), default = 2.0, identity = 2.0, step = 0.1)]
    #[param(unit = "", section = "Advanced", slider = Linear)]
    pub vibrance_protection: f32,

    /// Linear saturation factor
    #[param(range(0.0..=2.0), default = 1.0, identity = 1.0, step = 0.05)]
    #[param(unit = "\u{d7}", section = "Color", slider = FactorCentered)]
    pub saturation: f32,

    /// Temperature shift (negative = cool, positive = warm)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Color", slider = Linear)]
    pub temperature: f32,

    /// Tint shift (negative = green, positive = magenta)
    #[param(range(-1.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Color", slider = Linear)]
    pub tint: f32,

    /// Dehaze strength
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Tone", slider = SquareFromSlider)]
    pub dehaze: f32,

    /// Black point level (0 = no change)
    #[param(range(0.0..=0.5), default = 0.0, identity = 0.0, step = 0.01)]
    #[param(unit = "", section = "Tone", slider = Linear)]
    pub black_point: f32,

    /// White point level (1 = no change)
    #[param(range(0.5..=2.0), default = 1.0, identity = 1.0, step = 0.05)]
    #[param(unit = "", section = "Tone", slider = Linear)]
    pub white_point: f32,
}

impl Default for FusedAdjustDef {
    fn default() -> Self {
        Self {
            exposure: 0.0,
            contrast: 0.0,
            highlights: 0.0,
            shadows: 0.0,
            vibrance: 0.0,
            vibrance_protection: 2.0,
            saturation: 1.0,
            temperature: 0.0,
            tint: 0.0,
            dehaze: 0.0,
            black_point: 0.0,
            white_point: 1.0,
        }
    }
}

/// Hue-selective chroma boost simulating wider color gamuts (P3).
///
/// Selectively boosts chroma in hue regions where Display P3 extends
/// beyond sRGB, producing vivid reds, richer greens, and punchier oranges.
/// Already-saturated colors get less boost (vibrance-style protection).
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.gamut_expand", group = Color, role = Filter)]
#[node(label = "Gamut Expand")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(tags("color", "gamut", "p3", "wide"))]
pub struct GamutExpandDef {
    /// Expansion strength (0 = sRGB, 1 = full P3-like expansion)
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = Linear)]
    pub strength: f32,
}

impl Default for GamutExpandDef {
    fn default() -> Self {
        Self { strength: 0.0 }
    }
}

/// Local tone mapping: compresses dynamic range while preserving local contrast.
///
/// Separates the image into a base layer (large-scale luminance) and detail
/// layer (local texture), compresses the base, and recombines. Core of
/// faux HDR processing from a single exposure.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.local_tone_map", group = ToneRange, role = Filter)]
#[node(label = "Local Tone Map")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(neighborhood)]
#[node(tags("tonemap", "hdr", "local", "dynamic range"))]
pub struct LocalToneMapDef {
    /// Dynamic range compression strength
    #[param(range(0.0..=1.0), default = 0.0, identity = 0.0, step = 0.05)]
    #[param(unit = "", section = "Main", slider = SquareFromSlider)]
    pub compression: f32,

    /// Local detail enhancement factor
    #[param(range(0.5..=3.0), default = 1.0, identity = 1.0, step = 0.1)]
    #[param(unit = "\u{d7}", section = "Main", slider = Linear)]
    pub detail_boost: f32,

    /// Base layer extraction sigma (larger = coarser separation)
    #[param(range(5.0..=100.0), default = 30.0, identity = 30.0, step = 5.0)]
    #[param(unit = "px", section = "Advanced", slider = Linear)]
    pub sigma: f32,
}

impl Default for LocalToneMapDef {
    fn default() -> Self {
        Self {
            compression: 0.0,
            detail_boost: 1.0,
            sigma: 30.0,
        }
    }
}

/// Median filter for impulse noise removal (preserves edges).
///
/// Replaces each pixel with the median of its neighborhood. Unlike Gaussian
/// blur, the median filter preserves edges while removing salt-and-pepper noise.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.median_blur", group = Detail, role = Filter)]
#[node(label = "Median Blur")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(neighborhood)]
#[node(tags("median", "denoise", "impulse", "edge-preserving"))]
pub struct MedianBlurDef {
    /// Neighborhood radius (1 = 3x3, 2 = 5x5, 3 = 7x7)
    #[param(range(1..=5), default = 1)]
    #[param(unit = "px", section = "Main", slider = Linear)]
    pub radius: i32,

    /// Also apply median to color channels (a, b)
    #[param(default = false)]
    #[param(section = "Main", label = "Filter Chroma")]
    pub filter_chroma: bool,
}

impl Default for MedianBlurDef {
    fn default() -> Self {
        Self {
            radius: 1,
            filter_chroma: false,
        }
    }
}

/// Zone-based luminance adjustment with edge-aware masking.
///
/// Divides the luminance range into 9 zones (one per photographic stop
/// from -8 EV to 0 EV) and applies independent exposure compensation
/// to each. A guided filter creates an edge-preserving mask so adjustments
/// don't cause halos at high-contrast boundaries.
///
/// Equivalent to darktable's Tone Equalizer module.
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.tone_equalizer", group = ToneRange, role = Filter)]
#[node(label = "Tone Equalizer")]
#[node(format(preferred = OklabF32, alpha = Skip))]
#[node(neighborhood)]
#[node(tags("tone", "zone", "equalizer", "local"))]
pub struct ToneEqualizerDef {
    /// Exposure compensation per zone in stops (9 zones, dark to bright)
    #[param(range(-4.0..=4.0), default = 0.0, identity = 0.0, step = 0.1)]
    #[param(unit = "EV", section = "Zones", slider = NotSlider)]
    #[param(labels(
        "-8 EV", "-7 EV", "-6 EV", "-5 EV", "-4 EV", "-3 EV", "-2 EV", "-1 EV", "0 EV"
    ))]
    pub zones: [f32; 9],

    /// Guided filter sigma (0 = auto-size from image)
    #[param(range(0.0..=100.0), default = 0.0, identity = 0.0, step = 1.0)]
    #[param(unit = "px", section = "Advanced", slider = Linear)]
    pub smoothing: f32,

    /// Guided filter eps (smaller = sharper edges in mask)
    #[param(range(0.001..=0.1), default = 0.01, identity = 0.01, step = 0.005)]
    #[param(unit = "", section = "Advanced", slider = Linear)]
    pub edge_preservation: f32,
}

impl Default for ToneEqualizerDef {
    fn default() -> Self {
        Self {
            zones: [0.0; 9],
            smoothing: 0.0,
            edge_preservation: 0.01,
        }
    }
}

// ═══════════════════════════════════════════════════════════════════
// GEOMETRY (requires "experimental" feature)
// ═══════════════════════════════════════════════════════════════════

/// Rotation by arbitrary angle with automatic cardinal fast-path.
///
/// Cardinal angles (0°, 90°, 180°, 270°) use pixel-perfect remapping.
/// All other angles use Robidoux interpolation (4×4, sharp, fast).
///
/// Default mode is **Crop** — cropped to the largest clean rectangle.
/// Use Deskew for documents (white fill, full frame) or Fill for
/// custom backgrounds.
#[cfg(feature = "experimental")]
#[derive(Node, Clone, Debug, Default)]
#[node(id = "zenfilters.rotate", group = Geometry, role = Filter)]
#[node(label = "Rotate")]
#[node(format(preferred = OklabF32, alpha = Process))]
#[node(changes_dimensions)]
#[node(tags("rotate", "geometry", "transform", "deskew", "straighten"))]
pub struct RotateDef {
    /// Rotation angle in degrees. Positive = counterclockwise.
    /// 90, 180, 270 use pixel-perfect fast path (no interpolation).
    #[param(range(-360.0..=360.0), default = 0.0, identity = 0.0, step = 0.1)]
    #[param(unit = "°", section = "Main", slider = Linear)]
    pub angle: f32,

    /// Border mode (non-cardinal only).
    /// 0 = Crop (default), 1 = Deskew (white fill), 2 = FillClamp, 3 = FillBlack.
    #[param(range(0..=3), default = 0, identity = 0, step = 1)]
    #[param(section = "Options")]
    pub mode: i32,
}

/// Arbitrary geometric transform via 3×3 projective matrix.
///
/// For advanced use: affine transforms (rotation + scale + shear) and
/// perspective correction (homography). Most users should prefer the
/// Rotate or Deskew nodes for rotation.
#[cfg(feature = "experimental")]
#[derive(Node, Clone, Debug)]
#[node(id = "zenfilters.warp", group = Geometry, role = Filter)]
#[node(label = "Warp")]
#[node(format(preferred = OklabF32, alpha = Process))]
#[node(changes_dimensions)]
#[node(tags("warp", "affine", "perspective", "homography", "geometry", "transform"))]
pub struct WarpDef {
    /// 3×3 transform matrix in row-major order (9 floats).
    /// Maps output coordinates to source coordinates (inverse mapping).
    #[param(range(-1000.0..=1000.0), default = 0.0, identity = 0.0, step = 0.01)]
    #[param(unit = "", section = "Main", slider = NotSlider)]
    pub matrix: [f32; 9],

    /// Background mode: 0 = Clamp, 1 = Black.
    #[param(range(0..=1), default = 0, identity = 0, step = 1)]
    #[param(section = "Options")]
    pub background: i32,

    /// Interpolation: 0 = Bilinear, 1 = Bicubic, 2 = Robidoux (default), 3 = Lanczos3.
    #[param(range(0..=3), default = 2, identity = 2, step = 1)]
    #[param(section = "Options")]
    pub interpolation: i32,
}

#[cfg(feature = "experimental")]
impl Default for WarpDef {
    fn default() -> Self {
        Self {
            matrix: [1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0],
            background: 0,
            interpolation: 1,
        }
    }
}
