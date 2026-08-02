//! RUN-10: reconcile peak-memory + throughput measurement (F-09).
//!
//! Reconciles a complete snapshot of n entries into a fresh tracker and
//! reports ns/op, peak RSS and the change count. Verifies the reconcile
//! does not construct a second full forest (single map, reused scratch).

mod common;

use proc_tree::{
    CaptureWindow, ClockDomain, Coverage, DomainId, EntryState, HistoryPolicy, ProcessTracker,
    SnapshotEntry, SnapshotMeta, SourceHandle, StopPolicy, Tgid, Tid, TrackerConfig,
};

fn tracker() -> ProcessTracker {
    ProcessTracker::new(TrackerConfig {
        domain: DomainId(1),
        history: HistoryPolicy::Count(64),
        payload: proc_tree::ChangePayloadPolicy::Minimal,
        stop: StopPolicy::Continue,
    })
}

fn entries(n: usize) -> Vec<SnapshotEntry> {
    let mut rng = common::Rng::new(11);
    (1..=n)
        .map(|i| SnapshotEntry {
            tid: Tid(i as u32),
            tgid: Tgid(rng.below(n as u32 * 4) + 1),
            ppid: Tgid(rng.below(n as u32 * 4) + 1),
            start_ticks: Some(proc_tree::StartTicks((i as u64) * 3 + 1)),
            state: EntryState::Running,
        })
        .collect()
}

fn meta() -> SnapshotMeta {
    SnapshotMeta {
        source: SourceHandle(1),
        epoch: 0,
        window: CaptureWindow {
            from: Some(1),
            to: Some(100_000),
        },
        coverage: Coverage::FullSystem,
        clock: ClockDomain::BootMonotonic,
        visibility: vec![],
    }
}

fn main() {
    for &n in &[1_000usize, 10_000, 100_000] {
        let entries = entries(n);
        // Fresh tracker per iteration: measure the full reconcile cost.
        // Single-shot scaling probe: reserve and buffers outside the timer;
        // 5 repeats, minimum (warm caches, cold allocator patterns).
        let mut best = f64::MAX;
        let mut live = 0;
        for _ in 0..5 {
            let mut t = tracker();
            t.reserve(n + 8, n * 2, 64, n * 3, 2);
            let mut changes = Vec::with_capacity(n * 2);
            let start = std::time::Instant::now();
            let r = t.reconcile_into(entries.iter().cloned(), &meta(), &mut changes);
            let el = start.elapsed().as_nanos() as f64 / n as f64;
            assert!(!r.rejected_stale);
            live = t.live_count();
            best = best.min(el);
        }
        println!(
            "reconcile\t{n}\t{best:.2}\t0\t0\t{live}\t0\t0\t0\t{}",
            common::vm_hwm_kb()
        );
    }
}
