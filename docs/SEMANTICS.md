# SEMANTICS

> **RUN-20 修订**（零兼容重构，ADR-007）：输入模型由单一 `Observation` 枚举
> 拆为四个正交协议——`LifecycleEvent`（Spawn/Exec/Exit/ParentObserved，
> `apply_events`）、`Snapshot`（`reconcile`）、`ProcessMetadata`（`enrich`）、
> `SourceHealth`（`report_health`）。`TaskKind` 删除（由
> `SourceCapabilities.thread_granularity` 声明替代）；`Exit` 携带
> `scope: Task|Process`；`IdentityEvidence` 收敛两态。本文档的语义判定
> （§7 不变量、§11 判定表）不变，差分测试继续对照。 —— proc-tree 0.6 语义规范（RUN-02 产物）

> 本文冻结 plan 第 4 节 SEM-01~SEM-25、核心不变量与语义矩阵。每条语义给出
> 候选规则、Linux/来源证据、最终规则、反例和至少一个测试向量（G- 编号，
> 清单见 §10）。**本文是 RUN-03 reference model 与 RUN-06 起核心实现的唯一
> 行为来源；本文出现"待定"即 Gate 失败。**
>
> 证据来源（§13）：cn_proc UAPI/cn_proc.c（内核源码）、clone(2)、
> PR_SET_CHILD_SUBREAPER(2const)、pid_namespaces(7)、/proc 文档。

## 0. 阅读约定

- 身份域 = `ProcessDomain`；会话 = `TrackerSession`；来源期 = `SourceEpoch`（SEM-01）。
- `ProcessKey` = `(domain, TGID, generation)`（SEM-05）；`TaskKey` = `(domain, TID, generation)`（SEM-07）。
- 输入统一为 `Observation` / `SnapshotEntry`+`SnapshotMeta` / `SourceStatus`（ARCHITECTURE §3）。
- 任何输入的结果为五种之一：`Applied / Duplicate / IgnoredStale / Ambiguous(reason) / Rejected(reason)`（§11）。
- 证据强度（SEM-05A）：`strong`（跨 gap 可比较）、`contextual`（依赖无 gap 连续性）、`absent`。

---

## 1. Process domain、会话与来源期（SEM-01~03）

### SEM-01 身份域、tracker 会话、来源期三分离

- **候选**：三种边界混为一个"系统"概念，source reset 被当成 reboot。
- **证据**：boot id（`/proc/sys/kernel/random/boot_id`）与 PID namespace 是不同维度；
  connector 重连（PROC_CN_MCAST_LISTEN 再次订阅）不改变 PID 编号语义；
  cn_proc 事件按 init PID namespace 报告（cn_proc.c `task_is_in_init_pid_ns` 门）。
- **最终规则**：
  - `ProcessDomain` =（boot identity，PID namespace 空间，调用者选择的 ID/visibility scope）。
    只有证据确认 boot 变化（boot_id 改变）或 PID namespace/domain 确认变化时才切换
    ProcessDomain；切换后旧 domain 全部节点进入封闭历史，不迁移。
  - `TrackerSession` = 单次 tracker 实例的 generation 分配与 key 序列化边界；
    session 变化不改变 domain，generation 计数器可以重置但不得重用已分配的 generation id。
  - `SourceEpoch` = 某个来源（connector/BPF/audit/replay）的连接与连续性区间；
    source reconnect/reset 只切断该来源的 continuity，不等于 reboot/namespace 变化，
    也不割裂仍存活的 process generation（不变量 15）。
- **反例**：connector 断线重连后把整个 live forest 当新系统重建 → 违反 SEM-01
  （generation 割裂、tombstone 与 live 重复）。
- **测试向量**：G-DOM-01 source reset 后 live generation 不变、continuity 降级；
  G-DOM-02 boot_id 变化 → 新 domain，旧 domain 封闭；
  G-DOM-03 connector 重连（重新 listen）不产生新 ProcessDomain。

### SEM-02 跟踪域外父节点的表达

- **候选**：用 PID 0 / `unknown` 表达所有缺失（0.5 行为）。
- **证据**：0.5 的 `unknown` link 无法区分 root/outside/missing/cycle/stale（BASELINE 3.2.13）。
- **最终规则**：父关系在跟踪域外时的表达是显式枚举，不与 PID 0 混用：
  - `OutsideDomain`：父存在但属于不同 ProcessDomain（如 namespace 边界、adapter scope 外）；
  - `Unresolved`：父身份已知存在但尚未匹配到 generation（如 child birth 早于 parent 观察）；
  - `NotObserved`：父在捕获窗口/快照中未出现（partial coverage），且无信息判断是否存在；
  - `Root`：确实无父（PID 1 或用户 scope 根，由 domain 定义决定）。
  PID 0 只出现在"来源明确报告的 0"（如 `ppid=0` 的 parse 兜底），核心不构造它。
- **反例**：partial snapshot 缺父 → 记 `NotObserved`，不得伪造 `Unresolved` 或 PID 1。
- **测试向量**：G-REL-06 parent outside domain 的边表达与查询。

### SEM-03 visibility / coverage 可区分

- **最终规则**：`Coverage` 至少区分：`FullSystem`（初始 PID namespace、无 hidepid 缺口）、
  `NamespaceScoped(domain)`、`Degraded(scope_expired)`、`Partial(reason)`（hidepid/
  permission/scan 竞态），以及每次 snapshot 的逐项 visibility report
  （per-entry ok/skipped/permission-denied/raced）。
