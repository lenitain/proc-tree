//! Atomic bootstrap and handoff (RUN-11, F-02~F-04/F-03A).
//!
//! The [`BootstrapBuilder`] buffers source observations, builds a fresh
//! candidate tracker from a snapshot (outside any publication lock), replays
//! buffered observations up to the capture-window barrier, and hands the
//! candidate to the caller for a single atomic swap. Candidate revisions and
//! changes stay private until the swap publishes them (F-03A).

use crate::core::TrackerConfig;
use crate::core::batch::CapacityKind;
use crate::core::input::{EventMeta, LifecycleEvent, SnapshotEntry, SnapshotMeta, SourceId};
use crate::core::output::{ApplyOutcome, ProcessChange};
use crate::core::tracker::ProcessTracker;

/// Why a bootstrap failed (F-03A): the committed tracker is untouched and
/// the candidate is discarded. A source without a reliable barrier is not
/// an error — it completes best-effort (F-04).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootstrapError {
    /// The snapshot window is internally inconsistent or the candidate
    /// failed post-build validation.
    ValidationFailed,
    /// The buffered stream violates the source ordering contract (cursor
    /// regression within one source) — a replay input error (F-03A).
    ReplayError,
    /// The candidate could not be provisioned.
    CapacityExhausted(CapacityKind),
}

/// Bootstrap report (F-03/F-04).
#[derive(Debug, Clone)]
pub struct BootstrapReport {
    pub entries_consumed: usize,
    pub replayed: usize,
    /// Buffered observations past the barrier; the caller applies them to
    /// the published tracker through the normal path (F-03 step 5).
    pub remaining: Vec<LifecycleEvent>,
    /// True when no reliable barrier existed and the replay was best-effort;
    /// continuity is not upgraded (F-04).
    pub best_effort: bool,
    /// The candidate's own revision before publication; the published
    /// revision is assigned at the swap.
    pub candidate_revision: u64,
}

/// Standard bootstrap protocol (F-03): the source buffers events, the
/// snapshot and capture window are described, a fresh candidate is built and
/// replayed to the barrier, and the caller swaps it in with one write lock.
pub struct BootstrapBuilder {
    config: TrackerConfig,
    buffered: Vec<LifecycleEvent>,
}

impl BootstrapBuilder {
    /// Start a bootstrap for `config`.
    pub fn new(config: TrackerConfig) -> Self {
        Self {
            config,
            buffered: Vec::new(),
        }
    }

    /// Buffer an observation received before the snapshot was captured.
    /// Buffered observations are replayed into the candidate in order.
    pub fn buffer(&mut self, obs: LifecycleEvent) {
        self.buffered.push(obs);
    }

    /// Number of buffered observations.
    pub fn buffered(&self) -> usize {
        self.buffered.len()
    }

    /// Build a candidate tracker from the snapshot, replay buffered
    /// observations up to the capture-window barrier, and validate.
    ///
    /// Runs entirely outside any publication lock (F-02). On error the
    /// candidate is discarded and nothing is published (F-03A).
    pub fn build(
        self,
        entries: impl IntoIterator<Item = SnapshotEntry>,
        meta: &SnapshotMeta,
    ) -> Result<(ProcessTracker, BootstrapReport, Vec<ProcessChange>), BootstrapError> {
        // Snapshot validation (F-03A): an internally inconsistent capture
        // window cannot bound the replay.
        if matches!((meta.window.from, meta.window.to), (Some(f), Some(t)) if t < f) {
            return Err(BootstrapError::ValidationFailed);
        }
        let mut candidate = ProcessTracker::new(self.config);
        let mut changes = Vec::new();
        let mut remaining = Vec::new();

        // 1. Reconcile the snapshot into the fresh candidate.
        let report = candidate.reconcile_into(entries, meta, &mut changes);
        if report.rejected_stale || !candidate.invariant_errors().is_empty() {
            return Err(BootstrapError::ValidationFailed);
        }

        // 2. Replay buffered observations up to the barrier (F-04: without a
        // reliable barrier the replay is best-effort and continuity is not
        // upgraded).
        let barrier = meta.window.to;
        let mut replayed = 0usize;
        let mut best_effort = false;
        // 2. Replay buffered observations up to the barrier (F-04: without a
        // reliable barrier the replay is best-effort and continuity is not
        // upgraded). A cursor regression within one source violates the
        // ordering contract (SEM-16) and aborts the bootstrap (F-03A).
        let mut last_cursor: std::collections::HashMap<SourceId, u64> =
            std::collections::HashMap::new();
        for obs in self.buffered {
            let inside = match barrier {
                // An unknown time cannot prove the observation is after the
                // barrier, so keep it on the best-effort side.
                Some(to) => obs.timestamp().is_none_or(|ts| ts <= to),
                None => {
                    best_effort = true;
                    true
                }
            };
            if !inside {
                remaining.push(obs);
                continue;
            }
            let meta = obs.meta();
            if let Some(cursor) = meta.cursor
                && last_cursor
                    .get(&meta.src)
                    .is_some_and(|prev| cursor < *prev)
            {
                // Cursor regression within one source violates the ordering
                // contract (SEM-16): the buffered stream is not trustworthy
                // (F-03A).
                return Err(BootstrapError::ReplayError);
            }
            if let Some(cursor) = meta.cursor {
                last_cursor.insert(meta.src, cursor);
            }
            let (outcome, mut cs) = candidate.apply(&obs);
            if let ApplyOutcome::Rejected(_) = outcome {
                return Err(BootstrapError::ReplayError);
            }
            changes.append(&mut cs);
            replayed += 1;
        }
        if best_effort {
            candidate.note_best_effort();
        }
        if !candidate.invariant_errors().is_empty() {
            return Err(BootstrapError::ValidationFailed);
        }
        let candidate_revision = candidate.revision();

        Ok((
            candidate,
            BootstrapReport {
                entries_consumed: report.entries_consumed,
                replayed,
                remaining,
                best_effort,
                candidate_revision,
            },
            changes,
        ))
    }
}

impl LifecycleEvent {
    fn meta(&self) -> &EventMeta {
        match self {
            LifecycleEvent::Spawn { meta, .. }
            | LifecycleEvent::Exec { meta, .. }
            | LifecycleEvent::Exit { meta, .. }
            | LifecycleEvent::ParentObserved { meta, .. } => meta,
        }
    }
}
