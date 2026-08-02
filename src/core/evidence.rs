//! Identity evidence and task classification (SEM-05A/06A, C-01).
//!
//! Evidence strength drives whether an observation may touch a generation:
//! `absent` evidence must never guess-hit the current generation (SEM-05A,
//! invariant 7).

/// Raw `/proc/PID/stat` field-22 start-time ticks (SEM-05): identity evidence,
/// comparable within a domain, never pre-converted to nanoseconds. Seconds
/// are only derived at display/export boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StartTicks(pub u64);

/// Identity evidence strength (SEM-05A).
///
/// Levels upgrade monotonically (`absent -> contextual -> strong`) and only
/// when driven by evidence, never by elapsed time; any downgrade (source
/// reset, gap, invalidated evidence) must lower assurance and be recorded as
/// `ChangeCause::ReconcileDiff`/`Policy`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum IdentityEvidence {
    /// Comparable start-time ticks (or birth token / pidfd-equivalent):
    /// may assert the same generation across a source gap.
    Strong(StartTicks),
    /// Depends on an unbroken continuity epoch (per-CPU sequence adjacency,
    /// monotonic time band); cannot stand alone across a gap.
    Contextual,
    /// Only raw PIDs/TGIDs are available and continuity/history cannot
    /// prove attribution. Must not default-hit the current generation.
    Absent,
}

impl IdentityEvidence {
    /// True when this evidence may identify a generation across gaps.
    pub fn is_strong(&self) -> bool {
        matches!(self, IdentityEvidence::Strong(_))
    }

    /// The evidence content used for duplicate detection: two observations
    /// with equal content are the same event (SEM-17).
    pub fn content_key(&self) -> IdentityEvidence {
        *self
    }
}

/// Task/process classification (SEM-06A).
///
/// Low-fidelity sources (only PID/PPID) must report [`TaskKind::Unknown`]
/// and must not fake a TGID or claim full task coverage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum TaskKind {
    /// `tid == tgid`: a process (thread-group leader).
    Process,
    /// `tid != tgid`: a thread inside a process.
    Thread,
    /// Classification not available; process edges project by PID with
    /// point-in-time assurance.
    Unknown,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strong_evidence_is_strong() {
        assert!(IdentityEvidence::Strong(StartTicks(123)).is_strong());
        assert!(!IdentityEvidence::Contextual.is_strong());
        assert!(!IdentityEvidence::Absent.is_strong());
    }
}
