//! Deterministic replay adapter (I-01/I-02): the first reference adapter
//! for every core test. The format carries the domain, source epoch,
//! clock/order domain and gaps (I-02) — never a stripped PID triple.
//!
//! Drives the core through the existing public APIs (`apply`, `reconcile`,
//! `apply_source_status`); the same schema feeds the reference model for
//! differential testing.

use crate::{
    DomainId, Observation, ProcessTracker, SnapshotEntry, SnapshotMeta, SourceDescriptor,
    SourceStatus,
};

/// One source of the replay: its capabilities and continuity epoch.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplaySource {
    pub descriptor: SourceDescriptor,
    pub epoch: u32,
}

/// One replay step (I-02): observation, snapshot batch, or source status.
#[derive(Debug, Clone)]
pub enum ReplayStep {
    Obs(Observation),
    Snap {
        entries: Vec<SnapshotEntry>,
        meta: SnapshotMeta,
    },
    Status(SourceStatus),
}

/// A deterministic replay: domain + sources + ordered steps.
#[derive(Debug, Clone)]
pub struct Replay {
    pub domain: DomainId,
    pub sources: Vec<ReplaySource>,
    pub steps: Vec<ReplayStep>,
}

/// Outcome summary of a replay run (capability/assurance tests use it).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReplaySummary {
    pub steps: usize,
    pub applied: u64,
    pub duplicate: u64,
    pub ignored_stale: u64,
    pub ambiguous: u64,
    pub rejected: u64,
    pub changes: usize,
}

/// Replay a script into the tracker through the normal public APIs.
/// Deterministic for a given tracker state and replay.
pub fn apply(tracker: &mut ProcessTracker, replay: &Replay) -> ReplaySummary {
    let mut summary = ReplaySummary::default();
    let mut changes = Vec::new();
    for step in &replay.steps {
        summary.steps += 1;
        match step {
            ReplayStep::Obs(obs) => {
                let (outcome, mut cs) = tracker.apply(obs);
                match outcome {
                    crate::ApplyOutcome::Applied => summary.applied += 1,
                    crate::ApplyOutcome::Duplicate => summary.duplicate += 1,
                    crate::ApplyOutcome::IgnoredStale => summary.ignored_stale += 1,
                    crate::ApplyOutcome::Ambiguous(_) => summary.ambiguous += 1,
                    crate::ApplyOutcome::Rejected(_) => summary.rejected += 1,
                }
                summary.changes += cs.len();
                changes.append(&mut cs);
            }
            ReplayStep::Snap { entries, meta } => {
                let report = tracker.reconcile_into(entries.iter().cloned(), meta, &mut changes);
                summary.changes += report.changes_appended.len();
                if report.rejected_stale {
                    summary.rejected += 1;
                } else {
                    summary.applied += 1;
                }
                if std::env::var("DBG_REPLAY").is_ok() {
                    let live: Vec<_> = tracker.live_keys().collect();
                    let kinds: Vec<_> = changes.iter().map(|c| format!("{:?}", c.kind)).collect();
                    eprintln!(
                        "debug snap: consumed={} appeared={} retired={} entries={} live={live:?} kinds={kinds:?}",
                        report.entries_consumed,
                        report.appeared,
                        report.retired,
                        entries.len()
                    );
                }
            }
            ReplayStep::Status(status) => {
                let _ = tracker.apply_source_status(status);
            }
        }
    }
    let _ = &changes;
    summary
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        CaptureWindow, ClockDomain, Continuity, Coverage, EntryState, HistoryPolicy, OrderDomain,
        StopPolicy, Tgid, Tid, TrackerConfig,
    };

    fn tracker() -> ProcessTracker {
        ProcessTracker::new(TrackerConfig {
            domain: DomainId(1),
            history: HistoryPolicy::Count(16),
            payload: crate::ChangePayloadPolicy::Minimal,
            stop: StopPolicy::Continue,
        })
    }

    #[test]
    fn replay_drives_core_deterministically() {
        // I-01: the same replay applied twice produces identical outcomes.
        let replay = Replay {
            domain: DomainId(1),
            sources: vec![ReplaySource {
                descriptor: SourceDescriptor {
                    order: OrderDomain::ClockCursor,
                    clock: ClockDomain::BootMonotonic,
                    strong_identity: true,
                    metadata: false,
                },
                epoch: 1,
            }],
            steps: vec![
                ReplayStep::Obs(crate::Observation::Fork {
                    meta: crate::ObservationMeta {
                        source: crate::SourceHandle(1),
                        epoch: 1,
                        timestamp: Some(10),
                        clock: ClockDomain::BootMonotonic,
                        cursor: Some(1),
                    },
                    kind: crate::TaskKind::Process,
                    child_tid: Tid(1),
                    child_tgid: Tgid(1),
                    parent_tid: Tid(0),
                    parent_tgid: Tgid(0),
                    evidence: crate::IdentityEvidence::Strong(crate::StartTicks(1)),
                }),
                ReplayStep::Snap {
                    entries: vec![SnapshotEntry {
                        tid: Tid(2),
                        tgid: Tgid(2),
                        ppid: Tgid(1),
                        start_ticks: Some(crate::StartTicks(2)),
                        state: EntryState::Running,
                    }],
                    meta: SnapshotMeta {
                        source: crate::SourceHandle(1),
                        epoch: 1,
                        window: CaptureWindow {
                            from: Some(20),
                            to: Some(30),
                        },
                        coverage: Coverage::FullSystem,
                        clock: ClockDomain::BootMonotonic,
                        visibility: vec![],
                    },
                },
                ReplayStep::Status(SourceStatus {
                    handle: crate::SourceHandle(1),
                    epoch: 1,
                    state: crate::SourceState::Gapped {
                        from: Some(31),
                        to: Some(40),
                    },
                }),
            ],
        };
        let mut t1 = tracker();
        let mut t2 = tracker();
        let s1 = apply(&mut t1, &replay);
        let s2 = apply(&mut t2, &replay);
        assert_eq!(s1, s2, "replay is reproducible");
        eprintln!(
            "debug applied={} rejected={} steps={} live={}",
            s1.applied,
            s1.rejected,
            s1.steps,
            t1.live_count()
        );
        assert_eq!(s1.applied, 2, "one fork + one snapshot");
        assert_eq!(s1.rejected, 0);
        // The complete snapshot contains only PID 2: PID 1 was swept.
        assert_eq!(t1.live_count(), 1);
        assert!(t1.current(Tgid(2)).is_some());
        assert!(matches!(
            t1.history_lookup(Tgid(1)),
            crate::HistoryLookup::KnownExited(_)
        ));
        assert_eq!(
            t1.status().continuity,
            Continuity::Gapped,
            "the replay's gap degraded continuity (I-02 fidelity)"
        );
        assert!(t1.invariant_errors().is_empty());
    }
}
