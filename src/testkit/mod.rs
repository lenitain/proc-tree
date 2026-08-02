//! Deterministic reference-model testkit (RUN-03, plan Step 03).
//!
//! Host-independent: no `/proc`, no wall clock, no `sleep`. A [`Scenario`]
//! (fixture) is replayed against the [`ReferenceModel`] with fake clock,
//! domain and source; invariants (SEMANTICS §7) and the semantic matrix
//! (SEMANTICS §10) are checked by `vectors`. The same fixture schema feeds
//! the real core (RUN-06+) for differential testing.
#![allow(dead_code)] // schema fields mirror SEMANTICS items the reference
// model does not consume yet; the RUN-05 core types will read them.

pub mod differential;
pub mod fixture;
pub mod invariants;
pub mod model;
pub mod vectors;
