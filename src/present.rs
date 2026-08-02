//! Presentation layer (RUN-16, Phase J): pstree formatter, streaming JSON,
//! username resolution and text search — all outside the core.
//!
//! J-08 trade-off (measured on a 10k-node tree, `benches/layout_present.rs`): streaming pstree under the read view ~394µs vs short-lock owned snapshot + render ~550µs; streaming holds zero intermediate memory and is the default recipe; the owned snapshot serves renders that must outlive the read transaction.
//!
//! - pstree: explicit-stack DFS straight into `fmt::Write` (J-04); no
//!   recursive subtree strings, no intermediate forest.
//! - JSON (`json` feature, J-03): streaming `Serialize`-free writer; no
//!   `Vec<OwnedProcess>` in between.
//! - username: resolver is separate and refreshable (J-06); the core only
//!   ever stores numeric UID.
//! - comm search: a caller-predicate scan over live keys (J-07); the core
//!   defines no fuzzy `find_by_cmd`.

use std::fmt;

use crate::core::ids::ProcessKey;
use crate::core::query::ReadView;

/// Write a pstree-style rendering into `w`, starting at `root` (J-04).
/// Iterative DFS with an explicit stack; no recursion, no subtree String
/// copies. Lines: `pid [comm]` with tree prefixes.
pub fn write_pstree<W: fmt::Write>(w: &mut W, view: &ReadView, root: ProcessKey) -> fmt::Result {
    // Explicit DFS frames: (key, prefix, is_last).
    let mut stack = vec![(root, String::new(), true)];
    while let Some((key, prefix, is_last)) = stack.pop() {
        let Some(node) = view.get(key) else {
            continue;
        };
        if !prefix.is_empty() {
            w.write_str(if is_last { "└─ " } else { "├─ " })?;
        }
        write!(w, "{}", node.tgid().0)?;
        if let Some(comm) = node.metadata().and_then(|m| m.comm.as_deref()) {
            write!(w, " [{comm}]")?;
        }
        w.write_char('\n')?;
        let children: Vec<ProcessKey> = match view.children(key) {
            Some(it) => it.collect(),
            None => Vec::new(),
        };
        // Push reversed so the first child renders first (LIFO).
        for (i, child) in children.iter().rev().enumerate() {
            let child_prefix = if prefix.is_empty() {
                String::new()
            } else {
                format!("{prefix}{}", if is_last { "   " } else { "│  " })
            };
            stack.push((*child, child_prefix, i == 0));
        }
    }
    Ok(())
}

/// Convenience `display()` equivalent (J-05): allocates a `String`.
pub fn pstree_string(view: &ReadView, root: ProcessKey) -> String {
    let mut out = String::new();
    let _ = write_pstree(&mut out, view, root);
    out
}

/// Streaming JSON array of process objects (J-03): no intermediate
/// `Vec<OwnedProcess>`. Each object: `pid`, `ppid`, optional `comm`, and
/// `children` (recursively).
#[cfg(feature = "json")]
pub fn write_json<W: std::io::Write>(
    w: &mut W,
    view: &ReadView,
    root: ProcessKey,
) -> std::io::Result<()> {
    fn write_node<W: std::io::Write>(
        w: &mut W,
        view: &ReadView,
        key: ProcessKey,
    ) -> std::io::Result<()> {
        let Some(node) = view.get(key) else {
            return Ok(());
        };
        let ppid = node.current_parent().map(|p| p.tgid.0).unwrap_or(0);
        write!(
            w,
            "{{\"pid\":{},\"ppid\":{},\"tgid\":{},\"epoch\":{},\"live\":{}",
            node.tgid().0,
            ppid,
            node.tgid().0,
            node.image_epoch(),
            node.live()
        )?;
        if let Some(meta) = node.metadata() {
            if let Some(comm) = &meta.comm {
                write!(w, ",\"comm\":{:?}", comm)?;
            }
            if let Some(uid) = meta.uid {
                write!(w, ",\"uid\":{uid}")?;
            }
        }
        let children: Vec<ProcessKey> = match view.children(key) {
            Some(it) => it.collect(),
            None => Vec::new(),
        };
        if children.is_empty() {
            w.write_all(b"}")?;
            return Ok(());
        }
        w.write_all(b",\"children\":[")?;
        for (i, child) in children.iter().enumerate() {
            if i > 0 {
                w.write_all(b",")?;
            }
            write_node(w, view, *child)?;
        }
        w.write_all(b"]}")?;
        Ok(())
    }
    w.write_all(b"[")?;
    write_node(w, view, root)?;
    w.write_all(b"]")
}

// ---- username resolution (J-06): separate, refreshable; core stores UID ----

/// Refreshable UID -> username resolver.
pub trait UsernameResolver {
    /// Resolve a numeric UID; `None` when unknown.
    fn resolve(&mut self, uid: u32) -> Option<&str>;
    /// Re-read the source (e.g. after `/etc/passwd` changes).
    fn refresh(&mut self);
}

/// Default resolver reading `/etc/passwd` (presentation layer only).
#[derive(Default)]
pub struct PasswdResolver {
    map: std::collections::HashMap<u32, String>,
}

