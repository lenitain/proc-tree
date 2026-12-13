//! `ProcessTracker`: minimal identity/task lifecycle core (RUN-06).
//!
//! Owns generation-safe identities, the live TGID index, task membership,
//! provisional generations and bounded tombstones, and applies the §11
//! decision table to lifecycle observations (D-01/D-02/D-05/D-07 + E-06/E-07
//! single-event subset). Parent edges/lineage land in RUN-07, reconcile in
//! RUN-10, batch/change output in RUN-08.
//!
//! Layout is deliberately plain `HashMap`/`VecDeque`; data-structure
//! decisions are deferred to RUN-09 benchmark spikes.

use std::collections::{HashMap, HashSet, VecDeque};

use crate::core::TrackerConfig;
use crate::core::batch::{BatchReport, CapacityKind, ReconcileReport, StopPolicy, StopReason};
use crate::core::history::HistoryLookup;

// RUN-09 layout (ADR-003/005): foldhash node maps; Vec-based inner sets.
type NodeMap<K, V> = HashMap<K, V, foldhash::fast::FixedState>;
type NodeSet<T> = HashSet<T, foldhash::fast::FixedState>;
use crate::core::evidence::{IdentityEvidence, StartTicks};
use crate::core::ids::{DomainId, Generation, ProcessKey, TaskKey, Tgid, Tid};
use crate::core::input::{
    CaptureWindow, Coverage, EntryState, EventMeta, ExitScope, LifecycleEvent, ProcessMetadata,
    SnapshotEntry, SnapshotMeta, SourceCapabilities, SourceHealth, SourceId,
};
use crate::core::output::{
    Ambiguity, ApplyOutcome, Boundary, ChangeCause, ChangeKind, PolicyReason, ProcessChange,
    RetireReason, TerminalSummary,
};
use crate::core::query::ChainEnd;
use crate::core::status::{
    Assurance, Continuity, EdgeProvenance, Initialization, StateStatus, TaskCoverage,
};

/// Count `ProcessRetired` changes in a slice (reconcile report accounting;
/// a retire may also emit child-edge changes).
fn retired_count(changes: &[ProcessChange]) -> usize {
    changes
        .iter()
        .filter(|c| c.kind == ChangeKind::ProcessRetired)
        .count()
}

// ---- internal state ----

struct ProcessNode {
    key: ProcessKey,
    tgid: Tgid,
    provisional: bool,
    image_epoch: u32,
    start_ticks: Option<StartTicks>,
    /// Timestamp of the observation that created this generation; events
    /// older than it belong to a previous generation (SEM-17, invariant 7).
    born_ts: u64,
    /// Creation lineage (SEM-10): immutable after the first attach, never
    /// rewritten by PID reuse.
    lineage_parent: Option<ProcessKey>,
    /// Current kernel PPID relation (SEM-10): may change on exit/subreaper
    /// evidence; never faked as PID 1 (SEM-11).
    current_parent: Option<ProcessKey>,
    parent_provenance: Option<EdgeProvenance>,
    /// Cold metadata (J/RUN-16): never part of identity (invariant 14);
    /// attached via `MetadataObserved`, cleared by `MetadataInvalidated`.
    metadata: Option<ProcessMetadata>,
    /// True when the source explicitly claimed no parent (ppid 0 / scope
    /// root, SEM-02); the ancestor walk terminates with `Root`.
    root: bool,
    children: Vec<ProcessKey>,
    live: bool,
    task_coverage: TaskCoverage,
    live_tasks: usize,
    known_tasks: Vec<TaskKey>,
}

struct TaskNode {
    key: TaskKey,
    leader: bool,
    live: bool,
    born_ts: u64,
}

/// Reusable traversal/order scratch: keeps the zero-alloc paths
/// (no-grow, deep/wide forests) free of per-call allocations.
struct Scratch {
    queue: Vec<ProcessKey>,
    visited: NodeSet<ProcessKey>,
    children: Vec<ProcessKey>,
    tasks: Vec<TaskKey>,
    /// Reconcile reuse (F-05): seen keys, pending edges, sweep and zombie
    /// lists are reused across reconciles so each reconcile allocates only
    /// when the workload itself grows.
    seen: NodeSet<ProcessKey>,
    pending_edges: Vec<(ProcessKey, Tgid)>,
    zombie_retire: Vec<ProcessKey>,
    unseen: Vec<ProcessKey>,
}

/// Identity-safety tombstone (SEM-23): the anti-reuse guard that makes
/// late old-generation events distinguishable even with
/// `HistoryPolicy::None`. User-visible history is RUN-12.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Tombstone {
    pub key: ProcessKey,
    pub tgid: Tgid,
    pub image_epoch: u32,
    pub boundary: u64,
    pub reason: RetireReason,
    pub creation_parent: Option<ProcessKey>,
    pub current_parent: Option<ProcessKey>,
    /// Source provenance of the retirement (G-02).
    pub source: SourceId,
}

/// Dedupe key (SEM-17): same source+cursor, or same source+content for
/// cursor-less sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum SeenKey {
    Cursor(SourceId, Option<u64>),
    Content(SourceId, u64),
}

/// Per-outcome counters (E-06).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct OutcomeCounts {
    pub applied: u64,
    pub duplicate: u64,
    pub ignored_stale: u64,
    pub ambiguous: u64,
    pub rejected: u64,
}

/// Per-item capacity needs for the no-grow path (E-03B). `create_node` and
/// the target keys are exact; the numeric fields are exact upper bounds so
/// an over-check is harmless but an under-check is impossible.
#[derive(Debug, Clone, Copy, Default)]
struct Needs {
    create_node: bool,
    node_tgid: Option<Tgid>,
    /// Existing node whose known_tasks gains a task.
    known_tasks_on: Option<ProcessKey>,
    /// Existing node whose children gains a child.
    children_on: Option<ProcessKey>,
    nodes: usize,
    current: usize,
    tasks: usize,
    tombstones: usize,
    known_tasks: usize,
    children: usize,
    changes: usize,
}

/// The RUN-06 lifecycle core.
pub struct ProcessTracker {
    config: TrackerConfig,
    domain: DomainId,
    next_gen: u64,
    revision: u64,
    last_event_ts: u64,
    nodes: NodeMap<ProcessKey, ProcessNode>,
    tasks: NodeMap<TaskKey, TaskNode>,
    current: NodeMap<Tgid, ProcessKey>,
    tombstones: VecDeque<Tombstone>,
    /// TGIDs whose tombstones were pruned (G-07A): distinguishes
    /// `HistoryPruned` from `NeverKnown`. Bounded by the same history
    /// budget; when markers are evicted too, the TGID reverts to
    /// `NeverKnown` (documented degradation).
    pruned: VecDeque<Tgid>,
    seen: NodeSet<SeenKey>,
    initialization: Initialization,
    continuity: Continuity,
    coverage: Coverage,
    anomalies: u64,
    counts: OutcomeCounts,
    /// Registered source capability contract (RUN-20): append-only, the
    /// `SourceId` returned by `register_source` indexes this table.
    sources: Vec<SourceCapabilities>,
    /// Pre-allocated empty inner sets for new nodes (E-03B): a new node
    /// takes its known_tasks/children sets from here so first inserts never
    /// allocate when the caller pre-reserved (`reserve`).
    known_task_sets: VecDeque<Vec<TaskKey>>,
    children_sets: VecDeque<Vec<ProcessKey>>,
    scratch: Scratch,
}

impl ProcessTracker {
    /// Create a tracker for `config.domain` with the given history/payload
    /// policy.
    pub fn new(config: TrackerConfig) -> Self {
        Self {
            domain: config.domain,
            config,
            next_gen: 1,
            revision: 0,
            last_event_ts: 0,
            nodes: HashMap::with_hasher(foldhash::fast::FixedState::default()),
            tasks: HashMap::with_hasher(foldhash::fast::FixedState::default()),
            current: HashMap::with_hasher(foldhash::fast::FixedState::default()),
            tombstones: VecDeque::new(),
            pruned: VecDeque::new(),
            seen: HashSet::with_hasher(foldhash::fast::FixedState::default()),
            initialization: Initialization::Empty,
            continuity: Continuity::Continuous,
            coverage: Coverage::FullSystem,
            anomalies: 0,
            counts: OutcomeCounts::default(),
            sources: Vec::new(),
            known_task_sets: VecDeque::new(),
            children_sets: VecDeque::new(),
            scratch: Scratch {
                queue: Vec::new(),
                visited: HashSet::with_hasher(foldhash::fast::FixedState::default()),
                children: Vec::new(),
                tasks: Vec::new(),
                seen: HashSet::with_hasher(foldhash::fast::FixedState::default()),
                pending_edges: Vec::new(),
                zombie_retire: Vec::new(),
                unseen: Vec::new(),
            },
        }
    }

    /// Register a source's capability contract (RUN-20 spec §3) and get
    /// its compact [`SourceId`] for events/health/snapshots. The table is
    /// append-only; capabilities are declared once.
    pub fn register_source(&mut self, caps: SourceCapabilities) -> SourceId {
        let id = SourceId(self.sources.len() as u16);
        self.sources.push(caps);
        id
    }

    /// The declared capabilities of a registered source (zero-copy).
    pub fn source_capabilities(&self, id: SourceId) -> Option<&SourceCapabilities> {
        self.sources.get(id.0 as usize)
    }

    /// Attach or clear cold metadata (enrichment protocol, RUN-20): no
    /// decision table, no continuity semantics. `Some` attaches, `None`
    /// invalidates.
    pub fn enrich(&mut self, key: ProcessKey, metadata: Option<ProcessMetadata>) {
        if let Some(n) = self.nodes.get_mut(&key) {
            n.metadata = metadata;
        }
    }

    /// Pre-reserve capacity for the hot-path stores (D-06/E-03B).
    ///
    /// `processes`/`tasks`/`history`/`events` cover the internal maps and
    /// the dedupe set; each reserved process slot also pre-allocates one
    /// empty `known_tasks` and one empty `children` set with
    /// `inner_capacity` slots, so new nodes' first inserts never allocate.
    /// The change output buffer is caller-owned (`Vec::with_capacity`).
    pub fn reserve(
        &mut self,
        processes: usize,
        tasks: usize,
        history: usize,
        events: usize,
        inner_capacity: usize,
    ) {
        self.nodes.reserve(processes);
        self.current.reserve(processes);
        self.tasks.reserve(tasks);
        self.tombstones.reserve(history);
        self.seen.reserve(events);
        self.known_task_sets.reserve(processes);
        self.children_sets.reserve(processes);
        for _ in 0..processes {
            self.known_task_sets
                .push_back(Vec::with_capacity(inner_capacity));
            self.children_sets
                .push_back(Vec::with_capacity(inner_capacity));
        }
    }

    /// Apply a batch of lifecycle events from one source (RUN-20 protocol):
    /// prefix-commit, one revision per batch (invariant 12). `src` is the
    /// registered source id; it does not gate the batch (the caller orders
    /// events per source, SEM-16).
    pub fn apply_events(&mut self, _src: SourceId, events: &[LifecycleEvent]) -> BatchReport {
        let mut changes = Vec::new();
        self.apply_batch_into(events.iter().cloned(), &mut changes)
    }

    /// Apply one lifecycle event (§11 decision table, E-06): a batch of one
    /// over the real batch engine.
    pub fn apply(&mut self, event: &LifecycleEvent) -> (ApplyOutcome, Vec<ProcessChange>) {
        let mut changes = Vec::new();
        let mut outcome = ApplyOutcome::IgnoredStale;
        let _report =
            self.apply_batch_impl(std::iter::once(event.clone()), &mut changes, &mut |o| {
                outcome = o;
            });
        (outcome, changes)
    }

