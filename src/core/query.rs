//! Borrowed query surface (RUN-13, Phase H): the `ReadView` reads one
//! committed revision with no I/O, no mutation and no `/proc` fallback
//! (invariant 11). Iterators borrow nodes; deep walks use caller-reused
//! scratch or explicit stacks; termination reasons are typed (H-05).
//!
//! The tracker owns no strings in v1, so `get`/`children`/`ancestors`
//! cannot clone metadata (H-01/H-10); `OwnedProcess` is the explicit
//! export path.

use crate::core::history::HistoryLookup;
use crate::core::ids::{ProcessKey, TaskKey, Tgid};
use crate::core::status::{EdgeProvenance, StateStatus, TaskCoverage};
use crate::core::tracker::{ProcessTracker, ProcessView};

/// Which edge the ancestor walk follows (H-04): the mutable current parent
/// or the immutable creation lineage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AncestorMode {
    CurrentParent,
    CreationLineage,
}

/// Why an ancestor/lineage walk terminated (H-05).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ChainEnd {
    /// The scope root (the source explicitly claimed ppid 0).
    Root,
    /// The parent generation is unknown (unresolved edge).
    Missing,
    /// The walk revisited a generation (corrupt/raced topology; defensive —
    /// invariant 13 rejects cycle edges).
    Cycle,
    /// Lineage walk: the creation parent's history was pruned.
    HistoryEvicted,
    /// Lineage walk: the creation parent is a retired generation.
    Stale,
    /// Reserved for multi-domain v1+; never produced in v1.
    OutsideDomain,
}

/// Caller-reused descendants scratch (H-06/H-07): steady-state `descendants`
/// walks allocate nothing beyond this.
#[derive(Default)]
pub struct DescendantsScratch {
    queue: Vec<ProcessKey>,
    visited: std::collections::HashSet<ProcessKey, foldhash::fast::FixedState>,
}

/// Result of a bounded descendants walk (H-06/H-07).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DescendantsReport {
    pub visited: usize,
    /// True when the walk hit the node-count cap and stopped early.
    pub truncated: bool,
}

/// Explicit owned export of a process generation (H-10): no strings exist
/// in v1, so this copies only numeric/edge state.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OwnedProcess {
    pub key: ProcessKey,
    pub tgid: Tgid,
    pub image_epoch: u32,
    pub provisional: bool,
    pub start_ticks: Option<u64>,
    pub born_ts: u64,
    pub lineage_parent: Option<ProcessKey>,
    pub current_parent: Option<ProcessKey>,
    pub parent_provenance: Option<EdgeProvenance>,
    pub root: bool,
    pub live: bool,
    pub task_coverage: TaskCoverage,
    pub live_tasks: usize,
    pub children: Vec<ProcessKey>,
    pub known_tasks: Vec<TaskKey>,
}

/// Borrowed, revision-pinned read surface (H-01): every query on one
/// `ReadView` observes the same committed topology version.
pub struct ReadView<'a> {
    tracker: &'a ProcessTracker,
}

impl<'a> ReadView<'a> {
    pub(crate) fn new(tracker: &'a ProcessTracker) -> Self {
        Self { tracker }
    }
}

impl<'a> ReadView<'a> {
    pub fn revision(&self) -> u64 {
        self.tracker.revision()
    }

    pub fn status(&self) -> StateStatus {
        self.tracker.status()
    }

    /// Current generation of a raw TGID; raw PIDs only ever resolve to the
    /// current generation (H-02).
    pub fn current(&self, tgid: Tgid) -> Option<ProcessKey> {
        self.tracker.current(tgid)
    }