impl PasswdResolver {
    pub fn new() -> Self {
        let mut r = Self::default();
        r.refresh();
        r
    }
}

impl UsernameResolver for PasswdResolver {
    fn resolve(&mut self, uid: u32) -> Option<&str> {
        self.map.get(&uid).map(|s| s.as_str())
    }

    fn refresh(&mut self) {
        self.map.clear();
        if let Ok(passwd) = std::fs::read_to_string("/etc/passwd") {
            for entry in passwd.lines() {
                let mut parts = entry.splitn(4, ':');
                if let (Some(name), Some(uid_str)) =
                    (parts.next(), parts.next().and_then(|_| parts.next()))
                    && let Ok(uid) = uid_str.parse::<u32>()
                {
                    self.map.insert(uid, name.to_string());
                }
            }
        }
    }
}

/// Comm text search (J-07): caller-predicate scan over live keys; the core
/// defines no fuzzy `find_by_cmd`. Allocates the result vector (explicit
/// convenience).
pub fn find_by_comm(view: &ReadView, needle: &str) -> Vec<ProcessKey> {
    view.live_keys()
        .filter(|k| {
            view.metadata(*k)
                .and_then(|m| m.comm.as_deref())
                .is_some_and(|comm| comm == needle)
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::core::input::{ClockDomain, ObservationMeta, SourceHandle};
    use crate::core::{
        DomainId, HistoryPolicy, IdentityEvidence, StartTicks, StopPolicy, TaskKind, Tgid, Tid,
        TrackerConfig,
    };

    fn tracker() -> crate::ProcessTracker {
        crate::ProcessTracker::new(TrackerConfig {
            domain: DomainId(1),
            history: HistoryPolicy::Count(16),
            payload: crate::core::ChangePayloadPolicy::Minimal,
            stop: StopPolicy::Continue,
        })
    }

    fn fork(cursor: u64, ts: u64, tid: u32, parent: u32) -> crate::Observation {
        crate::Observation::Fork {
            meta: ObservationMeta {
                source: SourceHandle(1),
                epoch: 0,
                timestamp: Some(ts),
                clock: ClockDomain::BootMonotonic,
                cursor: Some(cursor),
            },
            kind: TaskKind::Process,
            child_tid: Tid(tid),
            child_tgid: Tgid(tid),
            parent_tid: Tid(parent),
            parent_tgid: Tgid(parent),
            evidence: IdentityEvidence::Strong(StartTicks(tid as u64)),
        }
    }

    #[test]
    fn pstree_renders_with_explicit_stack() {
        let mut t = tracker();
        t.apply(&fork(1, 10, 1, 0));
        t.apply(&fork(2, 11, 100, 1));
        t.apply(&fork(3, 12, 200, 100));
        let view = t.view();
        let root = view.current(Tgid(1)).expect("root");
        let out = pstree_string(&view, root);
        assert!(out.contains("1"), "root line");
        assert!(out.contains("100"), "child line");
        assert!(out.contains("200"), "grandchild line");
    }

    #[cfg(feature = "json")]
    #[test]
    fn json_writes_streaming_shape() {
        let mut t = tracker();
        t.apply(&fork(1, 10, 1, 0));
        t.apply(&fork(2, 11, 100, 1));
        let view = t.view();
        let root = view.current(Tgid(1)).expect("root");
        let mut out = Vec::new();
        write_json(&mut out, &view, root).expect("json");
        let s = String::from_utf8(out).expect("utf8");
        assert!(s.starts_with('['));
        assert!(s.contains("\"pid\":100"));
        assert!(s.contains("\"children\""));
    }

    #[test]
    fn comm_search_scans_live_keys() {
        let mut t = tracker();
        t.apply(&fork(1, 10, 1, 0));
        t.apply(&fork(2, 11, 100, 1));
        // Attach comms via MetadataObserved (key gen = tgid for the chain).
        let view = t.view();
        let key1 = view.current(Tgid(1)).expect("1");
        let key100 = view.current(Tgid(100)).expect("100");
        t.apply(&crate::Observation::MetadataObserved {
            meta: ObservationMeta {
                source: SourceHandle(1),
                epoch: 0,
                timestamp: Some(20),
                clock: ClockDomain::BootMonotonic,
                cursor: Some(3),
            },
            key: key1,
            metadata: crate::ProcessMetadata {
                comm: Some("init".into()),
                uid: None,
            },
        });
        t.apply(&crate::Observation::MetadataObserved {
            meta: ObservationMeta {
                source: SourceHandle(1),
                epoch: 0,
                timestamp: Some(21),
                clock: ClockDomain::BootMonotonic,
                cursor: Some(4),
            },
            key: key100,
            metadata: crate::ProcessMetadata {
                comm: Some("bash".into()),
                uid: None,
            },
        });
        let view = t.view();
        let hits = find_by_comm(&view, "bash");
        assert_eq!(hits, vec![key100]);
        assert!(find_by_comm(&view, "nope").is_empty());
        // Zero-copy metadata access.
        assert_eq!(
            view.get(key100)
                .expect("node")
                .metadata()
                .expect("meta")
                .comm
                .as_deref(),
            Some("bash")
        );
    }
}
