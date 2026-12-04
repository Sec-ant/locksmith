//! Common command failures and their process exit statuses.
use locksmith::LockfileError;
use std::{error::Error, fmt};

pub(super) type Result<T> = std::result::Result<T, Box<dyn Error>>;

/// Explicit CLI usage error (exit code 2).
#[derive(Debug)]
pub(super) struct UsageError(pub(super) String);

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl Error for UsageError {}

/// Exit status for a command that has already reported its result.
#[derive(Debug)]
pub(super) struct ExitStatus(pub(super) u8);

impl fmt::Display for ExitStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "exited with status {}", self.0)
    }
}

impl Error for ExitStatus {}

pub(super) fn error_status(error: &(dyn Error + 'static), validating: bool) -> u8 {
    match error.downcast_ref::<LockfileError>() {
        Some(
            LockfileError::Conflicts(_)
            | LockfileError::ResolutionRequired { .. }
            | LockfileError::UnmetPeers(_),
        ) => 1,
        Some(
            LockfileError::Parse(_)
            | LockfileError::InvalidDocument(_)
            | LockfileError::InvalidGraph(_)
            | LockfileError::ManifestMismatch { .. },
        ) if validating => 1,
        _ => 2,
    }
}
