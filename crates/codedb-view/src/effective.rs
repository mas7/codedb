//! Effective-view computation: merges multiple overlay layers into a single resolved file map.
//!
//! [`resolve`] walks every path that appears in any of the three layers and picks
//! the winning [`FileVersion`] from the **highest-priority layer** that has an
//! entry for that path.  Priority (highest → lowest): Editor > Worktree > Durable.
//!
//! Tombstones are **not** transparent: if the editor records a tombstone for a
//! path, that tombstone *is* the resolved entry — the worktree or durable
//! version is **not** consulted.

use std::collections::BTreeMap;

use crate::{
    layer::{DurableSnapshot, EditorOverlay, OverlaySource, SnapshotId, WorktreeOverlay},
    stamp::{self, ViewStamp},
    version::{FileVersion, RepoPath},
};

// --------------------------------------------------------------------------
// EffectiveView
// --------------------------------------------------------------------------

/// The fully-resolved single-map view of the file system across all layers.
///
/// Callers should construct this via [`resolve`].
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct EffectiveView {
    /// The winning [`FileVersion`] for every path that appears in any layer,
    /// sorted by path (BTreeMap).
    pub resolved: BTreeMap<RepoPath, FileVersion>,

    /// The identity of the durable snapshot this view was built on top of.
    pub base_snapshot: SnapshotId,

    /// A deterministic content fingerprint over `resolved`.
    pub stamp: ViewStamp,
}

impl EffectiveView {
    /// Convenience method: re-stamp this view's `resolved` map.
    ///
    /// Equivalent to `stamp::of(&view.resolved)`.
    #[must_use]
    pub fn stamp_of_view(&self) -> ViewStamp {
        stamp::of(&self.resolved)
    }
}

// --------------------------------------------------------------------------
// resolve
// --------------------------------------------------------------------------

/// Merge `durable`, `worktree`, and `editor` into a single resolved map.
///
/// For every path in the union of all three layers the winner is the
/// `FileVersion` from the **highest-priority layer** that has an entry.
/// Tombstones are authoritative: they are **not** transparent — a tombstone
/// in the editor shadows any present-version in worktree or durable.
///
/// The returned [`EffectiveView`] contains:
/// - `resolved` — the BTreeMap of winning versions (sorted by path)
/// - `base_snapshot` — `durable.base()`
/// - `stamp` — `stamp::of(&resolved)`
#[must_use]
pub fn resolve(
    durable: &DurableSnapshot,
    worktree: &WorktreeOverlay,
    editor: &EditorOverlay,
) -> EffectiveView {
    // Collect the union of all paths.  BTreeMap preserves insertion order by
    // key, so we insert into a BTreeMap keyed by RepoPath to get deduplication
    // and sorted order in one pass.
    let mut resolved: BTreeMap<RepoPath, FileVersion> = BTreeMap::new();

    // Seed with all durable paths.
    for path in durable.paths() {
        if let Some(v) = durable.get(path) {
            resolved.insert(path.clone(), v.clone());
        }
    }

    // Worktree overrides durable for any path it contains.
    for path in worktree.paths() {
        if let Some(v) = worktree.get(path) {
            resolved.insert(path.clone(), v.clone());
        }
    }

    // Editor overrides worktree (and durable) for any path it contains.
    for path in editor.paths() {
        if let Some(v) = editor.get(path) {
            resolved.insert(path.clone(), v.clone());
        }
    }

    let base_snapshot = durable.base();
    let stamp = stamp::of(&resolved);

    EffectiveView {
        resolved,
        base_snapshot,
        stamp,
    }
}

