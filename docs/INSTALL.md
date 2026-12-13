# Install and verify proc-tree

## Requirements

- Linux. The core is gated by `#[cfg(target_os = "linux")]` and non-Linux builds stop with `compile_error!("proc-tree only supports Linux")`.
- Rust 1.85 or newer (edition 2024). The repository declares `rust-version = "1.85"`; CI runs the stable toolchain rather than an MSRV matrix.
- A readable `/proc` mount only when using the `procf` adapter. The core itself opens no files, and the `replay` adapter needs none.
- No capabilities. Reading another user's processes may still be limited by `hidepid`; that degrades coverage instead of failing the scan.

## Add the dependency

```toml
[dependencies]
proc-tree = "0.6"
```

The default features are `procf` and `print`, so a polling consumer starts with `/proc` scanning, pstree formatting, and JSON output available. Select a smaller surface with `default-features = false`:

```toml
[dependencies]
proc-tree = { version = "0.6", default-features = false, features = ["procf"] }
```

| Feature | Default | Enables | Runtime dependency |
|---|---|---|---|
| `procf` | yes | `proc_tree::procf` (`scan`, `parse_stat`, `read_metadata`, `read_cmdline`, `effective_coverage`) and the root re-exports of `read_metadata` / `read_cmdline` | `/proc` at call time |
| `print` | yes | `present::write_json`; pstree, `PasswdResolver`, and `find_by_comm` are compiled without it | none |
| `replay` | no | `proc_tree::replay` (`Replay`, `ReplayStep`, `ReplaySource`, `ReplaySummary`, `apply`) | enables `serde` |
| `serde` | no | `Serialize` / `Deserialize` on stable boundary types (`ProcessKey`, `LifecycleEvent`, `SnapshotMeta`, `ProcessChange`, `StateStatus`, and related enums) | `serde` |

`cargo build --no-default-features` still compiles the core, `shared`, and the pstree/username/search half of `present`; it omits the adapter modules and `write_json`. The only shipped non-optional dependency is `foldhash`, a std-only hasher with no transitive dependencies.

## Build from a checkout

```sh
git clone https://github.com/lenitain/proc-tree.git
cd proc-tree
cargo build
cargo test
```

`cargo build` builds the default feature set. Build every feature with `cargo build --features replay,procf,print,serde`; build the core alone with `cargo build --no-default-features`.

## Run the polling example

```sh
cargo run --example polling_monitor
```

The example scans `/proc`, bootstraps a tracker, applies `note_point_in_time`, prints the bootstrap count, and then reconciles one scan per second. `POLL_ROUNDS=2` stops after the second poll:

```sh
POLL_ROUNDS=2 cargo run --example polling_monitor
```

The example calls `note_point_in_time` after bootstrap, so the first line reports `PointInTime` continuity; the default scan configuration also leaves the capture window unset, so the bootstrap replay is best-effort. The loop prints live count, appearances, retirements, and continuity for each poll.

## Verify a checkout

Run the feature matrix and the static checks before publishing:

```sh
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo clippy --all-targets --features replay,procf,print,serde -- -D warnings
cargo clippy --all-targets --no-default-features -- -D warnings
cargo test
cargo test --no-default-features
cargo test --features replay,procf,print,serde
cargo doc --no-deps
```

`bash scripts/baseline.sh` runs the same build, test, lint, doc, dependency-tree, and package checks as one gate. The script prints `PASS` or `FAIL` per check and a final summary, and it exits 0 even when a check fails, so read the summary instead of relying on the exit status.

The feature matrix matters: `tests/consumers.rs` is gated on `all(feature = "procf", feature = "replay")`, and `tests/no_grow_alloc.rs` exercises the reservation contract. A successful `cargo test` on the default feature set does not run the replay consumers.

## Package

```sh
cargo package --list
cargo package
```

On a dirty checkout, add `--allow-dirty`. The package `include` list covers `Cargo.toml`, `LICENSE`, `README.md`, `docs/`, `src/`, and `tests/`. `cargo package` compiles the packaged crate and verifies that the long-form documents travel with it; `cargo package --list` is the quick check that a new document is actually included.

The release gates are the eight commands above plus `bash scripts/baseline.sh` and `cargo package`. CI runs the default, all-feature, and no-default test configurations, clippy, rustfmt, the baseline script, a bench compile/smoke step, and the package content assertions.

## Upgrade from 0.5

0.6 is a zero-compatibility rewrite. `ProcessStore`, `ProcessInfo`, `ProcEvent`, and the 0.5 snapshot helpers are gone; there is no `compat_0_5` feature to bridge them. A 0.5 caller moves to `ProcessTracker`, `SnapshotEntry`/`SnapshotMeta`, and `LifecycleEvent`, and should expect callback code that joined on raw PIDs to switch to `ProcessKey` or `TaskKey`. See [CHANGELOG](CHANGELOG.md) for the 0.6 entry and the removed items.

## Remove

Remove the `proc-tree` dependency from `Cargo.toml`. The crate installs no system files, writes no configuration, and starts no process, so no additional cleanup is required.

## Troubleshooting

| Symptom | Cause | Action |
|---|---|---|
| `proc-tree only supports Linux` at compile time | Building on a non-Linux target | Build on Linux; the gate is intentional |
| `scan` returns no entries but the process exists | Wrong `proc_root`, a container/namespace view, or `hidepid` | Set `ProcScanConfig::proc_root`; inspect `ScanResult::permission_denied` and `raced` |
| `effective_coverage` returns `Partial(PermissionDenied)` | The scan could not read at least one `stat` file that still existed | Expect a partial snapshot; do not treat absent rows as exits |
| `ReconcileReport::rejected_stale` is true | `window.to <=` the last committed event timestamp | Advance the capture window or reconcile after the event stream catches up |
| `BootstrapError::ValidationFailed` | `window.to < window.from`, a stale snapshot, or a post-build invariant failure | Fix the window; inspect the scan and replay inputs |
| `BootstrapError::ReplayError` | A cursor regression within one source, or a rejected buffered event | Keep each source's buffered stream in cursor order |
| `StopReason::CapacityExhausted(kind)` | A no-grow batch lacked reserved capacity for `kind` | Call `reserve` for the workload and reserve the caller's change vector, or use the growing batch entry point |
| `HistoryLookup::HistoryPruned` | The tombstone was evicted by `HistoryPolicy::Count(n)` or `compact_history` | Raise the bound or accept that the older identity is no longer queryable |
| `ChainEnd::HistoryEvicted` from a lineage walk | The creation parent's tombstone was pruned | Same as above; `lineage_chain` stops where history stops |
| `find_by_comm` returns nothing | Metadata was never attached to the live key | Call `enrich(key, Some(ProcessMetadata { comm, .. }))` before searching |
| `lock poisoned` panic | A thread panicked while holding the shared lock | Recreate the `SharedProcessTracker`; the poisoned guard is not recoverable through the public API |
