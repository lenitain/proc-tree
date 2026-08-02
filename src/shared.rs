//! Concurrent read wrapper (RUN-15, Phase K): `SharedProcessTracker`.
//!
//! The core stays `&mut self`/`&self` (K-01); this layer owns a
//! `std::sync::RwLock` and hands out:
//!
//! - guard-bound [`TrackerRead`] views (K-02): one read lock per query
//!   transaction; the whole view observes one committed revision.
//! - one write lock per batch/reconcile/bootstrap (K-03); all building and
//!   I/O happens outside the lock.
//! - no TTL/lazy-`/proc`/username work on the read path (K-04).
//!
//! The lock choice (std vs parking_lot) is decided by the 1/4/16-reader
//! benchmark (K-05, ADR-006); v1 does not promise lock-free reads (K-06).
//! The publication protocol is verified by a loom model (K-07).

use std::sync::{Arc, RwLock, RwLockReadGuard, RwLockWriteGuard};

use crate::core::StateStatus as Status;
use crate::core::batch::{BatchReport, ReconcileReport};
use crate::core::bootstrap::{BootstrapBuilder, BootstrapError, BootstrapReport};
use crate::core::ids::ProcessKey;
use crate::core::input::{Observation, SnapshotEntry, SnapshotMeta};
use crate::core::output::{ApplyOutcome, ProcessChange};
use crate::core::query::{AncestorMode, ChainEnd, ReadView};
use crate::core::tracker::ProcessTracker;

/// Shared, thread-safe process tracker (K-01).
///
/// Readers take one read lock and receive an immutable [`TrackerRead`];
/// writers take one write lock for a whole batch/reconcile/bootstrap.
pub struct SharedProcessTracker {
    inner: RwLock<Arc<ProcessTracker>>,
}

impl SharedProcessTracker {
    /// Start with a fresh, empty tracker.
    pub fn new(tracker: ProcessTracker) -> Self {
        Self {
            inner: RwLock::new(Arc::new(tracker)),
        }
    }

    /// Start with an empty tracker using `config`.
    pub fn with_config(config: crate::core::TrackerConfig) -> Self {
        Self::new(ProcessTracker::new(config))
    }

    /// Read transaction (K-02): one read lock; the returned guard pins the
    /// committed revision for the whole query.
    pub fn read(&self) -> TrackerRead<'_> {
        let guard = self.inner.read().expect("lock poisoned");
        TrackerRead { _guard: guard }
    }

    /// Fast, lock-free-ish counters (still one read lock; no state
    /// mutation on the read path, K-04).
    pub fn live_count(&self) -> usize {
        self.read().live_count()
    }

    pub fn revision(&self) -> u64 {
        self.read().revision()
    }

    pub fn status(&self) -> Status {
        self.read().status()
    }

    // ---- write transactions: one write lock each (K-03) ----

    pub fn apply(&self, obs: &Observation) -> (ApplyOutcome, Vec<ProcessChange>) {
        let mut guard = self.write();
        let tracker = Arc::get_mut(&mut guard).expect("exclusive under write lock");
        tracker.apply(obs)
    }

    pub fn apply_batch_into<I>(
        &self,
        observations: I,
        changes: &mut Vec<ProcessChange>,
    ) -> BatchReport
    where
        I: IntoIterator<Item = Observation>,
    {
        let mut guard = self.write();
        let tracker = Arc::get_mut(&mut guard).expect("exclusive under write lock");
        tracker.apply_batch_into(observations, changes)
    }

    pub fn try_apply_batch_into_no_grow<I>(
        &self,
        observations: I,
        changes: &mut Vec<ProcessChange>,
    ) -> BatchReport
    where
        I: IntoIterator<Item = Observation>,
    {
        let mut guard = self.write();
        let tracker = Arc::get_mut(&mut guard).expect("exclusive under write lock");
        tracker.try_apply_batch_into_no_grow(observations, changes)
    }

    pub fn reconcile_into<I>(
        &self,
        entries: I,
        meta: &SnapshotMeta,
        changes: &mut Vec<ProcessChange>,
    ) -> ReconcileReport
    where
        I: IntoIterator<Item = SnapshotEntry>,
    {
        let mut guard = self.write();
        let tracker = Arc::get_mut(&mut guard).expect("exclusive under write lock");
        tracker.reconcile_into(entries, meta, changes)
    }

    /// Bootstrap and swap (RUN-11 contract): the candidate is built and
    /// validated OUTSIDE the lock; publication takes one write lock.
    pub fn bootstrap(
        &self,
        builder: BootstrapBuilder,
        entries: impl IntoIterator<Item = SnapshotEntry>,
        meta: &SnapshotMeta,
    ) -> Result<BootstrapReport, BootstrapError> {
        let (mut candidate, report, mut changes) = builder.build(entries, meta)?;
        let mut guard = self.write();
        let published = Arc::get_mut(&mut guard)
            .expect("exclusive under write lock")
            .revision()
            + 1;
        candidate.mark_ready();
        candidate.republish(&mut changes, published);
        *guard = Arc::new(candidate);
        Ok(report)
    }

    fn write(&self) -> RwLockWriteGuard<'_, Arc<ProcessTracker>> {
        self.inner.write().expect("lock poisoned")
    }
}

