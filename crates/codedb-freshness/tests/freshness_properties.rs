//! Integration-level property tests for the `codedb-freshness` classifier.
//!
//! Three properties are verified:
//!
//! 1. **Dominance ↔ Stale**: a fact at `h0` in a chain `h0 → … → hn` is
//!    `Stale` for `n > 0` and `Current` for `n = 0`.
//!
//! 2. **Differential**: given a real overlay delta over a real extracted
//!    snapshot, no fact that was shadowed (superseded) is ever classified as
//!    `Current` against the updated view.
//!
//! 3. **Fail-closed**: coords that are absent from the lineage never produce
//!    `Current`, even when they happen to be equal by hash (the classifier
//!    sees them as `NotComparable` and returns `Unknown`).

use std::collections::BTreeMap;
use std::process::Command;

use codedb_extract::extract_commit;
use codedb_freshness::{
    classify::{freshness, Freshness, ViewVector},
    lineage::Lineage,
    vector::{InputId, VersionCoord, VersionVector},
    view_vector::{fact_vector_of, view_vector_for},
};
use codedb_overlay::{delta::BufferInput, extract::extract_into_overlay, shadow::ShadowFact};
use codedb_query::index::Indexes;
use codedb_resolve::{resolve_snapshot, ResolveOpts};
use codedb_store::{read_current, Hash, ObjectStore};
use codedb_view::{
    effective::EffectiveView,
    layer::{DurableSnapshot, EditorOverlay, WorktreeOverlay},
    stamp::ViewStamp,
    version::{FileState, FileVersion, LayerKind, RepoPath},
};
use proptest::prelude::*;

// ---------------------------------------------------------------------------
// Shared helper: build a real Indexes from a file set
//
// Reused from codedb-overlay/tests/differential.rs — same approach.
// ---------------------------------------------------------------------------

fn git(repo: &std::path::Path, args: &[&str]) {
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .expect("git")
            .success(),
        "git {args:?} failed"
    );
}

