//! Semantic matrix and property vectors (SEMANTICS §10) over the reference
//! model. Every vector replays a deterministic fixture and asserts states,
//! changes and outcomes; `run` asserts the invariant checker after every
//! step. M-27 (loom wrapper model, G-CON-01) belongs to the publication
//! layer (RUN-16+); G-ORD-01 (per-CPU sequence gaps) needs the per-source
//! ordering layer of the core (RUN-06+).

use super::fixture::{
    DomainId, Evidence, GapEvent, Rng, Step, Tgid, Tid, base_scenario, churn_steps, ev_id, exec,
    fork, parent_observed, process_exit, queue, snapshot, task_exit,
};
use super::invariants::check;
use super::model::{
    ApplyOutcome, ChangeKind, Continuity, Coverage, EdgeProvenance, ProcessKey, ReferenceModel,
    TaskCoverage, TaskKey,
};

fn model() -> ReferenceModel {
    ReferenceModel::new(DomainId(1), Some(64))
}

fn model_with(limit: Option<usize>) -> ReferenceModel {
    ReferenceModel::new(DomainId(1), limit)
}

fn assert_clean(m: &ReferenceModel) {
    let violations = check(m);
    assert!(
        violations.is_empty(),
        "invariant violations: {violations:?}"
    );
}

fn run(m: &mut ReferenceModel, step: Step) -> (ApplyOutcome, Vec<super::model::Change>) {
    let result = match step {
        Step::Obs(obs) => m.apply(&obs),
        Step::Snap(snap) => {
            let (outcome, changes, _, _) = m.reconcile(&snap);
            (outcome, changes)
        }
        Step::Gap(_) => {
            m.apply_gap();
            (ApplyOutcome::Applied, Vec::new())
        }
        Step::Reset(_) => {
            m.apply_reset();
            (ApplyOutcome::Applied, Vec::new())
        }
    };
    assert_clean(m);
    result
}

fn play(m: &mut ReferenceModel, steps: &[Step]) -> Vec<(ApplyOutcome, Vec<super::model::Change>)> {
    steps.iter().map(|s| run(m, s.clone())).collect()
}

fn key(m: &ReferenceModel, tgid: u32) -> ProcessKey {
    m.current(Tgid(tgid)).expect("process must be current")
}

fn view<'a>(m: &'a ReferenceModel, key: ProcessKey) -> super::model::ProcessNodeView<'a> {
    m.node(key).expect("node must exist")
}

// ---- M1/M2: leader fork vs thread fork (G-TSK-01) ----

#[test]
fn m1_process_fork_creates_process_with_parent_edge() {
    let mut m = model();
    let mut seed = 0;
    let results = play(&mut m, &base_scenario(&mut seed).steps);
    assert!(results.iter().all(|r| r.0 == ApplyOutcome::Applied));
    let root = key(&m, 1);
    let p100 = key(&m, 100);
    assert_ne!(p100, root);
    assert_eq!(view(&m, root).current_parent(), None);
    assert_eq!(view(&m, p100).current_parent(), Some(root));
    assert_eq!(view(&m, p100).lineage_parent(), Some(root));
    assert_eq!(
        view(&m, p100).provenance(),
        Some(EdgeProvenance::ObservedByEvent)
    );
    assert_eq!(view(&m, p100).born_ts(), 20);
}

#[test]
fn m2_thread_fork_adds_task_only() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    let before = m.live_count();
    let p100 = key(&m, 100);
    play(
        &mut m,
        &[Step::Obs(fork(
            ev_id(&mut seed),
            1,
            3,
            40,
            2000,
            100,
            100,
            100,
            Evidence::Strong(7),
        ))],
    );
    assert_eq!(m.live_count(), before, "thread fork must not add a process");
    let tkey = TaskKey {
        domain: DomainId(1),
        tid: Tid(2000),
        generation: p100.generation,
    };
    assert!(view(&m, p100).known_tasks().any(|t| t == tkey));
    assert!(check(&m).is_empty());
}

// ---- M3: non-leader fork parent edge (G-TSK-02) ----

#[test]
fn m3_non_leader_fork_parent_edge_to_process() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    play(
        &mut m,
        &[
            Step::Obs(fork(
                ev_id(&mut seed),
                1,
                3,
                40,
                2000,
                100,
                100,
                100,
                Evidence::Strong(7),
            )),
            Step::Obs(fork(
                ev_id(&mut seed),
                1,
                4,
                50,
                300,
                300,
                200,
                100,
                Evidence::Strong(8),
            )),
        ],
    );
    let p300 = key(&m, 300);
    assert_eq!(view(&m, p300).current_parent(), Some(key(&m, 100)));
    assert_eq!(
        view(&m, p300).provenance(),
        Some(EdgeProvenance::ObservedByEvent)
    );
}

// ---- M4/M9: exec semantics (G-TSK-03, G-EXE-01/02) ----

