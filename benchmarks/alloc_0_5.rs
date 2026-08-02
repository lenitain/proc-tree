//! RUN-04 allocation baseline for the 0.5 implementation (compat_0_5).
//!
//! Uses a counting global allocator (the only stable way to count
//! allocations without valgrind/dhat) and reports allocation count + bytes
//! for fixed-op workloads. Counts include every allocation in the process
//! during the window (std internals included); numbers are upper bounds.
//!
//! Run via `cargo bench --features compat_0_5 --bench alloc_0_5`.
#![allow(dead_code)] // shared bench module: each binary uses a subset

mod common;

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicUsize, Ordering};

use common::Shape;
use proc_tree::{ProcEvent, ProcessStore};

struct Counting;

static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);

unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        unsafe { System.alloc(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(new_size, Ordering::Relaxed);
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static A: Counting = Counting;

fn run_allocated(name: &str, ops: u64, mut f: impl FnMut()) {
    ALLOCS.store(0, Ordering::Relaxed);
    BYTES.store(0, Ordering::Relaxed);
    for _ in 0..ops {
        f();
    }
    let allocs = ALLOCS.load(Ordering::Relaxed);
    let bytes = BYTES.load(Ordering::Relaxed);
    println!(
        "{name}\t{allocs}\t{bytes}\t{:.1}\t{:.1}",
        allocs as f64 / ops as f64,
        bytes as f64 / ops as f64
    );
}

fn main() {
    // build cost + bytes per live node (process-wide upper bound).
    ALLOCS.store(0, Ordering::Relaxed);
    BYTES.store(0, Ordering::Relaxed);
    let store = common::populate(Shape::Realistic, 10_000);
    let allocs = ALLOCS.load(Ordering::Relaxed);
    let bytes = BYTES.load(Ordering::Relaxed);
    println!(
        "build_realistic_10k\t{allocs}\t{bytes}\t{:.1}\t{:.1}",
        allocs as f64 / 10_000.0,
        bytes as f64 / 10_000.0
    );

    run_allocated("insert_new_10k_ops", 10_000, || {
        static C: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let pid = (C.fetch_add(1, Ordering::Relaxed) + 1_000_000) as u32;
        store.insert_process(pid, common::make_info(pid, (pid % 10_000) + 1));
    });

    run_allocated("get_hit_100k_ops", 100_000, || {
        let pid = 1 + (std::hint::black_box(42u32) % 10_000);
        let _ = store.get_process(pid);
    });

    run_allocated("get_miss_100k_ops", 100_000, || {
        let _ = store.get_process(10_000_000);
    });

    run_allocated("children_of_mid_10k_ops", 10_000, || {
        let _ = proc_tree::children(&store, 500);
    });

    run_allocated("children_of_leaf_10k_ops", 10_000, || {
        let _ = proc_tree::children(&store, 10_000);
    });

    run_allocated("descendants_full_10k_ops", 100, || {
        let _ = proc_tree::descendants(&store, 1);
    });

    let chain32 = common::populate(Shape::Chain, 32);
    run_allocated("chain_links_depth32_10k_ops", 10_000, || {
        let _ = proc_tree::build_chain_links(&chain32, 32);
    });

    run_allocated("chain_json_depth32_1k_ops", 1_000, || {
        let _ = proc_tree::build_chain_string(&chain32, 32);
    });

    let star1k = common::populate(Shape::Star, 1000);
    run_allocated("display_star_1k_ops", 100, || {
        let _ = proc_tree::display(&star1k, 1);
    });

    run_allocated("all_pids_10k_ops", 10_000, || {
        let _ = store.all_pids();
    });

    run_allocated("find_by_cmd_10k_ops", 100, || {
        let _ = proc_tree::find_by_cmd(&store, "bench-5000");
    });

    run_allocated("events_fork_10k_ops", 10_000, || {
        static C: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let pid = (C.fetch_add(1, Ordering::Relaxed) + 1_000_000) as u32;
        let _ = proc_tree::handle_event(
            &store,
            &ProcEvent::Fork {
                child_pid: pid,
                parent_pid: (pid % 10_000) + 1,
                timestamp_ns: 0,
            },
        );
    });

    run_allocated("exit_no_children_10k_ops", 10_000, || {
        let _ = proc_tree::handle_event(
            &store,
            &ProcEvent::Exit {
                pid: 1 + (std::hint::black_box(7u32) % 1000),
            },
        );
    });

    run_allocated("parse_entry_pid1_100_ops", 100, || {
        let _ = proc_tree::parse_proc_entry(1);
    });

    println!("# peak_rss_kb={}", common::vm_hwm_kb());
}
