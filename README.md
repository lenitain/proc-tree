# proc-tree

Linux process tree — snapshot from /proc, incremental maintenance via fork/exec/exit events, ancestry chain queries, and pstree-style display.

[![Crates.io](https://img.shields.io/crates/v/proc-tree.svg)](https://crates.io/crates/v/proc-tree)
[![Docs.rs](https://docs.rs/proc-tree/badge.svg)](https://docs.rs/proc-tree)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![CI](https://github.com/lenitain/proc-tree/actions/workflows/ci.yml/badge.svg)](https://github.com/lenitain/proc-tree/actions/workflows/ci.yml)

## Overview

**proc-tree** provides a unified interface for maintaining a Linux process tree with O(1) child lookups, incremental updates from process events, and ancestry chain queries. It supports one-shot snapshots from `/proc` and incremental updates via fork/exec/exit events, with thread-safe storage.

> **Status:** zero-compat redesign (ADR-007): source-agnostic process topology
> state machine with four orthogonal input protocols (`LifecycleEvent` /
> `Snapshot` / `ProcessMetadata` / `SourceHealth`), explicit source capability
> contract, generation-safe identity and zero-allocation batch paths.
> See `docs/` for the specification set: `SEMANTICS.md`, `ARCHITECTURE.md`,
> ADR-00x, `API-0.6.md`, `RELEASE-CHECKLIST.md`, `BASELINE-0.5.md` (history).

### Why proc-tree?

Unlike simple process listing tools that only show a point-in-time snapshot,
**proc-tree** maintains an in-memory process topology state machine that is
incrementally updated from source-agnostic inputs — `/proc` snapshots,
lifecycle events, offline replays — with generation-safe identity (the same
raw PID's old and new life never collide), deterministic semantics and
zero-allocation batch paths.

## Usage

Add to your `Cargo.toml`:

```toml
[dependencies]
proc-tree = "0.6"   # default features: procf (polling) + print (pstree)
```

### Requirements

- Linux with `/proc` filesystem (the core itself never touches `/proc`; the
  `procf` adapter does)
- No special capabilities required

This crate is Linux-only and will fail to compile on other platforms.

### Quick start (polling)

```rust
use proc_tree::{
    BootstrapBuilder, ProcessTracker, TrackerConfig,
    procf::{ProcScanConfig, scan},
};

let config = TrackerConfig::default();
let mut tracker = ProcessTracker::new(config);

// Adopt a snapshot atomically (bootstrap), then keep calibrating.
let result = scan(&ProcScanConfig { proc_root: "/proc".into(), ..Default::default() });
let builder = BootstrapBuilder::new(config);
let (tracker, report, _) = builder.build(result.entries, &result.meta).expect("bootstrap");

// Poll loop: reconcile new snapshots, apply lifecycle events.
let result = scan(&ProcScanConfig { proc_root: "/proc".into(), ..Default::default() });
let changes = tracker.reconcile(result.entries, &result.meta).1;
```

### Lifecycle events

```rust
use proc_tree::{LifecycleEvent, EventMeta, SourceId, StartTicks, Tid, Tgid, IdentityEvidence};

tracker.apply(&LifecycleEvent::Spawn {
    meta: EventMeta { src: SourceId(1), epoch: 0, timestamp: None,
                      clock: proc_tree::ClockDomain::BootMonotonic, cursor: None },
    child_tid: Tid(100), child_tgid: Tgid(100),
    parent_tid: Tid(1), parent_tgid: Tgid(1),
    evidence: IdentityEvidence::Strong(StartTicks(1234)),
});
```

### Queries (zero I/O)

```rust
let view = tracker.view();                    // one committed revision
let key = view.current(Tgid(100)).expect("current");
let (chain, end) = view.ancestors(key, proc_tree::AncestorMode::CurrentParent);
let owned = view.export_owned(key);           // owned snapshot for hand-off
```

### Concurrent reads

```rust
let shared = proc_tree::SharedProcessTracker::with_config(config);
let read = shared.read();                     // guard-bound revision-pinned view
```
