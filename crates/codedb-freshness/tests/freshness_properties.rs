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
//!
//! 4. **Cross-file differential** (closes the zero-false-negative gate): a
//!    cross-file edge fact built with the old single-file `fact_vector_of`
//!    produces a false `Current` when the *other* file is edited, while the
//!    new `fact_vector_of_edge` correctly returns `Stale`.
//!
//! 5. **Tool-version staleness**: a fact built at extractor `v0.26.0`, viewed
//!    with extractor `v0.27.0` in a lineage that knows the `v0.26 → v0.27`
//!    chain, returns `Stale`; the same coords with no chain give `Unknown`.

use std::collections::BTreeMap;
use std::process::Command;

use codedb_extract::extract_commit;
use codedb_freshness::{
    classify::{freshness, Freshness, ViewVector},
    lineage::Lineage,
    vector::{InputId, VersionCoord, VersionVector},
    view_vector::{fact_vector_of, fact_vector_of_edge, file_inputs_of, view_vector_for},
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
        lin.add_tool_chain(std::slice::from_ref(&tool_coord));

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
        let view_v = view_vector_for(&view, std::slice::from_ref(&path), tool_coord.clone(), tool_coord.clone());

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
    lin.add_tool_chain(std::slice::from_ref(&tool_coord));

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
        std::slice::from_ref(&path),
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
        lin.add_tool_chain(std::slice::from_ref(&tool_coord));

        let result = freshness(&fact_v, &view_v, &mut lin);
        prop_assert!(
            result != Freshness::Current,
            "Unknown lineage coords must never produce Current; got {:?}",
            result
        );
    }
}

// ---------------------------------------------------------------------------
// Property 4: Cross-file differential — the zero-false-negative gate
//
// Fixture: src/a.rs defines `target`; src/b.rs calls it.
// An edge fact depends on BOTH files.
//
// With the OLD single-file builder (`fact_vector_of`), editing src/b.rs is
// invisible when the fact is keyed only on src/a.rs — the classifier returns
// Current (false positive).
//
// With the NEW `fact_vector_of_edge`, both files are keyed, so editing
// src/b.rs changes the view coord for File(src/b.rs) → Stale (correct).
// ---------------------------------------------------------------------------

#[test]
fn cross_file_edge_old_builder_false_current_new_builder_stale() {
    // Initial content: a.rs defines `target`, b.rs calls it.
    let a_content_old = b"pub fn target() {}";
    let b_content_old = b"use crate::a::target; fn caller() { target(); }";

    let path_a = RepoPath::new("src/a.rs");
    let path_b = RepoPath::new("src/b.rs");

    let a_hash_old = Hash::of(a_content_old);
    let b_hash_old = Hash::of(b_content_old);

    let a_fv_old = FileVersion {
        path: path_a.clone(),
        content_hash: a_hash_old,
        layer: LayerKind::Durable,
        layer_seq: 1,
        state: FileState::Present,
    };
    let b_fv_old = FileVersion {
        path: path_b.clone(),
        content_hash: b_hash_old,
        layer: LayerKind::Durable,
        layer_seq: 1,
        state: FileState::Present,
    };

    // Tool coord used for extractor and resolver (same version, no upgrade).
    let tool = VersionCoord::Tool {
        semver: "1.0.0".into(),
        commit: "deadbeef".into(),
    };

    // Build a minimal lineage: just record b_hash_old → b_hash_new so the
    // classifier knows the progression.
    let b_content_new = b"use crate::a::target; fn caller() { target(); /* v2 */ }";
    let b_hash_new = Hash::of(b_content_new);

    let shadow = codedb_overlay::shadow::ShadowFact::SupersededBy {
        old: b_hash_old,
        new: b_hash_new,
        in_view: codedb_view::stamp::ViewStamp::of(&BTreeMap::new()),
    };
    let mut lin = Lineage::from_shadows(&[shadow]);
    lin.add_tool_chain(std::slice::from_ref(&tool));

    // Post-edit view: a.rs unchanged, b.rs has new content.
    let b_fv_new = FileVersion {
        path: path_b.clone(),
        content_hash: b_hash_new,
        layer: LayerKind::Worktree,
        layer_seq: 2,
        state: FileState::Present,
    };
    let mut resolved = BTreeMap::new();
    resolved.insert(path_a.clone(), a_fv_old.clone());
    resolved.insert(path_b.clone(), b_fv_new);
    let post_view = EffectiveView {
        resolved: resolved.clone(),
        base_snapshot: Hash::of(b"snap"),
        stamp: codedb_view::stamp::ViewStamp::of(&resolved),
    };

    // -----------------------------------------------------------------------
    // Part A: OLD builder — demonstrates the false-Current hole.
    //
    // The edge fact is keyed only on src/a.rs (the defining side).  Editing
    // src/b.rs changes File(src/b.rs) in the view, but the fact vector has no
    // File(src/b.rs) entry — the classifier sees no mismatched coord and
    // returns Current (stale fact, but reported as fresh).
    // -----------------------------------------------------------------------
    {
        // Build fact vector the old (broken) way: only a.rs keyed.
        let fact_v_old_way = fact_vector_of(&a_fv_old, &[], tool.clone(), tool.clone());

        // View vector must cover all File(_) keys in the fact — only a.rs here.
        // (Using file_inputs_of to be explicit about what the old builder exposes.)
        let paths = file_inputs_of(&[&fact_v_old_way]);
        let view_v = view_vector_for(&post_view, &paths, tool.clone(), tool.clone());

        let result = freshness(&fact_v_old_way, &view_v, &mut lin);
        assert_eq!(
            result,
            Freshness::Current,
            "OLD builder: editing b.rs is invisible when fact only keys a.rs — \
             must demonstrate the false-Current hole (expected Current, got {:?})",
            result
        );
    }

    // -----------------------------------------------------------------------
    // Part B: NEW builder — fact_vector_of_edge — correctly catches the edit.
    //
    // Both src/a.rs and src/b.rs are keyed.  Editing src/b.rs changes
    // File(src/b.rs) in the view; the lineage knows b_hash_old → b_hash_new
    // so the classifier returns Stale (correct).
    // -----------------------------------------------------------------------
    {
        let fact_v_edge = fact_vector_of_edge(
            &[a_fv_old.clone(), b_fv_old.clone()],
            &[],
            tool.clone(),
            tool.clone(),
        );

        // Derive paths from the fact vector — covers both a.rs and b.rs.
        let paths = file_inputs_of(&[&fact_v_edge]);
        let view_v = view_vector_for(&post_view, &paths, tool.clone(), tool.clone());

        let result = freshness(&fact_v_edge, &view_v, &mut lin);
        assert_eq!(
            result,
            Freshness::Stale,
            "NEW builder (fact_vector_of_edge): editing b.rs must be detected as Stale \
             (cross-file zero-false-negative gate), got {:?}",
            result
        );
    }
}

