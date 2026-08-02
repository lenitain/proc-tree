//! Source-neutral core inputs (ARCHITECTURE §3): `Observation`,
//! `SnapshotEntry`/`SnapshotMeta`, and `SourceStatus`.
//!
//! Note on C-03 vs ARCHITECTURE: the plan's C-03 lists Gap/Reset/
//! SourceUnavailable as observation variants, but RUN-01's ARCHITECTURE §3
//! and SEM-18 place source-health signals in the separate [`SourceStatus`]
//! input; this module follows the frozen architecture. Lifecycle and
//! metadata observations carry an [`ObservationMeta`] with a compact
//! [`SourceHandle`] (SEM-14/14A).

use crate::core::evidence::{IdentityEvidence, StartTicks, TaskKind};
use crate::core::ids::{DomainId, ProcessKey, Tgid, Tid};

/// Compact source index (SEM-14A): refers to a previously registered
/// [`SourceDescriptor`]; observations never carry a full capability blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SourceHandle(pub u16);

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

/// Registered source capabilities (SEM-14A).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceDescriptor {
    pub order: OrderDomain,
    pub clock: ClockDomain,
    /// Can provide strong start-ticks identity evidence.
    pub strong_identity: bool,
    /// Can provide metadata (comm/uid/...).
    pub metadata: bool,
}

/// Per-observation metadata (SEM-14). Kept compact so `Observation` stays
/// small and numeric (C-07).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ObservationMeta {
    pub source: SourceHandle,
    pub epoch: u32,
    pub timestamp: Option<u64>,
    pub clock: ClockDomain,
    /// Source-local order cursor (per-CPU sequence / monotonic cursor).
    pub cursor: Option<u64>,
}

/// Source-neutral lifecycle observation (C-03, ARCHITECTURE §3).
///
/// Numeric value type without `String` (C-07). Deliberately implements no
/// `PartialOrd`/`Ord`: events from different sources are not order-
/// comparable (SEM-15, G-ORD-02); ordering is established per source by the
/// caller-provided logical input stream (SEM-16).
#[derive(Debug, Clone)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Observation {
    /// A new task or process was created (SEM-07): `kind == Thread` only
    /// adds a task to the existing group; `kind == Process` (or a full
    /// tid/tgid pair with `tid == tgid`) starts a new generation.
    Fork {
        meta: ObservationMeta,
        kind: TaskKind,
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
        meta: ObservationMeta,
        tid: Tid,
        tgid: Tgid,
    },
    /// A task exited (SEM-09A): only the last task exit with complete
    /// coverage may end the process.
    TaskExit {
        meta: ObservationMeta,
        tid: Tid,
        tgid: Tgid,
    },
    /// Source-provided explicit process-exit permission evidence (SEM-09A).
    ProcessExit {
        meta: ObservationMeta,
        tid: Tid,
        tgid: Tgid,
    },
    /// Current parent of `tgid` observed (fork/PPID/subreaper evidence,
    /// SEM-11/12).
    ParentObserved {
        meta: ObservationMeta,
        tgid: Tgid,
        ppid: Tgid,
    },
    /// Cold metadata for an identified generation (plan §5.4); never part
    /// of identity (invariant 14).
    MetadataObserved {
        meta: ObservationMeta,
        key: ProcessKey,
        metadata: ProcessMetadata,
    },
    /// Previously observed metadata became invalid (e.g. exec changed the
    /// image, SEM-09B).
    MetadataInvalidated {
        meta: ObservationMeta,
        key: ProcessKey,
    },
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
    pub source: SourceHandle,
    pub epoch: u32,
    pub window: CaptureWindow,
    pub coverage: Coverage,
    pub clock: ClockDomain,
    pub visibility: Vec<EntryVisibility>,
}

/// Source-health input (SEM-18, ARCHITECTURE §3): drives `StateStatus`
/// transitions. A reset only severs continuity; it never changes the
/// `ProcessDomain` or live generations (SEM-01, invariant 15).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SourceStatus {
    pub handle: SourceHandle,
    pub epoch: u32,
    pub state: SourceState,
}

/// Source state transition input (SEM-18 table).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum SourceState {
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
}
