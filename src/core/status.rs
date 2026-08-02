//! Global state quality (SEM-18~21): `StateStatus` with independent
//! assurance facets, plus initialization/continuity/coverage/freshness.

use crate::core::input::{CaptureWindow, Coverage};

/// Initialization facet (plan §4.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Initialization {
    Empty,
    Bootstrapping,
    Ready,
    Reconciling,
}

/// Continuity facet (SEM-18/19/20).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Continuity {
    Continuous,
    /// Best-effort event coverage, no gap detected.
    BestEffort,
    Gapped,
    /// Polling-only: authoritative at snapshot moments, no event coverage
    /// between snapshots (SEM-20).
    PointInTime,
    SourceReset,
}

/// Assurance of one facet (SEM-12, plan §4.5): membership and lineage are
/// tracked independently — a trustworthy member set does not imply a
/// trustworthy parent edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Assurance {
    Unknown,
    PointInTime,
    Current,
    Stale,
}

/// Task coverage of a process generation (SEM-09A): only `Complete`
/// coverage may infer process exit from the last task exit (invariants
/// 6/17).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TaskCoverage {
    Complete,
    Partial,
}

/// Provenance of a current-parent edge (SEM-12): drives the lineage
/// assurance facet independently of membership.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum EdgeProvenance {
    ObservedBySnapshot,
    ObservedByEvent,
    /// Best-effort subreaper inference; v1 does not perform it.
    Inferred,
    /// Parent unknown: not yet matched to a generation, or parent is
    /// provisional, or the parent's generation is gone.
    Unresolved,
}

/// Freshness: the last trusted event/snapshot boundary (plan §4.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Freshness {
    pub last_event: Option<u64>,
    pub last_snapshot: Option<CaptureWindow>,
}

/// Global state quality, O(1) to obtain (SEM-21). Distinguishes "known
/// fact", "inferred fact", "currently unknowable" and "out of coverage".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StateStatus {
    pub initialization: Initialization,
    pub coverage: Coverage,
    pub continuity: Continuity,
    pub membership: Assurance,
    pub lineage: Assurance,
    pub freshness: Freshness,
    pub anomalies: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ids::DomainId;

    #[test]
    fn status_facets_are_independent() {
        // SEM-12: membership may be Current while lineage is Stale.
        let status = StateStatus {
            initialization: Initialization::Ready,
            coverage: Coverage::NamespaceScoped(DomainId(1)),
            continuity: Continuity::Continuous,
            membership: Assurance::Current,
            lineage: Assurance::Stale,
            freshness: Freshness {
                last_event: Some(42),
                last_snapshot: None,
            },
            anomalies: 1,
        };
        assert_eq!(status.membership, Assurance::Current);
        assert_eq!(status.lineage, Assurance::Stale);
        assert_eq!(status.anomalies, 1);
    }
}
