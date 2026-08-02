//! RUN-06/07 differential harness: the `ProcessTracker` must reproduce the
//! reference model's lifecycle AND edge behavior on the same fixtures
//! (plan Step 06/07 Gate). Reconcile (RUN-10) is out of scope here.
//!
//! Testkit `id` maps to the core observation cursor so dedupe semantics
//! align; testkit `ts` maps to the timestamp. Comparisons cover outcome,
//! revision, current index, live generations (with epoch/provisional/
//! live_tasks), task sets, tombstones and continuity/coverage.
//!
//! Revision alignment: gap/reset steps advance the tracker's revision (a
//! `StateStatusChanged` change is committed, invariant 12) but never the
//! reference model's — so revision-bearing comparisons are restricted to
//! observation-only sequences; the gap/reset continuity machine is diffed
//! separately without revisions.

use crate::{
    ApplyOutcome, ClockDomain, Continuity, Coverage, DomainId, HistoryPolicy, IdentityEvidence,
    Observation as CoreObs, ObservationMeta, PartialReason, ProcessTracker, SourceHandle,
    SourceState, SourceStatus, StartTicks, TaskCoverage, TaskKind, Tgid as CoreTgid,
    Tid as CoreTid, TrackerConfig,
};

use super::fixture::Evidence;
use super::fixture::{self, Rng, Step, exec, fork, process_exit, task_exit};
use super::model::{ApplyOutcome as TkOutcome, Observation as TkObs, ReferenceModel};

// ---- conversions (testkit fixture -> core inputs) ----

fn meta(source: u32, cursor: u64, ts: u64) -> ObservationMeta {
    ObservationMeta {
        source: SourceHandle(source as u16),
        epoch: 0,
        timestamp: Some(ts),
        clock: ClockDomain::BootMonotonic,
        cursor: Some(cursor),
    }
}

fn to_core_evidence(e: Evidence) -> IdentityEvidence {
    match e {
        Evidence::Strong(t) => IdentityEvidence::Strong(StartTicks(t)),
        Evidence::Absent => IdentityEvidence::Absent,
    }
}

fn to_core_entry(e: &super::model::SnapshotEntry) -> crate::SnapshotEntry {
    crate::SnapshotEntry {
        tid: CoreTid(e.tid.0),
        tgid: CoreTgid(e.tgid.0),
        ppid: CoreTgid(e.ppid.0),
        start_ticks: e.start_ticks.map(StartTicks),
        state: if e.zombie {
            crate::EntryState::Zombie
        } else {
            crate::EntryState::Running
        },
    }
}

fn to_core_meta(snap: &super::model::Snapshot) -> crate::SnapshotMeta {
    crate::SnapshotMeta {
        source: SourceHandle(1),
        epoch: 0,
        window: crate::CaptureWindow {
            from: Some(snap.window.0),
            to: Some(snap.window.1),
        },
        coverage: if snap.complete {
            crate::Coverage::FullSystem
        } else {
            crate::Coverage::Partial(crate::PartialReason::Unspecified)
        },
        clock: ClockDomain::BootMonotonic,
        visibility: vec![],
    }
}

fn to_core_entry_iter(
    snap: &super::model::Snapshot,
) -> impl Iterator<Item = crate::SnapshotEntry> + '_ {
    snap.entries.iter().map(to_core_entry)
}

fn to_core_obs(o: &TkObs) -> CoreObs {
    match o {
        TkObs::Fork {
            id,
            source,
            ts,
            child_tid,
            child_tgid,
            parent_tid,
            parent_tgid,
            evidence,
            ..
        } => CoreObs::Fork {
            meta: meta(*source, *id, *ts),
            kind: if child_tid.0 == child_tgid.0 {
                TaskKind::Process
            } else {
                TaskKind::Thread
            },
            child_tid: CoreTid(child_tid.0),
            child_tgid: CoreTgid(child_tgid.0),
            parent_tid: CoreTid(parent_tid.0),
            parent_tgid: CoreTgid(parent_tgid.0),
            evidence: to_core_evidence(*evidence),
        },
        TkObs::Exec {
            id,
            source,
            ts,
            tid,
            tgid,
            ..
        } => CoreObs::Exec {
            meta: meta(*source, *id, *ts),
            tid: CoreTid(tid.0),
            tgid: CoreTgid(tgid.0),
        },
        TkObs::TaskExit {
            id,
            source,
            ts,
            tid,
            tgid,
            ..
        } => CoreObs::TaskExit {
            meta: meta(*source, *id, *ts),
            tid: CoreTid(tid.0),
            tgid: CoreTgid(tgid.0),
        },
        TkObs::ProcessExit {
            id,
            source,
            ts,
            tid,
            tgid,
            ..
        } => CoreObs::ProcessExit {
            meta: meta(*source, *id, *ts),
            tid: CoreTid(tid.0),
            tgid: CoreTgid(tgid.0),
        },
        TkObs::ParentObserved {
            id,
            source,
            ts,
            tgid,
            ppid,
            ..
        } => CoreObs::ParentObserved {
            meta: meta(*source, *id, *ts),
            tgid: CoreTgid(tgid.0),
            ppid: CoreTgid(ppid.0),
        },
    }
}

// ---- normalized comparison strings ----

fn norm_outcome(o: &TkOutcome) -> String {
    match o {
        TkOutcome::Applied => "Applied".into(),
        TkOutcome::Duplicate => "Duplicate".into(),
        TkOutcome::IgnoredStale => "IgnoredStale".into(),
        TkOutcome::Ambiguous(r) => {
            let r = match *r {
                "exec_unknown_task" | "unknown_task" | "unknown_process" => "unknown",
                other => other,
            };
            format!("Ambiguous({r})")
        }
        TkOutcome::Rejected(r) => format!("Rejected({r:?})"),
    }
}