    /// Live node view by key (H-02); retired generations are queried via
    /// `history_lookup`/`history_get`.
    pub fn get(&self, key: ProcessKey) -> Option<ProcessView<'a>> {
        self.tracker.get(key)
    }

    /// Borrowed cold metadata for a live key (zero-copy).
    pub fn metadata(&self, key: ProcessKey) -> Option<&crate::core::input::ProcessMetadata> {
        self.tracker.metadata_of(key)
    }

    /// Direct children as an exact-size borrowed iterator (H-03); `None`
    /// when the key is not live. No allocation, no string copies.
    pub fn children(
        &self,
        key: ProcessKey,
    ) -> Option<impl ExactSizeIterator<Item = ProcessKey> + 'a> {
        self.tracker.children_iter(key)
    }

    /// Walk ancestors following `mode` (H-04): each visited generation is
    /// passed to `visit` in child-to-ancestor order; the returned reason
    /// explains termination (H-05). Iterative; cycle-guarded (H-07).
    pub fn walk_ancestors<F>(&self, key: ProcessKey, mode: AncestorMode, mut visit: F) -> ChainEnd
    where
        F: FnMut(ProcessKey),
    {
        let mut cur = Some(key);
        let mut visited =
            std::collections::HashSet::with_hasher(foldhash::fast::FixedState::default());
        while let Some(k) = cur {
            if !visited.insert(k) {
                return ChainEnd::Cycle;
            }
            visit(k);
            let Some(node) = self.tracker.get(k) else {
                return ChainEnd::Missing;
            };
            cur = match mode {
                AncestorMode::CurrentParent => {
                    if let Some(p) = node.current_parent() {
                        Some(p)
                    } else if node.is_root() {
                        return ChainEnd::Root;
                    } else {
                        return ChainEnd::Missing;
                    }
                }
                AncestorMode::CreationLineage => match node.lineage_parent() {
                    Some(p) => {
                        if self.tracker.get(p).is_some_and(|v| v.live()) {
                            Some(p)
                        } else if self.tracker.history_get(p).is_some() {
                            // The retired generation is the chain end; visit
                            // it so callers know where the chain broke.
                            visit(p);
                            return ChainEnd::Stale;
                        } else {
                            return ChainEnd::HistoryEvicted;
                        }
                    }
                    None => {
                        if node.is_root() {
                            return ChainEnd::Root;
                        }
                        return ChainEnd::Missing;
                    }
                },
            };
        }
        ChainEnd::Missing
    }

    /// Convenience collect of `walk_ancestors` (H-04): `(chain, end)`.
    pub fn ancestors(&self, key: ProcessKey, mode: AncestorMode) -> (Vec<ProcessKey>, ChainEnd) {
        let mut chain = Vec::new();
        let end = self.walk_ancestors(key, mode, |k| chain.push(k));
        (chain, end)
    }

    /// BFS descendants into the caller's buffer with a reused scratch
    /// (H-06): steady-state walks allocate nothing beyond the scratch. The
    /// node-count cap bounds corrupt/raced topologies (H-07). Returns
    /// visited count and whether the cap truncated the walk.
    pub fn descendants_into(
        &self,
        key: ProcessKey,
        out: &mut Vec<ProcessKey>,
        scratch: &mut DescendantsScratch,
        max_nodes: usize,
    ) -> DescendantsReport {
        let (queue, visited) = (&mut scratch.queue, &mut scratch.visited);
        queue.clear();
        visited.clear();
        queue.push(key);
        while let Some(cur) = queue.pop() {
            if visited.len() >= max_nodes {
                return DescendantsReport {
                    visited: visited.len(),
                    truncated: true,
                };
            }
            if !visited.insert(cur) {
                continue;
            }
            let Some(node) = self.tracker.get(cur) else {
                continue;
            };
            for child in node.children() {
                out.push(child);
                queue.push(child);
            }
        }
        DescendantsReport {
            visited: visited.len(),
            truncated: false,
        }
    }

    /// Convenience collect of `descendants_into` (H-06): allocates.
    pub fn descendants(&self, key: ProcessKey) -> Vec<ProcessKey> {
        let mut out = Vec::new();
        let mut scratch = DescendantsScratch::default();
        self.descendants_into(key, &mut out, &mut scratch, usize::MAX);
        out
    }

    /// Is `child` in the subtree rooted at `parent` (H-08)? Iterative walk
    /// over current-parent edges; cycle-guarded.
    pub fn descendant_of(&self, child: ProcessKey, parent: ProcessKey) -> bool {
        let mut cur = Some(child);
        let mut visited =
            std::collections::HashSet::with_hasher(foldhash::fast::FixedState::default());
        while let Some(k) = cur {
            if k == parent {
                return true;
            }
            if !visited.insert(k) {
                return false;
            }
            cur = self.tracker.get(k).and_then(|n| n.current_parent());
        }
        false
    }

    pub fn live_count(&self) -> usize {
        self.tracker.live_count()
    }

    pub fn keys(&self) -> impl Iterator<Item = ProcessKey> + '_ {
        self.tracker.keys()
    }

    pub fn live_keys(&self) -> impl Iterator<Item = ProcessKey> + '_ {
        self.tracker.live_keys()
    }

    pub fn current_entries(&self) -> impl Iterator<Item = (Tgid, ProcessKey)> + '_ {
        self.tracker.current_entries()
    }

    pub fn history_lookup(&self, tgid: Tgid) -> HistoryLookup {
        self.tracker.history_lookup(tgid)
    }

    pub fn history_lineage(&self, key: ProcessKey) -> Vec<ProcessKey> {
        self.tracker.history_lineage(key)
    }

    /// Walk the immutable creation lineage across live nodes and retained
    /// tombstones, including the starting generation. See
    /// [`ProcessTracker::lineage_chain`].
    pub fn lineage_chain(&self, key: ProcessKey) -> (Vec<ProcessKey>, ChainEnd) {
        self.tracker.lineage_chain(key)
    }

    /// Explicit owned export (H-10): numeric/edge copy, no strings in v1.
    pub fn export_owned(&self, key: ProcessKey) -> Option<OwnedProcess> {
        let view = self.tracker.get(key)?;
        Some(OwnedProcess {
            key: view.key(),
            tgid: view.tgid(),
            image_epoch: view.image_epoch(),
            provisional: view.provisional(),
            start_ticks: view.start_ticks().map(|t| t.0),
            born_ts: view.born_ts(),
            lineage_parent: view.lineage_parent(),
            current_parent: view.current_parent(),
            parent_provenance: view.provenance(),
            root: view.is_root(),
            live: view.live(),
            task_coverage: view.task_coverage(),
            live_tasks: view.live_tasks(),
            children: view.children().collect(),
            known_tasks: view.known_tasks().collect(),
        })
    }
}

