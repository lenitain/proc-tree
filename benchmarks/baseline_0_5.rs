//! RUN-04 timing baseline for the 0.5 implementation (compat_0_5).
//!
//! Zero-dependency chunked timing harness. Run via:
//! `cargo bench --features compat_0_5`. `BENCH_MIN=1` shrinks every workload
//! for CI smoke runs (3 chunks, no sleeps, short concurrency).

mod common;

use std::sync::Arc;
use std::time::{Duration, Instant};

use common::{Rng, Shape, parents, populate};
use proc_tree::{DefaultStore, ProcEvent, ProcessStore, build_chain_links, build_chain_string};

const POOL: u32 = 2_000;
const N10K: u32 = 10_000;

fn counter() -> &'static std::sync::atomic::AtomicU64 {
    static C: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    &C
}

fn next_fresh_pid() -> u32 {
    (counter().fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1_000_000) as u32
}

fn cfg() -> (u64, usize) {
    if common::is_min() { (2, 3) } else { (10, 100) }
}

// ---- Mutation ----

fn bench_insert_upsert() {
    // Bounded pool upsert: steady-state event feed with PID reuse (0.5 has
    // no eviction; unbounded feeds grow the store linearly — see report).
    let store = populate(Shape::Realistic, N10K as usize);
    let mut rng = Rng::new(29);
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        let pid = rng.below(N10K) + 1;
        store.insert_process(pid, common::make_info(pid, (pid % N10K) + 1));
    });
    common::report("insert_upsert_10k", res);
}

fn bench_insert_reparent() {
    let store = populate(Shape::Realistic, N10K as usize);
    let mut rng = Rng::new(37);
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        let pid = rng.below(N10K) + 1;
        store.insert_process(pid, common::make_info(pid, (pid % N10K) + 1));
        // Flip the same pid to another existing parent: old + new index work.
        store.insert_process(pid, common::make_info(pid, ((pid * 7) % N10K) + 1));
    });
    common::report("insert_reparent_10k", res);
}

fn bench_remove_steady() {
    let store = populate(Shape::Realistic, N10K as usize);
    let mut rng = Rng::new(7);
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        let pid = rng.below(N10K) + 1;
        let info = store.get_process(pid).expect("pool entry");
        store.remove_process(pid);
        store.insert_process(pid, info);
    });
    common::report("remove_reinsert_steady_10k", res);
}

fn bench_remove_sweep() {
    // One full sweep of all-hit removes over a freshly built 10k store.
    let (_, chunks) = cfg();
    let mut times = Vec::new();
    for _ in 0..chunks {
        let store = populate(Shape::Realistic, N10K as usize);
        let t = Instant::now();
        for pid in 1..=N10K {
            store.remove_process(pid);
        }
        times.push(t.elapsed().as_nanos() as f64);
    }
    times.sort_by(|a, b| a.partial_cmp(b).expect("nan"));
    let ns = times.iter().sum::<f64>() / (N10K as f64 * times.len() as f64);
    let p50 = times[times.len() / 2] / N10K as f64;
    let p99 = times[times.len() * 99 / 100] / N10K as f64;
    common::report(
        "remove_sweep_10k",
        (ns, p50, p99, N10K as u64 * chunks as u64),
    );
}

fn bench_events_fork_batch(batch: usize) {
    // Bounded pool: steady-state fork churn. (0.5 has no eviction with
    // TTL=0: an unbounded fresh-pid feed grew this store to 5.67M entries /
    // ~1.4GB RSS in one full suite run — recorded in the report.)
    let store = populate(Shape::Realistic, N10K as usize);
    let mut rng = Rng::new(41);
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        let events: Vec<ProcEvent> = (0..batch)
            .map(|_| {
                let pid = rng.below(N10K) + 1;
                ProcEvent::Fork {
                    child_pid: pid,
                    parent_pid: (pid % N10K) + 1,
                    timestamp_ns: 0,
                }
            })
            .collect();
        let _ = proc_tree::handle_events(&store, &events);
    });
    let name = format!("events_fork_batch_{batch}");
    common::report(&name, res);
}

