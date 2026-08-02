//! RUN-05 acceptance: procf-shaped, connector-shaped and replay-shaped
//! inputs are expressible with the core enums unchanged (plan Step 05 Gate,
//! ARCHITECTURE §9).

use proc_tree::{
    CaptureWindow, ClockDomain, Coverage, DomainId, EntryState, EntryVisibility, IdentityEvidence,
    Observation, ObservationMeta, OrderDomain, PartialReason, ProcessKey, SnapshotEntry,
    SnapshotMeta, SourceHandle, SourceState, SourceStatus, StartTicks, TaskKind, Tgid, Tid,
};

fn meta(source: u16, cursor: Option<u64>) -> ObservationMeta {
    ObservationMeta {
        source: SourceHandle(source),
        epoch: 1,
        timestamp: Some(100),
        clock: ClockDomain::BootMonotonic,
        cursor,
    }
}

/// procf-shaped: a polling snapshot row (stat field 22 raw ticks, zombie
/// state, hidepid-aware coverage).
#[test]
fn procf_shaped_snapshot() {
    let entry = SnapshotEntry {
        tid: Tid(200),
        tgid: Tgid(200),
        ppid: Tgid(1),
        start_ticks: Some(StartTicks(912544)),
        state: EntryState::Running,
    };
    let zombie = SnapshotEntry {
        tid: Tid(201),
        tgid: Tgid(201),
        ppid: Tgid(200),
        start_ticks: Some(StartTicks(912600)),
        state: EntryState::Zombie, // SEM-09C: never resurrects a retired gen
    };
    let meta = SnapshotMeta {
        source: SourceHandle(1),
        epoch: 2,
        window: CaptureWindow {
            from: Some(10),
            to: Some(11),
        },
        coverage: Coverage::Partial(PartialReason::HidePid), // hidepid: no sweep
        clock: ClockDomain::BootMonotonic,
        visibility: vec![EntryVisibility::Ok, EntryVisibility::Ok],
    };
    assert_eq!(meta.visibility.len(), 2);
    assert!(
        !meta.coverage.complete(),
        "hidepid partial coverage must not sweep"
    );
    assert_eq!(entry.start_ticks, Some(StartTicks(912544)));
    assert_eq!(zombie.state, EntryState::Zombie);
}

/// connector-shaped: cn_proc four-tuple FORK, two-tuple EXEC/EXIT, per-CPU
/// sequence as cursor, gap detected by sequence jump.
#[test]
fn connector_shaped_observations() {
    // PROCESS_CN_MCAST: fork(5, 5) by (1, 1); seq is per-CPU, not global.
    let fork = Observation::Fork {
        meta: meta(2, Some(7)),
        kind: TaskKind::Process,
        child_tid: Tid(5),
        child_tgid: Tgid(5),
        parent_tid: Tid(1),
        parent_tgid: Tgid(1),
        evidence: IdentityEvidence::Contextual,
    };
    // CLONE_THREAD: child_tid != child_tgid.
    let thread = Observation::Fork {
        meta: meta(2, Some(8)),
        kind: TaskKind::Thread,
        child_tid: Tid(9),
        child_tgid: Tgid(5),
        parent_tid: Tid(5),
        parent_tgid: Tgid(5),
        evidence: IdentityEvidence::Contextual,
    };
    let exec = Observation::Exec {
        meta: meta(2, Some(9)),
        tid: Tid(5),
        tgid: Tgid(5),
    };
    let exit = Observation::TaskExit {
        meta: meta(2, Some(11)),
        tid: Tid(9),
        tgid: Tgid(5),
    };
    assert!(matches!(fork, Observation::Fork { .. }));
    assert!(matches!(
        thread,
        Observation::Fork {
            kind: TaskKind::Thread,
            ..
        }
    ));
    assert!(matches!(exec, Observation::Exec { .. }));
    assert!(matches!(exit, Observation::TaskExit { .. }));

    // Per-CPU sequence jump: the same enum expresses the gap (SEM-15/18).
    let gap = SourceStatus {
        handle: SourceHandle(2),
        epoch: 1,
        state: SourceState::Gapped {
            from: Some(9),
            to: Some(12),
        },
    };
    assert_eq!(OrderDomain::PerCpuSequence, OrderDomain::PerCpuSequence);
    assert!(matches!(gap.state, SourceState::Gapped { .. }));
}

/// replay-shaped: the RUN-03 fixture schema (Obs/Snap/Gap/Reset steps) maps
/// 1:1 onto core enums without modification.
#[test]
fn replay_shaped_fixture_schema() {
    let obs = Observation::TaskExit {
        meta: meta(1, Some(1)),
        tid: Tid(16),
        tgid: Tgid(13),
    };
    let snap = SnapshotEntry {
        tid: Tid(16),
        tgid: Tgid(13),
        ppid: Tgid(4),
        start_ticks: Some(StartTicks(999)),
        state: EntryState::Running,
    };
    let _gap = SourceStatus {
        handle: SourceHandle(1),
        epoch: 1,
        state: SourceState::Gapped {
            from: Some(2),
            to: Some(3),
        },
    };
    let reset = SourceStatus {
        handle: SourceHandle(1),
        epoch: 2,
        state: SourceState::Reset,
    };
    assert!(matches!(obs, Observation::TaskExit { .. }));
    assert!(matches!(reset.state, SourceState::Reset));
    let _ = snap; // entries feed a SnapshotMeta in a later reconcile
}

/// A low-fidelity adapter (only PID/PPID) maps to Unknown kind + Absent
/// evidence (SEM-06A): no fake TGID claim.
#[test]
fn low_fidelity_adapter_never_claims_process() {
    let fork = Observation::Fork {
        meta: meta(3, None),
        kind: TaskKind::Unknown,
        child_tid: Tid(200),
        child_tgid: Tgid(200), // projection by PID; classification honest
        parent_tid: Tid(100),
        parent_tgid: Tgid(100),
        evidence: IdentityEvidence::Absent,
    };
    assert!(matches!(
        fork,
        Observation::Fork {
            kind: TaskKind::Unknown,
            evidence: IdentityEvidence::Absent,
            ..
        }
    ));
}

/// Domain is part of the key but not of the input rows: keys are only
/// produced by the tracker; the type layer still proves they are
/// generation-safe and domain-scoped.
#[test]
fn keys_are_domain_scoped() {
    let key = ProcessKey {
        domain: DomainId(1),
        tgid: Tgid(200),
        generation: proc_tree::Generation(1),
    };
    assert_eq!(key.domain, DomainId(1));
    assert_eq!(key.tgid, Tgid(200));
}
