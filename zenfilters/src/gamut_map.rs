/// Strategy for handling out-of-gamut colors after gather.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[non_exhaustive]
pub enum GamutMapping {
    /// Clamp negative RGB values to 0. Fast, may shift hue slightly
    /// for aggressively boosted colors. Sufficient for most adjustments.
    #[default]
    Clip,

    /// Reduce Oklch chroma directly to the gamut boundary (equivalent to
    /// [`SoftCompress`](Self::SoftCompress) with `knee = 1.0` — no rolloff
    /// inside the gamut, exact boundary solve outside).
    /// Preserves hue at the cost of reduced saturation. Use for
    /// aggressive saturation boosts where hue accuracy matters.
    ChromaReduce {
        /// Retained for compatibility; direct gamut-boundary solve needs no iterations.
        max_iterations: u32,
    },

    /// No gamut mapping — pass values through unmodified.
    /// Used with `WorkingSpace::Srgb` where values stay in [0, 1].
    Bypass,

    /// Soft chroma compression using a direct gamut-boundary solve.
    /// Smoothly compresses chroma near the boundary using a rational
    /// knee function that preserves hue and lightness.
    SoftCompress {
        /// Fraction of max chroma where compression starts (0.0–1.0).
        /// Below this threshold, colors pass through unchanged.
        /// Typical value: 0.96 (matches `zenpixels_convert::tonemap::SoftCompress::DEFAULT_KNEE`).
        knee: f32,
    },
}