// --------------------------------------------------------------------------
// Tests
// --------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::version::{FileState, LayerKind, TOMBSTONE_HASH};
    use codedb_store::Hash;

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    fn path(s: &str) -> RepoPath {
        RepoPath::new(s)
    }

    fn durable(files: Vec<(&str, &[u8])>) -> DurableSnapshot {
        let base = Hash::of(b"base");
        DurableSnapshot::from_files(
            base,
            files
                .into_iter()
                .map(|(p, b)| (path(p), Hash::of(b)))
                .collect::<Vec<_>>(),
        )
    }

    fn empty_durable() -> DurableSnapshot {
        DurableSnapshot::from_files(Hash::of(b"empty"), vec![])
    }

    fn worktree(files: Vec<(&str, Option<&[u8]>)>) -> WorktreeOverlay {
        let mut ov = WorktreeOverlay::default();
        for (p, b) in files {
            ov.put(path(p), b);
        }
        ov
    }

    fn editor(files: Vec<(&str, Option<&[u8]>)>) -> EditorOverlay {
        let mut ov = EditorOverlay::default();
        for (p, b) in files {
            ov.put(path(p), b);
        }
        ov
    }

    fn empty_worktree() -> WorktreeOverlay {
        WorktreeOverlay::default()
    }

    fn empty_editor() -> EditorOverlay {
        EditorOverlay::default()
    }

    // -----------------------------------------------------------------------
    // Priority: editor beats worktree beats durable for the same path
    // -----------------------------------------------------------------------

    #[test]
    fn editor_beats_worktree_beats_durable() {
        let d = durable(vec![("a.rs", b"durable content")]);
        let wt = worktree(vec![("a.rs", Some(b"worktree content"))]);
        let ed = editor(vec![("a.rs", Some(b"editor content"))]);

        let view = resolve(&d, &wt, &ed);
        let winner = view
            .resolved
            .get(&path("a.rs"))
            .expect("a.rs must be resolved");
        assert_eq!(winner.layer, LayerKind::Editor);
        assert_eq!(winner.content_hash, Hash::of(b"editor content"));
        assert_eq!(winner.state, FileState::Present);
    }

    #[test]
    fn worktree_beats_durable_when_editor_absent() {
        let d = durable(vec![("a.rs", b"durable content")]);
        let wt = worktree(vec![("a.rs", Some(b"worktree content"))]);
        let ed = empty_editor();

        let view = resolve(&d, &wt, &ed);
        let winner = view
            .resolved
            .get(&path("a.rs"))
            .expect("a.rs must be resolved");
        assert_eq!(winner.layer, LayerKind::Worktree);
        assert_eq!(winner.content_hash, Hash::of(b"worktree content"));
    }

    #[test]
    fn durable_wins_when_overlays_absent() {
        let d = durable(vec![("a.rs", b"durable content")]);
        let view = resolve(&d, &empty_worktree(), &empty_editor());
        let winner = view
            .resolved
            .get(&path("a.rs"))
            .expect("a.rs must be resolved");
        assert_eq!(winner.layer, LayerKind::Durable);
        assert_eq!(winner.content_hash, Hash::of(b"durable content"));
    }

    // -----------------------------------------------------------------------
    // Tombstone shadowing: tombstone in a higher layer hides lower Present
    // -----------------------------------------------------------------------

    #[test]
    fn editor_tombstone_shadows_worktree_present() {
        let d = empty_durable();
        let wt = worktree(vec![("a.rs", Some(b"worktree content"))]);
        let ed = editor(vec![("a.rs", None)]); // None → Tombstone

        let view = resolve(&d, &wt, &ed);
        let winner = view
            .resolved
            .get(&path("a.rs"))
            .expect("a.rs must be resolved");
        assert_eq!(winner.layer, LayerKind::Editor);
        assert_eq!(winner.state, FileState::Tombstone);
        assert_eq!(winner.content_hash, *TOMBSTONE_HASH);
    }

    #[test]
    fn editor_tombstone_shadows_durable_present() {
        let d = durable(vec![("a.rs", b"durable content")]);
        let wt = empty_worktree();
        let ed = editor(vec![("a.rs", None)]); // None → Tombstone

        let view = resolve(&d, &wt, &ed);
        let winner = view
            .resolved
            .get(&path("a.rs"))
            .expect("a.rs must be resolved");
        assert_eq!(winner.state, FileState::Tombstone);
        assert_eq!(winner.layer, LayerKind::Editor);
    }

    #[test]
    fn worktree_tombstone_shadows_durable_present() {
        let d = durable(vec![("a.rs", b"durable content")]);
        let wt = worktree(vec![("a.rs", None)]); // tombstone in worktree
        let ed = empty_editor();

        let view = resolve(&d, &wt, &ed);
        let winner = view
            .resolved
            .get(&path("a.rs"))
            .expect("a.rs must be resolved");
        assert_eq!(winner.state, FileState::Tombstone);
        assert_eq!(winner.layer, LayerKind::Worktree);
    }

    // -----------------------------------------------------------------------
    // Empty overlays: resolved == durable exactly
    // -----------------------------------------------------------------------

    #[test]
    fn empty_overlays_resolved_equals_durable() {
        let d = durable(vec![
            ("a.rs", b"a content"),
            ("b.rs", b"b content"),
            ("c.rs", b"c content"),
        ]);
        let view = resolve(&d, &empty_worktree(), &empty_editor());

        // Same number of paths.
        assert_eq!(view.resolved.len(), 3);

        // Each path should equal the durable version (same hash, same layer).
        for p in ["a.rs", "b.rs", "c.rs"] {
            let resolved = view.resolved.get(&path(p)).expect("path must exist");
            assert_eq!(resolved.layer, LayerKind::Durable);
        }
        assert_eq!(
            view.resolved[&path("a.rs")].content_hash,
            Hash::of(b"a content")
        );
        assert_eq!(
            view.resolved[&path("b.rs")].content_hash,
            Hash::of(b"b content")
        );
        assert_eq!(
            view.resolved[&path("c.rs")].content_hash,
            Hash::of(b"c content")
        );
    }

    // -----------------------------------------------------------------------
    // Path only in worktree or editor
    // -----------------------------------------------------------------------

    #[test]
    fn path_only_in_worktree_resolves_to_worktree() {
        let d = empty_durable();
        let wt = worktree(vec![("new.rs", Some(b"new file"))]);
        let ed = empty_editor();

        let view = resolve(&d, &wt, &ed);
        let winner = view
            .resolved
            .get(&path("new.rs"))
            .expect("new.rs must be resolved");
        assert_eq!(winner.layer, LayerKind::Worktree);
        assert_eq!(winner.content_hash, Hash::of(b"new file"));
    }

    #[test]
    fn path_only_in_editor_resolves_to_editor() {
        let d = empty_durable();
        let wt = empty_worktree();
        let ed = editor(vec![("scratch.rs", Some(b"scratch"))]);

        let view = resolve(&d, &wt, &ed);
        let winner = view
            .resolved
            .get(&path("scratch.rs"))
            .expect("scratch.rs must be resolved");
        assert_eq!(winner.layer, LayerKind::Editor);
        assert_eq!(winner.content_hash, Hash::of(b"scratch"));
    }

    // -----------------------------------------------------------------------
    // resolve is total over the union of all paths (no path dropped)
    // -----------------------------------------------------------------------

    #[test]
    fn resolve_is_total_over_union() {
        let d = durable(vec![
            ("d_only.rs", b"durable"),
            ("shared.rs", b"durable shared"),
        ]);
        let wt = worktree(vec![
            ("wt_only.rs", Some(b"worktree")),
            ("shared.rs", Some(b"wt shared")),
        ]);
        let ed = editor(vec![("ed_only.rs", Some(b"editor"))]);

        let view = resolve(&d, &wt, &ed);

        // All four logical paths must be present in resolved.
        for p in ["d_only.rs", "shared.rs", "wt_only.rs", "ed_only.rs"] {
            assert!(
                view.resolved.contains_key(&path(p)),
                "path {p} must be in resolved",
            );
        }
        assert_eq!(view.resolved.len(), 4, "no extra paths should appear");
    }

    // -----------------------------------------------------------------------
    // base_snapshot comes from durable
    // -----------------------------------------------------------------------

    #[test]
    fn base_snapshot_matches_durable_base() {
        let base = Hash::of(b"my snapshot");
        let d = DurableSnapshot::from_files(base, vec![]);
        let view = resolve(&d, &empty_worktree(), &empty_editor());
        assert_eq!(view.base_snapshot, base);
    }

    // -----------------------------------------------------------------------
    // stamp is consistent with stamp::of(&resolved)
    // -----------------------------------------------------------------------

    #[test]
    fn stamp_is_consistent_with_stamp_module() {
        let d = durable(vec![("a.rs", b"content")]);
        let wt = worktree(vec![("b.rs", Some(b"wt"))]);
        let ed = empty_editor();

        let view = resolve(&d, &wt, &ed);
        let expected_stamp = stamp::of(&view.resolved);
        assert_eq!(view.stamp, expected_stamp);
    }

    #[test]
    fn stamp_changes_after_overlay_update() {
        // v1: editor is empty
        let d = durable(vec![("a.rs", b"content")]);
        let v1 = resolve(&d, &empty_worktree(), &empty_editor());

        // v2: editor adds a file
        let ed2 = editor(vec![("b.rs", Some(b"new"))]);
        let v2 = resolve(&d, &empty_worktree(), &ed2);

        assert_ne!(v1.stamp, v2.stamp);
    }

    // -----------------------------------------------------------------------
    // stamp_of_view convenience method
    // -----------------------------------------------------------------------

    #[test]
    fn stamp_of_view_matches_stored_stamp() {
        let d = durable(vec![("a.rs", b"x")]);
        let view = resolve(&d, &empty_worktree(), &empty_editor());
        assert_eq!(view.stamp_of_view(), view.stamp);
    }

    // -----------------------------------------------------------------------
    // Determinism: two resolves from identical inputs produce identical views
    // -----------------------------------------------------------------------

    #[test]
    fn resolve_is_deterministic() {
        let d = durable(vec![("a.rs", b"a"), ("b.rs", b"b")]);
        let wt = worktree(vec![("c.rs", Some(b"c"))]);
        let ed = editor(vec![("a.rs", Some(b"a editor"))]);

        let v1 = resolve(&d, &wt, &ed);
        let v2 = resolve(&d, &wt, &ed);

        assert_eq!(v1.stamp, v2.stamp);
        assert_eq!(v1.resolved.len(), v2.resolved.len());
    }
}