fn bench_events_exit_no_children(batch: usize) {
    // Star store: pool pids have no children; the common no-orphan exit path.
    let store = populate(Shape::Star, N10K as usize);
    let mut rng = Rng::new(11);
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        let events: Vec<ProcEvent> = (0..batch)
            .map(|_| ProcEvent::Exit {
                pid: rng.below(N10K) + 1,
            })
            .collect();
        let _ = proc_tree::handle_events(&store, &events);
    });
    let name = format!("events_exit_batch_{batch}");
    common::report(&name, res);
}

fn bench_exit_with_child() {
    // Combined realistic op: child exists under an exiting parent.
    let store = populate(Shape::Realistic, N10K as usize);
    let mut rng = Rng::new(13);
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        let pid = rng.below(N10K) + 1;
        let child = next_fresh_pid();
        store.insert_process(child, common::make_info(child, pid));
        let _ = proc_tree::handle_event(&store, &ProcEvent::Exit { pid }).expect("exit handle");
    });
    common::report("exit_orphan_child_10k", res);
}

// ---- Query ----

fn bench_get(miss: bool) {
    let store = populate(Shape::Realistic, N10K as usize);
    let mut rng = Rng::new(17);
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        let pid = if miss {
            rng.below(N10K) + 10_000_000
        } else {
            rng.below(N10K) + 1
        };
        let _ = store.get_process(pid);
    });
    common::report(if miss { "get_miss_10k" } else { "get_hit_10k" }, res);
}

fn bench_resolve_hit() {
    let store = populate(Shape::Realistic, N10K as usize);
    let mut rng = Rng::new(19);
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        let pid = rng.below(N10K) + 1;
        let _ = proc_tree::resolve(&store, pid);
    });
    common::report("resolve_hit_10k", res);
}

fn bench_children(kind: &str, shape: Shape, pid: u32) {
    let store = populate(shape, N10K as usize);
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        let _ = proc_tree::children(&store, pid);
    });
    common::report(&format!("children_{kind}_10k"), res);
}

fn bench_descendants(shape: Shape, name: &str) {
    let store = populate(shape, N10K as usize);
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        let _ = proc_tree::descendants(&store, 1);
    });
    common::report(name, res);
}

fn bench_siblings() {
    let store = populate(Shape::Realistic, N10K as usize);
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        let _ = proc_tree::siblings(&store, 500);
    });
    common::report("siblings_mid_10k", res);
}

fn bench_chain(depth: u32, json: bool) {
    let store = populate(Shape::Chain, depth as usize);
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        if json {
            let _ = build_chain_string(&store, depth);
        } else {
            let _ = build_chain_links(&store, depth);
        }
    });
    common::report(
        if json {
            "chain_json_depth32"
        } else {
            "chain_links_depth32"
        },
        res,
    );
}

fn bench_is_descendant() {
    let store = populate(Shape::Chain, 32);
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        let _ = proc_tree::is_descendant(&store, 32, "bench-1");
    });
    common::report("is_descendant_depth32", res);
}

fn bench_find(field: &str) {
    let store = populate(Shape::Realistic, N10K as usize);
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        if field == "cmd" {
            let _ = proc_tree::find_by_cmd(&store, "bench-5000");
        } else {
            let _ = proc_tree::find_by_user(&store, "root");
        }
    });
    common::report(&format!("find_by_{field}_10k"), res);
}

fn bench_display(shape: Shape, n: usize, name: &str) {
    let store = populate(shape, n);
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        let _ = proc_tree::display(&store, 1);
    });
    common::report(name, res);
}

fn bench_tree_len() {
    let store = populate(Shape::Realistic, N10K as usize);
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        let _ = proc_tree::tree_len(&store);
    });
    common::report("tree_len_10k", res);
}

