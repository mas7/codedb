//! Integration tests for `codedb_overlay::view_facts`.
//!
//! Uses `build_indexes_from_files` (defined in `tests/differential.rs`) to
//! build real `Indexes` from source fixtures, then asserts the contracts of
//! [`file_owned`] and [`cross_file_incident`].

use codedb_overlay::view_facts::{cross_file_incident, file_owned};
use codedb_view::version::RepoPath;

// Pull in the shared harness from differential.rs.
// Integration tests share the same binary; other test files in the `tests/`
// directory are compiled into separate binaries, but functions declared in
// sibling files are not automatically in scope. We use a module path trick:
// Cargo compiles each file in `tests/` as a separate integration test binary.
// To share `build_indexes_from_files` without a helper crate we inline the
// helper here.

use codedb_extract::extract_commit;
use codedb_query::index::Indexes;
use codedb_resolve::{resolve_snapshot, ResolveOpts};
use codedb_store::{read_current, ObjectStore};
use std::process::Command;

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
// Test 1: cross-file fixture
//
// `src/a.rs` defines `foo`; `src/b.rs` references it; `src/c.rs` is
// unrelated.
// ---------------------------------------------------------------------------

/// file_owned("src/a.rs") contains foo's symbol but NOT any symbol from b.rs.
#[test]
fn file_owned_a_contains_foo_not_b_symbols() {
    let (_tmp, _os, ix) = build_indexes_from_files(&[
        ("src/a.rs", "pub fn foo() {}\n"),
        ("src/b.rs", "pub fn bar() { crate::a::foo(); }\n"),
        ("src/c.rs", "pub fn baz() {}\n"),
    ]);

    let owned_a = file_owned(&ix, &RepoPath::new("src/a.rs"));

    // foo must be in a.rs's owned symbols.
    let file_a_id = ix
        .path_to_file
        .get("src/a.rs")
        .copied()
        .expect("src/a.rs must be in index");
    let foo_sym = ix
        .symbols
        .values()
        .find(|s| s.name == "foo" && s.file == file_a_id)
        .expect("foo must be indexed in src/a.rs");
    assert!(
        owned_a.symbols.contains(&foo_sym.id),
        "file_owned(a.rs) must include foo's symbol id"
    );

    // b.rs symbols (bar) must NOT appear in a.rs's owned set.
    let file_b_id = ix
        .path_to_file
        .get("src/b.rs")
        .copied()
        .expect("src/b.rs must be in index");
    let b_sym_ids: Vec<_> = ix
        .symbols
        .values()
        .filter(|s| s.file == file_b_id)
        .map(|s| s.id)
        .collect();
    for b_id in &b_sym_ids {
        assert!(
            !owned_a.symbols.contains(b_id),
            "file_owned(a.rs) must NOT include any symbol from b.rs"
        );
    }
}

/// cross_file_incident("src/a.rs") includes the bar→foo cross-file edge.
#[test]
fn cross_file_incident_a_includes_cross_edge() {
    let (_tmp, _os, ix) = build_indexes_from_files(&[
        ("src/a.rs", "pub fn foo() {}\n"),
        ("src/b.rs", "pub fn bar() { crate::a::foo(); }\n"),
        ("src/c.rs", "pub fn baz() {}\n"),
    ]);

    let incident_a = cross_file_incident(&ix, &RepoPath::new("src/a.rs"));

    // There must be at least one cross-file edge.
    assert!(
        !incident_a.edges.is_empty(),
        "cross_file_incident(a.rs) must include at least one cross-file edge \
         (the bar→foo call or import)"
    );

    // None of those edges should be unrelated to a.rs: verify all returned
    // edge ids actually appear in edges_out or edges_in maps (basic sanity).
    let all_edge_ids: std::collections::HashSet<_> = ix
        .edges_out
        .values()
        .flat_map(|v| v.iter().map(|e| e.edge_id))
        .chain(
            ix.edges_in
                .values()
                .flat_map(|v| v.iter().map(|e| e.edge_id)),
        )
        .collect();
    for eid in &incident_a.edges {
        assert!(
            all_edge_ids.contains(eid),
            "cross_file_incident returned unknown edge id {eid:?}"
        );
    }
}

