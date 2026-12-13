# proc-tree design

`proc-tree` is one crate with four layers. Adapters normalize source-specific data into core types; the core owns the identity and topology state machine; `SharedProcessTracker` owns publication; `present` owns rendering. Field tables live in [PROTOCOL](PROTOCOL.md); caller procedures live in [SPEC](SPEC.md) and [INSTALL](INSTALL.md).

## Terms

A **process generation** is one allocated life of a raw TGID. It is the unit of identity, retirement, history, and query. A **task** is a Linux task inside one generation. A **source** is a registered capability record addressed by `SourceId`. A **revision** is one committed topology version. A **batch** is one event-application call that commits at most one revision. A **reconcile** is one snapshot calibration that commits exactly one revision when accepted.

**Evidence** is the tracker's reason to believe two observations describe the same generation. `IdentityEvidence::Strong(StartTicks)` is comparable within a domain; `IdentityEvidence::Weak` is only a raw PID/TGID observation and cannot resolve a conflict against a known generation.

**Coverage** says whether absence from a snapshot is evidence of exit; only `Coverage::FullSystem` and `Coverage::NamespaceScoped` are complete. **Continuity** says whether the tracker claims event coverage around a boundary; it is independent of coverage and of membership.

## Layers and ownership

```text
source layer                core layer                    consumer layer
procf::scan ───────┐
replay::apply ─────┼──▶ ProcessTracker ──▶ ReadView ──▶ present
LifecycleEvent ────┘         │                             SharedProcessTracker
                             └──▶ ProcessChange
                                  BatchReport / ReconcileReport
                                  StateStatus
```

| Layer | Owns | Does not own |
|---|---|---|
| Core (`src/core/`) | Nodes, current index, task membership, parent edges, tombstones, source table, revision, status, outcome counters | `/proc`, sockets, threads, locks, persistence, formatting, usernames |
| Adapters (`src/procf.rs`, `src/replay.rs`) | Source-specific reads and normalization into `SnapshotEntry`, `SnapshotMeta`, `LifecycleEvent`, `SourceHealth` | Identity decisions, revision commits, topology mutation |
| Shared wrapper (`src/shared.rs`) | `RwLock<Arc<ProcessTracker>>`, guard-bound read views, one write lock per transaction, bootstrap publication | Topology semantics, source parsing |
| Presentation (`src/present.rs`) | pstree, streaming JSON, UID resolution, `comm` search | Core state, identity, history policy |

Dependency direction is one-way: adapters and presentation depend on core types; the core never imports an adapter module, reads `/proc`, resolves a username, or serializes a response. The default feature set adds `procf` and `print`; `--no-default-features` leaves the core, the shared wrapper, and the non-JSON presentation functions.

Owning code: [ProcessTracker], [SharedProcessTracker], [ReadView].

## Identity

| Key | Components | Invariant |
|---|---|---|
| `ProcessKey` | `domain`, `tgid`, `generation` | The same raw TGID in two lives has two keys |
| `TaskKey` | `domain`, `tid`, `generation` | Every live task belongs to one process generation |

`ProcessTracker::alloc_key` takes the next value of a monotonic counter that starts at 1; the generation is never derived from a start time, event timestamp, or hash. The counter is never reused, including after the owning node is retired. A tracker is bound to one `DomainId`, so a key's domain component changes only when a caller constructs a different tracker.

A process spawn with `IdentityEvidence::Strong(ticks)` stores `start_ticks` and is confirmed. A spawn with `Weak` evidence is stored as provisional: `provisional() == true`, `start_ticks() == None`, and the key exists immediately. A later strong spawn with the same TID/TGID or a snapshot with start ticks upgrades the provisional node in place; it does not allocate a second key. A strong spawn whose ticks differ from a confirmed generation is PID reuse: the old generation retires with `RetireReason::ReconcileConflict` and a new generation takes the TGID.

Evidence also gates conflict resolution. A weak spawn for an already-confirmed generation returns `Ambiguous(NoIdentityEvidence)`; the tracker does not attach the event to the current generation. A weak spawn for an unknown TGID is accepted, because there is no current generation to guess against. Accepting unknown input is necessary for low-fidelity sources; guessing against a known identity would let a reused PID overwrite the wrong life.

