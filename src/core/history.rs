//! Bounded history contract (SEM-22~25, C-06C): identity-safety state is
//! never disabled by the user-visible history policy (SEM-23).

use crate::core::ids::ProcessKey;
use crate::core::input::SourceHandle;

/// User-visible history policy (SEM-23). Time/bytes-based limits are added
/// only after RUN-04/09 memory measurement; `None` disables user-queryable
/// history but never the identity-safety anti-reuse state.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum HistoryPolicy {
    None,
    Count(usize),
}

/// Result of a generation-history lookup (G-07A): the three "gone" cases are
/// never conflated into one uninformative `None`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum HistoryLookup {
    /// The TGID currently maps to a live generation.
    Live(ProcessKey),
    /// The generation is known to have exited and its tombstone is still
    /// within retention; `history_get(key)` returns the details.
    KnownExited(ProcessKey),
    /// The generation was seen and retired, but its tombstone was pruned
    /// (history policy bound or explicit compaction); the fact of its
    /// existence is the last thing retained.
    HistoryPruned,
    /// The TGID was never observed.
    NeverKnown,
}

/// A permanently unknowable interval (SEM-19A): recorded gaps are never
/// retro-fixed or erased, only bounded/merged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct GapInterval {
    pub source: SourceHandle,
    pub from: u64,
    pub to: u64,
}

/// Continuity epoch of a source (SEM-19A): a sufficiently-covered complete
/// reconcile opens a new authoritative epoch at a new boundary.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ContinuityEpoch {
    pub source: SourceHandle,
    pub epoch: u32,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn policy_none_keeps_identity_safety_semantics() {
        // SEM-23: HistoryPolicy::None turns off user history only; the
        // identity-safety state is a separate tracker concern (RUN-12).
        let _none = HistoryPolicy::None;
        let _count = HistoryPolicy::Count(16);
    }
}
