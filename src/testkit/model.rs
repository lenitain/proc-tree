//! Deterministic reference model: slow but semantically exact implementation
//! of SEMANTICS.md. The real core (RUN-06+) must diff-test against this model.
//! Host-independent: no `/proc`, no wall clock, no sleep.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};

use super::fixture::{DomainId, Evidence, Tgid, Tid};

// ---- identity (SEM-04/05) ----

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Gen(pub u64);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct ProcessKey {
    pub domain: DomainId,
    pub tgid: Tgid,
    pub generation: Gen,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct TaskKey {
    pub domain: DomainId,
    pub tid: Tid,
    pub generation: Gen,
}

// ---- source-neutral input (C-03) ----

#[derive(Debug, Clone)]
pub enum Observation {
    Fork {
        id: u64,
        source: u32,
        seq: u64,
        ts: u64,
        child_tid: Tid,
        child_tgid: Tgid,
        parent_tid: Tid,
        parent_tgid: Tgid,
        evidence: Evidence,
    },
    Exec {
        id: u64,
        source: u32,
        seq: u64,
        ts: u64,
        tid: Tid,
        tgid: Tgid,
    },
    TaskExit {
        id: u64,
        source: u32,
        seq: u64,
        ts: u64,
        tid: Tid,
        tgid: Tgid,
    },
    ProcessExit {
        id: u64,
        source: u32,
        seq: u64,
        ts: u64,
        tid: Tid,
        tgid: Tgid,
    },
    ParentObserved {
        id: u64,
        source: u32,
        seq: u64,
        ts: u64,
        tgid: Tgid,
        ppid: Tgid,
    },
}

#[derive(Debug, Clone)]
pub struct SnapshotEntry {
    pub tid: Tid,
    pub tgid: Tgid,
    pub ppid: Tgid,
    pub start_ticks: Option<u64>,
    pub zombie: bool,
}

#[derive(Debug, Clone)]
pub struct Snapshot {
    pub entries: Vec<SnapshotEntry>,
    pub complete: bool,
    pub window: (u64, u64),
}

// ---- outcomes (C-06A, §11) ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ApplyOutcome {
    Applied,
    Duplicate,
    IgnoredStale,
    Ambiguous(&'static str),
    Rejected(&'static str),
}

// ---- changes (SEM-17A) ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeKind {
    ProcessAppeared,
    ProcessRetired,
    TaskAppeared,
    TaskRetired,
    ImageChanged,
    CurrentParentChanged,
    Anomaly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChangeCause {
    ObservedEvent,
    ObservedSnapshot,
    ReconcileDiff,
    Policy,
}

#[derive(Debug, Clone)]
pub struct Change {
    pub kind: ChangeKind,
    pub cause: ChangeCause,
    pub key: Option<ProcessKey>,
    pub revision: u64,
    pub ordinal: u32,
}

// ---- status (SEM-18~21) ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Continuity {
    Continuous,
    Gapped,
    PointInTime,
    Reset,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Coverage {
    Full,
    Partial,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Assurance {
    Unknown,
    PointInTime,
    Current,
    Stale,
}

#[derive(Debug, Clone, Copy)]
pub struct StateStatus {
    pub continuity: Continuity,
    pub coverage: Coverage,
    pub membership: Assurance,
    pub lineage: Assurance,
    pub anomalies: usize,
}

// ---- internal node/edge/tombstone state ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeProvenance {
    ObservedBySnapshot,
    ObservedByEvent,
    Unresolved,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskCoverage {
    Complete,
    Partial,
}

struct ProcessNode {
    key: ProcessKey,
    tgid: Tgid,
    provisional: bool,
    image_epoch: u32,
    start_ticks: Option<u64>,
    /// Timestamp of the observation that created this generation; events
    /// older than it belong to a previous generation (SEM-17, invariant 7).
    born_ts: u64,
    lineage_parent: Option<ProcessKey>,
    current_parent: Option<ProcessKey>,
    parent_provenance: Option<EdgeProvenance>,
    children: HashSet<ProcessKey>,
    live: bool,
    task_coverage: TaskCoverage,
    live_tasks: usize,
    known_tasks: HashSet<TaskKey>,
}

struct TaskNode {
    key: TaskKey,
    leader: bool,
    live: bool,
    born_ts: u64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tombstone {
    pub key: ProcessKey,
    pub tgid: Tgid,
    pub image_epoch: u32,
    pub lineage: Option<ProcessKey>,
    pub boundary: u64,
}

pub struct ReferenceModel {
    domain: DomainId,
    next_gen: u64,
    revision: u64,
    nodes: HashMap<ProcessKey, ProcessNode>,
    tasks: HashMap<TaskKey, TaskNode>,
    current: HashMap<Tgid, ProcessKey>,
    tombstones: VecDeque<Tombstone>,
    history_limit: Option<usize>,
    seen_events: HashSet<u64>,
    last_event_ts: u64,
    continuity: Continuity,
    coverage: Coverage,
    anomalies: usize,
}

impl ReferenceModel {
    pub fn new(domain: DomainId, history_limit: Option<usize>) -> Self {
        Self {
            domain,
            next_gen: 1,
            revision: 0,
            nodes: HashMap::new(),
            tasks: HashMap::new(),
            current: HashMap::new(),
            tombstones: VecDeque::new(),
            history_limit,
            seen_events: HashSet::new(),
            last_event_ts: 0,
            continuity: Continuity::Continuous,
            coverage: Coverage::Full,
            anomalies: 0,
        }
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn status(&self) -> StateStatus {
        StateStatus {
            continuity: self.continuity,
            coverage: self.coverage,
            membership: Assurance::Current,
            lineage: match self.continuity {
                Continuity::Continuous => Assurance::Current,
                Continuity::Gapped | Continuity::PointInTime => Assurance::PointInTime,
                Continuity::Reset => Assurance::Stale,
            },
            anomalies: self.anomalies,
        }
    }

    pub fn current(&self, tgid: Tgid) -> Option<ProcessKey> {
        self.current.get(&tgid).copied()
    }

    pub fn is_live(&self, key: ProcessKey) -> bool {
        self.nodes.get(&key).is_some_and(|n| n.live)
    }

    fn alloc_key(&mut self, tgid: Tgid) -> ProcessKey {
        let generation = Gen(self.next_gen);
        self.next_gen += 1;
        ProcessKey {
            domain: self.domain,
            tgid,
            generation,
        }
    }

    fn bump(&mut self) -> u64 {
        self.revision += 1;
        self.revision
    }

    fn node_mut(&mut self, key: ProcessKey) -> &mut ProcessNode {
        self.nodes.get_mut(&key).expect("node must exist")
    }

    /// Locate the task for a TID: prefer the live task, else the newest
    /// generation (deterministic; at most one live task per TID, invariant 5).
    fn task_of(&self, tid: Tid) -> Option<(TaskKey, ProcessKey)> {
        let tkey = self
            .tasks
            .values()
            .filter(|t| t.key.tid == tid)
            .max_by_key(|t| (t.live, t.key.generation.0))?;
        let pkey = self
            .nodes
            .values()
            .find(|n| n.known_tasks.contains(&tkey.key))
            .map(|n| n.key)?;
        Some((tkey.key, pkey))
    }

    fn has_retired_task(&self, tid: Tid) -> bool {
        self.tasks.values().any(|t| t.key.tid == tid && !t.live)
    }

    /// §11 decision table: the sole entry point for all outcomes.
    pub fn apply(&mut self, obs: &Observation) -> (ApplyOutcome, Vec<Change>) {
        if !self.seen_events.insert(obs.id()) {
            return (ApplyOutcome::Duplicate, Vec::new());
        }
        self.last_event_ts = self.last_event_ts.max(obs.ts());
        let base = self.bump();
        let (outcome, changes) = match obs {
            Observation::Fork {
                child_tid,
                child_tgid,
                parent_tgid,
                evidence,
                ts,
                ..
            } => self.apply_fork(*child_tid, *child_tgid, *parent_tgid, *evidence, *ts, base),
            Observation::Exec { tid, tgid, ts, .. } => self.apply_exec(*tid, *tgid, *ts, base),
            Observation::TaskExit { tid, tgid, ts, .. } => {
                self.apply_task_exit(*tid, *tgid, *ts, base)
            }
            Observation::ProcessExit { tid, tgid, ts, .. } => {
                self.apply_process_exit(*tid, *tgid, *ts, base)
            }
            Observation::ParentObserved { tgid, ppid, .. } => {
                self.apply_parent_observed(*tgid, *ppid, base)
            }
        };
        if outcome == ApplyOutcome::Applied {
            self.continuity = Continuity::Continuous;
        }
        (outcome, changes)
    }

    fn apply_fork(
        &mut self,
        child_tid: Tid,
        child_tgid: Tgid,
        parent_tgid: Tgid,
        evidence: Evidence,
        ts: u64,
        base: u64,
    ) -> (ApplyOutcome, Vec<Change>) {
        let mut changes = Vec::new();
        let is_process = child_tid.0 == child_tgid.0;
        let key = if is_process {
            match self.current.get(&child_tgid).copied() {
                None => self.alloc_key(child_tgid),
                Some(k) => {
                    let node = self.node_mut(k);
                    match (node.provisional, node.start_ticks, evidence) {
                        // Equivalent evidence already live: re-delivery (SEM-17).
                        (_, Some(ticks), Evidence::Strong(t)) if ticks == t => {
                            return (ApplyOutcome::Duplicate, Vec::new());
                        }
                        // Provisional node: upgrade evidence in place (SEM-06).
                        (true, None, Evidence::Strong(ticks)) => {
                            node.provisional = false;
                            node.start_ticks = Some(ticks);
                            return (ApplyOutcome::Applied, Vec::new());
                        }
                        // Absent evidence for an already-known generation is
                        // the same evidence content: duplicate (SEM-17).
                        (true, _, Evidence::Absent) => {
                            return (ApplyOutcome::Duplicate, Vec::new());
                        }
                        // Different start evidence: PID reuse, new generation.
                        // The old generation is inferred dead, never left live
                        // (M-10, invariant 1).
                        (false, Some(_), Evidence::Strong(_)) => {
                            let r = self.retire(k, base, 0, ChangeCause::ReconcileDiff);
                            changes.extend(r);
                            self.alloc_key(child_tgid)
                        }
                        // Nothing attributable: never guess current (SEM-05A).
                        _ => return (ApplyOutcome::Ambiguous("no_identity_evidence"), Vec::new()),
                    }
                }
            }
        } else {
            match self.current.get(&child_tgid).copied() {
                None => {
                    let k = self.alloc_key(child_tgid);
                    self.insert_process(
                        k,
                        child_tgid,
                        true,
                        None,
                        parent_tgid,
                        ts,
                        base,
                        &mut changes,
                    );
                    // A lone thread fork starts a provisional group with no
                    // leader task; the thread fork below accounts for the one
                    // live task (SEM-08).
                    self.node_mut(k).live_tasks = 0;
                    k
                }
                Some(k) => k,
            }
        };

        if is_process {
            self.insert_process(
                key,
                child_tgid,
                matches!(evidence, Evidence::Absent),
                match evidence {
                    Evidence::Strong(t) => Some(t),
                    Evidence::Absent => None,
                },
                parent_tgid,
                ts,
                base,
                &mut changes,
            );
        }

        let tkey = TaskKey {
            domain: self.domain,
            tid: child_tid,
            generation: key.generation,
        };
        if let Entry::Vacant(entry) = self.tasks.entry(tkey) {
            entry.insert(TaskNode {
                key: tkey,
                leader: is_process,
                live: true,
                born_ts: ts,
            });
            self.node_mut(key).known_tasks.insert(tkey);
            if !is_process {
                // Thread fork: one more live task in the group (SEM-08).
                self.node_mut(key).live_tasks += 1;
            }
            changes.push(Change {
                kind: ChangeKind::TaskAppeared,
                cause: ChangeCause::ObservedEvent,
                key: Some(key),
                revision: base,
                ordinal: 0,
            });
        }
        (ApplyOutcome::Applied, changes)
    }

    #[allow(clippy::too_many_arguments)] // identity + birth + parent + change plumbing
    fn insert_process(
        &mut self,
        key: ProcessKey,
        tgid: Tgid,
        provisional: bool,
        start_ticks: Option<u64>,
        parent_tgid: Tgid,
        born_ts: u64,
        base: u64,
        changes: &mut Vec<Change>,
    ) {
        self.nodes.insert(
            key,
            ProcessNode {
                key,
                tgid,
                provisional,
                image_epoch: 0,
                start_ticks,
                born_ts,
                lineage_parent: None,
                current_parent: None,
                parent_provenance: None,
                children: HashSet::new(),
                live: true,
                task_coverage: TaskCoverage::Complete,
                live_tasks: 1,
                known_tasks: HashSet::new(),
            },
        );
        self.current.insert(tgid, key);
        changes.push(Change {
            kind: ChangeKind::ProcessAppeared,
            cause: ChangeCause::ObservedEvent,
            key: Some(key),
            revision: base,
            ordinal: 0,
        });
        let extra = self.attach_parent(key, parent_tgid, base, 1, false);
        changes.extend(extra);
    }

    /// Resolve and attach the current-parent edge. Cycle input (including
    /// self-attach) is rejected and reported as an anomaly (SEM-13);
    /// unresolved parents stay `Unresolved` and never fake PID 1 (SEM-11).
    /// Provisional parents are not valid current-edge targets (SEM-06);
    /// re-affirmed edges produce no change (invariant 20).
    fn attach_parent(
        &mut self,
        key: ProcessKey,
        parent_tgid: Tgid,
        base: u64,
        ordinal: u32,
        from_snapshot: bool,
    ) -> Vec<Change> {
        let mut changes = Vec::new();
        let Some(parent) = self.current.get(&parent_tgid).copied() else {
            // Creation lineage (SEM-10) is immutable; only a first attach may
            // pin it to a tombstone.
            if self
                .nodes
                .get(&key)
                .is_some_and(|n| n.lineage_parent.is_none())
            {
                self.node_mut(key).lineage_parent = self.tombstone_of(parent_tgid);
            }
            self.node_mut(key).parent_provenance = Some(EdgeProvenance::Unresolved);
            return changes;
        };
        if self.is_descendant(parent, key) {
            // SEM-13: reject the input edge, keep the existing one and the
            // node; report the anomaly.
            self.anomalies += 1;
            changes.push(Change {
                kind: ChangeKind::Anomaly,
                cause: ChangeCause::ObservedEvent,
                key: Some(key),
                revision: base,
                ordinal,
            });
            return changes;
        }
        if self
            .nodes
            .get(&key)
            .is_some_and(|n| n.current_parent == Some(parent))
        {
            return changes;
        }
        if self.nodes.get(&parent).is_some_and(|p| p.provisional) {
            if self
                .nodes
                .get(&key)
                .is_some_and(|n| n.lineage_parent.is_none())
            {
                self.node_mut(key).lineage_parent = Some(parent);
            }
            self.node_mut(key).parent_provenance = Some(EdgeProvenance::Unresolved);
            return changes;
        }
        if let Some(old) = self.nodes.get(&key).and_then(|n| n.current_parent)
            && let Some(old_node) = self.nodes.get_mut(&old)
        {
            old_node.children.remove(&key);
        }
        self.node_mut(parent).children.insert(key);
        let node = self.node_mut(key);
        if node.lineage_parent.is_none() {
            node.lineage_parent = Some(parent);
        }
        node.current_parent = Some(parent);
        node.parent_provenance = Some(if from_snapshot {
            EdgeProvenance::ObservedBySnapshot
        } else {
            EdgeProvenance::ObservedByEvent
        });
        changes.push(Change {
            kind: ChangeKind::CurrentParentChanged,
            cause: if from_snapshot {
                ChangeCause::ObservedSnapshot
            } else {
                ChangeCause::ObservedEvent
            },
            key: Some(key),
            revision: base,
            ordinal,
        });
        changes
    }

    fn apply_exec(
        &mut self,
        tid: Tid,
        _tgid: Tgid,
        ts: u64,
        base: u64,
    ) -> (ApplyOutcome, Vec<Change>) {
        let Some((tkey, pkey)) = self.task_of(tid) else {
            return (ApplyOutcome::Ambiguous("exec_unknown_task"), Vec::new());
        };
        let Some(task) = self.tasks.get(&tkey) else {
            return (ApplyOutcome::Ambiguous("exec_unknown_task"), Vec::new());
        };
        if !task.live {
            return (ApplyOutcome::IgnoredStale, Vec::new());
        }
        // SEM-17/invariant 7: an event older than the task's birth belongs
        // to a previous generation, never the current one.
        if ts < task.born_ts {
            return if self.has_retired_task(tid) {
                (ApplyOutcome::IgnoredStale, Vec::new())
            } else {
                (ApplyOutcome::Ambiguous("stale_generation"), Vec::new())
            };
        }
        let is_leader = task.leader;
        let mut changes = Vec::new();
        if is_leader {
            if !self.nodes.contains_key(&pkey) && std::env::var("DBG_REF").is_ok() {
                eprintln!("REF BUG: exec pkey {pkey:?} missing; tkey {tkey:?}");
                eprintln!(
                    "  tasks tid=7: {:?}",
                    self.tasks
                        .values()
                        .filter(|t| t.key.tid.0 == 7)
                        .map(|t| (t.key, t.live, t.leader))
                        .collect::<Vec<_>>()
                );
            }
            self.node_mut(pkey).image_epoch += 1;
            changes.push(Change {
                kind: ChangeKind::ImageChanged,
                cause: ChangeCause::ObservedEvent,
                key: Some(pkey),
                revision: base,
                ordinal: 0,
            });
        } else {
            // de_thread (SEM-09B): this task becomes the new leader; the
            // process's current TGID migrates to its TID.
            let (new_key, mut extra) = self.migrate_leader(pkey, tid, base);
            changes.append(&mut extra);
            self.node_mut(new_key).image_epoch += 1;
            changes.push(Change {
                kind: ChangeKind::ImageChanged,
                cause: ChangeCause::ObservedEvent,
                key: Some(new_key),
                revision: base,
                ordinal: 0,
            });
        }
        (ApplyOutcome::Applied, changes)
    }

    fn migrate_leader(
        &mut self,
        pkey: ProcessKey,
        new_leader_tid: Tid,
        base: u64,
    ) -> (ProcessKey, Vec<Change>) {
        let mut changes = Vec::new();
        let new_tgid = Tgid(new_leader_tid.0);
        // TGID migration must never leave two live groups for the same raw
        // TGID (invariant 1): a different live claimant is a PID-reuse
        // conflict resolved against the freshly exec'd generation. The
        // claimant retire runs BEFORE this node leaves the map: the
        // retiring claimant's child walk may still resolve this key.
        if let Some(other) = self.current.get(&new_tgid).copied()
            && other != pkey
        {
            let mut r = self.retire(other, base, 0, ChangeCause::ReconcileDiff);
            changes.append(&mut r);
            self.anomalies += 1;
            changes.push(Change {
                kind: ChangeKind::Anomaly,
                cause: ChangeCause::ObservedEvent,
                key: Some(ProcessKey {
                    domain: self.domain,
                    tgid: new_tgid,
                    generation: self
                        .nodes
                        .get(&pkey)
                        .map(|n| n.key.generation)
                        .unwrap_or_default(),
                }),
                revision: base,
                ordinal: 0,
            });
        }
        let mut node = self.nodes.remove(&pkey).expect("live node");
        let old_tgid = node.tgid;
        node.tgid = new_tgid;
        let new_key = ProcessKey {
            domain: self.domain,
            tgid: node.tgid,
            generation: node.key.generation,
        };
        node.key = new_key;
        self.current.remove(&old_tgid);
        self.current.insert(node.tgid, new_key);
        if let Some(p) = node.current_parent
            && let Some(pn) = self.nodes.get_mut(&p)
        {
            pn.children.remove(&pkey);
            pn.children.insert(new_key);
        }
        for child in node.children.clone() {
            if let Some(cn) = self.nodes.get_mut(&child)
                && cn.current_parent == Some(pkey)
            {
                cn.current_parent = Some(new_key);
            }
        }
        let old_leader = TaskKey {
            domain: self.domain,
            tid: Tid(old_tgid.0),
            generation: pkey.generation,
        };
        if self.tasks.get(&old_leader).is_some_and(|t| t.live) {
            node.live_tasks -= 1;
        }
        self.tasks.remove(&old_leader);
        let tkey = TaskKey {
            domain: self.domain,
            tid: new_leader_tid,
            generation: pkey.generation,
        };
        if let Some(t) = self.tasks.get_mut(&tkey) {
            t.leader = true;
        }
        node.known_tasks.remove(&old_leader);
        self.nodes.insert(new_key, node);
        (new_key, changes)
    }

    fn apply_task_exit(
        &mut self,
        tid: Tid,
        _tgid: Tgid,
        ts: u64,
        base: u64,
    ) -> (ApplyOutcome, Vec<Change>) {
        let Some((tkey, pkey)) = self.task_of(tid) else {
            return (ApplyOutcome::Ambiguous("unknown_task"), Vec::new());
        };
        let Some(task) = self.tasks.get(&tkey) else {
            return (ApplyOutcome::Ambiguous("unknown_task"), Vec::new());
        };
        if !task.live {
            return (ApplyOutcome::IgnoredStale, Vec::new());
        }
        // SEM-17/invariant 7: an event older than the task's birth belongs
        // to a previous generation, never the current one.
        if ts < task.born_ts {
            return if self.has_retired_task(tid) {
                (ApplyOutcome::IgnoredStale, Vec::new())
            } else {
                (ApplyOutcome::Ambiguous("stale_generation"), Vec::new())
            };
        }
        let mut changes = Vec::new();
        self.tasks.get_mut(&tkey).expect("task").live = false;
        changes.push(Change {
            kind: ChangeKind::TaskRetired,
            cause: ChangeCause::ObservedEvent,
            key: Some(pkey),
            revision: base,
            ordinal: 0,
        });
        // SEM-09A: only complete task coverage may infer process exit.
        if self.node_mut(pkey).task_coverage == TaskCoverage::Complete {
            self.node_mut(pkey).live_tasks -= 1;
            if self.node_mut(pkey).live_tasks == 0 {
                let mut r = self.retire(pkey, base, 1, ChangeCause::ObservedEvent);
                changes.append(&mut r);
            }
        }
        (ApplyOutcome::Applied, changes)
    }

    fn apply_process_exit(
        &mut self,
        _tid: Tid,
        tgid: Tgid,
        ts: u64,
        base: u64,
    ) -> (ApplyOutcome, Vec<Change>) {
        match self.current.get(&tgid).copied() {
            Some(pkey) => {
                let Some(node) = self.nodes.get(&pkey) else {
                    return (ApplyOutcome::Ambiguous("unknown_process"), Vec::new());
                };
                // SEM-17/invariant 7: an exit event older than the
                // generation's birth is a late old-generation event.
                if ts < node.born_ts {
                    return if self.tombstones.iter().any(|t| t.tgid == tgid) {
                        (ApplyOutcome::IgnoredStale, Vec::new())
                    } else {
                        (ApplyOutcome::Ambiguous("stale_generation"), Vec::new())
                    };
                }
                let mut changes = Vec::new();
                let mut r = self.retire(pkey, base, 0, ChangeCause::ObservedEvent);
                changes.append(&mut r);
                (ApplyOutcome::Applied, changes)
            }
            None => {
                if self.tombstones.iter().any(|t| t.tgid == tgid) {
                    (ApplyOutcome::IgnoredStale, Vec::new())
                } else {
                    (ApplyOutcome::Ambiguous("unknown_process"), Vec::new())
                }
            }
        }
    }

    fn apply_parent_observed(
        &mut self,
        tgid: Tgid,
        ppid: Tgid,
        base: u64,
    ) -> (ApplyOutcome, Vec<Change>) {
        let Some(pkey) = self.current.get(&tgid).copied() else {
            return (ApplyOutcome::IgnoredStale, Vec::new());
        };
        let changes = self.attach_parent(pkey, ppid, base, 0, false);
        (ApplyOutcome::Applied, changes)
    }

    fn retire(
        &mut self,
        pkey: ProcessKey,
        base: u64,
        ordinal: u32,
        cause: ChangeCause,
    ) -> Vec<Change> {
        let mut changes = Vec::new();
        let node = self.nodes.get(&pkey).expect("live node");
        let tgid = node.tgid;
        let image_epoch = node.image_epoch;
        let lineage = node.lineage_parent;
        let mut children: Vec<ProcessKey> = node.children.iter().copied().collect();
        children.sort();
        // The generation is gone, so its tasks are gone too (invariant 5).
        let tasks: Vec<TaskKey> = node.known_tasks.iter().copied().collect();
        for tkey in tasks {
            if let Some(t) = self.tasks.get_mut(&tkey) {
                t.live = false;
            }
        }
        if let Some(parent) = self.nodes.get(&pkey).and_then(|n| n.current_parent)
            && let Some(parent_node) = self.nodes.get_mut(&parent)
        {
            parent_node.children.remove(&pkey);
        }
        self.current.remove(&tgid);
        self.node_mut(pkey).live = false;
        for child in children {
            // Current parent goes stale; creation lineage preserved (SEM-11).
            // A child that no longer resolves (mid-migration/corrupt state)
            // is skipped defensively (M-06).
            let Some(cn) = self.nodes.get_mut(&child) else {
                continue;
            };
            let stale = cn.current_parent.is_some();
            cn.current_parent = None;
            cn.parent_provenance = Some(EdgeProvenance::Unresolved);
            if stale {
                changes.push(Change {
                    kind: ChangeKind::CurrentParentChanged,
                    cause,
                    key: Some(child),
                    revision: base,
                    ordinal,
                });
            }
        }
        if self.history_limit != Some(0) {
            if self
                .history_limit
                .is_some_and(|lim| self.tombstones.len() >= lim)
            {
                self.tombstones.pop_front();
            }
            self.tombstones.push_back(Tombstone {
                key: pkey,
                tgid,
                image_epoch,
                lineage,
                boundary: self.last_event_ts,
            });
        }
        changes.push(Change {
            kind: ChangeKind::ProcessRetired,
            cause,
            key: Some(pkey),
            revision: base,
            ordinal,
        });
        changes
    }

    /// Complete/partial reconcile (F-05A ordering: identity, edges, complete
    /// sweep only, window guard).
    pub fn reconcile(&mut self, snap: &Snapshot) -> (ApplyOutcome, Vec<Change>, usize, usize) {
        if snap.window.1 <= self.last_event_ts {
            // F-11: a stale snapshot must not overwrite committed events.
            return (ApplyOutcome::Rejected("stale_snapshot"), Vec::new(), 0, 0);
        }
        let base = self.bump();
        let mut changes = Vec::new();
        let mut applied = 0usize;
        let mut seen = HashSet::new();
        // F-05A: parent edges resolve only after every identity is known, so
        // scan order never decides the topology; deaths (zombie retire) are
        // likewise deferred until after edges so no edge ever attaches a
        // dead child.
        let mut pending_edges: Vec<(ProcessKey, Tgid)> = Vec::new();
        let mut zombie_retire: Vec<ProcessKey> = Vec::new();
        for snap_entry in &snap.entries {
            // Zombie residue of a retired generation never resurrects it
            // (SEM-09C, F-12); zombie entries only carry task-level evidence
            // for live processes.
            let entry = snap_entry;
            if entry.zombie && !self.current.contains_key(&entry.tgid) {
                continue;
            }
            let key = match self.current.get(&entry.tgid).copied() {
                Some(k) => {
                    let node = self.nodes.get(&k).expect("current node");
                    match (node.start_ticks, entry.start_ticks) {
                        // Identity matches: same generation (SEM-05A).
                        (a, b) if a == b => k,
                        // No identity evidence: never assert a conflict.
                        (_, None) => k,
                        // Provisional generation confirmed by the snapshot.
                        (None, Some(ticks)) => {
                            let n = self.node_mut(k);
                            n.provisional = false;
                            n.start_ticks = Some(ticks);
                            k
                        }
                        // Conflicting identity: anomaly, the old generation is
                        // inferred dead, fresh generation for the new
                        // observation (F-07, M-10).
                        (Some(_), Some(_)) => {
                            self.anomalies += 1;
                            let r = self.retire(k, base, 0, ChangeCause::ReconcileDiff);
                            changes.extend(r);
                            changes.push(Change {
                                kind: ChangeKind::Anomaly,
                                cause: ChangeCause::ReconcileDiff,
                                key: Some(k),
                                revision: base,
                                ordinal: 0,
                            });
                            self.alloc_key(entry.tgid)
                        }
                    }
                }
                None => self.alloc_key(entry.tgid),
            };
            seen.insert(key);
            let is_new = !self.nodes.contains_key(&key);
            if is_new {
                self.nodes.insert(
                    key,
                    ProcessNode {
                        key,
                        tgid: entry.tgid,
                        provisional: entry.start_ticks.is_none(),
                        image_epoch: 0,
                        start_ticks: entry.start_ticks,
                        born_ts: snap.window.1,
                        lineage_parent: None,
                        current_parent: None,
                        parent_provenance: None,
                        children: HashSet::new(),
                        live: true,
                        task_coverage: TaskCoverage::Complete,
                        // A zombie entry is task-level death evidence: a new
                        // generation born from it has no live tasks and is
                        // retired by the zombie arm below (F-12).
                        live_tasks: if entry.zombie { 0 } else { 1 },
                        known_tasks: HashSet::new(),
                    },
                );
                self.current.insert(entry.tgid, key);
                applied += 1;
                changes.push(Change {
                    kind: ChangeKind::ProcessAppeared,
                    cause: ChangeCause::ObservedSnapshot,
                    key: Some(key),
                    revision: base,
                    ordinal: 0,
                });
            }
            pending_edges.push((key, entry.ppid));
            let tkey = TaskKey {
                domain: self.domain,
                tid: entry.tid,
                generation: key.generation,
            };
            match self.tasks.entry(tkey) {
                Entry::Vacant(vacant) => {
                    vacant.insert(TaskNode {
                        key: tkey,
                        leader: entry.tid.0 == entry.tgid.0,
                        live: !entry.zombie,
                        born_ts: snap.window.1,
                    });
                    self.node_mut(key).known_tasks.insert(tkey);
                    if !is_new && !entry.zombie {
                        self.node_mut(key).live_tasks += 1;
                    }
                }
                Entry::Occupied(mut task) if entry.zombie && task.get().live => {
                    // Snapshot zombie: task-level death evidence, never double-counted.
                    task.get_mut().live = false;
                    self.node_mut(key).live_tasks -= 1;
                }
                _ => {}
            }
            // Zombie never resurrects a confirmed-exited generation (F-12);
            // the actual retire is deferred until after edge resolution.
            if entry.zombie
                && self.node_mut(key).live_tasks == 0
                && self.node_mut(key).task_coverage == TaskCoverage::Complete
            {
                zombie_retire.push(key);
            }
        }
        // Phase 2 (F-05A): resolve parent edges with all identities known.
        for (key, ppid) in &pending_edges {
            let extra = self.attach_parent(*key, *ppid, base, 1, true);
            changes.extend(extra);
        }
        // Phase 3 (F-05A): deaths — zombie residue and the complete sweep.
        for key in zombie_retire {
            if self.nodes.get(&key).is_some_and(|n| n.live)
                && self.node_mut(key).live_tasks == 0
                && self.node_mut(key).task_coverage == TaskCoverage::Complete
            {
                let mut r = self.retire(key, base, 2, ChangeCause::ObservedSnapshot);
                changes.append(&mut r);
            }
        }
        if snap.complete {
            let mut unseen: Vec<ProcessKey> = self
                .nodes
                .iter()
                .filter(|(k, n)| n.live && !seen.contains(k))
                .map(|(k, _)| *k)
                .collect();
            unseen.sort();
            for k in unseen {
                let mut r = self.retire(k, base, 0, ChangeCause::ObservedSnapshot);
                changes.append(&mut r);
            }
            self.coverage = Coverage::Full;
            self.continuity = Continuity::Continuous;
        } else {
            self.coverage = Coverage::Partial;
            self.continuity = Continuity::Gapped;
        }
        let retired = changes
            .iter()
            .filter(|c| c.kind == ChangeKind::ProcessRetired)
            .count();
        (ApplyOutcome::Applied, changes, applied, retired)
    }

    fn tombstone_of(&self, tgid: Tgid) -> Option<ProcessKey> {
        self.tombstones
            .iter()
            .rev()
            .find(|t| t.tgid == tgid)
            .map(|t| t.key)
    }

    fn is_descendant(&self, key: ProcessKey, ancestor: ProcessKey) -> bool {
        let mut queue = vec![key];
        let mut visited = HashSet::new();
        while let Some(k) = queue.pop() {
            if k == ancestor {
                return true;
            }
            if !visited.insert(k) {
                continue;
            }
            if let Some(n) = self.nodes.get(&k)
                && let Some(p) = n.current_parent
            {
                queue.push(p);
            }
        }
        false
    }

    // ---- source-status primitives (SEM-18) ----

    /// A gap or reset only degrades continuity; it never touches generations
    /// (invariant 15). The model keeps a single merged continuity for the
    /// domain; per-source tracking arrives with the core (RUN-06+).
    pub fn apply_gap(&mut self) {
        if self.continuity == Continuity::Continuous {
            self.continuity = Continuity::Gapped;
        }
    }

    pub fn apply_reset(&mut self) {
        self.continuity = Continuity::Reset;
    }

    /// Fixture hook (SEM-09A): declare a process's task coverage partial so
    /// that task counts cannot infer process exit.
    pub fn set_task_coverage(&mut self, key: ProcessKey, coverage: TaskCoverage) {
        if let Some(n) = self.nodes.get_mut(&key) {
            n.task_coverage = coverage;
        }
    }

    // ---- inspection for tests/invariants ----

    pub fn tombstone_count(&self) -> usize {
        self.tombstones.len()
    }

    pub fn live_count(&self) -> usize {
        self.nodes.values().filter(|n| n.live).count()
    }

    pub fn node(&self, key: ProcessKey) -> Option<ProcessNodeView<'_>> {
        self.nodes.get(&key).map(|n| ProcessNodeView { node: n })
    }

    pub fn keys(&self) -> impl Iterator<Item = ProcessKey> + '_ {
        self.nodes.keys().copied()
    }

    pub fn live_keys(&self) -> impl Iterator<Item = ProcessKey> + '_ {
        self.nodes.iter().filter(|(_, n)| n.live).map(|(k, _)| *k)
    }

    pub fn current_entries(&self) -> impl Iterator<Item = (Tgid, ProcessKey)> + '_ {
        self.current.iter().map(|(t, k)| (*t, *k))
    }

    pub fn tombstones(&self) -> impl Iterator<Item = &Tombstone> + '_ {
        self.tombstones.iter()
    }

    pub fn tasks(&self) -> impl Iterator<Item = (TaskKey, bool)> + '_ {
        self.tasks.iter().map(|(k, t)| (*k, t.live))
    }
}