    /// Apply a batch of observations (E-02/E-03): prefix-commit, one
    /// commit revision per batch (invariant 12), caller-owned change
    /// output. Non-applied items are counted and processing continues
    /// unless `StopPolicy::StopOnFirstNonApplied` is configured (E-03A).
    pub fn apply_batch_into<I>(
        &mut self,
        events: I,
        changes: &mut Vec<ProcessChange>,
    ) -> BatchReport
    where
        I: IntoIterator<Item = LifecycleEvent>,
    {
        self.apply_batch_impl(events, changes, &mut |_| {})
    }

    /// Fallible-input batch (E-03A): a decode error stops before the
    /// current item; the error itself never enters the tracker.
    pub fn apply_fallible_batch_into<I, E>(
        &mut self,
        events: I,
        changes: &mut Vec<ProcessChange>,
    ) -> BatchReport
    where
        I: IntoIterator<Item = Result<LifecycleEvent, E>>,
    {
        let start = changes.len();
        let mut report = BatchReport::new(start, self.revision);
        let mut dirty = false;
        for item in events {
            let event = match item {
                Ok(event) => event,
                Err(_) => {
                    report.stop_index = Some(report.consumed);
                    report.stop_reason = Some(StopReason::DecodeError);
                    break;
                }
            };
            let (outcome, stop) = self.consume_one(event, &mut report, &mut dirty, changes);
            if let Some(reason) = stop {
                report.stop_index = Some(report.consumed);
                report.stop_reason = Some(reason);
                break;
            }
            let _ = outcome;
        }
        self.finalize_batch(&mut report, changes, start);
        report
    }

    /// No-grow batch (E-03B): per item, validates capacity before applying
    /// and stops before any item whose capacity needs cannot be met — the
    /// current item never causes a partial mutation. With `reserve` covering
    /// the workload, numeric Fork/Exit incur zero temporary allocations.
    pub fn try_apply_batch_into_no_grow<I>(
        &mut self,
        events: I,
        changes: &mut Vec<ProcessChange>,
    ) -> BatchReport
    where
        I: IntoIterator<Item = LifecycleEvent>,
    {
        let start = changes.len();
        let mut report = BatchReport::new(start, self.revision);
        let mut dirty = false;
        for event in events {
            let needs = self.preview(&event);
            if let Err(kind) = self.check_item(&needs, changes) {
                report.stop_index = Some(report.consumed);
                report.stop_reason = Some(StopReason::CapacityExhausted(kind));
                break;
            }
            let (_, stop) = self.consume_one(event, &mut report, &mut dirty, changes);
            if let Some(reason) = stop {
                report.stop_index = Some(report.consumed);
                report.stop_reason = Some(reason);
                break;
            }
        }
        self.finalize_batch(&mut report, changes, start);
        report
    }

    /// Shared per-item loop used by every batch entry point (E-01): applies
    /// one observation into the caller's change buffer, counts it, and
    /// reports a stop when the configured stop policy triggers.
    fn consume_one(
        &mut self,
        event: LifecycleEvent,
        report: &mut BatchReport,
        dirty: &mut bool,
        changes: &mut Vec<ProcessChange>,
    ) -> (ApplyOutcome, Option<StopReason>) {
        let outcome = self.apply_one(event, changes);
        report.consumed += 1;
        match outcome {
            ApplyOutcome::Applied => {
                report.applied += 1;
                self.counts.applied += 1;
                *dirty = true;
            }
            // apply_fork can also produce a semantic Duplicate (equivalent
            // evidence re-delivery, SEM-17).
            ApplyOutcome::Duplicate => {
                report.duplicate += 1;
                self.counts.duplicate += 1;
            }
            ApplyOutcome::IgnoredStale => {
                report.ignored_stale += 1;
                self.counts.ignored_stale += 1;
            }
            ApplyOutcome::Ambiguous(_) => {
                report.ambiguous += 1;
                self.counts.ambiguous += 1;
            }
            ApplyOutcome::Rejected(_) => {
                report.rejected += 1;
                self.counts.rejected += 1;
            }
        }
        let stop = if outcome != ApplyOutcome::Applied
            && self.config.stop == StopPolicy::StopOnFirstNonApplied
        {
            Some(StopReason::StopPolicy)
        } else {
            None
        };
        (outcome, stop)
    }

    /// Finalize a batch: one commit revision for the whole batch (E-03A),
    /// ordinals in batch order (invariant 12), and the appended-change
    /// range. A batch that changed nothing keeps its revision.
    #[allow(clippy::ptr_arg)] // the appended range tracks the caller's Vec
    fn finalize_batch(
        &mut self,
        report: &mut BatchReport,
        changes: &mut Vec<ProcessChange>,
        start: usize,
    ) {
        if report.applied > 0 {
            self.bump();
        }
        report.commit_revision = self.revision;
        for (i, c) in changes[start..].iter_mut().enumerate() {
            c.revision = report.commit_revision;
            c.ordinal = i as u32;
        }
        report.changes_appended = start..changes.len();
    }

    /// The grow batch engine: every batch entry point funnels through here
    /// (E-01). `capture` receives each per-item outcome (used by `apply`).
    fn apply_batch_impl<I, F>(
        &mut self,
        events: I,
        changes: &mut Vec<ProcessChange>,
        capture: &mut F,
    ) -> BatchReport
    where
        I: IntoIterator<Item = LifecycleEvent>,
        F: FnMut(ApplyOutcome),
    {
        let start = changes.len();
        let mut report = BatchReport::new(start, self.revision);
        let mut dirty = false;
        for event in events {
            let (outcome, stop) = self.consume_one(event, &mut report, &mut dirty, changes);
            capture(outcome);
            if let Some(reason) = stop {
                report.stop_index = Some(report.consumed);
                report.stop_reason = Some(reason);
                break;
            }
        }
        self.finalize_batch(&mut report, changes, start);
        report
    }

    /// Per-item engine: dedupe, dispatch, and status bookkeeping; changes
    /// are written straight into the caller's buffer.
    fn apply_one(
        &mut self,
        event: LifecycleEvent,
        changes: &mut Vec<ProcessChange>,
    ) -> ApplyOutcome {
        if !self.seen.insert(SeenKey::of(&event)) {
            return ApplyOutcome::Duplicate;
        }
        if let Some(ts) = event.timestamp() {
            self.last_event_ts = self.last_event_ts.max(ts);
        }
        let outcome = match event {
            LifecycleEvent::Spawn {
                meta,
                child_tid,
                child_tgid,
                parent_tid: _,
                parent_tgid,
                evidence,
                ..
            } => self.apply_fork(
                meta.src,
                child_tid,
                child_tgid,
                parent_tgid,
                evidence,
                event.timestamp(),
                changes,
            ),
            LifecycleEvent::Exec {
                meta, tid, tgid, ..
            } => self.apply_exec(meta.src, tid, tgid, event.timestamp(), changes),
            LifecycleEvent::Exit {
                meta,
                tid,
                tgid,
                scope,
            } => match scope {
                ExitScope::Task => {
                    self.apply_task_exit(meta.src, tid, tgid, event.timestamp(), changes)
                }
                ExitScope::Process => {
                    self.apply_process_exit(meta.src, tid, tgid, event.timestamp(), changes)
                }
            },
            LifecycleEvent::ParentObserved {
                meta, tgid, ppid, ..
            } => self.apply_parent_observed(meta.src, tgid, ppid, changes),
        };
        if outcome == ApplyOutcome::Applied {
            self.continuity = Continuity::Continuous;
            if self.initialization == Initialization::Empty {
                self.initialization = Initialization::Bootstrapping;
            }
        }
        outcome
    }

    /// Apply a source-health signal (E-07, SEM-18): gap/overrun degrade
    /// continuity, reset sets it to `SourceReset`; generations are never
    /// touched (invariant 15). Emits a `StateStatusChanged` change when the
    /// status actually changed — and only then advances the revision
    /// (E-03A: no status change, no revision).
    pub fn report_health(&mut self, _src: SourceId, health: SourceHealth) -> Option<ProcessChange> {
        let cause = match health {
            SourceHealth::Reset => PolicyReason::SourceReset,
            SourceHealth::Gapped { .. } | SourceHealth::Overrun { .. } => PolicyReason::SourceGap,
            SourceHealth::Continuous | SourceHealth::Unavailable => return None,
        };
        let before = self.continuity;
        match health {
            SourceHealth::Gapped { .. } | SourceHealth::Overrun { .. } => {
                if self.continuity == Continuity::Continuous {
                    self.continuity = Continuity::Gapped;
                }
            }
            SourceHealth::Reset => self.continuity = Continuity::SourceReset,
            _ => {}
        }
        if self.continuity == before {
            return None;
        }
        let base = self.bump();
        Some(ProcessChange {
            kind: ChangeKind::StateStatusChanged,
            cause: ChangeCause::Policy(cause),
            evidence: IdentityEvidence::Weak,
            key: None,
            revision: base,
            ordinal: 0,
            terminal: None,
        })
    }

    // ---- lifecycle dispatch ----

    #[allow(clippy::too_many_arguments)] // event handle + child/parent pair + evidence + ts
    #[allow(clippy::ptr_arg)] // callers need the change buffer's capacity
    fn apply_fork(
        &mut self,
        handle: SourceId,
        child_tid: Tid,
        child_tgid: Tgid,
        parent_tgid: Tgid,
        evidence: IdentityEvidence,
        ts: Option<u64>,
        changes: &mut Vec<ProcessChange>,
    ) -> ApplyOutcome {
        // The TID/TGID pair is authoritative: tid == tgid is a process
        // fork (SEM-07); TaskKind is advisory for low-fidelity sources.
        let is_process = child_tid.0 == child_tgid.0;
        let key = if is_process {
            match self.current.get(&child_tgid).copied() {
                None => self.alloc_key(child_tgid),
                Some(k) => {
                    let node = self.node_mut(k);
                    match (node.provisional, node.start_ticks, evidence) {
                        // Equivalent evidence already live: re-delivery (SEM-17).
                        (_, Some(ticks), IdentityEvidence::Strong(t)) if ticks == t => {
                            return ApplyOutcome::Duplicate;
                        }
                        // Provisional node: upgrade evidence in place (SEM-06).
                        (true, None, IdentityEvidence::Strong(ticks)) => {
                            node.provisional = false;
                            node.start_ticks = Some(ticks);
                            return ApplyOutcome::Applied;
                        }
                        // Absent evidence for an already-known generation is
                        // the same evidence content: duplicate (SEM-17).
                        (true, _, IdentityEvidence::Weak) => return ApplyOutcome::Duplicate,
                        // Different start evidence: PID reuse, new generation.
                        // The old generation is inferred dead, never left live
                        // (M-10, invariant 1).
                        (false, Some(_), IdentityEvidence::Strong(_)) => {
                            self.retire(handle, k, RetireReason::ReconcileConflict, changes);
                            self.alloc_key(child_tgid)
                        }
                        // Nothing attributable: never guess current (SEM-05A).
                        _ => return ApplyOutcome::Ambiguous(Ambiguity::NoIdentityEvidence),
                    }
                }
            }
        } else {
            match self.current.get(&child_tgid).copied() {
                None => {
                    let k = self.alloc_key(child_tgid);
                    self.insert_process(
                        handle,
                        k,
                        child_tgid,
                        true,
                        None,
                        parent_tgid,
                        ts.unwrap_or(0),
                        changes,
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
                handle,
                key,
                child_tgid,
                matches!(evidence, IdentityEvidence::Weak),
                match evidence {
                    IdentityEvidence::Strong(t) => Some(t),
                    _ => None,
                },
                parent_tgid,
                ts.unwrap_or(0),
                changes,
            );
        }

        let tkey = TaskKey {
            domain: self.domain,
            tid: child_tid,
            generation: key.generation,
        };
        if let std::collections::hash_map::Entry::Vacant(vacant) = self.tasks.entry(tkey) {
            vacant.insert(TaskNode {
                key: tkey,
                leader: is_process,
                live: true,
                born_ts: ts.unwrap_or(0),
            });
            self.node_mut(key).known_tasks.push(tkey);
            if !is_process {
                // Thread fork: one more live task in the group (SEM-08).
                self.node_mut(key).live_tasks += 1;
            }
            changes.push(ProcessChange {
                kind: ChangeKind::TaskAppeared,
                cause: ChangeCause::ObservedEvent {
                    handle,
                    cursor: None,
                    boundary: None,
                },
                evidence,
                key: Some(key),
                revision: 0,
                ordinal: 0,
                terminal: None,
            });
        }
        ApplyOutcome::Applied
    }

    #[allow(clippy::too_many_arguments)] // identity + birth + parent + evidence + change plumbing
    fn insert_process(
        &mut self,
        handle: SourceId,
        key: ProcessKey,
        tgid: Tgid,
        provisional: bool,
        start_ticks: Option<StartTicks>,
        parent_tgid: Tgid,
        born_ts: u64,
        changes: &mut Vec<ProcessChange>,
    ) {
        // Take pre-allocated inner vectors from the reserve pool when
        // available (E-03B); otherwise fresh empty vectors.
        let known_tasks = self.known_task_sets.pop_front().unwrap_or_default();
        let children = self.children_sets.pop_front().unwrap_or_default();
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
                metadata: None,
                root: parent_tgid == Tgid(0),
                children,
                live: true,
                task_coverage: TaskCoverage::Complete,
                live_tasks: 1,
                known_tasks,
            },
        );
        self.current.insert(tgid, key);
        self.attach_parent(key, parent_tgid, handle, false, changes);
        changes.push(ProcessChange {
            kind: ChangeKind::ProcessAppeared,
            cause: ChangeCause::ObservedEvent {
                handle,
                cursor: None,
                boundary: None,
            },
            evidence: IdentityEvidence::Weak,
            key: Some(key),
            revision: 0,
            ordinal: 0,
            terminal: None,
        });
    }

