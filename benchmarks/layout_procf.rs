//! RUN-14 parser benchmark: procf `stat` parsing (I-05) on a fixture tree.
//!
//! Measures the pure parser (realistic stat lines) and a fixture scan
//! (fixture `/proc` root with per-PID stat files), reporting ns/op, p50/p99
//! and peak RSS.

mod common;

use proc_tree::adapter_procf::{ProcScanConfig, parse_stat, scan};

/// A realistic stat line with `start` at field 22.
fn stat_line(pid: u32, comm: &str, ppid: u32, start: u64) -> String {
    let mut s = format!("{pid} ({comm}) S {ppid} {pid} {pid} 0 -1 ");
    for _ in 0..13 {
        s.push_str("0 ");
    }
    s.push_str(&format!("{start} 0"));
    s
}

fn main() {
    // Pure parser: realistic stat line, parse + extract ppid/starttime.
    let line = stat_line(1234, "bash", 100, 12345);
    let (ns, p50, p99, _) = common::time_chunks(10, 100, || {
        let (_, ppid, start, _) = parse_stat(&line).expect("parse");
        std::hint::black_box((ppid, start));
    });
    println!(
        "procf_parse_stat\t1\t{ns:.2}\t{p50:.2}\t{p99:.2}\t0\t0\t0\t0\t0\t{}",
        common::vm_hwm_kb()
    );

    // Fixture scan: 10k PIDs with stat files under a fixture proc root.
    let root = std::env::temp_dir().join(format!("proctree-bench-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).expect("fixture");
    for pid in 1..=10_000u32 {
        std::fs::create_dir_all(root.join(pid.to_string())).expect("pdir");
        std::fs::write(
            root.join(pid.to_string()).join("stat"),
            stat_line(pid, "bench", pid / 8, pid as u64),
        )
        .expect("stat");
    }
    let config = ProcScanConfig {
        proc_root: root.clone(),
        include_tasks: false,
        ..Default::default()
    };
    let (ns, p50, p99, _) = common::time_chunks(50, 20, || {
        let r = scan(&config);
        assert_eq!(r.entries.len(), 10_000);
        assert_eq!(r.raced, 0);
    });
    println!(
        "procf_scan_10k\t10000\t{ns:.2}\t{p50:.2}\t{p99:.2}\t0\t0\t0\t0\t0\t{}",
        common::vm_hwm_kb()
    );
    let _ = std::fs::remove_dir_all(&root);
}
