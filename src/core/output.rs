//! Core outputs: per-item outcomes, committed changes, and the minimal
//! terminal payload (C-06/C-06A/C-06B/C-06C, SEM-17A, invariant 20/21).

use crate::core::evidence::IdentityEvidence;
use crate::core::ids::{ProcessKey, Tgid};
use crate::core::input::{CaptureWindow, SourceHandle};

/// Per-item result of applying one observation or snapshot (C-06A, §11).
///
/// A raw-PID observation that cannot prove attribution returns
/// [`Ambiguity::NoIdentityEvidence`] — it must never guess-hit the current
/// generation (SEM-05A, invariant 7).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ApplyOutcome {
    Applied,
    Duplicate,
    IgnoredStale,
    Ambiguous(Ambiguity),
    Rejected(RejectReason),
}

/// Why an input could not be attributed deterministically (§11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum Ambiguity {
    /// Only raw PIDs are available and continuity/history cannot prove
    /// attribution.
    NoIdentityEvidence,
    /// The target generation is retired and the evidence cannot locate the
    /// old generation.
    StaleGeneration,
    /// Cross-source conflict: two sources disagree and neither wins.
    CrossSourceConflict,
    /// No matching task/process at all.
    UnknownTarget,
}

/// Why an input must be rejected outright (§11).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RejectReason {
    WrongDomain,
    WrongSession,
    IllegalKey,
    CycleEdge,
    SourceRejected,
    /// A snapshot whose capture window is not newer than the last committed
    /// event must not overwrite newer state (F-11).
    StaleSnapshot,
}

/// Committed state effect (SEM-17A, invariant 20): describes what the
/// tracker did, never why it was allowed to do it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ChangeKind {
    ProcessAppeared,
    ProcessRetired,
    TaskAppeared,
    TaskRetired,
    ParentEdgeChanged,
    ImageChanged,
    StateStatusChanged,
    Anomaly,
}

/// Attribution of a committed effect (SEM-17A): the same [`ChangeKind`] may
/// carry different causes; consumers must never infer credibility from the
/// kind alone (invariant 20, G-CHG-01).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ChangeCause {
    /// Caused by a lifecycle observation on a source with explicit
    /// event capability.
    ObservedEvent {
        handle: SourceHandle,
        cursor: Option<u64>,
        boundary: Option<u64>,
    },
    /// Caused by a snapshot observation (first appearance, edge refresh,
    /// complete-sweep retirement).
    ObservedSnapshot {
        handle: SourceHandle,
        window: CaptureWindow,
    },
    /// Caused by a reconcile diff (identity conflict, evidence upgrade).
    ReconcileDiff {
        handle: SourceHandle,
        window: CaptureWindow,
    },
    /// Inferred from a semantic rule (e.g. last task exited).
    Inferred(InferenceRule),
    /// Policy decision (history prune, scope expiry, source reset).
    Policy(PolicyReason),
}

/// Semantic inference rules that can justify a change (SEM-09A/09B).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum InferenceRule {
    /// Last task exited with complete task coverage.
    LastTaskExited,
    /// Complete snapshot sweep: generation absent from a complete capture.
    CompleteSweep,
    /// de_thread: a non-leader exec migrated the TGID.
    DeThread,
    /// Provisional generation upgraded by identity evidence.
    ProvisionalUpgrade,
}

/// Policy reasons that can justify a change (SEM-23, §3.4.5).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum PolicyReason {
    HistoryPruned,
    ScopeExpired,
    SourceReset,
    /// A source declared a gap/overrun (SEM-18): continuity degraded.
    SourceGap,
}

/// One committed change (SEM-17A): belongs to a committed topology version;
/// the same batch orders changes by `ordinal` (invariant 12).
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ProcessChange {
    pub kind: ChangeKind,
    pub cause: ChangeCause,
    pub evidence: IdentityEvidence,
    /// The affected process generation (`None` for global changes such as
    /// `StateStatusChanged`).
    pub key: Option<ProcessKey>,
    /// Committed revision of the batch this change belongs to.
    pub revision: u64,
    /// Order within the batch (invariant 12).
    pub ordinal: u32,
    /// `Some` iff `kind == ProcessRetired`: the minimal owned terminal
    /// payload, always emitted (C-06B/C-06C, invariant 21).
    pub terminal: Option<TerminalSummary>,
}

/// Why a generation was retired (standalone summary view; the change's
/// [`ChangeCause`] carries the full attribution).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum RetireReason {
    ObservedExit,
    LastTaskExited,
    SnapshotAbsent,
    ReconcileConflict,
    Policy,
}

