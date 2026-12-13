# proc-tree input and output protocol

`proc-tree` has no socket, framing, or wire format. A **message** here is a Rust value passed to a `ProcessTracker` entry point; `SourceId` is an index into the tracker's source table, not a transport handle. The field names and enum variants below are the public contract, and rustdoc is authoritative for signatures and trait implementations.

## Source registration

`SourceId(pub u16)` is zero-based and returned by `register_source`. The source table is append-only and lives for the tracker's lifetime; `source_capabilities(id)` returns the registered record or `None` for an unused index. Input application does not reject an unregistered `SourceId`.

| `SourceCapabilities` field | Type | Values | Current use |
|---|---|---|---|
| `identity` | `IdentityEvidence` | `Strong(_)` / `Weak` | Recorded; the per-event value drives decisions |
| `thread_granularity` | `Granularity` | `Thread` / `ProcessOnly` / `Unknown` | Recorded only |
| `order` | `OrderDomain` | `PerCpuSequence` / `ClockCursor` / `None` | Recorded only |
| `clock` | `ClockDomain` | `BootMonotonic` / `Monotonic` / `CursorOnly` | Recorded only |
| `metadata` | `bool` | source can serve `enrich` | Recorded only |

`SourceCapabilities` has no serde implementation. The record is retrievable, but the 0.6.0 decision table does not consult it; see [DESIGN](DESIGN.md#limits-and-non-goals).

## Event protocol

`LifecycleEvent` is the only event message. It carries no `Ord`/`PartialOrd`: events from different sources are not order-comparable, and the caller supplies each source's logical order.

| Variant | Fields |
|---|---|
| `Spawn` | `meta`, `child_tid`, `child_tgid`, `parent_tid`, `parent_tgid`, `evidence` |
| `Exec` | `meta`, `tid`, `tgid` |
| `Exit` | `meta`, `tid`, `tgid`, `scope` |
| `ParentObserved` | `meta`, `tgid`, `ppid` |

`EventMeta` is embedded in every variant.

| `EventMeta` field | Type | Meaning | Current use |
|---|---|---|---|
| `src` | `SourceId` | Source that produced the event | Dedupe key and change attribution |
| `epoch` | `u32` | Source continuity epoch | Carried; not compared |
| `timestamp` | `Option<u64>` | Event time in `clock` | Age checks and `Freshness::last_event`; `None` carries no ordering evidence |
| `clock` | `ClockDomain` | Time base of `timestamp` | Carried; not compared across sources |
| `cursor` | `Option<u64>` | Source-local order key | Dedupe; bootstrap cursor-regression check |

A `Spawn` is a process spawn when `child_tid == child_tgid`; otherwise it is a thread spawn. The process parent edge is resolved through `parent_tgid`; `parent_tid` is carried for adapters but does not select the parent. `IdentityEvidence::Strong(StartTicks)` is a comparable generation identity; `Weak` is a raw PID observation that cannot resolve a conflict against a confirmed generation.

An `Exec` resolves its target by `tid`. Its `tgid` field is carried but not used for attribution. A leader exec keeps the process TGID and increments `image_epoch`; a non-leader exec moves the TGID to the exec'ing TID and increments `image_epoch`.

An `Exit` with `scope: Task` resolves the task by `tid` and retires that task; the process retires only when complete task coverage reaches zero live tasks. `scope: Process` resolves the group by `tgid` and retires it without a coverage check.

`ParentObserved` resolves the target by `tgid` and attaches `ppid` as the current parent if `ppid` has a current generation. A missing parent leaves the edge `Unresolved`; the tracker does not synthesize PID 1.

`ExitScope` values:

| Value | Effect |
|---|---|
| `Task` | Retire one task; process end is inferred only under `TaskCoverage::Complete` |
| `Process` | Retire the whole group, regardless of task coverage |

Dedupe uses `(src, cursor)` when a cursor is present. Without a cursor, it uses a deterministic FNV-1a fingerprint of the variant tag and identity payload (TIDs/TGIDs, exit scope, evidence tag and strong tick); timestamp and epoch are not part of the fingerprint. A duplicate is detected before dispatch: it does not advance the revision or `image_epoch`, and emits no change.

## Snapshot protocol

`Snapshot { meta, entries }` groups one calibration unit. The tracker's entry points take the entry iterator and `&SnapshotMeta` separately.

| `SnapshotMeta` field | Type | Meaning | Current use |
|---|---|---|---|
| `source` | `SourceId` | Source that produced the scan | Change and tombstone attribution |
| `epoch` | `u32` | Source continuity epoch | Carried; not compared |
| `window` | `CaptureWindow` | Capture interval in `clock` | Replay barrier, stale rejection |
| `coverage` | `Coverage` | Completeness of the scan | Chooses sweep versus no-sweep |
| `clock` | `ClockDomain` | Time base of `window` | Carried; not compared |
| `visibility` | `Vec<EntryVisibility>` | Per-entry result, parallel to entries | Not read by the tracker |

`visibility` is expected to have the same length as the entry list; the tracker does not validate it. `CaptureWindow { from: Option<u64>, to: Option<u64> }` marks the scan interval. `from` is validated only by `BootstrapBuilder` (`to < from` is `ValidationFailed`); reconcile uses only `to`, and rejects a snapshot whose `to` is less than or equal to the last committed event timestamp.

| `Coverage` value | `complete()` | Reconcile behavior |
|---|---|---|
| `FullSystem` | true | Sweep unseen live generations |
| `NamespaceScoped(DomainId)` | true | Same sweep; the domain is not compared with the tracker's domain |
| `Degraded` | false | No sweep; status becomes `Partial(Unspecified)` and `Gapped` |
| `Partial(PartialReason)` | false | Same as `Degraded`; the reason is not stored |

`PartialReason` values are `HidePid`, `PermissionDenied`, `ScanRace`, and `Unspecified`; the procf adapter reports them through `ScanResult` and `effective_coverage`, not through the tracker.

| `SnapshotEntry` field | Type | Meaning |
|---|---|---|
| `tid` | `Tid` | Task ID |
| `tgid` | `Tgid` | Thread-group ID |
| `ppid` | `Tgid` | Parent TGID exactly as the source reported it, including a source-reported 0 |
| `start_ticks` | `Option<StartTicks>` | Raw `/proc/PID/stat` field 22; `None` carries no identity evidence |
| `state` | `EntryState` | `Running`, `Stopped`, `Zombie`, or `Dead` |

A `Zombie` row for a TGID with no current generation is skipped before it is counted. A `Zombie` row for a live generation marks its task dead. `Stopped` and `Dead` rows are inserted as live; `Dead` has no separate transition. `EntryVisibility` values (`Ok`, `Skipped`, `PermissionDenied`, `Raced`) are adapter metadata and are not consumed by reconcile.

An accepted reconcile commits one revision even when it produces no changes. A stale snapshot commits nothing and returns `ReconcileReport::rejected_stale == true`. `ReconcileReport` fields:

| Field | Meaning |
|---|---|
| `entries_consumed` | Rows processed (zombie skips excluded) |
| `appeared` | New process generations |
| `retired` | Retirement accounting; the zombie path includes child-edge changes, the sweep counts `ProcessRetired` only |
| `tasks_appeared` / `tasks_retired` | Task insertions and deaths |
| `edges_changed` | Parent-edge changes emitted |
| `anomalies` | Cycle or identity-conflict anomalies |
| `commit_revision` | The commit revision |
| `changes_appended` | Range in the caller's change vector |
| `rejected_stale` | Snapshot was older than the last committed event |

## Bootstrap protocol

`BootstrapBuilder::new(config)`, `buffer(event)`, and `buffered()` collect pre-snapshot events. `build(entries, meta)` returns `Result<(ProcessTracker, BootstrapReport, Vec<ProcessChange>), BootstrapError>` and never publishes the candidate.

The capture window's `to` is the replay barrier. A buffered event with `timestamp <= to` is replayed into the candidate; an event with `timestamp > to` is returned in `remaining`. An event with no timestamp is replayed. When `window.to` is `None`, every buffered event is replayed and the report sets `best_effort = true`. A cursor regression within one source returns `ReplayError`; an internally inconsistent window, a stale snapshot, or a candidate invariant failure returns `ValidationFailed`.

| `BootstrapReport` field | Meaning |
|---|---|
| `entries_consumed` | Snapshot rows consumed by the candidate reconcile |
| `replayed` | Buffered events applied to the candidate |
| `remaining` | Events after the barrier; the caller applies them after publication |
| `best_effort` | No reliable barrier existed; continuity is not upgraded |
| `candidate_revision` | The candidate's revision before publication |

`BootstrapError` is `ValidationFailed`, `ReplayError`, or `CapacityExhausted(CapacityKind)`; the `CapacityExhausted` variant is defined but no current path returns it. `SharedProcessTracker::bootstrap` builds and validates outside the lock, then publishes the candidate under the previous revision plus one; it returns only the report and drops the change list.

## Metadata protocol

`ProcessMetadata { comm: Option<String>, uid: Option<u32> }` is cold data. `enrich(key, Some(metadata))` replaces the stored value, `enrich(key, None)` clears it, and an unknown key is ignored. Metadata never participates in identity, edges, history, or revision accounting. `ProcessMetadata` is serde-enabled; `UsernameResolver` and `PasswdResolver` live in the presentation layer and are not part of the core protocol.

## Health protocol

`SourceHealth` reports continuity, not topology.

| Value | Fields | Effect |
|---|---|---|
| `Continuous` | none | No change; `report_health` returns `None` |
| `Gapped` | `from: Option<u64>`, `to: Option<u64>` | If continuity is `Continuous`, set `Gapped` and emit `StateStatusChanged`; otherwise no change |
| `Overrun` | `count: u64` | Same transition as `Gapped` |
| `Reset` | none | Set `SourceReset` and emit `StateStatusChanged` when the value changes |
| `Unavailable` | none | No change; returns `None` |

`report_health` applies the transition tracker-wide and ignores its `SourceId` argument. The interval, overrun count, and per-source boundary are not retained. The returned `ProcessChange` has `kind: StateStatusChanged`, `cause: Policy(SourceGap | SourceReset)`, no key, and `evidence: Weak`; it is not appended to a batch report.

## Output records

`ApplyOutcome` is the per-item result of one event. Snapshots report through `ReconcileReport`, not `ApplyOutcome`.

| `ApplyOutcome` | Payload | Current emission |
|---|---|---|
| `Applied` | none | Input accepted, including a provisional upgrade that emits no change |
| `Duplicate` | none | Same `(src, cursor)` or same content fingerprint already seen |
| `IgnoredStale` | none | Target task/generation is retired, or the event predates its target |
| `Ambiguous` | `Ambiguity` | Target cannot be attributed deterministically |
| `Rejected` | `RejectReason` | Reserved; no current path emits it |

`Ambiguity` values are `NoIdentityEvidence` (weak evidence against a confirmed generation), `StaleGeneration` (old generation, no locating evidence), `CrossSourceConflict` (reserved), and `UnknownTarget` (no matching task or process). `RejectReason` values are `WrongDomain`, `WrongSession`, `IllegalKey`, `CycleEdge`, `SourceRejected`, and `StaleSnapshot`; all are reserved in 0.6.0.

`ProcessChange` is one committed effect.

| Field | Type | Meaning |
|---|---|---|
| `kind` | `ChangeKind` | What changed |
| `cause` | `ChangeCause` | Why the tracker was allowed to change it |
| `evidence` | `IdentityEvidence` | Evidence attached by the emitter |
| `key` | `Option<ProcessKey>` | Affected generation; `None` for global status changes |
| `revision` | `u64` | Commit revision of the batch |
| `ordinal` | `u32` | Index within the batch's appended changes |
| `terminal` | `Option<TerminalSummary>` | Present iff `kind == ProcessRetired` |

`ChangeKind` values are `ProcessAppeared`, `ProcessRetired`, `TaskAppeared`, `TaskRetired`, `ParentEdgeChanged`, `ImageChanged`, `StateStatusChanged`, and `Anomaly`. `ChangeCause` is one of `ObservedEvent { handle, cursor, boundary }`, `ObservedSnapshot { handle, window }`, `ReconcileDiff { handle, window }`, `Inferred(InferenceRule)`, or `Policy(PolicyReason)`. `InferenceRule` is `LastTaskExited`, `CompleteSweep`, `DeThread`, or `ProvisionalUpgrade`; `PolicyReason` is `HistoryPruned`, `ScopeExpired`, `SourceReset`, or `SourceGap`.

The same `kind` can have different causes. Current retirement causes:

| `RetireReason` | `ChangeCause` |
|---|---|
| `ObservedExit` | `ObservedEvent` |
| `LastTaskExited` | `ObservedEvent` |
| `SnapshotAbsent` | `Policy(ScopeExpired)` |
| `ReconcileConflict` | `ReconcileDiff` |
| `Policy` | `Policy(ScopeExpired)` |

`TerminalSummary` carries `key`, `tgid`, `image_epoch`, `creation_parent`, `current_parent`, `terminal_boundary: Boundary { ts, cursor, window }`, and `reason`. It is emitted with every `ProcessRetired` change and is intended to remain interpretable after history pruning.

`BatchReport` describes one event batch:

| Field | Meaning |
|---|---|
| `consumed` | Items fully consumed |
| `applied` / `duplicate` / `ignored_stale` / `ambiguous` / `rejected` | Outcome counts |
| `stop_index` | First unconsumed index; `None` when complete |
| `stop_reason` | `DecodeError`, `CapacityExhausted(CapacityKind)`, or `StopPolicy` |
| `changes_appended` | Range in the caller's change vector |
| `commit_revision` | One revision for the batch; unchanged when `applied == 0` |

`stop_index` is the index of the next item, not the failing item. `completed()` is true exactly when `stop_reason` is `None`. `StopPolicy` is `Continue` (default) or `StopOnFirstNonApplied`. `CapacityKind` is `Processes`, `Tasks`, `Tombstones`, `KnownTasks`, `Children`, or `Changes`.

## Status and history records

`StateStatus` is the O(1) global status:

| Field | Type | Values |
|---|---|---|
| `initialization` | `Initialization` | `Empty`, `Bootstrapping`, `Ready`, `Reconciling` |
| `coverage` | `Coverage` | The completeness facet |
| `continuity` | `Continuity` | `Continuous`, `BestEffort`, `Gapped`, `PointInTime`, `SourceReset` |
| `membership` | `Assurance` | `Unknown`, `PointInTime`, `Current`, `Stale` |
| `lineage` | `Assurance` | `Unknown`, `PointInTime`, `Current`, `Stale` |
| `freshness` | `Freshness` | `last_event: Option<u64>`, `last_snapshot: Option<CaptureWindow>` |
| `anomalies` | `u64` | Cycle and identity-conflict count |

Initialization moves from `Empty` to `Bootstrapping` on the first applied event or accepted reconcile; `Ready` is set by bootstrap publication; `Reconciling` is not set in 0.6.0. `membership` is always `Current` in 0.6.0; `lineage` is `Current` under `Continuous`, `PointInTime` under `Gapped`/`PointInTime`/`BestEffort`, and `Stale` under `SourceReset`. `freshness.last_event` is the maximum event timestamp seen, or `None` before any timestamped event; `freshness.last_snapshot` is always `None`.

`HistoryLookup` is one of `Live(ProcessKey)`, `KnownExited(ProcessKey)`, `HistoryPruned`, or `NeverKnown`. `Tombstone` carries `key`, `tgid`, `image_epoch`, `boundary`, `reason`, `creation_parent`, `current_parent`, and `source`; it has no serde implementation. `OutcomeCounts` accumulates `applied`, `duplicate`, `ignored_stale`, `ambiguous`, and `rejected` over the tracker's lifetime.

`ProcessView` fields and accessors: `key`, `tgid`, `image_epoch`, `provisional`, `start_ticks`, `born_ts`, `lineage_parent`, `current_parent`, `provenance` (`EdgeProvenance`), `children`, `is_root`, `metadata`, `live`, `task_coverage`, `live_tasks`, and `known_tasks`. `EdgeProvenance` is `ObservedBySnapshot`, `ObservedByEvent`, `Inferred` (reserved; v1 does not infer), or `Unresolved`.

`ReadView` methods: `revision`, `status`, `current`, `get`, `metadata`, `children`, `walk_ancestors`, `ancestors`, `descendants_into`, `descendants`, `descendant_of`, `live_count`, `keys`, `live_keys`, `current_entries`, `history_lookup`, `history_lineage`, `lineage_chain`, and `export_owned`. `OwnedProcess` copies key, TGID, image epoch, provisional flag, start ticks, birth timestamp, both parent keys, provenance, root flag, live flag, task coverage, live task count, children, and known tasks; it does not copy metadata.

[LifecycleEvent]: ../src/core/input.rs#L96
[SnapshotMeta]: ../src/core/input.rs#L232
[SnapshotEntry]: ../src/core/input.rs#L220
[SourceCapabilities]: ../src/core/input.rs#L63
[SourceHealth]: ../src/core/input.rs#L254
[ApplyOutcome]: ../src/core/output.rs#L15
[ProcessChange]: ../src/core/output.rs#L127
[TerminalSummary]: ../src/core/output.rs#L169
[BatchReport]: ../src/core/batch.rs#L49
[ReconcileReport]: ../src/core/batch.rs#L95
[StateStatus]: ../src/core/status.rs#L78
[HistoryLookup]: ../src/core/history.rs#L21
[Tombstone]: ../src/core/tracker.rs#L103
[ProcessView]: ../src/core/tracker.rs#L2218
[ReadView]: ../src/core/query.rs#L82
[OwnedProcess]: ../src/core/query.rs#L62