- **反例**：hidepid 下 partial snapshot 把不可见进程判为 exited（0.5 无此概念）。
- **测试向量**：G-COV-01 partial coverage 不退休不可见节点（M-04 矩阵）；
  G-COV-02 hidepid/permission denied → Partial + 不删除不可见节点。

---

## 2. Process、task 与 thread（SEM-04~09C）

### SEM-04 类型化 ID

- **证据**：Linux `clone(2)`：CLONE_THREAD 创建共享 TGID 的 task；TID/TGID 是不同域。
- **最终规则**：核心 API 使用 typed newtype：`Tid`、`Tgid`、`Pid`（= process/TGID 语境，
  仅在文档与 compat 层允许；核心内部不用裸 `u32` 互指）。`TaskKey` 与 `ProcessKey`
  不得混用；错误类型由编译器阻止。
- **测试向量**：G-ID-01 类型系统不允许 tid 直接充当 tgid 构造 ProcessKey。

### SEM-05 外部 ProcessKey 与内部 NodeId

- **候选**：以 `start_time_ns`（已换算纳秒）或事件 timestamp 做唯一身份。
- **证据**：0.5 的 `start_time_ns` 是 jiffies→ns 换算结果（proc.rs），换算引入截断；
  事件 timestamp（connector `ktime_get_ns`）是事件发生时间，不是进程诞生时间。
- **最终规则**：
  - `ProcessKey = (domain, TGID, internal_generation)`；generation 由 tracker 分配，
    0.5 的纳秒化 start_time 不作 key 成分。
  - `/proc/PID/stat` field 22 的 **raw start-time ticks** 是 identity evidence（strong，
    同 domain 内可比较）；adapter 不得先换算成纳秒再当 key。display/export 边界才换算秒。
  - event timestamp 永远不能冒充 process start time（Exec 不得覆盖 start evidence）。
  - 内部 `NodeId`（arena 布局，RUN-09 定）不泄漏到 public API。
- **反例**：同一 raw PID 两代有不同 start ticks；若 key 只含 start ticks 的纳秒截断值，
  两代可能碰撞。
- **测试向量**：G-ID-02 同 PID 两代 → 两个 ProcessKey；
  G-ID-03 旧代 exit 晚到不命中新代（M-06A）。

### SEM-05A identity evidence 的强弱与可比性

- **最终规则**：
  - `strong`：同 domain 内可比较的 start-time ticks、birth token、pidfd 等价身份、
    来源保证等价的证据；strong 可跨 source gap 断言同一 generation。
  - `contextual`：依赖无 gap 的 continuity epoch（per-CPU sequence 邻接、单调时间带）；
    跨 gap 不可单独成立。
  - `absent/ambiguous`：只有 raw PID/TGID，且 continuity/history 无法证明归属。
  - 对 `absent/ambiguous` 的生成事件必须返回确定的 `Ignore/Reject/Ambiguous`，
    **绝不默认命中 current generation**（不变量 7）。
  - 证据等级随新证据单向升级：`absent → contextual → strong`（升级必须由证据驱动，
    不得仅凭时间流逝）；任何等级的**降级**（来源重置、gap、evidence 失效）
    必须伴随 assurance 降级与 `ChangeCause::ReconcileDiff/Policy` 记录。
- **反例**：connector 只给 PID/TGID，重启后同 PID 事件直接命中 current。
- **测试向量**：G-EVI-01 absent evidence 的 fork → Ambiguous，不建 provisional 也不改 current；
  G-EVI-02 contextual → strong 升级路径。

### SEM-06 provisional generation

- **最终规则**：只收到 fork/出现观察但尚无 start-time evidence 时，分配
  provisional generation（`Status::Provisional`）；后续确认身份时补充 evidence
  **并把该节点提升为 confirmed**，绝不换成另一个逻辑节点（不变量 3/4 相关）。
  provisional 节点与 confirmed 节点同 key 空间，但不得作为当前父边目标参与
  `ObservedBySnapshot` 的 current 判定；parent 边指向 provisional 节点时
  provenance 记 `Unresolved`。
- **反例**：fork 先到、snapshot 后确认 start ticks，若先建节点 A 再删 A 建 B，
  引用 A 的历史 key 失效。
- **测试向量**：G-LIF-05 exec-before-birth 合并到 provisional（M-03 矩阵）。

### SEM-06A task/process 分类允许 Unknown

- **最终规则**：任务分类 `TaskKind = Process | Thread | Unknown`。完整 TID/TGID 来源
  （connector F/E/X 的 pid/tgid 对、procf stat）由 core 规范为新 task 或新 process；
  只提供 PID/PPID 的低保真 adapter 不虚构 TGID，不宣称 full task，
  其进程边按 PID 投影并在 assurance 中标注 `point-in-time`。
- **测试向量**：G-TSK-04 低保真源（仅 pid/ppid）→ Unknown 分类 + 不推断 task exit。

### SEM-07 TaskKey 与 task → process membership

- **证据**：clone(2) CLONE_THREAD 共享 tgid；`/proc` PPid 是 real_parent 的 TGID；
  cn_proc FORK 带 parent_pid/parent_tgid/child_pid/child_tgid。