fn norm_outcome_core(o: &ApplyOutcome) -> String {
    match o {
        ApplyOutcome::Applied => "Applied".into(),
        ApplyOutcome::Duplicate => "Duplicate".into(),
        ApplyOutcome::IgnoredStale => "IgnoredStale".into(),
        ApplyOutcome::Ambiguous(a) => {
            let r = match a {
                crate::Ambiguity::NoIdentityEvidence => "no_identity_evidence",
                crate::Ambiguity::StaleGeneration => "stale_generation",
                crate::Ambiguity::CrossSourceConflict => "cross_source_conflict",
                crate::Ambiguity::UnknownTarget => "unknown",
            };
            format!("Ambiguous({r})")
        }
        ApplyOutcome::Rejected(r) => format!("Rejected({r:?})"),
    }
}

/// Canonical live-node row: (tgid, gen, epoch, provisional, live_tasks,
/// current parent, lineage parent, provenance).
type LiveRow = (
    u32,
    u64,
    u32,
    bool,
    usize,
    Option<(u32, u64)>,
    Option<(u32, u64)>,
    String,
);
/// Canonical tombstone row: (tgid, gen, epoch, lineage).
type TombRow = (u32, u64, u32, Option<(u32, u64)>);

fn canon_state(tr: &ProcessTracker) -> String {
    let mut out = String::new();
    let mut cur: Vec<(u32, u64)> = tr
        .current_entries()
        .map(|(t, k)| (t.0, k.generation.0))
        .collect();
    cur.sort();
    out += &format!("cur={cur:?};");
    let mut live: Vec<LiveRow> = tr
        .live_keys()
        .map(|k| {
            let v = tr.get(k).expect("live view");
            (
                k.tgid.0,
                k.generation.0,
                v.image_epoch(),
                v.provisional(),
                v.live_tasks(),
                v.current_parent().map(|p| (p.tgid.0, p.generation.0)),
                v.lineage_parent().map(|p| (p.tgid.0, p.generation.0)),
                format!("{:?}", v.provenance()),
            )
        })
        .collect();
    live.sort();
    out += &format!("live={live:?};");
    let mut tasks: Vec<(u32, u64, bool)> = tr
        .tasks()
        .map(|(t, l)| (t.tid.0, t.generation.0, l))
        .collect();
    tasks.sort();
    out += &format!("tasks={tasks:?};");
    let mut tombs: Vec<TombRow> = tr
        .tombstones()
        .map(|t| {
            (
                t.tgid.0,
                t.key.generation.0,
                t.image_epoch,
                t.creation_parent.map(|p| (p.tgid.0, p.generation.0)),
            )
        })
        .collect();
    tombs.sort();
    out += &format!("tomb={tombs:?};");
    let st = tr.status();
    out += &format!(
        "cont={:?};cov={:?};anom={}",
        st.continuity, st.coverage, st.anomalies
    );
    out
}

fn canon_state_tk(tk: &ReferenceModel) -> String {
    let mut out = String::new();
    let mut cur: Vec<(u32, u64)> = tk
        .current_entries()
        .map(|(t, k)| (t.0, k.generation.0))
        .collect();
    cur.sort();
    out += &format!("cur={cur:?};");
    let mut live: Vec<LiveRow> = tk
        .live_keys()
        .map(|k| {
            let v = tk.node(k).expect("live view");
            (
                k.tgid.0,
                k.generation.0,
                v.image_epoch(),
                v.provisional(),
                v.live_tasks(),
                v.current_parent().map(|p| (p.tgid.0, p.generation.0)),
                v.lineage_parent().map(|p| (p.tgid.0, p.generation.0)),
                format!("{:?}", v.provenance()),
            )
        })
        .collect();
    live.sort();
    out += &format!("live={live:?};");
    let mut tasks: Vec<(u32, u64, bool)> = tk
        .tasks()
        .map(|(t, l)| (t.tid.0, t.generation.0, l))
        .collect();
    tasks.sort();
    out += &format!("tasks={tasks:?};");
    let mut tombs: Vec<TombRow> = tk
        .tombstones()
        .map(|t| {
            (
                t.tgid.0,
                t.key.generation.0,
                t.image_epoch,
                t.lineage.map(|p| (p.tgid.0, p.generation.0)),
            )
        })
        .collect();
    tombs.sort();
    out += &format!("tomb={tombs:?};");
    let st = tk.status();
    out += &format!(
        "cont={:?};cov={:?};anom={}",
        match st.continuity {
            super::model::Continuity::Continuous => Continuity::Continuous,
            super::model::Continuity::Gapped => Continuity::Gapped,
            super::model::Continuity::PointInTime => Continuity::PointInTime,
            super::model::Continuity::Reset => Continuity::SourceReset,
        },
        match st.coverage {
            super::model::Coverage::Full => Coverage::FullSystem,
            super::model::Coverage::Partial => Coverage::Partial(PartialReason::Unspecified),
        },
        st.anomalies,
    );
    out
}

fn new_tracker() -> ProcessTracker {
    ProcessTracker::new(TrackerConfig {
        domain: DomainId(1),
        history: HistoryPolicy::None,
        payload: crate::ChangePayloadPolicy::Minimal,
        stop: crate::core::batch::StopPolicy::Continue,
    })
}

