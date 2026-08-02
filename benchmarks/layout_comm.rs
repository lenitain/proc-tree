//! RUN-09 layout spike: comm bytes representation (ADR-004 sub-decision).
//!
//! String (24B header + heap) vs Box<str> vs inline SmallString<[u8; 15]>:
//! store/retrieve the 15-char kernel comm limit; bytes per value and
//! hot-path cost.

mod common;

use std::sync::atomic::{AtomicUsize, Ordering};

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

/// Read one 15-char comm out of the stored value.
fn bench_comm(name: &str, n: usize) {
    // Build: n distinct 15-char comms.
    let comms: Vec<String> = (0..n)
        .map(|i| format!("bench-{:0>8}", i % 10_000_000))
        .collect();

    // String.
    let mut strings: Vec<String> = Vec::with_capacity(n);
    ALLOCS.store(0, Ordering::Relaxed);
    BYTES.store(0, Ordering::Relaxed);
    for c in &comms {
        strings.push(c.clone());
    }
    let (s_allocs, s_bytes) = (
        ALLOCS.load(Ordering::Relaxed),
        BYTES.load(Ordering::Relaxed),
    );
    let (ns, p50, p99, _) = common::time_chunks(10, 100, || {
        let mut sum = 0usize;
        for s in &strings {
            sum += s.len();
        }
        std::hint::black_box(sum);
    });
    println!(
        "{name}_string\t{n}\t{ns:.2}\t{p50:.2}\t{p99:.2}\t{s_allocs}\t{s_bytes}\t{}\t{}",
        s_bytes / n,
        common::vm_hwm_kb()
    );

    // Box<str>.
    let mut boxed: Vec<Box<str>> = Vec::with_capacity(n);
    ALLOCS.store(0, Ordering::Relaxed);
    BYTES.store(0, Ordering::Relaxed);
    for c in &comms {
        boxed.push(c.as_str().into());
    }
    let (b_allocs, b_bytes) = (
        ALLOCS.load(Ordering::Relaxed),
        BYTES.load(Ordering::Relaxed),
    );
    let (ns, p50, p99, _) = common::time_chunks(10, 100, || {
        let mut sum = 0usize;
        for s in &boxed {
            sum += s.len();
        }
        std::hint::black_box(sum);
    });
    println!(
        "{name}_boxstr\t{n}\t{ns:.2}\t{p50:.2}\t{p99:.2}\t{b_allocs}\t{b_bytes}\t{}\t{}",
        b_bytes / n,
        common::vm_hwm_kb()
    );

    // Inline comm: kernel truncates comm to 15 chars, so a fixed 15-byte
    // buffer + 1 len byte is the honest inline candidate (16 B total).
    #[derive(Clone)]
    #[allow(dead_code)] // payload stand-in; the bench measures footprint
    struct Comm {
        buf: [u8; 15],
        len: u8,
    }
    impl Comm {
        fn from_str(s: &str) -> Self {
            let mut buf = [0u8; 15];
            let bytes = s.as_bytes();
            let len = bytes.len().min(15);
            buf[..len].copy_from_slice(&bytes[..len]);
            Self {
                buf,
                len: len as u8,
            }
        }
        fn len(&self) -> usize {
            self.len as usize
        }
    }
    let mut small: Vec<Comm> = Vec::with_capacity(n);
    ALLOCS.store(0, Ordering::Relaxed);
    BYTES.store(0, Ordering::Relaxed);
    for c in &comms {
        small.push(Comm::from_str(c));
    }
    let (m_allocs, m_bytes) = (
        ALLOCS.load(Ordering::Relaxed),
        BYTES.load(Ordering::Relaxed),
    );
    let (ns, p50, p99, _) = common::time_chunks(10, 100, || {
        let mut sum = 0usize;
        for s in &small {
            sum += s.len();
        }
        std::hint::black_box(sum);
    });
    println!(
        "{name}_smallstring\t{n}\t{ns:.2}\t{p50:.2}\t{p99:.2}\t{m_allocs}\t{m_bytes}\t{}\t{}",
        m_bytes / n,
        common::vm_hwm_kb()
    );
}

fn main() {
    for &n in &[1_000usize, 10_000, 100_000] {
        bench_comm("comm", n);
    }
}