fn bench_ttl_eviction() {
    if common::is_min() {
        return;
    }
    // One-shot: 10k entries expire together; a sweep of get_process then
    // evicts every entry (map remove + children-index cleanup).
    let store = DefaultStore::new(1);
    let par = parents(Shape::Realistic, N10K as usize);
    for pid in 1..=N10K {
        store.insert_process(pid, common::make_info(pid, par[(pid - 1) as usize]));
    }
    std::thread::sleep(Duration::from_millis(1100));
    let t = Instant::now();
    let mut n = 0u64;
    for pid in 1..=N10K {
        if store.get_process(pid).is_none() {
            n += 1;
        }
    }
    let ns = t.elapsed().as_nanos() as f64 / N10K as f64;
    common::report(
        &format!("ttl_eviction_sweep_10k_evicted={n}"),
        (ns, ns, ns, N10K as u64),
    );
}

// ---- Parser (host /proc; 0.5 hardcodes the path) ----

fn bench_parse_entry_pid1() {
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        let _ = proc_tree::parse_proc_entry(1);
    });
    common::report("parse_entry_pid1", res);
}

fn bench_parse_fixture_status() {
    // Fixed bytes: copy of PID 1's status read once, then pure read+scan.
    std::fs::create_dir_all("target/bench-fixture/1").expect("fixture dir");
    let fixture = std::fs::read_to_string("/proc/1/status").expect("pid 1 status");
    let path = "target/bench-fixture/1/status";
    std::fs::write(path, &fixture).expect("fixture write");
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        let s = std::fs::read_to_string(path).expect("fixture read");
        let mut ppid = 0u32;
        let mut tgid = 0u32;
        for line in s.lines() {
            if let Some(val) = line.strip_prefix("PPid:") {
                ppid = val.trim().parse().unwrap_or(0);
            } else if let Some(val) = line.strip_prefix("Tgid:") {
                tgid = val.trim().parse().unwrap_or(0);
            }
        }
        std::hint::black_box((ppid, tgid));
    });
    common::report("parse_fixture_status_pid1", res);
}

fn bench_start_time_pid1() {
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        let _ = proc_tree::read_proc_start_time_ns(1);
    });
    common::report("start_time_pid1", res);
}

fn bench_uid_lookup() {
    let (target, chunks) = cfg();
    let res = common::time_chunks(target, chunks, || {
        let _ = proc_tree::uid_to_username(0);
    });
    common::report("uid_lookup_0", res);
}

fn bench_snapshot_scan() {
    if common::is_min() {
        return;
    }
    let store = DefaultStore::new(0);
    let t = Instant::now();
    proc_tree::snapshot(&store).expect("snapshot");
    let ms = t.elapsed().as_micros() as f64 / 1000.0;
    println!("snapshot_scan\t{ms:.2}\t0\t0\t{}", store.len());
}

// ---- Concurrency (B-09): 1 writer + N readers on Arc<DefaultStore> ----

fn bench_concurrency(readers: usize) {
    let store = Arc::new(populate(Shape::Realistic, POOL as usize));
    let dur = if common::is_min() {
        Duration::from_millis(300)
    } else {
        Duration::from_secs(2)
    };
    let writes = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let reads = Arc::new(std::sync::atomic::AtomicU64::new(0));
    let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let w_store = Arc::clone(&store);
    let w_stop = Arc::clone(&stop);
    let w_count = Arc::clone(&writes);
    let writer = std::thread::spawn(move || {
        let mut rng = Rng::new(23);
        while !w_stop.load(std::sync::atomic::Ordering::Relaxed) {
            let pid = rng.below(POOL) + 1;
            w_store.remove_process(pid);
            w_store.insert_process(pid, common::make_info(pid, rng.below(POOL) + 1));
            w_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        }
    });

    let mut readers_handles = Vec::new();
    for _ in 0..readers {
        let r_store = Arc::clone(&store);
        let r_stop = Arc::clone(&stop);
        let r_count = Arc::clone(&reads);
        readers_handles.push(std::thread::spawn(move || {
            let mut rng = Rng::new(31);
            while !r_stop.load(std::sync::atomic::Ordering::Relaxed) {
                let pid = rng.below(POOL) + 1;
                let _ = r_store.get_process(pid);
                r_count.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            }
        }));
    }

    std::thread::sleep(dur);
    stop.store(true, std::sync::atomic::Ordering::Relaxed);
    writer.join().expect("writer");
    for h in readers_handles {
        h.join().expect("reader");
    }
    let wall = dur.as_secs_f64();
    println!(
        "concurrency_1w{}r\t{}\t{}\t{:.3}",
        readers,
        writes.load(std::sync::atomic::Ordering::Relaxed),
        reads.load(std::sync::atomic::Ordering::Relaxed),
        wall,
    );
}