impl ProcessTracker {
    /// Borrowed read surface pinned to the current committed revision.
    pub fn view(&self) -> ReadView<'_> {
        ReadView { tracker: self }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::evidence::{IdentityEvidence, StartTicks};
    use crate::core::ids::{DomainId, Generation, Tid};
    use crate::core::input::{ClockDomain, EventMeta, ExitScope, LifecycleEvent, SourceId};
    use crate::core::{HistoryPolicy, StopPolicy, TrackerConfig};

    fn tracker() -> ProcessTracker {
        ProcessTracker::new(TrackerConfig {
            domain: DomainId(1),
            history: HistoryPolicy::Count(16),
            stop: StopPolicy::Continue,
        })
    }

    fn fork(cursor: u64, ts: u64, tid: u32, parent: u32) -> LifecycleEvent {
        LifecycleEvent::Spawn {
            meta: EventMeta {
                src: SourceId(1),
                epoch: 0,
                timestamp: Some(ts),
                clock: ClockDomain::BootMonotonic,
                cursor: Some(cursor),
            },
            child_tid: Tid(tid),
            child_tgid: Tgid(tid),
            parent_tid: Tid(parent),
            parent_tgid: Tgid(parent),
            evidence: IdentityEvidence::Strong(StartTicks(tid as u64)),
        }
    }

    fn process_exit(cursor: u64, ts: u64, tid: u32) -> LifecycleEvent {
        LifecycleEvent::Exit {
            meta: EventMeta {
                src: SourceId(1),
                epoch: 0,
                timestamp: Some(ts),
                clock: ClockDomain::BootMonotonic,
                cursor: Some(cursor),
            },
            tid: Tid(tid),
            tgid: Tgid(tid),
            scope: ExitScope::Process,
        }
    }

    #[test]
    fn children_exact_size_borrowed() {
        let mut t = tracker();
        t.apply(&fork(1, 10, 1, 0));
        t.apply(&fork(2, 11, 100, 1));
        t.apply(&fork(3, 12, 200, 1));
        t.apply(&fork(4, 13, 300, 100));
        let view = t.view();
        let root = view.current(Tgid(1)).expect("root");
        let kids = view.children(root).expect("live");
        assert_eq!(kids.len(), 2, "exact size");
        assert_eq!(kids.len(), kids.size_hint().0);
        assert_eq!(kids.collect::<Vec<_>>().len(), 2);
        assert!(
            view.children(ProcessKey {
                domain: DomainId(1),
                tgid: Tgid(999),
                generation: Generation(1),
            })
            .is_none(),
            "dead key: no children iterator"
        );
    }

    #[test]
    fn ancestors_current_parent_walk() {
        let mut t = tracker();
        t.apply(&fork(1, 10, 1, 0));
        t.apply(&fork(2, 11, 100, 1));
        t.apply(&fork(3, 12, 200, 100));
        {
            let view = t.view();
            let key200 = view.current(Tgid(200)).expect("200");
            let (chain, end) = view.ancestors(key200, AncestorMode::CurrentParent);
            assert_eq!(end, ChainEnd::Root);
            assert_eq!(chain.len(), 3);
            assert_eq!(chain[0].tgid, Tgid(200));
            assert_eq!(chain[1].tgid, Tgid(100));
            assert_eq!(chain[2].tgid, Tgid(1));
            assert!(view.get(chain[2]).expect("root").is_root());
        }
        // A node whose parent was never observed ends Missing.
        t.apply(&fork(4, 13, 400, 999));
        let view = t.view();
        let key400 = view.current(Tgid(400)).expect("400");
        let (_, end2) = view.ancestors(key400, AncestorMode::CurrentParent);
        assert_eq!(end2, ChainEnd::Missing);
    }

