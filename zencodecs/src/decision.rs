//! Format decision: the resolved output of codec selection.
//!
//! [`FormatDecision`] is the result of resolving a [`CodecIntent`](crate::intent::CodecIntent)
//! against [`ImageFacts`](crate::select::ImageFacts), registry, and policy.
//! It contains everything needed to configure an encoder: format, quality,
//! lossless flag, per-codec hints, matte color, and an audit trail.

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use crate::ImageFormat;
use crate::quality::QualityIntent;
use crate::trace::SelectionStep;

/// The result of codec selection: what format, what quality, why.
///
/// Produced by [`select_format_from_intent`](crate::select::select_format_from_intent).
/// Contains everything the encoder needs to configure itself.
///
/// # Examples
///
/// ```
/// use zencodecs::decision::FormatDecision;
/// use zencodecs::ImageFormat;
///
/// let decision = FormatDecision::for_format_quality(ImageFormat::WebP, 76.0);
/// assert_eq!(decision.format, ImageFormat::WebP);
/// assert!(!decision.lossless);
/// ```
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct FormatDecision {
    /// The selected output format.
    pub format: ImageFormat,
    /// Resolved quality intent with per-codec calibration.
    pub quality: QualityIntent,
    /// Global lossless preference (resolved from BoolKeep + source facts).
    pub lossless: bool,
    /// Per-codec hints for the selected format.
    pub hints: BTreeMap<String, String>,
    /// Matte color for alpha compositing (RGBA to opaque format).
    pub matte: Option<[u8; 3]>,
    /// Explanation trace for debugging/auditing.
    pub trace: Vec<SelectionStep>,
}

impl Default for FormatDecision {
    fn default() -> Self {
        Self {
            format: ImageFormat::Jpeg,
            quality: QualityIntent::default(),
            lossless: false,
            hints: BTreeMap::new(),
            matte: None,
            trace: Vec::new(),
        }
    }
}

impl FormatDecision {
    /// Create a decision for a specific format with default quality.
    ///
    /// Useful when you know the target format and just need a decision struct
    /// for the streaming encoder.
    pub fn for_format(format: ImageFormat) -> Self {
        Self {
            format,
            ..Default::default()
        }
    }

    /// Create a decision for a specific format and quality.
    pub fn for_format_quality(format: ImageFormat, quality: f32) -> Self {
        Self {
            format,
            quality: QualityIntent::from_quality(quality),
            ..Default::default()
        }
    }

    /// Set the resolved quality intent.
    pub fn with_quality(mut self, quality: QualityIntent) -> Self {
        self.quality = quality;
        self
    }

    /// Set whether to encode losslessly.
    pub fn with_lossless(mut self, lossless: bool) -> Self {
        self.lossless = lossless;
        self
    }

    /// Set per-codec hints for the selected format.
    pub fn with_hints(mut self, hints: BTreeMap<String, String>) -> Self {
        self.hints = hints;
        self
    }

    /// Set the matte color for alpha compositing.
    pub fn with_matte(mut self, matte: [u8; 3]) -> Self {
        self.matte = Some(matte);
        self
    }

    /// Set the selection trace steps.
    pub fn with_trace(mut self, trace: Vec<SelectionStep>) -> Self {
        self.trace = trace;
        self
    }

    /// Per-codec hints for the selected format.
    ///
    /// Returns a reference to the hints map. Empty if no hints were
    /// specified for this format.
    pub fn hints_for_format(&self) -> &BTreeMap<String, String> {
        &self.hints
    }

    /// Whether any per-codec hints are set.
    pub fn has_hints(&self) -> bool {
        !self.hints.is_empty()
    }

    /// Effective generic quality (0–100), honoring a `hints["quality"]` override
    /// when present and valid, otherwise returning [`QualityIntent::quality`].
    ///
    /// Pass this value directly to codecs; each codec owns its own internal
    /// quality calibration table (`#29`).
    pub fn effective_quality(&self) -> f32 {
        if let Some(q) = self.hints.get("quality")
            && let Ok(v) = q.parse::<f32>()
        {
            return v;
        }
        self.quality.quality
    }