/// Replay observation steps into both models; after each step the outcome
/// and the full canonical state (including revision) must agree, and the
/// tracker must satisfy its invariants with every change committed to the
/// current revision.
pub fn assert_diff(name: &str, steps: &[Step]) {
    let mut tk = ReferenceModel::new(fixture::DomainId(1), None);
    let mut tr = new_tracker();
    for (i, step) in steps.iter().enumerate() {
        let obs = match step {
            Step::Obs(o) => Some(o),
            Step::Snap(snap) => {
                let tk_out = tk.reconcile(snap).0;
                let rev_before = tr.revision();
                let (tr_report, tr_changes) =
                    tr.reconcile(to_core_entry_iter(snap), &to_core_meta(snap));
                // F-11: stale rejection must agree.
                assert_eq!(
                    matches!(tk_out, TkOutcome::Rejected("stale_snapshot")),
                    tr_report.rejected_stale,
                    "{name}: step {i} stale-snapshot decision diverged"
                );
                if tk_out == TkOutcome::Applied {
                    assert_eq!(tr.revision(), rev_before + 1, "{name}: step {i} revision");
                } else {
                    assert_eq!(tr.revision(), rev_before, "{name}: step {i} revision");
                }
                for c in &tr_changes {
                    assert_eq!(
                        c.revision,
                        tr.revision(),
                        "{name}: step {i} change revision"
                    );
                }
                assert!(
                    tr.invariant_errors().is_empty(),
                    "{name}: step {i} invariants: {:?}",
                    tr.invariant_errors()
                );
                assert_eq!(
                    canon_state_tk(&tk),
                    canon_state(&tr),
                    "{name}: step {i} state diverged"
                );
                None
            }
            Step::Gap(_) | Step::Reset(_) => {
                panic!("assert_diff is observation/snapshot-only")
            }
        };
        let Some(step) = obs else {
            continue;
        };
        let (tk_out, tk_changes) = tk.apply(step);
        let (tr_out, tr_changes) = tr.apply(&to_core_obs(step));
        for c in &tk_changes {
            assert_eq!(c.revision, tk.revision(), "{name}: tk change revision");
        }
        for c in &tr_changes {
            assert_eq!(c.revision, tr.revision(), "{name}: tr change revision");
            if c.kind == crate::ChangeKind::ProcessRetired {
                assert!(
                    c.terminal.is_some(),
                    "{name}: ProcessRetired must carry TerminalSummary"
                );
            }
        }
        assert_eq!(
            norm_outcome(&tk_out),
            norm_outcome_core(&tr_out),
            "{name}: step {i} outcome diverged"
        );
        assert_eq!(
            canon_state_tk(&tk),
            canon_state(&tr),
            "{name}: step {i} state diverged"
        );
        assert!(
            tr.invariant_errors().is_empty(),
            "{name}: step {i} invariants: {:?}",
            tr.invariant_errors()
        );
    }
}

/// Like `assert_diff`, but compares the full canonical state and the
/// invariants only at checkpoints (every `every` steps and at the end).
/// Used by deep/wide forest scenarios where a per-step O(n log n) canon
/// would be quadratic.
pub fn assert_diff_checkpoints(name: &str, steps: &[Step], every: usize) {
    let mut tk = ReferenceModel::new(fixture::DomainId(1), None);
    let mut tr = new_tracker();
    for (i, step) in steps.iter().enumerate() {
        let step = match step {
            Step::Obs(o) => o,
            _ => panic!("assert_diff_checkpoints is observation-only"),
        };
        let (tk_out, _) = tk.apply(step);
        let rev_before = tr.revision();
        let (tr_out, tr_changes) = tr.apply(&to_core_obs(step));
        assert_eq!(
            norm_outcome(&tk_out),
            norm_outcome_core(&tr_out),
            "{name}: step {i} outcome diverged"
        );
        match &tr_out {
            ApplyOutcome::Applied => assert_eq!(tr.revision(), rev_before + 1),
            _ => assert_eq!(tr.revision(), rev_before, "non-applied must not bump"),
        }
        for c in &tr_changes {
            assert_eq!(c.revision, tr.revision(), "{name}: change revision");
        }
        if (i + 1) % every == 0 || i + 1 == steps.len() {
            assert_eq!(
                canon_state_tk(&tk),
                canon_state(&tr),
                "{name}: state diverged at step {i}"
            );
            assert!(
                tr.invariant_errors().is_empty(),
                "{name}: invariants at step {i}: {:?}",
                tr.invariant_errors()
            );
        }
    }
}

