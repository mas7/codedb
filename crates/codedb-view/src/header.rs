//! Result-view header: snapshot identity, scoped stamp, and per-file provenance.
//!
//! A [`ResultViewHeader`] is an optional metadata envelope attached to query or
//! context results.  It lets callers verify which snapshot was queried, which
//! files were actually touched, and from which overlay layers those files came.
//!
//! # Backward compatibility
//!
//! `ResultViewHeader` is always carried in an `Option<ResultViewHeader>` with
//! `#[serde(default, skip_serializing_if = "Option::is_none")]` on the
//! containing field.  When the field is `None` (the default for all existing
//! callers), the JSON output is **identical** to pre-header output — the key is
//! simply absent.

use crate::{
    effective::EffectiveView,
    layer::SnapshotId,
    stamp::ViewStamp,
    version::{LayerKind, RepoPath},
};
use codedb_store::Hash;

// ---------------------------------------------------------------------------
// ResultViewHeader
// ---------------------------------------------------------------------------

/// Metadata describing the view that was active when a result was produced.
///
/// Attach this to query/context envelopes via an `Option<ResultViewHeader>`
/// field decorated with `#[serde(default, skip_serializing_if = "Option::is_none")]`
/// so existing JSON output is unchanged when no view is in play.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ResultViewHeader {
    /// The durable snapshot this view was built on top of.
    pub base_snapshot: SnapshotId,
    /// A deterministic stamp over exactly the files in `inputs` (the touched scope).
    pub scoped_stamp: ViewStamp,
    /// The distinct overlay layers that contributed at least one file in `inputs`,
    /// sorted by [`LayerKind`] discriminant (Durable < Worktree < Editor).
    pub layers_in_play: Vec<LayerKind>,
    /// One entry per touched path present in the view: `(path, content_hash, layer)`.
    ///
    /// Sorted by path, deduplicated (each path appears at most once).
    pub inputs: Vec<(RepoPath, Hash, LayerKind)>,
}

// ---------------------------------------------------------------------------
// header_for
// ---------------------------------------------------------------------------

