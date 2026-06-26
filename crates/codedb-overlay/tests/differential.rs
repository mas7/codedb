//! Differential harness for codedb-overlay.
//!
//! Provides `build_indexes_from_files` — a substrate helper that builds a real
//! [`Indexes`] from a set of `(path, content)` pairs via the full
//! extract → resolve → Indexes pipeline.  Later differential tests reuse this.

use codedb_extract::extract_commit;
use codedb_query::index::Indexes;
use codedb_resolve::{resolve_snapshot, ResolveOpts};
use codedb_store::{read_current, ObjectStore};
use std::process::Command;

// ---------------------------------------------------------------------------
// Helper: git wrapper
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

// ---------------------------------------------------------------------------
// build_indexes_from_files
//
// API (briefed for later tasks):
//   - `files`: slice of `(&str path, &str content)` pairs written into `src/`
//   - Initialises a temp git repo, writes the files, commits, calls
//     `extract_commit(repo, "HEAD", store)`, `resolve_snapshot(store, opts)`,
//     `read_current(store)`, `ObjectStore::open(store)`, `Indexes::build(&os, root)`.
//   - Returns `(TempDir, ObjectStore, Indexes)` — caller keeps `TempDir` alive.
// ---------------------------------------------------------------------------

/// Build a real [`Indexes`] from a set of `(repo-relative path, content)` pairs.
///
/// The files are written under a fresh temp dir, extracted, resolved, and
/// indexed using the same pipeline as the existing query integration tests.
pub fn build_indexes_from_files(
    files: &[(&str, &str)],
) -> (tempfile::TempDir, ObjectStore, Indexes) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let store = tmp.path().join("store");

    // Create parent directories for all files.
    for (path, _) in files {
        let full = repo.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
    }

    // Write each file.
    for (path, content) in files {
        std::fs::write(repo.join(path), content.as_bytes()).expect("write file");
    }

    // Initialise and commit.
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "t@e.com"]);
    git(&repo, &["config", "user.name", "T"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    // Extract → resolve.
    extract_commit(&repo, "HEAD", &store).expect("extract_commit");
    resolve_snapshot(
        &store,
        ResolveOpts {
            strict: false,
            test_depth: 2,
        },
    )
    .expect("resolve_snapshot");

    // Build Indexes.
    let root = read_current(&store).expect("read_current");
    let os = ObjectStore::open(&store).expect("ObjectStore::open");
    let ix = Indexes::build(&os, root).expect("Indexes::build");

    (tmp, os, ix)
}

// ---------------------------------------------------------------------------
// Smoke test: build_indexes_from_files produces a non-empty Indexes
// ---------------------------------------------------------------------------

#[test]
fn build_indexes_from_files_smoke_has_symbols() {
    let (_tmp, _os, ix) = build_indexes_from_files(&[
        ("src/lib.rs", "pub mod net;\n"),
        (
            "src/net.rs",
            "pub struct Client;\nimpl Client {\n    pub fn connect(&self) -> bool { decode(); true }\n}\npub fn decode() -> Vec<u8> { vec![] }\n",
        ),
    ]);

    // The symbol index must contain at least the two leaf symbols: connect + decode.
    let sym_count = ix.symbols.len();
    assert!(
        sym_count >= 2,
        "expected at least 2 symbols (connect + decode), got {sym_count}"
    );

    // At least one symbol must be named "connect".
    let has_connect = ix
        .symbols
        .values()
        .any(|s| s.name == "connect");
    assert!(has_connect, "symbol index must contain 'connect'");
}
