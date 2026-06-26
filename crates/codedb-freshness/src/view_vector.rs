//! Builders for [`VersionVector`] and [`ViewVector`] from live overlay data.
//!
//! [`fact_vector_of`] builds the version vector that represents all inputs
//! used to derive a single fact from a [`FileVersion`].
//!
//! [`view_vector_for`] builds the [`ViewVector`] that represents what the
//! current [`EffectiveView`] exposes for a set of file inputs, plus tool
//! version coords.
//!
//! [`VersionVector`]: crate::vector::VersionVector
//! [`ViewVector`]: crate::classify::ViewVector
//! [`EffectiveView`]: codedb_view::effective::EffectiveView

use std::collections::{BTreeMap, BTreeSet};

use codedb_store::Hash;
use codedb_view::{
    effective::EffectiveView,
    version::{FileState, FileVersion, RepoPath},
};

use crate::{
    classify::ViewVector,
    vector::{InputId, VersionCoord, VersionVector},
};

// ---------------------------------------------------------------------------
// fact_vector_of
// ---------------------------------------------------------------------------

/// Build the [`VersionVector`] for a single derived fact.
///
/// The vector records:
/// - `File(path)` → `Content(content_hash)` from the [`FileVersion`].
/// - `Extractor` → `extractor` tool coord.
/// - `Resolver` → `resolver` tool coord.
/// - For each `upstream` hash: `UpstreamFact(h)` → `Content(h)`.
pub fn fact_vector_of(
    file_version: &FileVersion,
    upstreams: &[Hash],
    extractor: VersionCoord,
    resolver: VersionCoord,
) -> VersionVector {
    let mut vv = VersionVector::empty()
        .with(
            InputId::File(file_version.path.clone()),
            VersionCoord::Content(file_version.content_hash),
        )
        .with(InputId::Extractor, extractor)
        .with(InputId::Resolver, resolver);

    for &upstream in upstreams {
        vv = vv.with(InputId::UpstreamFact(upstream), VersionCoord::Content(upstream));
    }

    vv
}

// ---------------------------------------------------------------------------
// view_vector_for
// ---------------------------------------------------------------------------

