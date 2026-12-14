use alloc::boxed::Box;
use alloc::string::String;
use core::fmt;

/// Result type with `whereat::At<PipeError>` as the error.
pub type PipeResult<T> = Result<T, whereat::At<PipeError>>;

/// Recover a `T` from an error chain, tolerating a single `Box` layer in
/// either position alongside `whereat::At<T>`.
fn recover_error<'a, T: core::error::Error + 'static>(
    error: &'a (dyn core::error::Error + 'static),
) -> Option<&'a T> {
    if let Some(found) = zencodec::find_cause::<T>(error) {
        return Some(found);
    }
    if let Some(boxed_at) = zencodec::find_cause::<Box<whereat::At<T>>>(error) {
        return Some(boxed_at.error());
    }
    if let Some(at_boxed) = zencodec::find_cause::<whereat::At<Box<T>>>(error) {
        return Some(&**at_boxed.error());
    }
    if let Some(boxed) = zencodec::find_cause::<Box<T>>(error) {
        return Some(&**boxed);
    }
    None
}

/// Extract the [`enough::StopReason`] from a codec or pipeline failure that
/// represents cooperative cancellation or a deadline timeout (including
/// [`zencodec::ErrorCategory::Stopped`] through single-boxed envelopes,
/// [`zencodec::decode::StepError::Cancelled`], `zencodecs::CodecError::Stopped`,
/// or a nested [`PipeError::Stopped`]), which zenpipe reports as
/// [`PipeError::Stopped`].
pub(crate) fn codec_stop_reason(
    error: &(dyn core::error::Error + 'static),
) -> Option<enough::StopReason> {
    if let Some(PipeError::Stopped(reason)) = recover_error::<PipeError>(error) {
        return Some(*reason);
    }
    #[cfg(feature = "zennode")]
    if let Some(zencodecs::CodecError::Stopped(reason)) =
        recover_error::<zencodecs::CodecError>(error)
    {
        return Some(*reason);
    }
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
    None
}

/// Pipeline execution error.
#[derive(Debug)]
#[non_exhaustive]
pub enum PipeError {
    /// Upstream source produced data in an unexpected format.
    FormatMismatch {
        expected: Box<crate::PixelFormat>,
        got: Box<crate::PixelFormat>,
    },
    /// Resize operation failed.
    Resize(String),
    /// Strip dimensions don't match expectations.
    DimensionMismatch(String),
    /// Resource limit exceeded (dimensions, pixel count, or memory).
    LimitExceeded(String),
    /// Operation stopped via cancellation or deadline (`enough::StopReason`).
    Stopped(enough::StopReason),
    /// Generic operation error.
    Op(String),
    /// Error from a codec or downstream crate, with preserved error type.
    Codec(Box<dyn core::error::Error + Send + Sync>),
}

impl fmt::Display for PipeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::FormatMismatch { expected, got } => {
                write!(f, "format mismatch: expected {expected:?}, got {got:?}")
            }
            Self::Resize(msg) => write!(f, "resize: {msg}"),
            Self::DimensionMismatch(msg) => write!(f, "dimension mismatch: {msg}"),
            Self::LimitExceeded(msg) => write!(f, "limit exceeded: {msg}"),
            Self::Stopped(reason) => write!(f, "operation stopped: {reason}"),
            Self::Op(msg) => write!(f, "operation: {msg}"),
            Self::Codec(e) => write!(f, "codec: {e}"),
        }
    }
}

impl core::error::Error for PipeError {
    fn source(&self) -> Option<&(dyn core::error::Error + 'static)> {
        match self {
            Self::Codec(e) => Some(e.as_ref()),
            _ => None,
        }
    }
}

impl From<enough::StopReason> for PipeError {
    fn from(reason: enough::StopReason) -> Self {
        Self::Stopped(reason)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use enough::StopReason;

    #[test]
    fn codec_stop_reason_recovers_all_stopped_shapes() {
        for reason in [StopReason::TimedOut, StopReason::Cancelled] {
            let envelope = || {
                zencodec::CodecError::new(Some("test"), zencodec::ErrorCategory::Stopped(reason))
            };

            // Canonical At<zencodec::CodecError>
            let err = whereat::At::wrap(envelope());
            assert_eq!(codec_stop_reason(&err), Some(reason));

            // Box<At<zencodec::CodecError>>
            let boxed_at: Box<dyn core::error::Error + Send + Sync> =
                Box::new(Box::new(whereat::At::wrap(envelope())));
            assert_eq!(codec_stop_reason(boxed_at.as_ref()), Some(reason));

            // At<Box<zencodec::CodecError>>
            let at_boxed: Box<dyn core::error::Error + Send + Sync> =
                Box::new(whereat::At::wrap(Box::new(envelope())));
            assert_eq!(codec_stop_reason(at_boxed.as_ref()), Some(reason));

            // StepError::Cancelled
            let step: zencodec::decode::StepError<zencodec::decode::ErasedError> =
                zencodec::decode::StepError::Cancelled(reason);
            assert_eq!(codec_stop_reason(&step), Some(reason));

            // Nested PipeError::Stopped (direct and boxed)
            let pipe_err = PipeError::Stopped(reason);
            assert_eq!(codec_stop_reason(&pipe_err), Some(reason));
            let boxed_pipe: Box<dyn core::error::Error + Send + Sync> =
                Box::new(Box::new(whereat::At::wrap(PipeError::Stopped(reason))));
            assert_eq!(codec_stop_reason(boxed_pipe.as_ref()), Some(reason));

            #[cfg(feature = "zennode")]
            {
                let zcs_boxed: Box<dyn core::error::Error + Send + Sync> = Box::new(Box::new(
                    whereat::At::wrap(zencodecs::CodecError::Stopped(reason)),
                ));
                assert_eq!(codec_stop_reason(zcs_boxed.as_ref()), Some(reason));
            }
        }
    }

    #[test]
    fn codec_stop_reason_returns_none_for_non_stop_errors() {
        let non_stop = zencodec::CodecError::new(
            Some("test"),
            zencodec::ErrorCategory::Image(zencodec::errors::ImageError::Malformed),
        );
        assert_eq!(codec_stop_reason(&non_stop), None);
        assert_eq!(codec_stop_reason(&PipeError::Op("boom".into())), None);
    }
}
