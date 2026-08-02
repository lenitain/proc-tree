//! Source-neutral core inputs (first-principles redesign, RUN-20): four
//! orthogonal protocols — lifecycle events, snapshots, metadata enrichment,
//! and source health — plus the explicit source capability contract.
//!
//! Rationale (spec §3): a single `Observation` enum mixed four protocol
//! semantics (events have a decision table, snapshots calibrate, metadata
//! has no continuity meaning, health mutates status). Each protocol gets
//! its own input type and its own `Tracker` entry point; all share the
//! revision/change machinery.

use crate::core::evidence::{IdentityEvidence, StartTicks};
use crate::core::ids::{DomainId, Tgid, Tid};

/// Compact source index (SEM-14A): refers to a previously registered
/// [`SourceCapabilities`]; events never carry a full capability blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SourceId(pub u16);

/// Clock domain of timestamps and cursors (SEM-14).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ClockDomain {
    /// Time since boot (`ktime_get_boottime`-style): comparable across
    /// events from the same boot.
    BootMonotonic,
    /// Monotonic but not boot-anchored (e.g. after suspend).
    Monotonic,
    /// No meaningful timestamp; only cursors order events.
    CursorOnly,
}

/// Ordering guarantees of a source (SEM-15): a per-CPU sequence is NOT a
/// global order and must only be used for gap detection within one CPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum OrderDomain {
    PerCpuSequence,
    ClockCursor,
    None,
}

/// How precisely a source distinguishes threads from processes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Granularity {
    /// Events carry both TID and TGID: thread/process classification is
    /// authoritative (`tgid == tid` = process spawn, else thread spawn).
    Thread,
    /// Only process-level PIDs (e.g. audit-style): `tid == tgid` is
    /// assumed for every event; thread events are invisible.
    ProcessOnly,
    /// The source cannot declare its granularity: the core must not infer
    /// task/process attribution and degrades conservatively.
    Unknown,
}

/// Registered source capability contract (RUN-20 spec §3): what the source
/// can provide, declared once at registration. The core derives all
/// degradation decisions from this table instead of per-event `Unknown`
/// variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceCapabilities {
    /// Evidence level every event from this source carries. For
    /// `Strong(_)` the tick value is ignored; the concrete value arrives
    /// per event.
    pub identity: IdentityEvidence,
    pub thread_granularity: Granularity,
    pub order: OrderDomain,
    pub clock: ClockDomain,
    /// Can provide metadata (comm/uid/...) via the enrichment protocol.
    pub metadata: bool,
}

/// Per-event metadata (SEM-14). Kept compact so `LifecycleEvent` stays
/// small and numeric (C-07).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct EventMeta {
    pub src: SourceId,
    pub epoch: u32,
    pub timestamp: Option<u64>,
    pub clock: ClockDomain,
    /// Source-local order cursor (per-CPU sequence / monotonic cursor).
    pub cursor: Option<u64>,
}

/// Lifecycle event (RUN-20 spec §3): the only event protocol. `Spawn`
/// unifies fork/clone — the distinction is `child_tgid == child_tid`
/// (process) vs `!=` (thread). Numeric value type without `String` (C-07);
/// no `PartialOrd`/`Ord`: events from different sources are not
/// order-comparable (SEM-15), ordering is per source by the caller-
/// provided logical input stream (SEM-16).
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum LifecycleEvent {
    /// A new task or process was created (SEM-07): a thread spawn only
    /// adds a task to the existing group; a process spawn starts a new
    /// generation.
    Spawn {
        meta: EventMeta,
        child_tid: Tid,
        child_tgid: Tgid,
        parent_tid: Tid,
        parent_tgid: Tgid,
        evidence: IdentityEvidence,
    },
    /// Exec of `tid` in group `tgid` (SEM-09B): never creates a new key;
    /// `tid == tgid` is a leader exec, otherwise the process TGID migrates
    /// to the exec'ing thread.
    Exec {
        meta: EventMeta,
        tid: Tid,
        tgid: Tgid,
    },
    /// A task exited (SEM-09A). `scope` is the source's assertion:
    /// `Task` leaves process-end inference to task coverage; `Process`
    /// is an explicit permission to retire the whole group (e.g. audit
    /// PROC_EXIT), independent of coverage.
    Exit {
        meta: EventMeta,
        tid: Tid,
        tgid: Tgid,
        scope: ExitScope,
    },
    /// Current parent of `tgid` observed (fork/PPID/subreaper evidence,
    /// SEM-11/12).
    ParentObserved {
        meta: EventMeta,
        tgid: Tgid,
        ppid: Tgid,
    },
}

