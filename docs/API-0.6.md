# API-0.6 —— 冻结的 public API 表面（RUN-17 产物，L-06 前置）

> 0.6 public API review 结论：此列表即稳定契约；此后只允许兼容修正
> （新类型/新方法，不改签名与语义），直到 1.0 删除 `compat_0_5`。

## 核心类型（`proc_tree::`）

- 身份：`DomainId` `SessionId` `Generation` `Tid` `Tgid` `ProcessKey` `TaskKey`
- 证据/分类：`IdentityEvidence` `StartTicks` `TaskKind`
- 输入：`Observation`（7 变体）`ObservationMeta` `SourceHandle` `SourceDescriptor`
  `SnapshotEntry` `SnapshotMeta` `CaptureWindow` `Coverage` `PartialReason`
  `EntryState` `EntryVisibility` `SourceStatus` `SourceState`
  `ClockDomain` `OrderDomain` `ProcessMetadata`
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

- `ProcessTracker`：`new/with_config` `apply` `apply_batch_into`
  `try_apply_batch_into_no_grow` `apply_fallible_batch_into` `apply_source_status`
  `reconcile` `reconcile_into` `reserve` `view` `status` `revision` `counts`
  `current` `get` `live_count` `tombstone_count` `history_lookup` `history_get`
  `history_lineage` `compact_history` `mark_ready` `note_best_effort`
  `note_point_in_time` `republish` `invariant_errors`（D-07）
- `BootstrapBuilder`：`new` `buffer` `build`
- `SharedProcessTracker`（RUN-15）：`read`（guard-bound）写事务 + `bootstrap`
- `ReadView`/`ProcessView`（RUN-13）：`current/get/children/ancestors/descendants/
  descendant_of/export_owned/metadata/history_*`

## 适配器（feature，默认关）

- `adapter_replay`：`Replay` `ReplayStep` `ReplaySource` `ReplaySummary` `apply`
- `adapter_procf`：`ProcScanConfig` `ScanResult` `scan` `parse_stat`
  `read_metadata` `effective_coverage`
- `adapter_connector`：`CncMsg` `CncEvent` `ConnectorMapper`

## Presentation（`present`，std；`json` feature）

- `write_pstree` `pstree_string` `find_by_comm` `UsernameResolver`
  `PasswdResolver`；`json`：`write_json`

## 冻结语义（本次 review 关闭的 P0/P1）

- §11 判定表：任何输入都有确定的
  `Applied/Duplicate/IgnoredStale/Ambiguous/Rejected` 结果。
- 不变量 1-22（SEMANTICS §7）由差分/属性测试持续校验。
- 热路径零临时分配（预留后）；查询零 I/O（不变量 11）。
- `compat_0_5` 为唯一向后兼容层，1.0 前删除（L-06）。