#[test]
fn m4_non_leader_exec_migrates_tgid_same_generation() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    let old = key(&m, 100);
    play(
        &mut m,
        &[Step::Obs(fork(
            ev_id(&mut seed),
            1,
            3,
            40,
            2000,
            100,
            100,
            100,
            Evidence::Strong(7),
        ))],
    );
    let results = play(
        &mut m,
        &[Step::Obs(exec(ev_id(&mut seed), 1, 4, 50, 2000, 100))],
    );
    assert_eq!(results[0].0, ApplyOutcome::Applied);
    let migrated = ProcessKey {
        domain: DomainId(1),
        tgid: Tgid(2000),
        generation: old.generation,
    };
    assert_eq!(m.current(Tgid(100)), None);
    assert_eq!(m.current(Tgid(2000)), Some(migrated));
    assert_eq!(view(&m, migrated).image_epoch(), 1);
    let image_changes = results[0]
        .1
        .iter()
        .filter(|c| c.kind == ChangeKind::ImageChanged)
        .count();
    assert_eq!(image_changes, 1, "de_thread bumps the epoch exactly once");
}

#[test]
fn m9_leader_exec_keeps_key_bumps_epoch() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    let before = key(&m, 100);
    let results = play(
        &mut m,
        &[Step::Obs(exec(ev_id(&mut seed), 1, 3, 40, 100, 100))],
    );
    assert_eq!(results[0].0, ApplyOutcome::Applied);
    assert_eq!(key(&m, 100), before, "leader exec keeps the key");
    assert_eq!(view(&m, before).image_epoch(), 1);
    let image_changes = results[0]
        .1
        .iter()
        .filter(|c| c.kind == ChangeKind::ImageChanged)
        .count();
    assert_eq!(image_changes, 1);
}

// ---- M5: snapshot-only source honest downgrade (G-EXE-03) ----

#[test]
fn m5_snapshot_source_exec_is_retire_plus_new_generation() {
    let mut m = model();
    let mut seed = 0;
    play(
        &mut m,
        &[
            Step::Obs(fork(
                ev_id(&mut seed),
                1,
                0,
                10,
                1,
                1,
                0,
                0,
                Evidence::Strong(1),
            )),
            Step::Obs(fork(
                ev_id(&mut seed),
                1,
                1,
                20,
                100,
                100,
                1,
                1,
                Evidence::Strong(5),
            )),
        ],
    );
    let results = play(
        &mut m,
        &[Step::Snap(snapshot(
            vec![(1, 1, 0, Some(1), false), (200, 200, 100, Some(9), false)],
            true,
            (31, 40),
        ))],
    );
    assert_eq!(results[0].0, ApplyOutcome::Applied);
    assert_eq!(m.current(Tgid(100)), None, "old TGID retires");
    assert!(m.tombstones().any(|t| t.tgid == Tgid(100)));
    let p200 = key(&m, 200);
    assert!(view(&m, p200).live());
    assert_eq!(m.status().continuity, Continuity::Continuous);
    assert_eq!(m.status().coverage, Coverage::Full);
}

// ---- M6/M7: task exit and leader exit (G-TSK-05) ----

#[test]
fn m6_non_final_task_exit_keeps_process_live() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    play(
        &mut m,
        &[Step::Obs(fork(
            ev_id(&mut seed),
            1,
            3,
            40,
            2000,
            100,
            100,
            100,
            Evidence::Strong(7),
        ))],
    );
    let p100 = key(&m, 100);
    let results = play(
        &mut m,
        &[Step::Obs(task_exit(ev_id(&mut seed), 1, 4, 50, 2000, 100))],
    );
    assert_eq!(results[0].0, ApplyOutcome::Applied);
    assert!(view(&m, p100).live(), "thread exit keeps the process live");
    assert_eq!(view(&m, p100).live_tasks(), 1);
    let results = play(
        &mut m,
        &[Step::Obs(task_exit(ev_id(&mut seed), 1, 5, 60, 100, 100))],
    );
    assert_eq!(results[0].0, ApplyOutcome::Applied);
    assert_eq!(
        m.current(Tgid(100)),
        None,
        "last task exit retires the process"
    );
    assert!(
        view(&m, p100).live_tasks() == 0
            || view(&m, p100).task_coverage() == TaskCoverage::Complete
    );
}

#[test]
fn m7_leader_exit_first_worker_continues() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    play(
        &mut m,
        &[Step::Obs(fork(
            ev_id(&mut seed),
            1,
            3,
            40,
            2000,
            100,
            100,
            100,
            Evidence::Strong(7),
        ))],
    );
    let p100 = key(&m, 100);
    let results = play(
        &mut m,
        &[Step::Obs(task_exit(ev_id(&mut seed), 1, 4, 50, 100, 100))],
    );
    assert_eq!(results[0].0, ApplyOutcome::Applied);
    assert!(view(&m, p100).live(), "leader exit keeps the process live");
    assert_eq!(view(&m, p100).live_tasks(), 1);
    play(
        &mut m,
        &[Step::Obs(task_exit(ev_id(&mut seed), 1, 5, 60, 2000, 100))],
    );
    assert_eq!(m.current(Tgid(100)), None);
}

