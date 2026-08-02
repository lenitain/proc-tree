# proc-tree 第一性原理重设计（零兼容约束）

日期：2026-08-02
状态：approved（设计呈现逐节确认后成文）

## 1. 背景与目标

proc-tree 0.6 重构（RUN-00~18）在"保证 0.5 API 可迁移"的约束下完成，因此存在
一批为了兼容而妥协的结构。本设计**放弃一切兼容性/迁移性约束**，从第一性原理
重设计：唯一标准是最终效果最优。

目标不变：**Linux 进程拓扑状态机**——来源无关、可校准、低拷贝、确定性的
进程/线程/进程树维护引擎。性能设计（generation 身份、foldhash、预留池、
冷热分离）已实测最优，本设计不推翻，只重构结构与输入模型。

## 2. 架构：单 crate + feature

**决策**：保持单 crate `proc-tree`，feature 按需启用。不做 workspace 拆分——
适配器依赖 core 类型且随 core 同步发版，"版本独立演进"收益为零；重量级依赖
用可选依赖 + feature 物理隔离即可，拆 crate 的消费成本（拉一个用不了）反而
伤害用户。

```toml
[features]
default = ["procf", "print"]       # std-only 轻量适配器默认开，开箱即用
replay = ["dep:serde_json", "serde"]
connector = ["dep:proc-connector"] # 唯一重量级（netlink），必须显式开
serde = ["dep:serde"]

[dependencies]
foldhash = "0.2"                   # 唯一无条件依赖（std-only 准入，ADR-005 继续有效）
serde_json = { version = "1", optional = true }
proc-connector = { version = "0.1", optional = true }
serde = { version = "1", features = ["derive"], optional = true }
```

模块布局：

```
src/
├── core/       状态机（永远编译）
│   ├── ids.rs        ProcessKey/Tid/Tgid/Generation/StartTicks
│   ├── input.rs      LifecycleEvent/Snapshot/ProcessMetadata/SourceHealth/SourceCapabilities
│   ├── tracker.rs    引擎（reconcile/apply_events/enrich/report_health）
│   ├── batch.rs      BatchReport + 预留池 + 零分配批处理
│   ├── bootstrap.rs  原子采纳
│   ├── history.rs    tombstone 四态 + 有限历史
│   ├── query.rs      ReadView/ProcessView/export_owned
│   ├── output.rs     ProcessChange/ChangeKind/ChangeCause/报告类型
│   ├── status.rs     状态/连续性/覆盖度
│   └── shared.rs     并发 wrapper
├── procf.rs      #[cfg(feature = "procf")]
├── replay.rs     #[cfg(feature = "replay")]
├── connector.rs  #[cfg(feature = "connector")]
└── print.rs      #[cfg(feature = "print")]
```

## 3. 输入模型：四个正交协议

**第一性原理**：状态机的输入是四种协议，处理语义完全不同（事件有判定表、
快照走校准、元数据无连续性、健康改状态）。0.6 的 `Observation` 七变体枚举
是"0.5 单一 handle_events 习惯"的遗留——一个大 match 承担四种逻辑。新模型：
四个独立入口，共享 revision/change 机制。

```rust
// 生命周期事件（batch 唯一入口；单事件 = 长度为 1 的 batch）
pub enum LifecycleEvent {
    Spawn {
        child_tid: Tid, child_tgid: Tgid,
        parent_tid: Tid, parent_tgid: Tgid,
        evidence: IdentityEvidence,
    },
    Exec { tid: Tid, evidence: IdentityEvidence },
    Exit { tid: Tid, evidence: IdentityEvidence },
}

// 快照校准（完整或部分，走三阶段 reconcile）
pub struct Snapshot { pub meta: SnapshotMeta, pub entries: Vec<SnapshotEntry> }

// 元数据 enrichment（无判定表、无连续性语义；直接参数，无需包装 struct）
pub struct ProcessMetadata { pub comm: Option<String>, pub uid: Option<u32> }

// 来源健康（gap/reset/ready，影响 continuity/status）
pub enum SourceHealth { Ready, Gap(GapInterval), Reset(ContinuityEpoch), ... }
```

```rust
impl Tracker {
    pub fn register_source(&mut self, caps: SourceCapabilities) -> SourceId;
    pub fn apply_events(&mut self, src: SourceId, events: &[LifecycleEvent]) -> BatchReport;
    pub fn reconcile(&mut self, snap: &Snapshot, out: &mut Vec<ProcessChange>) -> ReconcileReport;
    pub fn enrich(&mut self, key: ProcessKey, meta: ProcessMetadata) -> Result<(), EnrichError>;
    pub fn report_health(&mut self, src: SourceId, health: SourceHealth);
}
```

