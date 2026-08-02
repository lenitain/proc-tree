//! Deterministic fixtures, fake clock/domain/source, and replay schema.
//!
//! Everything here is host-independent: no `/proc`, no wall clock, no sleep.
//! A fixture is a [`Scenario`]: metadata (domain, seed, policy) plus an ordered
//! list of [`Step`]s (observations, snapshots, source-status changes).
//! Replaying the same scenario twice yields identical results.

use std::collections::VecDeque;

use super::model;

// ---- typed IDs (SEM-04) ----

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Tid(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Tgid(pub u32);

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct DomainId(pub u32);

/// Identity evidence (SEM-05A): strong start-time ticks, or absent.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Evidence {
    /// Raw `/proc/PID/stat` start-time ticks, comparable within a domain.
    Strong(u64),
    /// Only raw PIDs are available; continuity may justify provisional state.
    Absent,
}

// ---- replay schema (I-02: domain, source epoch, clock/order, gap) ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OrderDomain {
    /// Sequence is per-CPU: gap detectable only within one CPU (SEM-15).
    PerCpuSequence,
    /// Monotonic clock cursor; gap detectable by jump.
    ClockCursor,
    /// No ordering guarantees.
    None,
}

#[derive(Debug, Clone, Copy)]
pub struct SourceSpec {
    pub id: u32,
    pub epoch: u32,
    pub order: OrderDomain,
}

/// A source-gap event, in the source's own cursor domain (SEM-15/19A).
#[derive(Debug, Clone, Copy)]
pub struct GapEvent {
    pub source: u32,
    pub from: u64,
    pub to: u64,
}

#[derive(Debug, Clone)]
pub enum Step {
    Obs(model::Observation),
    Snap(model::Snapshot),
    Gap(GapEvent),
    Reset(u32),
}

#[derive(Debug, Clone)]
pub struct Scenario {
    pub name: &'static str,
    pub domain: DomainId,
    pub sources: Vec<SourceSpec>,
    /// Bounded tombstone capacity; `None` = unlimited identity safety only
    /// (HistoryPolicy::None semantics, SEM-23).
    pub history_limit: Option<usize>,
    pub steps: Vec<Step>,
}

// ---- deterministic pseudo-random generator (P1 property sequences) ----

pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9E3779B97F4A7C15).wrapping_add(1))
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    pub fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }
}

// ---- small fixture builders ----

pub fn ev_id(seed: &mut u64) -> u64 {
    *seed += 1;
    *seed
}

#[allow(clippy::too_many_arguments)] // the fork observation carries id/source/seq/ts + 2×tid/tgid + evidence
pub fn fork(
    id: u64,
    source: u32,
    seq: u64,
    ts: u64,
    child_tid: u32,
    child_tgid: u32,
    parent_tid: u32,
    parent_tgid: u32,
    evidence: Evidence,
) -> model::Observation {
    model::Observation::Fork {
        id,
        source,
        seq,
        ts,
        child_tid: Tid(child_tid),
        child_tgid: Tgid(child_tgid),
        parent_tid: Tid(parent_tid),
        parent_tgid: Tgid(parent_tgid),
        evidence,
    }
}

pub fn exec(id: u64, source: u32, seq: u64, ts: u64, tid: u32, tgid: u32) -> model::Observation {
    model::Observation::Exec {
        id,
        source,
        seq,
        ts,
        tid: Tid(tid),
        tgid: Tgid(tgid),
    }
}

pub fn task_exit(
    id: u64,
    source: u32,
    seq: u64,
    ts: u64,
    tid: u32,
    tgid: u32,
) -> model::Observation {
    model::Observation::TaskExit {
        id,
        source,
        seq,
        ts,
        tid: Tid(tid),
        tgid: Tgid(tgid),
    }
}

pub fn process_exit(
    id: u64,
    source: u32,
    seq: u64,
    ts: u64,
    tid: u32,
    tgid: u32,
) -> model::Observation {
    model::Observation::ProcessExit {
        id,
        source,
        seq,
        ts,
        tid: Tid(tid),
        tgid: Tgid(tgid),
    }
}

/// A re-parent observation: the current parent of `tgid` is now `ppid`
/// (subreaper/namespace evidence, SEM-11/12).
pub fn parent_observed(
    id: u64,
    source: u32,
    seq: u64,
    ts: u64,
    tgid: u32,
    ppid: u32,
) -> model::Observation {
    model::Observation::ParentObserved {
        id,
        source,
        seq,
        ts,
        tgid: Tgid(tgid),
        ppid: Tgid(ppid),
    }
}

pub fn snapshot(
    entries: Vec<(u32, u32, u32, Option<u64>, bool)>,
    complete: bool,
    window: (u64, u64),
) -> model::Snapshot {
    // (tid, tgid, ppid, start_ticks, zombie)
    model::Snapshot {
        entries: entries
            .into_iter()
            .map(|(tid, tgid, ppid, ticks, zombie)| model::SnapshotEntry {
                tid: Tid(tid),
                tgid: Tgid(tgid),
                ppid: Tgid(ppid),
                start_ticks: ticks,
                zombie,
            })
            .collect(),
        complete,
        window,
    }
}

// ---- canned scenarios used by several vectors ----

pub fn base_scenario(seed: &mut u64) -> Scenario {
    Scenario {
        name: "base",
        domain: DomainId(1),
        sources: vec![SourceSpec {
            id: 1,
            epoch: 1,
            order: OrderDomain::PerCpuSequence,
        }],
        history_limit: Some(16),
        steps: vec![
            Step::Obs(fork(ev_id(seed), 1, 0, 10, 1, 1, 0, 0, Evidence::Strong(1))),
            Step::Obs(fork(
                ev_id(seed),
                1,
                1,
                20,
                100,
                100,
                1,
                1,
                Evidence::Strong(2),
            )),
            Step::Obs(fork(
                ev_id(seed),
                1,
                2,
                30,
                200,
                200,
                100,
                100,
                Evidence::Strong(3),
            )),
        ],
    }
}

/// Steps that exceed the 16-entry tombstone budget of [`base_scenario`].
pub fn churn_steps(seed: &mut u64, n: u64) -> Vec<Step> {
    let mut steps = Vec::new();
    for i in 0..n {
        let child = (1000 + i) as u32;
        steps.push(Step::Obs(fork(
            ev_id(seed),
            1,
            i * 2,
            i * 10,
            child,
            child,
            1,
            1,
            Evidence::Strong(100 + i),
        )));
        steps.push(Step::Obs(task_exit(
            ev_id(seed),
            1,
            i * 2 + 1,
            i * 10 + 5,
            child,
            child,
        )));
    }
    steps
}

/// Drain a scenario's steps into a queue for replay.
pub fn queue(steps: &[Step]) -> VecDeque<Step> {
    steps.iter().cloned().collect()
}