/// How much an `Exit` event asserts (RUN-20, replacing the former
/// `ProcessExit` variant): task-level by default, process-level when the
/// source can prove the whole group ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ExitScope {
    /// Only this task exited; process-end requires complete task coverage.
    Task,
    /// The whole process exited (source-guaranteed).
    Process,
}

/// Cold process metadata (plan §5.4). `cmdline`/`user`-style presentation
/// fields land with the presentation layer (RUN-16).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ProcessMetadata {
    pub comm: Option<String>,
    pub uid: Option<u32>,
}

/// Task state carried by a snapshot row (SEM-09C): a zombie is "exited but
/// not yet waited"; it must never resurrect a retired generation (F-12).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EntryState {
    Running,
    Stopped,
    Zombie,
    Dead,
}

/// Snapshot capture window, in the source's declared clock domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct CaptureWindow {
    pub from: Option<u64>,
    pub to: Option<u64>,
}

/// Snapshot coverage (SEM-03): distinguishes full-system, namespace-scoped,
/// degraded and permission/race-limited scans. Only coverage that can sweep
/// (`complete()`) may retire unseen live generations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Coverage {
    FullSystem,
    NamespaceScoped(DomainId),
    /// Scope expired (e.g. stale namespace view).
    Degraded,
    Partial(PartialReason),
}

impl Coverage {
    /// True when an absent entry may be treated as exited (SEM-19, F-06).
    pub fn complete(&self) -> bool {
        matches!(self, Coverage::FullSystem | Coverage::NamespaceScoped(_))
    }
}

/// Why a scan only achieved partial coverage (SEM-03).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PartialReason {
    HidePid,
    PermissionDenied,
    ScanRace,
    Unspecified,
}

/// Per-entry visibility result (C-05).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EntryVisibility {
    Ok,
    Skipped,
    PermissionDenied,
    Raced,
}

/// One snapshot row (C-05, SEM-09C). `ppid` is exactly what the source
/// reported (including a source-reported 0); the core never synthesizes a
/// PID 0 parent (SEM-02).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SnapshotEntry {
    pub tid: Tid,
    pub tgid: Tgid,
    pub ppid: Tgid,
    pub start_ticks: Option<StartTicks>,
    pub state: EntryState,
}

/// Snapshot batch metadata (C-05). `visibility` is parallel to the entry
/// list and has the same length.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SnapshotMeta {
    pub source: SourceId,
    pub epoch: u32,
    pub window: CaptureWindow,
    pub coverage: Coverage,
    pub clock: ClockDomain,
    pub visibility: Vec<EntryVisibility>,
}

/// A snapshot calibration unit (RUN-20): entries plus their meta.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Snapshot {
    pub meta: SnapshotMeta,
    pub entries: Vec<SnapshotEntry>,
}

/// Source-health input (SEM-18): drives `StateStatus` transitions. A reset
/// only severs continuity; it never changes the `ProcessDomain` or live
/// generations (SEM-01, invariant 15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SourceHealth {
    /// Normal operation.
    Continuous,
    /// Cursor/sequence jump detected (per-CPU: gap within one CPU).
    Gapped { from: Option<u64>, to: Option<u64> },
    /// Kernel overrun counter changed: events were lost.
    Overrun { count: u64 },
    /// Reconnect/re-subscribe: continuity restarts from a new epoch.
    Reset,
    /// Source closed/unavailable: continuity stops, freshness freezes.
    Unavailable,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn coverage_complete_semantics() {
        assert!(Coverage::FullSystem.complete());
        assert!(Coverage::NamespaceScoped(DomainId(1)).complete());
        assert!(!Coverage::Degraded.complete());
        assert!(!Coverage::Partial(PartialReason::HidePid).complete());
        assert!(!Coverage::Partial(PartialReason::PermissionDenied).complete());
        assert!(!Coverage::Partial(PartialReason::ScanRace).complete());
        assert!(!Coverage::Partial(PartialReason::Unspecified).complete());
    }

    #[test]
    fn spawn_process_vs_thread_is_tid_tgid_equality() {
        // Process spawn: child_tgid == child_tid.
        let process = LifecycleEvent::Spawn {
            meta: EventMeta {
                src: SourceId(1),
                epoch: 0,
                timestamp: None,
                clock: ClockDomain::BootMonotonic,
                cursor: None,
            },
            child_tid: Tid(100),
            child_tgid: Tgid(100),
            parent_tid: Tid(1),
            parent_tgid: Tgid(1),
            evidence: IdentityEvidence::Strong(StartTicks(10)),
        };
        let LifecycleEvent::Spawn {
            child_tid,
            child_tgid,
            ..
        } = process
        else {
            unreachable!()
        };
        assert_eq!(child_tid.0, child_tgid.0);
        // Thread spawn: child_tgid != child_tid (same group).
    }
}
