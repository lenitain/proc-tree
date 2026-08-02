# Baseline-0.5 —— 0.5 实现性能基线（RUN-04 产物）

> 本文件是 RUN-04 的产物：为 0.5（`compat_0_5`）实现建立可复现的
> 性能、分配、内存和并发基线。只记录 0.5 现实，不选型任何数据结构/锁/hasher
> （arena/SmallVec/Arc/锁决策留给 RUN-09）。新核心的任何性能判断必须能与此基线
> 对比（验收标准见 `RELEASE-CHECKLIST.md`）。
>
> 测量日期：2026-08-01；提交：`b2dd82f`；原始数据：`benchmarks/data/runs/`。

## 0. 机器与方法

| 项 | 值 |
|---|---|
| CPU | AMD Ryzen 5 5600（6C12T），powersave governor |
| 内核 / rustc | Linux 7.1.5-1-cachyos-bore-lto / rustc 1.97.1 |
| 计时工具 | 自研零依赖 chunk 计时 harness（`benches/baseline_0_5.rs`）：warmup 150ms → chunk 校准到 10ms 窗口 → 100 chunks → ns/op 与 chunk 级 p50/p99 |
| 重复性 | 完整 suite 跑 3 次取中位数；跨次 spread 见 §1 |
| 分配工具 | `benches/alloc_0_5.rs`：计数 global allocator（无 valgrind/dhat 时的 stable 方案）；计数含进程内所有分配（含 std 内部），数值为**上界** |
| workload | 合成拓扑（B-03 形状：star/chain/8-ary/realistic 低扇出），PID 1..=N，`ProcessInfo` 载荷固定（comm 7-12 字符、cmd ~30 字符、user root/alice、start_time 按 PID 派生）；无宿主 `/proc`（除明示的 parser 项） |
| 一键重现 | `bash scripts/bench-baseline-0.5.sh [runs]` |

计时列含义：`ns/op` = 3 次运行中位数；`p50/p99` = run-2 的 chunk 级每操作分位
（受调度噪声影响，仅作参考，不用于 Gate）；`total ops` = run-2 的 f() 调用总数
（batch 类基准每次 f() 处理一个 batch，单项操作数 = total × batch size）。

## 1. 噪声报告（3 次运行 spread）

spread = (max − min) / median × 100%，按 median ns/op 计（本次会话实测，
完整逐项见 `benchmarks/data/runs/spread.tsv`）。

| 分级 | 判定 | 指标 |
|---|---|---|
| 稳定 | spread ≤ 10% | 31/35 项（大多数 ≤ 5%） |
| 不稳定 | spread > 10% | `children_wide_root_10k` 19.1%、`ttl_eviction_sweep_10k` 20.6%、`is_descendant_depth32` 13.7%、`concurrency_1w16r` 11.2% |

注意：不稳定集合**跨测量会话会漂移**（本次 `display_realistic_1k` 稳定而上次
11.4%，`concurrency_1w1r` 上次 21.3% 本次 3.4%）。Tier B 成员每次重测时按当前
spread.tsv 重新认定。

## 2. 正式回归阈值（本基线结论）

按 plan 默认（5%/10%/3%）结合实测 spread 校准：

1. **Tier A（稳定指标）**：median ns/op 退化 > 5% → 必须审查；> 10% →
   必须书面解释。
2. **Tier B（本次会话 spread > 10% 的指标）**：median 移动超过各自实测 spread →
   审查；超过 2× spread → 书面解释。Tier B 成员按 `benchmarks/data/runs/spread.tsv`
   每次重测重新认定。
3. **分配数/分配字节**：计数分配器对固定 op 序列是**确定性的**（同一二进制
   每次产出完全一致的数字），任何 > 3% 的变化都意味着代码路径改变 → 必须审查。
4. p50/p99（chunk 级）不单独做 Gate 指标（调度主导、波动大）；同一 commit 的
   3 次运行中位数才是比较基准。
5. 比较环境约束：相同 CPU/内核/rustc/governor；CI 机器与基线机器不同时，
   CI 只做**相对退化**（同一机器上新旧核心对比），不做绝对值断言。

## 3. 计时基线（median of 3 runs，ns/op）

### 3.1 mutation（B-05 事件路径）

| metric | ns/op | p50 | p99 | 说明 |
|---|---|---|---|---|
| insert_upsert_10k | 168.1 | 166 | 188 | 有界池 upsert（PID 复用稳态） |
| insert_reparent_10k | 310.4 | 309 | 345 | 同 PID 换父（旧+新父索引双更新） |
| remove_reinsert_steady_10k | 196.8 | 196 | 219 | remove+insert 组合 op |
| remove_sweep_10k | 99.3 | 97 | 160 | 全新 10k store 全量 remove（全命中） |
| events_fork_batch_64 | 5.21µs/batch | 5.17µs | 5.55µs | = 81 ns/fork |
| events_fork_batch_1024 | 84.3µs/batch | 83.5µs | 90.1µs | = 82 ns/fork |
| events_exit_batch_64 | 26.0µs/batch | 27.2µs | 83.0µs | = 407 ns/exit（无孩子） |
| events_exit_batch_1024 | 414.5µs/batch | 433µs | 1.08ms | = 405 ns/exit |
| exit_orphan_child_10k | 115.4µs | 15.0µs | 1.21ms | 组合 op：insert 1 child + exit（含 3-String clone 重挂到 PID 1） |

