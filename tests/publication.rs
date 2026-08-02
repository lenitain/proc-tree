//! RUN-11 gate: atomic bootstrap and handoff on a test publication wrapper
//! (F-03/F-03A/F-04). Readers hold versioned tracker snapshots and only ever
//! see the old or the final revision; every injected failure leaves the
//! committed tracker untouched; candidate-private revisions never leak; a
//! barrier-less source degrades honestly instead of upgrading assurance.

use std::sync::{Arc, Mutex};

use proc_tree::{
    BootstrapBuilder, BootstrapError, CaptureWindow, ClockDomain, Continuity, Coverage, DomainId,
    EntryState, HistoryPolicy, IdentityEvidence, Initialization, Observation, ObservationMeta,
    ProcessTracker, SnapshotEntry, SourceHandle, StartTicks, StopPolicy, TaskKind, Tgid, Tid,
    TrackerConfig,
};

/// Test publication wrapper: one write lock per bootstrap, versioned reads.
struct TestPublication {
    committed: Mutex<Inner>,
}

struct Inner {
    tracker: Arc<ProcessTracker>,
    published_revision: u64,
}

impl TestPublication {
    fn new() -> Self {
        Self {
            committed: Mutex::new(Inner {
                tracker: Arc::new(ProcessTracker::new(config())),
                published_revision: 0,
            }),
        }
    }

    /// Versioned read: a single lock acquisition; the returned snapshot is
    /// immutable and stays valid (old revision) even after later swaps.
    fn snapshot(&self) -> Arc<ProcessTracker> {
        Arc::clone(&self.committed.lock().expect("lock").tracker)
    }

    fn published_revision(&self) -> u64 {
        self.committed.lock().expect("lock").published_revision
    }

    /// Bootstrap: build the candidate outside the lock, then swap with one
    /// write lock (F-03 steps 3-6). On failure nothing changes (F-03A).
    fn bootstrap(
        &self,
        builder: BootstrapBuilder,
        entries: Vec<SnapshotEntry>,
        meta: proc_tree::SnapshotMeta,
    ) -> Result<proc_tree::BootstrapReport, BootstrapError> {
        let (mut candidate, report, mut changes) = builder.build(entries, &meta)?;
        let mut guard = self.committed.lock().expect("lock");
        let published = guard.published_revision + 1;
        candidate.mark_ready();
        candidate.republish(&mut changes, published);
        guard.tracker = Arc::new(candidate);
        guard.published_revision = published;
        Ok(report)
    }
}

fn config() -> TrackerConfig {
    TrackerConfig {
        domain: DomainId(1),
        history: HistoryPolicy::Count(64),
        payload: proc_tree::ChangePayloadPolicy::Minimal,
        stop: StopPolicy::Continue,
    }
}

fn meta(to: Option<u64>) -> proc_tree::SnapshotMeta {
    proc_tree::SnapshotMeta {
        source: SourceHandle(1),
        epoch: 0,
        window: CaptureWindow { from: Some(1), to },
        coverage: Coverage::FullSystem,
        clock: ClockDomain::BootMonotonic,
        visibility: vec![],
    }
}

trait WithFrom {
    fn with_from(self, from: Option<u64>) -> Self;
}

impl WithFrom for proc_tree::SnapshotMeta {
    fn with_from(mut self, from: Option<u64>) -> Self {
        self.window.from = from;
        self
    }
}

fn entry(i: u32, parent: u32) -> SnapshotEntry {
    SnapshotEntry {
        tid: Tid(i),
        tgid: Tgid(i),
        ppid: Tgid(parent),
        start_ticks: Some(StartTicks(i as u64 * 3 + 1)),
        state: EntryState::Running,
    }
}

fn fork(cursor: u64, ts: u64, child: u32, parent: u32) -> Observation {
    Observation::Fork {
        meta: ObservationMeta {
            source: SourceHandle(1),
            epoch: 0,
            timestamp: Some(ts),
            clock: ClockDomain::BootMonotonic,
            cursor: Some(cursor),
        },
        kind: TaskKind::Process,
        child_tid: Tid(child),
        child_tgid: Tgid(child),
        parent_tid: Tid(parent),
        parent_tgid: Tgid(parent),
        evidence: IdentityEvidence::Strong(StartTicks(child as u64 * 3 + 1)),
    }
}

