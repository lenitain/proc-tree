# ARCHITECTURE —— proc-tree 0.6 架构（RUN-01 产物）

> 本文冻结 0.6 的产品边界、平台边界和依赖方向。只描述职责与数据流，
> 不决定内部数据结构（arena/hasher/children 表示由 RUN-09 benchmark 决定）。
> 语义决策见 `SEMANTICS.md`（RUN-02）；版本/feature 决策见 `docs/ADR-001.md`、`docs/ADR-002.md`。

## 1. 一句话定位

`proc-tree` 是一个 **Linux 进程拓扑状态机**：接收来源无关的进程快照、
生命周期观察和来源健康信息，在 PID 复用、事件缺失、快照竞态存在的情况下，
维护可解释的 live 进程拓扑，并以借用式查询和已提交的 Change 流输出状态与变化。

## 2. 分层与数据流

```
   adapter / source layer                       core layer                       consumer layer
┌───────────────────────────────────────┐   ┌──────────────────────────┐   ┌───────────────────────┐
│ procf snapshot adapter                │   │  ProcessTracker           │   │ fsmon                 │
│ proc-connector adapter                │──▶│  · identity/lifecycle     │──▶│ monitor / profiler    │
│ eBPF / audit adapter                  │   │  · task→process mapping   │   │ offline analyzer      │
│ offline replay adapter                │   │  · topology invariants    │   │ change sink / history │
│ 规范化: SnapshotEntry/Observation/   │   │  · reconcile / bootstrap  │   │                       │
│         SourceStatus (+ Meta)         │   │  · bounded history        │   │                       │
└───────────────────────────────────────┘   └──────────────────────────┘   └───────────────────────┘
   每个来源一个 adapter，把自有 DTO               不读 /proc、不碰 socket、             只消费 ProcessView /
   (JSON / 二进制 / 自定义) 转为 core            无锁、无 I/O、不分配全局资源          ProcessChange / StateStatus
   输入；adapter 是 companion crate             （唯一事实来源）                        （不含来源专用 DTO）
   或 core 的 optional feature
```

依赖方向是**单向的**：adapter → core ← consumer。core 不感知任何 adapter 的存在，
不导出 JSON、pstree 文本、username 或 fsmon 专用 DTO。

## 3. 输入（core 只消费这三种来源无关的输入）

| 输入 | 内容 | 说明 |
|---|---|---|
| `Observation` | task/process fork、exec、task/process exit、parent observed/reparented、metadata observed/invalidated、gap/reset/source-unavailable | 小型值类型，numeric，无 String；携带 compact `SourceHandle`、可选 cursor/timestamp |
| `SnapshotEntry` + `SnapshotMeta` | 进程/task 的 identity、parent、coverage、capture window、可见性 | owned 记录字段可 move 进 tracker；borrowed 记录只复制需要长期保留的字段 |
| `SourceStatus` | gap / overrun / reset / unavailable + 连续性边界 | 驱动 `StateStatus` 的状态转移（SEM-18） |

所有输入必须能表达"缺失"：`Missing`、`Unresolved`、`NotObserved`、`OutsideDomain`
不与 PID 0 混用（SEM-02/03）。任意输入都有确定的 `Applied / Duplicate / Ignored /
Ambiguous / Rejected` 结果（C-06A）。

## 4. core 拥有的状态（ProcessTracker 独占）

- 代际安全身份：`ProcessDomain`、`ProcessKey`（domain/session, TGID, generation）、`TaskKey`、identity evidence。
- live forest：current generation 索引、task membership、creation lineage 与 current parent
  （双向 children 索引）、edge provenance/quality。
- 有限 history：bounded tombstone、generation 计数、anti-reuse 安全态、可配置用户历史。
- `StateStatus`：initialization / coverage / continuity / assurance facets / freshness / anomalies。
- 每个 `ProcessChange` 的已提交 revision + ordinal 与 terminal summary。

核心**不拥有**：事件源连接、`/proc` 文件描述符、异步运行时、channel、
用户名解析结果、告警与日志格式、持久化存储。

## 5. 输出（core 的对外契约）

| 输出 | 形式 | 承诺 |
|---|---|---|
| `ProcessView<'a>` / `ReadView<'a>` | 借用式查询（current/get/parent/children/ancestors/descendants） | 无 I/O、无状态修改、同 revision 一致视图、不复制 String |
| `ProcessChange` + `BatchReport` | 已提交状态效果的描述 + 前缀提交/停止点/revision | `kind` 只描述效果，`cause/evidence` 单独表达依据（SEM-17A） |
| `StateStatus` | O(1) 全局状态 + 局部 completeness | 明确"已知/推测/不可知/覆盖不到"（完成标准 #12） |
| `ApplyOutcome` | 逐项结果 | `Applied/Duplicate/IgnoredStale/Ambiguous/Rejected` |
| terminal payload | `ProcessRetired` 最小摘要 | `historyPolicy=None` 下仍可独立解释（完成标准 #14） |

非目标输出：默认 JSON、默认 pstree 文本、username 字符串、进程名匹配查询、
以及任何需要写事务后再次查询 tracker 才能解释的内容。