// ---- M8: partial task coverage (G-TSK-06) ----

#[test]
fn m8_partial_coverage_last_task_exit_infers_nothing() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    play(
        &mut m,
        &[Step::Obs(fork(
            ev_id(&mut seed),
            1,
            3,
            40,
            2000,
            100,
            100,
            100,
            Evidence::Strong(7),
        ))],
    );
    let p100 = key(&m, 100);
    m.set_task_coverage(p100, TaskCoverage::Partial);
    play(
        &mut m,
        &[
            Step::Obs(task_exit(ev_id(&mut seed), 1, 4, 50, 2000, 100)),
            Step::Obs(task_exit(ev_id(&mut seed), 1, 5, 60, 100, 100)),
        ],
    );
    assert!(view(&m, p100).live(), "partial coverage never infers exit");
    assert!(m.current(Tgid(100)).is_some());
}

// ---- M10: PID reuse (G-ID-02) ----

#[test]
fn m10_pid_reuse_old_tombstone_new_generation() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    let old = key(&m, 100);
    play(
        &mut m,
        &[Step::Obs(process_exit(
            ev_id(&mut seed),
            1,
            3,
            40,
            100,
            100,
        ))],
    );
    play(
        &mut m,
        &[Step::Obs(fork(
            ev_id(&mut seed),
            1,
            4,
            50,
            100,
            100,
            1,
            1,
            Evidence::Strong(9),
        ))],
    );
    let fresh = key(&m, 100);
    assert_ne!(fresh, old, "reuse gets a new generation");
    assert_eq!(view(&m, fresh).start_ticks(), Some(9));
    assert!(m.tombstones().any(|t| t.key == old));
    assert_eq!(m.live_count(), 3);
    assert!(check(&m).is_empty(), "one live generation per TGID");
}

// ---- M11/D4: late old-generation events (G-LATE-01) ----

#[test]
fn m11_late_old_gen_exit_does_not_touch_current() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    play(
        &mut m,
        &[Step::Obs(process_exit(
            ev_id(&mut seed),
            1,
            3,
            40,
            100,
            100,
        ))],
    );
    play(
        &mut m,
        &[Step::Obs(fork(
            ev_id(&mut seed),
            1,
            4,
            50,
            100,
            100,
            1,
            1,
            Evidence::Strong(9),
        ))],
    );
    let fresh = key(&m, 100);
    let results = play(
        &mut m,
        &[Step::Obs(process_exit(
            ev_id(&mut seed),
            1,
            5,
            35,
            100,
            100,
        ))],
    );
    assert_eq!(
        results[0].0,
        ApplyOutcome::IgnoredStale,
        "late exit is stale"
    );
    assert_eq!(key(&m, 100), fresh, "current generation untouched");
    let results = play(
        &mut m,
        &[Step::Obs(fork(
            ev_id(&mut seed),
            1,
            6,
            60,
            100,
            100,
            1,
            1,
            Evidence::Absent,
        ))],
    );
    assert_eq!(
        results[0].0,
        ApplyOutcome::Ambiguous("no_identity_evidence")
    );
    assert_eq!(key(&m, 100), fresh);
}

// ---- M12/D1-D3: duplicates (G-DUP-01/02/03) ----

#[test]
fn m12_duplicate_events_do_not_commit() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    let fork1 = fork(
        ev_id(&mut seed),
        1,
        3,
        40,
        300,
        300,
        100,
        100,
        Evidence::Strong(10),
    );
    let (first, _) = m.apply(&fork1);
    assert_eq!(first, ApplyOutcome::Applied);
    let rev = m.revision();
    let (second, changes) = m.apply(&fork1);
    assert_eq!(second, ApplyOutcome::Duplicate);
    assert!(changes.is_empty());
    assert_eq!(m.revision(), rev, "duplicate must not advance revision");

    let exec1 = exec(ev_id(&mut seed), 1, 4, 41, 100, 100);
    assert_eq!(m.apply(&exec1).0, ApplyOutcome::Applied);
    let epoch = view(&m, key(&m, 100)).image_epoch();
    assert_eq!(m.apply(&exec1).0, ApplyOutcome::Duplicate);
    assert_eq!(
        view(&m, key(&m, 100)).image_epoch(),
        epoch,
        "duplicate exec no epoch"
    );

    let exit1 = process_exit(ev_id(&mut seed), 1, 5, 42, 300, 300);
    assert_eq!(m.apply(&exit1).0, ApplyOutcome::Applied);
    let tombstones = m.tombstone_count();
    assert_eq!(m.apply(&exit1).0, ApplyOutcome::Duplicate);
    assert_eq!(
        m.tombstone_count(),
        tombstones,
        "duplicate exit no tombstone"
    );
}

// ---- M13: child birth before parent (G-REL-05) ----

