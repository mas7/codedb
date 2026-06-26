//! Fail-closed no-mixing guard: ensures every `FileVersion` admitted to a
//! computation was declared in a specific [`EffectiveView`] and carries the
//! exact content-hash the view resolved for that path.
//!
//! # Design
//!
//! A [`ViewGuard`] is created from an [`EffectiveView`] and acts as a gate for
//! every [`FileVersion`] that a computation touches.  `admit` either records
//! the version (once) or returns a [`ViewMixError`] immediately.  The guard is
//! **fail-closed**: if a fact does not match the declared view, the error is
//! returned *without* recording the fact.
//!
//! Re-admitting the same `(path, content_hash)` pair is idempotent and always
//! succeeds — the guard records it exactly once.

use std::collections::BTreeMap;

use crate::{
    effective::EffectiveView,
    version::{FileVersion, RepoPath},
};
use codedb_store::Hash;

// ---------------------------------------------------------------------------
// ViewMixError
// ---------------------------------------------------------------------------

/// Error returned by [`ViewGuard::admit`] when a file version does not match
/// the declared view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ViewMixError {
    /// The path is in the declared view but the content hash does not match.
    WrongVersion {
        /// The file path that triggered the mismatch.
        path: RepoPath,
        /// The content hash declared in the view.
        expected: Hash,
        /// The content hash carried by the admitted fact.
        got: Hash,
    },
    /// The path does not appear in the declared view at all.
    OutOfView {
        /// The file path that is not in the view.
        path: RepoPath,
    },
}

impl std::fmt::Display for ViewMixError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ViewMixError::WrongVersion {
                path,
                expected,
                got,
            } => write!(
                f,
                "version mismatch for '{}': expected {expected}, got {got}",
                path,
            ),
            ViewMixError::OutOfView { path } => {
                write!(f, "path '{}' is not in the declared view", path)
            }
        }
    }
}

impl std::error::Error for ViewMixError {}

// ---------------------------------------------------------------------------
// ViewGuard
// ---------------------------------------------------------------------------

/// A fail-closed gate that prevents mixing facts from different views.
///
/// Construct with [`ViewGuard::new`], then call [`ViewGuard::admit`] for each
/// [`FileVersion`] a computation touches.  After the computation, call
/// [`ViewGuard::consumed`] to inspect which paths were actually used.
pub struct ViewGuard {
    /// The view every admitted fact must agree with.
    declared: EffectiveView,
    /// Paths admitted so far, keyed by `RepoPath`, value is `content_hash`.
    seen: BTreeMap<RepoPath, Hash>,
}

impl ViewGuard {
    /// Create a guard over the given `view`.
    #[must_use]
    pub fn new(view: EffectiveView) -> Self {
        Self {
            declared: view,
            seen: BTreeMap::new(),
        }
    }

    /// Attempt to admit `fv` into the guarded computation.
    ///
    /// - If `fv.path` is not in the declared view → [`ViewMixError::OutOfView`].
    /// - If `fv.path` is in the view but `fv.content_hash` differs from the
    ///   declared hash, OR `fv.state` differs from the declared state →
    ///   [`ViewMixError::WrongVersion`].
    /// - Otherwise, records `(fv.path, fv.content_hash)` in `seen` and returns
    ///   `Ok(())`.  Re-admitting the same `(path, hash, state)` triple is
    ///   idempotent.
    ///
    /// Comparing `state` closes the forged-`Present`-with-`TOMBSTONE_HASH` gap:
    /// a tombstone entry cannot be admitted as a present version (or vice versa)
    /// even when the content hash accidentally matches.
    pub fn admit(&mut self, fv: &FileVersion) -> Result<(), ViewMixError> {
        match self.declared.resolved.get(&fv.path) {
            None => Err(ViewMixError::OutOfView {
                path: fv.path.clone(),
            }),
            Some(declared_version) => {
                if declared_version.content_hash != fv.content_hash
                    || declared_version.state != fv.state
                {
                    Err(ViewMixError::WrongVersion {
                        path: fv.path.clone(),
                        expected: declared_version.content_hash,
                        got: fv.content_hash,
                    })
                } else {
                    self.seen.insert(fv.path.clone(), fv.content_hash);
                    Ok(())
                }
            }
        }
    }