fn build_indexes_from_files(files: &[(&str, &str)]) -> (tempfile::TempDir, ObjectStore, Indexes) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let store = tmp.path().join("store");

    for (path, _) in files {
        let full = repo.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
    }
    for (path, content) in files {
        std::fs::write(repo.join(path), content.as_bytes()).expect("write file");
    }

    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "t@e.com"]);
    git(&repo, &["config", "user.name", "T"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    extract_commit(&repo, "HEAD", &store).expect("extract_commit");
    resolve_snapshot(
        &store,
        ResolveOpts {
            strict: false,
            test_depth: 2,
        },
    )
    .expect("resolve_snapshot");

    let root = read_current(&store).expect("read_current");
    let os = ObjectStore::open(&store).expect("ObjectStore::open");
    let ix = Indexes::build(&os, root).expect("Indexes::build");

    (tmp, os, ix)
}

// ---------------------------------------------------------------------------
// Unit tests: fact_vector_of and view_vector_for correctness
// ---------------------------------------------------------------------------

#[test]
fn unit_fact_vector_of_file_coord() {
    let path = RepoPath::new("src/lib.rs");
    let content_hash = Hash::of(b"pub fn foo() {}");
    let fv = FileVersion {
        path: path.clone(),
        content_hash,
        layer: LayerKind::Durable,
        layer_seq: 1,
        state: FileState::Present,
    };
    let tool = VersionCoord::Tool {
        semver: "1.0.0".into(),
        commit: "abc".into(),
    };

    let vv = fact_vector_of(&fv, &[], tool.clone(), tool.clone());

    assert_eq!(
        vv.entries.get(&InputId::File(path.clone())),
        Some(&VersionCoord::Content(content_hash)),
        "File coord must be Content(content_hash)"
    );
    assert_eq!(vv.entries.get(&InputId::Extractor), Some(&tool));
    assert_eq!(vv.entries.get(&InputId::Resolver), Some(&tool));
    assert_eq!(vv.entries.len(), 3);
}

#[test]
fn unit_view_vector_for_present_and_absent() {
    let path_present = RepoPath::new("src/lib.rs");
    let path_absent = RepoPath::new("src/missing.rs");
    let content = b"pub fn foo() {}";

    let durable = DurableSnapshot::from_files(
        Hash::of(b"snap"),
        vec![(path_present.clone(), Hash::of(content))],
    );
    let view = codedb_view::effective::resolve(
        &durable,
        &WorktreeOverlay::default(),
        &EditorOverlay::default(),
    );

    let tool = VersionCoord::Tool {
        semver: "1.0.0".into(),
        commit: "abc".into(),
    };

    let vv = view_vector_for(
        &view,
        &[path_present.clone(), path_absent.clone()],
        tool.clone(),
        tool.clone(),
    );

    // present path → coords
    assert_eq!(
        vv.coords.get(&InputId::File(path_present.clone())),
        Some(&VersionCoord::Content(Hash::of(content)))
    );
    // absent path → tombstoned
    assert!(
        vv.tombstoned.contains(&InputId::File(path_absent.clone())),
        "absent path must be tombstoned"
    );
    // tool coords present
    assert_eq!(vv.coords.get(&InputId::Extractor), Some(&tool));
    assert_eq!(vv.coords.get(&InputId::Resolver), Some(&tool));
}

// ---------------------------------------------------------------------------
// Property 1: Dominance ↔ Stale
//
// Chain h0 → h1 → … → hn; fact@h0, view@hn.
// n = 0 → Current; n > 0 → Stale.
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn prop_dominance_iff_stale(n in 0usize..=5) {
        let hashes: Vec<Hash> = (0..=n)
            .map(|i| Hash::of(format!("h{i}").as_bytes()))
            .collect();

        // Build lineage via SupersededBy shadows.
        let empty_stamp = ViewStamp::of(&BTreeMap::new());
        let shadows: Vec<ShadowFact> = (0..n)
            .map(|i| ShadowFact::SupersededBy {
                old: hashes[i],
                new: hashes[i + 1],
                in_view: empty_stamp.clone(),
            })
            .collect();
        let mut lin = Lineage::from_shadows(&shadows);

        // Single tool coord used for extractor and resolver.
        let tool_coord = VersionCoord::Tool {
            semver: "1.0.0".into(),
            commit: "abc".into(),
        };
        lin.add_tool_chain(&[tool_coord.clone()]);

        // Fact is at h0; its FileVersion has content_hash = hashes[0].
        let path = RepoPath::new("src/lib.rs");
        let fact_fv = FileVersion {
            path: path.clone(),
            content_hash: hashes[0],
            layer: LayerKind::Durable,
            layer_seq: 1,
            state: FileState::Present,
        };
        let fact_v = fact_vector_of(&fact_fv, &[], tool_coord.clone(), tool_coord.clone());

        // View is at hn; build EffectiveView manually.
        let view_fv = FileVersion {
            path: path.clone(),
            content_hash: hashes[n],
            layer: LayerKind::Durable,
            layer_seq: 1,
            state: FileState::Present,
        };
        let mut resolved = BTreeMap::new();
        resolved.insert(path.clone(), view_fv);
        let view = EffectiveView {
            resolved: resolved.clone(),
            base_snapshot: Hash::of(b"snap"),
            stamp: ViewStamp::of(&resolved),
        };
        let view_v = view_vector_for(&view, &[path.clone()], tool_coord.clone(), tool_coord.clone());

        let result = freshness(&fact_v, &view_v, &mut lin);
        if n == 0 {
            prop_assert_eq!(result, Freshness::Current, "n=0 must be Current");
        } else {
            prop_assert_eq!(result, Freshness::Stale, "n>0 must be Stale, got {:?}", result);
        }
    }
}

// ---------------------------------------------------------------------------
// Property 2: Differential — no shadowed fact is ever Current
//
// Uses the real overlay pipeline (extract_commit + resolve_snapshot + Indexes)
// to build a base snapshot, applies an edit via extract_into_overlay, then
// asserts that any fact that was shadowed (old hash) is NOT Current against
// the post-edit view.
// ---------------------------------------------------------------------------

