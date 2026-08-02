//! Typed IDs and generation-safe keys (SEM-04/05, C-01).
//!
//! The type system prevents mixing TIDs and TGIDs (G-ID-01): a `Tid` can
//! never be passed where a `Tgid` is required, and vice versa.

/// Raw task ID: a Linux TID (SEM-04). Never interchangeable with [`Tgid`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Tid(pub u32);

/// Thread-group / process ID (SEM-04). This is the raw PID in process
/// context.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Tgid(pub u32);

/// Identity of a `ProcessDomain` (SEM-01): boot identity × PID namespace ×
/// caller-chosen visibility scope. Only confirmed boot/namespace changes
/// switch domains.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct DomainId(pub u64);

/// Tracker-session boundary (SEM-01): generation counters may reset across
/// sessions, but an already-allocated generation id is never reused.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct SessionId(pub u64);

/// Internally allocated generation component of [`ProcessKey`]/[`TaskKey`]
/// (SEM-05). Never derived from start times or event timestamps.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct Generation(pub u64);

/// Generation-safe external process key (SEM-05): `(domain, TGID, generation)`.
///
/// Two generations of the same raw TGID always have different keys
/// (G-ID-02); old-generation observations can never hit the current one
/// through the key (G-ID-03).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct ProcessKey {
    pub domain: DomainId,
    pub tgid: Tgid,
    pub generation: Generation,
}

impl ProcessKey {
    /// Raw TGID of this generation (for display/export boundaries).
    pub fn tgid(&self) -> Tgid {
        self.tgid
    }
}

/// Task membership key (SEM-07): `(domain, TID, generation)`. Every live
/// task belongs to exactly one process generation (invariant 5).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct TaskKey {
    pub domain: DomainId,
    pub tid: Tid,
    pub generation: Generation,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn same_tgid_two_generations_distinct_keys() {
        // G-ID-02: same raw PID, different generation -> different ProcessKey.
        let domain = DomainId(1);
        let tgid = Tgid(42);
        let first = ProcessKey {
            domain,
            tgid,
            generation: Generation(3),
        };
        let second = ProcessKey {
            domain,
            tgid,
            generation: Generation(4),
        };
        assert_ne!(first, second);
        assert_eq!(first.tgid(), tgid);
    }

    #[test]
    fn different_domains_distinct_keys() {
        let key_a = ProcessKey {
            domain: DomainId(1),
            tgid: Tgid(42),
            generation: Generation(1),
        };
        let key_b = ProcessKey {
            domain: DomainId(2),
            tgid: Tgid(42),
            generation: Generation(1),
        };
        assert_ne!(key_a, key_b);
    }

    #[test]
    fn keys_are_totally_ordered() {
        // Deterministic ordering: keys sort by domain, then tgid, then gen.
        let mut keys = vec![
            ProcessKey {
                domain: DomainId(1),
                tgid: Tgid(2),
                generation: Generation(1),
            },
            ProcessKey {
                domain: DomainId(1),
                tgid: Tgid(1),
                generation: Generation(2),
            },
            ProcessKey {
                domain: DomainId(1),
                tgid: Tgid(1),
                generation: Generation(1),
            },
        ];
        keys.sort();
        assert_eq!(
            keys,
            vec![
                ProcessKey {
                    domain: DomainId(1),
                    tgid: Tgid(1),
                    generation: Generation(1)
                },
                ProcessKey {
                    domain: DomainId(1),
                    tgid: Tgid(1),
                    generation: Generation(2)
                },
                ProcessKey {
                    domain: DomainId(1),
                    tgid: Tgid(2),
                    generation: Generation(1)
                },
            ]
        );
    }

    #[cfg(feature = "serde")]
    #[test]
    fn key_serde_round_trip() {
        let key = ProcessKey {
            domain: DomainId(7),
            tgid: Tgid(123),
            generation: Generation(9),
        };
        let json = serde_json::to_string(&key).expect("serialize");
        let back: ProcessKey = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(key, back);
    }
}