- **最终规则**：
  - `TaskKey = (domain, TID, generation)`；每个 live task 恰好属于一个 process generation
    （不变量 5）。thread fork（`child_tid != child_tgid`）只新增 task，不新增 process node。
  - 非 leader 线程 fork 出的 child process：其 **process 父边 = parent TGID 对应的
    generation**，不按 parent TID 建进程边（不变量：非 leader fork 不产生错误父子）。
  - 非 leader 线程 exec（de_thread，见 SEM-09B）：exec 后该线程成为新 leader，
    **进程的当前 TGID 变为该线程的 TID**；进程 generation 延续（creation lineage 不变）。
    只有 leader（pid==tgid）exec 才完全不动 TGID。
  - thread exit 不结束 process；必须处理：其他线程终止、leader 变更、旧 TID 观察丢弃。
- **反例**：非 leader 线程 exit 被投影成 process exit（0.5 无法区分，BASELINE 3.2.7）。
- **测试向量**：G-TSK-01 thread fork 不新增 process；G-TSK-02 非 leader fork 的
  child process 父边 = parent TGID 代；G-TSK-03 非 leader exec 后 TGID 迁移。

### SEM-08 定义 task/process 上下文覆盖不全的域

- **最终规则**：核心明确 `TaskCoverage` 域（见 SEM-09A）；v1 内部保留最小 task
  信息（task 计数、TID 存活/退出、leader 身份），即使对外不暴露完整 task 查询
  （SEM-09 决定）。不得把"task 层缺失"误当"进程层事实"。

### SEM-09 评估是否对外暴露完整 task 查询

- **最终规则**：v1 **不对外**暴露完整 task 查询 API；但内部必须保留正确投影
  process topology 所需的最小 task 信息（继承 SEM-08 最小集），并保证 task 层
  数据不泄漏到进程级查询造成错误语义（如 task exit 被投影成 process exit）。

### SEM-09A TaskCoverage

- **最终规则**：`TaskCoverage = Complete | Partial`。只有 task coverage `Complete`
  且确认最后一个 task 退出，或来源明确提供 `ProcessExited` 权限证据时，
  才能结束整个 process（不变量 6/17）。leader 先退出而其他 task 存活 →
  `ProcessStatus::Live`（leader 缺失记录为 task 事件，不改变进程节点）；
  coverage `Partial` 时不得用 task count 推断 `ProcessExited`。
- **测试向量**：G-TSK-06 最后一个已知 task 退出但 coverage=Partial → 不推断 exit，降级。

### SEM-09B exec 语义：image epoch

- **证据**：execve 不改变 TID/TGID（leader 情形）；非 leader 情形 de_thread 使
  调用线程成为新 leader（kernel/fs/exec.c），TGID 迁移到该 TID。
- **最终规则**：
  - exec **不创建新 `ProcessKey`**：同一 generation，只推进独立 `image_epoch`
    （+1 一次），并使失效的 image metadata（comm/exe）失效/刷新（不变量 16）。
  - 非 leader exec：generation 延续（lineage/epoch 同规则），但 current TGID 迁移到
    exec 线程 TID，`ProcessKey.tgid` 随之更新（generation 成分不变）。
  - duplicate Exec（同 EventId 重复送达）不推进 image epoch、不产生重复 Change
    （不变量 18）。
  - **snapshot-only 来源的诚实降级**：快照只看得到 TGID G 消失、TGID T 出现且
    start ticks 不同 → 无事件证据时**不得**断言同代延续，按"G 代退休 + T 新代"
    处理并保持 `StateStatus.continuity` 如实；connector 等带 EXEC 事件证据的来源
    可断言延续。这是"已知事实 vs 推测事实"的分界线（完成标准 #3/#12）。
- **反例**：snapshot-only 把非 leader exec 当作 exec 延续并保留旧 TGID 键。
- **测试向量**：G-EXE-01 leader exec：key 不变、epoch+1；G-EXE-02 非 leader exec
  （事件源）：TGID 迁移、epoch+1 一次；G-EXE-03 非 leader exec（快照源）：退休+新代；
  G-EXE-04 duplicate exec 不重复（M-06A）。

### SEM-09C snapshot 必须表达 task/process 状态

- **最终规则**：`SnapshotEntry` 携带 task/process 状态（至少 zombie/stopped/dead 证据）。
  已确认退出的 generation 不能因为后续快照仍看到 zombie 而被复活为 running
  （不变量 9 相关；F-12 zombie 不复活）。snapshot 中的 zombie 是"已退出但未被
  wait 的残留"，进程 generation 已终结；若 snapshot 显示 zombie 的 TID 属某 live
  process，只作 task 级证据。
- **测试向量**：G-SNP-05 zombie 出现不复活 exited generation（M-04A 矩阵）。

---

## 3. 关系语义（SEM-10~13）

### SEM-10 区分 creation lineage 与 current parent

- **证据**：内核只有 real_parent 一种现时关系；PPID 会因父退出/子 subreaper/
  namespace 变化而改变；fork 时的创建者关系在历史上固定。
- **最终规则**：两个概念必须分开建模：
  - `creation lineage`：fork 时的创建者关系，指向 `ProcessKey`，历史不可被 PID 复用改写；
  - `current parent`：内核当前 PPID 关系，可能因 exit、subreaper 和 namespace 变化。