## 6. 明确非目标（不是 0.6 的职责）

- 打开 netlink / BPF / audit / connector socket。
- 把 `/proc` 当作唯一信息来源（procf 只是 adapter 之一）。
- 资源监控（CPU/mem/IO）、进程控制（kill/supervision）、策略判断。
- 用户名解析、告警、日志格式、业务标签（`comm` 搜索不进入核心拓扑定义）。
- 长期事件数据库、无界事件日志。
- 默认 JSON / pstree / fsmon 专用 DTO。
- 自动合并多来源多时钟去重（v1：由 caller/adapter 提供已排序逻辑输入流，SEM-16）。

## 7. 平台与依赖边界

- core 是 **Linux-only**（`cfg(target_os = "linux")` 门控，非 Linux 得到清晰编译错误，
  而不是无关的 libc symbol 错误）。
- core 依赖树：**无** `proc-connector`、`libc`、`serde_json`、async runtime。
  `default = []` 时 `cargo tree` 验证为空（ADR-002）。
- core 内部无 `Mutex/RwLock` 等同步原语，不强制 `Arc`，不加载外部资源（§5.3）；
  并发 wrapper（`SharedProcessTracker`）是 core 之外的独立层（RUN-15）。
- core 不依赖 std 全局分配器与全局锁：热路径零临时堆分配是完成标准 #8 的硬承诺。

## 8. Source capability 表（A-04）

每个来源能提供什么身份、顺序、gap 和 metadata —— 决定该来源能达到的
assurance 上限（`continuous / best-effort / gapped`）与 identity evidence 等级（SEM-05A）。

| capability | proc-connector | procf polling | eBPF | audit | offline replay |
|---|---|---|---|---|---|
| TID/TGID 完整字段 | 是（parent/child 全带） | 是（stat/status） | 是 | 是 | fixture 自带 |
| start-time ticks（strong evidence） | 否（需 procf 补） | 是（stat field 22） | 否（可带 boot ns） | 可查（依赖规则） | fixture 自带 |
| 顺序域 | per-CPU sequence，**非全局序**，仅同 CPU 内可检 gap | 无跨快照序 | 内核侧单调，per-CPU ring | 全局近似，可有乱序 | fixture 自带 |
| gap/overrun 信号 | 有（overrun 计数/seq 跳变） | 无（快照间未知，SEM-20） | ring 丢失计数 | 有丢失标记 | fixture 自带 |
| coverage | 事件驱动=完整，初始快照需 procf 补齐 | 受 hidepid/权限影响，可 partial | 事件驱动=完整 | 取决于规则覆盖 | fixture 自带 |
| metadata（comm/cmdline/uid/exe） | 无（纯 numeric） | 全（按需投影） | comm 等有限 | 有限 | fixture 自带 |
| 连续性 epoch | 连接期（reset 只断连续性） | 每次 snapshot 为 point-in-time | 程序运行期 | 订阅期 | fixture 自带 |
| 可达 assurance 上限 | 事件连续期：continuous；有 gap 即降级 | 快照时刻 authoritative，间隙不声称连续 | 连续但需处理 ring 丢失 | best-effort | fixture 声明 |

映射规则（输入 plan §1.1 / SEM-05A）：
- strong identity evidence（可跨 gap 比较）：同一 domain 内可比较的 start-time ticks、
  birth token、pidfd 等价身份。procf 提供；connector 不提供。
- contextual evidence（依赖无 gap 的 continuity epoch）：per-CPU sequence、单调时间。
- absent/ambiguous：只有 raw PID/TGID。此时核心必须返回确定 `Ignore/Reject/Ambiguous`，
  不得猜测命中 current generation。

## 9. Adapter 策略

- procf snapshot adapter、proc-connector adapter：**companion crate 或 core 的 optional
  feature，绝不进入 core 的 default 依赖图**（ADR-002）。
- offline replay：先作为测试 fixture/确定性 reference adapter（I-01/I-02），RUN-14 升为公开 adapter。
- eBPF/audit-shaped：至少提供一个 fixture 与示例证明同一核心可驱动（I-18）。
- polling-only monitor：仅周期 snapshot + reconcile 的官方示例（I-19）。
- adapter 的 fidelity 必须如实反映到 `StateStatus`；任何 adapter 都不得要求修改核心
  enum 来适配其私有 handle/runtime 类型（Phase I 验收）。

## 10. 验收（Phase A 对应项）

1. 四种非 fsmon 数据流（procf、connector、eBPF/audit、replay）都能映射到同一组
   `Snapshot/Observation/Status`——由 §8 能力表与 RUN-14 的 adapter Gate 证明。
2. 核心文档（0.6 起）不出现 socket、运行时、JSON、username 或 fsmon 专用字段——
   本文件 §3~§6 即为边界；RUN-05 的类型层与 RUN-16 的 feature 层落实。
3. 每个"不知道"的状态都有类型表达，不依赖 magic value——见 `SEMANTICS.md`（RUN-02）与 C-05/C-06A。
