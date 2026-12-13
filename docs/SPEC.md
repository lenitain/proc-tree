# proc-tree specification

`ProcessTracker` accepts four input protocols and exposes one committed view through `ReadView`. Event batches and accepted reconciles commit revisions; metadata does not, and health commits only when it changes continuity. Field tables and enum shapes belong to [PROTOCOL](PROTOCOL.md); the state transitions behind them belong to [DESIGN](DESIGN.md).

## Terms

A **process generation** is one observed life of a TGID. A generation starts when a spawn, a thread-group spawn, or a snapshot introduces a TGID that has no current generation, and ends when the tracker retires it. A **task** is a Linux task identified by TID; it belongs to exactly one process generation.

A `ProcessKey` is `(DomainId, Tgid, Generation)`. A `TaskKey` is `(DomainId, Tid, Generation)`. A tracker instance is bound to one `DomainId` from `TrackerConfig`; inputs carry no domain of their own, and one tracker does not merge two domains.

A **source** is a `SourceId` returned by `register_source`. A **revision** is one committed topology version. A **batch** is one call to `apply_batch_into` and its variants; a batch commits at most one revision. A **reconcile** is one snapshot application and always commits one revision when it is accepted.

## Feed the tracker

| Input | Entry points | Committed effect |
|---|---|---|
| `LifecycleEvent` | `apply`, `apply_batch_into`, `apply_fallible_batch_into`, `try_apply_batch_into_no_grow`, `apply_events`, `SharedProcessTracker` | Appearances, retirements, parent edges, image epochs, task membership |
| `SnapshotEntry` + `SnapshotMeta` | `reconcile`, `reconcile_into`, `BootstrapBuilder::build` | Snapshot calibration, appearances, zombie handling, complete-coverage sweeps |
| `ProcessMetadata` | `enrich` | `comm` and `uid` on one stored key; no revision |
| `SourceHealth` | `report_health` | Tracker-wide continuity; an optional `StateStatusChanged` change |

The caller owns source ordering. The tracker compares `cursor` values only to deduplicate one source's input and to detect a regression during bootstrap; it does not sort events from different sources, compare their clocks, or merge multiple sources into one total order.

`apply_events` returns a `BatchReport` and drops the `ProcessChange` list; use `apply_batch_into` or `apply` when the changes are needed. `apply` allocates a change vector for the single event and routes through the same batch engine.

## Lifecycle events

A `Spawn` is a process spawn when `child_tid == child_tgid` and a thread spawn otherwise. A process spawn creates a process generation and its first task; a thread spawn adds a task to the parent TGID's current generation, creating a provisional group if that generation is not known yet. The parent edge is resolved through `parent_tgid`; `parent_tid` is carried for adapters but does not select the process parent.

`IdentityEvidence::Strong(StartTicks)` makes the generation comparable across gaps. `IdentityEvidence::Weak` cannot prove which generation a raw TGID belongs to, so a weak spawn for an already-confirmed generation returns `Ambiguous(NoIdentityEvidence)` instead of guessing the current one. A new weak spawn is accepted as a provisional generation with `provisional() == true`; a later strong event or snapshot with matching evidence upgrades it in place. A strong spawn with different start ticks retires the confirmed generation as `ReconcileConflict` and allocates a new one.

An `Exec` resolves the target task by `tid`. A leader exec keeps the process key and increments `image_epoch`; a non-leader exec makes that task the new leader, moves the process TGID to the task's TID while keeping the generation, and increments `image_epoch`. An exec for a retired task is `IgnoredStale`, and an exec older than the task's birth is `IgnoredStale` when a retired task with that TID exists, otherwise `Ambiguous(StaleGeneration)`. An untimestamped event carries no ordering evidence and is not judged stale by time.

An `Exit` with `scope: Task` retires one task. The process retires when complete task coverage reaches zero live tasks; with `TaskCoverage::Partial` the process stays live and no process retirement is inferred. An `Exit` with `scope: Process` retires the whole group regardless of task coverage. A task exit for an unknown live task is `Ambiguous(UnknownTarget)`; a process exit for a TGID that has a tombstone but no current generation is `IgnoredStale`.

`ParentObserved` updates the current parent of the target TGID's current generation. A parent that is not current stays `Unresolved`; the tracker never substitutes PID 1 for a missing parent. A `ParentObserved` for a TGID with no current generation is `IgnoredStale`.

Two events are duplicates when they share `(src, cursor)`, or, for cursor-less sources, `(src, content fingerprint)`. Duplicates do not advance the revision, do not advance `image_epoch`, and emit no change. Duplicate detection is tracker-wide and does not expire.

## Snapshots