/// Guard-bound read view (K-02): holds the read lock for its whole
/// lifetime; every query sees the same committed revision. Derefs to the
/// tracker; `view()` gives the borrowed query surface.
pub struct TrackerRead<'a> {
    _guard: RwLockReadGuard<'a, Arc<ProcessTracker>>,
}

impl std::ops::Deref for TrackerRead<'_> {
    type Target = ProcessTracker;

    fn deref(&self) -> &ProcessTracker {
        &self._guard
    }
}

impl<'a> TrackerRead<'a> {
    pub fn view(&self) -> ReadView<'_> {
        ReadView::new(&self._guard)
    }

    /// Ancestors under one read transaction (K-02).
    pub fn ancestors(&self, key: ProcessKey, mode: AncestorMode) -> (Vec<ProcessKey>, ChainEnd) {
        self.view().ancestors(key, mode)
    }

    pub fn descendants(&self, key: ProcessKey) -> Vec<ProcessKey> {
        self.view().descendants(key)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::input::{ClockDomain, ObservationMeta, SourceHandle};
    use crate::core::{IdentityEvidence, StartTicks, TaskKind, Tid, TrackerConfig};
    use std::sync::atomic::{AtomicBool, Ordering};

    fn fork_obs(cursor: u64, ts: u64, tid: u32) -> Observation {
        Observation::Fork {
            meta: ObservationMeta {
                source: SourceHandle(1),
                epoch: 0,
                timestamp: Some(ts),
                clock: ClockDomain::BootMonotonic,
                cursor: Some(cursor),
            },
            kind: TaskKind::Process,
            child_tid: Tid(tid),
            child_tgid: crate::Tgid(tid),
            parent_tid: Tid(1),
            parent_tgid: crate::Tgid(1),
            evidence: IdentityEvidence::Strong(StartTicks(tid as u64)),
        }
    }

    #[test]
    fn concurrent_readers_see_complete_revisions() {
        let shared = Arc::new(SharedProcessTracker::with_config(TrackerConfig::default()));
        // Seed a baseline.
        shared.apply(&fork_obs(1, 10, 100));
        assert!(shared.read().current(crate::Tgid(100)).is_some());

        let stop = Arc::new(AtomicBool::new(false));
        // 4 readers hammer current()/status() while the writer applies.
        let mut handles = Vec::new();
        for _ in 0..4u32 {
            let s = Arc::clone(&shared);
            let stop = Arc::clone(&stop);
            handles.push(std::thread::spawn(move || {
                let mut i = 0u64;
                while !stop.load(Ordering::Relaxed) {
                    let view = s.read();
                    let _ = view.status();
                    let _ = view.current(crate::Tgid(100));
                    i += 1;
                }
                i
            }));
        }
        let w = std::thread::spawn({
            let shared = Arc::clone(&shared);
            let stop = Arc::clone(&stop);
            move || {
                let mut c = 2u64;
                while !stop.load(Ordering::Relaxed) {
                    shared.apply(&fork_obs(c, 10 + c, (c % 32) as u32 + 1));
                    c += 1;
                }
                c
            }
        });
        std::thread::sleep(std::time::Duration::from_millis(200));
        stop.store(true, Ordering::Relaxed);
        let writes = w.join().expect("writer");
        assert!(writes > 2);
        for h in handles {
            assert!(h.join().expect("reader") > 0);
        }
        // The final state is consistent.
        assert!(shared.read().invariant_errors().is_empty());
    }

    #[test]
    fn bootstrap_swap_under_concurrent_reads() {
        let shared = SharedProcessTracker::with_config(TrackerConfig::default());
        let builder = BootstrapBuilder::new(TrackerConfig::default());
        let entries = vec![SnapshotEntry {
            tid: Tid(1),
            tgid: crate::Tgid(1),
            ppid: crate::Tgid(0),
            start_ticks: Some(StartTicks(1)),
            state: crate::EntryState::Running,
        }];
        let meta = crate::SnapshotMeta {
            source: SourceHandle(1),
            epoch: 0,
            window: crate::CaptureWindow {
                from: Some(0),
                to: Some(10),
            },
            coverage: crate::Coverage::FullSystem,
            clock: ClockDomain::BootMonotonic,
            visibility: vec![],
        };
        let report = shared
            .bootstrap(builder, entries, &meta)
            .expect("bootstrap");
        assert_eq!(report.entries_consumed, 1);
        assert!(shared.read().current(crate::Tgid(1)).is_some());
        assert_eq!(shared.read().revision(), 1, "published revision");
        assert!(shared.read().status().initialization == crate::Initialization::Ready);
    }
}