/// Build a [`ResultViewHeader`] for the given `view` and the set of `touched` paths.
///
/// - `inputs` = every path in `touched` that is also present in `view.resolved`,
///   as `(path, content_hash, layer)`, **sorted by path**, **deduplicated**.
/// - `scoped_stamp` = [`ViewStamp::for_scope`] over `view.resolved` and `touched`.
/// - `layers_in_play` = distinct [`LayerKind`]s among `inputs`, sorted.
/// - `base_snapshot` = `view.base_snapshot`.
///
/// Paths in `touched` that are absent from the view are silently ignored.
#[must_use]
pub fn header_for(view: &EffectiveView, touched: &[RepoPath]) -> ResultViewHeader {
    // Collect (path, content_hash, layer) for every touched path in the view,
    // sorted by path (BTreeMap iteration is already in key order).
    let mut inputs: Vec<(RepoPath, Hash, LayerKind)> = {
        // Deduplicate `touched` by collecting into a BTreeSet so that the
        // iteration below is in path order and each path appears once.
        use std::collections::BTreeSet;
        let touched_set: BTreeSet<&RepoPath> = touched.iter().collect();
        view.resolved
            .iter()
            .filter(|(p, _)| touched_set.contains(p))
            .map(|(p, fv)| (p.clone(), fv.content_hash, fv.layer))
            .collect()
    };
    // Ensure path-sorted order (BTreeMap already guarantees this, but be explicit).
    inputs.sort_by(|a, b| a.0.cmp(&b.0));

    // Distinct layers, sorted.
    let mut layers_in_play: Vec<LayerKind> = {
        use std::collections::BTreeSet;
        let set: BTreeSet<LayerKind> = inputs.iter().map(|(_, _, l)| *l).collect();
        set.into_iter().collect()
    };
    layers_in_play.sort();

    let scoped_stamp = ViewStamp::for_scope(&view.resolved, touched);

    ResultViewHeader {
        base_snapshot: view.base_snapshot,
        scoped_stamp,
        layers_in_play,
        inputs,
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
        stamp,
    };

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    fn p(s: &str) -> RepoPath {
        RepoPath::new(s)
    }

    fn all_durable_view(files: Vec<(&str, &[u8])>) -> EffectiveView {
        let base = codedb_store::Hash::of(b"test-base");
        let durable = DurableSnapshot::from_files(
            base,
            files
                .iter()
                .map(|(path, content)| (p(path), codedb_store::Hash::of(content)))
                .collect::<Vec<_>>(),
        );
        resolve(
            &durable,
            &WorktreeOverlay::default(),
            &EditorOverlay::default(),
        )
    }

    // -----------------------------------------------------------------------
    // header_for: basic correctness on all-Durable view
    // -----------------------------------------------------------------------

    #[test]
    fn all_durable_view_layers_in_play_is_durable_only() {
        let view = all_durable_view(vec![("a.rs", b"a"), ("b.rs", b"b")]);
        let header = header_for(&view, &[p("a.rs"), p("b.rs")]);
        assert_eq!(header.layers_in_play, vec![LayerKind::Durable]);
    }

    #[test]
    fn inputs_sorted_by_path_and_contain_correct_hashes() {
        let view = all_durable_view(vec![("b.rs", b"beta"), ("a.rs", b"alpha")]);
        let header = header_for(&view, &[p("a.rs"), p("b.rs")]);

        // inputs must be sorted by path.
        assert_eq!(header.inputs[0].0, p("a.rs"));
        assert_eq!(header.inputs[1].0, p("b.rs"));

        // hashes must match the declared content.
        assert_eq!(header.inputs[0].1, codedb_store::Hash::of(b"alpha"));
        assert_eq!(header.inputs[1].1, codedb_store::Hash::of(b"beta"));

        // layers must all be Durable.
        assert!(header
            .inputs
            .iter()
            .all(|(_, _, l)| *l == LayerKind::Durable));
    }

    #[test]
    fn scoped_stamp_equals_viewstamp_for_scope() {
        let view = all_durable_view(vec![("a.rs", b"alpha"), ("b.rs", b"beta")]);
        let touched = [p("a.rs"), p("b.rs")];
        let header = header_for(&view, &touched);
        let expected = stamp::for_scope(&view.resolved, &touched);
        assert_eq!(header.scoped_stamp, expected);
    }

    #[test]
    fn base_snapshot_matches_view_base_snapshot() {
        let view = all_durable_view(vec![("a.rs", b"x")]);
        let header = header_for(&view, &[p("a.rs")]);
        assert_eq!(header.base_snapshot, view.base_snapshot);
    }

    #[test]
    fn absent_touched_paths_are_silently_ignored() {
        let view = all_durable_view(vec![("a.rs", b"a")]);
        // "z.rs" is not in the view — should be silently ignored.
        let header = header_for(&view, &[p("a.rs"), p("z.rs")]);
        assert_eq!(header.inputs.len(), 1);
        assert_eq!(header.inputs[0].0, p("a.rs"));
    }

    #[test]
    fn empty_touched_produces_empty_inputs_and_layers() {
        let view = all_durable_view(vec![("a.rs", b"a")]);
        let header = header_for(&view, &[]);
        assert!(header.inputs.is_empty());
        assert!(header.layers_in_play.is_empty());
    }

    #[test]
    fn mixed_layer_view_layers_in_play_sorted() {
        let base = codedb_store::Hash::of(b"base");
        let durable =
            DurableSnapshot::from_files(base, vec![(p("a.rs"), codedb_store::Hash::of(b"a"))]);
        let mut wt = WorktreeOverlay::default();
        wt.put(p("b.rs"), Some(b"b"));
        let mut ed = EditorOverlay::default();
        ed.put(p("c.rs"), Some(b"c"));

        let view = resolve(&durable, &wt, &ed);
        let header = header_for(&view, &[p("a.rs"), p("b.rs"), p("c.rs")]);

        // All three layers must appear, in sorted order.
        assert_eq!(
            header.layers_in_play,
            vec![LayerKind::Durable, LayerKind::Worktree, LayerKind::Editor]
        );
    }

    #[test]
    fn inputs_deduplicated_when_touched_has_duplicate_paths() {
        let view = all_durable_view(vec![("a.rs", b"alpha")]);
        // Duplicate in `touched` — inputs must have exactly one entry for a.rs.
        let header = header_for(&view, &[p("a.rs"), p("a.rs")]);
        assert_eq!(
            header.inputs.len(),
            1,
            "duplicate touched paths must produce one input entry"
        );
    }

    // -----------------------------------------------------------------------
    // Serialization: ResultViewHeader round-trips through JSON
    // -----------------------------------------------------------------------

    #[test]
    fn result_view_header_round_trips_json() {
        let view = all_durable_view(vec![("a.rs", b"alpha"), ("b.rs", b"beta")]);
        let header = header_for(&view, &[p("a.rs"), p("b.rs")]);
        let json = serde_json::to_string(&header).expect("serialize header");
        let back: ResultViewHeader = serde_json::from_str(&json).expect("deserialize header");
        assert_eq!(header, back);
    }
}