// ---------------------------------------------------------------------------
// Property 5: Tool-version staleness
//
// A fact built at Extractor = v0.26.0, viewed with Extractor = v0.27.0, in a
// lineage that has a v0.26 → v0.27 chain → Stale.
// The same pair with NO tool chain → NotComparable → Unknown (never Current).
// ---------------------------------------------------------------------------

#[test]
fn tool_version_upgrade_yields_stale_then_unknown() {
    let v0_26 = VersionCoord::Tool {
        semver: "0.26.0".into(),
        commit: "aaa111".into(),
    };
    let v0_27 = VersionCoord::Tool {
        semver: "0.27.0".into(),
        commit: "bbb222".into(),
    };

    let path = RepoPath::new("src/lib.rs");
    let content_hash = Hash::of(b"fn foo() {}");

    // Shared file coord (unchanged across the tool upgrade).
    let file_fv = FileVersion {
        path: path.clone(),
        content_hash,
        layer: LayerKind::Durable,
        layer_seq: 1,
        state: FileState::Present,
    };

    // Fact was built with extractor v0.26.0.
    let fact_v = fact_vector_of(&file_fv, &[], v0_26.clone(), v0_26.clone());

    // View presents the same file content but extractor v0.27.0.
    let mut view_coords = BTreeMap::new();
    view_coords.insert(
        InputId::File(path.clone()),
        VersionCoord::Content(content_hash),
    );
    view_coords.insert(InputId::Extractor, v0_27.clone());
    view_coords.insert(InputId::Resolver, v0_27.clone());
    let view_v = ViewVector {
        coords: view_coords,
        tombstoned: std::collections::BTreeSet::new(),
    };

    // -----------------------------------------------------------------------
    // Part A: lineage knows v0.26 → v0.27 → Stale.
    // -----------------------------------------------------------------------
    {
        let mut lin = Lineage::empty();
        lin.add_tool_chain(&[v0_26.clone(), v0_27.clone()]);

        let result = freshness(&fact_v, &view_v, &mut lin);
        assert_eq!(
            result,
            Freshness::Stale,
            "Tool upgrade v0.26→v0.27 with known chain must yield Stale, got {:?}",
            result
        );
    }

    // -----------------------------------------------------------------------
    // Part B: no tool chain → NotComparable → Unknown (never Current).
    // -----------------------------------------------------------------------
    {
        let mut lin = Lineage::empty();
        // Neither v0_26 nor v0_27 is registered → NotComparable.

        let result = freshness(&fact_v, &view_v, &mut lin);
        assert_eq!(
            result,
            Freshness::Unknown,
            "Tool upgrade with NO chain must yield Unknown (not Current), got {:?}",
            result
        );
    }
}
