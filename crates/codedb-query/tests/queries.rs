//! Property tests for the six code-native queries.
//!
//! These integration tests build a real store from a temp git repo so they
//! exercise the full extract → resolve → index → query pipeline.

use codedb_extract::extract_commit;
use codedb_query::{
    index::Indexes,
    query::{callees, callers},
    result::{QueryOpts, SymbolRef},
};
use codedb_resolve::{resolve_snapshot, ResolveOpts};
use codedb_store::{read_current, ObjectStore};
use std::process::Command;

// ---------------------------------------------------------------------------
// Fixture helpers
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

/// Build the standard two-file fixture: `src/lib.rs` (pub mod net) and
/// `src/net.rs` (Client struct + connect + decode methods where connect calls
/// decode).
///
/// Returns `(TempDir, ObjectStore, root Hash, git_commit_sha)`.
fn build_fixture() -> (tempfile::TempDir, ObjectStore, codedb_store::Hash, String) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let store = tmp.path().join("store");

    std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
    std::fs::write(repo.join("src/lib.rs"), b"pub mod net;\n").expect("write lib.rs");
    // Use a free function call (`decode()`) so the resolver can attribute it to
    // a known local symbol, enabling the symmetry test to assert a concrete
    // callee rather than relying on an unresolved receiver call (`self.decode()`).
    std::fs::write(
        repo.join("src/net.rs"),
        b"pub struct Client;\n\
          impl Client {\n\
              pub fn connect(&self) -> bool { decode(); true }\n\
          }\n\
          pub fn decode() -> Vec<u8> { vec![] }\n",
    )
    .expect("write net.rs");

    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "t@e.com"]);
    git(&repo, &["config", "user.name", "T"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    // Capture the commit SHA.
    let commit_out = Command::new("git")
        .arg("-C")
        .arg(&repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .expect("git rev-parse HEAD");
    let git_commit = String::from_utf8(commit_out.stdout)
        .expect("utf8")
        .trim()
        .to_owned();

    extract_commit(&repo, "HEAD", &store).expect("extract");
    resolve_snapshot(
        &store,
        ResolveOpts {
            strict: false,
            test_depth: 2,
        },
    )
    .expect("resolve");

    let root = read_current(&store).expect("read_current");
    let os = ObjectStore::open(&store).expect("open store");
    (tmp, os, root, git_commit)
}

// ---------------------------------------------------------------------------
// Test 1: Adjacency symmetry
//
// If callees(A) lists B at confidence C, then callers(B) must list A at the
// same confidence C.  We use A=connect, B=decode.
// ---------------------------------------------------------------------------

#[test]
fn adjacency_symmetry_connect_decode() {
    let (_tmp, os, root, _commit) = build_fixture();
    let ix = Indexes::build(&os, root).expect("build indexes");
    let opts = QueryOpts::default();

    let callees_of_connect = callees(&ix, &SymbolRef::NamePath("connect".to_owned()), &opts);

    // After the range-based encloser fix, the resolver correctly attributes the
    // `decode()` call inside `connect` to the `connect` method (not the impl
    // block).  This means callees(connect) must be non-empty and must include
    // `decode`.
    assert!(
        !callees_of_connect.items.is_empty(),
        "callees(connect) must be non-empty after range-based call-graph fix; \
         got empty result — Calls edges are not being attributed to the method"
    );

    // Find decode in callees(connect).
    let decode_callee = callees_of_connect
        .items
        .iter()
        .find(|e| e.other_name_path.contains("decode"))
        .unwrap_or_else(|| {
            panic!(
                "callees(connect) must include decode; actual callees: {:?}",
                callees_of_connect
                    .items
                    .iter()
                    .map(|e| &e.other_name_path)
                    .collect::<Vec<_>>()
            )
        });

    // callers(decode) must include connect at the SAME confidence (symmetry).
    let callers_of_decode = callers(&ix, &SymbolRef::NamePath("decode".to_owned()), &opts);

    let connect_caller = callers_of_decode
        .items
        .iter()
        .find(|e| e.other_name_path.contains("connect"));

    assert!(
        connect_caller.is_some(),
        "callees(connect) contains decode but callers(decode) does not contain connect; \
         callers: {:?}",
        callers_of_decode
            .items
            .iter()
            .map(|e| &e.other_name_path)
            .collect::<Vec<_>>()
    );

    // Verify same confidence.
    let caller_edge = connect_caller.expect("found above");
    assert_eq!(
        decode_callee.confidence, caller_edge.confidence,
        "callees(connect→decode) confidence {:?} != callers(decode←connect) confidence {:?}",
        decode_callee.confidence, caller_edge.confidence
    );
}

// ---------------------------------------------------------------------------
// Test 2: Determinism
//
// Running the same query twice produces identical items and identical meta
// except for elapsed_micros.
// ---------------------------------------------------------------------------

#[test]
fn determinism_callees_returns_same_result_twice() {
    let (_tmp, os, root, _commit) = build_fixture();
    let ix = Indexes::build(&os, root).expect("build indexes");
    let opts = QueryOpts::default();

    let r1 = callees(&ix, &SymbolRef::NamePath("connect".to_owned()), &opts);
    let r2 = callees(&ix, &SymbolRef::NamePath("connect".to_owned()), &opts);

    // Items must be identical.
    assert_eq!(
        r1.items.len(),
        r2.items.len(),
        "item counts differ between two identical runs"
    );
    for (a, b) in r1.items.iter().zip(r2.items.iter()) {
        assert_eq!(a.other, b.other, "item.other differs between runs");
        assert_eq!(
            a.other_name_path, b.other_name_path,
            "item.other_name_path differs between runs"
        );
        assert_eq!(
            a.confidence, b.confidence,
            "item.confidence differs between runs"
        );
    }

    // Meta (excluding elapsed_micros) must be identical.
    assert_eq!(r1.meta.snapshot, r2.meta.snapshot, "snapshot differs");
    assert_eq!(r1.meta.git_commit, r2.meta.git_commit, "git_commit differs");
    assert_eq!(r1.meta.scope, r2.meta.scope, "scope differs");
    assert_eq!(r1.meta.truncated, r2.meta.truncated, "truncated differs");
    assert_eq!(
        r1.meta.total_before_limit, r2.meta.total_before_limit,
        "total_before_limit differs"
    );
    assert_eq!(
        r1.meta.confidence_floor, r2.meta.confidence_floor,
        "confidence_floor differs"
    );
    // elapsed_micros is intentionally NOT compared.
}

// ---------------------------------------------------------------------------
// Test 3: Metadata correctness
//
// meta.snapshot == root hex; meta.git_commit == the fixture commit SHA.
// ---------------------------------------------------------------------------

#[test]
fn metadata_snapshot_and_git_commit_match_fixture() {
    let (_tmp, os, root, git_commit) = build_fixture();
    let ix = Indexes::build(&os, root).expect("build indexes");
    let opts = QueryOpts::default();

    // Use callees as a representative query.
    let result = callees(&ix, &SymbolRef::NamePath("connect".to_owned()), &opts);

    assert_eq!(
        result.meta.snapshot,
        root.to_string(),
        "meta.snapshot must equal the root hash hex"
    );
    assert_eq!(
        result.meta.git_commit, git_commit,
        "meta.git_commit must equal the fixture commit SHA"
    );
}