#[test]
fn m13_child_birth_before_parent_resolves_later() {
    let mut m = model();
    let mut seed = 0;
    let child = fork(
        ev_id(&mut seed),
        1,
        0,
        10,
        100,
        100,
        1,
        1,
        Evidence::Strong(2),
    );
    let (outcome, _) = m.apply(&child);
    assert_eq!(outcome, ApplyOutcome::Applied);
    let p100 = key(&m, 100);
    assert_eq!(view(&m, p100).current_parent(), None);
    assert_eq!(
        view(&m, p100).provenance(),
        Some(EdgeProvenance::Unresolved)
    );
    let (outcome, _) = m.apply(&fork(
        ev_id(&mut seed),
        1,
        1,
        20,
        1,
        1,
        0,
        0,
        Evidence::Strong(1),
    ));
    assert_eq!(outcome, ApplyOutcome::Applied);
    let (outcome, _) = m.apply(&parent_observed(ev_id(&mut seed), 1, 2, 30, 100, 1));
    assert_eq!(outcome, ApplyOutcome::Applied);
    let root = key(&m, 1);
    assert_eq!(view(&m, p100).current_parent(), Some(root));
    assert_eq!(
        view(&m, p100).provenance(),
        Some(EdgeProvenance::ObservedByEvent)
    );
    assert!(check(&m).is_empty());
}

// ---- M14/M15: exec/exit before birth (G-LIF-05/06) ----

#[test]
fn m14_exec_before_birth_is_ambiguous() {
    let mut m = model();
    let mut seed = 0;
    let (outcome, _) = m.apply(&exec(ev_id(&mut seed), 1, 0, 10, 100, 100));
    assert_eq!(outcome, ApplyOutcome::Ambiguous("exec_unknown_task"));
    let (outcome, _) = m.apply(&fork(
        ev_id(&mut seed),
        1,
        1,
        20,
        100,
        100,
        1,
        1,
        Evidence::Strong(2),
    ));
    assert_eq!(outcome, ApplyOutcome::Applied);
    assert!(m.current(Tgid(100)).is_some());
    assert_eq!(m.live_count(), 1, "no second node for the same PID");
    assert!(check(&m).is_empty());
}

#[test]
fn m15_exit_before_birth_is_ambiguous() {
    let mut m = model();
    let mut seed = 0;
    let (outcome, _) = m.apply(&process_exit(ev_id(&mut seed), 1, 0, 10, 100, 100));
    assert_eq!(outcome, ApplyOutcome::Ambiguous("unknown_process"));
    let (outcome, _) = m.apply(&fork(
        ev_id(&mut seed),
        1,
        1,
        20,
        100,
        100,
        1,
        1,
        Evidence::Strong(2),
    ));
    assert_eq!(outcome, ApplyOutcome::Applied);
    assert!(view(&m, key(&m, 100)).live());
    assert_eq!(m.tombstone_count(), 0, "nothing to resurrect");
}

// ---- M16: same timestamp, arrival order decides (G-ORD-02) ----

#[test]
fn m16_same_timestamp_arrival_order_decides() {
    let mut m = model();
    let mut seed = 0;
    play(
        &mut m,
        &[Step::Obs(fork(
            ev_id(&mut seed),
            1,
            0,
            40,
            1,
            1,
            0,
            0,
            Evidence::Strong(1),
        ))],
    );
    let a = [
        Step::Obs(fork(
            ev_id(&mut seed),
            1,
            1,
            50,
            100,
            100,
            1,
            1,
            Evidence::Strong(2),
        )),
        Step::Obs(fork(
            ev_id(&mut seed),
            1,
            2,
            50,
            200,
            200,
            100,
            100,
            Evidence::Strong(3),
        )),
    ];
    play(&mut m, &a);
    assert_eq!(view(&m, key(&m, 200)).current_parent(), Some(key(&m, 100)));

    let mut m2 = model();
    let mut seed = 0;
    play(
        &mut m2,
        &[Step::Obs(fork(
            ev_id(&mut seed),
            1,
            0,
            40,
            1,
            1,
            0,
            0,
            Evidence::Strong(1),
        ))],
    );
    let b = [
        Step::Obs(fork(
            ev_id(&mut seed),
            1,
            1,
            50,
            200,
            200,
            100,
            100,
            Evidence::Strong(3),
        )),
        Step::Obs(fork(
            ev_id(&mut seed),
            1,
            2,
            50,
            100,
            100,
            1,
            1,
            Evidence::Strong(2),
        )),
    ];
    play(&mut m2, &b);
    assert_eq!(
        view(&m2, key(&m2, 200)).current_parent(),
        None,
        "timestamp never constructs order"
    );
    play(
        &mut m2,
        &[Step::Obs(parent_observed(
            ev_id(&mut seed),
            1,
            3,
            55,
            200,
            100,
        ))],
    );
    assert_eq!(
        view(&m2, key(&m2, 200)).current_parent(),
        Some(key(&m2, 100))
    );
}

// ---- M17: parent exit never fakes PID 1 (G-REL-01) ----