`Exec` resolves its target by TID through the task map, not by the event's `tgid` field. A leader exec (`task.leader`) increments `image_epoch` once and keeps the key. A non-leader exec retires the old leader task, makes the exec'ing task the leader, moves the process TGID to that task's TID, keeps the generation, and increments `image_epoch`. If the new TGID already has a different live generation, that claimant retires as a `ReconcileConflict` and an `Anomaly` change is emitted before the migration. An exec for a retired task is `IgnoredStale`; an exec timestamped before the task's birth is `IgnoredStale` when a retired task with that TID exists, otherwise `Ambiguous(StaleGeneration)`; an event without a timestamp is not judged stale.

A `Task` exit marks the task dead and emits `TaskRetired`. It decrements `live_tasks` only when the process's `TaskCoverage` is `Complete`; the process retires with `LastTaskExited` when that count reaches zero. A `Process` exit retires the group directly and does not consult coverage. Retirement marks every known task dead, removes the TGID from the current index, clears each child's current parent to `Unresolved`, and appends a tombstone according to the history policy.

Owning code: [apply_fork], [apply_exec], [apply_task_exit], [retire].

## Topology

`ProcessTracker` stores a node map keyed by `ProcessKey`, a current index `Tgid -> ProcessKey`, a task map keyed by `TaskKey`, and a tombstone ring. The node map retains retired generations; `ProcessView::live()` distinguishes them, and `get(key)` can return a retired generation for history and late-event inspection. The current index contains only live keys.

Each node carries `children: Vec<ProcessKey>` and a `current_parent: Option<ProcessKey>` with `EdgeProvenance`. Attaching a parent first removes the key from the old parent's children, then appends it to the new parent's list; a re-affirmed edge emits no change. The list is a `Vec` rather than a set or `SmallVec`: real process trees have low fan-out, where `Vec` attach and iteration are several times faster; above fan-out 32–64 the linear `contains` cost dominates, and a star with thousands of children pays O(n) per attach.

A node has two parent concepts. `creation_parent` is set on the first resolved attach and never rewritten by PID reuse; `current_parent` follows observed PPID changes. A parent that is not in the current index leaves the edge `Unresolved` and, on the first attach, may copy the parent's tombstone key into `creation_parent`. A source-reported `ppid == 0` at creation marks the node as `root`; a later `ParentObserved` with `ppid == 0` does not set that flag, and the edge remains unresolved. The tracker never substitutes PID 1 for a missing parent.

Cycle input is rejected before the edge is attached: `attach_parent` walks current-parent edges upward and returns `true` when the proposed parent is a descendant of the child. The input edge is dropped, the node and its existing edge remain, the anomaly counter increments, and an `Anomaly` change is emitted. Query walks are independently cycle-guarded, so corrupt input cannot make `ancestors`, `descendants`, or `descendant_of` loop.

Owning code: [attach_parent], [ProcessView], [ReadView].

## Input paths

The core has four entry points: lifecycle events follow a decision table, snapshots calibrate membership, edges, and deaths, metadata has no continuity meaning, and health changes the status facet.

| Event | Target | Effect | Outcome |
|---|---|---|---|
| `Spawn`, new TGID, strong | Allocate key | Confirmed generation plus first task | `Applied` |
| `Spawn`, new TGID, weak | Allocate key | Provisional generation plus first task | `Applied` |
| `Spawn`, same strong ticks | Current generation | None | `Duplicate` |
| `Spawn`, provisional, strong | Current generation | Upgrade evidence in place | `Applied`, no change |
| `Spawn`, confirmed, strong, different ticks | New generation | Retire old as `ReconcileConflict`, allocate new | `Applied` |
| `Spawn`, confirmed, weak | Current generation | None | `Ambiguous(NoIdentityEvidence)` |
| `Spawn`, thread (`tid != tgid`) | Parent group's generation | Add task; create a provisional group if absent | `Applied` |
| `Exec`, live leader | Task's process | `image_epoch += 1`, `ImageChanged` | `Applied` |
| `Exec`, live non-leader | Task's process | Migrate TGID, `image_epoch += 1`, `ImageChanged` | `Applied` |
| `Exit`, task, coverage complete, last task | Task's process | `TaskRetired`, then `ProcessRetired(LastTaskExited)` | `Applied` |
| `Exit`, task, coverage partial | Task's process | `TaskRetired`; process stays live | `Applied` |
| `Exit`, process | Current generation | `ProcessRetired(ObservedExit)` | `Applied` |
| `ParentObserved`, target current | Current generation | Attach or re-affirm edge | `Applied` |
| `ParentObserved`, target absent | None | None | `IgnoredStale` |

