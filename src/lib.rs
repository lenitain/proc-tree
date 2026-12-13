//! Source-neutral Linux process topology state machine (first-principles
//! redesign, RUN-20+): generation-safe identity, deterministic lifecycle
//! semantics, snapshot calibration, bounded history, zero-allocation batch
//! paths and a concurrent read wrapper.
//!
//! Input protocols (ADR-007): [`LifecycleEvent`] (events), snapshot
//! calibration, [`ProcessMetadata`] (enrichment) and [`SourceHealth`]
//! (source health), driven through four orthogonal `ProcessTracker`
//! entry points. Sources declare their capabilities once via
//! [`SourceCapabilities`] (`register_source`).
//!
//! Features: `default = ["procf", "print"]` — light std-only adapters on by
//! default; `replay`, `serde` opt in.
//!
//! **Linux only.** Compilation on non-Linux platforms will fail with a
//! clear error message.

#[cfg(not(target_os = "linux"))]
compile_error!("proc-tree only supports Linux");

pub mod core;

// Concurrent read wrapper (RUN-15): std-only, outside the core.
pub mod shared;

pub use crate::shared::{SharedProcessTracker, TrackerRead};

// Presentation layer (RUN-16): pstree/username/search (std), JSON behind
// the `print` feature.
pub mod present;

// Source adapters (RUN-14): feature-gated, never required by the core.
#[cfg(feature = "procf")]
pub mod procf;
#[cfg(feature = "procf")]
pub use procf::{read_cmdline, read_metadata};
#[cfg(feature = "replay")]
pub mod replay;

// Deterministic reference model + semantic vectors (RUN-03), test-only.
#[cfg(test)]
mod testkit;

// Public API — 0.6 core types
pub use crate::core::{
    Ambiguity, AncestorMode, ApplyOutcome, Assurance, BatchReport, BootstrapBuilder,
    BootstrapError, BootstrapReport, Boundary, CapacityKind, CaptureWindow, ChainEnd, ChangeCause,
    ChangeKind, ClockDomain, Continuity, ContinuityEpoch, Coverage, DomainId, EdgeProvenance,
    EntryState, EntryVisibility, EventMeta, ExitScope, Freshness, GapInterval, Generation,
    Granularity, HistoryLookup, HistoryPolicy, IdentityEvidence, InferenceRule, Initialization,
    LifecycleEvent, OrderDomain, OutcomeCounts, PartialReason, PolicyReason, ProcessChange,
    ProcessKey, ProcessMetadata, ProcessTracker, ProcessView, RejectReason, RetireReason,
    SessionId, SnapshotEntry, SnapshotMeta, SourceCapabilities, SourceHealth, SourceId, StartTicks,
    StateStatus, StopPolicy, StopReason, TaskCoverage, TaskKey, TerminalSummary, Tgid, Tid,
    Tombstone, TrackerConfig,
};