### 3.2 query（B-05 查询路径）

| metric | ns/op | p50 | p99 | 说明 |
|---|---|---|---|---|
| get_hit_10k | 55.3 | 55.8 | 59.8 | cache 命中，深拷贝 3 个 String |
| get_miss_10k | 12.0 | 11.9 | 16.3 | 锁 + miss |
| resolve_hit_10k | 94.0 | 93.3 | 105 | 命中路径 **两次** get_process（3.3.2 已验证） |
| children_leaf_10k | 9.2 | 9.1 | 9.7 | 空 Vec clone |
| children_mid_10k | 9.2 | 9.1 | 9.7 | ~2-3 孩子 |
| children_wide_root_10k | 23.7µs | 25.8µs | 26.5µs | star 根 9999 孩子 Vec clone（Tier B） |
| descendants_full_10k | 362.3µs | 359µs | 397µs | 全树 BFS |
| descendants_deep_10k | 353.7µs | 350µs | 386µs | 10k 深链 BFS |
| siblings_mid_10k | 62.6 | 62.0 | 67.2 | get + children_of + filter |
| chain_links_depth32 | 4.04µs | 4.00µs | 4.46µs | 32 层 ancestry 链 |
| chain_json_depth32 | 6.50µs | 6.46µs | 6.93µs | 32 链 JSON（serde_json） |
| is_descendant_depth32 | 2.43µs | 2.41µs | 2.63µs | 祖先遍历（Tier B） |
| find_by_cmd_10k | 536.5µs | 532µs | 587µs | 全表扫描（每次 get 深拷贝） |
| find_by_user_10k | 538.8µs | 535µs | 578µs | 同上 |
| display_realistic_1k | **26.7ms** | 27.0ms | 28.5ms | 递归字符串拼接（3.3.10） |
| display_star_1k | 88.2µs | 87.6µs | 95.8µs | |
| tree_len_10k | 17.2µs | 17.4µs | 18.3µs | = all_pids() 全表 |

### 3.3 history 等价物（0.5 无 history，TTL 即剪枝）

| metric | ns/op | 说明 |
|---|---|---|
| ttl_eviction_sweep_10k | 271（Tier B，spread 20.6%） | 10k 同时过期后逐项 get：map.remove + children 索引清理 |

### 3.4 parser（B-06）

| metric | ns/op | 说明 |
|---|---|---|
| parse_entry_pid1 | 36.0µs | 完整 `/proc/PID` 4 文件解析（status/comm/cmdline/stat） |
| parse_fixture_status_pid1 | 5.09µs | 固定字节（PID 1 status 副本）+ 行扫描：纯解析部分 |
| start_time_pid1 | 8.48µs | stat 解析 + sysconf |
| uid_lookup_0 | 6.4ns | OnceLock 缓存命中 |
| snapshot_scan | 11.6ms / 314 pids | 真实 `/proc` 全扫描（宿主相关，信息性）；= 36.9µs/pid |

**每 PID open/read 数（静态，来自 src/proc.rs）**：`parse_proc_entry` 每 PID 读
**4 个文件**（status/comm/cmdline/stat），各 1 open + 1 read + 1 close = 12 次
文件 syscall/PID，另加 read_dir 的 1 项 + `uid_passwd_map` 首次读 `/etc/passwd`
（OnceLock 缓存）。与 0.5 行为审计记录一致（审计已归档）。

### 3.5 并发 wrapper（B-09，2s 固定墙钟，1 writer + N readers）

| metric | writer ops | reader ops | 说明 |
|---|---|---|---|
| concurrency_1w1r | 1,191,486 | 17,854,875 | reader 吞吐 ~8.9M/s |
| concurrency_1w4r | 623,162 | 13,372,620 | writer 掉 48%，reader 掉 25% |
| concurrency_1w16r | 213,237 | 10,911,820 | writer 掉 82%（Mutex 竞争，Tier B） |

reader 不随线程数扩展：0.5 全局 `Mutex<HashMap>` 序列化所有访问（3.3.5）。

## 4. 分配基线（counting allocator，上界）