- **测试向量**：G-REL-02 lineage 不被复用改写。

### SEM-11 决定 v1 是否同时保存二者

- **最终规则**：**同时保存**（v1 决策，plan 推荐方向）：
  - live forest 查询使用 current parent；
  - history/因果查询可使用 creation lineage；
  - current parent 暂不明时标记 `Unresolved`/`Stale`，**不伪造 PID 1**
    （0.5 3.2.9 修复；不变量：父退出后孩子不自动挂 PID 1）。
- **测试向量**：G-REL-01 父退出后 current parent 未观察 → Stale 而非 PID 1。

### SEM-12 current parent 的 provenance/quality

- **最终规则**：current parent 边带 provenance，至少：
  `ObservedBySnapshot` / `ObservedByEvent`（Reparented/Fork 观察）/
  `Inferred`（subreaper 集合已知时的 best-effort，v1 不做）/
  `Unresolved`。assurance 分面（SEM-18 状态表）按边 provenance 独立计算：
  members 集合可信 ≠ parent 边可信（§5.1）。
- **测试向量**：G-REL-03 边 provenance 正确投影到 StateStatus.assurance。

### SEM-13 cycle 策略

- **最终规则**：发现会成环的输入边：**拒绝该边**（不建边），保留节点，产出
  `ProcessChange`（anomaly）并降低该子图 quality；任何情况下 live forest 的
  current 边不得静默成环（不变量 13）。查询路径有 cycle 上限防护（H-07）。
- **反例**：竞态下 parent 指向后代 → 若直接建边形成环。
- **测试向量**：G-REL-04 环输入 → 边被拒 + anomaly change + 不 panic；
  G-REL-05 深/宽/corrupt 拓扑查询不递归溢出（H 验收）。

---

## 4. 时间、顺序与来源能力（SEM-14~17A）

### SEM-14/14A ObservationMeta 与紧凑 SourceHandle

- **最终规则**：`ObservationMeta` = `source_id`、`source_epoch`、可选 timestamp、
  clock domain、可选 cursor/order domain。热路径事件不重复携带大 capability 描述：
  先注册 `SourceDescriptor`（capability/clock/coverage 声明），Observation 只带紧凑
  `SourceHandle`（u16 index 级）+ 必要 timestamp/cursor（不变量：事件字面最小）。
- **测试向量**：G-META-01 Observation size_of 有上限（C-07，监控值，RUN-05 定基线）。

### SEM-15 不假设全局顺序

- **证据**：cn_proc 的 `msg->seq` 是 **per-CPU** 计数（cn_proc.c
  `DEFINE_PER_CPU(struct local_event)`，`__this_cpu_inc_return`），且
  `cn_netlink_send()` 失败时消息不发送但 seq 已递增（可检 gap）。
- **最终规则**：per-CPU sequence 只用于**同 CPU 内** gap 检测与单调校验；
  跨 CPU 顺序不可比较，不能当全局 sequence（0.5 无此概念，勿引入全局序假设）。
  audit/BPF/polling/replay 的顺序/丢失保证各不相同，见 ARCHITECTURE §8 能力表。
- **反例**：两 CPU 的 seq 做全局 gap 检测 → 误报 gap / 误排顺序。
- **测试向量**：G-ORD-01 同 CPU seq 跳变 → gap；G-ORD-02 跨 CPU 事件不依赖 seq 排序。

### SEM-16 多来源边（v1）

- **最终规则**：core 数据类型允许标识 source；v1 由调用者/adapter 提供**已排序的
  逻辑输入流**（每个来源一个 stream），核心不承诺自动合并多时钟多来源去重。
  同 source 内到达顺序即处理顺序；跨 source 冲突时按 policy 记录 anomaly
  不猜测（`Ambiguous` 结果）。
- **测试向量**：G-SRC-01 双来源同事件 → 第二个 `Duplicate`；G-SRC-02 跨源顺序
  冲突 → Ambiguous/按配置拒绝。

### SEM-17 重复、迟到、乱序的确定结果

- **最终规则**（判定表详见 §11）：
  - 重复（同 EventId/同证据内容）→ `Duplicate`，不推进 revision/epoch，不产 Change；
  - 迟到（target generation 已退休）→ 若 evidence 能定位旧代 → `IgnoredStale`
    （旧代节点已 tombstone，不复活）；无法定位 → `Ambiguous`；
  - 乱序（可排序来源中旧 cursor 晚到）→ 按 cursor 判定，晚于当前边界 → `IgnoredStale`；
  - 结果**不依赖**内部 HashMap 状态，全部由确定性规则推出。
- **测试向量**：G-DUP-01/02/03 duplicate、late、out-of-order（M-02 矩阵）；
  G-LATE-01 旧代 exit 晚到不影响 current（M-03 矩阵）。

### SEM-17A Change 的效果与依据正交

