//! Lossy migration of the 0.5 `ProcEvent` surface into core observations
//! (C-08). Only compiled with `compat_0_5`.
//!
//! 0.5's events lack TGID/generation/gap information, so every migration is
//! deliberately lossy:
//!
//! - `Fork` cannot distinguish process from thread → `TaskKind::Unknown`
//!   (SEM-06A) and `IdentityEvidence::Absent` — it must never claim full
//!   continuity or guess-hit the current generation.
//! - `Exec` projects `tid = tgid = pid` (leader-shaped), which only holds
//!   for leader execs; a real non-leader exec is misattributed unless the
//!   adapter supplies the four-tuple form.
//! - `Exit` projects to a leader task exit (`tid = tgid = pid`); whether it
//!   actually ends the process is decided by task coverage (SEM-09A), not
//!   assumed.
//!
//! No migrated observation carries a cursor, so it can never upgrade the
//! tracker to full continuity.

use crate::core::evidence::{IdentityEvidence, TaskKind};
use crate::core::ids::{Tgid, Tid};
use crate::core::input::{ClockDomain, Observation, ObservationMeta, SourceHandle};

/// The 0.5 legacy surface (compat layer).
use crate::tree::ProcEvent;

/// Convert a 0.5 event into a lossy core observation.
///
/// The placeholder [`SourceHandle`] is `SourceHandle(0)`; adapters must
/// register a real descriptor and rewrite the handle before feeding the
/// tracker.
pub fn from_proc_event(event: &ProcEvent) -> Observation {
    let meta = ObservationMeta {
        source: SourceHandle(0),
        epoch: 0,
        timestamp: None,
        clock: ClockDomain::BootMonotonic,
        cursor: None,
    };
    match event {
        ProcEvent::Fork {
            child_pid,
            parent_pid,
            timestamp_ns,
        } => Observation::Fork {
            meta: ObservationMeta {
                timestamp: Some(*timestamp_ns),
                ..meta
            },
            kind: TaskKind::Unknown,
            child_tid: Tid(*child_pid),
            child_tgid: Tgid(*child_pid),
            parent_tid: Tid(*parent_pid),
            parent_tgid: Tgid(*parent_pid),
            evidence: IdentityEvidence::Absent,
        },
        ProcEvent::Exec { pid, timestamp_ns } => Observation::Exec {
            meta: ObservationMeta {
                timestamp: Some(*timestamp_ns),
                ..meta
            },
            tid: Tid(*pid),
            tgid: Tgid(*pid),
        },
        ProcEvent::Exit { pid } => Observation::TaskExit {
            meta,
            tid: Tid(*pid),
            tgid: Tgid(*pid),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::evidence::IdentityEvidence;

    #[test]
    fn fork_migration_is_unknown_kind_and_absent_evidence() {
        let obs = from_proc_event(&ProcEvent::Fork {
            child_pid: 200,
            parent_pid: 100,
            timestamp_ns: 42,
        });
        match obs {
            Observation::Fork {
                kind,
                evidence,
                child_tid,
                child_tgid,
                parent_tgid,
                ..
            } => {
                assert_eq!(kind, TaskKind::Unknown);
                assert_eq!(evidence, IdentityEvidence::Absent);
                assert_eq!(child_tid, Tid(200));
                assert_eq!(child_tgid, Tgid(200));
                assert_eq!(parent_tgid, Tgid(100));
            }
            _ => panic!("expected Fork"),
        }
    }

    #[test]
    fn exit_migration_projects_leader_shaped_task_exit() {
        let obs = from_proc_event(&ProcEvent::Exit { pid: 200 });
        match obs {
            Observation::TaskExit { tid, tgid, .. } => {
                assert_eq!(tid, Tid(200));
                assert_eq!(tgid, Tgid(200));
            }
            _ => panic!("expected TaskExit"),
        }
    }

    #[test]
    fn no_migrated_observation_carries_a_cursor() {
        // C-08: migration must not claim continuity.
        let events = [
            ProcEvent::Fork {
                child_pid: 1,
                parent_pid: 1,
                timestamp_ns: 0,
            },
            ProcEvent::Exec {
                pid: 1,
                timestamp_ns: 0,
            },
            ProcEvent::Exit { pid: 1 },
        ];
        for event in &events {
            let obs = from_proc_event(event);
            match obs {
                Observation::Fork { meta, .. }
                | Observation::Exec { meta, .. }
                | Observation::TaskExit { meta, .. }
                | Observation::ProcessExit { meta, .. }
                | Observation::ParentObserved { meta, .. }
                | Observation::MetadataObserved { meta, .. }
                | Observation::MetadataInvalidated { meta, .. } => {
                    assert!(meta.cursor.is_none(), "migration must not claim order");
                }
            }
        }
    }
}
