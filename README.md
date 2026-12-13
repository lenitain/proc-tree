# proc-tree

`proc-tree` is a Linux process topology state machine. It adopts `/proc` snapshots, applies fork/exec/exit observations, and answers generation-safe ancestry queries without touching `/proc` on the read path.

[![Crates.io](https://img.shields.io/crates/v/proc-tree.svg)](https://crates.io/crates/proc-tree)
[![Docs.rs](https://docs.rs/proc-tree/badge.svg)](https://docs.rs/proc-tree)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![CI](https://github.com/lenitain/proc-tree/actions/workflows/ci.yml/badge.svg)](https://github.com/lenitain/proc-tree/actions/workflows/ci.yml)

`proc-tree` keeps a live process forest in memory. A **process generation** is keyed by `(domain, TGID, generation)`; a **task** is keyed by `(domain, TID, generation)`. The tracker allocates the generation, so the old and new life of one raw PID never share a key, and an exit that arrives after the PID was reused cannot retire the new process.

Four input protocols feed the state machine: `LifecycleEvent` for observed fork/exec/exit/parent changes, `SnapshotEntry` plus `SnapshotMeta` for calibration scans, `ProcessMetadata` for cold fields, and `SourceHealth` for continuity. The `procf` adapter normalizes `/proc` into snapshots and metadata; the `replay` adapter drives events, snapshots, and health from a scripted fixture. The core reads no files, opens no sockets, and takes no locks; `SharedProcessTracker` adds a `std::sync::RwLock` around it for concurrent readers.

## Process identity

A raw scan shows which PIDs exist now, not which generation a PID belongs to. An event stream shows transitions, but it has no initial state and loses events across gaps. `proc-tree` combines both: it keeps the start-tick evidence, allocates a generation per observed birth, and resolves duplicate, late, and untraceable input to a typed outcome instead of guessing the current generation. A complete snapshot retires absent generations; a partial snapshot leaves them live and degrades status. The generation travels in every query key, so a consumer can tell a retired ancestor from a reused PID.

## Quick start

```toml
[dependencies]
proc-tree = "0.6"
```

```rust
use proc_tree::procf::{ProcScanConfig, scan};
use proc_tree::{AncestorMode, BootstrapBuilder, Tgid, TrackerConfig};

let scan = scan(&ProcScanConfig::default());
let (mut tracker, report, _changes) = BootstrapBuilder::new(TrackerConfig::default())
    .build(scan.entries, &scan.meta)
    .expect("bootstrap");

tracker.note_point_in_time();
let view = tracker.view();
let root = view.current(Tgid(1)).expect("PID 1");
let (chain, end) = view.ancestors(root, AncestorMode::CurrentParent);
println!(
    "{} processes, {} ancestors, end {:?}",
    report.entries_consumed,
    chain.len(),
    end
);
```

`ProcScanConfig::default()` scans `/proc`, declares `Coverage::FullSystem`, and leaves the capture window unset. With no window there is no replay barrier, so `BootstrapReport::best_effort` is true; `note_point_in_time` states the polling contract explicitly. The `polling_monitor` example runs the same loop on a one-second interval.

## Status

0.6.x is a zero-compatibility rewrite of the 0.5 API. It requires Linux and Rust 1.85 (edition 2024); non-Linux builds fail with `compile_error!("proc-tree only supports Linux")`. The shipped adapters are `procf` polling and `replay`; there is no connector feature in this release.

## Documentation

- [SPEC](docs/SPEC.md): inputs, outcomes, queries, configuration, and limits.
- [INSTALL](docs/INSTALL.md): dependency setup, features, build, verification, packaging, and troubleshooting.
- [DESIGN](docs/DESIGN.md): ownership, identity, state transitions, commit model, concurrency, and layout decisions.
- [PROTOCOL](docs/PROTOCOL.md): field-level reference for the four input protocols and output records.
- [CHANGELOG](docs/CHANGELOG.md): version history.
- [API reference](https://docs.rs/proc-tree): rustdoc for every public item.

## License

MIT