    fn apply_parent_observed(
        &mut self,
        handle: SourceId,
        tgid: Tgid,
        ppid: Tgid,
        changes: &mut Vec<ProcessChange>,
    ) -> ApplyOutcome {
        let Some(pkey) = self.current.get(&tgid).copied() else {
            return ApplyOutcome::IgnoredStale;
        };
        self.attach_parent(pkey, ppid, handle, false, changes);
        ApplyOutcome::Applied
    }

    /// Resolve and attach the current-parent edge (SEM-10~13). Cycle input
    /// (including self-attach) is rejected as an anomaly (SEM-13);
    /// unresolved parents stay `Unresolved` and never fake PID 1 (SEM-11);
    /// provisional parents are not valid current-edge targets (SEM-06);
    /// re-affirmed edges produce no change (invariant 20); creation lineage
    /// is immutable after the first attach.
    fn attach_parent(
        &mut self,
        key: ProcessKey,
        parent_tgid: Tgid,
        handle: SourceId,
        from_snapshot: bool,
        changes: &mut Vec<ProcessChange>,
    ) {
        let Some(parent) = self.current.get(&parent_tgid).copied() else {
            if self
                .nodes
                .get(&key)
                .is_some_and(|n| n.lineage_parent.is_none())
            {
                self.node_mut(key).lineage_parent = self.tombstone_of(parent_tgid);
            }
            self.node_mut(key).parent_provenance = Some(EdgeProvenance::Unresolved);
            return;
        };
        if self.is_descendant(parent, key) {
            // SEM-13: reject the input edge, keep the existing one and the
            // node; report the anomaly.
            self.anomalies += 1;
            changes.push(ProcessChange {
                kind: ChangeKind::Anomaly,
                cause: ChangeCause::ObservedEvent {
                    handle,
                    cursor: None,
                    boundary: None,
                },
                evidence: IdentityEvidence::Weak,
                key: Some(key),
                revision: 0,
                ordinal: 0,
                terminal: None,
            });
            return;
        }
        if self
            .nodes
            .get(&key)
            .is_some_and(|n| n.current_parent == Some(parent))
        {
            return;
        }
        // A provisional parent still carries an authoritative observed
        // edge: the source observed the fork, only the parent's *identity*
        // is pending. Attach normally so event-driven ppid topology works
        // (RUN-23, fsmon regression).
        if let Some(old) = self.nodes.get(&key).and_then(|n| n.current_parent)
            && let Some(old_node) = self.nodes.get_mut(&old)
        {
            old_node.children.retain(|c| *c != key);
        }
        let children = &mut self.node_mut(parent).children;
        if !children.contains(&key) {
            children.push(key);
        }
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
        changes.push(ProcessChange {
            kind: ChangeKind::ParentEdgeChanged,
            cause: if from_snapshot {
                ChangeCause::ObservedSnapshot {
                    handle,
                    window: CaptureWindow {
                        from: None,
                        to: None,
                    },
                }
            } else {
                ChangeCause::ObservedEvent {
                    handle,
                    cursor: None,
                    boundary: None,
                }
            },
            evidence: IdentityEvidence::Weak,
            key: Some(key),
            revision: 0,
            ordinal: 0,
            terminal: None,
        });
    }

    /// Iterative descendant check over current-parent edges (SEM-13):
    /// never recurses, never loops on corrupt input; reuses the traversal
    /// scratch so the no-grow path never allocates.
    fn is_descendant(&mut self, key: ProcessKey, ancestor: ProcessKey) -> bool {
        self.scratch.queue.clear();
        self.scratch.visited.clear();
        self.scratch.queue.push(key);
        while let Some(k) = self.scratch.queue.pop() {
            if k == ancestor {
                return true;
            }
            if !self.scratch.visited.insert(k) {
                continue;
            }
            if let Some(n) = self.nodes.get(&k)
                && let Some(p) = n.current_parent
            {
                self.scratch.queue.push(p);
            }
        }
        false
    }

    /// Record a pruned tombstone's TGID (bounded by the same budget).
    fn push_pruned(&mut self, tgid: Tgid, limit: usize) {
        while self.pruned.len() >= limit {
            self.pruned.pop_front();
        }
        self.pruned.push_back(tgid);
    }

    fn tombstone_of(&self, tgid: Tgid) -> Option<ProcessKey> {
        self.tombstones
            .iter()
            .rev()
            .find(|t| t.tgid == tgid)
            .map(|t| t.key)
    }

    // ---- history queries (RUN-12, G-05/G-07/G-07A) ----

    /// Generation-history lookup (G-07A): never conflates "known exited",
    /// "pruned" and "never known" into a bare `None`. Read-only.
    pub fn history_lookup(&self, tgid: Tgid) -> HistoryLookup {
        if let Some(key) = self.current(tgid) {
            return HistoryLookup::Live(key);
        }
        if let Some(key) = self.tombstone_of(tgid) {
            return HistoryLookup::KnownExited(key);
        }
        if self.pruned.contains(&tgid) {
            return HistoryLookup::HistoryPruned;
        }
        HistoryLookup::NeverKnown
    }

    /// Tombstone details for a `KnownExited` key, within retention (G-07).
    /// Live keys return `None` — `get` is the live path.
    pub fn history_get(&self, key: ProcessKey) -> Option<&Tombstone> {
        self.tombstones.iter().find(|t| t.key == key)
    }

    /// Walk the creation lineage of a generation through its tombstones,
    /// ending at a live key, a missing (pruned) key, or the root (G-07).
    pub fn history_lineage(&self, key: ProcessKey) -> Vec<ProcessKey> {
        let mut chain = vec![key];
        let mut cur = key;
        let mut visited = HashSet::new();
        loop {
            if !visited.insert(cur) {
                break;
            }
            if self.nodes.get(&cur).is_some_and(|n| n.live) {
                break;
            }
            let Some(parent) = self
                .tombstones
                .iter()
                .find(|t| t.key == cur)
                .and_then(|t| t.creation_parent)
            else {
                break;
            };
            chain.push(parent);
            cur = parent;
        }
        chain
    }

    /// Walk the immutable creation lineage across live nodes and tombstones.
    ///
    /// Unlike `walk_ancestors(CreationLineage)`, a retired ancestor is not a
    /// terminal boundary: its tombstone keeps the creation-parent link, so the
    /// walk continues while history retention allows. The starting key may be
    /// live or a retained tombstone; every visited generation is included in
    /// child-to-ancestor order.
    pub fn lineage_chain(&self, key: ProcessKey) -> (Vec<ProcessKey>, ChainEnd) {
        let mut chain = Vec::new();
        let mut visited = NodeSet::default();
        let mut cur = Some(key);
        while let Some(k) = cur {
            if !visited.insert(k) {
                return (chain, ChainEnd::Cycle);
            }
            chain.push(k);
            let (parent, is_root) = if let Some(node) = self.nodes.get(&k).filter(|n| n.live) {
                (node.lineage_parent, node.root)
            } else if let Some(tombstone) = self.history_get(k) {
                (tombstone.creation_parent, false)
            } else {
                return (chain, ChainEnd::Missing);
            };
            match parent {
                Some(p) => {
                    if self.nodes.get(&p).is_some_and(|n| n.live) || self.history_get(p).is_some() {
                        cur = Some(p);
                    } else {
                        let end = match self.history_lookup(p.tgid) {
                            HistoryLookup::HistoryPruned => ChainEnd::HistoryEvicted,
                            _ => ChainEnd::Missing,
                        };
                        return (chain, end);
                    }
                }
                None => {
                    return (
                        chain,
                        if is_root {
                            ChainEnd::Root
                        } else {
                            ChainEnd::Missing
                        },
                    );
                }
            }
        }
        (chain, ChainEnd::Missing)
    }

    /// Explicit history compaction (G-05): trim tombstones to `retain`,
    /// recording pruned TGIDs for `HistoryPruned` lookups. Never touches
    /// live topology (invariant 10). Returns the number pruned.
    pub fn compact_history(&mut self, retain: usize) -> usize {
        let limit = match self.config.history {
            crate::core::HistoryPolicy::Count(limit) => limit,
            crate::core::HistoryPolicy::None => retain,
        };
        let mut pruned_count = 0usize;
        while self.tombstones.len() > retain {
            if let Some(evicted) = self.tombstones.pop_front() {
                self.push_pruned(evicted.tgid, limit.max(1));
                pruned_count += 1;
            }
        }
        pruned_count
    }

    fn apply_exec(
        &mut self,
        handle: SourceId,
        tid: Tid,
        _tgid: Tgid,
        ts: Option<u64>,
        changes: &mut Vec<ProcessChange>,
    ) -> ApplyOutcome {
        let Some((tkey, pkey)) = self.task_of(tid) else {
            return ApplyOutcome::Ambiguous(Ambiguity::UnknownTarget);
        };
        let Some(task) = self.tasks.get(&tkey) else {
            return ApplyOutcome::Ambiguous(Ambiguity::UnknownTarget);
        };
        if !task.live {
            return ApplyOutcome::IgnoredStale;
        }
        // SEM-17/invariant 7: an event older than the task's birth belongs
        // to a previous generation, never the current one. An unknown time
        // carries no ordering evidence, so it cannot be judged stale here.
        if let Some(ts) = ts
            && ts < task.born_ts
        {
            return if self.has_retired_task(tid) {
                ApplyOutcome::IgnoredStale
            } else {
                ApplyOutcome::Ambiguous(Ambiguity::StaleGeneration)
            };
        }
        if task.leader {
            self.node_mut(pkey).image_epoch += 1;
            changes.push(self.image_changed(handle, pkey));
        } else {
            // de_thread (SEM-09B): this task becomes the new leader; the
            // process's current TGID migrates to its TID.
            let new_key = self.migrate_leader(handle, pkey, tid, changes);
            self.node_mut(new_key).image_epoch += 1;
            changes.push(self.image_changed(handle, new_key));
        }
        ApplyOutcome::Applied
    }