/// Commit boundary of a terminal event, in the source's clock/cursor domain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Boundary {
    pub ts: Option<u64>,
    pub cursor: Option<u64>,
    pub window: Option<CaptureWindow>,
}

/// Minimal owned terminal payload (C-06B, invariant 21): interpretable
/// standalone — no tracker query required — even when history is disabled
/// or immediately pruned.
#[derive(Debug, Clone, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TerminalSummary {
    pub key: ProcessKey,
    pub tgid: Tgid,
    pub image_epoch: u32,
    pub creation_parent: Option<ProcessKey>,
    pub current_parent: Option<ProcessKey>,
    pub terminal_boundary: Boundary,
    pub reason: RetireReason,
}

/// What `ProcessRetired` changes carry (C-06C).
///
/// - [`ChangePayloadPolicy::Minimal`] always emits only the small owned
///   [`TerminalSummary`] above: no metadata copies on the numeric exit path.
/// - [`ChangePayloadPolicy::AttachTerminalMetadata`] moves the cold metadata
///   into the terminal payload for callers that need a stable snapshot.
///
/// The policy only changes payload; identity-safety state is never disabled
/// by it (SEM-23).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum ChangePayloadPolicy {
    Minimal,
    AttachTerminalMetadata,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::ids::{DomainId, Generation, Tgid, Tid};

    #[cfg(feature = "serde")]
    #[test]
    fn same_kind_different_cause_serialize_distinguishably() {
        // G-CHG-01: snapshot-absent and observed-exit retirements share the
        // kind but must serialize differently.
        let key = ProcessKey {
            domain: DomainId(1),
            tgid: Tgid(7),
            generation: Generation(3),
        };
        let event_retired = ProcessChange {
            kind: ChangeKind::ProcessRetired,
            cause: ChangeCause::ObservedEvent {
                handle: SourceHandle(1),
                cursor: Some(9),
                boundary: Some(10),
            },
            evidence: IdentityEvidence::Contextual,
            key: Some(key),
            revision: 4,
            ordinal: 0,
            terminal: None,
        };
        let sweep_retired = ProcessChange {
            kind: ChangeKind::ProcessRetired,
            cause: ChangeCause::ObservedSnapshot {
                handle: SourceHandle(1),
                window: CaptureWindow {
                    from: Some(1),
                    to: Some(2),
                },
            },
            evidence: IdentityEvidence::Strong(crate::core::evidence::StartTicks(42)),
            key: Some(key),
            revision: 4,
            ordinal: 1,
            terminal: None,
        };
        let a = serde_json::to_string(&event_retired).expect("serialize");
        let b = serde_json::to_string(&sweep_retired).expect("serialize");
        assert_ne!(a, b);
        assert!(a.contains("ObservedEvent"));
        assert!(b.contains("ObservedSnapshot"));
        // Round-trips preserve the distinction.
        let back_a: ProcessChange = serde_json::from_str(&a).expect("deserialize");
        let back_b: ProcessChange = serde_json::from_str(&b).expect("deserialize");
        assert_ne!(back_a.cause, back_b.cause);
    }

    #[test]
    fn terminal_summary_is_standalone() {
        // C-06B / invariant 21: a terminal change must be explainable
        // without querying the tracker.
        let key = ProcessKey {
            domain: DomainId(1),
            tgid: Tgid(7),
            generation: Generation(3),
        };
        let parent = ProcessKey {
            domain: DomainId(1),
            tgid: Tgid(2),
            generation: Generation(1),
        };
        let summary = TerminalSummary {
            key,
            tgid: Tgid(7),
            image_epoch: 2,
            creation_parent: Some(parent),
            current_parent: Some(parent),
            terminal_boundary: Boundary {
                ts: Some(100),
                cursor: Some(9),
                window: None,
            },
            reason: RetireReason::ObservedExit,
        };
        assert_eq!(summary.key, key);
        assert_eq!(summary.tgid, Tgid(7));
        assert_eq!(summary.image_epoch, 2);
        assert_eq!(summary.creation_parent, Some(parent));
        assert_eq!(summary.reason, RetireReason::ObservedExit);
    }

    #[test]
    fn newtype_ids_are_not_interchangeable() {
        // G-ID-01 (type level): Tid cannot construct a ProcessKey.
        let tgid = Tgid(1);
        let _ = ProcessKey {
            domain: DomainId(1),
            tgid,
            generation: Generation(0),
        };
        let _tid = Tid(1);
        // `let _key = ProcessKey { domain: DomainId(1), tgid: _tid, .. }`
        // would not compile; Tid and Tgid are distinct types.
        let _ = _tid;
    }
}