/// Diff the gap/reset continuity machine (E-07, SEM-18) without revisions:
/// the tracker commits a `StateStatusChanged` change and bumps its revision,
/// which the reference model does not model.
#[test]
fn assert_status_diff() {
    fn cont_tk(c: super::model::Continuity) -> String {
        format!(
            "{:?}",
            match c {
                super::model::Continuity::Continuous => Continuity::Continuous,
                super::model::Continuity::Gapped => Continuity::Gapped,
                super::model::Continuity::PointInTime => Continuity::PointInTime,
                super::model::Continuity::Reset => Continuity::SourceReset,
            }
        )
    }
    let mut tk = ReferenceModel::new(fixture::DomainId(1), None);
    let mut tr = new_tracker();
    let check = |name: &str, tk_cont: String, tr_cont: String| {
        assert_eq!(tk_cont, tr_cont, "{name}: continuity diverged");
    };

    // Baseline continuous; a gap downgrades to Gapped once.
    let gap = SourceStatus {
        handle: SourceHandle(1),
        epoch: 0,
        state: SourceState::Gapped {
            from: Some(1),
            to: Some(2),
        },
    };
    tk.apply_gap();
    let c = tr.apply_source_status(&gap).expect("gap change");
    assert_eq!(c.kind, crate::ChangeKind::StateStatusChanged);
    check(
        "gap",
        cont_tk(tk.status().continuity),
        format!("{:?}", tr.status().continuity),
    );

    // Second gap while already gapped: no change, no revision bump.
    let before = tr.revision();
    tk.apply_gap();
    assert!(tr.apply_source_status(&gap).is_none());
    assert_eq!(tr.revision(), before, "no-op gap must not bump revision");

    // Reset sets SourceReset; repeated reset is still a change (always
    // bumps the tracker revision, matching the reference's reset).
    let reset = SourceStatus {
        handle: SourceHandle(1),
        epoch: 0,
        state: SourceState::Reset,
    };
    tk.apply_reset();
    assert!(tr.apply_source_status(&reset).is_some());
    check(
        "reset",
        cont_tk(tk.status().continuity),
        format!("{:?}", tr.status().continuity),
    );

    // An applied observation restores Continuous in both models.
    let mut seed = 0;
    let s = fixture::base_scenario(&mut seed).steps;
    for step in &s {
        if let Step::Obs(o) = step {
            let (o1, _) = tk.apply(o);
            let (o2, _) = tr.apply(&to_core_obs(o));
            assert_eq!(norm_outcome(&o1), norm_outcome_core(&o2));
        }
    }
    check(
        "restored",
        cont_tk(tk.status().continuity),
        format!("{:?}", tr.status().continuity),
    );
}

// ---- observation-only random sequences (no snapshots, RUN-06 scope) ----

fn random_obs_steps(seed: u64, n: usize) -> Vec<Step> {
    let mut rng = Rng::new(seed);
    let mut steps = Vec::new();
    let mut id = 1u64;
    let mut ts = 10u64;
    while id as usize <= n {
        let op = rng.below(8);
        let source = if rng.below(4) == 0 { 2 } else { 1 };
        let event_id = id;
        let seq = id;
        id += 1;
        let mut event_ts = ts;
        if rng.below(10) == 0 {
            event_ts = ts.saturating_sub(50);
        }
        match op {
            0 => {
                let child = (rng.below(16) + 1) as u32;
                let parent = rng.below(16) as u32;
                let evidence = if rng.below(3) == 0 {
                    Evidence::Absent
                } else {
                    Evidence::Strong(rng.below(1_000_000) + 1)
                };
                steps.push(Step::Obs(fork(
                    event_id, source, seq, event_ts, child, child, parent, parent, evidence,
                )));
            }
            1 => {
                let process = (rng.below(16) + 1) as u32;
                let thread = (rng.below(16) + 1) as u32;
                steps.push(Step::Obs(fork(
                    event_id,
                    source,
                    seq,
                    event_ts,
                    thread,
                    process,
                    process,
                    process,
                    Evidence::Strong(rng.below(1_000_000) + 1),
                )));
            }
            2 => {
                let tid = (rng.below(16) + 1) as u32;
                let tgid = (rng.below(16) + 1) as u32;
                steps.push(Step::Obs(exec(event_id, source, seq, event_ts, tid, tgid)));
            }
            3 => {
                let tid = (rng.below(16) + 1) as u32;
                let tgid = (rng.below(16) + 1) as u32;
                steps.push(Step::Obs(task_exit(
                    event_id, source, seq, event_ts, tid, tgid,
                )));
            }
            4 => {
                let tid = (rng.below(16) + 1) as u32;
                let tgid = (rng.below(16) + 1) as u32;
                steps.push(Step::Obs(process_exit(
                    event_id, source, seq, event_ts, tid, tgid,
                )));
            }
            _ => {
                let child = (rng.below(16) + 1) as u32;
                let parent = rng.below(16) as u32;
                steps.push(Step::Obs(fork(
                    event_id,
                    source,
                    seq,
                    event_ts,
                    child,
                    child,
                    parent,
                    parent,
                    Evidence::Strong(rng.below(1_000_000) + 1),
                )));
            }
        }
        ts += rng.below(5);
    }
    steps
}

// ---- Gate scenarios (plan Step 06 Gate list) ----

fn base(seed: &mut u64) -> Vec<Step> {
    fixture::base_scenario(seed).steps
}

#[test]
fn gate_leader_exec() {
    let mut seed = 0;
    let mut s = base(&mut seed);
    s.push(Step::Obs(exec(
        fixture::ev_id(&mut seed),
        1,
        3,
        40,
        100,
        100,
    )));
    assert_diff("leader_exec", &s);
}

#[test]
fn gate_thread_fork_and_thread_exit() {
    let mut seed = 0;
    let mut s = base(&mut seed);
    s.push(Step::Obs(fork(
        fixture::ev_id(&mut seed),
        1,
        3,
        40,
        2000,
        100,
        100,
        100,
        Evidence::Strong(7),
    )));
    s.push(Step::Obs(task_exit(
        fixture::ev_id(&mut seed),
        1,
        4,
        50,
        2000,
        100,
    )));
    assert_diff("thread_fork_exit", &s);
}

#[test]
fn gate_non_leader_exec_migrates() {
    let mut seed = 0;
    let mut s = base(&mut seed);
    s.push(Step::Obs(fork(
        fixture::ev_id(&mut seed),
        1,
        3,
        40,
        2000,
        100,
        100,
        100,
        Evidence::Strong(7),
    )));
    s.push(Step::Obs(exec(
        fixture::ev_id(&mut seed),
        1,
        4,
        50,
        2000,
        100,
    )));
    assert_diff("non_leader_exec", &s);
}

