//! Generic quality profiles, codec-agnostic quality intent, and DPR adjustment.
//!
//! Each zen codec owns its own internal quality calibration table (via
//! `EncoderConfig::with_generic_quality` / `EncoderConfig::with_fidelity`).
//! This module only carries the codec-agnostic 0–100 [`QualityIntent`],
//! named [`QualityProfile`] presets, and provisional DPR viewing-condition
//! adjustment (`#29`, `#31`).

/// Named quality presets mapping to generic quality values (0–100).
///
/// Each codec translates the resulting [`QualityIntent::quality`] into its own
/// native parameters using its internal calibrated mapping.
#[non_exhaustive]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum QualityProfile {
    /// Minimal quality, maximum compression. Generic ~15.
    Lowest,
    /// Low quality. Generic ~20.
    Low,
    /// Below-average quality. Generic ~34.
    MediumLow,
    /// Moderate quality. Generic ~55.
    Medium,
    /// Good quality — reasonable default. Generic ~73.
    #[default]
    Good,
    /// High quality, larger files. Generic ~91.
    High,
    /// Near-lossless quality. Generic ~96.
    Highest,
    /// Lossless where supported. Generic 100.
    Lossless,
}

impl QualityProfile {
    /// Parse a quality profile from a string.
    ///
    /// Accepts named profiles (case-insensitive): `lowest`, `low`, `medium_low`,
    /// `medium`, `good`, `high`, `highest`, `lossless`.
    ///
    /// Also accepts numeric values 0-100, which are mapped to the nearest profile.
    ///
    /// Returns `None` for unrecognized strings.
    pub fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "lowest" => Some(Self::Lowest),
            "low" => Some(Self::Low),
            "medium_low" | "mediumlow" | "medium-low" => Some(Self::MediumLow),
            "medium" | "med" => Some(Self::Medium),
            "good" | "default" => Some(Self::Good),
            "high" => Some(Self::High),
            "highest" => Some(Self::Highest),
            "lossless" => Some(Self::Lossless),
            other => {
                // Try parsing as a number and mapping to nearest profile
                let q: f32 = other.parse().ok()?;
                Some(Self::from_quality(q))
            }
        }
    }

    /// Map a numeric quality (0-100) to the nearest named profile.
    pub fn from_quality(q: f32) -> Self {
        if q >= 98.0 {
            Self::Lossless
        } else if q >= 93.5 {
            Self::Highest
        } else if q >= 82.0 {
            Self::High
        } else if q >= 64.0 {
            Self::Good
        } else if q >= 44.5 {
            Self::Medium
        } else if q >= 27.0 {
            Self::MediumLow
        } else if q >= 17.5 {
            Self::Low
        } else {
            Self::Lowest
        }
    }

    /// The generic quality value (0-100) for this profile.
    pub fn generic_quality(self) -> f32 {
        match self {
            Self::Lowest => 15.0,
            Self::Low => 20.0,
            Self::MediumLow => 34.0,
            Self::Medium => 55.0,
            Self::Good => 73.0,
            Self::High => 91.0,
            Self::Highest => 96.0,
            Self::Lossless => 100.0,
        }
    }

    /// Convert to a [`QualityIntent`] with no DPR adjustment.
    pub fn to_intent(self) -> QualityIntent {
        QualityIntent {
            quality: self.generic_quality(),
            effort: None,
            lossless: matches!(self, Self::Lossless),
        }
    }

    /// Convert to a [`QualityIntent`] with provisional DPR (device pixel ratio)
    /// viewing-condition adjustment.
    ///
    /// At DPR 1.0, artifacts are magnified 3x by the browser → quality increases.
    /// At DPR 6.0, pixels are tiny on screen → quality decreases.
    /// Baseline DPR is 3.0 (no adjustment).
    pub fn to_intent_with_dpr(self, dpr: f32) -> QualityIntent {
        QualityIntent {
            quality: adjust_quality_for_dpr(self.generic_quality(), dpr),
            effort: None,
            lossless: matches!(self, Self::Lossless),
        }
    }
}

/// Generic encoding quality parameters, codec-agnostic.
///
/// Created from a [`QualityProfile`], a raw quality value, or constructed
/// directly. Pass [`Self::quality`] directly to codecs (each codec owns its
/// own internal calibration table).
#[derive(Clone, Debug)]
#[non_exhaustive]
pub struct QualityIntent {
    /// Generic quality 0.0-100.0.
    pub quality: f32,
    /// Speed/quality tradeoff. Higher = slower + better. Codec-mapped.
    pub effort: Option<u32>,
    /// Force lossless encoding.
    pub lossless: bool,
}

impl QualityIntent {
    /// Create from a raw quality value (0-100).
    pub fn from_quality(quality: f32) -> Self {
        Self {
            quality: quality.clamp(0.0, 100.0),
            effort: None,
            lossless: false,
        }
    }