| workload | allocs/op | bytes/op | 说明 |
|---|---|---|---|
| build_realistic_10k | 3.9 /node | 569.5 /node | 含 3 String + Entry + HashMap |
| insert_new_10k_ops | 4.1 | 468.5 | 新节点插入 |
| get_hit_100k_ops | **3.0** | **43.0** | 每次命中深拷贝 3 个 String（3.3.1 证实） |
| get_miss_100k_ops | 0 | 0 | |
| children_of_mid/leaf | **2.0** | **20.0** | for_each_child clone 整个 Vec（3.3.4 证实） |
| descendants_full_10k | 20,016 | 502,172 | 每节点 children Vec + queue（3.3.9） |
| chain_links_depth32 | 201 | 8,196 | 每层 ProcessLink + visited HashSet |
| chain_json_depth32 | 207 | 16,260 | |
| display_star_1k | 4,021 | 206,244 | 递归字符串拼接（3.3.10） |
| all_pids_10k | 1.0 | 80,000 | Vec<u32> 全表（3.3.3） |
| find_by_cmd_10k | 80,001 | 1,300,016 | 每 PID get 深拷贝 + to_string |
| events_fork_10k_ops | **0** | **0** | Fork 事件路径零分配（空 String + 预增长 map） |
| exit_no_children_10k_ops | ~0 | ~0 | |
| parse_entry_pid1 | 17.4 | 4,916.9 | |

峰值 RSS：timing suite 116 MB；alloc 二进制 10.4 MB（有界 store）。
## 5. 0.5 特性观察（基线事实；0.5 行为审计已随重构完成归档）

1. **reconcile 等价物**：0.5 无 reconcile；"校准" = `snapshot()` 再次全量 insert
   （只 upsert 不删除，§3.2.3）。批事件 = `handle_events`（逐个调 `handle_event`，
   无批锁，3.3.6）。
2. **无 eviction 的无界增长**：TTL=0 时新鲜 PID 事件流线性增长。实测：本 suite
   的增长模式跑一次（5.67M 条 store）→ 峰值 RSS 1.41 GB ≈ **250 B/node** 摊销
   （alloc 二进制的 569.5 B/node 含单次构建的 transient 分配，两个上界口径不同）。
   有界池 vs 无界增长：`events_fork_batch_64` 有界 5.2µs/batch vs 无界 33.7µs/batch
   （约 6× 差：增长触发 HashMap 扩容 + children Vec 累积）。正式基线采用有界池
   稳态（见 §3.1 注释）。
3. **deep-copy 查询**：get_hit = 3 allocs；children = 2 allocs；find_by_cmd =
   8 万 allocs/次。零分配声明（README D2/D5）与实测不符。
4. **递归 display**：`display` 深树递归拼接，chain-1000 实测正常（~30ms 级），
   chain-5000 级深度有栈溢出风险（未实测，避免崩掉 suite；3.3.10）。
5. **fork 事件零分配**：`handle_event` Fork 路径在容量预留后 0 allocs——0.5 事件
   路径唯一"便宜"的地方；但随后查询会付出深拷贝。
6. **锁计数（静态）**：get_process 1 锁；insert_process 3 锁（old_ppid 读锁、
   insert 写锁、children 索引锁）；remove_process 2 锁；all_pids/for_each_child
   1 锁。Exit 重挂：for_each_child(1) + 每孩子 get(1-2) + insert(3)。

## 6. 测量命令（可复现）

```bash
# 完整 suite（默认 3 次计时 + 1 次分配 + spread 计算）
bash scripts/bench-baseline-0.5.sh

# 单次计时 / 单次分配
cargo bench --features compat_0_5 --bench baseline_0_5
cargo bench --features compat_0_5 --bench alloc_0_5

# 调试辅助：只跑单个 bench
BENCH_ONLY=fork_batch_64 ./target/release/deps/baseline_0_5-*
# CI 冒烟（chunk=3、无 sleep、短并发）
BENCH_MIN=1 ./target/release/deps/baseline_0_5-*
```

原始数据：`benchmarks/data/runs/{machine,run-1..3,alloc,spread}.tsv`（run-* 为 TSV：
`name\tns_op\tp50\tp99\ttotal_ops`；concurrency 行为 `name\twrites\treads\twall_s`）。

## 7. Gate 自检（plan §8 Step 04 Gate）

- [x] 同一机器 3 次重复运行分布稳定：35 项中 31 项 spread ≤ 10%，4 项不稳定项已
      识别并给出 Tier B 阈值（§1、§2，成员按 spread.tsv 每次重测重新认定）。
- [x] 每项 metric 有单位（ns/op、bytes/op、op/s）、workload 定义（拓扑形状 +
      规模 + 操作定义见 §3 各表）和 0.5 数值（§3、§4）。
- [x] 后续新核心的任何性能判断可与本基线对比：同一 harness + 同一 workload，
      核心仅需替换被测对象（RUN-06 起 `ProcessTracker`），跑同一命令出同一表格。
- [x] 未在本阶段选择 arena/SmallVec/Arc/hasher/锁（全部留给 RUN-09）。
