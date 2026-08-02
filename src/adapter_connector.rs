//! proc-connector-shaped adapter (I-12~I-17): maps cn_proc numeric
//! messages into core observations with per-CPU sequence handling.
//!
//! - I-12: numeric only, no `/proc`, no String config.
//! - I-13: per-CPU sequence → the core cursor `(cpu << 32) | seq`; gap
//!   detection stays within one CPU (SEM-15).
//! - I-14: sequence jumps → `SourceStatus::Gapped`; overrun counts →
//!   `SourceStatus::Overrun`.
//! - I-15: the FORK four-tuple distinguishes process from thread.
//! - I-16: messages are transformed in order; the caller feeds the tracker
//!   in the same order (SEM-16).
//! - I-17: the bootstrap recipe (polling + connector) is a test below.

use std::collections::HashMap;

use crate::{
    ClockDomain, IdentityEvidence, Observation, ObservationMeta, SourceHandle, SourceState,
    SourceStatus, StartTicks, TaskKind, Tgid, Tid,
};

/// A cn_proc-shaped message (PROC_CN_MCAST): per-CPU sequence + boot
/// timestamp + one lifecycle event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CncMsg {
    pub cpu: u32,
    pub seq: u32,
    pub timestamp_ns: u64,
    pub event: CncEvent,
}

/// cn_proc lifecycle events (numeric only, I-12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CncEvent {
    /// PROC_EVENT_FORK with the full parent/child TID/TGID four-tuple
    /// (I-15): `child_pid == child_tgid` is a process, otherwise a thread.
    Fork {
        parent_pid: u32,
        parent_tgid: u32,
        child_pid: u32,
        child_tgid: u32,
    },
    Exec {
        pid: u32,
        tgid: u32,
    },
    /// PROC_EVENT_EXIT is a task exit (SEM-09A).
    Exit {
        pid: u32,
        tgid: u32,
    },
    /// PROC_EVENT_UID: metadata projection is procf's job (I-06); v1
    /// ignores UID events (documented).
    Uid {
        pid: u32,
        tgid: u32,
        uid: u32,
    },
}

/// Maps cn_proc messages into core inputs (I-13/I-14).
pub struct ConnectorMapper {
    handle: SourceHandle,
    epoch: u32,
    per_cpu_last: HashMap<u32, u32>,
}

impl ConnectorMapper {
    pub fn new(handle: SourceHandle, epoch: u32) -> Self {
        Self {
            handle,
            epoch,
            per_cpu_last: HashMap::new(),
        }
    }

    /// Map one message. Returns the observations to feed the tracker (in
    /// order) and an optional `SourceStatus` when the sequence signals a
    /// gap (I-14). The per-CPU sequence jump is detected within one CPU
    /// only (SEM-15); `seq == last` (redelivery) is not a gap — the core's
    /// dedupe handles it.
    pub fn map(&mut self, msg: CncMsg) -> (Vec<Observation>, Option<SourceStatus>) {
        let mut status = None;
        if let Some(last) = self.per_cpu_last.get(&msg.cpu)
            && msg.seq > last + 1
        {
            status = Some(SourceStatus {
                handle: self.handle,
                epoch: self.epoch,
                state: SourceState::Gapped {
                    from: Some(*last as u64 + 1),
                    to: Some(msg.seq as u64 - 1),
                },
            });
        }
        self.per_cpu_last.insert(msg.cpu, msg.seq);
        let meta = ObservationMeta {
            source: self.handle,
            epoch: self.epoch,
            timestamp: Some(msg.timestamp_ns),
            clock: ClockDomain::BootMonotonic,
            cursor: Some(((msg.cpu as u64) << 32) | msg.seq as u64),
        };
        let observations = match msg.event {
            CncEvent::Fork {
                parent_pid,
                parent_tgid,
                child_pid,
                child_tgid,
            } => vec![Observation::Fork {
                meta,
                kind: if child_pid == child_tgid {
                    TaskKind::Process
                } else {
                    TaskKind::Thread
                },
                child_tid: Tid(child_pid),
                child_tgid: Tgid(child_tgid),
                parent_tid: Tid(parent_pid),
                parent_tgid: Tgid(parent_tgid),
                // Contextual: identity rests on the unbroken per-CPU
                // sequence (SEM-05A) — never strong.
                evidence: IdentityEvidence::Contextual,
            }],
            CncEvent::Exec { pid, tgid } => {
                vec![Observation::Exec {
                    meta,
                    tid: Tid(pid),
                    tgid: Tgid(tgid),
                }]
            }
            CncEvent::Exit { pid, tgid } => {
                vec![Observation::TaskExit {
                    meta,
                    tid: Tid(pid),
                    tgid: Tgid(tgid),
                }]
            }
            CncEvent::Uid { .. } => Vec::new(),
        };
        (observations, status)
    }