    /// The paths (and their content hashes) that have been successfully admitted.
    #[must_use]
    pub fn consumed(&self) -> &BTreeMap<RepoPath, Hash> {
        &self.seen
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        effective::resolve,
        layer::{DurableSnapshot, EditorOverlay, OverlaySource, WorktreeOverlay},
        version::{FileState, LayerKind},
    };
    use proptest::prelude::*;

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    fn path(s: &str) -> RepoPath {
        RepoPath::new(s)
    }

    fn make_view(files: Vec<(&str, &[u8])>) -> EffectiveView {
        let base = codedb_store::Hash::of(b"base");
        let durable = DurableSnapshot::from_files(
            base,
            files
                .into_iter()
                .map(|(p, b)| (path(p), codedb_store::Hash::of(b)))
                .collect::<Vec<_>>(),
        );
        resolve(
            &durable,
            &WorktreeOverlay::default(),
            &EditorOverlay::default(),
        )
    }

    fn fv(p: &str, content: &[u8], layer: LayerKind) -> FileVersion {
        FileVersion {
            path: path(p),
            content_hash: codedb_store::Hash::of(content),
            layer,
            layer_seq: 0,
            state: FileState::Present,
        }
    }

    // -----------------------------------------------------------------------
    // Unit tests (RED → GREEN)
    // -----------------------------------------------------------------------

    #[test]
    fn admit_matching_fact_succeeds() {
        let view = make_view(vec![("a.rs", b"hello")]);
        let mut guard = ViewGuard::new(view);
        let fact = fv("a.rs", b"hello", LayerKind::Durable);
        assert!(guard.admit(&fact).is_ok());
    }

    #[test]
    fn admit_records_path_in_consumed() {
        let view = make_view(vec![("a.rs", b"hello")]);
        let mut guard = ViewGuard::new(view);
        let fact = fv("a.rs", b"hello", LayerKind::Durable);
        guard.admit(&fact).unwrap();
        assert!(guard.consumed().contains_key(&path("a.rs")));
        assert_eq!(
            guard.consumed()[&path("a.rs")],
            codedb_store::Hash::of(b"hello")
        );
    }

    #[test]
    fn re_admitting_same_path_hash_is_idempotent() {
        let view = make_view(vec![("a.rs", b"hello")]);
        let mut guard = ViewGuard::new(view);
        let fact = fv("a.rs", b"hello", LayerKind::Durable);
        guard.admit(&fact).unwrap();
        // Second admit — same path + hash — must also succeed.
        assert!(guard.admit(&fact).is_ok());
        assert_eq!(
            guard.consumed().len(),
            1,
            "consumed must have exactly one entry"
        );
    }

    #[test]
    fn admit_wrong_hash_returns_wrong_version() {
        let view = make_view(vec![("a.rs", b"original")]);
        let mut guard = ViewGuard::new(view);
        // Same path, different content hash.
        let wrong = fv("a.rs", b"tampered", LayerKind::Durable);
        let err = guard.admit(&wrong).unwrap_err();
        assert!(
            matches!(err, ViewMixError::WrongVersion { .. }),
            "expected WrongVersion, got {err:?}"
        );
    }

    #[test]
    fn wrong_version_error_carries_correct_hashes() {
        let view = make_view(vec![("a.rs", b"original")]);
        let mut guard = ViewGuard::new(view);
        let wrong = fv("a.rs", b"tampered", LayerKind::Durable);
        match guard.admit(&wrong).unwrap_err() {
            ViewMixError::WrongVersion {
                path: p,
                expected,
                got,
            } => {
                assert_eq!(p, path("a.rs"));
                assert_eq!(expected, codedb_store::Hash::of(b"original"));
                assert_eq!(got, codedb_store::Hash::of(b"tampered"));
            }
            other => panic!("expected WrongVersion, got {other:?}"),
        }
    }

    #[test]
    fn admit_path_not_in_view_returns_out_of_view() {
        let view = make_view(vec![("a.rs", b"hello")]);
        let mut guard = ViewGuard::new(view);
        let outsider = fv("z.rs", b"anything", LayerKind::Durable);
        let err = guard.admit(&outsider).unwrap_err();
        assert!(
            matches!(err, ViewMixError::OutOfView { .. }),
            "expected OutOfView, got {err:?}"
        );
    }

    #[test]
    fn out_of_view_error_carries_correct_path() {
        let view = make_view(vec![("a.rs", b"hello")]);
        let mut guard = ViewGuard::new(view);
        let outsider = fv("z.rs", b"anything", LayerKind::Durable);
        match guard.admit(&outsider).unwrap_err() {
            ViewMixError::OutOfView { path: p } => assert_eq!(p, path("z.rs")),
            other => panic!("expected OutOfView, got {other:?}"),
        }
    }