A snapshot reconcile runs four steps. It first resolves every entry's identity and task membership, collecting parent edges instead of attaching them immediately. It then attaches all collected edges, so scan order cannot decide topology. It retires zombie-residue generations whose last task is gone and coverage is complete. If the snapshot is complete, it sweeps every live generation not seen in the snapshot; otherwise it leaves unseen generations live and records partial coverage. A stale window is rejected before any of this.

The reconcile status transitions are narrow: a complete snapshot sets `coverage = FullSystem` and `continuity = Continuous`; an incomplete snapshot sets `coverage = Partial(Unspecified)` and `continuity = Gapped`. The input `Coverage` value is read only through `complete()`, so `NamespaceScoped(domain)` behaves like `FullSystem` for sweeping and its domain is not compared with the tracker's. `SnapshotMeta::visibility` is carried for adapters but not read by the tracker. A zombie row for a TGID with no current generation is skipped before it is counted; a zombie row for a live generation retires its task. `Stopped` rows and `Dead` rows are inserted as live; only `Zombie` has a death transition.

Bootstrap is the atomic adoption path. `BootstrapBuilder` owns the candidate tracker and the buffered event list. `build` reconciles the snapshot into the candidate, then replays buffered events whose timestamp is at or before `window.to`, returns events after the barrier in `remaining`, and keeps the candidate private. A barrier that is absent makes the replay best-effort and sets `BootstrapReport::best_effort`; an absent timestamp is replayed rather than deferred. A cursor regression within one source aborts with `ReplayError`; a stale or inconsistent snapshot aborts with `ValidationFailed`. The builder never publishes the candidate; `SharedProcessTracker::bootstrap` performs the swap.

Metadata is a cold enrichment protocol. `enrich` writes `Option<ProcessMetadata>` into an existing node, live or retired, and ignores an unknown key. It does not bump the revision, emit a change, or participate in identity. Health is a status input: `Gapped` and `Overrun` degrade `Continuous` to `Gapped`, `Reset` sets `SourceReset`, and `Continuous`/`Unavailable` are no-ops. The current implementation applies health tracker-wide and ignores the `SourceId` argument; intervals and counts are not retained.

Owning code: [apply_one], [reconcile_into], [BootstrapBuilder], [enrich], [report_health].

## Commit model

`ProcessTracker` owns a `revision: u64` counter. A batch commits one revision when at least one item is `Applied`, including an item that emits no change such as a provisional upgrade; a batch that applies nothing keeps the old revision. A reconcile commits a revision on every accepted call, even when it produces no change, and a stale reconcile commits nothing. A health report commits a revision only when continuity actually changes. `SharedProcessTracker::bootstrap` re-stamps the candidate's changes to the previous published revision plus one.

A committed change is a `ProcessChange` with `kind`, `cause`, `evidence`, `key`, `revision`, `ordinal`, and an optional `TerminalSummary`. `kind` describes the committed effect; `cause` describes the evidence path (`ObservedEvent`, `ObservedSnapshot`, `ReconcileDiff`, `Inferred`, `Policy`). The same `kind` can arrive through different causes: retirement from an observed exit carries `ObservedEvent`, retirement from a complete sweep carries `Policy(ScopeExpired)`, and retirement from an identity conflict carries `ReconcileDiff`. Consumers that need credibility read `cause`, not `kind`.

