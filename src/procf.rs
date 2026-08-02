//! procf polling adapter (I-03~I-11): scans a `/proc`-shaped root into
//! source-neutral `SnapshotEntry`/`SnapshotMeta`.
//!
//! - I-04: custom `proc_root` for containers, namespaces, fixtures, tests.
//! - I-05: one `stat` read per PID (PPID/comm/starttime are all there);
//!   starttime stays raw ticks. Metadata projection (UID/comm/cmdline) is a
//!   separate enrichment call.
//! - I-07: task membership via `{root}/{pid}/task/`.
//! - I-08: torn records (a process dying mid-scan) are skipped and counted
//!   as `raced`.
//! - I-09: per-entry visibility (parallel to `entries`).
//! - I-10: coverage is caller-declared (hidepid/permission); the adapter
//!   reports what it saw.
//! - I-11: only core types are used; the core enum never changes.

use std::path::PathBuf;

use crate::{
    CaptureWindow, ClockDomain, Coverage, EntryState, EntryVisibility, PartialReason,
    SnapshotEntry, SnapshotMeta, SourceId, StartTicks, Tgid, Tid,
};

/// Scan configuration.
#[derive(Debug, Clone)]
pub struct ProcScanConfig {
    pub proc_root: PathBuf,
    /// Source handle to stamp into the snapshot meta.
    pub source: SourceId,
    pub epoch: u32,
    /// Capture window in the caller's clock domain.
    pub window: CaptureWindow,
    /// Caller-declared coverage (hidepid/permission context).
    pub coverage: Coverage,
    /// Enumerate tasks via `{root}/{pid}/task/` (I-07). Default true.
    pub include_tasks: bool,
}

impl Default for ProcScanConfig {
    fn default() -> Self {
        Self {
            proc_root: PathBuf::from("/proc"),
            source: SourceId(1),
            epoch: 0,
            window: CaptureWindow {
                from: None,
                to: None,
            },
            coverage: Coverage::FullSystem,
            include_tasks: true,
        }
    }
}

/// Scan result: entries + meta + dropped-entry accounting (I-09).
#[derive(Debug, Clone)]
pub struct ScanResult {
    pub entries: Vec<SnapshotEntry>,
    pub meta: SnapshotMeta,
    /// PIDs whose `stat` could not be read (torn records, I-08).
    pub raced: usize,
    /// PIDs skipped because of permission/visibility.
    pub permission_denied: usize,
    /// Non-numeric entries in the root directory (kernel dirs, ...).
    pub skipped: usize,
}

/// Parse `/proc/PID/stat` content: (comm, ppid, starttime-ticks, state).
/// Returns `None` on a torn record (I-08).
pub fn parse_stat(data: &str) -> Option<(String, u32, u64, EntryState)> {
    let open = data.find('(')?;
    let close = data.rfind(')')?;
    let comm = data[open + 1..close].to_string();
    let after = data[close + 1..].trim_start();
    let mut fields = after.split_whitespace();
    let state = fields.next()?; // field 3
    let ppid: u32 = fields.next()?.parse().ok()?; // field 4
    for _ in 0..17 {
        fields.next()?; // fields 5..=21
    }
    let starttime: u64 = fields.next()?.parse().ok()?; // field 22
    let state = match state.chars().next() {
        Some('Z') => EntryState::Zombie,
        Some('T') | Some('t') => EntryState::Stopped,
        _ => EntryState::Running,
    };
    Some((comm, ppid, starttime, state))
}