**来源能力显式声明**（替代 `TaskKind::Unknown`/`IdentityEvidence::Absent` 的隐性
降级——"来源能提供什么"成为显式协议）：

```rust
pub enum IdentityEvidence {
    Strong(StartTicks),   // 带 /proc 的进程启动时钟
    Weak,                 // 只有 pid，无启动时钟
}
pub struct SourceCapabilities {
    pub identity: IdentityEvidence,        // 该来源所有事件携带的证据级别
    pub thread_granularity: Granularity,   // Thread | Process | Unknown
    pub continuity: ContinuityKind,        // Cursor | BestEffort | None
}
pub struct SourceId(pub u32);
```

来源注册（`register_source(caps) -> SourceId`）时声明能力；核心按能力表决定
行为：`granularity: Unknown` 时不能推断 task/process 归属（保守降级，与
0.6 判定表同哲学），`identity: Weak` 时旧代事件可能 Ambiguous——但这些判断
由能力表驱动，类型里不再有"Unknown"变体。

**Spawn 统一 fork/clone**：区分由 `child_tgid == child_tid` 与否决定（进程
spawn 时二者相等；线程 spawn 时不等）。`TaskKind` 删除。

## 4. 引擎：保留项与删除项

**删除**（零保留价值或已被替代）：
- `compat_0_5` feature、0.5 遗留模块（default_store/ops/proc/traits/tree/types）
- `src/core/migrate.rs`（lossy 转换层）
- 63 项 0.5 回归测试、`benchmarks/baseline_0_5.rs`、`benchmarks/alloc_0_5.rs`
- `TaskKind`；`IdentityEvidence` 简化为 Strong(StartTicks)/Weak 两态
- `ChangePayloadPolicy`（change 输出永远 Minimal；完整 metadata 走查询）
- 单事件 `apply()`（batch 唯一入口）
- `Observation` 枚举（被四协议替代）

**保留**（已实测最优，不动）：
- generation 代际安全身份（`ProcessKey(domain, tgid, generation)`）、current 索引
- `HashMap<ProcessKey, Node>` + foldhash、`Vec<ProcessKey>` children（ADR-003/004/005）
- 零分配预留池（reserve + no_grow 语义）、单 revision 提交
- reconcile 三阶段（identity → edges → zombie sweep）
- tombstone 四态（Live/HistoryPruned/NeverKnown）`VecDeque` 有限历史
- 判定表（§11）——移入事件协议内（apply_events 的每事件 outcome）
- `size_of::<LifecycleEvent>() <= 128` 布局断言
- 并发 wrapper（guard-bound 读事务、单写锁事务、锁外 bootstrap）

## 5. 查询与并发

- `ReadView`/`ProcessView`/`export_owned` 保留（借用视图 + owned 快照双形态）。
- 查询零 I/O、零状态修改（不变量 11）不变。
- `SharedProcessTracker` 保留为官方并发入口；核心 `ProcessTracker` 保持
  `&mut self` 单写者语义。

## 6. 验证策略

- testkit（reference model + 差分 harness + 31 语义向量 + 不变量 I1-I22 +
  fuzz 种子序列）保留，随 core 的 `#[cfg(test)]`。差分对照按新输入模型重写
  （reference model 同步改：四协议入口）。
- loom 发布协议模型保留（`tests/`）。
- 基准保留布局系列（layout_hasher/children/node/reconcile/procf/lock/present），
  删除 0.5 对照基准；`benches/data/` 证据保留。
- baseline 脚本重写：feature 矩阵改为 `default` / `--no-default-features` /
  `--all-features`；删除 compat 相关检查项。

## 7. 文档

- SEMANTICS.md 重写输入模型章节（事件/快照/元数据/健康四协议 + 能力声明 +
  判定表不变部分）。
- ARCHITECTURE.md 更新为单 crate + feature 分层。
- 新增 ADR：输入协议拆分（本设计决策 3）、单 crate feature 决策（决策 2）。
- 删除 MIGRATION-0.5.md（无迁移需求）；docs/ 其余保留（ADR-001 废止、
  API-0.6 按新 API 重写、RELEASE-CHECKLIST 按新门禁重写、BASELINE-0.5
  保留为历史、LEARNING-INDEX 保留为历史）。

## 8. 实施顺序（概要）

1. core 输入模型重构（四协议 + 能力声明）——最大变更，差分体系同步重写
2. 删除 0.5 遗留（feature/模块/测试/基准）
3. feature 矩阵重建（default/procf/print/replay/connector/serde）
4. 文档与门禁脚本更新
5. 全量验证（差分/fuzz/loom/布局基准/新 baseline 门禁）
