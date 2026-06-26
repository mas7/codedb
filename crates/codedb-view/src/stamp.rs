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
    /// The encoding is length-prefixed: entry count (`u64` LE) followed by
    /// per-entry `path_len` (`u64` LE), path bytes, 32-byte BLAKE3 hash,
    /// `state` byte, and `layer` byte.  No separator bytes are used — the
    /// length prefix makes the framing self-describing and collision-free.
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
///
/// # Encoding (length-prefixed, unambiguous)
///
/// ```text
/// entry_count  : u64 LE                  (8 bytes)
/// for each entry (in sorted path order):
///   path_len   : u64 LE                  (8 bytes)
///   path_bytes : [u8; path_len]          (variable)
///   hash_bytes : [u8; 32]               (fixed — BLAKE3)
///   state      : u8                      (FileState discriminant)
///   layer      : u8                      (LayerKind discriminant)
/// ```
///
/// No separator bytes are used.  The length prefix for each path makes the
/// framing self-describing: a `RepoPath` containing `0x00` or `0x1E` cannot
/// forge a different map's record.
fn canonical_bytes<'a>(entries: impl Iterator<Item = &'a FileVersion>) -> Vec<u8> {
    // Collect first so we can write the entry count up front.
    let entries: Vec<&FileVersion> = entries.collect();
    let count = entries.len() as u64;

    // Pre-size: 8 (count) + per-entry: 8 (path_len) + path + 32 (hash) + 2 (state+layer)
    let mut buf = Vec::with_capacity(8 + entries.len() * (8 + 32 + 2));

    buf.extend_from_slice(&count.to_le_bytes());

    for v in entries {
        let path_bytes = v.path.as_str().as_bytes();
        let path_len = path_bytes.len() as u64;
        buf.extend_from_slice(&path_len.to_le_bytes()); // length prefix (8 bytes)
        buf.extend_from_slice(path_bytes); // path bytes (variable)
        buf.extend_from_slice(v.content_hash.as_bytes()); // 32 content bytes (fixed)
        buf.push(v.state as u8); // FileState discriminant
        buf.push(v.layer as u8); // LayerKind discriminant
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
    use proptest::prelude::*;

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
    // C1: length-prefixed encoding — no separator forgery collision
    // -----------------------------------------------------------------------

    /// Reproduce the exact collision described in the opus review:
    ///
    /// Old encoding (separator-based):
    ///   1-entry map  { path = "f\0<H1-bytes><state><layer>\x1eg", hash = H2 }
    ///   2-entry map  { "f" → H1, "g" → H2 }
    /// Both produce the same raw byte stream under the old scheme.
    ///
    /// With length-prefixed encoding the two maps must produce DIFFERENT stamps.
    #[test]
    fn collision_single_entry_forged_path_vs_two_entry_map() {
        // H1 = Hash::of(b"content-f"), H2 = Hash::of(b"content-g")
        let h1 = Hash::of(b"content-f");
        let h2 = Hash::of(b"content-g");

        // The forged path: "f" + NUL + H1-bytes (32) + state(0=Present) + layer(0=Durable) + RS
        let mut forged_path_bytes: Vec<u8> = b"f".to_vec();
        forged_path_bytes.push(0x00);
        forged_path_bytes.extend_from_slice(h1.as_bytes());
        forged_path_bytes.push(FileState::Present as u8);
        forged_path_bytes.push(LayerKind::Durable as u8);
        forged_path_bytes.push(0x1E);
        forged_path_bytes.extend_from_slice(b"g");
        let forged_path = String::from_utf8_lossy(&forged_path_bytes).to_string();

        // 1-entry map: { forged_path → H2 }
        let one_entry = map_from(vec![FileVersion {
            path: RepoPath::raw(forged_path.clone()),
            content_hash: h2,
            layer: LayerKind::Durable,
            layer_seq: 0,
            state: FileState::Present,
        }]);

        // 2-entry map: { "f" → H1, "g" → H2 }
        let two_entries = map_from(vec![
            FileVersion {
                path: path("f"),
                content_hash: h1,
                layer: LayerKind::Durable,
                layer_seq: 0,
                state: FileState::Present,
            },
            FileVersion {
                path: path("g"),
                content_hash: h2,
                layer: LayerKind::Durable,
                layer_seq: 0,
                state: FileState::Present,
            },
        ]);

        assert_ne!(
            of(&one_entry),
            of(&two_entries),
            "length-prefixed encoding must prevent the separator-forgery collision"
        );
    }

    proptest! {
        /// Fuzz paths containing 0x00 and 0x1E bytes; distinct logical maps must
        /// always yield distinct stamps.
        #[test]
        fn prop_paths_with_separator_bytes_do_not_collide(
            // Two different path strings that may contain separator bytes.
            path_a in "[a-z\x00\x1ef]{1,16}",
            path_b in "[a-z\x00\x1ef]{1,16}",
            tag_a in 0u8..=3u8,
            tag_b in 0u8..=3u8,
        ) {
            // Only test the interesting case: two distinct single-entry maps.
            // If paths are equal AND tags are equal the maps are logically identical —
            // the stamps SHOULD match.  Otherwise they must differ.
            let map_a = map_from(vec![FileVersion {
                path: RepoPath::raw(path_a.clone()),
                content_hash: Hash::of(&[tag_a]),
                layer: LayerKind::Durable,
                layer_seq: 0,
                state: FileState::Present,
            }]);
            let map_b = map_from(vec![FileVersion {
                path: RepoPath::raw(path_b.clone()),
                content_hash: Hash::of(&[tag_b]),
                layer: LayerKind::Durable,
                layer_seq: 0,
                state: FileState::Present,
            }]);

            let logically_equal = path_a == path_b && tag_a == tag_b;
            if logically_equal {
                prop_assert_eq!(of(&map_a), of(&map_b), "identical maps must stamp equally");
            } else {
                prop_assert_ne!(of(&map_a), of(&map_b), "distinct maps must stamp differently");
            }
        }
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