#[test]
fn m17_parent_exit_no_fake_pid1() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    let root = key(&m, 1);
    let p100 = key(&m, 100);
    let results = play(
        &mut m,
        &[Step::Obs(process_exit(ev_id(&mut seed), 1, 3, 40, 1, 1))],
    );
    assert_eq!(results[0].0, ApplyOutcome::Applied);
    assert_eq!(m.current(Tgid(1)), None);
    assert_eq!(view(&m, p100).current_parent(), None, "no fake PID 1");
    assert_eq!(
        view(&m, p100).provenance(),
        Some(EdgeProvenance::Unresolved)
    );
    assert_eq!(
        view(&m, p100).lineage_parent(),
        Some(root),
        "lineage preserved"
    );
    assert!(check(&m).is_empty());
}

// ---- M18: subreaper reparent only on observation (G-REL-03) ----

#[test]
fn m18_subreaper_reparent_observed_only() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    play(
        &mut m,
        &[Step::Obs(process_exit(ev_id(&mut seed), 1, 3, 40, 1, 1))],
    );
    let results = play(
        &mut m,
        &[Step::Snap(snapshot(
            vec![
                (2, 2, 0, Some(1), false),
                (100, 100, 2, Some(2), false),
                (200, 200, 100, Some(3), false),
            ],
            true,
            (41, 50),
        ))],
    );
    assert_eq!(results[0].0, ApplyOutcome::Applied);
    let p2 = key(&m, 2);
    let p100 = key(&m, 100);
    assert_eq!(view(&m, p100).current_parent(), Some(p2));
    assert_eq!(
        view(&m, p100).provenance(),
        Some(EdgeProvenance::ObservedBySnapshot)
    );
    assert_eq!(view(&m, key(&m, 200)).current_parent(), Some(p100));
    assert!(check(&m).is_empty());
}

// ---- M19: parent PID reuse (G-REL-07) ----

#[test]
fn m19_parent_pid_reuse_repoints_new_generation() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    play(
        &mut m,
        &[Step::Obs(fork(
            ev_id(&mut seed),
            1,
            3,
            40,
            300,
            300,
            100,
            100,
            Evidence::Strong(8),
        ))],
    );
    let old_parent = key(&m, 100);
    let p300 = key(&m, 300);
    play(
        &mut m,
        &[Step::Obs(process_exit(
            ev_id(&mut seed),
            1,
            4,
            50,
            100,
            100,
        ))],
    );
    assert_eq!(view(&m, p300).current_parent(), None);
    assert_eq!(view(&m, p300).lineage_parent(), Some(old_parent));
    play(
        &mut m,
        &[Step::Obs(fork(
            ev_id(&mut seed),
            1,
            5,
            60,
            100,
            100,
            1,
            1,
            Evidence::Strong(9),
        ))],
    );
    let new_parent = key(&m, 100);
    assert_ne!(new_parent, old_parent);
    play(
        &mut m,
        &[Step::Obs(parent_observed(
            ev_id(&mut seed),
            1,
            6,
            70,
            300,
            100,
        ))],
    );
    assert_eq!(view(&m, p300).current_parent(), Some(new_parent));
    assert_eq!(
        view(&m, p300).lineage_parent(),
        Some(old_parent),
        "lineage immutable"
    );
}

// ---- M20/M22: scan races and partial coverage (G-SNP-01, G-COV-01/02) ----

#[test]
fn m20_scan_race_partial_then_complete() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    let p100 = key(&m, 100);
    let p200 = key(&m, 200);
    let results = play(
        &mut m,
        &[Step::Snap(snapshot(
            vec![(1, 1, 0, Some(1), false)],
            false,
            (31, 40),
        ))],
    );
    assert_eq!(results[0].0, ApplyOutcome::Applied);
    assert!(
        view(&m, p100).live() && view(&m, p200).live(),
        "partial sweep never retires"
    );
    assert_eq!(m.status().continuity, Continuity::Gapped);
    assert_eq!(m.status().coverage, Coverage::Partial);
    let results = play(
        &mut m,
        &[Step::Snap(snapshot(
            vec![
                (1, 1, 0, Some(1), false),
                (100, 100, 1, Some(2), false),
                (200, 200, 100, Some(3), false),
            ],
            true,
            (41, 50),
        ))],
    );
    assert_eq!(results[0].0, ApplyOutcome::Applied);
    assert_eq!(m.status().continuity, Continuity::Continuous);
    assert!(view(&m, p100).live() && view(&m, p200).live());
}

// ---- M21: identity conflict during scan (G-SNP-02, F-07) ----

#[test]
fn m21_identity_conflict_anomaly_new_generation() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    let old = key(&m, 100);
    let results = play(
        &mut m,
        &[Step::Snap(snapshot(
            vec![
                (1, 1, 0, Some(1), false),
                (100, 100, 1, Some(9), false),
                (200, 200, 100, Some(3), false),
            ],
            true,
            (31, 40),
        ))],
    );
    assert_eq!(results[0].0, ApplyOutcome::Applied);
    assert_eq!(m.status().anomalies, 1);
    let fresh = key(&m, 100);
    assert_ne!(fresh, old);
    assert!(!m.is_live(old), "conflicting generation is inferred dead");
    assert!(m.tombstones().any(|t| t.key == old));
    assert!(check(&m).is_empty());
}