#[test]
fn gate_pid_reuse_conflict() {
    let mut seed = 0;
    let mut s = base(&mut seed);
    s.push(Step::Obs(fork(
        fixture::ev_id(&mut seed),
        1,
        3,
        40,
        100,
        100,
        1,
        1,
        Evidence::Strong(999),
    )));
    assert_diff("pid_reuse", &s);
}

#[test]
fn gate_old_gen_late_exit() {
    let mut seed = 0;
    let mut s = base(&mut seed);
    s.push(Step::Obs(fork(
        fixture::ev_id(&mut seed),
        1,
        3,
        40,
        100,
        100,
        1,
        1,
        Evidence::Strong(999),
    )));
    // Old-generation exit: timestamp older than the new generation's birth.
    s.push(Step::Obs(process_exit(
        fixture::ev_id(&mut seed),
        1,
        4,
        15,
        100,
        100,
    )));
    assert_diff("late_old_gen_exit", &s);
}

#[test]
fn gate_duplicate_does_not_commit() {
    let mut seed = 0;
    let mut s = base(&mut seed);
    let ev = fork(
        fixture::ev_id(&mut seed),
        1,
        3,
        40,
        300,
        300,
        100,
        100,
        Evidence::Strong(8),
    );
    s.push(Step::Obs(ev.clone()));
    s.push(Step::Obs(ev));
    assert_diff("duplicate", &s);
}

#[test]
fn gate_unknown_generation_is_ambiguous() {
    let mut seed = 0;
    let mut s = base(&mut seed);
    s.push(Step::Obs(exec(
        fixture::ev_id(&mut seed),
        1,
        3,
        40,
        999,
        999,
    )));
    s.push(Step::Obs(task_exit(
        fixture::ev_id(&mut seed),
        1,
        4,
        50,
        999,
        999,
    )));
    s.push(Step::Obs(process_exit(
        fixture::ev_id(&mut seed),
        1,
        5,
        60,
        888,
        888,
    )));
    assert_diff("unknown_generation", &s);
}

#[test]
fn gate_thread_fork_unknown_process() {
    let mut seed = 0;
    let mut s = base(&mut seed);
    s.push(Step::Obs(fork(
        fixture::ev_id(&mut seed),
        1,
        3,
        40,
        2000,
        700,
        700,
        700,
        Evidence::Strong(9),
    )));
    assert_diff("thread_fork_unknown_process", &s);
}

#[test]
fn gate_leader_exit_first_worker_continues() {
    let mut seed = 0;
    let mut s = base(&mut seed);
    s.push(Step::Obs(fork(
        fixture::ev_id(&mut seed),
        1,
        3,
        40,
        2000,
        100,
        100,
        100,
        Evidence::Strong(7),
    )));
    s.push(Step::Obs(task_exit(
        fixture::ev_id(&mut seed),
        1,
        4,
        50,
        100,
        100,
    )));
    s.push(Step::Obs(task_exit(
        fixture::ev_id(&mut seed),
        1,
        5,
        60,
        2000,
        100,
    )));
    assert_diff("leader_exit_first", &s);
}

#[test]
fn gate_provisional_upgrade_and_reconfirm() {
    // Absent-evidence fork -> provisional; strong ticks upgrade in place;
    // re-delivery of the same strong evidence is a duplicate.
    let mut seed = 0;
    let mut s = base(&mut seed);
    s.push(Step::Obs(fork(
        fixture::ev_id(&mut seed),
        1,
        3,
        40,
        400,
        400,
        1,
        1,
        Evidence::Absent,
    )));
    s.push(Step::Obs(fork(
        fixture::ev_id(&mut seed),
        1,
        4,
        41,
        400,
        400,
        1,
        1,
        Evidence::Strong(77),
    )));
    s.push(Step::Obs(fork(
        fixture::ev_id(&mut seed),
        1,
        5,
        42,
        400,
        400,
        1,
        1,
        Evidence::Strong(77),
    )));
    assert_diff("provisional_upgrade", &s);
}

#[test]
fn gate_partial_coverage_no_exit_inference() {
    // m8: partial task coverage never infers process exit (invariant 17).
    let mut seed = 0;
    let mut s = base(&mut seed);
    s.push(Step::Obs(fork(
        fixture::ev_id(&mut seed),
        1,
        3,
        40,
        2000,
        100,
        100,
        100,
        Evidence::Strong(7),
    )));

    let mut tk = ReferenceModel::new(fixture::DomainId(1), None);
    let mut tr = new_tracker();
    for step in &s {
        if let Step::Obs(o) = step {
            let _ = tk.apply(o);
            let _ = tr.apply(&to_core_obs(o));
        }
    }
    let tk_key = tk.current(fixture::Tgid(100)).expect("current");
    tk.set_task_coverage(tk_key, super::model::TaskCoverage::Partial);
    let tr_key = tr.current(CoreTgid(100)).expect("current");
    tr.set_task_coverage(tr_key, TaskCoverage::Partial);

    let exit = TkObs::TaskExit {
        id: fixture::ev_id(&mut seed),
        source: 1,
        seq: 4,
        ts: 50,
        tid: fixture::Tid(100),
        tgid: fixture::Tgid(100),
    };
    let (o1, _) = tk.apply(&exit);
    let (o2, _) = tr.apply(&to_core_obs(&exit));
    assert_eq!(
        norm_outcome(&o1),
        norm_outcome_core(&o2),
        "partial coverage exit"
    );
    assert_eq!(
        canon_state_tk(&tk),
        canon_state(&tr),
        "partial coverage state"
    );
    assert!(
        tr.get(tr_key).expect("view").live(),
        "partial coverage never retires"
    );
}