fn rss_kb() -> u64 {
    std::fs::read_to_string("/proc/self/status")
        .ok()
        .and_then(|s| {
            s.lines()
                .find_map(|l| l.strip_prefix("VmRSS:"))
                .and_then(|v| {
                    v.trim()
                        .strip_suffix("kB")
                        .and_then(|n| n.trim().parse().ok())
                })
        })
        .unwrap_or(0)
}

/// `BENCH_ONLY=name` runs a single bench (debug aid).
fn only(name: &str) -> bool {
    match std::env::var("BENCH_ONLY") {
        Ok(v) => v == name,
        Err(_) => true,
    }
}

fn main() {
    let stop_peak = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let s_peak = Arc::clone(&stop_peak);
    let peak_thread = std::thread::spawn(move || {
        let mut peak = 0u64;
        while !s_peak.load(std::sync::atomic::Ordering::Relaxed) {
            peak = peak.max(rss_kb());
            std::thread::sleep(Duration::from_millis(50));
        }
        println!("# rss_peak_sampled_kb={peak}");
    });
    if only("insert_upsert") {
        bench_insert_upsert();
    }
    if only("insert_reparent") {
        bench_insert_reparent();
    }
    if only("remove_steady") {
        bench_remove_steady();
    }
    if only("remove_sweep") {
        bench_remove_sweep();
    }
    if only("fork_batch_64") {
        bench_events_fork_batch(64);
    }
    if only("fork_batch_1024") {
        bench_events_fork_batch(1024);
    }
    if only("exit_batch_64") {
        bench_events_exit_no_children(64);
    }
    if only("exit_batch_1024") {
        bench_events_exit_no_children(1024);
    }
    if only("exit_child") {
        bench_exit_with_child();
    }
    if only("get_hit") {
        bench_get(false);
    }
    if only("get_miss") {
        bench_get(true);
    }
    if only("resolve") {
        bench_resolve_hit();
    }
    if only("children") {
        bench_children("leaf", Shape::Realistic, N10K);
        bench_children("mid", Shape::Realistic, 500);
        bench_children("wide_root", Shape::Star, 1);
    }
    if only("descendants") {
        bench_descendants(Shape::Realistic, "descendants_full_10k");
        bench_descendants(Shape::Chain, "descendants_deep_10k");
    }
    if only("siblings") {
        bench_siblings();
    }
    if only("chain") {
        bench_chain(32, false);
        bench_chain(32, true);
    }
    if only("is_descendant") {
        bench_is_descendant();
    }
    if only("find") {
        bench_find("cmd");
        bench_find("user");
    }
    if only("display") {
        bench_display(Shape::Realistic, 1000, "display_realistic_1k");
        bench_display(Shape::Star, 1000, "display_star_1k");
    }
    if only("tree_len") {
        bench_tree_len();
    }
    if only("ttl") {
        bench_ttl_eviction();
    }
    if only("parser") {
        bench_parse_entry_pid1();
        bench_parse_fixture_status();
        bench_start_time_pid1();
        bench_uid_lookup();
    }
    if only("snapshot") {
        bench_snapshot_scan();
    }
    if only("concurrency") {
        bench_concurrency(1);
        bench_concurrency(4);
        bench_concurrency(16);
    }
    stop_peak.store(true, std::sync::atomic::Ordering::Relaxed);
    peak_thread.join().expect("peak thread");
    println!("# peak_rss_kb={}", common::vm_hwm_kb());
}
