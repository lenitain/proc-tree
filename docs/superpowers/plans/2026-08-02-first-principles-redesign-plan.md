# 实施计划：proc-tree 第一性原理重设计（spec: docs/superpowers/specs/2026-08-02-first-principles-redesign-design.md）

## RUN-20：core 输入模型重构（最大变更）

1. `input.rs` 重写：`LifecycleEvent`（Spawn/Exec/Exit）、`Snapshot`、`ProcessMetadata`、`SourceHealth`、`SourceCapabilities`、`IdentityEvidence`（Strong/Weak 两态）、`SourceId`
2. `tracker.rs`：`register_source`/`apply_events`/`enrich`/`report_health` 替代 `apply`；删除 `TaskKind`、`ChangePayloadPolicy`、单事件入口；判定表移入事件协议
3. reference model 同步重写（四协议入口），差分/fuzz/不变量全量重跑
4. `size_of::<LifecycleEvent>() <= 128` 断言
- Gate：差分全绿、clippy/fmt/doc、5 配置测试

## RUN-21：删除 0.5 遗留

1. 删除 `compat_0_5` feature、0.5 遗留模块（default_store/ops/proc/traits/tree/types）、`migrate.rs`
2. 删除 0.5 回归测试（cache/display/edge_cases/helpers/proc/serde/tree）、`baseline_0_5`/`alloc_0_5` 基准
3. `lib.rs` 重写导出面
- Gate：feature 矩阵编译 + 测试全绿

## RUN-22：feature 矩阵重建

1. `default = ["procf", "print"]`；`replay = ["dep:serde_json", "serde"]`；`connector = ["dep:proc-connector"]`；`serde = ["dep:serde"]`
2. 适配器模块 cfg 门控；`replay`/`procf`/`connector` 模块迁名
3. 基准/example 的 required-features 更新
- Gate：default / no-default / all-features 三配置全绿

## RUN-23：文档与门禁脚本

1. SEMANTICS/ARCHITECTURE 重写输入模型章节
2. 新增 ADR（输入协议拆分、单 crate feature 决策）
3. baseline 脚本重写（feature 矩阵更新、删 compat 项）；删除 MIGRATION-0.5.md；API-0.6/RELEASE-CHECKLIST 重写
- Gate：新 baseline 全绿

## RUN-24：全量验证收尾

1. 差分/fuzz 种子加长回归、loom 模型
2. 布局基准重跑确认无性能回归
3. `docs/LEARNING-INDEX.md` 附录更新（新设计变更点）
- Gate：全量门禁 + 提交
