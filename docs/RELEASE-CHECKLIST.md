# RELEASE-0.6 —— 发布检查清单（RUN-18 产物，plan §2 完成标准核对）

## 完成标准核对（#2，14 项）

| # | 标准 | 验证 | 状态 |
|---|---|---|---|
| 1 | 同一核心消费 connector/轮询/eBPF-audit/离线 replay | `tests/consumers.rs`：polling、audit-shaped、offline replay 三类消费者 + `connector` 映射 | ✅ |
| 2 | 旧/新代不同 `ProcessKey`；证据不足返回 `Ambiguous/Ignore/Reject` 不猜测 | SEMANTICS §11 判定表 + 差分（包含 ambiguous late exec/exit 不命中新代） | ✅ |
| 3 | 旧代 Exec 不删除/污染新代；成立条件按 capability/continuity/evidence 写清 | SEMANTICS（continuity + evidence 阶）+ `tests/` ambiguous 差分 | ✅ |
| 4 | thread fork/exit 不投影为 process fork/exit | task coverage 语义 + 差分（child_tid != child_tgid、leader 先退） | ✅ |
| 5 | gap/reset 后可见降级状态；校准前不得"一致" | `StateStatus`（gap 拒绝当前、reconcile 不进入 Current） | ✅ |
| 6 | complete snapshot 退休缺席代；partial 不误判 | reconcile 三阶段 + `retired` 计数 + partial coverage 保留 | ✅ |
| 7 | 查询无隐式 I/O/状态修改/异步 | 不变量 11 + 查询差分（zero-alloc read-only） | ✅ |
| 8 | fork/exec/exit 热路径预留后零临时分配 | `tests/no_grow_alloc.rs` 计数 allocator（apply_batch/apply_fallible/reconcile 全覆盖） | ✅ |
| 9 | owned snapshot/metadata 可 move 进状态机、无多轮深拷贝 | `SnapshotEntry`/`ProcessMetadata` owned + `BootstrapBuilder` 直接消费 | ✅ |
| 10 | Exit 后节点立即从 live 消失、retention 内可查 | retire + tombstone + `history_get`（四态区分 HistoryPruned/NeverKnown） | ✅ |
| 11 | fsmon 之外至少三个独立示例 | polling、audit、replay 三类 consumer 测试（fsmon 从未参与） | ✅ |
| 12 | 明确区分已知/推测/不可知/覆盖不到 | `Freshness`/`Assurance`/`PartialReason`/`Continuity` + 文档 | ✅ |
| 13 | ProcessChange 描述已提交效果，cause/evidence 独立 | `ChangeKind`/`ChangeCause`/`InferenceRule`（ObservedEvent/ObservedSnapshot/ReconcileDiff/Policy） | ✅ |
| 14 | terminal change 携带 identity/lifecycle 摘要（history=None 也可独立解释） | `TerminalSummary` + ChangePayloadPolicy | ✅ |

## 发布 Gate（全部已在本机验证）

- `cargo fmt --check`、`cargo clippy --all-targets -- -D warnings`（default + 全 feature 集）
- 3 配置测试全绿：default / `--no-default-features` / 全 feature（connector,replay,procf,print,serde）
- 专项：publication 原子性（5）、no_grow_alloc（1）、loom 发布协议（2）、consumers（3）、fuzz 10 seeds × 600 步差分
- `cargo doc --no-deps` 无警告
- `bash scripts/baseline.sh` 13/13
- 核心依赖树 std-only：`foldhash` 唯一叶子（`--no-default-features` 下无 serde/libc/async）
- `cargo package` 验证（baseline 覆盖 tests+changelog 打包项）

## 受限项 / 已知边界（发布时明确声明）

- **Miri 不可用**（本机无 nightly toolchain）：并发正确性由 loom 模型
  （`tests/loom_publication.rs`）+ 无 unsafe 代码保证；core 全部为 safe Rust
  （唯一外部依赖 foldhash 内部自审）。发布前若环境允许应补一次
  `cargo +nightly miri test --lib`。
- **零兼容重构（RUN-20+，ADR-007）**：输入模型四协议、`default=["procf","print"]`、
  删除 compat_0_5/0.5 遗留/`TaskKind`/`ChangePayloadPolicy`。
- **rust-version = 1.85**（edition 2024 最低）；CI 未覆盖 MSRV 矩阵。
- **基准数据本机采集**（AMD Ryzen 5 5600）：阈值 Tier A 5%/10%、
  Tier B 按实测 spread（`benchmarks/data/`）。

## 发布后事项（不是本次范围）

- fsmon 迁移到新 API（四协议 + `default` feature）作为独立消费者接入。
- connector feature 引入 proc-connector 依赖（目前纯映射、零依赖）。
