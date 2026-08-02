//! RUN-09 layout spike: node-map hasher (ADR-005 candidate).
//!
//! std RandomState vs ahash vs foldhash on the real `ProcessKey` type:
//! insert/lookup/remove patterns mirror the tracker's access shapes.
//! Output is TSV: name, size, ns/op, p50, p99, allocs, bytes, peak RSS.

mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use common::{Rng, Shape};
use proc_tree::{DomainId, Generation, ProcessKey, Tgid};

// ---- counting allocator ----

struct Counting;

static ALLOCS: AtomicUsize = AtomicUsize::new(0);
static BYTES: AtomicUsize = AtomicUsize::new(0);

unsafe impl std::alloc::GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(layout.size(), Ordering::Relaxed);
        unsafe { std::alloc::System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        unsafe { std::alloc::System.dealloc(ptr, layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, new_size: usize) -> *mut u8 {
        ALLOCS.fetch_add(1, Ordering::Relaxed);
        BYTES.fetch_add(new_size, Ordering::Relaxed);
        unsafe { std::alloc::System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static A: Counting = Counting;

/// Deterministic key workload: `n` keys with realistic PID reuse pressure
/// (many tgids, few generations per tgid).
fn key_workload(n: usize) -> Vec<ProcessKey> {
    let mut rng = Rng::new(7);
    (0..n)
        .map(|i| ProcessKey {
            domain: DomainId(1),
            tgid: Tgid(rng.below(n as u32 * 2) + 1),
            generation: Generation((i % 7) as u64 + 1),
        })
        .collect()
}

fn bench_hasher<H: std::hash::BuildHasher + Default>(name: &str, n: usize, keys: &[ProcessKey]) {
    // Build phase (counted separately).
    let mut map: HashMap<ProcessKey, u32, H> = HashMap::default();
    let build_start = ALLOCS.load(Ordering::Relaxed);
    let build_bytes = BYTES.load(Ordering::Relaxed);
    for (i, k) in keys.iter().enumerate() {
        map.insert(*k, i as u32);
    }
    let build_allocs = ALLOCS.load(Ordering::Relaxed) - build_start;
    let build_alloc_bytes = BYTES.load(Ordering::Relaxed) - build_bytes;

    // Lookup: every key once per iteration.
    let (ns, p50, p99, _) = common::time_chunks(10, 100, || {
        for k in keys {
            std::hint::black_box(map.get(k));
        }
    });
    // Remove + reinsert cycle (churn shape).
    let (ns_rm, p50_rm, p99_rm, _) = common::time_chunks(10, 100, || {
        for k in keys.iter().step_by(4) {
            map.remove(k);
        }
        for k in keys.iter().step_by(4) {
            map.insert(*k, 0);
        }
    });
    println!(
        "{name}\t{n}\t{ns:.2}\t{p50:.2}\t{p99:.2}\t{ns_rm:.2}\t{p50_rm:.2}\t{p99_rm:.2}\t{build_allocs}\t{build_alloc_bytes}\t{}",
        common::vm_hwm_kb()
    );
}

fn main() {
    // CI smoke (BENCH_MIN): the small size only — timing is not the pass
    // criterion, output shape is; large setups are machine-time-dependent.
    let sizes: &[usize] = if std::env::var("BENCH_MIN").is_ok() {
        &[1_000]
    } else {
        &[1_000, 10_000, 100_000]
    };
    for &n in sizes {
        let keys = key_workload(n);
        bench_hasher::<std::collections::hash_map::RandomState>("hash_std", n, &keys);
        bench_hasher::<ahash::RandomState>("hash_ahash", n, &keys);
        bench_hasher::<foldhash::fast::RandomState>("hash_foldhash", n, &keys);
    }
    let _ = Shape::Chain; // silence unused import if the shape enum drifts
}