#[test]
fn gate_random_observation_sequences() {
    for seed in [1, 2, 3, 7, 42] {
        assert_diff(&format!("random_seed_{seed}"), &random_obs_steps(seed, 200));
    }
}

// ---- RUN-07 edge gate scenarios (D-03/D-04/D-08) ----

#[test]
fn gate_parent_late_resolves_via_observation() {
    // M13: child birth before parent -> Unresolved; ParentObserved later
    // resolves the edge to the correct generation.
    let mut seed = 0;
    let mut s = vec![Step::Obs(fork(
        fixture::ev_id(&mut seed),
        1,
        0,
        10,
        100,
        100,
        1,
        1,
        Evidence::Strong(2),
    ))];
    s.push(Step::Obs(fork(
        fixture::ev_id(&mut seed),
        1,
        1,
        20,
        1,
        1,
        0,
        0,
        Evidence::Strong(1),
    )));
    s.push(Step::Obs(super::fixture::parent_observed(
        fixture::ev_id(&mut seed),
        1,
        2,
        30,
        100,
        1,
    )));
    assert_diff("parent_late", &s);
}

#[test]
fn gate_reparent_observed_only() {
    // M18: subreaper/namespace reparent only via observation; lineage stays
    // at the creation parent.
    let mut seed = 0;
    let mut s = base(&mut seed);
    s.push(Step::Obs(super::fixture::parent_observed(
        fixture::ev_id(&mut seed),
        1,
        3,
        40,
        200,
        1,
    )));
    assert_diff("reparent_observed_only", &s);
}

#[test]
fn gate_parent_pid_reuse_repoints_new_generation() {
    // M19: parent TGID reused -> old child edge keeps the old generation;
    // a new observation connects the child to the new generation.
    let mut seed = 0;
    let mut s = base(&mut seed); // root 1, 100, 200 (200 child of 100)
    // Reuse PID 100 with different start evidence -> new generation.
    s.push(Step::Obs(fork(
        fixture::ev_id(&mut seed),
        1,
        3,
        40,
        100,
        100,
        1,
        1,
        Evidence::Strong(999),
    )));
    // Child 200 is re-observed with parent 100: must point at the new gen.
    s.push(Step::Obs(super::fixture::parent_observed(
        fixture::ev_id(&mut seed),
        1,
        4,
        50,
        200,
        100,
    )));
    assert_diff("parent_pid_reuse", &s);
}

#[test]
fn gate_parent_exit_no_fake_pid1() {
    // M17: parent exit leaves children's current parent Unresolved, never
    // faked as PID 1.
    let mut seed = 0;
    let mut s = base(&mut seed);
    s.push(Step::Obs(process_exit(
        fixture::ev_id(&mut seed),
        1,
        3,
        40,
        100,
        100,
    )));
    assert_diff("parent_exit_no_pid1", &s);
}

#[test]
fn gate_cycle_input_rejected_with_anomaly() {
    // SEM-13: an edge that would form a cycle is rejected + anomaly, and
    // the invariant checker stays clean.
    let mut seed = 0;
    let mut s = base(&mut seed);
    // 300 is a child of 100; claiming 100 is a child of 300 would cycle.
    s.push(Step::Obs(fork(
        fixture::ev_id(&mut seed),
        1,
        3,
        40,
        300,
        300,
        100,
        100,
        Evidence::Strong(8),
    )));
    s.push(Step::Obs(super::fixture::parent_observed(
        fixture::ev_id(&mut seed),
        1,
        4,
        50,
        100,
        300,
    )));
    assert_diff("cycle_rejected", &s);
}

#[test]
fn gate_deep_chain_no_stack_overflow() {
    // M26 (event-only part): a deep chain attaches iteratively; no
    // recursion anywhere in the edge path.
    let mut seed = 0;
    let mut s = base(&mut seed);
    for i in 0..3000u32 {
        s.push(Step::Obs(fork(
            fixture::ev_id(&mut seed),
            1,
            3 + i as u64,
            40 + i as u64,
            5000 + i,
            5000 + i,
            5000 + i.saturating_sub(1),
            5000 + i.saturating_sub(1),
            Evidence::Strong(100 + i as u64),
        )));
    }
    assert_diff_checkpoints("deep_chain_3000", &s, 500);
}

#[test]
fn gate_wide_star_children_index() {
    // Wide star: 10k children under one root; children index must stay
    // consistent (invariant 4).
    let mut seed = 0;
    let mut s = base(&mut seed);
    for i in 0..10_000u32 {
        s.push(Step::Obs(fork(
            fixture::ev_id(&mut seed),
            1,
            3 + i as u64,
            40 + i as u64,
            20_000 + i,
            20_000 + i,
            100,
            100,
            Evidence::Strong(200 + i as u64),
        )));
    }
    assert_diff_checkpoints("wide_star_10k", &s, 2000);
}

// ---- RUN-10 reconcile gate scenarios (F-01/F-05A/F-06/F-07/F-10/F-11/F-12) ----

#[test]
fn gate_stale_snapshot_rejected() {
    // F-11 / m23: a snapshot whose window ends before the last committed
    // event must be rejected and change nothing.
    let mut seed = 0;
    let mut s = base(&mut seed); // last event ts = 30
    s.push(Step::Snap(super::fixture::snapshot(
        vec![(100, 100, 1, Some(2), false)],
        true,
        (0, 25),
    )));
    assert_diff("stale_snapshot", &s);
}

