//! RUN-16 J-08 measurement: read-lock streaming output vs short-lock owned
//! snapshot then output. Reports ns/op and peak RSS for pstree rendering of
//! a 10k tree.

mod common;

use proc_tree::{ProcessTracker, TrackerConfig};

fn build_tree(n: usize) -> ProcessTracker {
    let mut t = ProcessTracker::new(TrackerConfig::default());
    let mut changes = Vec::new();
    let entries: Vec<_> = (1..=n as u32)
        .map(|i| proc_tree::SnapshotEntry {
            tid: proc_tree::Tid(i),
            tgid: proc_tree::Tgid(i),
            ppid: proc_tree::Tgid((i / 8).max(1)),
            start_ticks: Some(proc_tree::StartTicks(i as u64)),
            state: proc_tree::EntryState::Running,
        })
        .collect();
    t.reconcile_into(
        entries,
        &proc_tree::SnapshotMeta {
            source: proc_tree::SourceHandle(1),
            epoch: 0,
            window: proc_tree::CaptureWindow {
                from: Some(0),
                to: Some(1_000_000),
            },
            coverage: proc_tree::Coverage::FullSystem,
            clock: proc_tree::ClockDomain::BootMonotonic,
            visibility: vec![],
        },
        &mut changes,
    );
    t
}

/// Zero-alloc fmt sink for streaming measurements.
struct Sink;

impl std::fmt::Write for Sink {
    fn write_str(&mut self, _s: &str) -> std::fmt::Result {
        Ok(())
    }
}

fn main() {
    let n = 10_000usize;
    let t = build_tree(n);
    let root = t.current(proc_tree::Tgid(1)).expect("root");

    // (a) Streaming pstree into a zero-alloc sink under the read view.
    let (ns, _, _, _) = common::time_chunks(50, 20, || {
        let view = t.view();
        let mut sink = Sink;
        let _ = proc_tree::present::write_pstree(&mut sink, &view, root);
    });
    println!(
        "present_stream_pstree_10k\t{n}\t{ns:.2}\t0\t0\t0\t0\t0\t0\t0\t{}",
        common::vm_hwm_kb()
    );

    // (b) Owned snapshot of the whole tree (short lock) then render.
    let (ns2, _, _, _) = common::time_chunks(50, 20, || {
        let view = t.view();
        let owned: Vec<_> = view
            .live_keys()
            .filter_map(|k| view.export_owned(k))
            .collect();
        std::hint::black_box(owned.len());
    });
    println!(
        "present_owned_snapshot_10k\t{n}\t{ns2:.2}\t0\t0\t0\t0\t0\t0\t0\t{}",
        common::vm_hwm_kb()
    );
}
