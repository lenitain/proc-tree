//! RUN-09 layout spike: children representation (ADR-003 candidate).
//!
//! HashSet<ProcessKey> vs Vec<ProcessKey> vs SmallVec<[ProcessKey; 2]>:
//! attach (insert+dup-check), detach, iterate — the tracker's parent-edge
//! access shapes, at leaf/mid/wide fan-out.

mod common;

use std::collections::HashSet;
use std::sync::atomic::{AtomicUsize, Ordering};

use proc_tree::{DomainId, Generation, ProcessKey, Tgid};
use smallvec::SmallVec;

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

fn key(i: u32) -> ProcessKey {
    ProcessKey {
        domain: DomainId(1),
        tgid: Tgid(i),
        generation: Generation(1),
    }
}

/// Attach shape: `fan_out` children under one parent, plus churn visits.
fn bench_set(name: &str, fan_out: usize) {
    let mut set: HashSet<ProcessKey> = HashSet::with_capacity(fan_out);
    for i in 0..fan_out {
        set.insert(key(i as u32));
    }
    // Attach + dup-check (a new child, then the same again).
    let (ns, p50, p99, _) = common::time_chunks(10, 100, || {
        for i in 0..fan_out {
            let k = key(1_000_000 + i as u32);
            if !set.contains(&k) {
                set.insert(k);
            }
            set.remove(&k);
        }
    });
    // Iterate all children.
    let (ns_it, p50_it, p99_it, _) = common::time_chunks(10, 100, || {
        let mut sum = 0usize;
        for c in &set {
            sum += c.tgid.0 as usize;
        }
        std::hint::black_box(sum);
    });
    let bytes = BYTES.load(Ordering::Relaxed);
    println!(
        "{name}\t{fan_out}\t{ns:.2}\t{p50:.2}\t{p99:.2}\t{ns_it:.2}\t{p50_it:.2}\t{p99_it:.2}\t0\t{bytes}\t{}",
        common::vm_hwm_kb()
    );
}

fn bench_vec(name: &str, fan_out: usize) {
    let mut vec: Vec<ProcessKey> = Vec::with_capacity(fan_out);
    for i in 0..fan_out {
        vec.push(key(i as u32));
    }
    let (ns, p50, p99, _) = common::time_chunks(10, 100, || {
        for i in 0..fan_out {
            let k = key(1_000_000 + i as u32);
            if !vec.contains(&k) {
                vec.push(k);
            }
            vec.retain(|c| *c != k);
        }
    });
    let (ns_it, p50_it, p99_it, _) = common::time_chunks(10, 100, || {
        let mut sum = 0usize;
        for c in &vec {
            sum += c.tgid.0 as usize;
        }
        std::hint::black_box(sum);
    });
    let bytes = BYTES.load(Ordering::Relaxed);
    println!(
        "{name}\t{fan_out}\t{ns:.2}\t{p50:.2}\t{p99:.2}\t{ns_it:.2}\t{p50_it:.2}\t{p99_it:.2}\t0\t{bytes}\t{}",
        common::vm_hwm_kb()
    );
}

fn bench_smallvec(name: &str, fan_out: usize) {
    let mut vec: SmallVec<[ProcessKey; 2]> = SmallVec::with_capacity(fan_out);
    for i in 0..fan_out {
        vec.push(key(i as u32));
    }
    let (ns, p50, p99, _) = common::time_chunks(10, 100, || {
        for i in 0..fan_out {
            let k = key(1_000_000 + i as u32);
            if !vec.contains(&k) {
                vec.push(k);
            }
            vec.retain(|c| *c != k);
        }
    });
    let (ns_it, p50_it, p99_it, _) = common::time_chunks(10, 100, || {
        let mut sum = 0usize;
        for c in &vec {
            sum += c.tgid.0 as usize;
        }
        std::hint::black_box(sum);
    });
    let bytes = BYTES.load(Ordering::Relaxed);
    println!(
        "{name}\t{fan_out}\t{ns:.2}\t{p50:.2}\t{p99:.2}\t{ns_it:.2}\t{p50_it:.2}\t{p99_it:.2}\t0\t{bytes}\t{}",
        common::vm_hwm_kb()
    );
}

fn main() {
    for &fan in &[1usize, 8, 64, 1000] {
        bench_set("children_set", fan);
        bench_vec("children_vec", fan);
        bench_smallvec("children_smallvec", fan);
    }
}
