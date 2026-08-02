//! Batch and change-output contract (RUN-08, Phase E): prefix-commit
//! semantics, the single-commit-revision rule (invariant 12), and the
//! grow/no-grow capacity split (E-03A/E-03B).

use std::ops::Range;

/// Why a batch stopped before consuming all items (E-03A).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum StopReason {
    /// A fallible iterator produced an error before the current item; the
    /// item was not consumed and caused no mutation.
    DecodeError,
    /// A no-grow capacity contract was exhausted before the current item;
    /// [`CapacityKind`] names the resource.
    CapacityExhausted(CapacityKind),
    /// The configured [`StopPolicy`] triggered on a non-applied item.
    StopPolicy,
}

/// Which resource a no-grow batch ran out of (E-03B).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum CapacityKind {
    Processes,
    Tasks,
    Tombstones,
    KnownTasks,
    Children,
    /// The caller-provided change output buffer has no spare capacity.
    Changes,
}

/// Per-batch stop policy (E-03A): by default non-applied items are counted
/// and processing continues; a strict policy stops at the first
/// non-applied item.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum StopPolicy {
    #[default]
    Continue,
    StopOnFirstNonApplied,
}

/// What a batch consumed and committed (E-03A): partial success is never
/// mistakable for full success.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct BatchReport {
    /// Number of fully consumed observations.
    pub consumed: usize,
    pub applied: usize,
    pub duplicate: usize,
    pub ignored_stale: usize,
    pub ambiguous: usize,
    pub rejected: usize,
    /// Index of the first unconsumed observation; `None` when the whole
    /// input was consumed.
    pub stop_index: Option<usize>,
    pub stop_reason: Option<StopReason>,
    /// Append range into the caller-provided change buffer (invariant 12).
    pub changes_appended: Range<usize>,
    /// The single commit revision of this batch. Advances only when the
    /// batch actually changed state (E-03A).
    pub commit_revision: u64,
}

impl BatchReport {
    /// Create an empty report for a batch starting at `change_start` in the
    /// caller's buffer, before any item was consumed.
    pub fn new(change_start: usize, current_revision: u64) -> Self {
        Self {
            consumed: 0,
            applied: 0,
            duplicate: 0,
            ignored_stale: 0,
            ambiguous: 0,
            rejected: 0,
            stop_index: None,
            stop_reason: None,
            changes_appended: change_start..change_start,
            commit_revision: current_revision,
        }
    }

    /// True when every input observation was consumed.
    pub fn completed(&self) -> bool {
        self.stop_reason.is_none()
    }
}

/// What a snapshot reconcile consumed and committed (F-01/F-05A).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ReconcileReport {
    /// Snapshot entries fully consumed (zombie-residue skips are counted).
    pub entries_consumed: usize,
    pub appeared: usize,
    pub retired: usize,
    pub tasks_appeared: usize,
    pub tasks_retired: usize,
    pub edges_changed: usize,
    pub anomalies: usize,
    /// The single commit revision of this reconcile (F-05A step 5).
    pub commit_revision: u64,
    /// Append range into the caller-provided change buffer.
    pub changes_appended: std::ops::Range<usize>,
    /// True when the snapshot was rejected as stale (F-11).
    pub rejected_stale: bool,
}

impl ReconcileReport {
    /// Empty report for a reconcile starting at `change_start`.
    pub fn new(change_start: usize, current_revision: u64) -> Self {
        Self {
            entries_consumed: 0,
            appeared: 0,
            retired: 0,
            tasks_appeared: 0,
            tasks_retired: 0,
            edges_changed: 0,
            anomalies: 0,
            commit_revision: current_revision,
            changes_appended: change_start..change_start,
            rejected_stale: false,
        }
    }

    /// Report for a stale-rejected snapshot (F-11): nothing was consumed.
    pub fn stale(change_start: usize, current_revision: u64) -> Self {
        Self {
            rejected_stale: true,
            ..Self::new(change_start, current_revision)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_completed_semantics() {
        let base = BatchReport {
            consumed: 2,
            applied: 2,
            duplicate: 0,
            ignored_stale: 0,
            ambiguous: 0,
            rejected: 0,
            stop_index: None,
            stop_reason: None,
            changes_appended: 0..3,
            commit_revision: 7,
        };
        assert!(base.completed());
        let stopped = BatchReport {
            stop_reason: Some(StopReason::StopPolicy),
            ..base
        };
        assert!(!stopped.completed());
    }
}