    #[test]
    fn wrong_version_fact_not_recorded_in_consumed() {
        let view = make_view(vec![("a.rs", b"original")]);
        let mut guard = ViewGuard::new(view);
        let wrong = fv("a.rs", b"tampered", LayerKind::Durable);
        let _ = guard.admit(&wrong);
        assert!(
            guard.consumed().is_empty(),
            "failed admit must not populate consumed"
        );
    }

    #[test]
    fn out_of_view_fact_not_recorded_in_consumed() {
        let view = make_view(vec![("a.rs", b"hello")]);
        let mut guard = ViewGuard::new(view);
        let outsider = fv("z.rs", b"anything", LayerKind::Durable);
        let _ = guard.admit(&outsider);
        assert!(
            guard.consumed().is_empty(),
            "failed admit must not populate consumed"
        );
    }

    #[test]
    fn all_matching_admits_in_multi_file_view_never_error() {
        let view = make_view(vec![
            ("a.rs", b"alpha"),
            ("b.rs", b"beta"),
            ("c.rs", b"gamma"),
        ]);
        let mut guard = ViewGuard::new(view);
        for (p, content) in [
            ("a.rs", b"alpha" as &[u8]),
            ("b.rs", b"beta"),
            ("c.rs", b"gamma"),
        ] {
            assert!(
                guard.admit(&fv(p, content, LayerKind::Durable)).is_ok(),
                "matching admit for {p} must succeed"
            );
        }
        assert_eq!(guard.consumed().len(), 3);
    }

    #[test]
    fn view_mix_error_display_contains_path() {
        let out_of_view = ViewMixError::OutOfView { path: path("x.rs") };
        assert!(out_of_view.to_string().contains("x.rs"));

        let wrong_ver = ViewMixError::WrongVersion {
            path: path("y.rs"),
            expected: codedb_store::Hash::of(b"expected"),
            got: codedb_store::Hash::of(b"got"),
        };
        assert!(wrong_ver.to_string().contains("y.rs"));
    }

    #[test]
    fn view_mix_error_implements_std_error() {
        // Just ensure the trait bound compiles and source() is None.
        let err: &dyn std::error::Error = &ViewMixError::OutOfView { path: path("z.rs") };
        assert!(err.source().is_none());
    }

    // -----------------------------------------------------------------------
    // M3: guard compares state, not just content_hash
    // -----------------------------------------------------------------------