    fn image_changed(&self, handle: SourceId, key: ProcessKey) -> ProcessChange {
        ProcessChange {
            kind: ChangeKind::ImageChanged,
            cause: ChangeCause::ObservedEvent {
                handle,
                cursor: None,
                boundary: None,
            },
            evidence: IdentityEvidence::Weak,
            key: Some(key),
            revision: 0,
            ordinal: 0,
            terminal: None,
        }
    }

    fn migrate_leader(
        &mut self,
        handle: SourceId,
        pkey: ProcessKey,
        new_leader_tid: Tid,
        changes: &mut Vec<ProcessChange>,
    ) -> ProcessKey {
        let new_tgid = Tgid(new_leader_tid.0);
        // TGID migration must never leave two live groups for the same raw
        // TGID (invariant 1): a different live claimant is a PID-reuse
        // conflict resolved against the freshly exec'd generation. The
        // claimant retire runs BEFORE this node leaves the map: the
        // retiring claimant's child walk may still resolve this key.
        if let Some(other) = self.current.get(&new_tgid).copied()
            && other != pkey
        {
            self.retire(handle, other, RetireReason::ReconcileConflict, changes);
            self.anomalies += 1;
            changes.push(ProcessChange {
                kind: ChangeKind::Anomaly,
                cause: ChangeCause::ObservedEvent {
                    handle,
                    cursor: None,
                    boundary: None,
                },
                evidence: IdentityEvidence::Weak,
                key: Some(ProcessKey {
                    domain: self.domain,
                    tgid: new_tgid,
                    generation: self
                        .nodes
                        .get(&pkey)
                        .map(|n| n.key.generation)
                        .unwrap_or_default(),
                }),
                revision: 0,
                ordinal: 0,
                terminal: None,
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
        // Repoint the migrated group's edges: parent's children index and
        // this group's children keep referring to the same generation
        // (invariant 4).
        if let Some(p) = node.current_parent
            && let Some(pn) = self.nodes.get_mut(&p)
        {
            pn.children.retain(|c| *c != pkey);
            if !pn.children.contains(&new_key) {
                pn.children.push(new_key);
            }
        }
        for child in &node.children {
            if let Some(cn) = self.nodes.get_mut(child)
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
        node.known_tasks.retain(|t| *t != old_leader);
        self.nodes.insert(new_key, node);
        new_key
    }

    fn apply_task_exit(
        &mut self,
        handle: SourceId,
        tid: Tid,
        _tgid: Tgid,
        ts: Option<u64>,
        changes: &mut Vec<ProcessChange>,
    ) -> ApplyOutcome {
        let Some((tkey, pkey)) = self.task_of(tid) else {
            return ApplyOutcome::Ambiguous(Ambiguity::UnknownTarget);
        };
        let Some(task) = self.tasks.get(&tkey) else {
            return ApplyOutcome::Ambiguous(Ambiguity::UnknownTarget);
        };
        if !task.live {
            return ApplyOutcome::IgnoredStale;
        }
        // SEM-17/invariant 7: an event older than the task's birth belongs
        // to a previous generation, never the current one. An unknown time
        // carries no ordering evidence, so it cannot be judged stale here.
        if let Some(ts) = ts
            && ts < task.born_ts
        {
            return if self.has_retired_task(tid) {
                ApplyOutcome::IgnoredStale
            } else {
                ApplyOutcome::Ambiguous(Ambiguity::StaleGeneration)
            };
        }
        self.tasks.get_mut(&tkey).expect("task").live = false;
        changes.push(ProcessChange {
            kind: ChangeKind::TaskRetired,
            cause: ChangeCause::ObservedEvent {
                handle,
                cursor: None,
                boundary: None,
            },
            evidence: IdentityEvidence::Weak,
            key: Some(pkey),
            revision: 0,
            ordinal: 0,
            terminal: None,
        });
        // SEM-09A: only complete task coverage may infer process exit.
        if self.node_mut(pkey).task_coverage == TaskCoverage::Complete {
            self.node_mut(pkey).live_tasks -= 1;
            if self.node_mut(pkey).live_tasks == 0 {
                self.retire(handle, pkey, RetireReason::LastTaskExited, changes);
            }
        }
        ApplyOutcome::Applied
    }

    fn apply_process_exit(
        &mut self,
        handle: SourceId,
        _tid: Tid,
        tgid: Tgid,
        ts: Option<u64>,
        changes: &mut Vec<ProcessChange>,
    ) -> ApplyOutcome {
        match self.current.get(&tgid).copied() {
            Some(pkey) => {
                let Some(node) = self.nodes.get(&pkey) else {
                    return ApplyOutcome::Ambiguous(Ambiguity::UnknownTarget);
                };
                // SEM-17/invariant 7: an exit event older than the
                // generation's birth is a late old-generation event. An
                // unknown time carries no ordering evidence.
                if let Some(ts) = ts
                    && ts < node.born_ts
                {
                    return if self.tombstones.iter().any(|t| t.tgid == tgid) {
                        ApplyOutcome::IgnoredStale
                    } else {
                        ApplyOutcome::Ambiguous(Ambiguity::StaleGeneration)
                    };
                }
                self.retire(handle, pkey, RetireReason::ObservedExit, changes);
                ApplyOutcome::Applied
            }
            None => {
                if self.tombstones.iter().any(|t| t.tgid == tgid) {
                    ApplyOutcome::IgnoredStale
                } else {
                    ApplyOutcome::Ambiguous(Ambiguity::UnknownTarget)
                }
            }
        }
    }

    fn retire(
        &mut self,
        handle: SourceId,
        pkey: ProcessKey,
        reason: RetireReason,
        changes: &mut Vec<ProcessChange>,
    ) {
        let node = self.nodes.get(&pkey).expect("live node");
        let tgid = node.tgid;
        let image_epoch = node.image_epoch;
        let lineage = node.lineage_parent;
        let current_parent = node.current_parent;
        // Ordered child list via the reused scratch (zero-alloc paths).
        self.scratch.children.clear();
        self.scratch.children.extend(node.children.iter().copied());
        self.scratch.children.sort();
        let children = std::mem::take(&mut self.scratch.children);
        // The generation is gone, so its tasks are gone too (invariant 5).
        self.scratch.tasks.clear();
        self.scratch.tasks.extend(node.known_tasks.iter().copied());
        let tasks = std::mem::take(&mut self.scratch.tasks);
        for tkey in tasks {
            if let Some(t) = self.tasks.get_mut(&tkey) {
                t.live = false;
            }
        }
        if let Some(parent) = self.nodes.get(&pkey).and_then(|n| n.current_parent)
            && let Some(parent_node) = self.nodes.get_mut(&parent)
        {
            parent_node.children.retain(|c| *c != pkey);
        }
        self.current.remove(&tgid);
        self.node_mut(pkey).live = false;
        for child in &children {
            // Current parent goes stale; creation lineage preserved (SEM-11).
            // A child that no longer resolves (mid-migration/corrupt state)
            // is skipped defensively (M-06).
            let Some(cn) = self.nodes.get_mut(child) else {
                continue;
            };
            let stale = cn.current_parent.is_some();
            cn.current_parent = None;
            cn.parent_provenance = Some(EdgeProvenance::Unresolved);
            if stale {
                changes.push(ProcessChange {
                    kind: ChangeKind::ParentEdgeChanged,
                    cause: ChangeCause::ObservedEvent {
                        handle,
                        cursor: None,
                        boundary: None,
                    },
                    evidence: IdentityEvidence::Weak,
                    key: Some(*child),
                    revision: 0,
                    ordinal: 0,
                    terminal: None,
                });
            }
        }
        self.scratch.children = children;
        match self.config.history {
            crate::core::HistoryPolicy::None => {
                self.tombstones.push_back(Tombstone {
                    key: pkey,
                    tgid,
                    image_epoch,
                    boundary: self.last_event_ts,
                    reason,
                    creation_parent: lineage,
                    current_parent,
                    source: handle,
                });
            }
            crate::core::HistoryPolicy::Count(limit) => {
                if limit == 0 {
                    // Identity-safety tombstones disabled entirely; late
                    // events become Ambiguous instead of IgnoredStale.
                } else {
                    while self.tombstones.len() >= limit {
                        if let Some(evicted) = self.tombstones.pop_front() {
                            self.push_pruned(evicted.tgid, limit);
                        }
                    }
                    self.tombstones.push_back(Tombstone {
                        key: pkey,
                        tgid,
                        image_epoch,
                        boundary: self.last_event_ts,
                        reason,
                        creation_parent: lineage,
                        current_parent,
                        source: handle,
                    });
                }
            }
        }
        changes.push(ProcessChange {
            kind: ChangeKind::ProcessRetired,
            cause: match reason {
                RetireReason::ObservedExit | RetireReason::LastTaskExited => {
                    ChangeCause::ObservedEvent {
                        handle,
                        cursor: None,
                        boundary: None,
                    }
                }
                RetireReason::ReconcileConflict => ChangeCause::ReconcileDiff {
                    handle,
                    window: CaptureWindow {
                        from: None,
                        to: None,
                    },
                },
                RetireReason::SnapshotAbsent | RetireReason::Policy => {
                    ChangeCause::Policy(PolicyReason::ScopeExpired)
                }
            },
            evidence: IdentityEvidence::Weak,
            key: Some(pkey),
            revision: 0,
            ordinal: 0,
            terminal: Some(TerminalSummary {
                key: pkey,
                tgid,
                image_epoch,
                creation_parent: lineage,
                current_parent,
                terminal_boundary: Boundary {
                    ts: Some(self.last_event_ts),
                    cursor: None,
                    window: None,
                },
                reason,
            }),
        });
        // Return the retired node's inner sets to the reserve pool for
        // reuse by future nodes (E-03B).
        let node = self.nodes.get_mut(&pkey).expect("live node");
        let mut known = std::mem::take(&mut node.known_tasks);
        let mut children = std::mem::take(&mut node.children);
        known.clear();
        children.clear();
        self.known_task_sets.push_back(known);
        self.children_sets.push_back(children);
    }

    // ---- bootstrap publication (RUN-11, F-03 step 6) ----

    /// Mark the tracker ready: only ever called on a candidate that will be
    /// published; a failed bootstrap never exposes this state (F-03A).
    pub fn mark_ready(&mut self) {
        self.initialization = Initialization::Ready;
    }

    /// Honest best-effort degradation (F-04): no reliable barrier exists,
    /// so the tracker must not claim full event continuity.
    pub fn note_best_effort(&mut self) {
        self.continuity = Continuity::BestEffort;
    }

    /// Polling-only honesty (SEM-20/I-19): a polling source is authoritative
    /// at snapshot moments but claims no event coverage between scans; call
    /// after each reconcile.
    pub fn note_point_in_time(&mut self) {
        self.continuity = Continuity::PointInTime;
    }

    /// Re-stamp a bootstrap's changes under a single published revision and
    /// set this tracker's counter to match (F-03 step 6, invariant 12).
    /// Called at handoff, while the candidate is still private.
    #[allow(clippy::ptr_arg)] // re-stamps the caller's change buffer
    pub fn republish(&mut self, changes: &mut Vec<ProcessChange>, published: u64) {
        self.revision = published;
        for (i, c) in changes.iter_mut().enumerate() {
            c.revision = published;
            c.ordinal = i as u32;
        }
    }

    // ---- snapshot reconcile (RUN-10, F-01/F-05A/F-06/F-07/F-10/F-11/F-12) ----

    /// Reconcile a snapshot (F-01): consumes only `SnapshotEntry` + meta,
    /// knows no `/proc`. Phases (F-05A): identity/tasks -> parent edges
    /// (order-independent) -> deaths (zombie residue + complete sweep) ->
    /// one commit revision. Partial coverage never retires unseen nodes
    /// (F-06); a stale window is rejected outright (F-11); zombie residue
    /// never resurrects an exited generation (F-12).
    pub fn reconcile_into<I>(
        &mut self,
        entries: I,
        meta: &SnapshotMeta,
        changes: &mut Vec<ProcessChange>,
    ) -> ReconcileReport
    where
        I: IntoIterator<Item = SnapshotEntry>,
    {
        let start = changes.len();
        // F-11: a snapshot whose window is not newer than the last committed
        // event must not overwrite newer state.
        if meta.window.to.is_some_and(|to| to <= self.last_event_ts) {
            return ReconcileReport::stale(start, self.revision);
        }
        let mut report = ReconcileReport::new(start, self.revision);
        if self.initialization == Initialization::Empty {
            self.initialization = Initialization::Bootstrapping;
        }
        // Phase 1: identities + tasks + collect edges (reused scratch).
        self.scratch.seen.clear();
        self.scratch.pending_edges.clear();
        self.scratch.zombie_retire.clear();
        for entry in entries {
            // F-12: zombie residue of a retired generation never resurrects
            // it; zombie entries only carry task-level evidence for live
            // processes.
            if entry.state == EntryState::Zombie && !self.current.contains_key(&entry.tgid) {
                continue;
            }
            report.entries_consumed += 1;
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
                            report.anomalies += 1;
                            self.retire(meta.source, k, RetireReason::ReconcileConflict, changes);
                            changes.push(ProcessChange {
                                kind: ChangeKind::Anomaly,
                                cause: ChangeCause::ReconcileDiff {
                                    handle: meta.source,
                                    window: meta.window,
                                },
                                evidence: IdentityEvidence::Weak,
                                key: Some(k),
                                revision: 0,
                                ordinal: 0,
                                terminal: None,
                            });
                            self.alloc_key(entry.tgid)
                        }
                    }
                }
                None => self.alloc_key(entry.tgid),
            };
            self.scratch.seen.insert(key);
            let is_new = !self.nodes.contains_key(&key);
            if is_new {
                // Take pre-allocated inner vectors from the reserve pool
                // (E-03B) when available.
                let known_tasks = self.known_task_sets.pop_front().unwrap_or_default();
                let children = self.children_sets.pop_front().unwrap_or_default();
                self.nodes.insert(
                    key,
                    ProcessNode {
                        key,
                        tgid: entry.tgid,
                        provisional: entry.start_ticks.is_none(),
                        image_epoch: 0,
                        start_ticks: entry.start_ticks,
                        born_ts: meta.window.to.unwrap_or(0),
                        lineage_parent: None,
                        current_parent: None,
                        parent_provenance: None,
                        metadata: None,
                        root: entry.ppid == Tgid(0),
                        children,
                        live: true,
                        task_coverage: TaskCoverage::Complete,
                        // A zombie entry is task-level death evidence: a new
                        // generation born from it has no live tasks and is
                        // retired by the zombie arm below (F-12).
                        live_tasks: if entry.state == EntryState::Zombie {
                            0
                        } else {
                            1
                        },
                        known_tasks,
                    },
                );
                self.current.insert(entry.tgid, key);
                report.appeared += 1;
                changes.push(ProcessChange {
                    kind: ChangeKind::ProcessAppeared,
                    cause: ChangeCause::ObservedSnapshot {
                        handle: meta.source,
                        window: meta.window,
                    },
                    evidence: IdentityEvidence::Weak,
                    key: Some(key),
                    revision: 0,
                    ordinal: 0,
                    terminal: None,
                });
            }
            self.scratch.pending_edges.push((key, entry.ppid));
            let tkey = TaskKey {
                domain: self.domain,
                tid: entry.tid,
                generation: key.generation,
            };
            match self.tasks.entry(tkey) {
                std::collections::hash_map::Entry::Vacant(vacant) => {
                    vacant.insert(TaskNode {
                        key: tkey,
                        leader: entry.tid.0 == entry.tgid.0,
                        live: entry.state != EntryState::Zombie,
                        born_ts: meta.window.to.unwrap_or(0),
                    });
                    self.node_mut(key).known_tasks.push(tkey);
                    if !is_new && entry.state != EntryState::Zombie {
                        self.node_mut(key).live_tasks += 1;
                    }
                    report.tasks_appeared += 1;
                }
                std::collections::hash_map::Entry::Occupied(mut task)
                    if entry.state == EntryState::Zombie && task.get().live =>
                {
                    // Snapshot zombie: task-level death evidence, never
                    // double-counted.
                    task.get_mut().live = false;
                    self.node_mut(key).live_tasks -= 1;
                    report.tasks_retired += 1;
                }
                _ => {}
            }
            // F-12: zombie never resurrects a confirmed-exited generation;
            // the retire is deferred until after edge resolution.
            if entry.state == EntryState::Zombie
                && self.node_mut(key).live_tasks == 0
                && self.node_mut(key).task_coverage == TaskCoverage::Complete
            {
                self.scratch.zombie_retire.push(key);
            }
        }
        // Phase 2 (F-05A): parent edges with all identities known; scan
        // order never decides the topology.
        let pending_edges = std::mem::take(&mut self.scratch.pending_edges);
        for (key, ppid) in pending_edges {
            let before = changes.len();
            self.attach_parent(key, ppid, meta.source, true, changes);
            report.edges_changed += changes.len() - before;
        }
        // Phase 3 (F-05A): deaths — zombie residue, then the sweep.
        let zombie_retire = std::mem::take(&mut self.scratch.zombie_retire);
        for key in zombie_retire {
            if self.nodes.get(&key).is_some_and(|n| n.live)
                && self.node_mut(key).live_tasks == 0
                && self.node_mut(key).task_coverage == TaskCoverage::Complete
            {
                let before = changes.len();
                self.retire(meta.source, key, RetireReason::SnapshotAbsent, changes);
                report.retired += changes.len() - before;
            }
        }
        if meta.coverage.complete() {
            self.scratch.unseen.clear();
            for (k, n) in self.nodes.iter() {
                if n.live && !self.scratch.seen.contains(k) {
                    self.scratch.unseen.push(*k);
                }
            }
            self.scratch.unseen.sort();
            let unseen = std::mem::take(&mut self.scratch.unseen);
            for k in unseen {
                let before = changes.len();
                self.retire(meta.source, k, RetireReason::SnapshotAbsent, changes);
                report.retired += retired_count(&changes[before..]);
            }
            self.coverage = Coverage::FullSystem;
            self.continuity = Continuity::Continuous;
        } else {
            self.coverage = Coverage::Partial(crate::core::PartialReason::Unspecified);
            self.continuity = Continuity::Gapped;
        }
        // One commit revision for the whole reconcile (F-05A step 5).
        self.bump();
        report.commit_revision = self.revision;
        for (i, c) in changes[start..].iter_mut().enumerate() {
            c.revision = report.commit_revision;
            c.ordinal = i as u32;
        }
        report.changes_appended = start..changes.len();
        report
    }

