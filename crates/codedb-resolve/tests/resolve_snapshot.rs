//! Integration tests for resolve_snapshot: self-contained edge snapshot publish.

use codedb_resolve::{resolve_snapshot, Confidence, Edge, EdgeKind, ResolveOpts};
use codedb_store::{FactKind, Hash, Manifest, ObjectStore, Snapshot};
use std::process::Command;

// ---------------------------------------------------------------------------
// Git fixture helper (matches derived_edges.rs pattern)
// ---------------------------------------------------------------------------

fn git(repo: &std::path::Path, args: &[&str]) {
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .expect("git command spawned")
            .success(),
        "git {args:?} failed"
    );
}

/// Build the canonical multi-file test repo and return (TempDir, store path, Phase-02 root hash).
fn build_test_repo_with_root() -> (tempfile::TempDir, std::path::PathBuf, Hash) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).expect("create src dir");
    std::fs::write(repo.join("src/lib.rs"), b"pub mod net;\n").expect("write lib.rs");
    std::fs::write(
        repo.join("src/net.rs"),
        b"use std::time::Duration;\n\
          pub struct Client { pub timeout: Duration }\n\
          impl Client {\n\
              pub fn connect(&self) -> bool { decode() }\n\
          }\n\
          fn decode() -> bool { true }\n",
    )
    .expect("write net.rs");

    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "t@e.com"]);
    git(&repo, &["config", "user.name", "T"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    let store = tmp.path().join("store");
    let (parent_root, _) =
        codedb_extract::extract_commit(&repo, "HEAD", &store).expect("extract_commit");

    (tmp, store, parent_root)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// resolve_snapshot publishes a new root, and the new snapshot is SELF-CONTAINED:
/// it carries Phase-02 Symbol facts (carry-forward) AND contains Edge facts (new).
#[test]
fn resolve_snapshot_publishes_self_contained_snapshot() {
    let (_tmp, store, parent_root) = build_test_repo_with_root();

    let (new_root, stats) = resolve_snapshot(
        &store,
        ResolveOpts {
            strict: false,
            test_depth: 2,
        },
    )
    .expect("resolve_snapshot should succeed");

    // New root differs from Phase-02 parent root.
    assert_ne!(
        new_root, parent_root,
        "new root must differ from Phase-02 root"
    );

    // Open the new snapshot.
    let os = ObjectStore::open(&store).expect("open store");
    let man = Manifest::decode(&os.get(new_root).expect("get manifest")).expect("decode manifest");
    let snap = Snapshot::new(&os, man.clone());

    // Must contain Symbol facts (carried forward from Phase-02).
    let symbols = snap.scan_kind(FactKind::Symbol).expect("scan symbols");
    assert!(
        !symbols.is_empty(),
        "new snapshot must carry forward Phase-02 Symbol facts; got 0"
    );

    // Must contain Edge facts (the newly resolved edges).
    let edge_raws = snap.scan_kind(FactKind::Edge).expect("scan edges");
    assert!(
        !edge_raws.is_empty(),
        "new snapshot must contain Edge facts; got 0"
    );

    // stats.total >= edge count from the snapshot.
    assert!(
        stats.total >= edge_raws.len(),
        "stats.total ({}) must be >= raw edge count ({})",
        stats.total,
        edge_raws.len()
    );

    // The new snapshot chains the Phase-02 parent.
    assert_eq!(
        man.parent_manifest.as_deref(),
        Some(parent_root.to_string().as_str()),
        "new snapshot must chain the Phase-02 parent"
    );

    // Defines edges must be present.
    let has_defines = edge_raws.iter().any(|raw| {
        Edge::from_raw(raw)
            .map(|e| e.kind == EdgeKind::Defines)
            .unwrap_or(false)
    });
    assert!(has_defines, "must have at least one Defines edge");
}

/// strict=true: after filtering, no edge with confidence < Probable should remain.
#[test]
fn resolve_snapshot_strict_filters_low_confidence() {
    let (_tmp, store, _parent_root) = build_test_repo_with_root();

    let (strict_root, _stats) = resolve_snapshot(
        &store,
        ResolveOpts {
            strict: true,
            test_depth: 2,
        },
    )
    .expect("strict resolve_snapshot should succeed");

    let os = ObjectStore::open(&store).expect("open store");
    let man =
        Manifest::decode(&os.get(strict_root).expect("get manifest")).expect("decode manifest");
    let snap = Snapshot::new(&os, man);

    let edge_raws = snap.scan_kind(FactKind::Edge).expect("scan edges");

    // Every decoded edge must have confidence >= Probable.
    for raw in &edge_raws {
        let edge = Edge::from_raw(raw).expect("decode edge");
        assert!(
            edge.confidence >= Confidence::Probable,
            "strict snapshot must not contain edge with confidence {:?} (< Probable): {edge:?}",
            edge.confidence
        );
    }
}

/// summary_lines produces non-empty, sorted, deterministic output.
#[test]
fn resolve_stats_summary_lines_are_deterministic() {
    let (_tmp, store, _parent_root) = build_test_repo_with_root();

    let (_root, stats) = resolve_snapshot(
        &store,
        ResolveOpts {
            strict: false,
            test_depth: 2,
        },
    )
    .expect("resolve_snapshot");

    let lines = stats.summary_lines();
    // Must have at least a total line.
    assert!(!lines.is_empty(), "summary_lines must not be empty");

    // Check determinism: a second call on the same stats returns the same lines.
    assert_eq!(
        stats.summary_lines(),
        lines,
        "summary_lines must be deterministic"
    );

    // No empty lines in output.
    for line in &lines {
        assert!(!line.is_empty(), "no empty lines in summary");
    }
}