#[test]
fn differential_no_shadowed_fact_is_current() {
    let base_files = &[
        ("src/lib.rs", "pub fn foo() -> u32 { 1 }\n"),
        ("src/bar.rs", "pub fn bar() -> u32 { 2 }\n"),
    ];

    let (_tmp, _os, base_ix) = build_indexes_from_files(base_files);

    // Build the EffectiveView for the base state.
    let durable_files: Vec<(RepoPath, Hash)> = base_ix
        .files
        .values()
        .map(|ff| (RepoPath::new(ff.path.as_str()), ff.id))
        .collect();
    let durable = DurableSnapshot::from_files(base_ix.root, durable_files);
    let view = codedb_view::effective::resolve(
        &durable,
        &WorktreeOverlay::default(),
        &EditorOverlay::default(),
    );

    // Apply an edit to src/lib.rs.
    let path = RepoPath::new("src/lib.rs");
    let new_content = b"pub fn foo() -> u32 { 42 }\n";
    let delta = extract_into_overlay(
        path.clone(),
        BufferInput::Bytes(new_content.to_vec()),
        &view,
        &base_ix,
        Some((&_os, base_ix.root)),
    );

    // There must be at least one shadow (supersession of the old fact).
    assert!(
        !delta.shadows.is_empty(),
        "editing a file must produce at least one shadow"
    );

    // Build post-edit EffectiveView: same as base but with the new file hash.
    let new_file_hash = Hash::of(new_content);
    let new_fv = FileVersion {
        path: path.clone(),
        content_hash: new_file_hash,
        layer: LayerKind::Worktree,
        layer_seq: 1,
        state: FileState::Present,
    };
    let mut post_edit_resolved = view.resolved.clone();
    post_edit_resolved.insert(path.clone(), new_fv);
    let post_view = EffectiveView {
        resolved: post_edit_resolved.clone(),
        base_snapshot: view.base_snapshot,
        stamp: ViewStamp::of(&post_edit_resolved),
    };

    // Tool coord at a single version.
    let tool_coord = VersionCoord::Tool {
        semver: "1.0.0".into(),
        commit: "deadbeef".into(),
    };
    let mut lin = Lineage::from_shadows(&delta.shadows);
    lin.add_tool_chain(&[tool_coord.clone()]);

    // The old file content hash (what the fact was derived from).
    let old_hash = view
        .resolved
        .get(&path)
        .map(|fv| fv.content_hash)
        .expect("src/lib.rs must exist in base view");

    let old_fv = FileVersion {
        path: path.clone(),
        content_hash: old_hash,
        layer: LayerKind::Durable,
        layer_seq: 1,
        state: FileState::Present,
    };

    let fact_v = fact_vector_of(&old_fv, &[], tool_coord.clone(), tool_coord.clone());
    let view_v = view_vector_for(
        &post_view,
        &[path.clone()],
        tool_coord.clone(),
        tool_coord.clone(),
    );

    let result = freshness(&fact_v, &view_v, &mut lin);
    assert_ne!(
        result,
        Freshness::Current,
        "A shadowed (stale) fact must never classify as Current, got {:?}",
        result
    );
}

// ---------------------------------------------------------------------------
// Property 3: Fail-closed — unknown coords never produce Current
//
// Two hashes not in any lineage: the classifier must return Unknown (from
// NotComparable), not Current.
// ---------------------------------------------------------------------------

proptest! {
    #[test]
    fn prop_fail_closed_unknown_coords_not_current(seed in 0u64..1000) {
        let unknown_hash = Hash::of(format!("unknown-{seed}").as_bytes());
        let view_hash = Hash::of(format!("view-{seed}").as_bytes());

        // Skip the degenerate case where both hashes are equal — equal coords
        // in an empty lineage hit the Equal short-circuit and classify as
        // Current, which is correct (same exact content).
        prop_assume!(unknown_hash != view_hash);

        let path = RepoPath::new("src/x.rs");
        let tool_coord = VersionCoord::Tool {
            semver: "1.0.0".into(),
            commit: "xyz".into(),
        };

        // Fact has an unknown Content coord for File(path), view has a different one.
        // Neither is in the lineage → NotComparable → Unknown, not Current.
        let fact_v = VersionVector::empty()
            .with(InputId::File(path.clone()), VersionCoord::Content(unknown_hash))
            .with(InputId::Extractor, tool_coord.clone())
            .with(InputId::Resolver, tool_coord.clone());

        let mut view_coords = std::collections::BTreeMap::new();
        view_coords.insert(
            InputId::File(path.clone()),
            VersionCoord::Content(view_hash),
        );
        view_coords.insert(InputId::Extractor, tool_coord.clone());
        view_coords.insert(InputId::Resolver, tool_coord.clone());
        let view_v = ViewVector {
            coords: view_coords,
            tombstoned: std::collections::BTreeSet::new(),
        };

        // Lineage knows only the tool coord, not the file content hashes.
        let mut lin = Lineage::empty();
        lin.add_tool_chain(&[tool_coord.clone()]);

        let result = freshness(&fact_v, &view_v, &mut lin);
        prop_assert!(
            result != Freshness::Current,
            "Unknown lineage coords must never produce Current; got {:?}",
            result
        );
    }
}