    /// A `Present` FileVersion whose `content_hash == TOMBSTONE_HASH` admitted
    /// against a declared `Tombstone` entry must return `WrongVersion` — the
    /// hash matches but the state does not.
    #[test]
    fn admit_present_with_tombstone_hash_against_declared_tombstone_errors() {
        use crate::version::{FileState, TOMBSTONE_HASH};

        // Build a view that has a tombstone for "a.rs".
        // We need a worktree tombstone to appear in the resolved map.
        let base = codedb_store::Hash::of(b"base");
        let durable = DurableSnapshot::from_files(
            base,
            vec![(path("a.rs"), codedb_store::Hash::of(b"original"))],
        );
        let mut wt = WorktreeOverlay::default();
        wt.put(path("a.rs"), None); // None → Tombstone
        let view = resolve(&durable, &wt, &EditorOverlay::default());

        // Verify the resolved entry really is a Tombstone.
        let declared = view.resolved.get(&path("a.rs")).expect("a.rs must exist");
        assert_eq!(
            declared.state,
            FileState::Tombstone,
            "precondition: declared must be Tombstone"
        );

        let mut guard = ViewGuard::new(view);

        // Craft a Present fv whose content_hash is TOMBSTONE_HASH — forged-present.
        let forged_present = FileVersion {
            path: path("a.rs"),
            content_hash: *TOMBSTONE_HASH,
            layer: LayerKind::Durable,
            layer_seq: 0,
            state: FileState::Present, // state does NOT match declared Tombstone
        };

        let err = guard.admit(&forged_present).unwrap_err();
        assert!(
            matches!(err, ViewMixError::WrongVersion { .. }),
            "forged Present with TOMBSTONE_HASH admitted against declared Tombstone must be WrongVersion, got {err:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Property test: zero false negatives
    //
    // Over any random sequence of (path, hash) pairs admitted to a guard,
    // the guard returns an error IFF two distinct content-hashes for the same
    // path were admitted (wrong-version) OR the path is outside the view
    // (out-of-view).  There must be ZERO false negatives.
    // -----------------------------------------------------------------------

    proptest! {
        #[test]
        fn property_guard_errors_iff_mixing_or_out_of_view(
            // Generate 1–4 declared paths (short ASCII letters to keep them readable).
            declared_paths in proptest::collection::vec("[a-d]\\.rs", 1..=4usize),
            // For each declared path, generate a content tag (0–3) that determines
            // the hash.  This lets us create "wrong version" scenarios by using a
            // different tag than the declared one.
            declared_tags in proptest::collection::vec(0u8..4u8, 1..=4usize),
            // Generate 1–8 admit operations as (path_index_or_oob, hash_tag).
            // path_idx in 0..=5 so that 4..=5 produces out-of-view paths.
            admits in proptest::collection::vec(
                (0usize..6usize, 0u8..4u8),
                1..=8usize,
            ),
        ) {
            // Zip declared_paths and declared_tags (shortest governs), dedup by path
            // (last tag wins, matching DurableSnapshot's overwrite semantics).
            let mut decl_map: std::collections::BTreeMap<&str, u8> = std::collections::BTreeMap::new();
            for (p, t) in declared_paths.iter().zip(declared_tags.iter()) {
                decl_map.insert(p.as_str(), *t);
            }
            let decl: Vec<(&str, u8)> = decl_map.into_iter().collect();

            // Build the view from declared pairs.
            let base = codedb_store::Hash::of(b"prop-base");
            let durable = DurableSnapshot::from_files(
                base,
                decl.iter()
                    .map(|(p, t)| (path(p), codedb_store::Hash::of(&[*t])))
                    .collect::<Vec<_>>(),
            );
            let view = resolve(&durable, &WorktreeOverlay::default(), &EditorOverlay::default());
            let mut guard = ViewGuard::new(view);

            // Track oracle: path → set of distinct hashes admitted (regardless of
            // whether the admit succeeds, we track what was *attempted*).
            let mut oracle: BTreeMap<RepoPath, std::collections::BTreeSet<codedb_store::Hash>> = BTreeMap::new();

            for (path_idx, hash_tag) in &admits {
                let (p_str, is_in_view) = if *path_idx < decl.len() {
                    (decl[*path_idx].0, true)
                } else {
                    // Out-of-view paths: fixed pool, pick by modulo to stay in bounds.
                    const OOB: &[&str] = &["x.rs", "y.rs"];
                    let oob_idx = (*path_idx - decl.len()) % OOB.len();
                    (OOB[oob_idx], false)
                };
                let fact_hash = codedb_store::Hash::of(&[*hash_tag]);
                let fact = FileVersion {
                    path: path(p_str),
                    content_hash: fact_hash,
                    layer: LayerKind::Durable,
                    layer_seq: 0,
                    state: FileState::Present,
                };

                let result = guard.admit(&fact);

                // Oracle: determine whether this admit SHOULD error.
                let should_error = if !is_in_view {
                    true // out-of-view always errors
                } else {
                    // Find the declared hash for this path.
                    let declared_hash = codedb_store::Hash::of(&[
                        *decl.iter().find(|(dp, _)| *dp == p_str).map(|(_, t)| t).unwrap()
                    ]);
                    fact_hash != declared_hash
                };

                prop_assert_eq!(
                    result.is_err(),
                    should_error,
                    "admit({}, tag={}) result mismatch: is_err={} but should_error={}",
                    p_str,
                    hash_tag,
                    result.is_err(),
                    should_error,
                );

                // Track attempted hashes (for consumed consistency check below).
                oracle
                    .entry(path(p_str))
                    .or_default()
                    .insert(fact_hash);
            }

            // Consumed must contain exactly those in-view paths where the correct
            // hash was admitted at least once.
            for (p_str, t) in &decl {
                let correct_hash = codedb_store::Hash::of(&[*t]);
                let attempted = oracle.get(&path(p_str));
                let correct_was_attempted = attempted
                    .map(|s| s.contains(&correct_hash))
                    .unwrap_or(false);
                if correct_was_attempted {
                    prop_assert!(
                        guard.consumed().contains_key(&path(p_str)),
                        "consumed must include {p_str} when its correct hash was admitted"
                    );
                }
            }
        }
    }
}