    /// Convenience: reconcile into a fresh change buffer.
    pub fn reconcile<I>(
        &mut self,
        entries: I,
        meta: &SnapshotMeta,
    ) -> (ReconcileReport, Vec<ProcessChange>)
    where
        I: IntoIterator<Item = SnapshotEntry>,
    {
        let mut changes = Vec::new();
        let report = self.reconcile_into(entries, meta, &mut changes);
        (report, changes)
    }

    // ---- no-grow capacity planning (E-03B) ----

    /// Read-only preview of the capacity needs of one observation.
    fn preview(&self, event: &LifecycleEvent) -> Needs {
        let mut n = Needs::default();
        match event {
            LifecycleEvent::Spawn {
                child_tid,
                child_tgid,
                parent_tgid,
                evidence,
                ..
            } => {
                let is_process = child_tid.0 == child_tgid.0;
                let mut create = None;
                let mut tombstone = false;
                if is_process {
                    match self.current.get(child_tgid).copied() {
                        None => create = Some(*child_tgid),
                        Some(k) => {
                            let node = self.nodes.get(&k);
                            if matches!(
                                (
                                    node.map(|x| x.provisional),
                                    node.and_then(|x| x.start_ticks)
                                ),
                                (Some(false), Some(_))
                            ) && matches!(evidence, IdentityEvidence::Strong(_))
                            {
                                // PID-reuse conflict: retire + fresh gen.
                                create = Some(*child_tgid);
                                tombstone = true;
                            }
                        }
                    }
                } else if !self.current.contains_key(child_tgid) {
                    create = Some(*child_tgid);
                }
                if let Some(tgid) = create {
                    n.create_node = true;
                    n.node_tgid = Some(tgid);
                    n.nodes = 1;
                    n.current = 1;
                    n.tasks = 1;
                    n.known_tasks = 1;
                    n.changes += 2; // ProcessAppeared + TaskAppeared
                } else if !is_process && let Some(k) = self.current.get(child_tgid).copied() {
                    // Thread fork into an existing group.
                    let tkey = TaskKey {
                        domain: self.domain,
                        tid: *child_tid,
                        generation: k.generation,
                    };
                    if !self.tasks.contains_key(&tkey) {
                        n.tasks = 1;
                        n.known_tasks = 1;
                        n.known_tasks_on = Some(k);
                        n.changes += 1; // TaskAppeared
                    }
                }
                if tombstone {
                    n.tombstones = 1;
                    if let Some(k) = self.current.get(child_tgid)
                        && let Some(old) = self.nodes.get(k)
                    {
                        n.changes += 1 + old.children.len(); // retire + child edges
                    }
                }
                // Parent edge: attach inserts into an existing parent's
                // children (cycle/repeat over-reservation is harmless).
                if let Some(parent) = self.current.get(parent_tgid).copied()
                    && self.nodes.get(&parent).is_some_and(|p| !p.provisional)
                {
                    n.children = 1;
                    n.children_on = Some(parent);
                    n.changes += 1; // ParentEdgeChanged
                }
            }
            LifecycleEvent::Exec { tid, .. } => {
                let Some((tkey, pkey)) = self.task_of(*tid) else {
                    return n;
                };
                if !self.tasks.get(&tkey).is_some_and(|t| t.live) {
                    return n;
                }
                let is_leader = self.tasks.get(&tkey).is_some_and(|t| t.leader);
                n.changes += 1; // ImageChanged
                if !is_leader {
                    n.current = 1; // TGID migration inserts a new index key
                    if let Some(other) = self.current.get(&Tgid(tid.0)).copied()
                        && other != pkey
                    {
                        n.tombstones = 1;
                        n.changes += 2; // ProcessRetired + Anomaly
                        if let Some(o) = self.nodes.get(&other) {
                            n.changes += o.children.len();
                        }
                    }
                }
            }
            LifecycleEvent::Exit {
                tid,
                scope: ExitScope::Task,
                ..
            } => {
                let Some((tkey, pkey)) = self.task_of(*tid) else {
                    return n;
                };
                if !self.tasks.get(&tkey).is_some_and(|t| t.live) {
                    return n;
                }
                n.changes += 1; // TaskRetired
                let complete = self
                    .nodes
                    .get(&pkey)
                    .is_some_and(|p| p.task_coverage == TaskCoverage::Complete);
                if complete && self.nodes.get(&pkey).is_some_and(|p| p.live_tasks == 1) {
                    n.tombstones = 1;
                    n.changes += 1;
                    if let Some(p) = self.nodes.get(&pkey) {
                        n.changes += p.children.len();
                    }
                }
            }
            LifecycleEvent::Exit {
                tgid,
                scope: ExitScope::Process,
                ..
            } => {
                let Some(pkey) = self.current.get(tgid).copied() else {
                    return n;
                };
                if !self.nodes.contains_key(&pkey) {
                    return n;
                }
                n.tombstones = 1;
                n.changes += 1;
                if let Some(p) = self.nodes.get(&pkey) {
                    n.changes += p.children.len();
                }
            }
            LifecycleEvent::ParentObserved { tgid, ppid, .. } => {
                let Some(pkey) = self.current.get(tgid).copied() else {
                    return n;
                };
                if let Some(parent) = self.current.get(ppid).copied()
                    && self.nodes.get(&parent).is_some_and(|p| !p.provisional)
                    && parent != pkey
                {
                    n.children = 1;
                    n.children_on = Some(parent);
                    n.changes = 1; // ParentEdgeChanged
                } else {
                    n.changes = 1; // anomaly change
                }
            }
        }
        n
    }