`ordinal` is the index within the batch's appended change range. A batch's `changes_appended` is the range in the caller's vector, `commit_revision` is the revision all of those changes carry, and `stop_index` is the first unconsumed input index. `BatchReport::completed()` is true exactly when `stop_reason` is `None`.

A `ProcessRetired` change always carries a `TerminalSummary` with the key, TGID, `image_epoch`, creation and current parents, terminal boundary, and `RetireReason`; the summary is standalone, so it can be interpreted after history retention has pruned the tombstone. The change stream is not a durable log: the core keeps no event history, and a consumer that needs one must persist the `ProcessChange` values it receives.

Owning code: [ProcessChange], [BatchReport], [ReconcileReport], [TerminalSummary].

## History

A tombstone records a retired generation's key, TGID, image epoch, last boundary, retire reason, creation and current parents, and source. `history_lookup(tgid)` distinguishes `Live`, `KnownExited(key)`, `HistoryPruned`, and `NeverKnown`; `history_get(key)` returns the retained tombstone; `history_lineage(key)` follows creation parents through tombstones; `lineage_chain(key)` continues across retired ancestors while their tombstones survive.

`HistoryPolicy::None` retains every tombstone with no bound. `HistoryPolicy::Count(n)` keeps at most `n` tombstones, evicts the oldest, and records the evicted TGID in a bounded pruned-marker ring so the lookup can answer `HistoryPruned` instead of `NeverKnown`. `Count(0)` keeps no tombstones, so a late event that would have resolved as `IgnoredStale` through a tombstone can become `Ambiguous`. `compact_history(retain)` trims to an explicit bound and records pruned TGIDs; it never removes live nodes or rewrites edges.

Retained tombstones and retired nodes are different stores. `compact_history` and the history policy bound tombstones only; the node map and task map keep retired generations for identity safety, and the dedupe set keeps every seen `(source, cursor)` or content fingerprint. A long-running monitor therefore grows with the number of observed generations and events even when history is bounded; the current release has no compaction for those structures.

Owning code: [Tombstone], [HistoryPolicy], [compact_history].

## Concurrency

`SharedProcessTracker` stores `RwLock<Arc<ProcessTracker>>`. A read transaction takes one read lock and returns `TrackerRead`; the guard holds the `Arc` and dereferences to the tracker, so every query in that transaction observes one committed revision. A write transaction takes one write lock for a whole `apply`, `apply_batch_into`, `try_apply_batch_into_no_grow`, or `reconcile_into`; the write guard is the only owner of the `Arc` during the call, which is what makes `Arc::get_mut` sound.

Bootstrap builds and validates outside the lock, then takes the write lock, computes `published = current_revision + 1`, calls `mark_ready`, re-stamps the candidate's changes through `republish`, and swaps the `Arc`. The build and the swap are not serialized against another writer: a concurrent apply between them would be lost when the candidate replaces the published tracker. Callers must quiesce writes for the duration of a bootstrap.

The lock is `std::sync::RwLock`, chosen to keep the shipped dependency tree std-only. It is not writer-preferring: a continuous series of short readers can starve a writer. The measured comparison on a 16-reader workload was roughly 18k writes/s under `std` versus 40.7M writes/s under `parking_lot`, while `std` had higher low-contention read throughput. The wrapper therefore documents a short-hold read contract rather than promising writer latency; the local recipe for a writer-preferring deployment is to replace the lock with `parking_lot::RwLock` behind the same guard shape.

A panic while a thread holds the lock poisons it, and every later `read()` or write call panics with `lock poisoned`. The public API has no recovery path; recreate the wrapper.

Owning code: [SharedProcessTracker], [TrackerRead].

## Layout and performance

The core uses `foldhash::fast::FixedState` for its node, task, current, dedupe, and traversal maps. On the local 100k-key lookup benchmark, foldhash took 549µs against 3.12ms for std SipHash and 674µs for ahash; the fixed hasher keeps the reference-model comparisons reproducible across runs. Process topology is local trusted input, so SipHash's collision-resistance budget is not buying anything here. The hasher is the only non-optional shipped dependency.