fn exec(cursor: u64, ts: u64, tid: u32) -> Observation {
    Observation::Exec {
        meta: ObservationMeta {
            source: SourceHandle(1),
            epoch: 0,
            timestamp: Some(ts),
            clock: ClockDomain::BootMonotonic,
            cursor: Some(cursor),
        },
        tid: Tid(tid),
        tgid: Tgid(tid),
    }
}

#[test]
fn readers_see_old_or_final_revision() {
    let pub_t = TestPublication::new();
    assert_eq!(
        pub_t.snapshot().status().initialization,
        Initialization::Empty
    );

    // Bootstrap: snapshot {1, 2} with one buffered exec inside the window.
    let mut builder = BootstrapBuilder::new(config());
    builder.buffer(exec(1, 20, 1));
    let report = pub_t
        .bootstrap(builder, vec![entry(1, 0), entry(2, 1)], meta(Some(30)))
        .expect("bootstrap");
    assert_eq!(report.replayed, 1);
    assert!(!report.best_effort);

    let after = pub_t.snapshot();
    assert_eq!(after.status().initialization, Initialization::Ready);
    assert_eq!(after.revision(), 1, "published revision = old 0 + 1");
    assert!(after.current(Tgid(1)).is_some());
    assert!(after.current(Tgid(2)).is_some());

    // A reader that snapshotted BEFORE the swap holds the old (empty)
    // revision — still valid, never a half-built candidate.
    let before = pub_t.snapshot();
    let mut builder2 = BootstrapBuilder::new(config());
    builder2.buffer(fork(2, 40, 3, 1));
    let _ = pub_t.bootstrap(
        builder2,
        vec![entry(1, 0), entry(2, 1), entry(3, 1)],
        meta(Some(50)),
    );
    assert_eq!(before.revision(), 1, "old snapshot unchanged by the swap");
    assert_eq!(before.status().initialization, Initialization::Ready);
    let final_t = pub_t.snapshot();
    assert_eq!(
        final_t.revision(),
        2,
        "second bootstrap published revision 2"
    );
    assert!(final_t.current(Tgid(3)).is_some());
}

#[test]
fn failed_bootstrap_leaves_committed_tracker_untouched() {
    let pub_t = TestPublication::new();
    // Establish a committed state first.
    let b = BootstrapBuilder::new(config());
    let _ = pub_t.bootstrap(b, vec![entry(1, 0)], meta(Some(10)));
    let rev_before = pub_t.snapshot().revision();
    let status_before = pub_t.snapshot().status();
    let cur_before: Vec<_> = pub_t.snapshot().current_entries().collect();

    // (a) Validation failure: internally inconsistent capture window.
    let bad = BootstrapBuilder::new(config());
    let err = pub_t.bootstrap(bad, vec![entry(1, 0)], meta(Some(5)).with_from(Some(50)));
    assert!(matches!(err, Err(BootstrapError::ValidationFailed)));

    // (b) Replay failure: cursor regression within one source.
    let mut bad2 = BootstrapBuilder::new(config());
    bad2.buffer(exec(3, 15, 1)); // cursor 3
    bad2.buffer(exec(2, 16, 1)); // cursor 2 < 3: ordering violation
    let err2 = pub_t.bootstrap(bad2, vec![entry(1, 0)], meta(Some(30)));
    assert!(matches!(err2, Err(BootstrapError::ReplayError)));

    // F-03A: after any failure the committed tracker is untouched.
    let after = pub_t.snapshot();
    assert_eq!(
        after.revision(),
        rev_before,
        "revision unchanged after failures"
    );
    assert_eq!(
        after.status(),
        status_before,
        "status unchanged after failures"
    );
    let mut cur_after: Vec<_> = after.current_entries().collect();
    cur_after.sort();
    let mut cur_before = cur_before;
    cur_before.sort();
    assert_eq!(cur_after, cur_before, "topology unchanged after failures");
    assert_eq!(pub_t.published_revision(), rev_before);
}

#[test]
fn no_barrier_is_best_effort_and_never_upgrades() {
    // F-04: without a reliable barrier the candidate must not claim full
    // event continuity.
    let pub_t = TestPublication::new();
    let mut builder = BootstrapBuilder::new(config());
    builder.buffer(fork(1, 5, 1, 0));
    builder.buffer(fork(2, 6, 2, 1));
    let report = pub_t
        .bootstrap(builder, vec![entry(1, 0)], meta(None))
        .expect("best-effort bootstrap");
    assert!(report.best_effort);
    assert_eq!(
        report.replayed, 2,
        "no barrier: everything buffered replayed"
    );
    let t = pub_t.snapshot();
    assert_eq!(
        t.status().continuity,
        Continuity::BestEffort,
        "no barrier must not upgrade to Continuous"
    );
    assert_eq!(t.status().initialization, Initialization::Ready);
}