// ---- M23: stale snapshot rejected (G-GAP-03, F-11) ----

#[test]
fn m23_stale_snapshot_rejected() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    let before = m.revision();
    let p100 = key(&m, 100);
    let results = play(
        &mut m,
        &[Step::Snap(snapshot(
            vec![(1, 1, 0, Some(1), false)],
            true,
            (5, 25),
        ))],
    );
    assert_eq!(results[0].0, ApplyOutcome::Rejected("stale_snapshot"));
    assert_eq!(m.revision(), before, "rejected snapshot commits nothing");
    assert_eq!(key(&m, 100), p100);
}

// ---- M24: zombie never resurrects (G-SNP-05, F-9) ----

#[test]
fn m24_zombie_does_not_resurrect_exited_generation() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    play(
        &mut m,
        &[Step::Obs(process_exit(
            ev_id(&mut seed),
            1,
            3,
            40,
            100,
            100,
        ))],
    );
    let results = play(
        &mut m,
        &[Step::Snap(snapshot(
            vec![
                (1, 1, 0, Some(1), false),
                (100, 100, 1, Some(2), true),
                (200, 200, 100, Some(3), false),
            ],
            true,
            (41, 50),
        ))],
    );
    assert_eq!(results[0].0, ApplyOutcome::Applied);
    assert_eq!(m.current(Tgid(100)), None, "zombie residue stays retired");
    assert!(m.tombstones().any(|t| t.tgid == Tgid(100)));
    assert_eq!(m.live_count(), 2);
    assert!(check(&m).is_empty());
}

// ---- M25: bounded and unbounded history (G-HIS-01/03) ----

#[test]
fn m25_history_bounded_and_unbounded() {
    let mut bounded = model_with(Some(16));
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut bounded, &base.steps);
    play(&mut bounded, &churn_steps(&mut seed, 20));
    assert_eq!(bounded.tombstone_count(), 16, "history is capped");
    assert!(
        view(&bounded, key(&bounded, 1)).live(),
        "live root untouched"
    );

    let mut unbounded = model_with(None);
    let mut seed = 0;
    play(&mut unbounded, &base_scenario(&mut seed).steps);
    play(&mut unbounded, &churn_steps(&mut seed, 20));
    assert_eq!(
        unbounded.tombstone_count(),
        20,
        "unlimited history keeps all"
    );
}

// ---- M26: deep forest, iterative traversal (G-REL-05) ----

#[test]
fn m26_deep_chain_no_stack_overflow() {
    let mut m = model();
    let mut seed = 0;
    for i in 0..3000u32 {
        let obs = fork(
            ev_id(&mut seed),
            1,
            i as u64,
            10 + i as u64,
            i + 1,
            i + 1,
            i,
            i,
            Evidence::Strong((i + 1) as u64),
        );
        let (outcome, _) = m.apply(&obs);
        assert_eq!(outcome, ApplyOutcome::Applied);
        if i % 500 == 0 {
            assert_clean(&m);
        }
    }
    assert_eq!(m.live_count(), 3000);
    assert_clean(&m);
}

// ---- G-REL-04: cycle input (SEM-13) ----

#[test]
fn rel04_cycle_input_rejected_with_anomaly() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    let results = play(
        &mut m,
        &[Step::Obs(parent_observed(
            ev_id(&mut seed),
            1,
            3,
            40,
            1,
            100,
        ))],
    );
    assert_eq!(results[0].0, ApplyOutcome::Applied);
    assert_eq!(m.status().anomalies, 1);
    assert_eq!(view(&m, key(&m, 1)).current_parent(), None, "edge rejected");
    assert!(check(&m).is_empty());
}

// ---- §11 outcomes on a fixed script (G-STA, G-SRC) ----

#[test]
fn p2_section11_outcomes() {
    let mut seed = 0;
    let fork1 = fork(ev_id(&mut seed), 1, 0, 10, 1, 1, 0, 0, Evidence::Strong(1));
    let fork1_dup = fork1.clone();
    let exec_unknown = exec(ev_id(&mut seed), 1, 1, 11, 500, 500);
    let exit_unknown = process_exit(ev_id(&mut seed), 1, 2, 12, 600, 600);
    let stale = Step::Snap(snapshot(vec![(1, 1, 0, Some(1), false)], true, (0, 5)));
    let absent = fork(ev_id(&mut seed), 1, 3, 13, 2, 2, 1, 1, Evidence::Absent);
    let absent_conflict = fork(ev_id(&mut seed), 1, 4, 14, 1, 1, 0, 0, Evidence::Absent);
    let steps = vec![
        Step::Obs(fork1),
        Step::Obs(fork1_dup),
        Step::Obs(exec_unknown),
        Step::Obs(exit_unknown),
        stale,
        Step::Obs(absent),
        Step::Obs(absent_conflict),
    ];
    let mut m = model();
    let outcomes: Vec<ApplyOutcome> = queue(&steps)
        .iter()
        .map(|s| run(&mut m, s.clone()).0)
        .collect();
    assert_eq!(outcomes[0], ApplyOutcome::Applied);
    assert_eq!(outcomes[1], ApplyOutcome::Duplicate);
    assert_eq!(outcomes[2], ApplyOutcome::Ambiguous("exec_unknown_task"));
    assert_eq!(outcomes[3], ApplyOutcome::Ambiguous("unknown_process"));
    assert_eq!(outcomes[4], ApplyOutcome::Rejected("stale_snapshot"));
    assert_eq!(outcomes[5], ApplyOutcome::Applied);
    assert!(
        view(&m, key(&m, 2)).provisional(),
        "absent evidence starts provisional"
    );
    assert_eq!(outcomes[6], ApplyOutcome::Ambiguous("no_identity_evidence"));
}