    #[test]
    fn ancestors_lineage_walk_through_history() {
        let mut t = tracker();
        t.apply(&fork(1, 10, 1, 0));
        t.apply(&fork(2, 11, 100, 1));
        t.apply(&fork(3, 12, 200, 100));
        {
            let view = t.view();
            let key200 = view.current(Tgid(200)).expect("200");
            let (chain, end) = view.ancestors(key200, AncestorMode::CreationLineage);
            assert_eq!(end, ChainEnd::Root);
            assert_eq!(chain.len(), 3, "lineage walk mirrors the chain");
        }
        // Retire the parent: the lineage walk stops with Stale.
        t.apply(&process_exit(4, 13, 100));
        eprintln!(
            "debug: lineage of 200 = {:?}, tombstone of 100 = {:?}",
            t.view()
                .get(t.view().current(Tgid(200)).unwrap())
                .unwrap()
                .lineage_parent(),
            t.history_lookup(Tgid(100)),
        );
        {
            let view = t.view();
            let key200 = view.current(Tgid(200)).expect("200 still live");
            let (chain2, end2) = view.ancestors(key200, AncestorMode::CreationLineage);
            assert_eq!(end2, ChainEnd::Stale, "creation parent is retired");
            assert_eq!(chain2.len(), 2, "200 -> 100 (tombstoned)");
        }
        // Prune all history: the walk reports HistoryEvicted.
        t.compact_history(0);
        {
            let view = t.view();
            let key200 = view.current(Tgid(200)).expect("200 still live");
            let (_, end3) = view.ancestors(key200, AncestorMode::CreationLineage);
            assert_eq!(end3, ChainEnd::HistoryEvicted);
        }
    }

    #[test]
    fn descendants_walk_and_cap() {
        let mut t = tracker();
        t.apply(&fork(1, 10, 1, 0));
        for i in 0..10u32 {
            t.apply(&fork(2 + i as u64, 11 + i as u64, 100 + i, 1));
        }
        let view = t.view();
        let root = view.current(Tgid(1)).expect("root");
        let all = view.descendants(root);
        assert_eq!(all.len(), 10, "wide tree collected");
        // Scratch-reused walk into a caller buffer.
        let mut out = Vec::new();
        let mut scratch = DescendantsScratch::default();
        let report = view.descendants_into(root, &mut out, &mut scratch, 100);
        assert_eq!(report.visited, 11, "root + 10 children");
        assert!(!report.truncated);
        // Cap truncates.
        out.clear();
        let report2 = view.descendants_into(root, &mut out, &mut scratch, 3);
        assert!(report2.truncated);
        assert_eq!(report2.visited, 3);
    }

    #[test]
    fn descendant_of_and_owned_export() {
        let mut t = tracker();
        t.apply(&fork(1, 10, 1, 0));
        t.apply(&fork(2, 11, 100, 1));
        t.apply(&fork(3, 12, 200, 100));
        let view = t.view();
        let key1 = view.current(Tgid(1)).expect("1");
        let key200 = view.current(Tgid(200)).expect("200");
        assert!(view.descendant_of(key200, key1));
        assert!(!view.descendant_of(key1, key200));
        // Owned export mirrors the live view.
        let owned = view.export_owned(key200).expect("owned");
        assert_eq!(owned.key, key200);
        assert_eq!(owned.tgid, Tgid(200));
        let key100 = view.current(Tgid(100)).expect("100");
        assert_eq!(owned.lineage_parent, Some(key100));
        assert_eq!(owned.children.len(), 0);
        assert!(owned.live);
    }

    #[test]
    fn root_marking_from_ppid_zero() {
        let mut t = tracker();
        t.apply(&fork(1, 10, 1, 0));
        t.apply(&fork(2, 11, 100, 1));
        let view = t.view();
        let key1 = view.current(Tgid(1)).expect("1");
        let key100 = view.current(Tgid(100)).expect("100");
        assert!(view.get(key1).expect("root").is_root(), "ppid 0 -> root");
        assert!(!view.get(key100).expect("child").is_root());
    }
}