- **最终规则**：`ProcessChange { kind, cause, evidence, commit revision, ordinal }`：
  - `ChangeKind`（`ProcessAppeared/ProcessRetired/TaskAppeared/TaskRetired/ParentEdgeChanged/
    ImageChanged/StateStatusChanged/Anomaly...`）只描述**已提交的状态效果**；
  - `ChangeCause` = `ObservedEvent / ObservedSnapshot / ReconcileDiff / Inferred(rule) /
    Policy(reason)`，关联 source handle、boundary/cursor 与 evidence strength；
  - 只有来源 capability 与证据明确时才允许 `ObservedEvent` 细化出
    `Fork/Exec/Exit`；snapshot 首次出现 = `ProcessAppeared + ObservedSnapshot`；
    complete snapshot 的 change 描述"tracker 在一次 commit 做了什么"，`cause/evidence`
    解释"为什么可以这样做"；
  - 下游不得从 variant 名反推可信度（完成标准 #13）：snapshot-diff 退休与
    observed Exit 退休的 `ChangeKind` 可以相同，`cause/evidence` 必须不同且序列化可区分。
- **测试向量**：G-CHG-01 两种退休 cause 序列化可区分；G-CHG-02 change 与已提交
  revision 一致（Phase E 验收）。

---

## 5. 状态质量（SEM-18~21）

`StateStatus` 至少分面（§4.5）：initialization、coverage、continuity、
assurance（membership / lineage 独立）、freshness、anomalies。

### SEM-18 SourceStatus 状态转移表

状态机：`continuous → gapped → reset` 与 `unavailable`，逐来源维护并汇入全局。

| 当前 | 输入 | 新状态 | 全局影响 |
|---|---|---|---|
| continuous | 正常事件 | continuous | 无 |
| continuous | seq/cursor 跳变（同 CPU） | gapped | 覆盖区间记为 GapInterval；continuity 降级 |
| continuous | Overrun 计数变化 | gapped | 同上 |
| gapped | 覆盖足够范围的 complete reconcile | continuous（新 continuity epoch） | 在新边界建立 authoritative current（SEM-19） |
| 任意 | Reset（重连/重订阅） | reset（新 epoch 从 0 开始） | 事件缺失区间记录；live generation 不动（SEM-01） |
| 任意 | Unavailable（fd 关闭等） | unavailable | continuity 停表；freshness 冻结 |
| unavailable | 恢复 | continuous/gapped | 依 barrier/cursor 证据 |

- **测试向量**：G-STA-01~04 上述四行各一（M-02 gap/reconcile 状态机）。

### SEM-19 边界有效性 vs 历史连续性

- **最终规则**：
  - 满足 scope 的 complete reconcile 可在新边界建立 authoritative current state，
    并开启新 continuity epoch（不变量 8）；
  - gap 覆盖的历史区间**永久未知**，不能被后来的 snapshot 追溯修复或从记录中抹掉；
  - partial snapshot 既不能永生不可见节点，也不能清除 current/history gap（F-06）。
- **测试向量**：G-GAP-01 gap 后 complete reconcile → 状态升级但 gap 区间保留。

### SEM-19A GapInterval / continuity epoch 保存

- **最终规则**：核心保存 bounded `GapInterval`（来源、起止 boundary/cursor、长度上限）
  与 continuity epoch 信息，使 `resolve_at`、history lineage 与审计调用者能识别
  不可证明区间。历史不无界增长：GapInterval 可压缩合并，但不被篡改删除。
- **测试向量**：G-GAP-02 resolve_at 在 gap 区间内返回可解释失败。

### SEM-20 polling-only 的诚实表达

- **最终规则**：polling 来源在快照时刻可以 authoritative；两次快照之间
  **不声称**连续事件覆盖（continuity = `point-in-time`），`StateStatus.freshness`
  记录最后可信 snapshot 边界（不变量：快照边界外无事件推断）。
- **测试向量**：G-POL-01 两次快照间的事件不假定被覆盖。

### SEM-21 全局 StateStatus O(1)

- **最终规则**：`tracker.status()` O(1) 返回全局 `StateStatus`（合并自各来源
  快照汇总字段）；node/edge view 可暴露局部 completeness（`read view` 携带）。
- **测试向量**：G-STA-05 O(1) 断言（benchmark 在 RUN-04/09 测，功能上 status
  不依赖遍历）。

---

## 6. History（SEM-22~25）

### SEM-22 有限 history vs 长期事件库

- **最终规则**：核心只保留 bounded tombstone、generation identity、父 key、
  lifecycle boundary 与按 policy 的 metadata；完整事件流持久化交给
  `ChangeSink`/外部存储（G-09），核心不实现事件数据库。
- **测试向量**：G-HIS-01 history 上限内可查询、超限 HistoryPruned。

### SEM-23 身份安全与用户可查询历史分离

- **最终规则**：`HistoryPolicy = None | Bounded(count)`（time/bytes 在 RUN-12
  内存测量后决定）。`None` 只关闭**用户可查询**的 tombstone/metadata/history，
  仍保留最小 identity 安全态（generation counter、anti-reuse 摘要），
  **迟到事件在 None 下仍不得命中新 generation**（不变量：3.2.8 修复；
  完成标准 #14）。
- **测试向量**：G-HIS-02 None 下旧代 exit 不命中新代；G-HIS-03 无界历史上限。

### SEM-24 `resolve_at(pid, time)`

- **最终规则**：`resolve_at` 仅在 clock domain 可比较且生命周期连续（无 gap 覆盖该
  时刻）时提供；否则返回可解释错误，要求调用者使用 `ProcessKey`，不假装精确。
- **测试向量**：G-HIS-04 gap 区间 resolve_at 失败可解释。

### SEM-25 eviction 规则

