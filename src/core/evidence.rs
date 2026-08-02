//! Identity evidence (SEM-05A, C-01).
//!
//! Evidence strength drives whether an event may touch a generation:
//! `Weak` evidence must never guess-hit the current generation (SEM-05A,
//! invariant 7). Whether a source can provide strong evidence is declared
//! in `SourceCapabilities` (first-principles redesign, RUN-20); the type
//! here carries the per-event concrete value.

/// Raw `/proc/PID/stat` field-22 start-time ticks (SEM-05): identity evidence,
/// comparable within a domain, never pre-converted to nanoseconds. Seconds
/// are only derived at display/export boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct StartTicks(pub u64);

/// Identity evidence carried by one event (first-principles redesign,
/// RUN-20): exactly two levels — provable across generations, or not.
///
/// The former three-state model (`Contextual`/`Absent`) collapsed here:
/// anything that cannot stand alone across a gap behaves conservatively,
/// so it is `Weak`. The source declares its level in
/// `SourceCapabilities.identity`; the per-event value is this enum.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum IdentityEvidence {
    /// Comparable start-time ticks (or birth token / pidfd-equivalent):
    /// may assert the same generation across a source gap.
    Strong(StartTicks),
    /// Only raw PIDs/TGIDs are available and continuity/history cannot
    /// prove attribution. Must not default-hit the current generation.
    Weak,
}

impl IdentityEvidence {
    /// True when this evidence may identify a generation across gaps.
    pub fn is_strong(&self) -> bool {
        matches!(self, IdentityEvidence::Strong(_))
    }

    /// The evidence content used for duplicate detection: two events
    /// with equal content are the same event (SEM-17).
    pub fn content_key(&self) -> IdentityEvidence {
        *self
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strong_evidence_is_strong() {
        assert!(IdentityEvidence::Strong(StartTicks(123)).is_strong());
        assert!(!IdentityEvidence::Weak.is_strong());
    }
}
