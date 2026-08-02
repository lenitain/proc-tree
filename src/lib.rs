//! # proc-tree
//!
//! Linux process topology state machine (0.6, in construction).
//!
//! The core consumes source-neutral snapshots, lifecycle observations and
//! source health information, and maintains an explainable live process
//! topology under PID reuse, missing events and snapshot races.
//!
//! - Source adapters (procf snapshot, proc-connector, eBPF/audit, offline
//!   replay) normalize their own DTOs into the core's input types.
//! - The core owns identity/lifecycle, task→process mapping, topology
//!   invariants, reconcile and bounded history. It performs no I/O, holds no
//!   locks, and does not know `/proc`.
//! - Consumers use `ProcessView` queries, `ProcessChange` streams and
//!   `StateStatus` reports.
//!
//! The type layer (RUN-05) is live: typed IDs and generation-safe keys
//! (`ProcessKey`/`TaskKey`), the source-neutral `Observation`/`Snapshot`/
//! `SourceStatus` inputs, and the `ProcessChange`/`ApplyOutcome`/`StateStatus`
//! outputs (see [`core`]). `ProcessTracker` itself lands in RUN-06..RUN-13;
//! until then the crate builds with the type contract only under
//! `default = []`.
//!
//! ## 0.5 compatibility
//!
//! The 0.5 API (`ProcessStore`, `DefaultStore`, `ProcEvent`, `snapshot()`,
//! `resolve()`, ...) is preserved behind the `compat_0_5` feature, isolated
//! from the core. Enable it while migrating:
//!
//! ```toml
//! proc-tree = { version = "0.6", features = ["compat_0_5"] }
//! ```
//!
//! ```ignore
//! use proc_tree::{ProcessStore, ProcessInfo, ProcEvent};
//! use proc_tree::{snapshot, resolve, handle_events, build_chain_string};
//! ```
//!
//! The 0.5 surface is removed before 1.0; see `docs/ADR-001.md` and
//! `docs/ADR-002.md` for the layout decisions.
//!
//! **Linux only.** Compilation on non-Linux platforms will fail with a
//! clear error message.

#[cfg(not(target_os = "linux"))]
compile_error!("proc-tree only supports Linux");

// 0.6 core: source-neutral type contract (RUN-05). Always compiled;
// `default = []` keeps the dependency tree empty (ADR-002).
pub mod core;

#[cfg(feature = "compat_0_5")]
mod default_store;
#[cfg(feature = "compat_0_5")]
mod ops;
#[cfg(feature = "compat_0_5")]
mod proc;
#[cfg(feature = "compat_0_5")]
mod traits;
#[cfg(feature = "compat_0_5")]
mod tree;
#[cfg(feature = "compat_0_5")]
mod types;

// Concurrent read wrapper (RUN-15): std-only, outside the core.
pub mod shared;

// Presentation layer (RUN-16): pstree/username/search (std), JSON behind
// the `json` feature.
pub mod present;

// Source adapters (RUN-14): feature-gated, never required by the core.
#[cfg(feature = "adapter_connector")]
pub mod adapter_connector;
#[cfg(feature = "adapter_procf")]
pub mod adapter_procf;
#[cfg(feature = "adapter_replay")]
pub mod adapter_replay;

// Deterministic reference model + semantic vectors (RUN-03), test-only.
#[cfg(test)]
mod testkit;

// Public API — 0.6 core types
pub use crate::core::{
    Ambiguity, AncestorMode, ApplyOutcome, Assurance, BatchReport, BootstrapBuilder,
    BootstrapError, BootstrapReport, Boundary, CapacityKind, CaptureWindow, ChainEnd, ChangeCause,
    ChangeKind, ChangePayloadPolicy, ClockDomain, Continuity, ContinuityEpoch, Coverage, DomainId,
    EdgeProvenance, EntryState, EntryVisibility, Freshness, GapInterval, Generation, HistoryLookup,
    HistoryPolicy, IdentityEvidence, InferenceRule, Initialization, Observation, ObservationMeta,
    OrderDomain, OutcomeCounts, PartialReason, PolicyReason, ProcessChange, ProcessKey,
    ProcessMetadata, ProcessTracker, ProcessView, RejectReason, RetireReason, SessionId,
    SnapshotEntry, SnapshotMeta, SourceDescriptor, SourceHandle, SourceState, SourceStatus,
    StartTicks, StateStatus, StopPolicy, StopReason, TaskCoverage, TaskKey, TaskKind,
    TerminalSummary, Tgid, Tid, Tombstone, TrackerConfig,
};

// Public API — 0.5 compatibility (feature-gated, isolated from the core)
#[cfg(feature = "compat_0_5")]
pub use types::ProcessInfo;

#[cfg(feature = "compat_0_5")]
pub use traits::ProcessStore;

#[cfg(feature = "compat_0_5")]
pub use default_store::DefaultStore;

#[cfg(feature = "compat_0_5")]
pub use tree::{ExitedProcess, ProcEvent, ProcessLink};

#[cfg(feature = "compat_0_5")]
pub use ops::{
    build_chain_links, build_chain_string, children, descendants, display, find_by_cmd,
    find_by_user, handle_event, handle_events, is_descendant, resolve, siblings, snapshot,
    tree_len,
};

#[cfg(feature = "compat_0_5")]
pub use proc::{parse_proc_entry, read_proc_comm, read_proc_start_time_ns, uid_to_username};
