//! Engine-independent ground-truth labeller.
//!
//! [`is_genuinely_stale`] determines staleness by pure byte/hash comparison
//! against the recorded view state at write time. It NEVER calls the freshness
//! engine or `check_freshness_before_write` — it is the reference truth that
//! grades the engine.

use codedb_store::Hash;
use codedb_view::version::RepoPath;

/// The inputs the packet had when it was built and the view state at write time.
///
/// Used by [`is_genuinely_stale`] to determine whether a write attempt is
/// genuinely stale by pure byte/hash comparison, without calling the engine.
#[derive(Debug, Clone)]
pub struct WriteAttempt {
    /// The `(path, content_hash)` pairs that the packet recorded at build time.
    ///
    /// Each entry represents a file the packet read when it was assembled.
    pub packet_inputs: Vec<(RepoPath, Hash)>,
    /// The effective view's state for each of those paths at write time.
    ///
    /// Each entry is `(path, content_hash_at_attempt, tombstoned)`.
    /// `tombstoned == true` means the file was deleted in the current view.
    pub view_at_attempt: Vec<(RepoPath, Hash, bool)>,
}

/// Returns `true` iff the write attempt is genuinely stale.
///
/// Stale iff for some packet input `(p, h_built)`:
/// - `p` is absent from `view_at_attempt`, OR
/// - `p` is tombstoned in `view_at_attempt`, OR
/// - `p` has a different content hash in `view_at_attempt` than `h_built`.
///
/// This is a pure byte/hash comparison — it never calls the freshness engine.
#[must_use]
pub fn is_genuinely_stale(a: &WriteAttempt) -> bool {
    use std::collections::HashMap;

    // Build a fast lookup: path → (content_hash, tombstoned)
    let view_map: HashMap<&RepoPath, (Hash, bool)> = a
        .view_at_attempt
        .iter()
        .map(|(p, h, t)| (p, (*h, *t)))
        .collect();

    for (path, h_built) in &a.packet_inputs {
        match view_map.get(path) {
            None => return true,                                       // absent from view
            Some((_, true)) => return true,                            // tombstoned
            Some((h_view, false)) if h_view != h_built => return true, // hash changed
            _ => {}
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_store::Hash;
    use codedb_view::version::RepoPath;

    fn p(s: &str) -> RepoPath {
        RepoPath::new(s)
    }

    fn h(b: &[u8]) -> Hash {
        Hash::of(b)
    }

    #[test]
    fn unchanged_input_is_fresh() {
        let content = b"pub fn foo() {}";
        let attempt = WriteAttempt {
            packet_inputs: vec![(p("src/lib.rs"), h(content))],
            view_at_attempt: vec![(p("src/lib.rs"), h(content), false)],
        };
        assert!(!is_genuinely_stale(&attempt));
    }

    #[test]
    fn changed_hash_is_stale() {
        let old = b"pub fn foo() {}";
        let new = b"pub fn foo() { 42 }";
        let attempt = WriteAttempt {
            packet_inputs: vec![(p("src/lib.rs"), h(old))],
            view_at_attempt: vec![(p("src/lib.rs"), h(new), false)],
        };
        assert!(is_genuinely_stale(&attempt));
    }

    #[test]
    fn tombstoned_input_is_stale() {
        let content = b"pub fn foo() {}";
        let attempt = WriteAttempt {
            packet_inputs: vec![(p("src/gone.rs"), h(content))],
            view_at_attempt: vec![(p("src/gone.rs"), h(content), true)],
        };
        assert!(is_genuinely_stale(&attempt));
    }

    #[test]
    fn absent_input_is_stale() {
        let content = b"pub fn foo() {}";
        let attempt = WriteAttempt {
            packet_inputs: vec![(p("src/missing.rs"), h(content))],
            view_at_attempt: vec![],
        };
        assert!(is_genuinely_stale(&attempt));
    }

    #[test]
    fn edit_on_non_input_path_is_fresh() {
        // The packet reads only "src/a.rs". An edit to "src/b.rs" must not
        // trigger staleness for the packet.
        let a_content = b"pub fn a() {}";
        let b_old = b"pub fn b_old() {}";
        let b_new = b"pub fn b_new() {}";
        let attempt = WriteAttempt {
            packet_inputs: vec![(p("src/a.rs"), h(a_content))],
            view_at_attempt: vec![
                (p("src/a.rs"), h(a_content), false), // unchanged
                (p("src/b.rs"), h(b_new), false),     // changed, but NOT a packet input
            ],
        };
        // b_old and b_new differ but b.rs is not a packet input — still fresh
        let _ = b_old; // suppress unused warning
        assert!(!is_genuinely_stale(&attempt));
    }

    #[test]
    fn multiple_inputs_one_changed_is_stale() {
        let a = b"fn a() {}";
        let b = b"fn b() {}";
        let b_new = b"fn b_new() {}";
        let attempt = WriteAttempt {
            packet_inputs: vec![(p("a.rs"), h(a)), (p("b.rs"), h(b))],
            view_at_attempt: vec![
                (p("a.rs"), h(a), false),
                (p("b.rs"), h(b_new), false), // b changed
            ],
        };
        assert!(is_genuinely_stale(&attempt));
    }

    #[test]
    fn multiple_inputs_all_unchanged_is_fresh() {
        let a = b"fn a() {}";
        let b = b"fn b() {}";
        let attempt = WriteAttempt {
            packet_inputs: vec![(p("a.rs"), h(a)), (p("b.rs"), h(b))],
            view_at_attempt: vec![(p("a.rs"), h(a), false), (p("b.rs"), h(b), false)],
        };
        assert!(!is_genuinely_stale(&attempt));
    }
}
