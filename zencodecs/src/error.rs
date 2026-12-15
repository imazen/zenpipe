//! Unified error types for codec operations.
//!
//! Uses `whereat::At<CodecError>` for production error location tracing.

use alloc::boxed::Box;
use alloc::string::String;

use crate::ImageFormat;

/// Result type alias using `At<CodecError>` for automatic location tracking.
pub type Result<T> = core::result::Result<T, whereat::At<CodecError>>;

/// Unified error type for codec operations.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum CodecError {
    /// Format not recognized from magic bytes.
    #[error("unrecognized image format")]
    UnrecognizedFormat,
    /// Format recognized but the codec isn't compiled in (feature not enabled
    /// at build time). For a codec that IS compiled in but disabled at
    /// runtime via [`AllowedFormats`](crate::AllowedFormats), see
    /// [`DisabledFormat`](Self::DisabledFormat) instead.
    #[error("format {0:?} not supported (codec not compiled in)")]
    UnsupportedFormat(ImageFormat),
    /// Format doesn't support requested operation.
    #[error("format {format:?} does not support: {detail}")]
    UnsupportedOperation {
        format: ImageFormat,
        detail: &'static str,
    },
    /// The animation cannot be represented with the requested fidelity.
    #[error("cannot transcode animation to {format:?}: {reason}")]
    AnimationRefused {
        format: ImageFormat,
        reason: crate::transcode::AnimationRefusal,
    },
    /// Format's codec IS compiled in, but disabled at runtime by the
    /// [`AllowedFormats`](crate::AllowedFormats) registry for this request.
    /// For a codec that isn't compiled in at all, see
    /// [`UnsupportedFormat`](Self::UnsupportedFormat) instead.
    #[error("format {0:?} is disabled in the codec registry")]
    DisabledFormat(ImageFormat),
    /// Input validation failed.
    #[error("invalid input: {0}")]
    InvalidInput(String),
    /// Resource limit exceeded.
    #[error("limit exceeded: {0}")]
    LimitExceeded(String),
    /// Operation stopped via cancellation or deadline (`enough::StopReason`).
    #[error("operation stopped: {0}")]
    Stopped(enough::StopReason),
    /// Allocation failure.
    #[error("out of memory")]
    Oom,
    /// No suitable encoder found for auto-selection.
    #[error("no suitable encoder found for auto-selection")]
    NoSuitableEncoder,
    /// Color management error.
    #[cfg(feature = "cms")]
    #[error("color management error: {0}")]
    ColorManagement(String),
    /// Underlying codec error.
    #[error("codec error ({format:?}): {source}")]
    Codec {
        format: ImageFormat,
        #[source]
        source: Box<dyn core::error::Error + Send + Sync>,
    },
}

impl From<enough::StopReason> for CodecError {
    fn from(reason: enough::StopReason) -> Self {
        Self::Stopped(reason)
    }
}

/// Recover a [`CodecError`] from an error chain, tolerating a single `Box` layer
/// in either position (matching `zencodec`'s envelope recovery).
fn recover_zencodecs_error<'a>(
    error: &'a (dyn core::error::Error + 'static),
) -> Option<&'a CodecError> {
    if let Some(ce) = zencodec::find_cause::<CodecError>(error) {
        return Some(ce);
    }
    if let Some(b) = zencodec::find_cause::<Box<whereat::At<CodecError>>>(error) {
        return Some(b.error());
    }
    if let Some(at) = zencodec::find_cause::<whereat::At<Box<CodecError>>>(error) {
        return Some(&**at.error());
    }
    if let Some(b) = zencodec::find_cause::<Box<CodecError>>(error) {
        return Some(&**b);
    }
    None
}

