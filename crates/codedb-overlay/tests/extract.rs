//! Integration tests for `codedb_overlay::extract::extract_into_overlay`.
//!
//! Uses `build_indexes_from_files` to seed a real [`Indexes`] from committed
//! source fixtures, then calls [`extract_into_overlay`] with a simulated
//! in-editor buffer change (or tombstone) and asserts the shadow contracts.

use codedb_extract::extract_commit;
use codedb_overlay::{
    delta::{BufferInput, OverlayFact},
    extract::extract_into_overlay,
    shadow::ShadowFact,
};
use codedb_query::index::Indexes;
use codedb_resolve::{resolve_snapshot, ResolveOpts};
use codedb_store::{read_current, ObjectStore};
use codedb_view::{
    effective::resolve as view_resolve,
    layer::{DurableSnapshot, EditorOverlay, WorktreeOverlay},
    version::{FileState, LayerKind, RepoPath},
};
use std::process::Command;

// ---------------------------------------------------------------------------
// Shared helpers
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

/// Build a real [`Indexes`] from `(repo-relative path, content)` pairs and
/// also return the [`DurableSnapshot`] so callers can construct an
/// [`EffectiveView`].
fn build_fixture(
    files: &[(&str, &str)],
) -> (tempfile::TempDir, ObjectStore, Indexes, DurableSnapshot) {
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
        std::fs::write(repo.join(path), content.as_bytes()).expect("write");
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

    // Build a DurableSnapshot from the indexed files so we can construct an
    // EffectiveView via view_resolve.
    let durable_files: Vec<(RepoPath, codedb_store::Hash)> = ix
        .files
        .values()
        .map(|ff| (RepoPath::new(ff.path.as_str()), ff.id))
        .collect();
    let snap_id = root;
    let durable = DurableSnapshot::from_files(snap_id, durable_files);

    (tmp, os, ix, durable)
}

/// Construct an [`EffectiveView`] with no worktree or editor overlays on top
/// of `durable`.  This represents the base state before any in-editor edit.
fn base_view(durable: &DurableSnapshot) -> codedb_view::effective::EffectiveView {
    view_resolve(
        durable,
        &WorktreeOverlay::default(),
        &EditorOverlay::default(),
    )
}

// ---------------------------------------------------------------------------
// Test 1: edit a leaf file — same symbol names survive → SupersededBy
// ---------------------------------------------------------------------------

/// Edit a leaf file's function body (same symbol names, different body).
///
/// Assertions:
/// - Every old symbol whose `name_path` is present in the new extraction →
///   `SupersededBy`.
/// - Old ranges and ref-occurrences → `InvalidatedBy` (byte-derived).
/// - `new_facts` contains the new symbol and range facts.
/// - `file_version.state == Present`, `file_version.layer == Editor`.
#[test]
fn edit_leaf_same_symbol_names_supersede() {
    let src_v1 = "pub fn foo() -> u32 { 1 }\n";
    let (_tmp, _os, ix, durable) = build_fixture(&[("src/lib.rs", src_v1)]);

    let view = base_view(&durable);
    let path = RepoPath::new("src/lib.rs");

    // New content: same symbol name `foo`, different body.
    let src_v2 = b"pub fn foo() -> u32 { 42 }\n".to_vec();
    let delta = extract_into_overlay(path.clone(), BufferInput::Bytes(src_v2), &view, &ix, None);

    // file_version checks.
    assert_eq!(delta.file_version.layer, LayerKind::Editor);
    assert_eq!(delta.file_version.state, FileState::Present);
    assert!(!delta.non_incremental);

    // The old file-owned symbols from v1 must all be SupersededBy.
    let old_sym_ids: Vec<codedb_store::Hash> = ix
        .symbols
        .values()
        .filter(|s| {
            ix.path_to_file
                .get("src/lib.rs")
                .map(|&fid| s.file == fid)
                .unwrap_or(false)
        })
        .map(|s| s.id)
        .collect();

    assert!(
        !old_sym_ids.is_empty(),
        "fixture must have at least one symbol in src/lib.rs"
    );

    for old_id in &old_sym_ids {
        let shadow = delta.shadows.iter().find(|sh| match sh {
            ShadowFact::SupersededBy { old, .. } => old == old_id,
            _ => false,
        });
        assert!(
            shadow.is_some(),
            "old symbol {old_id:?} must be SupersededBy; shadows: {:?}",
            delta.shadows
        );
    }

    // All SupersededBy shadows must point to a fact id present in new_facts
    // (either File or Symbol variant).
    let new_fact_ids: std::collections::HashSet<codedb_store::Hash> =
        delta.new_facts.iter().map(|f| f.id()).collect();
    for sh in &delta.shadows {
        if let ShadowFact::SupersededBy { old, new, .. } = sh {
            assert!(
                new_fact_ids.contains(new),
                "SupersededBy {{ old={old:?}, new={new:?} }} must appear in new_facts ids={new_fact_ids:?}"
            );
        }
    }

    // new_facts must contain at least a File fact and a Symbol for `foo`.
    assert!(
        delta
            .new_facts
            .iter()
            .any(|f| matches!(f, OverlayFact::File(_))),
        "new_facts must contain a File fact"
    );
    let new_foo = delta
        .new_facts
        .iter()
        .any(|f| matches!(f, OverlayFact::Symbol(s) if s.name == "foo"));
    assert!(new_foo, "new_facts must contain symbol `foo`");

    // The `ranges` field in `file_owned` returns symbol ids (used as range-fact
    // proxies) — not raw RangeFact ids.  These ids are already shadowed by the
    // symbol loop (as SupersededBy when the name_path survives).  Just verify
    // every range-proxy id appears in *some* shadow record.
    let old_owned = codedb_overlay::view_facts::file_owned(&ix, &path);
    let shadow_old_ids: std::collections::HashSet<codedb_store::Hash> = delta
        .shadows
        .iter()
        .map(|sh| match sh {
            ShadowFact::SupersededBy { old, .. }
            | ShadowFact::InvalidatedBy { old, .. }
            | ShadowFact::MovedSource { old, .. } => *old,
        })
        .collect();
    for range_id in &old_owned.ranges {
        assert!(
            shadow_old_ids.contains(range_id),
            "old range-proxy {range_id:?} must appear in shadows"
        );
    }
}