`reconcile` consumes `SnapshotEntry` rows plus `SnapshotMeta`. A snapshot whose `window.to` is `Some(to)` with `to <=` the last committed event timestamp is rejected as stale: `ReconcileReport::rejected_stale` is true, no row is consumed, and no revision is committed. Every other accepted snapshot commits one revision, even when it produces no changes.

Coverage decides whether absence is evidence. `Coverage::FullSystem` and `Coverage::NamespaceScoped(_)` are complete and may retire live generations not present in the snapshot. `Coverage::Degraded` and `Coverage::Partial(_)` never retire unseen generations; they set the tracker's coverage to `Partial(Unspecified)` and continuity to `Gapped`. The specific `PartialReason` and the namespace domain stay with the adapter; the tracker stores only completeness.

A complete reconcile sweeps live generations absent from the snapshot; an incomplete reconcile leaves them live. Scan order does not decide topology; the phase order and sweep rules belong to [DESIGN](DESIGN.md#input-paths). A zombie row for a TGID with no current generation is skipped; a zombie row for a live process retires its task without resurrecting an already exited generation. `Stopped` rows are live; `EntryState::Dead` rows are currently inserted as live rows.

`ReconcileReport` counts consumed entries, appearances, retirements, task changes, edge changes, anomalies, and the committed revision. `retired` is retirement accounting rather than a count of `ProcessRetired` changes: the zombie path adds every change emitted by the retirement, including child `ParentEdgeChanged` changes, while the complete sweep counts only `ProcessRetired`. Read the change list when the exact kinds matter.

`BootstrapBuilder` adopts a snapshot without exposing a half-built tracker. The caller buffers events received before the snapshot, `build` reconciles the snapshot into a candidate, replays buffered events up to `window.to`, returns events after the barrier in `remaining`, and leaves the candidate unpublished. A missing barrier makes the replay best-effort and sets `BootstrapReport::best_effort`; a cursor regression within one source returns `BootstrapError::ReplayError`; an invalid window or a rejected snapshot returns `BootstrapError::ValidationFailed`. `SharedProcessTracker::bootstrap` performs the publication step and returns only the report.

## Metadata and health

`enrich(key, Some(metadata))` attaches `comm` and `uid`; `enrich(key, None)` clears them. Metadata never participates in identity, and an unknown key is ignored. The call does not commit a revision and emits no change.

`report_health` currently applies one tracker-wide continuity transition, regardless of the `SourceId` argument. `Gapped` and `Overrun` degrade `Continuous` to `Gapped`; `Reset` sets `SourceReset`; `Continuous` and `Unavailable` return `None` without changing state. A change is emitted only when the continuity value actually changes, and it carries `ChangeKind::StateStatusChanged` with a policy cause. The interval and overrun count are not retained.

## Query the topology

`tracker.view()` returns a `ReadView` pinned to one committed revision. Every query on that view observes the same revision, performs no I/O, and mutates nothing. `SharedProcessTracker::read()` returns a guard-bound `TrackerRead` with the same view and holds the read lock for the whole transaction.

`current(tgid)` resolves a raw TGID only to its live generation; a retired generation is reachable through `history_lookup` and `history_get`. `get(key)` returns a `ProcessView` for a live or retained retired generation; `live()` distinguishes them. `children(key)` returns an exact-size borrowed iterator, `metadata(key)` returns borrowed `ProcessMetadata`, and `export_owned(key)` copies numeric and edge state into an owned value without metadata.

`ancestors(key, AncestorMode::CurrentParent)` follows the mutable current-parent edge; `AncestorMode::CreationLineage` follows the immutable fork-time edge. `walk_ancestors` streams the chain and returns a `ChainEnd` (`Root`, `Missing`, `Cycle`, `HistoryEvicted`, `Stale`, or `OutsideDomain`). `lineage_chain` crosses retained tombstones and continues past a retired ancestor while its creation-parent link survives; use it when a live child's grandparent has exited. `descendants` and `descendants_into` walk children breadth-first with a caller-provided node cap; `descendant_of` walks current-parent edges upward.

`history_lookup(tgid)` distinguishes `Live`, `KnownExited(key)`, `HistoryPruned`, and `NeverKnown`. `history_get(key)` returns tombstone details for a retained key. `history_lineage(key)` walks creation parents through tombstones and stops at a live generation or a missing link. `compact_history(retain)` trims tombstones and records pruned TGIDs; it never touches live nodes.

`status()` returns the O(1) `StateStatus`: initialization, coverage, continuity, membership assurance, lineage assurance, freshness, and anomaly count. `revision()` is the current committed revision; `counts()` is the lifetime `OutcomeCounts`.

## Configure the tracker

| Field | Default | Meaning |
|---|---|---|
| `TrackerConfig::domain` | `DomainId(1)` | Domain stamped into every key |
| `TrackerConfig::history` | `HistoryPolicy::Count(16)` | Tombstone retention policy |
| `TrackerConfig::stop` | `StopPolicy::Continue` | Whether a batch stops on the first non-applied item |

`HistoryPolicy::None` keeps every tombstone with no bound. `HistoryPolicy::Count(n)` retains at most `n` tombstones and records evicted TGIDs as `HistoryPruned`; `Count(0)` stores no tombstones, so a late event that would have been `IgnoredStale` can become `Ambiguous`. The default `Count(16)` is a memory bound, not a retention guarantee for user-visible history.

`StopPolicy::Continue` counts a non-applied item and continues. `StopPolicy::StopOnFirstNonApplied` stops after that item; `BatchReport::stop_index` is the first unconsumed index and `stop_reason` is `StopPolicy`. `apply_fallible_batch_into` stops before a decode error with `StopReason::DecodeError`; `try_apply_batch_into_no_grow` stops before an item whose capacity cannot be met with `StopReason::CapacityExhausted`.

`reserve(processes, tasks, history, events, inner_capacity)` pre-reserves the node map, current index, task map, tombstone ring, and dedupe set, and preallocates `processes` empty `known_tasks` and `children` vectors with `inner_capacity` slots. The change output vector belongs to the caller; reserve it separately when using the no-grow path. With sufficient reservation, numeric spawn/exit batches perform no temporary heap allocation.

`register_source(capabilities)` appends a capability record and returns a zero-based `SourceId`; `source_capabilities(id)` reads it back. The record is not yet consulted by the decision table; see [Limits worth knowing](#limits-worth-knowing).

## Concurrent access

`SharedProcessTracker` owns a `std::sync::RwLock<Arc<ProcessTracker>>`. `read()` takes one read lock and returns a `TrackerRead` that dereferences to the tracker and keeps the revision pinned until the guard drops. `apply`, `apply_batch_into`, `try_apply_batch_into_no_grow`, and `reconcile_into` each take one write lock for the whole call.

`bootstrap` builds and validates the candidate outside the lock, then takes the write lock, marks the candidate ready, re-stamps its changes under the current revision plus one, and swaps it in. The build and the swap are not serialized against other writers, so callers must not apply events while a bootstrap is in flight. `bootstrap` returns `BootstrapReport` and drops the change list.

The lock is a `std::sync::RwLock`, not a writer-preferring lock. A continuous stream of short readers delays a writer; keep read transactions short and do not hold a `TrackerRead` across user work. A poisoned lock makes the wrapper panic with `lock poisoned`.

## Presentation

`present::write_pstree` streams `pid [comm]` lines with tree prefixes into a `fmt::Write` using an explicit stack; `pstree_string` allocates the result. `present::write_json` is available with the `print` feature and streams a nested JSON array without an intermediate `Vec<OwnedProcess>`. `PasswdResolver` reads `/etc/passwd` and can refresh; the core stores only numeric UID. `find_by_comm` scans live keys with an exact `comm` match and requires metadata to have been attached first.

## Limits worth knowing

- **The core is Linux-only.** Non-Linux builds emit `compile_error!("proc-tree only supports Linux")`.
- **`SourceCapabilities` is recorded but not enforced.** Identity decisions use the per-event `IdentityEvidence` and the `tid == tgid` test; `thread_granularity`, `order`, `clock`, and `metadata` are available through `source_capabilities` but do not change the decision table.
- **`Rejected` and `CrossSourceConflict` are reserved.** Current input paths produce `Applied`, `Duplicate`, `IgnoredStale`, and `Ambiguous(NoIdentityEvidence | StaleGeneration | UnknownTarget)`; no path emits `ApplyOutcome::Rejected`, `Ambiguity::CrossSourceConflict`, or a `RejectReason`.
- **Health is tracker-wide.** `report_health` ignores its `SourceId` argument, `Unavailable` has no effect, and gap intervals are not stored.
- **`StateStatus` is partial.** `membership` is always `Current`; `freshness.last_snapshot` is always `None`; a partial reconcile records `Coverage::Partial(Unspecified)` and discards the adapter's `PartialReason`. Use the adapter's `ScanResult` and `effective_coverage` for the reason.
- **`EntryState::Dead` rows are treated as live.** Only `Zombie` gets a death transition.
- **`export_owned` omits metadata.** Read `metadata(key)` while the view is alive if the owned value must carry it.
- **Task access is membership-only.** `live_tasks`, `known_tasks`, and `TaskCoverage` are exposed; there is no `TaskView` or task query surface.
- **There is no persistence and no connector.** The crate keeps no event log, opens no netlink socket, and does not merge multiple domains or sources.
- **`HistoryPolicy::None` is unbounded.** It retains every tombstone; use `Count(n)` or `compact_history` for a bounded process.