/// cross_file_incident("src/a.rs") must NOT include edges purely internal to
/// c.rs (unrelated file).
#[test]
fn cross_file_incident_a_excludes_c_internal_edges() {
    let (_tmp, _os, ix) = build_indexes_from_files(&[
        ("src/a.rs", "pub fn foo() {}\n"),
        ("src/b.rs", "pub fn bar() { crate::a::foo(); }\n"),
        ("src/c.rs", "pub fn baz() { qux(); } pub fn qux() {}\n"),
    ]);

    let incident_a = cross_file_incident(&ix, &RepoPath::new("src/a.rs"));

    // Collect edge ids that are purely internal to c.rs.
    let file_c_id = ix
        .path_to_file
        .get("src/c.rs")
        .copied()
        .expect("src/c.rs must be in index");
    let c_sym_hashes: std::collections::HashSet<_> = ix
        .symbols
        .values()
        .filter(|s| s.file == file_c_id)
        .map(|s| s.id)
        .chain([file_c_id])
        .collect();

    // Find any edge entirely internal to c.rs.
    for (src_hash, edge_refs) in &ix.edges_out {
        if !c_sym_hashes.contains(src_hash) {
            continue;
        }
        for er in edge_refs {
            let dst_in_c = match &er.other {
                codedb_resolve::Endpoint::Symbol(h)
                | codedb_resolve::Endpoint::File(h)
                | codedb_resolve::Endpoint::RefOccurrence(h) => c_sym_hashes.contains(h),
                _ => false,
            };
            if dst_in_c {
                assert!(
                    !incident_a.edges.contains(&er.edge_id),
                    "cross_file_incident(a.rs) must NOT include c.rs-internal edge {:?}",
                    er.edge_id
                );
            }
        }
    }
}

/// cross_file_incident("src/a.rs"): external_refs includes b.rs ref-occurrences
/// whose text matches "foo" (a name defined by a.rs).
#[test]
fn cross_file_incident_a_external_refs_contain_foo_refs_from_b() {
    let (_tmp, _os, ix) = build_indexes_from_files(&[
        ("src/a.rs", "pub fn foo() {}\n"),
        ("src/b.rs", "pub fn bar() { crate::a::foo(); }\n"),
        ("src/c.rs", "pub fn baz() {}\n"),
    ]);

    let incident_a = cross_file_incident(&ix, &RepoPath::new("src/a.rs"));

    // All ref-occurrences in b.rs whose text == "foo".
    let file_b_id = ix
        .path_to_file
        .get("src/b.rs")
        .copied()
        .expect("src/b.rs must be in index");
    let foo_refs_in_b: Vec<_> = ix
        .refs
        .iter()
        .filter(|r| r.file == file_b_id && r.text == "foo")
        .collect();

    // If the extractor emitted any "foo" refs in b.rs, they must all appear
    // in the incident external_refs.
    for r in &foo_refs_in_b {
        assert!(
            incident_a.external_refs.contains(&r.id),
            "cross_file_incident(a.rs).external_refs must include b.rs ref {:?} (text=foo)",
            r.id
        );
    }
}

// ---------------------------------------------------------------------------
// Test 2: leaf file with no cross-file involvement
// ---------------------------------------------------------------------------

/// A file with only intra-file definitions has an empty incident set.
#[test]
fn leaf_file_has_empty_cross_file_incident() {
    let (_tmp, _os, ix) = build_indexes_from_files(&[
        // Only one file: no cross-file edges possible.
        (
            "src/lib.rs",
            "pub fn alpha() {} pub fn beta() { alpha(); }\n",
        ),
    ]);

    let incident = cross_file_incident(&ix, &RepoPath::new("src/lib.rs"));

    assert!(
        incident.edges.is_empty(),
        "single-file repo must have no cross-file edges; got {:?}",
        incident.edges
    );
    assert!(
        incident.external_refs.is_empty(),
        "single-file repo must have no external refs; got {:?}",
        incident.external_refs
    );
}

/// file_owned on a nonexistent path returns default (empty) without panicking.
#[test]
fn file_owned_nonexistent_path_returns_empty() {
    let (_tmp, _os, ix) = build_indexes_from_files(&[("src/lib.rs", "pub fn x() {}\n")]);

    let owned = file_owned(&ix, &RepoPath::new("src/does_not_exist.rs"));
    assert!(owned.symbols.is_empty());
    assert!(owned.ranges.is_empty());
    assert!(owned.imports.is_empty());
    assert!(owned.refs.is_empty());
    assert!(owned.intra_edges.is_empty());
}

/// cross_file_incident on a nonexistent path returns default without panicking.
#[test]
fn cross_file_incident_nonexistent_path_returns_empty() {
    let (_tmp, _os, ix) = build_indexes_from_files(&[("src/lib.rs", "pub fn x() {}\n")]);

    let incident = cross_file_incident(&ix, &RepoPath::new("src/ghost.rs"));
    assert!(incident.edges.is_empty());
    assert!(incident.external_refs.is_empty());
}