pub struct ProcessNodeView<'a> {
    node: &'a ProcessNode,
}

impl ProcessNodeView<'_> {
    pub fn tgid(&self) -> Tgid {
        self.node.tgid
    }
    pub fn image_epoch(&self) -> u32 {
        self.node.image_epoch
    }
    pub fn provisional(&self) -> bool {
        self.node.provisional
    }
    pub fn start_ticks(&self) -> Option<u64> {
        self.node.start_ticks
    }
    pub fn born_ts(&self) -> u64 {
        self.node.born_ts
    }
    pub fn lineage_parent(&self) -> Option<ProcessKey> {
        self.node.lineage_parent
    }
    pub fn current_parent(&self) -> Option<ProcessKey> {
        self.node.current_parent
    }
    pub fn provenance(&self) -> Option<EdgeProvenance> {
        self.node.parent_provenance
    }
    pub fn children(&self) -> impl Iterator<Item = ProcessKey> + '_ {
        self.node.children.iter().copied()
    }
    pub fn live_tasks(&self) -> usize {
        self.node.live_tasks
    }
    pub fn live(&self) -> bool {
        self.node.live
    }
    pub fn task_coverage(&self) -> TaskCoverage {
        self.node.task_coverage
    }
    pub fn known_tasks(&self) -> impl Iterator<Item = TaskKey> + '_ {
        self.node.known_tasks.iter().copied()
    }
}

impl Observation {
    fn id(&self) -> u64 {
        match self {
            Observation::Fork { id, .. }
            | Observation::Exec { id, .. }
            | Observation::TaskExit { id, .. }
            | Observation::ProcessExit { id, .. }
            | Observation::ParentObserved { id, .. } => *id,
        }
    }

    fn ts(&self) -> u64 {
        match self {
            Observation::Fork { ts, .. }
            | Observation::Exec { ts, .. }
            | Observation::TaskExit { ts, .. }
            | Observation::ProcessExit { ts, .. }
            | Observation::ParentObserved { ts, .. } => *ts,
        }
    }
}