- **最终规则**：history compaction/TTL **只能删除 exited/tombstone**，绝不能淘汰
  live node（不变量 10）。
- **测试向量**：G-HIS-05 churn 下 eviction 不碰 live。

---

## 7. 核心不变量（debug invariant checker 统一校验，D-07）

1. 一个 domain 内，每个 raw TGID 最多有一个 live current generation。
2. `current process index[tgid]` 只能指向 live process node。
3. 已分配的 `ProcessKey` 永不替代另一代。
4. 每条 resolved current edge 的 parent/children 双向索引一致。
5. 每个 live task 恰好属于一个 process generation。
6. task exit 不会在仍有活 task 时结束 process。
7. 旧 generation 的 observation 不能修改当前新 generation。
8. source gap 后状态质量只能由足够覆盖的 reconcile 升级。
9. partial snapshot 未出现的节点不能被当作 exited。
10. history compact/TTL 不能影响 live topology。
11. 查询不做 I/O，不修改状态。
12. 每个 `ProcessChange` 属于一个已提交 topology version；同一 batch 的 changes
    用 `commit_revision + ordinal` 表达，不承诺中间 ordinal 对应可查询外部版本。
13. live current-parent 关系无环。
14. metadata 缺失或变化不改变 process identity。
15. source reset 只丢 continuity，不改变 ProcessDomain 或 live generation。
16. `exec` 保持 ProcessKey 不变（leader）且只推进一次 image epoch。
17. task coverage 不完整时，task count 不能推断 `ProcessExited`。
18. duplicate observation 不改变 revision、image epoch，也不产生重复 Change。
19. query view 中的节点、边、revision 和 StateStatus 来自同一个已提交版本。
20. `ChangeKind` 只描述已提交状态效果；事实强度只来自显式 `ChangeCause/Evidence`；
    snapshot diff 不得产生伪造的 observed `Fork/Exec/Exit`。
21. `ProcessRetired` 的最小 terminal payload 在 history 关闭或立即剪裁后仍可独立
    解释，不要求再次查询 tracker。
22. batch 在任意停止点都不暴露半个 observation 的索引更新，已提交前缀、停止位置
    和最终 revision 必须由 `BatchReport` 精确表达。

---

## 8. 状态转移表

### 8.1 进程 generation 生命周期

| 事件/证据 | 前置 | 后置 | Change |
|---|---|---|---|
| Fork(child)，有生成证据 | — | `Provisional`（无 start ticks）/ `Live`（有） | ProcessAppeared(ObservedEvent) |
| Snapshot 首次出现，identity 匹配 provisional | Provisional | `Live` | ProcessAppeared(ObservedSnapshot) 或升级 |
| Snapshot 首次出现，无前驱 | — | `Live` | ProcessAppeared(ObservedSnapshot) |
| Exec(leader) | Live | Live，image_epoch+1 | ImageChanged(ObservedEvent) |
| Exec(非 leader，事件源) | Live | Live，TGID 迁移，epoch+1 | ImageChanged + ParentEdgeChanged/current 迁移 |
| 最后 task 退出 + TaskCoverage=Complete | Live | `Exited` → tombstone | ProcessRetired(ObservedEvent) |
| 最后 task 退出但 coverage=Partial | Live | Live + degraded | 无 Retired；TaskRetired + status 降级 |
| complete snapshot 未出现（身份未变） | Live | `Exited` → tombstone | ProcessRetired(ObservedSnapshot) |
| partial snapshot 未出现 | Live | Live（不变） | 无 |
| zombie 残留快照 | Exited | 不复活（保持 tombstone） | 无（anomaly 计数可选） |

### 8.2 task 生命周期

| 事件 | 前置 | 后置 |
|---|---|---|
| Fork(child_tid != child_tgid) | 组存活 | 新 task 入组；进程不变 |
| task exit（非最后） | task live | task retired；进程不变 |
| task exit（最后，coverage complete） | task live | task retired；**进程** → Exited |
| exec(非 leader) | task live | 该 task 成新 leader；进程 TGID 迁移；旧 leader task retired |

### 8.3 边（current parent）转移

| 观察 | 旧边 | 新边 |
|---|---|---|
| Fork 事件带 parent tgid | 无/Unresolved | ObservedByEvent |
| Snapshot 报告 PPID | 任意 | ObservedBySnapshot |
| Reparented 观察 | 任意 | ObservedByEvent |
| 父节点退休且无新观察 | ObservedByX | `Unresolved`/`Stale`（绝不伪造 PID 1） |
| 环输入 | 任意 | 边被拒 + anomaly（SEM-13） |

### 8.4 SourceStatus（SEM-18，见 §5 表）

### 8.5 快照 reconcile 阶段（F-05A 顺序强制）

1. 逐 entry 确认/建立 process 与 task generation（identity 优先）；
2. 全部 identity 已知后解析 parent edges（**扫描顺序不得决定拓扑**）；
3. 仅 complete coverage 下 sweep 未见 live generations；
4. replay capture window 内缓存的 observations；
5. 一次提交 revision + status。

---

## 9. capability → assurance 映射