    /// Effective generic effort (higher = slower + better), honoring
    /// `hints["effort"]` (or inverted `hints["speed"]` for AVIF) when present,
    /// otherwise returning [`QualityIntent::effort`].
    pub fn effective_effort(&self) -> Option<u32> {
        if let Some(e) = self.hints.get("effort")
            && let Ok(v) = e.parse::<u32>()
        {
            return Some(v);
        }
        if self.format == ImageFormat::Avif
            && let Some(s) = self.hints.get("speed")
            && let Ok(v) = s.parse::<u32>()
        {
            return Some(10u32.saturating_sub(v));
        }
        self.quality.effort
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decision_defaults() {
        let decision = FormatDecision {
            format: ImageFormat::Jpeg,
            quality: QualityIntent::from_quality(73.0),
            lossless: false,
            hints: BTreeMap::new(),
            matte: None,
            trace: Vec::new(),
        };
        assert_eq!(decision.format, ImageFormat::Jpeg);
        assert!(!decision.lossless);
        assert!(!decision.has_hints());
        assert!(decision.matte.is_none());
        assert!(decision.trace.is_empty());
    }

    #[test]
    fn hints_override_effective_quality() {
        let mut hints = BTreeMap::new();
        hints.insert("quality".into(), "80.5".into());
        let decision = FormatDecision {
            format: ImageFormat::WebP,
            quality: QualityIntent::from_quality(73.0),
            lossless: false,
            hints,
            matte: None,
            trace: Vec::new(),
        };
        assert!((decision.effective_quality() - 80.5).abs() < 0.01);
    }

    #[test]
    fn effective_quality_falls_back_to_intent() {
        let decision = FormatDecision {
            format: ImageFormat::Jpeg,
            quality: QualityIntent::from_quality(73.0),
            lossless: false,
            hints: BTreeMap::new(),
            matte: None,
            trace: Vec::new(),
        };
        assert!((decision.effective_quality() - 73.0).abs() < 0.01);
    }

    #[test]
    fn matte_color() {
        let decision = FormatDecision {
            format: ImageFormat::Jpeg,
            quality: QualityIntent::from_quality(73.0),
            lossless: false,
            hints: BTreeMap::new(),
            matte: Some([255, 255, 255]),
            trace: Vec::new(),
        };
        assert_eq!(decision.matte, Some([255, 255, 255]));
    }

    #[test]
    fn trace_records_steps() {
        let decision = FormatDecision {
            format: ImageFormat::WebP,
            quality: QualityIntent::from_quality(73.0),
            lossless: false,
            hints: BTreeMap::new(),
            matte: None,
            trace: alloc::vec![
                SelectionStep::FormatSkipped {
                    format: ImageFormat::Jxl,
                    reason: "not registered",
                },
                SelectionStep::FormatChosen {
                    format: ImageFormat::WebP,
                    reason: "best lossy alpha",
                },
            ],
        };
        assert_eq!(decision.trace.len(), 2);
    }

    #[test]
    fn default_impl() {
        let decision = FormatDecision::default();
        assert_eq!(decision.format, ImageFormat::Jpeg);
        assert!(!decision.lossless);
        assert!(decision.hints.is_empty());
        assert!(decision.matte.is_none());
        assert!(decision.trace.is_empty());
    }

    #[test]
    fn for_format_constructor() {
        let decision = FormatDecision::for_format(ImageFormat::WebP);
        assert_eq!(decision.format, ImageFormat::WebP);
        assert!(!decision.lossless);
    }

    #[test]
    fn for_format_quality_constructor() {
        let decision = FormatDecision::for_format_quality(ImageFormat::Png, 85.0);
        assert_eq!(decision.format, ImageFormat::Png);
        assert!((decision.quality.quality - 85.0).abs() < 0.01);
    }

    #[test]
    fn hints_override_effort_and_avif_speed() {
        let mut hints = BTreeMap::new();
        hints.insert("effort".into(), "7".into());
        let decision = FormatDecision {
            format: ImageFormat::Jxl,
            hints,
            ..Default::default()
        };
        assert_eq!(decision.effective_effort(), Some(7));

        let mut avif_hints = BTreeMap::new();
        avif_hints.insert("speed".into(), "4".into());
        let avif_decision = FormatDecision {
            format: ImageFormat::Avif,
            hints: avif_hints,
            ..Default::default()
        };
        assert_eq!(avif_decision.effective_effort(), Some(6));
    }
}