/// Extract an [`enough::StopReason`] from a codec error chain if the failure
/// represents cooperative cancellation or a deadline timeout.
fn extract_stop_reason(error: &(dyn core::error::Error + 'static)) -> Option<enough::StopReason> {
    if let Some(zencodec::ErrorCategory::Stopped(reason)) =
        zencodec::CodecErrorExt::error_category(error)
    {
        return Some(reason);
    }
    if let Some(zencodec::decode::StepError::Cancelled(reason)) =
        zencodec::find_cause::<zencodec::decode::StepError<zencodec::decode::ErasedError>>(error)
    {
        return Some(*reason);
    }
    if let Some(CodecError::Stopped(reason)) = recover_zencodecs_error(error) {
        return Some(*reason);
    }
    None
}

// Conversion helpers for codec-specific errors
impl CodecError {
    /// Wrap a codec-specific error, lifting cooperative cancellation/timeouts
    /// (`zencodec::ErrorCategory::Stopped` or `enough::StopReason`) into
    /// [`CodecError::Stopped`].
    ///
    /// Use with `at!()` to capture location:
    /// ```ignore
    /// .map_err(|e| at!(CodecError::from_codec(ImageFormat::Png, e)))
    /// ```
    pub fn from_codec<E>(format: ImageFormat, error: E) -> Self
    where
        E: core::error::Error + Send + Sync + 'static,
    {
        if let Some(reason) = extract_stop_reason(&error) {
            return CodecError::Stopped(reason);
        }
        CodecError::Codec {
            format,
            source: Box::new(error),
        }
    }

    /// Wrap a pre-boxed codec error (from dyn dispatch), lifting cooperative
    /// cancellation/timeouts into [`CodecError::Stopped`].
    pub fn from_codec_boxed(
        format: ImageFormat,
        source: Box<dyn core::error::Error + Send + Sync>,
    ) -> Self {
        if let Some(reason) = extract_stop_reason(source.as_ref()) {
            return CodecError::Stopped(reason);
        }
        CodecError::Codec { format, source }
    }
}

#[cfg(test)]
mod stop_reason_tests {
    use super::*;
    use enough::StopReason;

    #[test]
    fn from_codec_recovers_stop_reason_across_boxed_and_step_shapes() {
        for reason in [StopReason::Cancelled, StopReason::TimedOut] {
            let envelope = || {
                zencodec::CodecError::new(Some("test"), zencodec::ErrorCategory::Stopped(reason))
            };

            // Canonical At<zencodec::CodecError>
            let err = CodecError::from_codec(ImageFormat::Png, whereat::At::wrap(envelope()));
            assert!(
                matches!(err, CodecError::Stopped(r) if r == reason),
                "At<CodecError> expected Stopped({reason:?}), got {err:?}"
            );

            // Bare zencodec::CodecError
            let err = CodecError::from_codec(ImageFormat::Png, envelope());
            assert!(
                matches!(err, CodecError::Stopped(r) if r == reason),
                "CodecError expected Stopped({reason:?}), got {err:?}"
            );

            // Box<At<zencodec::CodecError>> (Box::source() skips past the boxed envelope)
            let boxed_at: Box<dyn core::error::Error + Send + Sync> =
                Box::new(Box::new(whereat::At::wrap(envelope())));
            let err = CodecError::from_codec_boxed(ImageFormat::Png, boxed_at);
            assert!(
                matches!(err, CodecError::Stopped(r) if r == reason),
                "Box<At<CodecError>> expected Stopped({reason:?}), got {err:?}"
            );

            // At<Box<zencodec::CodecError>>
            let at_boxed: Box<dyn core::error::Error + Send + Sync> =
                Box::new(whereat::At::wrap(Box::new(envelope())));
            let err = CodecError::from_codec_boxed(ImageFormat::Png, at_boxed);
            assert!(
                matches!(err, CodecError::Stopped(r) if r == reason),
                "At<Box<CodecError>> expected Stopped({reason:?}), got {err:?}"
            );

            // Box<zencodec::CodecError>
            let bare_boxed: Box<dyn core::error::Error + Send + Sync> =
                Box::new(Box::new(envelope()));
            let err = CodecError::from_codec_boxed(ImageFormat::Png, bare_boxed);
            assert!(
                matches!(err, CodecError::Stopped(r) if r == reason),
                "Box<CodecError> expected Stopped({reason:?}), got {err:?}"
            );

            // StepError::Cancelled
            let step: zencodec::decode::StepError<zencodec::decode::ErasedError> =
                zencodec::decode::StepError::Cancelled(reason);
            let err = CodecError::from_codec(ImageFormat::Png, step);
            assert!(
                matches!(err, CodecError::Stopped(r) if r == reason),
                "StepError::Cancelled expected Stopped({reason:?}), got {err:?}"
            );

            // Nested boxed zencodecs::CodecError::Stopped
            let nested: Box<dyn core::error::Error + Send + Sync> =
                Box::new(Box::new(whereat::At::wrap(CodecError::Stopped(reason))));
            let err = CodecError::from_codec_boxed(ImageFormat::Png, nested);
            assert!(
                matches!(err, CodecError::Stopped(r) if r == reason),
                "Box<At<zencodecs::CodecError>> expected Stopped({reason:?}), got {err:?}"
            );
        }
    }

    #[test]
    fn from_codec_preserves_non_stop_errors_as_codec() {
        let non_stop = zencodec::CodecError::new(
            Some("test"),
            zencodec::ErrorCategory::Image(zencodec::errors::ImageError::Malformed),
        );
        let err = CodecError::from_codec(ImageFormat::Png, whereat::At::wrap(non_stop));
        assert!(matches!(
            err,
            CodecError::Codec {
                format: ImageFormat::Png,
                ..
            }
        ));
    }
}