`ProcessNode` keeps identity, lifecycle flags, parent edges, child keys, known task keys, and an `Option<ProcessMetadata>` in one struct. Metadata is cold: it is attached only through `enrich`, is never part of a key or an edge, and a missing value never changes identity. The node's `children` and `known_tasks` are `Vec`s, and `reserve` preallocates one empty vector of each per reserved process so the first insert on a new node does not allocate.

| Operation | Cost |
|---|---|
| `current(tgid)`, `get(key)` | O(1) hash lookup |
| `children(key)` | O(1) borrowed slice iterator |
| `ancestors` / `walk_ancestors` | O(depth), cycle-guarded |
| `descendants` | O(subtree), caller-capped |
| `status()` | O(1); reads stored facets |
| `history_lookup` | O(current) + O(tombstones + pruned markers) |
| `live_count` | O(nodes) |
| Reconcile sweep | O(nodes) + O(edges) |
| Batch | O(items) with one revision commit |

The no-grow contract is separate from the growing batch: `try_apply_batch_into_no_grow` previews each item's capacity needs before applying it and stops before an item whose needs cannot be met. With `reserve` covering the node/task/tombstone/dedupe stores and a caller-reserved change vector, numeric spawn and exit batches perform no temporary heap allocation; a counting allocator test asserts this. `apply` and `apply_events` allocate a change vector; the `_into` batches write into the caller's vector.

Owning code: [reserve], [try_apply_batch_into_no_grow], [apply_batch_into].

## Correctness

| Invariant | Enforcement |
|---|---|
| One live generation per raw TGID | `invariant_errors` I1; spawn conflict path retires the old generation |
| Current index points to a live key of the same TGID | `invariant_errors` I2 |
| Allocated generation is never reused | Monotonic counter; `invariant_errors` I3 |
| Current parent and children indexes agree | `attach_parent` and `retire`; `invariant_errors` I4 |
| Every live task belongs to one process | `TaskKey` construction and task map; `invariant_errors` task check |
| Task exit does not end a process with live tasks | `live_tasks` decremented only under complete coverage |
| Old-generation observations do not touch the current generation | `born_ts` age checks and strong-evidence conflict handling |
| Partial snapshots do not retire unseen nodes | `Coverage::complete()` guard around the sweep |
| History compaction does not touch live topology | `compact_history` only pops tombstones |
| Queries do not mutate or perform I/O | `ReadView` borrows the tracker |
| Live current-parent graph is acyclic | `attach_parent` rejects descendant edges; query walks are cycle-guarded |
| Metadata is not identity | `enrich` writes a cold field; keys do not include it |
| Exec keeps the key for a leader and advances `image_epoch` once | `apply_exec` |
| Duplicate input does not advance revision or `image_epoch` | `SeenKey` dedupe before dispatch |

The test kit under `src/testkit/` contains a second implementation of the semantics, a differential runner that feeds both implementations the same scripted and random sequences, and semantic vectors for PID reuse, late events, gaps, zombie residue, non-leader exec, and history pruning. `tests/loom_publication.rs` models the publication protocol; `tests/no_grow_alloc.rs` uses a counting allocator; `tests/consumers.rs` drives polling, audit-shaped, and offline replay consumers. `invariant_errors()` checks the structural invariants listed above, and the vectors and differential runner assert it after every step.

Owning code: [invariant_errors], [reference model], [differential runner].

## Kernel references

The TID/TGID split and thread-group semantics come from [clone(2)]: `CLONE_THREAD` creates a task that shares the TGID, and a leader `execve` keeps the leader's TID/TGID. A non-leader exec invokes `de_thread` in [`fs/exec.c`](https://git.kernel.org/pub/scm/linux/kernel/git/torvalds/linux.git/tree/fs/exec.c), which makes the calling task the new leader and moves the TGID to its TID. `/proc/PID/stat` field 22 is the raw start-time tick used as strong evidence, and `/proc/PID/task` enumerates thread membership ([proc_pid_stat(5)], [proc_pid_task(5)]).

