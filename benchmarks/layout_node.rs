//! RUN-09 layout spike: node storage + hot/cold metadata split (ADR-004
//! candidates).
//!
//! (a) HashMap<ProcessKey, Node> with inline cold fields vs (b) an arena
//! (Vec-backed slots) with cold metadata split behind `Option<Box<...>>`:
//! insert/lookup/remove patterns mirror the tracker's lifecycle, plus a
//! cache-sensitive hot-path scan (sum live_tasks over all live nodes).

mod common;

use std::collections::HashMap;
use std::sync::atomic::{AtomicUsize, Ordering};

use proc_tree::{DomainId, Generation, ProcessKey, Tgid};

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

/// Tracker-shaped node: hot identity/lifecycle + three cold strings.
/// Fields are payload stand-ins (the bench measures cache footprint).
#[derive(Clone)]
#[allow(dead_code)]
struct NodeInline {
    key: ProcessKey,
    tgid: Tgid,
    provisional: bool,
    image_epoch: u32,
    live: bool,
    live_tasks: usize,
    comm: String,
    cmd: String,
    user: String,
}

impl NodeInline {
    fn new(key: ProcessKey, comm: &str, cmd: &str, user: &str) -> Self {
        Self {
            key,
            tgid: key.tgid,
            provisional: false,
            image_epoch: 0,
            live: true,
            live_tasks: 1,
            comm: comm.into(),
            cmd: cmd.into(),
            user: user.into(),
        }
    }
}

/// Hot core without the cold strings.
#[derive(Clone)]
#[allow(dead_code)]
struct NodeCore {
    key: ProcessKey,
    tgid: Tgid,
    provisional: bool,
    image_epoch: u32,
    live: bool,
    live_tasks: usize,
}

/// Cold metadata behind an allocation.
#[derive(Clone)]
#[allow(dead_code)]
struct Metadata {
    comm: String,
    cmd: String,
    user: String,
}

/// Arena: Vec of slots + free list + ProcessKey -> slot index.
struct Arena<T> {
    slots: Vec<Option<T>>,
    index: HashMap<ProcessKey, u32>,
    free: Vec<u32>,
}

impl<T> Arena<T> {
    fn with_capacity(n: usize) -> Self {
        Self {
            slots: Vec::with_capacity(n),
            index: HashMap::with_capacity(n),
            free: Vec::with_capacity(n),
        }
    }

    fn insert(&mut self, key: ProcessKey, value: T) {
        let slot = match self.free.pop() {
            Some(s) => s,
            None => {
                self.slots.push(None);
                (self.slots.len() - 1) as u32
            }
        };
        self.slots[slot as usize] = Some(value);
        self.index.insert(key, slot);
    }

    fn get(&self, key: &ProcessKey) -> Option<&T> {
        self.index
            .get(key)
            .and_then(|s| self.slots[*s as usize].as_ref())
    }

    #[allow(dead_code)] // mirror of the real access pattern
    fn get_mut(&mut self, key: &ProcessKey) -> Option<&mut T> {
        let slot = *self.index.get(key)?;
        self.slots[slot as usize].as_mut()
    }

    fn remove(&mut self, key: &ProcessKey) {
        if let Some(slot) = self.index.remove(key) {
            self.slots[slot as usize] = None;
            self.free.push(slot);
        }
    }
}

fn key(i: u32) -> ProcessKey {
    ProcessKey {
        domain: DomainId(1),
        tgid: Tgid(i),
        generation: Generation(1),
    }
}

fn bench_inline(name: &str, n: usize) {
    let mut map: HashMap<ProcessKey, NodeInline> = HashMap::with_capacity(n);
    for i in 0..n {
        map.insert(
            key(i as u32),
            NodeInline::new(key(i as u32), "bench-1234", "/usr/bin/bench --opt", "root"),
        );
    }
    // Hot scan: sum live_tasks over all nodes.
    let (ns, p50, p99, _) = common::time_chunks(10, 100, || {
        let mut sum = 0usize;
        for node in map.values() {
            sum += node.live_tasks;
        }
        std::hint::black_box(sum);
    });
    // Random lookup.
    let (ns_lu, p50_lu, p99_lu, _) = common::time_chunks(10, 100, || {
        let mut sum = 0usize;
        for i in (0..n).step_by(7) {
            sum += map
                .get(&key(i as u32))
                .map(|x| x.image_epoch as usize)
                .unwrap_or(0);
        }
        std::hint::black_box(sum);
    });
    // Churn: remove every 4th, reinsert.
    let (ns_rm, _, _, _) = common::time_chunks(10, 100, || {
        for i in (0..n).step_by(4) {
            map.remove(&key(i as u32));
        }
        for i in (0..n).step_by(4) {
            map.insert(
                key(i as u32),
                NodeInline::new(key(i as u32), "bench-1234", "/usr/bin/bench --opt", "root"),
            );
        }
    });
    let bytes = BYTES.load(Ordering::Relaxed);
    println!(
        "{name}\t{n}\t{ns:.2}\t{p50:.2}\t{p99:.2}\t{ns_lu:.2}\t{p50_lu:.2}\t{p99_lu:.2}\t{ns_rm:.2}\t0\t{bytes}\t{}",
        common::vm_hwm_kb()
    );
}

fn bench_arena(name: &str, n: usize) {
    let mut arena: Arena<(NodeCore, Option<Box<Metadata>>)> = Arena::with_capacity(n);
    for i in 0..n {
        let k = key(i as u32);
        let node = NodeCore {
            key: k,
            tgid: k.tgid,
            provisional: false,
            image_epoch: 0,
            live: true,
            live_tasks: 1,
        };
        let meta = Box::new(Metadata {
            comm: "bench-1234".into(),
            cmd: "/usr/bin/bench --opt".into(),
            user: "root".into(),
        });
        arena.insert(k, (node, Some(meta)));
    }
    let (ns, p50, p99, _) = common::time_chunks(10, 100, || {
        let mut sum = 0usize;
        for (node, _) in arena.slots.iter().flatten() {
            sum += node.live_tasks;
        }
        std::hint::black_box(sum);
    });
    let (ns_lu, p50_lu, p99_lu, _) = common::time_chunks(10, 100, || {
        let mut sum = 0usize;
        for i in (0..n).step_by(7) {
            sum += arena
                .get(&key(i as u32))
                .map(|(x, _)| x.image_epoch as usize)
                .unwrap_or(0);
        }
        std::hint::black_box(sum);
    });
    let (ns_rm, _, _, _) = common::time_chunks(10, 100, || {
        for i in (0..n).step_by(4) {
            arena.remove(&key(i as u32));
        }
        for i in (0..n).step_by(4) {
            let k = key(i as u32);
            let node = NodeCore {
                key: k,
                tgid: k.tgid,
                provisional: false,
                image_epoch: 0,
                live: true,
                live_tasks: 1,
            };
            let meta = Box::new(Metadata {
                comm: "bench-1234".into(),
                cmd: "/usr/bin/bench --opt".into(),
                user: "root".into(),
            });
            arena.insert(k, (node, Some(meta)));
        }
    });
    let bytes = BYTES.load(Ordering::Relaxed);
    println!(
        "{name}\t{n}\t{ns:.2}\t{p50:.2}\t{p99:.2}\t{ns_lu:.2}\t{p50_lu:.2}\t{p99_lu:.2}\t{ns_rm:.2}\t0\t{bytes}\t{}",
        common::vm_hwm_kb()
    );
}

fn main() {
    for &n in &[1_000usize, 10_000, 100_000] {
        bench_inline("node_inline", n);
        bench_arena("node_arena_split", n);
    }
}