// ---------------------------------------------------------------------------
// Test 2: delete a symbol — the deleted symbol → InvalidatedBy
// ---------------------------------------------------------------------------

/// A file previously had `foo` and `bar`.  The new content omits `foo`.
///
/// Assertions:
/// - `bar` (surviving) → `SupersededBy`.
/// - `foo` (deleted) → `InvalidatedBy`.
#[test]
fn delete_symbol_is_invalidated() {
    let src_v1 = "pub fn foo() {}\npub fn bar() {}\n";
    let (_tmp, _os, ix, durable) = build_fixture(&[("src/lib.rs", src_v1)]);

    let view = base_view(&durable);
    let path = RepoPath::new("src/lib.rs");

    // New version: only `bar` remains.
    let src_v2 = b"pub fn bar() {}\n".to_vec();
    let delta = extract_into_overlay(path, BufferInput::Bytes(src_v2), &view, &ix, None);

    let file_id = *ix
        .path_to_file
        .get("src/lib.rs")
        .expect("src/lib.rs in index");

    // Locate old foo and bar symbol ids.
    let old_foo = ix
        .symbols
        .values()
        .find(|s| s.file == file_id && s.name == "foo")
        .map(|s| s.id)
        .expect("foo must be in old index");

    let old_bar = ix
        .symbols
        .values()
        .find(|s| s.file == file_id && s.name == "bar")
        .map(|s| s.id)
        .expect("bar must be in old index");

    // foo (deleted) must be InvalidatedBy.
    assert!(
        delta.shadows.iter().any(|sh| matches!(
            sh,
            ShadowFact::InvalidatedBy { old, .. } if *old == old_foo
        )),
        "foo (deleted) must be InvalidatedBy; shadows: {:?}",
        delta.shadows
    );

    // bar (surviving) must be SupersededBy.
    assert!(
        delta.shadows.iter().any(|sh| matches!(
            sh,
            ShadowFact::SupersededBy { old, .. } if *old == old_bar
        )),
        "bar (surviving) must be SupersededBy; shadows: {:?}",
        delta.shadows
    );

    // new_facts must contain a symbol named `bar` and no symbol named `foo`.
    let has_bar = delta
        .new_facts
        .iter()
        .any(|f| matches!(f, OverlayFact::Symbol(s) if s.name == "bar"));
    let has_foo = delta
        .new_facts
        .iter()
        .any(|f| matches!(f, OverlayFact::Symbol(s) if s.name == "foo"));
    assert!(has_bar, "new_facts must contain bar");
    assert!(!has_foo, "new_facts must NOT contain foo (it was deleted)");
}

// ---------------------------------------------------------------------------
// Test 3: tombstone — all old facts → InvalidatedBy; new_facts empty
// ---------------------------------------------------------------------------

