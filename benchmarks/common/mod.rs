//! RUN-04 shared bench helpers: synthetic topology fixtures and chunked
//! timing for the 0.5 baseline. Zero dependencies; no host `/proc` access
//! except the explicitly labeled parser benches.
#![allow(dead_code)] // each bench binary uses a subset of these helpers

#[cfg(feature = "compat_0_5")]
use proc_tree::{DefaultStore, ProcEvent, ProcessInfo, ProcessStore};

/// Deterministic RNG (SplitMix64-style) so every run uses the same workload.
///
/// NOTE: `testkit::fixture::Rng` is a sibling xorshift generator with a
/// DIFFERENT sequence. Bench workloads (this one) and differential-test
/// sequences (fixture's) must stay frozen independently: changing either
/// invalidates its baseline/differential archive. They cannot share a
/// definition anyway (benches compile against the lib's public API, and
/// testkit is `#[cfg(test)]`).
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed)
    }

    pub fn next(&mut self) -> u32 {
        self.0 = self.0.wrapping_add(0x9E3779B97F4A7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
        (z ^ (z >> 31)) as u32
    }

    /// Uniform in `0..n`.
    pub fn below(&mut self, n: u32) -> u32 {
        self.next() % n
    }
}

/// Topology shapes (B-03). PIDs are `1..=n`; index `pid - 1`.
#[derive(Clone, Copy)]
pub enum Shape {
    /// PID 1 with n-1 direct children.
    Star,
    /// 1-2-3-...-n.
    Chain,
    /// Balanced 8-ary tree.
    Tree,
    /// Low fan-out churn-shaped tree (most nodes 1-2 children, occasional
    /// sibling groups).
    Realistic,
}

/// Parent PID for each node in the shape; PID 1 has parent 0.
pub fn parents(shape: Shape, n: usize) -> Vec<u32> {
    match shape {
        Shape::Star => vec![0; n]
            .iter()
            .enumerate()
            .map(|(i, _)| if i == 0 { 0 } else { 1 })
            .collect(),
        Shape::Chain => (0..n).map(|i| if i == 0 { 0 } else { i as u32 }).collect(),
        Shape::Tree => (0..n)
            .map(|i| if i == 0 { 0 } else { ((i - 1) / 8 + 1) as u32 })
            .collect(),
        Shape::Realistic => (0..n)
            .map(|i| {
                if i == 0 {
                    0
                } else if i % 10 == 0 {
                    i.saturating_sub(2) as u32
                } else {
                    i as u32
                }
            })
            .collect(),
    }
}

/// Realistic `ProcessInfo` payload for `pid` with parent `ppid` (0.5 compat
/// bench payload).
#[cfg(feature = "compat_0_5")]
pub fn make_info(pid: u32, ppid: u32) -> ProcessInfo {
    ProcessInfo::new(
        format!("bench-{pid}"),
        format!("/usr/bin/bench-{pid} --opt --flag"),
        if pid % 3 == 0 {
            "root".to_string()
        } else {
            "alice".to_string()
        },
        ppid,
        pid,
        (pid as u64).wrapping_mul(1_000_003) + 42,
    )
}

/// Insert a whole shape into a fresh 0.5 store.
#[cfg(feature = "compat_0_5")]
pub fn populate(shape: Shape, n: usize) -> DefaultStore {
    let store = DefaultStore::new(0);
    let par = parents(shape, n);
    for pid in 1..=n {
        store.insert_process(pid as u32, make_info(pid as u32, par[pid - 1]));
    }
    store
}

/// Chunked timing: warmup, calibrate chunk size to ~`target_ms`, then run
/// `chunks` timed chunks. Returns `(ns/op, p50 ns/op, p99 ns/op, total ops)`.
pub fn time_chunks(target_ms: u64, chunks: usize, mut f: impl FnMut()) -> (f64, f64, f64, u64) {
    let target_ns = target_ms * 1_000_000;
    // Warmup until 150ms have elapsed.
    let mut ops = 1usize;
    let start = std::time::Instant::now();
    loop {
        for _ in 0..ops {
            f();
        }
        if start.elapsed().as_nanos() as u64 > 150_000_000 {
            break;
        }
        ops = ops.saturating_mul(2);
    }
    // Calibrate chunk size to the target window [target, 4*target).
    // A single op larger than the window is accepted as-is (ops == 1).
    loop {
        let t = std::time::Instant::now();
        for _ in 0..ops {
            f();
        }
        let el = t.elapsed().as_nanos() as u64;
        if (target_ns..target_ns * 4).contains(&el) || ops == 1 {
            break;
        }
        ops = ((ops as f64) * (target_ns as f64 / el.max(1) as f64)).clamp(1.0, 1e9) as usize;
    }
    let mut times = Vec::with_capacity(chunks);
    for _ in 0..chunks {
        let t = std::time::Instant::now();
        for _ in 0..ops {
            f();
        }
        times.push(t.elapsed().as_nanos() as f64);
    }
    times.sort_by(|a, b| a.partial_cmp(b).expect("nan"));
    let total_ops = ops as u64 * chunks as u64;
    let ns_op = times.iter().sum::<f64>() / total_ops as f64;
    let p50 = times[chunks / 2] / ops as f64;
    let p99 = times[chunks * 99 / 100] / ops as f64;
    (ns_op, p50, p99, total_ops)
}

/// Emit one TSV line: name, ns/op, p50, p99, total ops.
pub fn report(name: &str, (ns, p50, p99, ops): (f64, f64, f64, u64)) {
    println!("{name}\t{ns:.2}\t{p50:.2}\t{p99:.2}\t{ops}");
}

/// Churn event workload: batches of Forks (existing parents, pid pool reuse)
/// and Exits over a fixed pool — stable-size churn, no unbounded growth.
#[cfg(feature = "compat_0_5")]
pub fn churn_events(seed: u64, batches: usize, batch: usize, pool: u32) -> Vec<Vec<ProcEvent>> {
    let mut rng = Rng::new(seed);
    let mut out = Vec::with_capacity(batches);
    for _ in 0..batches {
        let mut events = Vec::with_capacity(batch);
        for _ in 0..batch {
            let child = rng.below(pool) + 1;
            let parent = rng.below(pool) + 1;
            events.push(ProcEvent::Fork {
                child_pid: child,
                parent_pid: parent,
                timestamp_ns: 0,
            });
        }
        out.push(events);
    }
    out
}

/// Exit batch over the same pool; parents exist so children are orphaned.
#[cfg(feature = "compat_0_5")]
pub fn churn_exits(seed: u64, batches: usize, batch: usize, pool: u32) -> Vec<Vec<ProcEvent>> {
    let mut rng = Rng::new(seed);
    let mut out = Vec::with_capacity(batches);
    for _ in 0..batches {
        let mut events = Vec::with_capacity(batch);
        for _ in 0..batch {
            let pid = rng.below(pool) + 1;
            events.push(ProcEvent::Exit { pid });
        }
        out.push(events);
    }
    out
}

/// Peak RSS high-water mark in KiB from `/proc/self/status`.
pub fn vm_hwm_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("VmHWM:"))
                .and_then(|v| {
                    v.trim()
                        .strip_suffix("kB")
                        .and_then(|n| n.trim().parse().ok())
                })
        })
        .unwrap_or(0)
}

/// Min iterations for CI smoke runs (env `BENCH_MIN=1`).
pub fn is_min() -> bool {
    std::env::var("BENCH_MIN").is_ok()
}
