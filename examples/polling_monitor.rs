//! Polling-only monitor (I-19): periodic procf scans + reconcile.
//!
//! Run with: `cargo run --example polling_monitor --features adapter_procf`
//!
//! Between scans the tracker claims no event coverage: the example applies
//! `note_point_in_time` after every reconcile (SEM-20) — authoritative at
//! snapshot moments, honest about the gaps.

use std::time::Duration;

use proc_tree::adapter_procf::{ProcScanConfig, scan};
use proc_tree::{BootstrapBuilder, Continuity, DomainId, HistoryPolicy, StopPolicy, TrackerConfig};

fn main() {
    let config = TrackerConfig {
        domain: DomainId(1),
        history: HistoryPolicy::Count(64),
        payload: proc_tree::ChangePayloadPolicy::Minimal,
        stop: StopPolicy::Continue,
    };
    let scan_config = ProcScanConfig {
        proc_root: std::path::PathBuf::from("/proc"),
        ..Default::default()
    };

    // First scan bootstraps the tracker (F-03).
    let first = scan(&scan_config);
    let builder = BootstrapBuilder::new(config);
    let (mut tracker, report, _) = builder
        .build(first.entries, &first.meta)
        .expect("bootstrap");
    tracker.note_point_in_time();
    println!(
        "bootstrapped {} processes ({} raced); status: {:?}",
        report.entries_consumed,
        first.raced,
        tracker.status().continuity
    );

    // Poll loop: scan + reconcile + honest polling status.
    for round in 1.. {
        std::thread::sleep(Duration::from_secs(1));
        let scan = scan(&scan_config);
        let (rep, _) = tracker.reconcile(scan.entries, &scan.meta);
        tracker.note_point_in_time();
        println!(
            "poll {round}: {} live, {} appeared, {} retired, continuity {:?}",
            tracker.live_count(),
            rep.appeared,
            rep.retired,
            tracker.status().continuity
        );
        if std::env::var("POLL_ROUNDS")
            .ok()
            .and_then(|v| v.parse::<u32>().ok())
            == Some(round)
        {
            break;
        }
        let _ = Continuity::Continuous; // keep the import used in docs
    }
}
