//! RUN-17 (L-04/L-05): three independent consumer integrations prove the
//! core is source-agnostic — polling, audit-shaped, and offline replay —
//! with fsmon nowhere in sight.
#![cfg(all(feature = "adapter_procf", feature = "adapter_replay"))]

use proc_tree::adapter_procf::{ProcScanConfig, scan};
use proc_tree::{
    BootstrapBuilder, Continuity, DomainId, HistoryPolicy, IdentityEvidence, Observation,
    ObservationMeta, ProcessTracker, SnapshotEntry, SourceHandle, StartTicks, StopPolicy, TaskKind,
    Tgid, Tid, TrackerConfig,
};

fn config() -> TrackerConfig {
    TrackerConfig {
        domain: DomainId(1),
        history: HistoryPolicy::Count(64),
        payload: proc_tree::ChangePayloadPolicy::Minimal,
        stop: StopPolicy::Continue,
    }
}

/// Minimal /proc-shaped fixture: two processes with stat files.
fn fixture_root() -> std::path::PathBuf {
    let root = std::env::temp_dir().join(format!("proctree-consumer-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let stat = |pid: u32, start: u64| {
        format!(
            "{pid} (p{pid}) S 0 {pid} {pid} 0 -1 0 0 0 0 0 0 0 0 0 0 20 0 1 0 {start} 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0 0"
        )
    };
    for pid in 1..=2u32 {
        std::fs::create_dir_all(root.join(pid.to_string())).expect("pdir");
        std::fs::write(
            root.join(pid.to_string()).join("stat"),
            stat(pid, pid as u64 * 10),
        )
        .expect("stat");
    }
    root
}

/// Polling-only consumer (L-05/I-19): periodic scans + reconcile; between
/// polls the consumer applies the polling honesty (SEM-20).
#[test]
fn polling_consumer_drives_core() {
    let root = fixture_root();
    let scan_config = ProcScanConfig {
        proc_root: root.clone(),
        ..Default::default()
    };
    let first = scan(&scan_config);
    let builder = BootstrapBuilder::new(config());
    let (mut tracker, report, _) = builder
        .build(first.entries, &first.meta)
        .expect("bootstrap");
    assert_eq!(report.entries_consumed, 2);
    tracker.note_point_in_time();
    assert_eq!(tracker.status().continuity, Continuity::PointInTime);

    // A second poll sees the same two processes (no spurious retires).
    let second = scan(&scan_config);
    let (rep, changes) = tracker.reconcile(second.entries, &second.meta);
    tracker.note_point_in_time();
    assert_eq!(rep.retired, 0, "no false sweep between polls");
    assert_eq!(changes.len(), 0, "idempotent reconcile produces no changes");
    assert_eq!(tracker.live_count(), 2);
    let _ = std::fs::remove_dir_all(&root);
}

/// Audit-shaped consumer (L-05/I-18): lossy raw-PID events drive the same
/// core with honest degradation.
#[test]
fn audit_consumer_drives_core() {
    let mut tracker = ProcessTracker::new(config());
    let audit_fork = |cursor: u64, ts: u64, child: u32, parent: u32| Observation::Fork {
        meta: ObservationMeta {
            source: SourceHandle(2),
            epoch: 1,
            timestamp: Some(ts),
            clock: proc_tree::ClockDomain::BootMonotonic,
            cursor: Some(cursor),
        },
        kind: TaskKind::Unknown,
        child_tid: Tid(child),
        child_tgid: Tgid(child),
        parent_tid: Tid(parent),
        parent_tgid: Tgid(parent),
        evidence: IdentityEvidence::Absent,
    };
    assert_eq!(
        tracker.apply(&audit_fork(1, 10, 1, 0)).0,
        proc_tree::ApplyOutcome::Applied
    );
    assert_eq!(
        tracker.apply(&audit_fork(2, 11, 100, 1)).0,
        proc_tree::ApplyOutcome::Applied
    );
    assert_eq!(tracker.live_count(), 2);
    assert!(tracker.invariant_errors().is_empty());
}

/// Offline replay consumer (L-05/I-20): a scripted replay drives the core
/// with zero host `/proc` access.
#[test]
fn offline_replay_consumer_drives_core() {
    let mut tracker = ProcessTracker::new(config());
    let replay = proc_tree::adapter_replay::Replay {
        domain: DomainId(1),
        sources: vec![proc_tree::adapter_replay::ReplaySource {
            descriptor: proc_tree::SourceDescriptor {
                order: proc_tree::OrderDomain::ClockCursor,
                clock: proc_tree::ClockDomain::BootMonotonic,
                strong_identity: true,
                metadata: false,
            },
            epoch: 1,
        }],
        steps: vec![
            proc_tree::adapter_replay::ReplayStep::Obs(Observation::Fork {
                meta: ObservationMeta {
                    source: SourceHandle(1),
                    epoch: 1,
                    timestamp: Some(10),
                    clock: proc_tree::ClockDomain::BootMonotonic,
                    cursor: Some(1),
                },
                kind: TaskKind::Process,
                child_tid: Tid(1),
                child_tgid: Tgid(1),
                parent_tid: Tid(0),
                parent_tgid: Tgid(0),
                evidence: IdentityEvidence::Strong(StartTicks(1)),
            }),
            proc_tree::adapter_replay::ReplayStep::Snap {
                entries: vec![SnapshotEntry {
                    tid: Tid(2),
                    tgid: Tgid(2),
                    ppid: Tgid(1),
                    start_ticks: Some(StartTicks(2)),
                    state: proc_tree::EntryState::Running,
                }],
                meta: proc_tree::SnapshotMeta {
                    source: SourceHandle(1),
                    epoch: 1,
                    window: proc_tree::CaptureWindow {
                        from: Some(20),
                        to: Some(30),
                    },
                    coverage: proc_tree::Coverage::FullSystem,
                    clock: proc_tree::ClockDomain::BootMonotonic,
                    visibility: vec![],
                },
            },
        ],
    };
    let summary = proc_tree::adapter_replay::apply(&mut tracker, &replay);
    assert_eq!(summary.applied, 2);
    // PID 1 was swept by the complete snapshot; PID 2 is live.
    assert_eq!(tracker.live_count(), 1);
    assert!(tracker.current(Tgid(2)).is_some());
    assert!(tracker.invariant_errors().is_empty());
}
