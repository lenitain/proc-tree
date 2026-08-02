//! RUN-15 lock benchmark (K-05): std RwLock vs parking_lot on the shared
//! wrapper pattern with 1/4/16 readers. Output: TSV
//! `name\treaders\twriter_ops\treader_ops\twall_s`.

mod common;

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};
use std::time::Duration;

use proc_tree::{ProcessTracker, TrackerConfig};

fn tracker() -> ProcessTracker {
    ProcessTracker::new(TrackerConfig::default())
}

/// Guard-bound read guard (mirrors `SharedProcessTracker::TrackerRead`):
/// the Arc never escapes the lock, so the writer's `Arc::get_mut` is free.
struct StdGuard<'a> {
    _g: std::sync::RwLockReadGuard<'a, Arc<ProcessTracker>>,
}

impl std::ops::Deref for StdGuard<'_> {
    type Target = ProcessTracker;
    fn deref(&self) -> &ProcessTracker {
        &self._g
    }
}

/// The std-RwLock shared wrapper (mirrors `SharedProcessTracker`).
struct StdShared {
    inner: RwLock<Arc<ProcessTracker>>,
}

impl StdShared {
    fn read(&self) -> StdGuard<'_> {
        StdGuard {
            _g: self.inner.read().expect("lock"),
        }
    }
    fn write(&self, f: impl FnOnce(&mut ProcessTracker)) {
        let mut guard = self.inner.write().expect("lock");
        f(Arc::get_mut(&mut guard).expect("exclusive"));
    }
}

struct PlGuard<'a> {
    _g: parking_lot::RwLockReadGuard<'a, Arc<ProcessTracker>>,
}

impl std::ops::Deref for PlGuard<'_> {
    type Target = ProcessTracker;
    fn deref(&self) -> &ProcessTracker {
        &self._g
    }
}

/// The parking_lot wrapper (same surface).
struct PlShared {
    inner: parking_lot::RwLock<Arc<ProcessTracker>>,
}

impl PlShared {
    fn read(&self) -> PlGuard<'_> {
        PlGuard {
            _g: self.inner.read(),
        }
    }
    fn write(&self, f: impl FnOnce(&mut ProcessTracker)) {
        let mut guard = self.inner.write();
        f(Arc::get_mut(&mut guard).expect("exclusive"));
    }
}

/// Mixed workload: one writer mutating a small pool, `readers` readers
/// doing current-lookups. Fixed wall clock.
fn run<W, R>(writer: W, reader: R, readers: usize, dur: Duration) -> (u64, u64)
where
    W: Send + Sync + Fn(u32) + 'static,
    R: Send + Sync + Fn(u32) -> bool + 'static,
{
    let stop = Arc::new(AtomicBool::new(false));
    let writes = Arc::new(AtomicU64::new(0));
    let reads = Arc::new(AtomicU64::new(0));

    let w_stop = Arc::clone(&stop);
    let w_count = Arc::clone(&writes);
    let writer_handle = std::thread::spawn(move || {
        let mut i = 0u32;
        while !w_stop.load(Ordering::Relaxed) {
            writer(i % 64);
            i = i.wrapping_add(1);
            w_count.fetch_add(1, Ordering::Relaxed);
        }
    });

    let reader = Arc::new(reader);
    let mut handles = Vec::new();
    for _ in 0..readers {
        let r_stop = Arc::clone(&stop);
        let r_count = Arc::clone(&reads);
        let reader = Arc::clone(&reader);
        handles.push(std::thread::spawn(move || {
            let mut i = 0u32;
            while !r_stop.load(Ordering::Relaxed) {
                let _ = reader(i % 64);
                i = i.wrapping_add(1);
                r_count.fetch_add(1, Ordering::Relaxed);
            }
        }));
    }

    std::thread::sleep(dur);
    stop.store(true, Ordering::Relaxed);
    writer_handle.join().expect("writer");
    for h in handles {
        h.join().expect("reader");
    }
    (
        writes.load(Ordering::Relaxed),
        reads.load(Ordering::Relaxed),
    )
}

fn main() {
    let build_std = || {
        let s = StdShared {
            inner: RwLock::new(Arc::new(tracker())),
        };
        let w = Arc::new(s);
        let r = Arc::clone(&w);
        let writer = move |pid: u32| {
            w.write(|t| {
                let key = proc_tree::ProcessKey {
                    domain: proc_tree::DomainId(1),
                    tgid: proc_tree::Tgid(pid),
                    generation: proc_tree::Generation(1),
                };
                let _ = t.get(key);
            })
        };
        let reader = move |pid: u32| r.read().current(proc_tree::Tgid(pid)).is_some();
        (writer, reader)
    };
    let build_pl = || {
        let s = PlShared {
            inner: parking_lot::RwLock::new(Arc::new(tracker())),
        };
        let w = Arc::new(s);
        let r = Arc::clone(&w);
        let writer = move |pid: u32| {
            w.write(|t| {
                let key = proc_tree::ProcessKey {
                    domain: proc_tree::DomainId(1),
                    tgid: proc_tree::Tgid(pid),
                    generation: proc_tree::Generation(1),
                };
                let _ = t.get(key);
            })
        };
        let reader = move |pid: u32| r.read().current(proc_tree::Tgid(pid)).is_some();
        (writer, reader)
    };

    for &readers in &[1usize, 4, 16] {
        let (std_w, std_r) = build_std();
        let (w1, r1) = run(std_w, std_r, readers, Duration::from_secs(2));
        println!("lock_std\t{readers}\t{w1}\t{r1}\t2.000");
        let (pl_w, pl_r) = build_pl();
        let (w2, r2) = run(pl_w, pl_r, readers, Duration::from_secs(2));
        println!("lock_parking_lot\t{readers}\t{w2}\t{r2}\t2.000");
    }
}