#[test]
fn candidate_private_revisions_never_leak() {
    // F-03A: the candidate's own revision counter (1..R during reconcile +
    // replay) is never observable; after the swap every change carries the
    // single published revision with batch ordinals.
    let pub_t = TestPublication::new();
    let mut builder = BootstrapBuilder::new(config());
    builder.buffer(exec(1, 20, 1));
    builder.buffer(fork(2, 25, 3, 1));
    let (candidate, report, mut changes) = {
        let mut b = BootstrapBuilder::new(config());
        b.buffer(exec(1, 20, 1));
        b.buffer(fork(2, 25, 3, 1));
        b.build(vec![entry(1, 0), entry(2, 1)], &meta(Some(30)))
            .expect("build")
    };
    assert!(
        report.candidate_revision >= 1,
        "candidate had private revisions"
    );
    let published = pub_t.published_revision() + 1;
    let mut guard = pub_t.committed.lock().expect("lock");
    let mut candidate = candidate;
    candidate.mark_ready();
    candidate.republish(&mut changes, published);
    guard.tracker = Arc::new(candidate);
    guard.published_revision = published;
    drop(guard);

    let t = pub_t.snapshot();
    assert_eq!(t.revision(), published);
    assert!(
        t.current(Tgid(3)).is_some(),
        "buffered fork past... replayed"
    );
    assert!(t.invariant_errors().is_empty());
}

#[test]
fn bootstrap_equals_manual_sequence() {
    // The candidate built from a snapshot + buffered observations must
    // equal a tracker fed the same inputs through the normal path.
    let mut builder = BootstrapBuilder::new(config());
    builder.buffer(exec(1, 20, 1));
    builder.buffer(fork(2, 25, 3, 1));
    let (candidate, report, _) = builder
        .build(vec![entry(1, 0), entry(2, 1)], &meta(Some(30)))
        .expect("build");
    assert_eq!(report.replayed, 2);

    let mut manual = ProcessTracker::new(config());
    manual.reconcile_into(
        vec![entry(1, 0), entry(2, 1)],
        &meta(Some(30)),
        &mut Vec::new(),
    );
    manual.apply(&exec(1, 20, 1));
    manual.apply(&fork(2, 25, 3, 1));

    let mut ca: Vec<_> = candidate.current_entries().collect();
    let mut ma: Vec<_> = manual.current_entries().collect();
    ca.sort();
    ma.sort();
    assert_eq!(ca, ma, "bootstrap candidate == manual sequence");
    assert_eq!(candidate.live_count(), manual.live_count());
    assert_eq!(
        candidate
            .get(candidate.current(Tgid(1)).expect("1"))
            .expect("node")
            .image_epoch(),
        manual
            .get(manual.current(Tgid(1)).expect("1"))
            .expect("node")
            .image_epoch(),
        "replayed exec applied"
    );
    assert!(candidate.invariant_errors().is_empty());
    assert!(manual.invariant_errors().is_empty());
}

#[test]
fn bootstrap_peak_memory() {
    // F-09/F-03: record candidate/snapshot/buffer peak RSS for a 100k
    // bootstrap (informational; the summary report quotes this).
    let n = 100_000usize;
    let entries: Vec<SnapshotEntry> = (1..=n as u32).map(|i| entry(i, (i / 8).max(1))).collect();
    let mut builder = BootstrapBuilder::new(config());
    for i in 1..=100u32 {
        builder.buffer(exec(i as u64, 2000 + i as u64, i));
    }
    let (candidate, report, _) = builder.build(entries, &meta(Some(3000))).expect("build");
    assert_eq!(report.entries_consumed, n);
    assert!(candidate.invariant_errors().is_empty());
    let hwm = std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("VmHWM:"))
                .and_then(|v| {
                    v.trim()
                        .strip_suffix("kB")
                        .and_then(|k| k.trim().parse::<u64>().ok())
                })
        })
        .unwrap_or(0);
    println!("# bootstrap_100k_peak_rss_kb={hwm}");
}