    /// Report an overrun counter change (I-14).
    pub fn overrun(&self, count: u64) -> SourceStatus {
        SourceStatus {
            handle: self.handle,
            epoch: self.epoch,
            state: SourceState::Overrun { count },
        }
    }
}

/// Convenience: `StartTicks` construction for tests/procf-shaped callers.
#[allow(dead_code)]
fn _ticks(t: u64) -> StartTicks {
    StartTicks(t)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{ApplyOutcome, HistoryPolicy, ProcessTracker, StopPolicy, TrackerConfig};

    fn tracker() -> ProcessTracker {
        ProcessTracker::new(TrackerConfig {
            domain: crate::DomainId(1),
            history: HistoryPolicy::Count(16),
            payload: crate::ChangePayloadPolicy::Minimal,
            stop: StopPolicy::Continue,
        })
    }

    #[test]
    fn fork_four_tuple_distinguishes_process_and_thread() {
        let mut mapper = ConnectorMapper::new(SourceHandle(1), 1);
        let (obs, status) = mapper.map(CncMsg {
            cpu: 0,
            seq: 1,
            timestamp_ns: 100,
            event: CncEvent::Fork {
                parent_pid: 1,
                parent_tgid: 1,
                child_pid: 100,
                child_tgid: 100,
            },
        });
        assert!(status.is_none());
        assert!(matches!(
            obs[0],
            Observation::Fork {
                kind: TaskKind::Process,
                ..
            }
        ));
        let (obs, _) = mapper.map(CncMsg {
            cpu: 0,
            seq: 2,
            timestamp_ns: 110,
            event: CncEvent::Fork {
                parent_pid: 100,
                parent_tgid: 100,
                child_pid: 200,
                child_tgid: 100,
            },
        });
        assert!(matches!(
            obs[0],
            Observation::Fork {
                kind: TaskKind::Thread,
                ..
            }
        ));
    }

    #[test]
    fn per_cpu_sequence_gap_maps_to_gapped() {
        let mut mapper = ConnectorMapper::new(SourceHandle(1), 1);
        let (_, status) = mapper.map(CncMsg {
            cpu: 0,
            seq: 5,
            timestamp_ns: 0,
            event: CncEvent::Exit { pid: 1, tgid: 1 },
        });
        assert!(status.is_none(), "first message has no predecessor");
        // Jump 5 -> 9: messages 6..8 lost on this CPU.
        let (_, status) = mapper.map(CncMsg {
            cpu: 0,
            seq: 9,
            timestamp_ns: 1,
            event: CncEvent::Exit { pid: 2, tgid: 2 },
        });
        assert!(matches!(
            status,
            Some(SourceStatus {
                state: SourceState::Gapped {
                    from: Some(6),
                    to: Some(8)
                },
                ..
            })
        ));
    }

    #[test]
    fn connector_drives_the_core_without_proc() {
        // I-16/I-12: the connector stream feeds the core; the tracker never
        // touches /proc.
        let mut mapper = ConnectorMapper::new(SourceHandle(1), 1);
        let mut t = tracker();
        for (i, ev) in [
            CncEvent::Fork {
                parent_pid: 0,
                parent_tgid: 0,
                child_pid: 1,
                child_tgid: 1,
            },
            CncEvent::Fork {
                parent_pid: 1,
                parent_tgid: 1,
                child_pid: 100,
                child_tgid: 1,
            },
            CncEvent::Exit { pid: 100, tgid: 1 },
        ]
        .iter()
        .enumerate()
        {
            let (obs, status) = mapper.map(CncMsg {
                cpu: 0,
                seq: i as u32 + 1,
                timestamp_ns: i as u64 * 10,
                event: *ev,
            });
            if let Some(s) = status {
                let _ = t.apply_source_status(&s);
            }
            for o in obs {
                let (outcome, _) = t.apply(&o);
                assert_eq!(outcome, ApplyOutcome::Applied, "connector event applied");
            }
        }
        assert_eq!(t.live_count(), 1, "leader 1 survives the thread exit");
        assert!(t.current(Tgid(1)).is_some());
        assert!(t.invariant_errors().is_empty());
    }

    #[test]
    fn bootstrap_recipe_polling_plus_connector() {
        // I-17: procf snapshot + connector-buffered events bootstrap the
        // core; post-swap events go through the normal path.
        use crate::BootstrapBuilder;

        // A tiny procf fixture (two processes) + a connector stream that
        // already saw the third fork before the snapshot was captured.
        let root = std::env::temp_dir().join(format!("proctree-recipe-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("1/task/1")).expect("fixture");
        std::fs::create_dir_all(root.join("2/task/2")).expect("fixture");
        let stat = |pid: u32, start: u64| {
            format!(
                "{pid} (p{pid}) S 0 {pid} {pid} 0 -1 0 0 0 0 0 0 0 0 0 0 20 0 1 0 {start} 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0"
            )
        };
        std::fs::write(root.join("1/stat"), stat(1, 10)).expect("s1");
        std::fs::write(root.join("2/stat"), stat(2, 20)).expect("s2");
        std::fs::write(root.join("1/task/1/stat"), stat(1, 10)).expect("t1");
        std::fs::write(root.join("2/task/2/stat"), stat(2, 20)).expect("t2");

        let config = crate::adapter_procf::ProcScanConfig {
            proc_root: root.clone(),
            window: crate::CaptureWindow {
                from: Some(0),
                to: Some(50),
            },
            ..Default::default()
        };
        let scan = crate::adapter_procf::scan(&config);
        assert_eq!(scan.entries.len(), 2);

        // Connector events buffered before the snapshot: a third fork at
        // ts=30 (inside the window) plus a thread at ts=40 (inside).
        let mut mapper = ConnectorMapper::new(SourceHandle(1), 1);
        let mut builder = BootstrapBuilder::new(TrackerConfig {
            domain: crate::DomainId(1),
            history: HistoryPolicy::Count(16),
            payload: crate::ChangePayloadPolicy::Minimal,
            stop: StopPolicy::Continue,
        });
        for (i, ev) in [
            CncEvent::Fork {
                parent_pid: 1,
                parent_tgid: 1,
                child_pid: 3,
                child_tgid: 3,
            },
            CncEvent::Fork {
                parent_pid: 3,
                parent_tgid: 3,
                child_pid: 4,
                child_tgid: 3,
            },
        ]
        .iter()
        .enumerate()
        {
            let (obs, _) = mapper.map(CncMsg {
                cpu: 0,
                seq: i as u32 + 1,
                timestamp_ns: 30 + i as u64 * 10,
                event: *ev,
            });
            for o in obs {
                builder.buffer(o);
            }
        }
        let (candidate, report, _) = builder.build(scan.entries, &scan.meta).expect("bootstrap");
        assert_eq!(report.replayed, 2, "both buffered events inside the window");
        assert!(!report.best_effort);
        assert!(
            candidate.current(Tgid(3)).is_some(),
            "process 3 bootstrapped"
        );
        assert_eq!(candidate.live_count(), 3);
        assert!(candidate.invariant_errors().is_empty());
        let _ = std::fs::remove_dir_all(&root);
    }

    /// Audit/eBPF-shaped proof (I-18/I-20): a lossy event source (raw PIDs,
    /// boot timestamps, no four-tuple) drives the same core with honest
    /// degradation — never fabricated continuity or identity.
    #[test]
    fn audit_shaped_source_drives_same_core() {
        use crate::{IdentityEvidence, TaskKind, Tgid, Tid};
        let mut t = tracker();
        // Audit-style fork: only child/parent PIDs, no TGID four-tuple.
        let fork_audit = |cursor: u64, ts: u64, child: u32, parent: u32| {
            Observation::Fork {
                meta: ObservationMeta {
                    source: SourceHandle(2),
                    epoch: 1,
                    timestamp: Some(ts),
                    clock: ClockDomain::BootMonotonic,
                    cursor: Some(cursor),
                },
                kind: TaskKind::Unknown, // SEM-06A: never fake a classification
                child_tid: Tid(child),
                child_tgid: Tgid(child),
                parent_tid: Tid(parent),
                parent_tgid: Tgid(parent),
                evidence: IdentityEvidence::Absent, // no start ticks
            }
        };
        let (outcome, _) = t.apply(&fork_audit(1, 10, 1, 0));
        assert_eq!(outcome, ApplyOutcome::Applied);
        let (outcome, _) = t.apply(&fork_audit(2, 11, 100, 1));
        assert_eq!(outcome, ApplyOutcome::Applied);
        // A late event without identity evidence must not guess-hit the
        // current generation: an exit older than the fork.
        let late = Observation::ProcessExit {
            meta: ObservationMeta {
                source: SourceHandle(2),
                epoch: 1,
                timestamp: Some(5),
                clock: ClockDomain::BootMonotonic,
                cursor: Some(3),
            },
            tid: Tid(100),
            tgid: Tgid(100),
        };
        let (outcome, _) = t.apply(&late);
        // No retired generation exists for tgid 100, so the stale event is
        // honestly Ambiguous — never IgnoredStale-claimed, never touching
        // the current generation (SEM-05A).
        assert_eq!(
            outcome,
            ApplyOutcome::Ambiguous(crate::Ambiguity::StaleGeneration)
        );
        assert_eq!(t.live_count(), 2, "nothing was retired");
        assert!(t.current(Tgid(100)).is_some());
        assert!(t.invariant_errors().is_empty());
    }
}
