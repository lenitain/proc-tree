//! Programming-error surface for the core API (not per-item outcomes;
//! those are [`crate::core::output::ApplyOutcome`]).

use crate::core::input::SourceHandle;

/// A misuse/contract violation the caller must fix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// The [`SourceHandle`] was never registered.
    UnknownSource(SourceHandle),
    /// The observation/snapshot targets a different domain than the tracker.
    DomainMismatch,
    /// A no-grow capacity contract was exhausted.
    CapacityExhausted,
    /// Invariant violation inside the tracker (debug-only expectation).
    Internal(&'static str),
}

/// Result alias for core API contract errors.
pub type Result<T> = std::result::Result<T, Error>;

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::UnknownSource(h) => write!(f, "unknown source handle {h:?}"),
            Error::DomainMismatch => write!(f, "input domain does not match the tracker domain"),
            Error::CapacityExhausted => write!(f, "capacity exhausted"),
            Error::Internal(msg) => write!(f, "internal invariant violation: {msg}"),
        }
    }
}

impl std::error::Error for Error {}