// ---- P3: PID reuse interleaved (invariants 1/3/7) ----

#[test]
fn p3_pid_reuse_interleaved() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    play(
        &mut m,
        &[Step::Obs(fork(
            ev_id(&mut seed),
            1,
            3,
            40,
            300,
            300,
            100,
            100,
            Evidence::Strong(8),
        ))],
    );
    let old = key(&m, 100);
    play(
        &mut m,
        &[Step::Obs(process_exit(
            ev_id(&mut seed),
            1,
            4,
            50,
            100,
            100,
        ))],
    );
    play(
        &mut m,
        &[Step::Obs(fork(
            ev_id(&mut seed),
            1,
            5,
            60,
            100,
            100,
            1,
            1,
            Evidence::Strong(9),
        ))],
    );
    assert_ne!(key(&m, 100), old);
    play(
        &mut m,
        &[Step::Obs(parent_observed(
            ev_id(&mut seed),
            1,
            6,
            70,
            300,
            100,
        ))],
    );
    assert!(check(&m).is_empty());
}

// ---- P5/P6: gap/reset state machine and history compact (G-STA-01..04) ----

#[test]
fn p5_gap_reset_reconcile_machine() {
    let mut m = model();
    let mut seed = 0;
    let base = base_scenario(&mut seed);
    play(&mut m, &base.steps);
    assert_eq!(m.status().continuity, Continuity::Continuous);
    play(
        &mut m,
        &[Step::Gap(GapEvent {
            source: 1,
            from: 3,
            to: 10,
        })],
    );
    assert_eq!(m.status().continuity, Continuity::Gapped);
    let partial = Step::Snap(snapshot(vec![(1, 1, 0, Some(1), false)], false, (31, 40)));
    play(&mut m, &[partial]);
    assert_eq!(
        m.status().continuity,
        Continuity::Gapped,
        "partial keeps degraded"
    );
    let complete = Step::Snap(snapshot(
        vec![
            (1, 1, 0, Some(1), false),
            (100, 100, 1, Some(2), false),
            (200, 200, 100, Some(3), false),
        ],
        true,
        (41, 50),
    ));
    play(&mut m, &[complete]);
    assert_eq!(
        m.status().continuity,
        Continuity::Continuous,
        "complete upgrades"
    );
    play(&mut m, &[Step::Reset(1)]);
    assert_eq!(m.status().continuity, Continuity::Reset);
    play(
        &mut m,
        &[Step::Gap(GapEvent {
            source: 1,
            from: 0,
            to: 1,
        })],
    );
    assert_eq!(
        m.status().continuity,
        Continuity::Reset,
        "reset is not undone by a gap"
    );
    play(
        &mut m,
        &[Step::Snap(snapshot(
            vec![
                (1, 1, 0, Some(1), false),
                (100, 100, 1, Some(2), false),
                (200, 200, 100, Some(3), false),
            ],
            true,
            (51, 60),
        ))],
    );
    assert_eq!(m.status().continuity, Continuity::Continuous);
    assert!(check(&m).is_empty());
}

#[test]
fn p6_history_compact_leaves_live_untouched() {
    let mut m = model_with(Some(8));
    let mut seed = 0;
    play(&mut m, &base_scenario(&mut seed).steps);
    play(&mut m, &churn_steps(&mut seed, 20));
    assert_eq!(m.tombstone_count(), 8);
    let root = key(&m, 1);
    assert!(view(&m, root).live());
    assert!(check(&m).is_empty());
}

// ---- P1: random sequences, deterministic and invariant-preserving ----

