//! Deterministic freshness stamps over a resolved file map.
//!
//! A [`ViewStamp`] is a content-addressed fingerprint of a set of
//! `(path, content_hash, state, layer)` tuples.  Two calls that see the same
//! logical set always produce the same stamp, regardless of insertion order or
//! which layers contributed the data.

use std::collections::{BTreeMap, BTreeSet};

use codedb_store::Hash;

use crate::version::{FileVersion, RepoPath};

// --------------------------------------------------------------------------
// ViewStamp
// --------------------------------------------------------------------------

/// A deterministic content fingerprint over a resolved file map.
///
/// Identical `(path, content_hash, state, layer)` sets always produce identical
/// stamps, regardless of the order in which layers were combined.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ViewStamp(pub Hash);

impl ViewStamp {
    /// Stamp the full resolved map.
    ///
    /// Entries are hashed in path-sorted order (a `BTreeMap` is already sorted).
    /// For each entry the canonical byte sequence appended to the buffer is:
    ///
    /// ```text
    /// path_bytes  0x00  content_hash_bytes  state_byte  layer_byte  0x1E
    /// ```
    ///
    /// where `0x00` is a NUL separator and `0x1E` is the ASCII record separator.
    #[must_use]
    pub fn of(resolved: &BTreeMap<RepoPath, FileVersion>) -> ViewStamp {
        of(resolved)
    }

    /// Stamp only those entries whose path is in `paths`.
    ///
    /// Paths not present in `resolved` are silently ignored.  The remaining
    /// entries are hashed in sorted path order.
    #[must_use]
    pub fn for_scope(resolved: &BTreeMap<RepoPath, FileVersion>, paths: &[RepoPath]) -> ViewStamp {
        for_scope(resolved, paths)
    }

    // NOTE: `of_view(view: &EffectiveView)` is defined in `effective.rs` as an
    // associated function on `EffectiveView` itself (to avoid a circular import).
}

// --------------------------------------------------------------------------
// Free functions (also public for callers that prefer `stamp::of(…)`)
// --------------------------------------------------------------------------

/// Stamp the full resolved map.  See [`ViewStamp::of`] for the byte encoding.
#[must_use]
pub fn of(resolved: &BTreeMap<RepoPath, FileVersion>) -> ViewStamp {
    let buf = canonical_bytes(resolved.values());
    ViewStamp(Hash::of(&buf))
}

/// Stamp only the entries whose path ∈ `paths`.  See [`ViewStamp::for_scope`].
#[must_use]
pub fn for_scope(resolved: &BTreeMap<RepoPath, FileVersion>, paths: &[RepoPath]) -> ViewStamp {
    // Collect into a sorted set so lookup is O(log n) and iteration is in path order.
    let scope: BTreeSet<&RepoPath> = paths.iter().collect();
    let filtered = resolved
        .iter()
        .filter(|(p, _)| scope.contains(p))
        .map(|(_, v)| v);
    let buf = canonical_bytes(filtered);
    ViewStamp(Hash::of(&buf))
}

// --------------------------------------------------------------------------
// Internal
// --------------------------------------------------------------------------

/// Build the canonical byte buffer over an iterator of `FileVersion`s.
///
/// The iterator **must** yield entries in path-sorted order; the caller is
/// responsible for that invariant (both `of` and `for_scope` ensure it by
/// iterating a `BTreeMap`).
fn canonical_bytes<'a>(entries: impl Iterator<Item = &'a FileVersion>) -> Vec<u8> {
    let mut buf = Vec::new();
    for v in entries {
        buf.extend_from_slice(v.path.as_str().as_bytes()); // path bytes
        buf.push(0x00); // NUL separator
        buf.extend_from_slice(v.content_hash.as_bytes()); // 32 content bytes
        buf.push(v.state as u8); // FileState discriminant
        buf.push(v.layer as u8); // LayerKind discriminant
        buf.push(0x1E); // ASCII record separator
    }
    buf
}

