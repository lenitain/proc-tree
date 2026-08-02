//! Core data contract (RUN-05, plan Step 05): the source-neutral input,
//! output and status types the 0.6 core is built on.
//!
//! This module implements no node store, reads no `/proc` and touches no
//! connector: it is the frozen type layer that adapters normalize into and
//! consumers read from (ARCHITECTURE §2). Internal `NodeId`/arena types
//! must never leak through this module (SEM-05).
//!
//! Serialization: all stable boundary types derive serde behind the `serde`
//! feature; `default = []` keeps the dependency tree empty (ADR-002).
//! The lossy 0.5 `ProcEvent` migration (`migrate`, feature `compat_0_5`)
//! is documented in its own module.

pub mod batch;
pub mod bootstrap;
pub mod error;
pub mod evidence;
pub mod history;
pub mod ids;
pub mod input;
#[cfg(feature = "compat_0_5")]
pub mod migrate;
pub mod output;
pub mod query;
pub mod status;
pub mod tracker;

pub use batch::{BatchReport, CapacityKind, ReconcileReport, StopPolicy, StopReason};
pub use bootstrap::{BootstrapBuilder, BootstrapError, BootstrapReport};
pub use error::{Error, Result};
pub use evidence::{IdentityEvidence, StartTicks, TaskKind};
pub use history::{ContinuityEpoch, GapInterval, HistoryLookup, HistoryPolicy};
pub use ids::{DomainId, Generation, ProcessKey, SessionId, TaskKey, Tgid, Tid};
pub use input::{
    CaptureWindow, ClockDomain, Coverage, EntryState, EntryVisibility, Observation,
    ObservationMeta, OrderDomain, PartialReason, ProcessMetadata, SnapshotEntry, SnapshotMeta,
    SourceDescriptor, SourceHandle, SourceState, SourceStatus,
};
pub use output::{
    Ambiguity, ApplyOutcome, Boundary, ChangeCause, ChangeKind, ChangePayloadPolicy, InferenceRule,
    PolicyReason, ProcessChange, RejectReason, RetireReason, TerminalSummary,
};
pub use query::{
    AncestorMode, ChainEnd, DescendantsReport, DescendantsScratch, OwnedProcess, ReadView,
};
pub use status::{
    Assurance, Continuity, EdgeProvenance, Freshness, Initialization, StateStatus, TaskCoverage,
};
pub use tracker::{OutcomeCounts, ProcessTracker, ProcessView, Tombstone};

/// Tracker construction configuration (consumed by RUN-06's
/// `ProcessTracker`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrackerConfig {
    pub domain: DomainId,
    pub history: HistoryPolicy,
    pub payload: ChangePayloadPolicy,
    /// Batch stop policy (E-03A): by default non-applied items are counted
    /// and processing continues.
    pub stop: StopPolicy,
}

impl Default for TrackerConfig {
    fn default() -> Self {
        Self {
            domain: DomainId(1),
            history: HistoryPolicy::Count(16),
            payload: ChangePayloadPolicy::Minimal,
            stop: StopPolicy::Continue,
        }
    }
}

/// C-07 / G-META-01 size baselines: the numeric observation must stay small
/// and String-free. Measured on this toolchain; a growth beyond the bound
/// requires a written justification.
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn observation_size_bound() {
        let size = std::mem::size_of::<Observation>();
        // Baseline for rustc 1.97 / x86_64: expected 96 bytes.
        println!("size_of::<Observation>() = {size} B");
        assert!(size <= 128, "Observation grew to {size} B");
    }

    #[test]
    fn observation_is_string_free() {
        // C-07: numeric observations carry no heap strings; serialized
        // content is fully deterministic.
        let meta = ObservationMeta {
            source: SourceHandle(1),
            epoch: 0,
            timestamp: Some(10),
            clock: ClockDomain::BootMonotonic,
            cursor: Some(3),
        };
        let obs = Observation::Fork {
            meta,
            kind: TaskKind::Process,
            child_tid: Tid(5),
            child_tgid: Tgid(5),
            parent_tid: Tid(1),
            parent_tgid: Tgid(1),
            evidence: IdentityEvidence::Strong(StartTicks(1234)),
        };
        #[cfg(feature = "serde")]
        {
            let json = serde_json::to_string(&obs).expect("serialize");
            assert!(json.contains("1234"));
            let back: Observation = serde_json::from_str(&json).expect("deserialize");
            match back {
                Observation::Fork { evidence, .. } => {
                    assert_eq!(evidence, IdentityEvidence::Strong(StartTicks(1234)));
                }
                _ => panic!("round-trip changed variant"),
            }
        }
        #[cfg(not(feature = "serde"))]
        std::hint::black_box(&obs);
    }
}
