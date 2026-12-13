# API —— 冻结的 public API 表面（RUN-23 修订，零兼容重构）

> 0.6 public API review 结论：此列表即稳定契约；此后只允许兼容修正
> （新类型/新方法，不改签名与语义）。

## 核心类型（`proc_tree::`）

- 身份：`DomainId` `SessionId` `Generation` `Tid` `Tgid` `ProcessKey` `TaskKey`
- 证据/分类：`IdentityEvidence` `StartTicks` `TaskKind`
- 输入（四协议，ADR-007）：`LifecycleEvent`（Spawn/Exec/Exit/ParentObserved）
  `EventMeta` `SourceId` `SourceCapabilities` `Granularity` `ExitScope`
  `Snapshot`/`SnapshotEntry`/`SnapshotMeta` `ProcessMetadata` `SourceHealth`
  `CaptureWindow` `Coverage` `PartialReason` `EntryState` `EntryVisibility`
  `ClockDomain` `OrderDomain`
- 输出：`ApplyOutcome` `Ambiguity` `RejectReason` `ProcessChange` `ChangeKind`
  `ChangeCause` `InferenceRule` `PolicyReason` `TerminalSummary` `Boundary`
  `RetireReason` `ChangePayloadPolicy`
- 状态/历史：`StateStatus` `Initialization` `Continuity` `Coverage`
  `Assurance` `EdgeProvenance` `TaskCoverage` `Freshness` `HistoryPolicy`
  `HistoryLookup` `GapInterval` `ContinuityEpoch`
- 批次/报告：`BatchReport` `StopReason` `StopPolicy` `CapacityKind`
  `ReconcileReport` `BootstrapReport` `BootstrapError` `OutcomeCounts`
  `Tombstone`

## 引擎

- `ProcessTracker`：`new/with_config` `register_source` `source_capabilities`
  `apply` `apply_batch_into` `try_apply_batch_into_no_grow`
  `apply_fallible_batch_into` `reconcile` `reconcile_into` `enrich`
  `report_health` `reserve` `view` `status` `revision` `counts`
  `current` `get` `live_count` `tombstone_count` `history_lookup` `history_get`
  `history_lineage` `lineage_chain` `compact_history` `mark_ready` `note_best_effort`
  `note_point_in_time` `republish` `invariant_errors`（D-07）
- `BootstrapBuilder`：`new` `buffer` `build`
- `SharedProcessTracker`（RUN-15）：`read`（guard-bound）写事务 + `bootstrap`
- `ReadView`/`ProcessView`（RUN-13）：`current/get/children/ancestors/descendants/
  descendant_of/export_owned/metadata/history_*` `lineage_chain`

## 适配器（feature，默认关）

- `replay`：`Replay` `ReplayStep` `ReplaySource` `ReplaySummary` `apply`
- `procf`：`ProcScanConfig` `ScanResult` `scan` `parse_stat`
  `read_metadata` `effective_coverage`
- `connector`：`CncMsg` `CncEvent` `ConnectorMapper`

## Presentation（`present`，std；`json` feature）

- `write_pstree` `pstree_string` `find_by_comm` `UsernameResolver`
  `PasswdResolver`；`json`：`write_json`

## 冻结语义（本次 review 关闭的 P0/P1）

- §11 判定表：任何输入都有确定的
  `Applied/Duplicate/IgnoredStale/Ambiguous/Rejected` 结果。
- 不变量 1-22（SEMANTICS §7）由差分/属性测试持续校验。
- 热路径零临时分配（预留后）；查询零 I/O（不变量 11）。
- feature：`default = ["procf", "print"]`；`replay`/`connector`/`serde` 可选。
