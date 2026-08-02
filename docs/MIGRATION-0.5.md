# MIGRATION-0.5 —— 从 0.5 迁移到 0.6（RUN-17 产物，L-01~L-03）

## 版本策略（L-01）

- 0.6 做清晰 breaking change（ADR-001）；0.5 API 完整保留在 `compat_0_5`
  feature 之后（默认关闭，1.0 前删除，L-06）。
- 新核心热路径不保留旧 owned-return trait（`ProcessStore` 的
  `get_process -> Option<ProcessInfo>` 深拷贝语义不进入 0.6）。

## API 映射表（L-03）

| 0.5 API | 0.6 目标 | 说明 |
|---|---|---|
| `ProcessStore` / `DefaultStore` | `ProcessTracker`（`&mut self`）+ `SharedProcessTracker`（并发） | 状态自持；外部扩展用 Source/ChangeSink |
| `ProcessInfo` | `ProcessKey + ProcessView + Option<ProcessMetadata>` | 旧类型仅作 owned compat DTO |
| `ProcEvent` | adapter 转换完整 `Observation`（`core::migrate` lossy 转换） | 旧转换明确 lossy（C-08） |
| `snapshot()` | procf adapter 捕获 + `reconcile()` | 只读 `/proc/PID/stat`（I-05） |
| `handle_event(s)` | `apply()` / `apply_batch_into()` | 前缀提交 + BatchReport |
| `resolve(pid)` | `current[tgid]` / `get(ProcessKey)` | 无 I/O、无副作用（不变量 11） |
| `build_chain_links` | `ancestors()` / `history_lineage()` | borrowed + ChainEnd 终止原因 |
| `build_chain_string` | `json` feature 流式输出（`write_json`） | 不建中间 Vec |
| `display()` | `present::pstree_string()` | 显式 stack DFS |
| `is_descendant(pid, cmd)` | `descendant_of(child, parent)` + 调用者 predicate | 进程名匹配不进拓扑定义 |
| `find_by_cmd/user` | `present::find_by_comm` + 调用者扫描；user 用 UID | comm/cmdline 不再混用 |

## Lossy 转换（`src/core/migrate.rs`，C-08）

`ProcEvent` → `Observation` 的损失点（差分迁移必须知晓）：

| 0.5 事件 | 0.6 转换 | 损失 |
|---|---|---|
| `Fork { child_pid, parent_pid }` | `Fork { kind: Unknown, evidence: Absent }` | 无法区分 process/thread；无 start ticks |
| `Exec { pid }` | `Exec { tid == tgid == pid }` | 非 leader exec 会被误判为 leader |
| `Exit { pid }` | `TaskExit { tid == tgid == pid }` | 无法区分 task/process exit；由 task coverage 决定 |

迁移事件不带 cursor → 绝不升级为 full continuity（C-08）。

## compat wrapper 的分配 / I/O / fidelity 损失（L-02）

`compat_0_5` 层保持 0.5 原样（包括已知缺陷），迁移期代价：

- **分配**：`get_process` 每次深拷贝 3 个 String（0.5 语义，不优化）；
  `all_pids`/`children_of` 全量 Vec。
- **I/O**：`resolve`/`snapshot`/`find_by_*` 隐含 `/proc` 读取（0.5 行为）；
  0.6 核心路径零 I/O。
- **fidelity**：raw PID key 无代际隔离；旧代事件可命中新代（0.5 缺陷）；
  迁移者应尽快切换到 `ProcessKey` 语义。

## 最小迁移示例

```rust
// 0.5 -> 0.6
use proc_tree::{
    BootstrapBuilder, ProcessTracker, SharedProcessTracker, TrackerConfig,
    adapter_procf::{ProcScanConfig, scan},
};

let config = TrackerConfig::default();
let mut tracker = ProcessTracker::new(config);

// 替代 snapshot()：procf 捕获 + bootstrap（一次性）
let scan = scan(&ProcScanConfig { proc_root: "/proc".into(), ..Default::default() });
let builder = BootstrapBuilder::new(config);
let (tracker, report, _) = builder.build(scan.entries, &scan.meta).expect("bootstrap");

// 替代 handle_events()：批量事件（数字热路径，容量预留后零临时分配）
tracker.apply_batch_into(observations, &mut changes);

// 替代 resolve(pid)：零 I/O
let key = tracker.current(Tgid(pid));
let view = tracker.view().get(key.expect("current"));

// 替代 build_chain_string()：流式
let view = tracker.view();
let (chain, end) = view.ancestors(key, AncestorMode::CurrentParent);

// 并发：SharedProcessTracker（guard-bound 读事务，一次写锁）
let shared = SharedProcessTracker::with_config(config);
let read = shared.read(); // 整个查询事务同一 revision
```

## Consumer 测试（L-04/L-05）

- polling、audit-shaped、offline replay 三类 consumer 测试见
  `tests/consumers.rs`——fsmon 不是唯一验收。
- 0.5 compat 测试（`tests/` 下 63 项）作为迁移期回归基线保留至 1.0 前删除
  （L-06）。