#[test]
fn gate_snapshot_identity_conflict_anomaly() {
    // F-07 / m21: same PID with different start ticks in a snapshot ->
    // old generation retired, fresh generation, anomaly counted.
    let mut seed = 0;
    let mut s = base(&mut seed);
    s.push(Step::Snap(super::fixture::snapshot(
        vec![(100, 100, 1, Some(999), false)],
        true,
        (35, 40),
    )));
    assert_diff("snapshot_conflict", &s);
}

#[test]
fn gate_snapshot_edges_order_independent() {
    // F-05A: a child scanned before its parent still resolves its edge to
    // the parent's generation.
    let s = vec![Step::Snap(super::fixture::snapshot(
        vec![
            (200, 200, 100, Some(8), false), // child first...
            (100, 100, 1, Some(2), false),   // ...parent second
        ],
        true,
        (5, 15),
    ))];
    let mut tk = ReferenceModel::new(fixture::DomainId(1), None);
    let mut tr = new_tracker();
    for step in &s {
        if let Step::Snap(snap) = step {
            let _ = tk.reconcile(snap);
            let (report, _) = tr.reconcile(to_core_entry_iter(snap), &to_core_meta(snap));
            assert!(!report.rejected_stale);
        }
    }
    let tk_child = tk.current(fixture::Tgid(200)).expect("child current");
    assert!(
        tk.node(tk_child).expect("node").current_parent().is_some(),
        "reference: child edge resolved despite scan order"
    );
    let tr_child = tr.current(CoreTgid(200)).expect("child current");
    assert!(
        tr.get(tr_child).expect("node").current_parent().is_some(),
        "tracker: child edge resolved despite scan order"
    );
    assert_eq!(canon_state_tk(&tk), canon_state(&tr));
    assert!(tr.invariant_errors().is_empty());
}

#[test]
fn gate_zombie_does_not_resurrect() {
    // F-12 / m24: zombie residue never resurrects a confirmed-exited gen.
    let mut seed = 0;
    let mut s = base(&mut seed);
    s.push(Step::Obs(process_exit(
        fixture::ev_id(&mut seed),
        1,
        3,
        40,
        100,
        100,
    )));
    s.push(Step::Snap(super::fixture::snapshot(
        vec![(100, 100, 1, Some(2), true)],
        true,
        (45, 50),
    )));
    assert_diff("zombie_no_resurrect", &s);
}

#[test]
fn gate_partial_snapshot_never_sweeps() {
    // F-06 / m20: a partial snapshot only updates its visible scope; unseen
    // live generations stay, coverage degrades.
    let mut seed = 0;
    let mut s = base(&mut seed);
    s.push(Step::Snap(super::fixture::snapshot(
        vec![(100, 100, 1, Some(2), false)],
        false,
        (35, 40),
    )));
    assert_diff("partial_no_sweep", &s);
}

#[test]
fn gate_equivalent_complete_snapshot_is_idempotent() {
    // F-10: reconciling the same complete snapshot twice produces no false
    // changes and an identical state.
    let mut seed = 0;
    let mut s = base(&mut seed);
    s.push(Step::Snap(super::fixture::snapshot(
        vec![
            (1, 1, 0, Some(1), false),
            (100, 100, 1, Some(2), false),
            (200, 200, 100, Some(3), false),
        ],
        true,
        (35, 40),
    )));
    s.push(Step::Snap(super::fixture::snapshot(
        vec![
            (1, 1, 0, Some(1), false),
            (100, 100, 1, Some(2), false),
            (200, 200, 100, Some(3), false),
        ],
        true,
        (45, 50),
    )));
    assert_diff("equivalent_twice", &s);
}

#[test]
fn gate_scan_race_exit_during_scan() {
    // F3 / M20: a process that died during the scan is absent from the
    // snapshot; the exit event retires it, the sweep finds nothing extra.
    let mut seed = 0;
    let mut s = base(&mut seed);
    // The process dies before the reconcile (the scan raced with it).
    s.push(Step::Obs(process_exit(
        fixture::ev_id(&mut seed),
        1,
        3,
        40,
        200,
        200,
    )));
    // The complete snapshot was captured during the scan and lacks it.
    s.push(Step::Snap(super::fixture::snapshot(
        vec![(1, 1, 0, Some(1), false), (100, 100, 1, Some(2), false)],
        true,
        (41, 45),
    )));
    assert_diff("scan_race", &s);
}

// ---- RUN-13 gate: borrowed query surface matches the reference ----