/// Scan a `/proc`-shaped root (I-03).
pub fn scan(config: &ProcScanConfig) -> ScanResult {
    let mut entries = Vec::new();
    let mut visibility = Vec::new();
    let mut raced = 0;
    let mut permission_denied = 0;
    let mut skipped = 0;

    let Ok(dir) = std::fs::read_dir(&config.proc_root) else {
        return ScanResult {
            entries,
            meta: meta_for(config, vec![]),
            raced,
            permission_denied,
            skipped,
        };
    };
    let mut pids: Vec<u32> = Vec::new();
    for entry in dir.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            skipped += 1;
            continue;
        };
        let Ok(pid) = name.parse::<u32>() else {
            skipped += 1;
            continue;
        };
        pids.push(pid);
    }
    pids.sort_unstable();

    for pid in pids {
        let stat_path = config.proc_root.join(pid.to_string()).join("stat");
        let data = match std::fs::read_to_string(&stat_path) {
            Ok(data) => data,
            Err(_) => {
                // The process died mid-scan or is invisible (I-08/I-10).
                if config.proc_root.join(pid.to_string()).exists() {
                    permission_denied += 1;
                } else {
                    raced += 1;
                }
                continue;
            }
        };
        let Some((_comm, ppid, starttime, state)) = parse_stat(&data) else {
            raced += 1; // torn record
            continue;
        };
        entries.push(SnapshotEntry {
            tid: Tid(pid),
            tgid: Tgid(pid),
            ppid: Tgid(ppid),
            start_ticks: Some(StartTicks(starttime)),
            state,
        });
        visibility.push(EntryVisibility::Ok);
        // I-07: task membership via {root}/{pid}/task/.
        if config.include_tasks {
            let task_dir = config.proc_root.join(pid.to_string()).join("task");
            if let Ok(tasks) = std::fs::read_dir(task_dir) {
                let mut tids: Vec<u32> = tasks
                    .flatten()
                    .filter_map(|e| e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()))
                    .collect();
                tids.sort_unstable();
                for tid in tids {
                    if tid == pid {
                        continue;
                    }
                    // Threads carry membership without per-thread identity
                    // (no extra stat reads, I-05); the core treats absent
                    // ticks as "no identity evidence" and never conflicts.
                    entries.push(SnapshotEntry {
                        tid: Tid(tid),
                        tgid: Tgid(pid),
                        ppid: Tgid(pid),
                        start_ticks: None,
                        state: EntryState::Running,
                    });
                    visibility.push(EntryVisibility::Ok);
                }
            }
        }
    }

    ScanResult {
        meta: meta_for(config, visibility),
        entries,
        raced,
        permission_denied,
        skipped,
    }
}

fn meta_for(config: &ProcScanConfig, visibility: Vec<EntryVisibility>) -> SnapshotMeta {
    SnapshotMeta {
        source: config.source,
        epoch: config.epoch,
        window: config.window,
        coverage: config.coverage,
        clock: ClockDomain::BootMonotonic,
        visibility,
    }
}

/// Metadata enrichment (I-06): reads `comm` from `stat` and `Uid` from
/// `status` — at most two extra reads per PID, explicitly requested (I-16).
pub fn read_metadata(proc_root: &std::path::Path, pid: u32) -> Option<crate::ProcessMetadata> {
    let stat = std::fs::read_to_string(proc_root.join(pid.to_string()).join("stat")).ok()?;
    let (comm, ..) = parse_stat(&stat)?;
    let mut uid = None;
    if let Ok(status) = std::fs::read_to_string(proc_root.join(pid.to_string()).join("status")) {
        for line in status.lines() {
            if let Some(val) = line.strip_prefix("Uid:") {
                if let Some(uid_str) = val.split_whitespace().next() {
                    uid = uid_str.parse::<u32>().ok();
                }
                break;
            }
        }
    }
    Some(crate::ProcessMetadata {
        comm: Some(comm),
        uid,
    })
}

/// Read and decode `/proc/PID/cmdline` (RUN-23, fsmon migration): argv is
/// NUL-separated; joined with spaces. Returns `None` for empty/exited
/// processes (kernel threads have no cmdline).
pub fn read_cmdline(proc_root: &std::path::Path, pid: u32) -> Option<String> {
    let raw = std::fs::read(proc_root.join(pid.to_string()).join("cmdline")).ok()?;
    if raw.is_empty() {
        return None;
    }
    let mut s = String::from_utf8_lossy(&raw).into_owned();
    while s.ends_with('\0') {
        s.pop();
    }
    Some(s.replace('\0', " "))
}