// --------------------------------------------------------------------------
// Tests
// --------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layer::{DurableSnapshot, EditorOverlay, OverlaySource};
    use crate::version::{FileState, LayerKind, TOMBSTONE_HASH};

    fn path(s: &str) -> RepoPath {
        RepoPath::new(s)
    }

    fn present_version(p: &str, content: &[u8], layer: LayerKind) -> FileVersion {
        FileVersion {
            path: path(p),
            content_hash: Hash::of(content),
            layer,
            layer_seq: 0,
            state: FileState::Present,
        }
    }

    fn tombstone_version(p: &str, layer: LayerKind) -> FileVersion {
        FileVersion {
            path: path(p),
            content_hash: *TOMBSTONE_HASH,
            layer,
            layer_seq: 0,
            state: FileState::Tombstone,
        }
    }

    fn map_from(entries: Vec<FileVersion>) -> BTreeMap<RepoPath, FileVersion> {
        entries.into_iter().map(|v| (v.path.clone(), v)).collect()
    }

    // -----------------------------------------------------------------------
    // of(): insertion order does not affect the stamp
    // -----------------------------------------------------------------------

    #[test]
    fn stamp_is_order_independent_for_same_logical_set() {
        // Build the same logical set via two different insertion orders (different
        // layers contribute entries so the BTreeMap sorts them by path regardless).
        let mut map1: BTreeMap<RepoPath, FileVersion> = BTreeMap::new();
        map1.insert(
            path("b.rs"),
            present_version("b.rs", b"b content", LayerKind::Worktree),
        );
        map1.insert(
            path("a.rs"),
            present_version("a.rs", b"a content", LayerKind::Durable),
        );

        let mut map2: BTreeMap<RepoPath, FileVersion> = BTreeMap::new();
        map2.insert(
            path("a.rs"),
            present_version("a.rs", b"a content", LayerKind::Durable),
        );
        map2.insert(
            path("b.rs"),
            present_version("b.rs", b"b content", LayerKind::Worktree),
        );

        assert_eq!(
            of(&map1),
            of(&map2),
            "stamps must be identical for same logical set"
        );
    }

    #[test]
    fn stamp_differs_when_content_changes() {
        let map1 = map_from(vec![present_version("a.rs", b"v1", LayerKind::Durable)]);
        let map2 = map_from(vec![present_version("a.rs", b"v2", LayerKind::Durable)]);
        assert_ne!(of(&map1), of(&map2));
    }

    #[test]
    fn stamp_differs_when_layer_changes() {
        let map1 = map_from(vec![present_version(
            "a.rs",
            b"content",
            LayerKind::Durable,
        )]);
        let map2 = map_from(vec![present_version(
            "a.rs",
            b"content",
            LayerKind::Worktree,
        )]);
        assert_ne!(of(&map1), of(&map2));
    }

    #[test]
    fn stamp_differs_when_state_changes() {
        let map1 = map_from(vec![present_version(
            "a.rs",
            b"content",
            LayerKind::Durable,
        )]);
        let mut tombstone = tombstone_version("a.rs", LayerKind::Durable);
        // Give the tombstone the same hash as the present version to isolate state.
        tombstone.content_hash = Hash::of(b"content");
        let map2 = map_from(vec![tombstone]);
        assert_ne!(of(&map1), of(&map2));
    }

    #[test]
    fn empty_map_produces_stable_stamp() {
        let empty: BTreeMap<RepoPath, FileVersion> = BTreeMap::new();
        let s1 = of(&empty);
        let s2 = of(&empty);
        assert_eq!(s1, s2);
    }

    // -----------------------------------------------------------------------
    // for_scope(): scope isolation
    // -----------------------------------------------------------------------

    #[test]
    fn for_scope_unchanged_when_out_of_scope_file_changes() {
        let va_v1 = present_version("a.rs", b"a v1", LayerKind::Durable);
        let vb_v1 = present_version("b.rs", b"b v1", LayerKind::Durable);

        let mut map1: BTreeMap<RepoPath, FileVersion> = BTreeMap::new();
        map1.insert(path("a.rs"), va_v1.clone());
        map1.insert(path("b.rs"), vb_v1);

        // Change only b.rs
        let mut map2 = map1.clone();
        map2.insert(
            path("b.rs"),
            present_version("b.rs", b"b v2", LayerKind::Durable),
        );

        let scope = vec![path("a.rs")];
        assert_eq!(
            for_scope(&map1, &scope),
            for_scope(&map2, &scope),
            "scope stamp for a.rs must be unchanged when only b.rs changes",
        );
    }

    #[test]
    fn for_scope_changes_when_scoped_file_changes() {
        let mut map1: BTreeMap<RepoPath, FileVersion> = BTreeMap::new();
        map1.insert(
            path("a.rs"),
            present_version("a.rs", b"a v1", LayerKind::Durable),
        );

        let mut map2 = map1.clone();
        map2.insert(
            path("a.rs"),
            present_version("a.rs", b"a v2", LayerKind::Durable),
        );

        let scope = vec![path("a.rs")];
        assert_ne!(
            for_scope(&map1, &scope),
            for_scope(&map2, &scope),
            "scope stamp for a.rs must change when a.rs content changes",
        );
    }

    #[test]
    fn for_scope_empty_scope_is_stable() {
        let map = map_from(vec![
            present_version("a.rs", b"content", LayerKind::Durable),
            present_version("b.rs", b"other", LayerKind::Worktree),
        ]);
        let s1 = for_scope(&map, &[]);
        let s2 = for_scope(&map, &[]);
        assert_eq!(s1, s2);
    }

    #[test]
    fn for_scope_silently_ignores_absent_paths() {
        let map = map_from(vec![present_version(
            "a.rs",
            b"content",
            LayerKind::Durable,
        )]);
        // "z.rs" is not in the map — must not panic, just be ignored.
        let scope = vec![path("a.rs"), path("z.rs")];
        let s = for_scope(&map, &scope);
        // Should equal a scope with only a.rs (z.rs ignored).
        let s_ref = for_scope(&map, &[path("a.rs")]);
        assert_eq!(s, s_ref);
    }

    // -----------------------------------------------------------------------
    // Tombstone entries are included in stamp
    // -----------------------------------------------------------------------

    #[test]
    fn tombstone_entry_is_included_in_stamp() {
        let map_present = map_from(vec![present_version("a.rs", b"content", LayerKind::Editor)]);
        let map_tomb = map_from(vec![tombstone_version("a.rs", LayerKind::Editor)]);
        assert_ne!(of(&map_present), of(&map_tomb));
    }

    // -----------------------------------------------------------------------
    // Stamps built from overlays match stamps built from equivalent maps
    // -----------------------------------------------------------------------

    #[test]
    fn overlay_stamp_matches_equivalent_map_stamp() {
        // Build via an overlay (EditorOverlay) …
        let mut ed = EditorOverlay::default();
        ed.put(path("a.rs"), Some(b"a content"));
        ed.put(path("b.rs"), Some(b"b content"));

        let overlay_map: BTreeMap<RepoPath, FileVersion> = ed
            .paths()
            .into_iter()
            .filter_map(|p| ed.get(p).map(|v| (p.clone(), v.clone())))
            .collect();

        // … and via a directly-constructed map with the same hashes.
        let direct_map = map_from(vec![
            present_version("a.rs", b"a content", LayerKind::Editor),
            present_version("b.rs", b"b content", LayerKind::Editor),
        ]);

        assert_eq!(of(&overlay_map), of(&direct_map));
    }

    // -----------------------------------------------------------------------
    // ViewStamp convenience methods mirror the free functions
    // -----------------------------------------------------------------------

    #[test]
    fn viewstamp_of_matches_free_fn() {
        let map = map_from(vec![present_version("a.rs", b"x", LayerKind::Durable)]);
        assert_eq!(ViewStamp::of(&map), of(&map));
    }

    #[test]
    fn viewstamp_for_scope_matches_free_fn() {
        let map = map_from(vec![
            present_version("a.rs", b"x", LayerKind::Durable),
            present_version("b.rs", b"y", LayerKind::Durable),
        ]);
        let scope = vec![path("a.rs")];
        assert_eq!(ViewStamp::for_scope(&map, &scope), for_scope(&map, &scope));
    }

    // -----------------------------------------------------------------------
    // DurableSnapshot integration: different layer sets, same logical set
    // -----------------------------------------------------------------------

    #[test]
    fn durable_then_worktree_same_as_durable_direct() {
        // Two files, both durable, no overlay changes.
        let base = Hash::of(b"snap");
        let files = vec![
            (path("a.rs"), Hash::of(b"a content")),
            (path("b.rs"), Hash::of(b"b content")),
        ];
        let snap = DurableSnapshot::from_files(base, files);

        let snap_map: BTreeMap<RepoPath, FileVersion> = snap
            .paths()
            .into_iter()
            .filter_map(|p| snap.get(p).map(|v| (p.clone(), v.clone())))
            .collect();

        // Directly build the same map.
        let direct_map = map_from(vec![
            present_version("a.rs", b"a content", LayerKind::Durable),
            present_version("b.rs", b"b content", LayerKind::Durable),
        ]);

        assert_eq!(of(&snap_map), of(&direct_map));
    }

    #[test]
    fn worktree_override_changes_stamp() {
        // Start with a durable-only stamp, then "override" a.rs with worktree data.
        let durable_map = map_from(vec![
            present_version("a.rs", b"a durable", LayerKind::Durable),
            present_version("b.rs", b"b content", LayerKind::Durable),
        ]);
        let s_durable = of(&durable_map);

        // Overlay: a.rs comes from worktree now.
        let mixed_map = map_from(vec![
            present_version("a.rs", b"a durable", LayerKind::Worktree), // same bytes, different layer
            present_version("b.rs", b"b content", LayerKind::Durable),
        ]);
        let s_mixed = of(&mixed_map);

        // Layer byte differs, so stamps differ.
        assert_ne!(s_durable, s_mixed);
    }
}