| 来源组合 | continuity | membership assurance | lineage assurance | freshness |
|---|---|---|---|---|
| connector（continuous epoch，无 gap） | continuous | current | point-in-time（边观察而来） | 最后事件 boundary |
| connector 出现 gap 未补齐 | gapped | point-in-time | stale | 最后可信 boundary |
| polling 快照（reconcile 后） | point-in-time | current（快照时刻） | point-in-time | 最后快照时刻 |
| polling + connector 混合（bootstrap recipe，I-17） | continuous（事件期间） | current | current（快照刷新后） | 最后事件/快照 |
| replay fixture | fixture 声明 | fixture 声明 | fixture 声明 | fixture 声明 |

规则：membership（节点存在）可信 ≠ lineage（父边）可信（SEM-12）；事件缺失区间
导致 lineage 只能 `point-in-time/stale`，即使 membership 保持 `current`。

---

## 10. 语义矩阵与测试向量清单（A-03、M-02/M-03/M-04A）

每个向量 = `G-xxx`：输入序列 → 期望状态/Change/ApplyOutcome + 覆盖不变量。
RUN-03 fixture 必须逐条可重现；RUN-06 起核心必须通过全部向量。

### 10.1 Linux 语义矩阵（A-03）

| # | 场景 | 期望结果 | 向量 |
|---|---|---|---|
| M1 | process leader fork | 新 `ProcessKey`；父边 = parent TGID 对应 generation | G-TSK-01 |
| M2 | CLONE_THREAD（child_tid≠child_tgid） | 只新增 task；不新增 process node | G-TSK-01 |
| M3 | 非 leader task fork 新进程 | 父边连 parent process generation，不连 parent TID | G-TSK-02 |
| M4 | 非 leader fork 后 exec（事件源） | 同代延续、TGID 迁移、epoch+1 一次 | G-TSK-03/G-EXE-02 |
| M5 | 非 leader fork 后 exec（快照源） | 旧 TGID 退休 + 新 TGID 新代（诚实降级） | G-EXE-03 |
| M6 | 非最后 task 退出 | process 保持 live | G-TSK-05 |
| M7 | leader 先退出、worker 继续 | process 保持 live；leader task retired | G-TSK-05 |
| M8 | coverage 不完整 + 最后已知 task 退出 | 不推断 `ProcessExited`；状态降级 | G-TSK-06 |
| M9 | leader/non-leader exec（事件源） | key 不变（leader）或 TGID 迁移；epoch 恰 +1 | G-EXE-01/02 |
| M10 | 同 TGID 不同 start evidence | 旧 tombstone 与新 generation 并存 | G-ID-02 |
| M11 | 旧 generation Exit 晚到 | 不影响 current generation | G-LATE-01 |
| M12 | 同 EventId 重复 | revision/epoch/Change 均不重复 | G-DUP-01 |
| M13 | child birth 先于 parent | `Unresolved`；parent 后到解析到正确代 | G-REL-05（G-REL-06） |
| M14 | exec 先于 birth | 合并 provisional 或明确 Ambiguous，不建两个节点 | G-LIF-05 |
| M15 | exit 先于 birth | 不复活 exited；无定代则 Ignored/降级 | G-LIF-06 |
| M16 | 相同 timestamp 不同到达顺序 | 不依赖 timestamp 构造全序 | G-ORD-02 |
| M17 | parent exit 不伪造 PID 1 | lineage/current assurance 分别更新 | G-REL-01 |
| M18 | subreaper/namespace reparent | 仅观察（快照 PPID / Reparented）后才更新 current parent | G-REL-03 |
| M19 | parent TGID 被复用 | 旧 child edge 指向旧代，新观察连新代 | G-REL-07 |
| M20 | scan 期间进程消失 | raced-away 分类，不建零段节点 | G-SNP-01 |
| M21 | 多文件读取 PID 复用 | identity 验证失败 → 重试/跳过，不产 torn record | G-SNP-02 |
| M22 | permission denied / hidepid | partial coverage；不删除不可见节点 | G-COV-01/02 |
| M23 | reconcile window 内 gap | 提交已知修正，绝不进入 current | G-GAP-03 |
| M24 | exited generation 在快照中仍为 zombie | 不复活为 running | G-SNP-05 |
| M25 | tombstone 超 retention | live 不受影响；HistoryPruned ≠ NeverKnown | G-HIS-01 |
| M26 | 极深/超宽树 | 无递归溢出；复杂度/alloc 符合契约 | G-REL-05 |
| M27 | wrapper 同步模型 | loom 等价模型验证 version/guard/writer | G-CON-01 |

### 10.2 M-04A 竞态 fixtures

| # | fixture | 期望 |
|---|---|---|
| F1 | scan 期间 fork（快照缺新进程） | 下次 reconcile/事件补齐；本次不退休任何节点 |
| F2 | scan 期间 exec | 快照 identity 校验（start ticks 一致）后才更新 image；否则记 best-effort |
| F3 | scan 期间 exit | raced-away：节点保留至下次 reconcile 用 complete sweep 退休（G-SNP-01） |
| F4 | scan 期间 PID reuse | identity 冲突 → 不覆盖 current；anomaly + 按代处理（F-07） |
| F5 | gap 后 complete reconcile | 状态升级为 continuous；gap 区间保留（G-GAP-01） |
| F6 | gap 后 partial reconcile | 不退休不可见；continuity 保持 degraded |
| F7 | hidepid/permission denied | Partial coverage；不删除不可见节点（G-COV-02） |
| F8 | source reset/boot change | reset → continuity 降级；boot_id 变化 → 新 domain（G-DOM-02/03） |
| F9 | zombie 残留 | 不复活（G-SNP-05） |
| F10 | parent PID reuse | 新代 parent 观察连新代（G-REL-07） |
| F11 | exec-before-fork | 合并 provisional / Ambiguous（M14） |
| F12 | exit-before-birth | 不复活；IgnoredStale/降级（M15） |
| F13 | 相同 timestamp 不同顺序 | 不构造全序（M16） |
| F14 | reconcile-window gap | 已提交修正不进入 current（M23） |

