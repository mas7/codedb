//! Integration: extract a small git repo at HEAD and verify a populated,
//! deterministic snapshot.
use std::path::Path;
use std::process::Command;

use codedb_extract::extract_commit;
use codedb_store::{FactKind, Manifest, ObjectStore, Snapshot};

fn git(repo: &Path, args: &[&str]) {
    let ok = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .status()
        .expect("spawn git")
        .success();
    assert!(ok, "git {args:?} failed");
}

#[test]
fn extract_publishes_a_populated_deterministic_snapshot() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/lib.rs"), b"pub mod net;\n").unwrap();
    std::fs::write(
        repo.join("src/net.rs"),
        b"use std::time::Duration;\n\
          pub struct Client { pub timeout: Duration }\n\
          impl Client { pub fn connect(&self) -> bool { decode() } }\n\
          fn decode() -> bool { true }\n",
    )
    .unwrap();

    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "t@example.com"]);
    git(&repo, &["config", "user.name", "Test"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    let store = tmp.path().join("store");
    let (root, stats) = extract_commit(&repo, "HEAD", &store).unwrap();

    // Two .rs files; a handful of symbols; the `use` import; at least the call ref.
    assert_eq!(stats.files, 2, "files");
    assert!(stats.symbols >= 4, "symbols: {}", stats.symbols);
    assert!(stats.imports >= 1, "imports: {}", stats.imports);
    assert!(stats.refs >= 1, "refs: {}", stats.refs);

    // The published snapshot is the live root and scannable.
    let os = ObjectStore::open(&store).unwrap();
    let man = Manifest::decode(&os.get(root).unwrap()).unwrap();
    assert!(!man.fact_segments.is_empty(), "segments published");
    let snap = Snapshot::new(&os, man);
    let scanned_symbols = snap.scan_kind(FactKind::Symbol).unwrap();
    assert_eq!(
        scanned_symbols.len(),
        stats.symbols,
        "scanned symbol count matches stats"
    );

    // Re-extracting the same commit yields the SAME snapshot identity (determinism).
    let store2 = tmp.path().join("store2");
    let (root2, stats2) = extract_commit(&repo, "HEAD", &store2).unwrap();
    assert_eq!(root, root2, "deterministic snapshot identity");
    assert_eq!(stats, stats2, "deterministic fact counts");
}