    /// Create from a quality profile.
    pub fn from_profile(profile: QualityProfile) -> Self {
        profile.to_intent()
    }

    /// Create from a quality profile with DPR adjustment.
    pub fn from_profile_dpr(profile: QualityProfile, dpr: f32) -> Self {
        profile.to_intent_with_dpr(dpr)
    }

    /// Set effort level.
    pub fn with_effort(mut self, effort: u32) -> Self {
        self.effort = Some(effort);
        self
    }

    /// Set lossless flag.
    pub fn with_lossless(mut self, lossless: bool) -> Self {
        self.lossless = lossless;
        self
    }
}

impl Default for QualityIntent {
    fn default() -> Self {
        QualityProfile::default().to_intent()
    }
}

// ═══════════════════════════════════════════════════════════════════════════
// DPR adjustment (provisional viewing-condition equivalence)
// ═══════════════════════════════════════════════════════════════════════════

/// Adjust generic quality for device pixel ratio (provisional formula, `#31`).
///
/// **Status: provisional.** This linear distance-from-100 scaling is retained
/// as a conservative placeholder while imageflow v3 adoption settles. Future
/// recalibration will model viewing-condition equivalence directly in terms of
/// CVVDP pixels-per-degree (PPD) / viewing-distance scaling and `zensim`
/// perceptual iso-quality curves, integrated with content-adaptive `zensim` +
/// `zenanalyze` per-codec auto-tuning (`#30`).
///
/// At DPR 1.0, the browser upscales each source pixel to 3x3 screen pixels
/// (relative to baseline 3.0), magnifying compression artifacts. Quality
/// increases to compensate. At DPR 6.0, source pixels are tiny — artifacts
/// are less visible, so quality can decrease.
///
/// ```text
/// factor = 3.0 / dpr.clamp(0.1, 12.0)
/// adjusted = 100.0 - (100.0 - base) / factor
/// ```
///
/// Examples:
/// - DPR 1.0, base 73.0 → factor 3.0 → adjusted 91.0
/// - DPR 3.0, base 73.0 → factor 1.0 → adjusted 73.0 (no change)
/// - DPR 6.0, base 73.0 → factor 0.5 → adjusted 46.0
pub fn adjust_quality_for_dpr(base_quality: f32, dpr: f32) -> f32 {
    let factor = 3.0 / dpr.clamp(0.1, 12.0);
    let perceptual_distance = 100.0 - base_quality;
    let adjusted_distance = perceptual_distance / factor;
    (100.0 - adjusted_distance).clamp(5.0, 99.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn profile_generic_quality() {
        assert_eq!(QualityProfile::Lowest.generic_quality(), 15.0);
        assert_eq!(QualityProfile::Good.generic_quality(), 73.0);
        assert_eq!(QualityProfile::Lossless.generic_quality(), 100.0);
    }

    #[test]
    fn default_profile_is_good() {
        assert_eq!(QualityProfile::default(), QualityProfile::Good);
    }

    #[test]
    fn quality_intent_clamps_bounds() {
        assert_eq!(QualityIntent::from_quality(-10.0).quality, 0.0);
        assert_eq!(QualityIntent::from_quality(200.0).quality, 100.0);
        assert_eq!(QualityIntent::from_quality(73.0).quality, 73.0);
    }

    #[test]
    fn dpr_adjustment_baseline() {
        // DPR 3.0 = baseline = no adjustment
        let adjusted = adjust_quality_for_dpr(73.0, 3.0);
        assert!((adjusted - 73.0).abs() < 0.01);
    }

    #[test]
    fn dpr_adjustment_low_dpr() {
        // DPR 1.0 → quality increases (artifacts magnified)
        let adjusted = adjust_quality_for_dpr(73.0, 1.0);
        assert!((adjusted - 91.0).abs() < 0.01);
    }

    #[test]
    fn dpr_adjustment_high_dpr() {
        // DPR 6.0 → quality decreases (pixels tiny)
        let adjusted = adjust_quality_for_dpr(73.0, 6.0);
        assert!((adjusted - 46.0).abs() < 0.01);
    }

    #[test]
    fn dpr_clamps() {
        // Extreme values don't produce NaN or out-of-range
        let low = adjust_quality_for_dpr(50.0, 0.001);
        assert!((5.0..=99.0).contains(&low));

        let high = adjust_quality_for_dpr(50.0, 1000.0);
        assert!((5.0..=99.0).contains(&high));
    }

    #[test]
    fn profile_to_intent() {
        let intent = QualityProfile::Good.to_intent();
        assert!((intent.quality - 73.0).abs() < 0.01);
        assert!(!intent.lossless);

        let intent = QualityProfile::Lossless.to_intent();
        assert!(intent.lossless);
    }

    #[test]
    fn profile_to_intent_with_dpr() {
        let intent = QualityProfile::Good.to_intent_with_dpr(1.0);
        // DPR 1.0 should raise quality from 73 to ~91
        assert!((intent.quality - 91.0).abs() < 0.5);
    }

    #[test]
    fn profile_parse_named() {
        assert_eq!(
            QualityProfile::parse("lowest"),
            Some(QualityProfile::Lowest)
        );
        assert_eq!(QualityProfile::parse("Low"), Some(QualityProfile::Low));
        assert_eq!(
            QualityProfile::parse("MEDIUM_LOW"),
            Some(QualityProfile::MediumLow)
        );
        assert_eq!(
            QualityProfile::parse("medium-low"),
            Some(QualityProfile::MediumLow)
        );
        assert_eq!(
            QualityProfile::parse("mediumlow"),
            Some(QualityProfile::MediumLow)
        );
        assert_eq!(
            QualityProfile::parse("medium"),
            Some(QualityProfile::Medium)
        );
        assert_eq!(QualityProfile::parse("med"), Some(QualityProfile::Medium));
        assert_eq!(QualityProfile::parse("good"), Some(QualityProfile::Good));
        assert_eq!(QualityProfile::parse("default"), Some(QualityProfile::Good));
        assert_eq!(QualityProfile::parse("HIGH"), Some(QualityProfile::High));
        assert_eq!(
            QualityProfile::parse("highest"),
            Some(QualityProfile::Highest)
        );
        assert_eq!(
            QualityProfile::parse("lossless"),
            Some(QualityProfile::Lossless)
        );
    }

    #[test]
    fn profile_parse_numeric() {
        assert_eq!(QualityProfile::parse("73"), Some(QualityProfile::Good));
        assert_eq!(QualityProfile::parse("91"), Some(QualityProfile::High));
        assert_eq!(QualityProfile::parse("100"), Some(QualityProfile::Lossless));
        assert_eq!(QualityProfile::parse("15"), Some(QualityProfile::Lowest));
    }

    #[test]
    fn profile_parse_invalid() {
        assert_eq!(QualityProfile::parse("bogus"), None);
        assert_eq!(QualityProfile::parse(""), None);
    }

    /// All 8 QualityProfile variants, ordered from lowest to highest quality.
    const ALL_PROFILES: [QualityProfile; 8] = [
        QualityProfile::Lowest,
        QualityProfile::Low,
        QualityProfile::MediumLow,
        QualityProfile::Medium,
        QualityProfile::Good,
        QualityProfile::High,
        QualityProfile::Highest,
        QualityProfile::Lossless,
    ];

    #[test]
    fn all_profiles_generic_quality_monotonically_increasing() {
        let values: alloc::vec::Vec<f32> =
            ALL_PROFILES.iter().map(|p| p.generic_quality()).collect();
        for w in values.windows(2) {
            assert!(
                w[1] > w[0],
                "generic_quality must be strictly increasing: {} -> {}",
                w[0],
                w[1]
            );
        }
    }

    #[test]
    fn dpr_1_raises_quality_for_all_non_lossless_profiles() {
        for profile in &ALL_PROFILES[..7] {
            let base = profile.generic_quality();
            let adjusted = adjust_quality_for_dpr(base, 1.0);
            assert!(
                adjusted > base,
                "DPR=1 should raise quality for {:?}: base={}, adjusted={}",
                profile,
                base,
                adjusted
            );
        }
    }

    #[test]
    fn dpr_3_is_neutral_for_all_profiles() {
        for profile in &ALL_PROFILES[..7] {
            let base = profile.generic_quality();
            let adjusted = adjust_quality_for_dpr(base, 3.0);
            assert!(
                (adjusted - base).abs() < 0.01,
                "DPR=3 should be neutral for {:?}: base={}, adjusted={}",
                profile,
                base,
                adjusted
            );
        }
    }

    #[test]
    fn dpr_6_lowers_quality_for_all_non_lossless_profiles() {
        for profile in &ALL_PROFILES[..7] {
            let base = profile.generic_quality();
            let adjusted = adjust_quality_for_dpr(base, 6.0);
            assert!(
                adjusted < base,
                "DPR=6 should lower quality for {:?}: base={}, adjusted={}",
                profile,
                base,
                adjusted
            );
        }
    }

    #[test]
    fn dpr_adjusted_quality_stays_in_valid_range() {
        let dpr_values = [0.5, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0];
        for profile in &ALL_PROFILES {
            let base = profile.generic_quality();
            for &dpr in &dpr_values {
                let adjusted = adjust_quality_for_dpr(base, dpr);
                assert!(
                    (5.0..=99.0).contains(&adjusted),
                    "DPR={} adjusted quality out of range for {:?}: {}",
                    dpr,
                    profile,
                    adjusted
                );
            }
        }
    }
}