/// Build the [`ViewVector`] for a set of paths from an [`EffectiveView`].
///
/// For each path in `file_inputs`:
/// - If the view has a `Present` entry for it → `coords[File(path)] = Content(hash)`.
/// - If the view has a `Tombstone` entry OR the path is absent → `tombstoned.insert(File(path))`.
///
/// The `Extractor` and `Resolver` tool coords are always added to `coords`.
pub fn view_vector_for(
    view: &EffectiveView,
    file_inputs: &[RepoPath],
    extractor: VersionCoord,
    resolver: VersionCoord,
) -> ViewVector {
    let mut coords: BTreeMap<InputId, VersionCoord> = BTreeMap::new();
    let mut tombstoned: BTreeSet<InputId> = BTreeSet::new();

    for path in file_inputs {
        let id = InputId::File(path.clone());
        match view.resolved.get(path) {
            Some(fv) if fv.state == FileState::Present => {
                coords.insert(id, VersionCoord::Content(fv.content_hash));
            }
            // Tombstone entry or absent → treat as deleted
            _ => {
                tombstoned.insert(id);
            }
        }
    }

    coords.insert(InputId::Extractor, extractor);
    coords.insert(InputId::Resolver, resolver);

    ViewVector { coords, tombstoned }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_store::Hash;
    use codedb_view::{
        layer::{DurableSnapshot, EditorOverlay, OverlaySource, WorktreeOverlay},
        version::{FileState, FileVersion, LayerKind, RepoPath},
    };

    fn h(b: &[u8]) -> Hash {
        Hash::of(b)
    }

    fn tool_coord(s: &str) -> VersionCoord {
        VersionCoord::Tool {
            semver: s.into(),
            commit: "abc".into(),
        }
    }

    fn make_view(files: &[(&str, &[u8])]) -> EffectiveView {
        let base = h(b"snap");
        let file_list: Vec<(RepoPath, Hash)> = files
            .iter()
            .map(|(p, c)| (RepoPath::new(*p), h(c)))
            .collect();
        let durable = DurableSnapshot::from_files(base, file_list);
        codedb_view::effective::resolve(&durable, &WorktreeOverlay::default(), &EditorOverlay::default())
    }

    // -----------------------------------------------------------------------
    // fact_vector_of: structure
    // -----------------------------------------------------------------------

    fn make_file_version(path: &str, content: &[u8]) -> FileVersion {
        FileVersion {
            path: RepoPath::new(path),
            content_hash: h(content),
            layer: LayerKind::Durable,
            layer_seq: 1,
            state: FileState::Present,
        }
    }

    #[test]
    fn fact_vector_contains_file_extractor_resolver() {
        let fv = make_file_version("src/lib.rs", b"content");
        let ext = tool_coord("1.0.0");
        let res = tool_coord("2.0.0");

        let vv = fact_vector_of(&fv, &[], ext.clone(), res.clone());

        let expected_hash = h(b"content");
        assert_eq!(
            vv.entries.get(&InputId::File(fv.path.clone())),
            Some(&VersionCoord::Content(expected_hash)),
            "File coord must be Content(content_hash)"
        );
        assert_eq!(vv.entries.get(&InputId::Extractor), Some(&ext));
        assert_eq!(vv.entries.get(&InputId::Resolver), Some(&res));
        assert_eq!(vv.entries.len(), 3, "no extra entries without upstreams");
    }

    #[test]
    fn fact_vector_upstreams_added() {
        let fv = make_file_version("src/lib.rs", b"content");
        let upstream = h(b"up1");
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");

        let vv = fact_vector_of(&fv, &[upstream], ext, res);

        assert!(
            vv.entries.contains_key(&InputId::UpstreamFact(upstream)),
            "upstream hash must appear as UpstreamFact id"
        );
        assert_eq!(
            vv.entries.get(&InputId::UpstreamFact(upstream)),
            Some(&VersionCoord::Content(upstream))
        );
        assert_eq!(vv.entries.len(), 4);
    }

    // -----------------------------------------------------------------------
    // view_vector_for: present files go to coords
    // -----------------------------------------------------------------------

    #[test]
    fn view_vector_present_file_goes_to_coords() {
        let view = make_view(&[("src/lib.rs", b"pub fn foo() {}")]);
        let path = RepoPath::new("src/lib.rs");
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");

        let vv = view_vector_for(&view, &[path.clone()], ext.clone(), res.clone());

        let expected_hash = h(b"pub fn foo() {}");
        assert_eq!(
            vv.coords.get(&InputId::File(path.clone())),
            Some(&VersionCoord::Content(expected_hash)),
            "present file must appear in coords as Content(hash)"
        );
        assert!(!vv.tombstoned.contains(&InputId::File(path)));
        assert_eq!(vv.coords.get(&InputId::Extractor), Some(&ext));
        assert_eq!(vv.coords.get(&InputId::Resolver), Some(&res));
    }

    // -----------------------------------------------------------------------
    // view_vector_for: absent path treated as tombstoned
    // -----------------------------------------------------------------------

    #[test]
    fn view_vector_absent_path_is_tombstoned() {
        let view = make_view(&[]); // empty view
        let path = RepoPath::new("src/missing.rs");
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");

        let vv = view_vector_for(&view, &[path.clone()], ext, res);

        assert!(
            vv.tombstoned.contains(&InputId::File(path.clone())),
            "absent path must be in tombstoned"
        );
        assert!(!vv.coords.contains_key(&InputId::File(path)));
    }

    // -----------------------------------------------------------------------
    // view_vector_for: tombstone entry treated as tombstoned
    // -----------------------------------------------------------------------

    #[test]
    fn view_vector_tombstone_entry_is_tombstoned() {
        // Build a view with a tombstone for "src/lib.rs" via WorktreeOverlay.
        let durable = DurableSnapshot::from_files(
            h(b"snap"),
            vec![(RepoPath::new("src/lib.rs"), h(b"old content"))],
        );
        let mut worktree = WorktreeOverlay::default();
        worktree.put(RepoPath::new("src/lib.rs"), None); // None = tombstone
        let view = codedb_view::effective::resolve(
            &durable,
            &worktree,
            &EditorOverlay::default(),
        );

        let path = RepoPath::new("src/lib.rs");
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");

        let vv = view_vector_for(&view, &[path.clone()], ext, res);

        assert!(
            vv.tombstoned.contains(&InputId::File(path.clone())),
            "tombstoned view entry must be in tombstoned set"
        );
        assert!(!vv.coords.contains_key(&InputId::File(path)));
    }
}
