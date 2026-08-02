//! RUN-08 gate: with all relevant capacity reserved, the no-grow batch
//! path performs zero temporary allocations for numeric Fork/Exit
//! (E-03B acceptance). Uses a counting global allocator; the measurement
//! window is only the `try_apply_batch_into_no_grow` call.

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use proc_tree::{
    ClockDomain, DomainId, HistoryPolicy, IdentityEvidence, Observation, ObservationMeta,
    ProcessTracker, SourceHandle, StartTicks, StopPolicy, TaskKind, Tgid, Tid, TrackerConfig,
};

struct Counting;

static ALLOCS: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static A: Counting = Counting;

fn meta(cursor: u64, ts: u64) -> ObservationMeta {
    ObservationMeta {
        source: SourceHandle(1),
        epoch: 0,
        timestamp: Some(ts),
        clock: ClockDomain::BootMonotonic,
        cursor: Some(cursor),
    }
}

fn fork(cursor: u64, ts: u64, tid: u32, parent: u32, ticks: u64) -> Observation {
    Observation::Fork {
        meta: meta(cursor, ts),
        kind: TaskKind::Process,
        child_tid: Tid(tid),
        child_tgid: Tgid(tid),
        parent_tid: Tid(parent),
        parent_tgid: Tgid(parent),
        evidence: IdentityEvidence::Strong(StartTicks(ticks)),
    }
}

fn thread_fork(cursor: u64, ts: u64, tid: u32, tgid: u32) -> Observation {
    Observation::Fork {
        meta: meta(cursor, ts),
        kind: TaskKind::Thread,
        child_tid: Tid(tid),
        child_tgid: Tgid(tgid),
        parent_tid: Tid(tgid),
        parent_tgid: Tgid(tgid),
        evidence: IdentityEvidence::Strong(StartTicks(tgid as u64 * 1000 + tid as u64)),
    }
}

fn task_exit(cursor: u64, ts: u64, tid: u32, tgid: u32) -> Observation {
    Observation::TaskExit {
        meta: meta(cursor, ts),
        tid: Tid(tid),
        tgid: Tgid(tgid),
    }
}

fn process_exit(cursor: u64, ts: u64, tid: u32) -> Observation {
    Observation::ProcessExit {
        meta: meta(cursor, ts),
        tid: Tid(tid),
        tgid: Tgid(tid),
    }
}

fn exec(cursor: u64, ts: u64, tid: u32) -> Observation {
    Observation::Exec {
        meta: meta(cursor, ts),
        tid: Tid(tid),
        tgid: Tgid(tid),
    }
}

/// Realistic steady-state workload: bounded tree with thread churn and
/// occasional exits. Every cursor is unique.
fn workload(rounds: usize) -> Vec<Observation> {
    let mut out = Vec::new();
    let mut c = 0u64;
    for r in 0..rounds {
        let base = 1000 + r as u32 * 10;
        // Root of this round (parent of the round's tree).
        out.push(fork(c, c, base, base.saturating_sub(10).max(1), c + 1));
        c += 1;
        // A child attached to the round root.
        out.push(fork(c, c, base + 1, base, c + 1));
        c += 1;
        // A thread in the child.
        out.push(thread_fork(c, c, base + 2, base + 1));
        c += 1;
        // The thread exits.
        out.push(task_exit(c, c, base + 2, base + 1));
        c += 1;
        // Leader exec of the child.
        out.push(exec(c, c, base + 1));
        c += 1;
        // The child exits with the round root still live (parent edge stales).
        out.push(process_exit(c, c, base + 1));
        c += 1;
        // The round root exits.
        out.push(process_exit(c, c, base));
        c += 1;
    }
    out
}

fn tracker() -> ProcessTracker {
    ProcessTracker::new(TrackerConfig {
        domain: DomainId(1),
        history: HistoryPolicy::Count(64),
        payload: proc_tree::ChangePayloadPolicy::Minimal,
        stop: StopPolicy::Continue,
    })
}

#[test]
fn no_grow_numeric_events_allocate_zero() {
    let events = workload(200);
    let mut t = tracker();
    t.reserve(2048, 4096, 128, events.len() + 64, 4);

    // Warmup in grow mode: allocates and warms the traversal scratch to the
    // workload's tree depth.
    let mut warm = Vec::new();
    let wr = t.apply_batch_into(events.iter().cloned(), &mut warm);
    assert!(wr.completed(), "grow warmup must consume everything");
    assert!(t.invariant_errors().is_empty());

    // The no-grow window must allocate zero bytes.
    let mut changes = Vec::with_capacity(4096);
    let before = ALLOCS.load(Ordering::Relaxed);
    let report = t.try_apply_batch_into_no_grow(events.iter().cloned(), &mut changes);
    let after = ALLOCS.load(Ordering::Relaxed);
    assert!(
        report.completed(),
        "reserved capacity must cover the workload: {report:?}"
    );
    assert_eq!(
        after - before,
        0,
        "no-grow numeric Fork/Exit must not allocate ({} allocations)",
        after - before
    );
    assert!(t.invariant_errors().is_empty());
    // The changes carry the batch's commit revision.
    for c in &changes {
        assert_eq!(c.revision, t.revision());
    }
}