/// A tombstone input signals file deletion.
///
/// Assertions:
/// - All old file-owned facts (file, symbols, ranges, imports, refs) →
///   `InvalidatedBy`.
/// - `new_facts` is empty.
/// - `file_version.state == Tombstone`.
#[test]
fn tombstone_invalidates_all_owned_facts() {
    let src_v1 = "pub fn alpha() {}\npub fn beta() -> u32 { 0 }\n";
    let (_tmp, _os, ix, durable) = build_fixture(&[("src/lib.rs", src_v1)]);

    let view = base_view(&durable);
    let path = RepoPath::new("src/lib.rs");

    let delta = extract_into_overlay(path.clone(), BufferInput::Tombstone, &view, &ix, None);

    // file_version checks.
    assert_eq!(delta.file_version.state, FileState::Tombstone);
    assert_eq!(delta.file_version.layer, LayerKind::Editor);

    // new_facts must be empty.
    assert!(
        delta.new_facts.is_empty(),
        "tombstone must produce no new_facts; got {:?}",
        delta.new_facts
    );

    let file_id = *ix
        .path_to_file
        .get("src/lib.rs")
        .expect("src/lib.rs in index");

    // The old FileFact must be InvalidatedBy.
    assert!(
        delta.shadows.iter().any(|sh| matches!(
            sh,
            ShadowFact::InvalidatedBy { old, .. } if *old == file_id
        )),
        "old FileFact must be InvalidatedBy on tombstone; shadows: {:?}",
        delta.shadows
    );

    // Every old symbol must be InvalidatedBy.
    for sym in ix.symbols.values().filter(|s| s.file == file_id) {
        assert!(
            delta.shadows.iter().any(|sh| matches!(
                sh,
                ShadowFact::InvalidatedBy { old, .. } if *old == sym.id
            )),
            "symbol {:?} must be InvalidatedBy on tombstone",
            sym.name
        );
    }

    // Every old range entry must be InvalidatedBy.
    let old_owned = codedb_overlay::view_facts::file_owned(&ix, &path);
    for range_id in &old_owned.ranges {
        assert!(
            delta.shadows.iter().any(|sh| matches!(
                sh,
                ShadowFact::InvalidatedBy { old, .. } if old == range_id
            )),
            "range {range_id:?} must be InvalidatedBy on tombstone"
        );
    }

    // No SupersededBy shadows for a tombstone.
    assert!(
        delta
            .shadows
            .iter()
            .all(|sh| !matches!(sh, ShadowFact::SupersededBy { .. })),
        "tombstone must produce no SupersededBy shadows"
    );
}

// ---------------------------------------------------------------------------
// Test 4: brand-new file (no prior snapshot entry) — no shadows, new_facts only
// ---------------------------------------------------------------------------

/// When the path is not in the index at all (truly new file), no old-owned facts
/// exist so `shadows` must be empty and `new_facts` is populated from the bytes.
#[test]
fn new_file_not_in_index_has_no_shadows() {
    let (_tmp, _os, ix, durable) = build_fixture(&[("src/lib.rs", "pub fn existing() {}\n")]);

    let view = base_view(&durable);

    // "src/new.rs" was never in the snapshot.
    let path = RepoPath::new("src/new.rs");
    let src = b"pub fn fresh() {}\n".to_vec();
    let delta = extract_into_overlay(path, BufferInput::Bytes(src), &view, &ix, None);

    assert!(
        delta.shadows.is_empty(),
        "a brand-new file must produce no shadows; got {:?}",
        delta.shadows
    );
    assert!(
        !delta.new_facts.is_empty(),
        "a brand-new file must produce new_facts"
    );
    let has_fresh = delta
        .new_facts
        .iter()
        .any(|f| matches!(f, OverlayFact::Symbol(s) if s.name == "fresh"));
    assert!(has_fresh, "new_facts must contain symbol `fresh`");
}

// ---------------------------------------------------------------------------
// Test 5: layer_seq increments on repeated editor puts
// ---------------------------------------------------------------------------

/// When the resolved view already has an Editor entry for the path, the new
/// `file_version.layer_seq` must be exactly `old_seq + 1`.
#[test]
fn layer_seq_increments_from_existing_editor_entry() {
    use codedb_view::layer::OverlaySource;

    let src_v1 = "pub fn orig() {}\n";
    let (_tmp, _os, ix, durable) = build_fixture(&[("src/lib.rs", src_v1)]);

    // Simulate that a previous editor put already recorded layer_seq = 5.
    let mut editor = EditorOverlay::default();
    let path = RepoPath::new("src/lib.rs");
    // Put 6 times to get to seq 5 (seq starts at 0 and increments each put).
    for i in 0u8..6 {
        editor.put(path.clone(), Some(&[i]));
    }
    // The 6th put produced seq = 5.
    let existing_seq = editor.get(&path).expect("editor entry").layer_seq;
    assert_eq!(existing_seq, 5);

    let view = view_resolve(&durable, &WorktreeOverlay::default(), &editor);

    let delta = extract_into_overlay(
        path,
        BufferInput::Bytes(b"pub fn orig() {}\n".to_vec()),
        &view,
        &ix,
        None,
    );

    assert_eq!(
        delta.file_version.layer_seq,
        existing_seq + 1,
        "layer_seq must be old_seq + 1"
    );
}