### 10.3 M-02 property/model 向量

| # | 序列 | 断言 |
|---|---|---|
| P1 | 随机 observation 序列 | 每次 mutation 后不变量 1~22 全成立（D-07 checker） |
| P2 | duplicate/late/reordered | 结果与 §11 判定表一致；revision/epoch 符合 18 |
| P3 | PID reuse 交错 | 不变量 1/3/7 |
| P4 | unresolved parent 后补 | 不变量 4；边 provenance 正确 |
| P5 | gap/reconcile 状态机 | SEM-18/19 表 |
| P6 | history compact | 不变量 10；G-HIS-03 |

### 10.4 M-06A duplicate/late 专项

| # | 输入 | 断言 |
|---|---|---|
| D1 | 同 EventId fork×2 | 第二次 Duplicate；revision/Change 不重复 |
| D2 | 同 EventId exec×2 | 第二次 Duplicate；image epoch 不推进 |
| D3 | 同 EventId exit×2 | 第二次 Duplicate；tombstone 不重复 |
| D4 | 旧代 ambiguous 事件 | Ambiguous/Rejected；不命中新 generation |

---

## 11. ApplyOutcome 判定规则（Gate：任何输入都有确定结果）

| 输入情形 | 结果 |
|---|---|
| 证据充分且状态前驱匹配 | `Applied` |
| 同 EventId / 等价证据且已生效 | `Duplicate` |
| 目标 generation 已退休，evidence 可定位旧代 | `IgnoredStale` |
| 目标 generation 已退休且 evidence 无法定位 | `Ambiguous(stale_generation)` |
| 只有 raw PID/TGID，continuity/history 无法证明归属（SEM-05A absent） | `Ambiguous(no_identity_evidence)` |
| 跨 domain / 跨 session / key 非法 / 环边 / 来源被拒绝 | `Rejected(reason)` |
| 乱序但 cursor 可判 | 晚于边界 → `IgnoredStale`；早于边界 → `Applied`（前缀已含） |
| partial coverage 下未出现 | 不产生结果（仅 reconcile sweep 在 complete 下运行） |

判定不读取内部存储布局（HashMap 现状无关），全部由事件/证据/状态字段推导。

---

## 12. 0.5 行为 → 0.6 语义映射（验证现实观测可表达）

| 0.5 行为（BASELINE §3） | 0.6 语义结果 |
|---|---|
| Fork 插 tgid=0 占位（3.2.5） | 低保真源 → `TaskKind::Unknown`（SEM-06A）；完整源 → 规范 process/task |
| Exec 失败 unknown 覆盖（3.2.6） | Exec 不换 key；缺 evidence → `Ambiguous`，不覆盖（SEM-09B） |
| Exit 无 lifecycle 标记（3.2.7） | 最后 task exit + Complete coverage 才 Retired（SEM-09A） |
| `ExitedProcess::remove` 只带 raw PID（3.2.8） | Retired 用 `ProcessKey`；terminal payload 独立可解释（21） |
| 父退出强制挂 PID 1（3.2.9） | current parent 标 Stale，观察后才更新（SEM-11/12） |
| snapshot 只 insert 不删除（3.2.3） | complete sweep 退休 + partial 不退休（SEM-19/F-06） |
| 无 PID reuse 检测（3.2.1） | strong evidence 比对（SEM-05A）+ 不变量 7 |
| `descendants` 无循环防护（3.2.12） | 环边拒绝（SEM-13）+ 查询上限（H-07） |
| 0.5 的 resolve 隐含 /proc I/O | 查询零 I/O（不变量 11） |

所有 0.5 现实观测（含 bug 场景）都能在 0.6 语义下得到 §11 的确定结果；
0.5 的语义错误在 0.6 得到明确降级/拒绝，而不是静默错误行为。

---

## 13. 证据来源

- cn_proc UAPI：linux/include/uapi/linux/cn_proc.h（FORK 四元组、EXEC/EXIT 二元组、
  cpu、timestamp_ns=ktime_get_ns）。
- connector 实现：linux/drivers/connector/cn_proc.c（per-CPU seq：`DEFINE_PER_CPU(
  struct local_event)` + `__this_cpu_inc_return`；send 失败不发送但 seq 已递增；
  init PID namespace 门：`task_is_in_init_pid_ns`）。
- clone(2)：TID/TGID、CLONE_THREAD 共享 tgid、exec 语义。
- PR_SET_CHILD_SUBREAPER(2const)：孤儿被 reparent 到"nearest still living ancestor
  subreaper"，否则 init；属性不被 fork 继承、exec 保留。
- pid_namespaces(7)：孤儿由 namespace init 收养；跨 namespace 可见性。
- /proc 文档：stat field 22（starttime, jiffies since boot）；zombie 状态含义。
- 0.5 行为审计（RUN-00，已归档）。