    /// Capacity check for one no-grow item: pure, never allocates, never
    /// mutates state (E-03B). Returns the missing resource.
    fn check_item(&self, needs: &Needs, changes: &Vec<ProcessChange>) -> Result<(), CapacityKind> {
        if needs.nodes > 0 && self.nodes.len() + needs.nodes > self.nodes.capacity() {
            return Err(CapacityKind::Processes);
        }
        if needs.current > 0 && self.current.len() + needs.current > self.current.capacity() {
            return Err(CapacityKind::Processes);
        }
        if needs.tasks > 0 && self.tasks.len() + needs.tasks > self.tasks.capacity() {
            return Err(CapacityKind::Tasks);
        }
        if needs.tombstones > 0
            && self.tombstones.len() + needs.tombstones > self.tombstones.capacity()
        {
            return Err(CapacityKind::Tombstones);
        }
        if needs.create_node && (self.known_task_sets.is_empty() || self.children_sets.is_empty()) {
            return Err(CapacityKind::Processes);
        }
        if needs.known_tasks > 0
            && let Some(k) = needs.known_tasks_on
            && let Some(n) = self.nodes.get(&k)
            && n.known_tasks.len() + needs.known_tasks > n.known_tasks.capacity()
        {
            return Err(CapacityKind::KnownTasks);
        }
        if needs.children > 0
            && let Some(k) = needs.children_on
            && let Some(n) = self.nodes.get(&k)
            && n.children.len() + needs.children > n.children.capacity()
        {
            return Err(CapacityKind::Children);
        }
        if needs.changes > 0 && changes.len() + needs.changes > changes.capacity() {
            return Err(CapacityKind::Changes);
        }
        Ok(())
    }

    // ---- helpers ----

    fn alloc_key(&mut self, tgid: Tgid) -> ProcessKey {
        let generation = Generation(self.next_gen);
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
    /// The owner is the process generation with the task's generation — a
    /// unique key (invariant 3), even when the retired owner's inner sets
    /// were returned to the reserve pool (E-03B).
    fn task_of(&self, tid: Tid) -> Option<(TaskKey, ProcessKey)> {
        let tkey = self
            .tasks
            .values()
            .filter(|t| t.key.tid == tid)
            .max_by_key(|t| (t.live, t.key.generation.0))?;
        let pkey = self
            .nodes
            .values()
            .find(|n| n.key.generation == tkey.key.generation)
            .map(|n| n.key)?;
        Some((tkey.key, pkey))
    }

    fn has_retired_task(&self, tid: Tid) -> bool {
        self.tasks.values().any(|t| t.key.tid == tid && !t.live)
    }

    /// Fixture/test hook (SEM-09A): declare partial task coverage so task
    /// counts cannot infer process exit (invariant 17). RUN-10's reconcile
    /// will set coverage from snapshots.
    pub fn set_task_coverage(&mut self, key: ProcessKey, coverage: TaskCoverage) {
        if let Some(n) = self.nodes.get_mut(&key) {
            n.task_coverage = coverage;
        }
    }

    // ---- queries (RUN-13 builds the full ReadView on top) ----

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn status(&self) -> StateStatus {
        StateStatus {
            initialization: self.initialization,
            coverage: self.coverage,
            continuity: self.continuity,
            membership: Assurance::Current,
            lineage: match self.continuity {
                Continuity::Continuous => Assurance::Current,
                Continuity::Gapped | Continuity::PointInTime | Continuity::BestEffort => {
                    Assurance::PointInTime
                }
                Continuity::SourceReset => Assurance::Stale,
            },
            freshness: crate::core::status::Freshness {
                last_event: if self.last_event_ts == 0 {
                    None
                } else {
                    Some(self.last_event_ts)
                },
                last_snapshot: None,
            },
            anomalies: self.anomalies,
        }
    }

    pub fn counts(&self) -> &OutcomeCounts {
        &self.counts
    }

    /// Current generation of a raw TGID; raw PIDs only ever resolve to the
    /// current generation (H-02).
    pub fn current(&self, tgid: Tgid) -> Option<ProcessKey> {
        self.current.get(&tgid).copied()
    }

    /// Node view by key: live or retired-but-retained nodes are both
    /// reachable; use `ProcessView::live` to distinguish (retired nodes
    /// stay in the map for identity safety and late-event guards).
    pub fn get(&self, key: ProcessKey) -> Option<ProcessView<'_>> {
        self.nodes.get(&key).map(|n| ProcessView { node: n })
    }

    /// Borrowed cold metadata (zero-copy) without the view wrapper.
    pub(crate) fn metadata_of(&self, key: ProcessKey) -> Option<&ProcessMetadata> {
        self.nodes.get(&key).and_then(|n| n.metadata.as_ref())
    }