/// Compute the honest core coverage from a scan result (I-10): permission
/// denials degrade to `Partial`.
pub fn effective_coverage(config: &ProcScanConfig, result: &ScanResult) -> Coverage {
    if result.permission_denied > 0 {
        return Coverage::Partial(PartialReason::PermissionDenied);
    }
    config.coverage
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Build a realistic stat line with `start` at field 22 (fields 9..=21
    /// are the thirteen placeholders minflt..itrealvalue).
    fn stat_line(pid: u32, comm: &str, ppid: u32, start: u64) -> String {
        let mut s = format!("{pid} ({comm}) S {ppid} {pid} {pid} 0 -1 ");
        for _ in 0..13 {
            s.push_str("0 ");
        }
        s.push_str(&format!("{start} 0"));
        s
    }

    #[test]
    fn parse_stat_realistic() {
        let line = stat_line(1234, "bash", 100, 12345);
        let (comm, ppid, start, state) = parse_stat(&line).expect("parse");
        assert_eq!(comm, "bash");
        assert_eq!(ppid, 100);
        assert_eq!(start, 12345);
        assert_eq!(state, EntryState::Running);
    }

    #[test]
    fn parse_stat_comm_with_parens() {
        let line = stat_line(42, "a)b (c", 1, 8);
        let (comm, ppid, start, _) = parse_stat(&line).expect("parse");
        assert_eq!(comm, "a)b (c");
        assert_eq!(ppid, 1);
        assert_eq!(start, 8);
    }

    #[test]
    fn parse_stat_torn_returns_none() {
        assert!(parse_stat("1234 (bash) S").is_none(), "torn record");
        assert!(parse_stat("garbage").is_none());
    }

    #[test]
    fn scan_fixture_proc_root() {
        // I-04: a fixture /proc root drives the same scan path.
        let root = std::env::temp_dir().join(format!("proctree-fixture-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("1/task/1")).expect("fixture");
        std::fs::create_dir_all(root.join("2/task/2")).expect("fixture");
        let stat1 = stat_line(1, "systemd", 0, 100);
        let stat2 = stat_line(2, "kthreadd", 0, 200);
        std::fs::write(root.join("1/stat"), &stat1).expect("stat1");
        std::fs::write(root.join("2/stat"), &stat2).expect("stat2");
        std::fs::write(root.join("1/task/1/stat"), stat1).expect("t1");
        std::fs::write(root.join("2/task/2/stat"), stat2).expect("t2");
        // A torn record: stat exists but is truncated.
        std::fs::create_dir_all(root.join("3/task/3")).expect("fixture3");
        std::fs::write(root.join("3/stat"), "3 (dying) S").expect("torn");

        let config = ProcScanConfig {
            proc_root: root.clone(),
            window: CaptureWindow {
                from: Some(0),
                to: Some(100),
            },
            ..Default::default()
        };
        let result = scan(&config);
        assert_eq!(result.raced, 1, "torn record counted");
        assert_eq!(result.entries.len(), 2, "two healthy PIDs");
        assert_eq!(result.meta.visibility.len(), result.entries.len());
        assert_eq!(result.entries[0].tgid, Tgid(1));
        assert_eq!(result.entries[0].ppid, Tgid(0));
        assert_eq!(result.entries[0].start_ticks, Some(StartTicks(100)));
        // I-06: metadata enrichment reads comm from stat, Uid from status.
        std::fs::write(
            root.join("1/status"),
            "Name:\t\tsystemd\nUid:\t\t0\t0\t0\t0\n",
        )
        .expect("status");
        let meta = read_metadata(&root, 1).expect("metadata");
        assert_eq!(meta.comm.as_deref(), Some("systemd"));
        assert_eq!(meta.uid, Some(0));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn effective_coverage_degrades_on_permission() {
        let config = ProcScanConfig {
            coverage: Coverage::FullSystem,
            ..Default::default()
        };
        let result = ScanResult {
            entries: vec![],
            meta: meta_for(&config, vec![]),
            raced: 0,
            permission_denied: 2,
            skipped: 0,
        };
        assert!(matches!(
            effective_coverage(&config, &result),
            Coverage::Partial(PartialReason::PermissionDenied)
        ));
    }
}