fn random_steps(seed: u64, n: usize) -> Vec<Step> {
    let mut rng = Rng::new(seed);
    let mut steps = Vec::new();
    let mut id = 1u64;
    let mut ts = 10u64;
    while id as usize <= n {
        let op = rng.below(8);
        let source = if rng.below(4) == 0 { 2 } else { 1 };
        let seq = id;
        let event_id = id;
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
            5 => {
                let tgid = (rng.below(16) + 1) as u32;
                let ppid = rng.below(16) as u32;
                steps.push(Step::Obs(parent_observed(
                    event_id, source, seq, ts, tgid, ppid,
                )));
            }
            6 => {
                let entries = (0..rng.below(4))
                    .map(|_| {
                        let pid = (rng.below(16) + 1) as u32;
                        let ppid = rng.below(16) as u32;
                        let ticks = if rng.below(2) == 0 {
                            None
                        } else {
                            Some(rng.below(1_000_000) + 1)
                        };
                        let zombie = rng.below(8) == 0;
                        (pid, pid, ppid, ticks, zombie)
                    })
                    .collect();
                steps.push(Step::Snap(snapshot(
                    entries,
                    rng.below(2) == 0,
                    (ts + 1, ts + 10),
                )));
            }
            _ => {
                let gap = rng.below(2) == 0;
                if gap {
                    steps.push(Step::Gap(GapEvent {
                        source,
                        from: seq,
                        to: seq + 1,
                    }));
                } else {
                    steps.push(Step::Reset(source));
                }
            }
        }
        ts += rng.below(5);
    }
    steps
}

fn trace(m: &ReferenceModel) -> (u64, Vec<(Tgid, ProcessKey)>) {
    let mut current: Vec<(Tgid, ProcessKey)> = m.current_entries().collect();
    current.sort();
    (m.revision(), current)
}

/// Per-step replay record: outcome string, then (revision, current index,
/// change trace). Compared verbatim between replays for determinism.
type ReplayStep = (String, (u64, Vec<(Tgid, ProcessKey)>, String));

fn replay(seed: u64) -> Vec<ReplayStep> {
    let mut m = model();
    let mut out = Vec::new();
    for step in random_steps(seed, 200) {
        let (outcome, changes) = run(&mut m, step);
        for change in &changes {
            assert_eq!(
                change.revision,
                m.revision(),
                "change revision vs committed"
            );
        }
        let change_trace: Vec<String> = changes
            .iter()
            .map(|c| format!("{:?}:{:?}:{:?}:{}", c.kind, c.cause, c.key, c.ordinal))
            .collect();
        let (rev, current) = trace(&m);
        out.push((
            format!("{outcome:?}"),
            (rev, current, change_trace.join(";")),
        ));
    }
    out
}

#[test]
fn p1_random_sequences_deterministic_and_invariant() {
    for seed in [1, 2, 3, 7, 42] {
        let first = replay(seed);
        let second = replay(seed);
        assert_eq!(first, second, "seed {seed}: replay is not reproducible");
    }
}

/// RUN-23 regression probe: spawn from an existing (bootstrapped) parent
/// with Weak evidence must attach the parent edge (fsmon ppid issue).
#[test]
fn spawn_from_existing_parent_attaches_edge() {
    use crate::core::input::{EventMeta, LifecycleEvent, SourceId};
    use crate::core::{
        BootstrapBuilder, HistoryPolicy, IdentityEvidence, StopPolicy, Tgid, Tid, TrackerConfig,
    };
    let config = TrackerConfig {
        domain: crate::DomainId(1),
        history: HistoryPolicy::Count(16),
        stop: StopPolicy::Continue,
    };
    // Bootstrap a parent (pid 1) like the fsmon baseline.
    let entries = vec![crate::SnapshotEntry {
        tid: Tid(1),
        tgid: Tgid(1),
        ppid: Tgid(0),
        start_ticks: Some(crate::StartTicks(1)),
        state: crate::EntryState::Running,
    }];
    let meta = crate::SnapshotMeta {
        source: SourceId(1),
        epoch: 0,
        window: crate::CaptureWindow {
            from: Some(0),
            to: Some(100),
        },
        coverage: crate::Coverage::FullSystem,
        clock: crate::ClockDomain::BootMonotonic,
        visibility: vec![],
    };
    let builder = BootstrapBuilder::new(config);
    let (mut t, _report, _) = builder.build(entries, &meta).expect("bootstrap");
    assert!(t.current(Tgid(1)).is_some(), "parent live after bootstrap");

    // Event-driven spawn: child 100, parent 1, Weak evidence.
    let (outcome, _) = t.apply(&LifecycleEvent::Spawn {
        meta: EventMeta {
            src: SourceId(1),
            epoch: 0,
            timestamp: Some(10),
            clock: crate::ClockDomain::BootMonotonic,
            cursor: Some(1),
        },
        child_tid: Tid(100),
        child_tgid: Tgid(100),
        parent_tid: Tid(1),
        parent_tgid: Tgid(1),
        evidence: IdentityEvidence::Weak,
    });
    assert_eq!(outcome, crate::ApplyOutcome::Applied, "spawn applied");
    let view = t.view();
    let child = view.current(Tgid(100)).expect("child current");
    let node = view.get(child).expect("child node");
    assert!(
        node.current_parent().is_some(),
        "parent edge must attach (fsmon ppid regression)"
    );
    assert_eq!(node.current_parent().map(|p| p.tgid.0), Some(1));
    assert!(t.invariant_errors().is_empty());
}