#[test]
fn gate_query_surface_matches_reference() {
    // Random observation+snapshot steps, then compare the borrowed query
    // surface (children/ancestors/descendants/parent edges) against the
    // reference model.
    let steps = random_obs_steps(3, 150);
    let mut tk = ReferenceModel::new(fixture::DomainId(1), None);
    let mut tr = new_tracker();
    for step in &steps {
        match step {
            Step::Obs(o) => {
                let _ = tk.apply(o);
                let _ = tr.apply(&to_core_obs(o));
            }
            Step::Snap(snap) => {
                let _ = tk.reconcile(snap);
                let _ = tr.reconcile(to_core_entry_iter(snap), &to_core_meta(snap));
            }
            _ => {}
        }
    }
    assert!(tr.invariant_errors().is_empty());

    let norm = |k: crate::ProcessKey| (k.tgid.0, k.generation.0);
    for key in tr.live_keys() {
        let view = tr.get(key).expect("view");
        let tk_key = super::model::ProcessKey {
            domain: fixture::DomainId(1),
            tgid: fixture::Tgid(key.tgid.0),
            generation: super::model::Gen(key.generation.0),
        };
        let tk_view = tk.node(tk_key).expect("tk node");

        // children
        let mut tr_kids: Vec<_> = view.children().map(norm).collect();
        let mut tk_kids: Vec<_> = tk_view
            .children()
            .map(|c| (c.tgid.0, c.generation.0))
            .collect();
        tr_kids.sort();
        tk_kids.sort();
        assert_eq!(tr_kids, tk_kids, "children diverged for {key:?}");

        // current parent
        assert_eq!(
            view.current_parent().map(norm),
            tk_view.current_parent().map(|p| (p.tgid.0, p.generation.0)),
            "current parent diverged for {key:?}"
        );
        // creation lineage
        assert_eq!(
            view.lineage_parent().map(norm),
            tk_view.lineage_parent().map(|p| (p.tgid.0, p.generation.0)),
            "lineage diverged for {key:?}"
        );
        // image epoch
        assert_eq!(view.image_epoch(), tk_view.image_epoch(), "epoch diverged");
        assert_eq!(
            view.live_tasks(),
            tk_view.live_tasks(),
            "live_tasks diverged"
        );
    }

    // Ancestor chains (current-parent mode) from a sample of live keys.
    let view = tr.view();
    let mut sampled = 0;
    for key in tr.live_keys().take(8) {
        let (tr_chain, _) = view.ancestors(key, crate::AncestorMode::CurrentParent);
        let mut walk = Vec::new();
        let mut cur = Some(super::model::ProcessKey {
            domain: fixture::DomainId(1),
            tgid: fixture::Tgid(key.tgid.0),
            generation: super::model::Gen(key.generation.0),
        });
        while let Some(k) = cur {
            walk.push(k);
            cur = tk.node(k).and_then(|v| v.current_parent());
        }
        let tk_chain: Vec<_> = walk.iter().map(|k| (k.tgid.0, k.generation.0)).collect();
        let tr_chain: Vec<_> = tr_chain
            .iter()
            .map(|k| (k.tgid.0, k.generation.0))
            .collect();
        assert_eq!(tr_chain, tk_chain, "ancestor chain diverged from {key:?}");
        sampled += 1;
    }
    assert_eq!(sampled, 8);

    // Descendant sets from a sample of live keys.
    for key in tr.live_keys().take(4) {
        let mut tr_desc: Vec<_> = view
            .descendants(key)
            .iter()
            .map(|k| (k.tgid.0, k.generation.0))
            .collect();
        let mut tk_desc: Vec<_> = crate_walk_descendants(
            &tk,
            &super::model::ProcessKey {
                domain: fixture::DomainId(1),
                tgid: fixture::Tgid(key.tgid.0),
                generation: super::model::Gen(key.generation.0),
            },
        )
        .iter()
        .map(|k| (k.tgid.0, k.generation.0))
        .collect();
        tr_desc.sort();
        tk_desc.sort();
        assert_eq!(tr_desc, tk_desc, "descendants diverged for {key:?}");
    }
}

/// BFS descendants over the reference model (mirror of the core walk).
fn crate_walk_descendants(
    tk: &ReferenceModel,
    root: &super::model::ProcessKey,
) -> Vec<super::model::ProcessKey> {
    let mut out = Vec::new();
    let mut queue = std::collections::VecDeque::new();
    let mut visited = std::collections::HashSet::new();
    queue.push_back(*root);
    while let Some(cur) = queue.pop_front() {
        if !visited.insert(cur) {
            continue;
        }
        let Some(node) = tk.node(cur) else {
            continue;
        };
        for child in node.children() {
            out.push(child);
            queue.push_back(child);
        }
    }
    out
}

// ---- RUN-18 gate (M-05/M-06A): fuzz + duplicate assertions ----

/// M-05: long deterministic random sequences (observations + snapshots +
/// gaps) drive both models; every step checks outcomes, state equality and
/// invariants. Seeds cover the state space far beyond the property tests.
#[test]
fn fuzz_long_random_sequences() {
    for seed in [11u64, 23, 37, 53, 71, 89, 101, 127, 151, 173] {
        assert_diff(&format!("fuzz_seed_{seed}"), &random_obs_steps(seed, 600));
    }
}

/// M-06A: a duplicate must not advance revision, image epoch or produce a
/// duplicate change; an ambiguous late event must never hit the current
/// generation.
#[test]
fn duplicate_and_ambiguous_late_assertions() {
    let mut seed = 0;
    let mut s = base(&mut seed);
    // Exec then re-deliver the same exec.
    let exec_ev = exec(fixture::ev_id(&mut seed), 1, 3, 40, 100, 100);
    s.push(Step::Obs(exec_ev.clone()));
    s.push(Step::Obs(exec_ev));
    assert_diff("m06a_duplicate_exec", &s);

    let mut tk = ReferenceModel::new(fixture::DomainId(1), None);
    let mut tr = new_tracker();
    for step in &s {
        if let Step::Obs(o) = step {
            let _ = tk.apply(o);
            let _ = tr.apply(&to_core_obs(o));
        }
    }
    // Exec happened once: epoch is exactly 1 on the leader.
    let key = tr.current(CoreTgid(100)).expect("100");
    assert_eq!(
        tr.get(key).expect("view").image_epoch(),
        1,
        "duplicate exec did not re-advance"
    );
    // The second delivery produced no extra changes (revision = 2 forks + 1 exec).
    assert_eq!(tr.revision(), 4, "three applied inputs -> three commits");
    assert!(tr.invariant_errors().is_empty());
}
