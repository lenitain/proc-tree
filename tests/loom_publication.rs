//! RUN-15 gate (K-07): a loom model of the wrapper's publication protocol.
//!
//! Mirrors `SharedProcessTracker::bootstrap`: one writer builds a candidate
//! with a private revision outside the lock, then takes ONE write lock to
//! republish (stamp the published revision) and swap the Arc. Readers hold
//! one read lock and must never observe the private revision or a
//! half-published state.

use loom::sync::{Arc, RwLock};

/// The published payload: a revision and a "fully built" flag.
#[derive(Debug)]
struct Payload {
    revision: u64,
    valid: bool,
}

/// One writer + many readers; the invariant holds under every interleaving
/// loom explores: a reader only ever sees the old empty payload or the
/// fully-published one — never the candidate's private revision.
fn model(readers: usize) {
    let shared = Arc::new(RwLock::new(Arc::new(Payload {
        revision: 0,
        valid: false,
    })));

    let w = {
        let shared = Arc::clone(&shared);
        loom::thread::spawn(move || {
            // Build the candidate OUTSIDE the lock: its private revision
            // (7) must never be observable.
            let mut candidate = Payload {
                revision: 7,
                valid: true,
            };
            // One write lock: republish + swap (mirrors the wrapper).
            let mut guard = shared.write().unwrap();
            let published = guard.revision + 1;
            candidate.revision = published;
            *guard = Arc::new(candidate);
        })
    };

    let mut readers_handles = Vec::new();
    for _ in 0..readers {
        let shared = Arc::clone(&shared);
        readers_handles.push(loom::thread::spawn(move || {
            let guard = shared.read().unwrap();
            let p: &Payload = &guard;
            // Invariant: a valid payload carries exactly the published
            // revision — never the private 7, never a torn state.
            if p.valid {
                assert_eq!(p.revision, 1, "private revision leaked");
            } else {
                assert_eq!(p.revision, 0, "unexpected early state");
            }
        }));
    }

    w.join().unwrap();
    for h in readers_handles {
        h.join().unwrap();
    }
}

#[test]
fn publication_protocol_single_reader() {
    loom::model(|| model(1));
}

#[test]
fn publication_protocol_many_readers() {
    // loom 0.7 caps the model at 5 concurrent threads (writer + 3 readers);
    // a preemption bound keeps the exhaustive exploration feasible.
    let mut builder = loom::model::Builder::new();
    builder.preemption_bound = Some(4);
    builder.check(|| model(3));
}