    /// Borrowed exact-size children iterator (H-03), without the view
    /// wrapper so the `ReadView` can hand it out directly.
    pub(crate) fn children_iter(
        &self,
        key: ProcessKey,
    ) -> Option<impl ExactSizeIterator<Item = ProcessKey> + '_> {
        self.nodes.get(&key).map(|n| n.children.iter().copied())
    }

    pub fn live_count(&self) -> usize {
        self.nodes.values().filter(|n| n.live).count()
    }

    pub fn tombstone_count(&self) -> usize {
        self.tombstones.len()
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

    /// Debug invariant checker (D-07): post-mutation structural checks over
    /// the live indexes (invariants 1/2/3/5/6/10 + task ownership). Edge
    /// invariants 4/13 land with RUN-07; behavioral invariants are pinned by
    /// the semantic vectors.
    pub fn invariant_errors(&self) -> Vec<String> {
        let mut violations = Vec::new();

        // I1: at most one live generation per raw TGID.
        let mut live_per_tgid: HashMap<Tgid, usize> = HashMap::new();
        for key in self.live_keys() {
            if let Some(view) = self.get(key) {
                *live_per_tgid.entry(view.tgid()).or_insert(0) += 1;
            }
        }
        for (tgid, n) in live_per_tgid {
            if n > 1 {
                violations.push(format!("I1: {n} live generations for {tgid:?}"));
            }
        }

        // I2: the current index only points to live nodes of that TGID, and
        // live nodes and current-index entries coincide.
        for (tgid, key) in self.current_entries() {
            let Some(view) = self.get(key) else {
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
        for key in self.keys() {
            let Some(view) = self.get(key) else {
                continue;
            };
            let indexed = self.current(view.tgid()) == Some(key);
            if view.live() != indexed {
                violations.push(format!(
                    "I2: {key:?} live={} indexed={indexed}",
                    view.live()
                ));
            }
        }

        // I3: a generation is allocated at most once; tombstones share the
        // generation of their own retired node, so only distinct keys may
        // collide.
        let mut gens: HashMap<Generation, ProcessKey> = HashMap::new();
        for key in self.keys() {
            if let Some(previous) = gens.insert(key.generation, key)
                && previous != key
            {
                violations.push(format!("I3: generation {key:?} collides with {previous:?}"));
            }
        }
        for t in self.tombstones() {
            if let Some(previous) = gens.insert(t.key.generation, t.key)
                && previous != t.key
            {
                violations.push(format!("I3: generation {t:?} collides with {previous:?}"));
            }
        }

        // I4: current-parent edges are bidirectional and point to live nodes.
        for key in self.live_keys() {
            let Some(view) = self.get(key) else {
                continue;
            };
            if let Some(parent) = view.current_parent() {
                if parent == key {
                    violations.push(format!("I4: {key:?} is its own parent"));
                }
                let parent_live = self.get(parent).is_some_and(|p| p.live());
                if !parent_live {
                    violations.push(format!("I4: {key:?} -> dead parent {parent:?}"));
                }
                let reversed = self
                    .get(parent)
                    .is_some_and(|p| p.children().any(|c| c == key));
                if !reversed {
                    violations.push(format!("I4: {key:?} -> {parent:?} missing reverse edge"));
                }
            }
            for child in view.children() {
                let Some(cview) = self.get(child) else {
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

        // I5: each live task belongs to exactly one live process generation
        // (single pass over nodes, O(n)).
        let mut owners: HashMap<TaskKey, (usize, bool, bool)> = HashMap::new();
        for key in self.keys() {
            let Some(view) = self.get(key) else {
                continue;
            };
            for t in view.known_tasks() {
                let entry = owners.entry(t).or_insert((0, true, true));
                entry.0 += 1;
                entry.1 &= view.live();
                entry.2 &= key.generation == t.generation;
            }
        }
        for (tkey, live) in self.tasks() {
            if !live {
                continue;
            }
            match owners.get(&tkey) {
                Some((n, live_owner, gen_ok)) => {
                    if *n != 1 {
                        violations.push(format!("I5: task {tkey:?} owned by {n} processes"));
                    }
                    if !live_owner {
                        violations.push(format!("I5: live task {tkey:?} owned by dead process"));
                    }
                    if !gen_ok {
                        violations.push(format!("I5: task {tkey:?} generation mismatch"));
                    }
                }
                None => violations.push(format!("I5: live task {tkey:?} has no owner")),
            }
        }

        // I6/I17: with complete task coverage a live process has live tasks
        // left and the counter matches the known live task set.
        for key in self.live_keys() {
            let Some(view) = self.get(key) else {
                continue;
            };
            if view.task_coverage() == TaskCoverage::Complete {
                if view.live_tasks() == 0 {
                    violations.push(format!("I6: live {key:?} has zero live tasks"));
                }
                let counted = view
                    .known_tasks()
                    .filter(|t| self.tasks.get(t).is_some_and(|task| task.live))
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
        for t in self.tombstones() {
            if self.live_keys().any(|k| k == t.key) {
                violations.push(format!("I10: tombstone {t:?} still live"));
            }
            if self.current(t.tgid) == Some(t.key) {
                violations.push(format!("I10: tombstone {t:?} still current"));
            }
        }

        // I13: current-parent chains are acyclic (iterative walk, no recursion).
        for key in self.live_keys() {
            let mut seen: HashSet<ProcessKey> = HashSet::new();
            let mut cur = Some(key);
            while let Some(k) = cur {
                if !seen.insert(k) {
                    violations.push(format!("I13: cycle through {key:?}"));
                    break;
                }
                cur = self.get(k).and_then(|v| v.current_parent());
            }
        }

        // Internal: known tasks exist in the task map (O(1) per reference
        // via the map itself).
        for key in self.keys() {
            let Some(view) = self.get(key) else {
                continue;
            };
            for t in view.known_tasks() {
                if !self.tasks.contains_key(&t) {
                    violations.push(format!("T: {key:?} references unknown task {t:?}"));
                }
                if t.generation != key.generation {
                    violations.push(format!("T: {key:?} holds foreign task {t:?}"));
                }
            }
        }

        violations
    }
}

/// Borrowed view of a live process generation (RUN-13 builds the full
/// `ReadView` on top of this).
pub struct ProcessView<'a> {
    node: &'a ProcessNode,
}

impl<'a> ProcessView<'a> {
    pub fn key(&self) -> ProcessKey {
        self.node.key
    }
    pub fn tgid(&self) -> Tgid {
        self.node.tgid
    }
    pub fn image_epoch(&self) -> u32 {
        self.node.image_epoch
    }
    pub fn provisional(&self) -> bool {
        self.node.provisional
    }
    pub fn start_ticks(&self) -> Option<StartTicks> {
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
    pub fn children(&self) -> impl ExactSizeIterator<Item = ProcessKey> + 'a {
        self.node.children.iter().copied()
    }
    pub fn is_root(&self) -> bool {
        self.node.root
    }
    /// Borrowed cold metadata (zero-copy).
    pub fn metadata(&self) -> Option<&ProcessMetadata> {
        self.node.metadata.as_ref()
    }
    pub fn live(&self) -> bool {
        self.node.live
    }
    pub fn task_coverage(&self) -> TaskCoverage {
        self.node.task_coverage
    }
    pub fn live_tasks(&self) -> usize {
        self.node.live_tasks
    }
    pub fn known_tasks(&self) -> impl Iterator<Item = TaskKey> + 'a {
        self.node.known_tasks.iter().copied()
    }
}

impl SeenKey {
    fn of(event: &LifecycleEvent) -> Self {
        let meta = match event {
            LifecycleEvent::Spawn { meta, .. }
            | LifecycleEvent::Exec { meta, .. }
            | LifecycleEvent::Exit { meta, .. }
            | LifecycleEvent::ParentObserved { meta, .. } => meta,
        };
        match meta.cursor {
            Some(_) => SeenKey::Cursor(meta.src, meta.cursor),
            None => SeenKey::Content(meta.src, content_fingerprint(event)),
        }
    }
}

/// Deterministic FNV-1a fingerprint of the identity-relevant payload
/// (SEM-17: "same evidence content" = duplicate for cursor-less sources).
fn content_fingerprint(event: &LifecycleEvent) -> u64 {
    const OFFSET: u64 = 0xcbf29ce484222325;
    const PRIME: u64 = 0x100000001b3;
    fn fold(mut h: u64, v: u64) -> u64 {
        for b in v.to_le_bytes() {
            h ^= b as u64;
            h = h.wrapping_mul(PRIME);
        }
        h
    }
    let (tag, a, b, c, d, e, f) = match event {
        LifecycleEvent::Spawn {
            child_tid,
            child_tgid,
            parent_tid,
            parent_tgid,
            evidence,
            ..
        } => (
            1u64,
            child_tid.0 as u64,
            child_tgid.0 as u64,
            parent_tid.0 as u64,
            parent_tgid.0 as u64,
            evidence_tag(evidence),
            0,
        ),
        LifecycleEvent::Exec { tid, tgid, .. } => (2, tid.0 as u64, tgid.0 as u64, 0, 0, 0, 0),
        LifecycleEvent::Exit {
            tid, tgid, scope, ..
        } => (
            3,
            tid.0 as u64,
            tgid.0 as u64,
            match scope {
                ExitScope::Task => 0u64,
                ExitScope::Process => 1u64,
            },
            0,
            0,
            0,
        ),
        LifecycleEvent::ParentObserved { tgid, ppid, .. } => {
            (4, tgid.0 as u64, ppid.0 as u64, 0, 0, 0, 0)
        }
    };
    let mut h = OFFSET;
    for v in [tag, a, b, c, d, e, f] {
        h = fold(h, v);
    }
    h
}

fn evidence_tag(evidence: &IdentityEvidence) -> u64 {
    match evidence {
        IdentityEvidence::Strong(StartTicks(t)) => 1 ^ t.wrapping_shl(1),
        IdentityEvidence::Weak => 2,
    }
}

impl LifecycleEvent {
    pub(crate) fn timestamp(&self) -> Option<u64> {
        let meta: &EventMeta = match self {
            LifecycleEvent::Spawn { meta, .. }
            | LifecycleEvent::Exec { meta, .. }
            | LifecycleEvent::Exit { meta, .. }
            | LifecycleEvent::ParentObserved { meta, .. } => meta,
        };
        meta.timestamp
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::input::{ClockDomain, EventMeta, SourceId};
    use crate::core::{HistoryPolicy, TrackerConfig};

    fn fork_obs(cursor: u64, ts: u64, tid: u32, tgid: u32, ticks: u64) -> LifecycleEvent {
        LifecycleEvent::Spawn {
            meta: EventMeta {
                src: SourceId(1),
                epoch: 0,
                timestamp: Some(ts),
                clock: ClockDomain::BootMonotonic,
                cursor: Some(cursor),
            },
            child_tid: Tid(tid),
            child_tgid: Tgid(tgid),
            parent_tid: Tid(1),
            parent_tgid: Tgid(1),
            evidence: IdentityEvidence::Strong(StartTicks(ticks)),
        }
    }

    fn tracker() -> ProcessTracker {
        ProcessTracker::new(TrackerConfig {
            domain: DomainId(1),
            history: HistoryPolicy::Count(2),
            stop: StopPolicy::Continue,
        })
    }

    #[test]
    fn outcome_counts_track_every_apply() {
        let mut t = tracker();
        let (o, _) = t.apply(&fork_obs(1, 10, 100, 100, 1));
        assert_eq!(o, ApplyOutcome::Applied);
        let (o, _) = t.apply(&fork_obs(1, 10, 100, 100, 1));
        assert_eq!(o, ApplyOutcome::Duplicate);
        let (o, _) = t.apply(&LifecycleEvent::Exec {
            meta: EventMeta {
                src: SourceId(1),
                epoch: 0,
                timestamp: Some(10),
                clock: ClockDomain::BootMonotonic,
                cursor: Some(2),
            },
            tid: Tid(999),
            tgid: Tgid(999),
        });
        assert_eq!(
            o,
            ApplyOutcome::Ambiguous(crate::core::Ambiguity::UnknownTarget)
        );
        let c = t.counts();
        assert_eq!(c.applied, 1);
        assert_eq!(c.duplicate, 1);
        assert_eq!(c.ambiguous, 1);
        assert_eq!(c.ignored_stale, 0);
        assert_eq!(c.rejected, 0);
    }

    #[test]
    fn history_count_bounds_tombstones() {
        let mut t = tracker();
        t.apply(&fork_obs(1, 10, 100, 100, 1));
        t.apply(&fork_obs(2, 11, 200, 200, 2));
        t.apply(&fork_obs(3, 12, 300, 300, 3));
        // Three different strong-evidence reuses: each retires the old gen.
        t.apply(&fork_obs(4, 13, 100, 100, 4));
        t.apply(&fork_obs(5, 14, 200, 200, 5));
        t.apply(&fork_obs(6, 15, 300, 300, 6));
        assert_eq!(t.tombstone_count(), 2, "Count(2) keeps only two tombstones");
        assert!(t.invariant_errors().is_empty());
    }

    #[test]
    fn reserve_accepts_capacity_hints() {
        let mut t = tracker();
        t.reserve(1024, 2048, 64, 4096, 4);
        t.apply(&fork_obs(1, 10, 100, 100, 1));
        assert_eq!(t.live_count(), 1);
        assert!(t.invariant_errors().is_empty());
    }

    // ---- RUN-08 batch contract (E-03A) ----

    fn fork_obs2(cursor: u64, ts: u64, tid: u32, ticks: u64) -> LifecycleEvent {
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
            parent_tid: Tid(1),
            parent_tgid: Tgid(1),
            evidence: IdentityEvidence::Strong(StartTicks(ticks)),
        }
    }

    fn exec_obs(cursor: u64, ts: u64, tid: u32) -> LifecycleEvent {
        LifecycleEvent::Exec {
            meta: EventMeta {
                src: SourceId(1),
                epoch: 0,
                timestamp: Some(ts),
                clock: ClockDomain::BootMonotonic,
                cursor: Some(cursor),
            },
            tid: Tid(tid),
            tgid: Tgid(tid),
        }
    }

    #[test]
    fn batch_prefix_commit_and_single_revision() {
        let mut t = tracker();
        let mut changes = Vec::new();
        // One applied + one ambiguous + one applied: all changes share the
        // batch's single commit revision, ordinals in batch order.
        let events = [
            fork_obs2(1, 10, 100, 1),
            exec_obs(2, 11, 999),
            fork_obs2(3, 12, 200, 2),
        ];
        let report = t.apply_batch_into(events.iter().cloned(), &mut changes);
        assert!(report.completed());
        assert_eq!(report.consumed, 3);
        assert_eq!(report.applied, 2);
        assert_eq!(report.ambiguous, 1);
        assert_eq!(report.changes_appended, 0..changes.len());
        let rev = t.revision();
        assert_eq!(rev, 1, "one batch = one commit revision (E-03A)");
        for (i, c) in changes.iter().enumerate() {
            assert_eq!(c.revision, rev, "single commit revision (invariant 12)");
            assert_eq!(c.ordinal, i as u32, "ordinals in batch order");
        }
    }

    #[test]
    fn batch_all_non_applied_does_not_advance_revision() {
        let mut t = tracker();
        let mut changes = Vec::new();
        let events = [exec_obs(1, 10, 999), exec_obs(2, 11, 998)];
        let report = t.apply_batch_into(events.iter().cloned(), &mut changes);
        assert_eq!(report.ambiguous, 2);
        assert_eq!(t.revision(), 0, "no state change, no revision (E-03A)");
        assert!(changes.is_empty());
        assert_eq!(report.commit_revision, 0);
    }

    #[test]
    fn batch_duplicate_does_not_commit() {
        let mut t = tracker();
        let mut changes = Vec::new();
        let dup = fork_obs2(1, 10, 100, 1);
        let events = [dup.clone(), dup];
        let report = t.apply_batch_into(events.iter().cloned(), &mut changes);
        assert_eq!(report.applied, 1);
        assert_eq!(report.duplicate, 1);
        assert_eq!(
            t.revision(),
            1,
            "duplicate does not advance revision (invariant 18)"
        );
        assert_eq!(changes.len(), 2, "only the first fork produced changes");
        assert_eq!(t.counts().duplicate, 1);
    }

    #[test]
    fn stop_policy_stops_at_first_non_applied() {
        let mut t = tracker();
        t.config.stop = StopPolicy::StopOnFirstNonApplied;
        let mut changes = Vec::new();
        let events = [
            fork_obs2(1, 10, 100, 1),
            exec_obs(2, 11, 999),
            fork_obs2(3, 12, 200, 2),
        ];
        let report = t.apply_batch_into(events.iter().cloned(), &mut changes);
        assert_eq!(report.consumed, 2, "stopped at the first non-applied item");
        assert_eq!(report.stop_index, Some(2));
        assert_eq!(report.stop_reason, Some(StopReason::StopPolicy));
        assert!(!report.completed());
        // The prefix (first item) is fully committed.
        assert_eq!(t.current(Tgid(100)), Some(self::tests::key_of(&t, 100)));
        assert_eq!(t.revision(), 1);
    }

    fn key_of(t: &ProcessTracker, tgid: u32) -> ProcessKey {
        t.current(Tgid(tgid)).expect("current")
    }

    #[test]
    fn fallible_batch_stops_on_decode_error() {
        let mut t = tracker();
        let mut changes = Vec::new();
        let events: Vec<Result<LifecycleEvent, &str>> = vec![
            Ok(fork_obs2(1, 10, 100, 1)),
            Err("decode failed"),
            Ok(fork_obs2(3, 12, 200, 2)),
        ];
        let report = t.apply_fallible_batch_into(events.iter().cloned(), &mut changes);
        assert_eq!(report.consumed, 1);
        assert_eq!(report.stop_index, Some(1));
        assert_eq!(report.stop_reason, Some(StopReason::DecodeError));
        assert_eq!(t.revision(), 1, "only the prefix committed");
        assert!(
            t.current(Tgid(200)).is_none(),
            "item after the error never applied"
        );
    }

    #[test]
    fn no_grow_matches_grow_and_stops_on_capacity() {
        // Same input through grow and no-grow paths: identical final state.
        let mut a = tracker();
        let mut b = tracker();
        a.reserve(512, 512, 8, 4096, 4);
        b.reserve(512, 512, 8, 4096, 4);
        let events: Vec<LifecycleEvent> = (0..64u64)
            .flat_map(|i| {
                vec![
                    fork_obs2(i * 3 + 1, 10 + i, (100 + i % 32) as u32, 1 + i),
                    exec_obs(i * 3 + 2, 11 + i, (100 + i % 32) as u32),
                ]
            })
            .collect();
        let mut ca = Vec::new();
        let mut cb = Vec::with_capacity(512);
        let ra = a.apply_batch_into(events.iter().cloned(), &mut ca);
        let rb = b.try_apply_batch_into_no_grow(events.iter().cloned(), &mut cb);
        assert!(ra.completed());
        assert!(rb.completed(), "reserved capacity must cover the workload");
        assert_eq!(a.revision(), b.revision());
        assert_eq!(a.live_count(), b.live_count());
        assert_eq!(a.tombstone_count(), b.tombstone_count());
        let mut ka: Vec<_> = a.keys().collect();
        let mut kb: Vec<_> = b.keys().collect();
        ka.sort();
        kb.sort();
        assert_eq!(ka, kb, "no-grow must reproduce the grow state");
        assert!(a.invariant_errors().is_empty());
        assert!(b.invariant_errors().is_empty());

        // Undersized reserve: the no-grow batch stops with the resource.
        let mut c = tracker();
        c.reserve(0, 0, 0, 0, 0);
        let mut cc = Vec::new();
        let rc = c.try_apply_batch_into_no_grow(events.iter().cloned(), &mut cc);
        assert_eq!(rc.consumed, 0, "first item already needs capacity");
        assert_eq!(
            rc.stop_reason,
            Some(StopReason::CapacityExhausted(CapacityKind::Processes))
        );
        assert_eq!(rc.stop_index, Some(0));
        assert_eq!(c.revision(), 0, "no partial mutation from the stopped item");
        assert!(c.invariant_errors().is_empty());
    }

    // ---- RUN-12 history (G-01/G-02/G-04/G-05/G-07/G-07A) ----

    fn process_exit_obs(cursor: u64, ts: u64, tid: u32) -> LifecycleEvent {
        LifecycleEvent::Exit {
            scope: ExitScope::Process,
            meta: EventMeta {
                src: SourceId(1),
                epoch: 0,
                timestamp: Some(ts),
                clock: ClockDomain::BootMonotonic,
                cursor: Some(cursor),
            },
            tid: Tid(tid),
            tgid: Tgid(tid),
        }
    }

    #[test]
    fn history_none_keeps_identity_safety() {
        // SEM-23 / RUN-12 gate: with HistoryPolicy::None, late events still
        // never hit the new generation.
        let mut t = ProcessTracker::new(TrackerConfig {
            domain: DomainId(1),
            history: HistoryPolicy::None,
            stop: StopPolicy::Continue,
        });
        t.apply(&fork_obs2(1, 10, 100, 1));
        t.apply(&process_exit_obs(2, 20, 100));
        t.apply(&fork_obs2(3, 30, 100, 2));
        // Late old-generation exit (ts before the new gen's birth).
        let (outcome, _) = t.apply(&process_exit_obs(4, 15, 100));
        assert_eq!(outcome, ApplyOutcome::IgnoredStale);
        assert!(t.current(Tgid(100)).is_some(), "new generation untouched");
        assert_eq!(
            t.history_lookup(Tgid(100)),
            HistoryLookup::Live(self::key_of(&t, 100))
        );
        assert_eq!(
            t.tombstone_count(),
            1,
            "None keeps unbounded identity tombstones"
        );
        assert!(t.invariant_errors().is_empty());
    }

    #[test]
    fn history_count_bounds_and_distinguishes_lookups() {
        // G-04/G-07A: bounded count caps tombstones; the lookup separates
        // KnownExited (within retention), HistoryPruned (evicted) and
        // NeverKnown.
        let mut t = tracker(); // Count(2)
        t.apply(&fork_obs2(1, 10, 100, 1));
        t.apply(&fork_obs2(2, 11, 200, 2));
        t.apply(&fork_obs2(3, 12, 300, 3));
        t.apply(&process_exit_obs(4, 13, 100));
        t.apply(&process_exit_obs(5, 14, 200));
        t.apply(&process_exit_obs(6, 15, 300));
        assert_eq!(t.tombstone_count(), 2, "bounded to Count(2)");
        // 100 exited first -> evicted (pruned marker); 200/300 retained.
        assert_eq!(t.history_lookup(Tgid(100)), HistoryLookup::HistoryPruned);
        assert!(matches!(
            t.history_lookup(Tgid(200)),
            HistoryLookup::KnownExited(_)
        ));
        assert_eq!(t.history_lookup(Tgid(999)), HistoryLookup::NeverKnown);
        // The retained tombstone is queryable; the pruned one is not.
        let key200 = match t.history_lookup(Tgid(200)) {
            HistoryLookup::KnownExited(k) => k,
            _ => panic!("expected KnownExited"),
        };
        assert!(t.history_get(key200).is_some(), "retained key queryable");
        assert_eq!(t.history_get(key200).expect("tombstone").tgid, Tgid(200));
        // History state stays bounded under churn.
        t.apply(&fork_obs2(6, 15, 400, 4));
        t.apply(&process_exit_obs(7, 16, 300));
        t.apply(&fork_obs2(8, 17, 500, 5));
        t.apply(&process_exit_obs(9, 18, 400));
        assert_eq!(t.tombstone_count(), 2);
        assert!(t.invariant_errors().is_empty());
    }

    #[test]
    fn history_get_returns_none_for_live_and_never_known() {
        let mut t = tracker();
        t.apply(&fork_obs2(1, 10, 100, 1));
        t.apply(&process_exit_obs(2, 20, 100));
        t.apply(&fork_obs2(3, 30, 200, 2));
        // 100 is dead: history_get returns its tombstone.
        let exited_key = match t.history_lookup(Tgid(100)) {
            HistoryLookup::KnownExited(k) => k,
            _ => panic!("expected KnownExited"),
        };
        assert_eq!(
            t.history_get(exited_key).expect("tombstone").tgid,
            Tgid(100)
        );
        // 200 is live: history_get is None (get is the live path).
        let live_key = self::key_of(&t, 200);
        assert!(
            t.history_get(live_key).is_none(),
            "live keys are not history"
        );
        // 999 never existed.
        assert_eq!(t.history_lookup(Tgid(999)), HistoryLookup::NeverKnown);
        assert!(t.history_get(exited_key).is_some());
    }

    #[test]
    fn compact_history_trims_and_marks_pruned() {
        // G-05: explicit compaction only affects history, never live
        // topology (invariant 10).
        let mut t = tracker();
        t.apply(&fork_obs2(1, 10, 100, 1));
        t.apply(&fork_obs2(2, 11, 200, 2));
        t.apply(&process_exit_obs(3, 12, 100));
        t.apply(&process_exit_obs(4, 13, 200));
        assert_eq!(t.tombstone_count(), 2);
        let pruned = t.compact_history(0);
        assert_eq!(pruned, 2);
        assert_eq!(t.tombstone_count(), 0);
        assert_eq!(t.history_lookup(Tgid(100)), HistoryLookup::HistoryPruned);
        assert_eq!(t.history_lookup(Tgid(200)), HistoryLookup::HistoryPruned);
        assert_eq!(t.live_count(), 0, "compaction never touches live");
        assert!(t.invariant_errors().is_empty());
    }

    fn fork_parented(cursor: u64, ts: u64, tid: u32, parent: u32) -> LifecycleEvent {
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

    #[test]
    fn history_lineage_walks_creation_parents() {
        let mut t = ProcessTracker::new(TrackerConfig {
            domain: DomainId(1),
            history: HistoryPolicy::Count(16),
            stop: StopPolicy::Continue,
        });
        // chain: 1 <- 100 <- 200 (creation lineage via fork parents).
        t.apply(&fork_parented(1, 10, 1, 0));
        t.apply(&fork_parented(2, 11, 100, 1));
        t.apply(&fork_parented(3, 12, 200, 100));
        // Retire the whole chain.
        t.apply(&process_exit_obs(4, 13, 200));
        t.apply(&process_exit_obs(5, 14, 100));
        t.apply(&process_exit_obs(6, 15, 1));
        let key200 = match t.history_lookup(Tgid(200)) {
            HistoryLookup::KnownExited(k) => k,
            _ => panic!("expected KnownExited"),
        };
        let lineage = t.history_lineage(key200);
        assert_eq!(lineage.len(), 3, "200 -> 100 -> 1");
        assert_eq!(lineage[0], key200);
        assert_eq!(lineage[1].tgid, Tgid(100));
        assert_eq!(lineage[2].tgid, Tgid(1));
    }

    #[test]
    fn lineage_chain_crosses_a_retired_parent() {
        let mut t = ProcessTracker::new(TrackerConfig {
            domain: DomainId(1),
            history: HistoryPolicy::Count(16),
            stop: StopPolicy::Continue,
        });
        t.apply(&fork_parented(1, 10, 1, 0));
        t.apply(&fork_parented(2, 11, 100, 1));
        t.apply(&fork_parented(3, 12, 200, 100));
        let root = self::key_of(&t, 1);
        let parent = self::key_of(&t, 100);
        let child = self::key_of(&t, 200);
        // The parent exits while the child stays live: its tombstone keeps
        // the creation-parent edge, so the child's lineage still reaches both.
        t.apply(&process_exit_obs(4, 13, 100));
        let (chain, end) = t.lineage_chain(child);
        assert_eq!(chain, vec![child, parent, root]);
        assert_eq!(end, ChainEnd::Root);
    }

    #[test]
    fn lineage_chain_stops_when_a_parent_tombstone_is_evicted() {
        let mut t = ProcessTracker::new(TrackerConfig {
            domain: DomainId(1),
            history: HistoryPolicy::Count(1),
            stop: StopPolicy::Continue,
        });
        t.apply(&fork_parented(1, 10, 1, 0));
        t.apply(&fork_parented(2, 11, 100, 1));
        t.apply(&fork_parented(3, 12, 200, 100));
        let child = self::key_of(&t, 200);
        t.apply(&process_exit_obs(4, 13, 100));
        // Push the parent's tombstone out of the Count(1) budget.
        t.apply(&fork_parented(5, 14, 300, 1));
        t.apply(&process_exit_obs(6, 15, 300));
        let (chain, end) = t.lineage_chain(child);
        assert_eq!(chain, vec![child]);
        assert_eq!(end, ChainEnd::HistoryEvicted);
    }

    #[test]
    fn unknown_exit_timestamp_does_not_make_the_event_stale() {
        let mut t = tracker();
        t.apply(&fork_parented(1, 10, 100, 1));
        let exit = LifecycleEvent::Exit {
            scope: ExitScope::Process,
            meta: EventMeta {
                src: SourceId(1),
                epoch: 0,
                timestamp: None,
                clock: ClockDomain::BootMonotonic,
                cursor: Some(2),
            },
            tid: Tid(100),
            tgid: Tgid(100),
        };
        let (outcome, _) = t.apply(&exit);
        assert_eq!(outcome, ApplyOutcome::Applied);
        assert_eq!(t.current(Tgid(100)), None);
        assert!(matches!(
            t.history_lookup(Tgid(100)),
            HistoryLookup::KnownExited(_)
        ));
    }

    #[test]
    fn exit_removes_from_live_view_and_children() {
        // G-01: after exit, live len and children exclude the node.
        let mut t = tracker();
        t.apply(&fork_obs2(1, 10, 100, 1));
        t.apply(&fork_obs2(2, 11, 200, 1));
        t.apply(&process_exit_obs(3, 12, 200));
        assert_eq!(t.live_count(), 1);
        let root = self::key_of(&t, 100);
        assert!(
            !t.get(root)
                .expect("root")
                .children()
                .any(|c| c.tgid == Tgid(200)),
            "children index excludes the exited node"
        );
        assert_eq!(
            t.current(Tgid(200)),
            None,
            "current index excludes the exited node"
        );
    }
}
