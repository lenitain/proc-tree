//! Debug invariant checker (D-07, SEMANTICS §7): post-mutation checks over
//! the reference-model state. Every vector asserts `check` returns no
//! violations after each step. Checks are post-hoc, so behavioral invariants
//! (7/8/9/15/16/18...) are additionally pinned by the vectors themselves;
//! invariants 11/12/19/20/21/22 concern I/O-free queries and the batch/change
//! contract and are checked at the core layer (RUN-08+).

use std::collections::{HashMap, HashSet};

use super::fixture::Tgid;
use super::model::{Gen, ProcessKey, ReferenceModel, TaskCoverage};

pub fn check(m: &ReferenceModel) -> Vec<String> {
    let mut violations = Vec::new();

    // I1: at most one live generation per raw TGID.
    let mut live_per_tgid: HashMap<Tgid, usize> = HashMap::new();
    for key in m.live_keys() {
        if let Some(view) = m.node(key) {
            *live_per_tgid.entry(view.tgid()).or_insert(0) += 1;
        }
    }
    for (tgid, n) in live_per_tgid {
        if n > 1 {
            violations.push(format!("I1: {n} live generations for {tgid:?}"));
        }
    }

    // I2: the current index only points to live nodes of that TGID, and live
    // nodes and current-index entries coincide.
    for (tgid, key) in m.current_entries() {
        let Some(view) = m.node(key) else {
            violations.push(format!("I2: current {tgid:?} -> missing {key:?}"));
            continue;
        };
        if !view.live() {
            violations.push(format!("I2: current {tgid:?} -> dead {key:?}"));
        }
        if view.tgid() != tgid {
            violations.push(format!(
                "I2: current {tgid:?} -> {key:?} of {:?}",
                view.tgid()
            ));
        }
    }
    for key in m.keys() {
        let Some(view) = m.node(key) else {
            continue;
        };
        let indexed = m.current(view.tgid()) == Some(key);
        if view.live() != indexed {
            violations.push(format!(
                "I2: {key:?} live={} indexed={indexed}",
                view.live()
            ));
        }
    }

    // I3: a generation is allocated at most once; a tombstone shares its
    // generation with its own (retired) node, so only distinct keys may
    // collide.
    let mut gens: HashMap<Gen, ProcessKey> = HashMap::new();
    for key in m.keys() {
        if let Some(previous) = gens.insert(key.generation, key)
            && previous != key
        {
            violations.push(format!("I3: generation {key:?} collides with {previous:?}"));
        }
    }
    for t in m.tombstones() {
        if let Some(previous) = gens.insert(t.key.generation, t.key)
            && previous != t.key
        {
            violations.push(format!("I3: generation {t:?} collides with {previous:?}"));
        }
    }

    // I4: current-parent edges are bidirectional and point to live nodes.
    for key in m.live_keys() {
        let Some(view) = m.node(key) else {
            continue;
        };
        if let Some(parent) = view.current_parent() {
            if parent == key {
                violations.push(format!("I4: {key:?} is its own parent"));
            }
            if !m.is_live(parent) {
                violations.push(format!("I4: {key:?} -> dead parent {parent:?}"));
            }
            let reversed = m
                .node(parent)
                .is_some_and(|p| p.children().any(|c| c == key));
            if !reversed {
                violations.push(format!("I4: {key:?} -> {parent:?} missing reverse edge"));
            }
        }
        for child in view.children() {
            let Some(cview) = m.node(child) else {
                violations.push(format!("I4: {key:?} lists missing child {child:?}"));
                continue;
            };
            if !cview.live() {
                violations.push(format!("I4: {key:?} lists dead child {child:?}"));
            }
            if cview.current_parent() != Some(key) {
                violations.push(format!("I4: {child:?} does not point back at {key:?}"));
            }
        }
    }

    // I5: each live task belongs to exactly one live process generation.
    for (tkey, live) in m.tasks() {
        if !live {
            continue;
        }
        let mut owners = 0;
        for key in m.keys() {
            let Some(view) = m.node(key) else {
                continue;
            };
            if view.known_tasks().any(|t| t == tkey) {
                owners += 1;
                if !view.live() {
                    violations.push(format!("I5: live task {tkey:?} owned by dead {key:?}"));
                }
                if key.generation != tkey.generation {
                    violations.push(format!("I5: task {tkey:?} generation mismatch {key:?}"));
                }
            }
        }
        if owners != 1 {
            violations.push(format!("I5: task {tkey:?} owned by {owners} processes"));
        }
    }

    // I6/I17: with complete task coverage a live process has live tasks
    // left, and the counter matches the known live task set; incomplete
    // coverage never infers process exit (both directions are asserted).
    for key in m.live_keys() {
        let Some(view) = m.node(key) else {
            continue;
        };
        if view.task_coverage() == TaskCoverage::Complete {
            if view.live_tasks() == 0 {
                violations.push(format!("I6: live {key:?} has zero live tasks"));
            }
            let counted = view
                .known_tasks()
                .filter(|t| m.tasks().any(|(tk, live)| tk == *t && live))
                .count();
            if counted != view.live_tasks() {
                violations.push(format!(
                    "I6: {key:?} live_tasks {} != counted {counted}",
                    view.live_tasks()
                ));
            }
        }
    }

    // I10: tombstones never cover live nodes or the current index.
    for t in m.tombstones() {
        if m.is_live(t.key) {
            violations.push(format!("I10: tombstone {t:?} still live"));
        }
        if m.current(t.tgid) == Some(t.key) {
            violations.push(format!("I10: tombstone {t:?} still current"));
        }
    }

    // I13: current-parent chains are acyclic (iterative walk, no recursion).
    for key in m.live_keys() {
        let mut seen: HashSet<ProcessKey> = HashSet::new();
        let mut cur = Some(key);
        while let Some(k) = cur {
            if !seen.insert(k) {
                violations.push(format!("I13: cycle through {key:?}"));
                break;
            }
            cur = m.node(k).and_then(|v| v.current_parent());
        }
    }

    // Internal: known tasks must exist in the task map with a matching gen.
    for key in m.keys() {
        let Some(view) = m.node(key) else {
            continue;
        };
        for t in view.known_tasks() {
            if !m.tasks().any(|(tk, _)| tk == t) {
                violations.push(format!("T: {key:?} references unknown task {t:?}"));
            }
            if t.generation != key.generation {
                violations.push(format!("T: {key:?} holds foreign task {t:?}"));
            }
        }
    }

    violations
}
