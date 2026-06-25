//! Integration tests for derived edge kinds: ImplementsTrait and TestsCovers.
//!
//! Each test builds a minimal git repo, extracts it, loads the snapshot, and
//! then calls the derivation functions introduced in Task 5.

use codedb_resolve::{
    build_scopes, derive_implements_trait, derive_tests_covers, load_snapshot, resolve_edges,
    Confidence, EdgeKind, Endpoint,
};
use codedb_store::ObjectStore;
use std::process::Command;

// ---------------------------------------------------------------------------
// Git fixture helper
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

/// Build a git repo containing the provided source as `src/lib.rs`, extract
/// it, and return `(tmp, loaded, scopes)`.
fn build_single_file_repo(
    src: &[u8],
) -> (
    tempfile::TempDir,
    codedb_resolve::Loaded,
    codedb_resolve::ScopeModel,
) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).expect("create src dir");
    std::fs::write(repo.join("src/lib.rs"), src).expect("write lib.rs");

    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "t@e.com"]);
    git(&repo, &["config", "user.name", "T"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    let store_path = tmp.path().join("store");
    let (root, _) =
        codedb_extract::extract_commit(&repo, "HEAD", &store_path).expect("extract_commit");

    let os = ObjectStore::open(&store_path).expect("open store");
    let loaded = load_snapshot(&os, root).expect("load_snapshot");
    let scopes = build_scopes(&loaded);

    (tmp, loaded, scopes)
}

// ---------------------------------------------------------------------------
// ImplementsTrait tests
// ---------------------------------------------------------------------------

/// `impl Greet for S` must yield an `ImplementsTrait` edge from the impl
/// symbol (ImplTrait, name ending in "S") to the `Greet` trait symbol.
///
/// The confidence must be `Exact` when the trait resolves uniquely, or at
/// worst `Probable` if the extractor cannot disambiguate.
#[test]
fn impl_greet_for_s_yields_implements_trait() {
    let src = br#"
pub trait Greet {
    fn hi(&self) -> bool;
}

pub struct S;

impl Greet for S {
    fn hi(&self) -> bool { true }
}
"#;

    let (_tmp, loaded, scopes) = build_single_file_repo(src);

    let edges = derive_implements_trait(&loaded, &scopes);

    // Find the Greet trait symbol.
    let greet_sym = loaded
        .symbols
        .iter()
        .find(|s| s.name == "Greet" && s.kind == codedb_extract::facts::SymbolKind::Trait)
        .expect("Greet trait symbol must exist");

    // Find the ImplTrait symbol for `S`.
    let impl_sym = loaded
        .symbols
        .iter()
        .find(|s| s.kind == codedb_extract::facts::SymbolKind::ImplTrait && s.name.contains('S'))
        .expect("ImplTrait symbol for S must exist");

    // There must be an ImplementsTrait edge from impl_sym → greet_sym.
    let edge = edges.iter().find(|e| {
        e.kind == EdgeKind::ImplementsTrait
            && e.src == Endpoint::Symbol(impl_sym.id)
            && e.dst == Endpoint::Symbol(greet_sym.id)
    });

    assert!(
        edge.is_some(),
        "expected ImplementsTrait edge from impl-S → Greet; got edges: {:#?}",
        edges
    );

    // Confidence must be Exact or Probable (not lower).
    let conf = edge.unwrap().confidence;
    assert!(
        conf >= Confidence::Probable,
        "confidence must be at least Probable; got {conf:?}"
    );

    // Honesty: Probable edges must have a review_reason.
    let e = edge.unwrap();
    if e.confidence < Confidence::Exact {
        assert!(
            e.review_reason.is_some(),
            "Probable edge must carry review_reason"
        );
    }
}

// ---------------------------------------------------------------------------
// TestsCovers tests
// ---------------------------------------------------------------------------

/// A `#[test]` function that directly calls `target()` must yield a
/// `TestsCovers` edge from the test symbol to `target`.
#[test]
fn test_fn_covers_called_target() {
    let src = br#"
pub fn target() -> bool { true }

#[test]
fn covers_target() {
    let _ = target();
}
"#;

    let (_tmp, loaded, scopes) = build_single_file_repo(src);
    let base_edges = resolve_edges(&loaded, &scopes);

    // Sanity: there must be a Calls edge from covers_target → target.
    let target_sym = loaded
        .symbols
        .iter()
        .find(|s| s.name == "target" && s.kind == codedb_extract::facts::SymbolKind::Fn)
        .expect("target symbol must exist");

    let covers_sym = loaded
        .symbols
        .iter()
        .find(|s| s.name == "covers_target")
        .expect("covers_target symbol must exist");

    // Derive coverage edges.
    let cov_edges = derive_tests_covers(&loaded, &base_edges, 2);

    let edge = cov_edges.iter().find(|e| {
        e.kind == EdgeKind::TestsCovers
            && e.src == Endpoint::Symbol(covers_sym.id)
            && e.dst == Endpoint::Symbol(target_sym.id)
    });

    assert!(
        edge.is_some(),
        "expected TestsCovers edge from covers_target → target; \
         covers_target symbol: {covers_sym:?}; \
         target symbol: {target_sym:?}; \
         base Calls edges: {:#?}; \
         TestsCovers edges: {:#?}",
        base_edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Calls)
            .collect::<Vec<_>>(),
        cov_edges
    );

    // Confidence must be at least Syntactic (min along the direct Calls path).
    let conf = edge.unwrap().confidence;
    assert!(
        conf >= Confidence::Syntactic,
        "TestsCovers confidence must be >= Syntactic; got {conf:?}"
    );
}