## Limits and non-goals

- **Source capabilities are recorded, not enforced.** `register_source` stores `SourceCapabilities` and `source_capabilities` returns it, but the decision table uses the per-event evidence and the `tid == tgid` test. `thread_granularity`, `order`, `clock`, and `metadata` do not currently change behavior. An unregistered `SourceId` is accepted and participates in dedupe as a plain number.
- **Session and epoch fields are placeholders.** `SessionId` is exported but never compared; `EventMeta::epoch` and `SnapshotMeta::epoch` are carried but do not gate input.
- **The tracker has one domain and one status.** It does not merge multiple `ProcessDomain`s, compare clocks across sources, or maintain per-source status facets. The caller orders each source's input.
- **`StateStatus` is partial.** `membership` is always `Current`; `freshness.last_snapshot` is always `None`; a partial reconcile stores `Coverage::Partial(Unspecified)` and discards the adapter's reason; `report_health` ignores its source and treats `Unavailable` as a no-op.
- **`Rejected` is reserved.** No current path emits `ApplyOutcome::Rejected`, `Ambiguity::CrossSourceConflict`, or a `RejectReason`; `BootstrapBuilder` has a `Rejected` arm that is unreachable through the current event paths.
- **`EntryState::Dead` is not a death transition.** Reconcile treats it as a live row; only `Zombie` retires a task.
- **Memory follows observed history.** Retired nodes, retired tasks, tombstones, and the dedupe set are retained; `HistoryPolicy` and `compact_history` bound tombstones only. A long-running monitor should account for this growth or recreate the tracker at a boundary.
- **No persistence, no connector, no process control.** The crate does not write an event log, open netlink or BPF sockets, kill processes, or attach policy. A consumer that needs durability persists the `ProcessChange` stream.
- **No task query surface.** Task membership is visible as `live_tasks`, `known_tasks`, and `TaskCoverage`; there is no `TaskView` or per-task state query.
- **`export_owned` omits metadata.** Copy metadata separately while the view is alive if the owned hand-off must include it.

[ProcessTracker]: ../src/core/tracker.rs#L153
[SharedProcessTracker]: ../src/shared.rs#L31
[ReadView]: ../src/core/query.rs#L82
[apply_fork]: ../src/core/tracker.rs#L575
[apply_exec]: ../src/core/tracker.rs#L1017
[apply_task_exit]: ../src/core/tracker.rs#L1166
[retire]: ../src/core/tracker.rs#L1257
[attach_parent]: ../src/core/tracker.rs#L767
[ProcessView]: ../src/core/tracker.rs#L2218
[apply_one]: ../src/core/tracker.rs#L477
[reconcile_into]: ../src/core/tracker.rs#L1444
[BootstrapBuilder]: ../src/core/bootstrap.rs#L49
[enrich]: ../src/core/tracker.rs#L240
[report_health]: ../src/core/tracker.rs#L540
[ProcessChange]: ../src/core/output.rs#L127
[BatchReport]: ../src/core/batch.rs#L49
[ReconcileReport]: ../src/core/batch.rs#L95
[TerminalSummary]: ../src/core/output.rs#L169
[Tombstone]: ../src/core/tracker.rs#L103
[HistoryPolicy]: ../src/core/history.rs#L12
[compact_history]: ../src/core/tracker.rs#L1002
[TrackerRead]: ../src/shared.rs#L141
[reserve]: ../src/core/tracker.rs#L253
[try_apply_batch_into_no_grow]: ../src/core/tracker.rs#L350
[apply_batch_into]: ../src/core/tracker.rs#L301
[invariant_errors]: ../src/core/tracker.rs#L2017
[reference model]: ../src/testkit/model.rs
[differential runner]: ../src/testkit/differential.rs
[clone(2)]: https://man7.org/linux/man-pages/man2/clone.2.html
[proc_pid_stat(5)]: https://man7.org/linux/man-pages/man5/proc_pid_stat.5.html
[proc_pid_task(5)]: https://man7.org/linux/man-pages/man5/proc_pid_task.5.html
