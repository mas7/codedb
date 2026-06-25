//! Ladder-rung golden tests, invariant properties, and honesty checks.
//!
//! ## What is tested
//!
//! 1. **Exact rung** — structural edges (Defines, ModuleContains, ImplementsTrait)
//!    and uniquely resolved local calls/imports are `Confidence::Exact`.
//! 2. **Textual rung** — external/std targets arrive at `Confidence::Textual` and
//!    are excluded from strict snapshots.
//! 3. **Unknown rung** — `macro_invocation` refs resolve to `Endpoint::Opaque`
//!    at `Confidence::Unknown`.
//! 4. **Syntactic rung** — skipped (see LIMITATIONS.md: the v1 resolver cannot
//!    deterministically produce >1 candidates for the same module-qualified path
//!    in valid Rust source; the only multi-candidate path requires two symbols
//!    with the exact same `name_path`, which valid Rust forbids).
//! 5. **Monotonicity property** — `TestsCovers` confidence ≤ every constituent hop.
//! 6. **Endpoints-exist property** — every `Symbol`/`File`/`RefOccurrence` endpoint
//!    references a `Loc` that exists in the loaded snapshot.
//! 7. **Honesty property** — no edge whose destination is `Endpoint::Opaque` carries
//!    `Confidence::Exact`.

use codedb_resolve::{
    build_scopes, derive_implements_trait, derive_tests_covers, load_snapshot, resolve_edges,
    Confidence, EdgeKind, Endpoint,
};
use codedb_store::ObjectStore;
use std::process::Command;

// ---------------------------------------------------------------------------
// Shared fixture helper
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

/// Build a git repo with `src/lib.rs` containing `src`, extract it, and return
/// `(tmp, loaded, scopes)`.
fn single_file_repo(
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

    let store = tmp.path().join("store");
    let (root, _) = codedb_extract::extract_commit(&repo, "HEAD", &store).expect("extract_commit");

    let os = ObjectStore::open(&store).expect("open store");
    let loaded = load_snapshot(&os, root).expect("load_snapshot");
    let scopes = build_scopes(&loaded);

    (tmp, loaded, scopes)
}

// ---------------------------------------------------------------------------
// 1. Exact rung
// ---------------------------------------------------------------------------

/// A free-fn call within an impl block resolves to `Calls @ Exact`.
///
/// The extractor only records `enclosing_symbol` for call sites inside a
/// scope-pushing container (impl blocks, mod items, etc.).  A bare top-level
/// `fn` does NOT push a scope frame, so calls inside it produce a
/// `References @ Exact` edge but no `Calls` edge.  The impl-method case is
/// the canonical path that produces `Calls @ Exact`.
///
/// `decode()` is called from `connect()` inside `impl Net`.  The resolver
/// finds a unique local symbol → Exact.
#[test]
fn exact_rung_local_fn_call() {
    let src = br#"
fn decode() -> bool { true }

pub struct Net;

impl Net {
    pub fn connect(&self) -> bool {
        decode()
    }
}
"#;
    let (_tmp, loaded, scopes) = single_file_repo(src);
    let edges = resolve_edges(&loaded, &scopes);

    let decode_sym = loaded
        .symbols
        .iter()
        .find(|s| s.name == "decode")
        .expect("decode symbol must exist");

    let calls_exact = edges.iter().find(|e| {
        e.kind == EdgeKind::Calls
            && e.dst == Endpoint::Symbol(decode_sym.id)
            && e.confidence == Confidence::Exact
    });

    assert!(
        calls_exact.is_some(),
        "expected Calls @ Exact to crate::decode from Net::connect; Calls edges: {:#?}",
        edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Calls)
            .collect::<Vec<_>>()
    );
    // Exact edges must not carry a review_reason.
    assert!(
        calls_exact.unwrap().review_reason.is_none(),
        "Exact edge must not carry review_reason"
    );
}

/// A `use` of a local item resolves to `Imports @ Exact`.
///
/// `use crate::inner::Foo` where `inner::Foo` is defined in the same snapshot
/// → unique local symbol → Exact.
#[test]
fn exact_rung_local_use_import() {
    // Two-file repo: lib.rs declares `pub mod inner` and uses `inner::Foo`.
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).expect("create src dir");

    std::fs::write(
        repo.join("src/lib.rs"),
        b"pub mod inner;\nuse crate::inner::Foo;\n",
    )
    .expect("write lib.rs");
    std::fs::write(repo.join("src/inner.rs"), b"pub struct Foo;\n").expect("write inner.rs");

    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "t@e.com"]);
    git(&repo, &["config", "user.name", "T"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    let store = tmp.path().join("store");
    let (root, _) = codedb_extract::extract_commit(&repo, "HEAD", &store).expect("extract_commit");

    let os = ObjectStore::open(&store).expect("open store");
    let loaded = load_snapshot(&os, root).expect("load_snapshot");
    let scopes = build_scopes(&loaded);
    let edges = resolve_edges(&loaded, &scopes);

    let foo_sym = loaded
        .symbols
        .iter()
        .find(|s| s.name == "Foo" && s.name_path.starts_with("crate::inner"))
        .expect("inner::Foo symbol must exist");

    let imports_exact = edges.iter().find(|e| {
        e.kind == EdgeKind::Imports
            && e.dst == Endpoint::Symbol(foo_sym.id)
            && e.confidence == Confidence::Exact
    });

    assert!(
        imports_exact.is_some(),
        "expected Imports @ Exact for crate::inner::Foo; Imports edges: {:#?}",
        edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Imports)
            .collect::<Vec<_>>()
    );
}

/// A unique `impl Trait for Type` produces `ImplementsTrait @ Exact`.
#[test]
fn exact_rung_implements_trait() {
    let src = br#"
pub trait Ping {
    fn ping(&self) -> bool;
}

pub struct Node;

impl Ping for Node {
    fn ping(&self) -> bool { true }
}
"#;
    let (_tmp, loaded, scopes) = single_file_repo(src);
    let edges = derive_implements_trait(&loaded, &scopes);

    let ping_sym = loaded
        .symbols
        .iter()
        .find(|s| s.name == "Ping" && s.kind == codedb_extract::facts::SymbolKind::Trait)
        .expect("Ping trait symbol must exist");

    let impl_trait_sym = loaded
        .symbols
        .iter()
        .find(|s| s.kind == codedb_extract::facts::SymbolKind::ImplTrait && s.name.contains("Node"))
        .expect("ImplTrait symbol for Node must exist");

    let edge = edges.iter().find(|e| {
        e.kind == EdgeKind::ImplementsTrait
            && e.src == Endpoint::Symbol(impl_trait_sym.id)
            && e.dst == Endpoint::Symbol(ping_sym.id)
            && e.confidence == Confidence::Exact
    });

    assert!(
        edge.is_some(),
        "expected ImplementsTrait @ Exact for Node → Ping; edges: {:#?}",
        edges
    );
}

// ---------------------------------------------------------------------------
// 2. Textual rung
// ---------------------------------------------------------------------------

/// A `use std::collections::HashMap` resolves to `Imports @ Textual` with an
/// `External` endpoint, and is excluded when strict mode is enabled.
#[test]
fn textual_rung_std_import_and_strict_exclusion() {
    let src =
        b"use std::collections::HashMap;\n\npub fn make() -> HashMap<u8, u8> { HashMap::new() }\n";
    let (_tmp, loaded, scopes) = single_file_repo(src);
    let edges = resolve_edges(&loaded, &scopes);

    // Assert: there is an Imports edge with External{krate:"std",...} at Textual.
    let textual_import = edges.iter().find(|e| {
        e.kind == EdgeKind::Imports
            && e.confidence == Confidence::Textual
            && matches!(&e.dst, Endpoint::External { krate, .. } if krate == "std")
    });

    assert!(
        textual_import.is_some(),
        "expected Imports @ Textual for std::collections::HashMap; Imports edges: {:#?}",
        edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Imports)
            .collect::<Vec<_>>()
    );

    // Assert: no Textual edge survives a strict filter (confidence < Probable is removed).
    let after_strict: Vec<_> = edges
        .iter()
        .filter(|e| e.confidence >= Confidence::Probable)
        .collect();

    let textual_in_strict = after_strict
        .iter()
        .any(|e| e.confidence == Confidence::Textual);

    assert!(
        !textual_in_strict,
        "Textual edges must be excluded under strict filtering; strict set: {after_strict:#?}"
    );
}

/// A call-site ref to an external symbol resolves to `External @ Textual`.
///
/// `HashMap::new()` in the extractor emits a `CallCallee` ref whose text
/// contains `HashMap::new`.  Because `HashMap` is not a local symbol, the
/// resolver falls back to `External @ Textual`.
#[test]
fn textual_rung_external_call_is_textual() {
    let src =
        b"use std::collections::HashMap;\n\npub fn f() -> HashMap<u8, u8> { HashMap::new() }\n";
    let (_tmp, loaded, scopes) = single_file_repo(src);
    let edges = resolve_edges(&loaded, &scopes);

    // Any Calls or References edge whose dst is External must be Textual.
    let external_calls: Vec<_> = edges
        .iter()
        .filter(|e| {
            matches!(e.kind, EdgeKind::Calls | EdgeKind::References)
                && matches!(&e.dst, Endpoint::External { .. })
        })
        .collect();

    // There must be at least one (the HashMap::new() call or HashMap type ref).
    assert!(
        !external_calls.is_empty(),
        "expected at least one external Calls/References edge from HashMap usage; \
         Calls/References edges: {:#?}",
        edges
            .iter()
            .filter(|e| matches!(e.kind, EdgeKind::Calls | EdgeKind::References))
            .collect::<Vec<_>>()
    );

    for e in &external_calls {
        assert_eq!(
            e.confidence,
            Confidence::Textual,
            "external Calls/References edge must be Textual; got: {e:#?}"
        );
    }
}

// ---------------------------------------------------------------------------
// 3. Unknown rung
// ---------------------------------------------------------------------------

/// A `macro_invocation` (e.g. `println!(...)`) produces an `Opaque @ Unknown` edge
/// with a `review_reason` flagging the macro/opaque source.
#[test]
fn unknown_rung_macro_invocation() {
    let src = b"pub fn greet(name: &str) { println!(\"{name}\"); }\n";
    let (_tmp, loaded, scopes) = single_file_repo(src);
    let edges = resolve_edges(&loaded, &scopes);

    // There must be at least one References edge to Opaque at Unknown.
    let opaque_unknown = edges.iter().find(|e| {
        matches!(e.kind, EdgeKind::References)
            && e.dst == Endpoint::Opaque
            && e.confidence == Confidence::Unknown
    });

    assert!(
        opaque_unknown.is_some(),
        "expected at least one References @ Unknown to Opaque for println! macro; \
         References edges: {:#?}",
        edges
            .iter()
            .filter(|e| e.kind == EdgeKind::References)
            .collect::<Vec<_>>()
    );

    // Honesty: Unknown edges must carry a review_reason.
    let e = opaque_unknown.unwrap();
    assert!(
        e.review_reason.is_some(),
        "Unknown edge to Opaque must carry review_reason; got: {e:#?}"
    );
    let reason = e.review_reason.as_deref().unwrap_or("");
    assert!(
        reason.contains("macro") || reason.contains("opaque"),
        "review_reason must mention macro or opaque; got: {reason:?}"
    );
}

// ---------------------------------------------------------------------------
// 4. Syntactic rung — SKIPPED
//
// The v1 resolver cannot deterministically produce a `Confidence::Syntactic`
// edge in valid Rust source via the >1-candidate path.  The ambiguity condition
// requires two or more symbols with the identical `name_path` in the same
// snapshot, which valid Rust forbids.  See LIMITATIONS.md for details.
// ---------------------------------------------------------------------------

// ---------------------------------------------------------------------------
// 5. Property — monotonicity of TestsCovers
// ---------------------------------------------------------------------------

/// `TestsCovers` confidence is the minimum confidence along the BFS path from
/// the test symbol to the reached symbol.  A direct `Calls @ Exact` hop yields
/// `TestsCovers @ Exact`; a `Calls @ Syntactic` (range-fallback) hop caps it
/// at `Syntactic`.
///
/// Assertion: no `TestsCovers` edge exceeds the confidence of the `Calls` edge
/// that leads to the same symbol.
#[test]
fn property_tests_covers_monotonicity() {
    let src = br#"
pub fn production() -> u32 { 1 }

#[test]
fn test_direct() {
    let _ = production();
}
"#;
    let (_tmp, loaded, scopes) = single_file_repo(src);
    let base_edges = resolve_edges(&loaded, &scopes);
    let cov_edges = derive_tests_covers(&loaded, &base_edges, 2);

    let prod_sym = loaded
        .symbols
        .iter()
        .find(|s| s.name == "production")
        .expect("production symbol must exist");

    // Find the TestsCovers edge that reaches `production`.
    let tc_edge = cov_edges
        .iter()
        .find(|e| e.kind == EdgeKind::TestsCovers && e.dst == Endpoint::Symbol(prod_sym.id));

    assert!(
        tc_edge.is_some(),
        "expected a TestsCovers edge to production; TestsCovers edges: {cov_edges:#?}"
    );

    let tc_conf = tc_edge.unwrap().confidence;

    // Find the Calls edge that contributes to this path (direct Calls → production).
    let calls_conf = base_edges
        .iter()
        .filter(|e| e.kind == EdgeKind::Calls && e.dst == Endpoint::Symbol(prod_sym.id))
        .map(|e| e.confidence)
        .max();

    if let Some(max_calls_conf) = calls_conf {
        assert!(
            tc_conf <= max_calls_conf,
            "TestsCovers confidence ({tc_conf:?}) must not exceed the max Calls edge \
             confidence ({max_calls_conf:?}) on the path to production"
        );
    }

    // Monotonicity also holds globally: no TestsCovers edge is Exact when every
    // contributing Calls edge to its destination is below Exact.
    for tc in &cov_edges {
        if tc.confidence == Confidence::Exact {
            // Verify there is at least one Calls edge to the same dst at Exact.
            if let Endpoint::Symbol(dst_id) = &tc.dst {
                let has_exact_calls = base_edges.iter().any(|e| {
                    e.kind == EdgeKind::Calls
                        && e.dst == Endpoint::Symbol(*dst_id)
                        && e.confidence == Confidence::Exact
                });
                assert!(
                    has_exact_calls,
                    "TestsCovers @ Exact exists for {dst_id} but no Calls @ Exact leads \
                     to it — monotonicity broken; TestsCovers edge: {tc:#?}"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 6. Property — endpoints exist
// ---------------------------------------------------------------------------

/// Every edge with a `Symbol`/`File`/`RefOccurrence` endpoint must reference a
/// `Loc` that exists in the loaded snapshot.  `External` and `Opaque` are exempt.
#[test]
fn property_endpoints_exist_in_snapshot() {
    let src = br#"
use std::collections::HashMap;

pub trait Speak {
    fn speak(&self) -> &str;
}

pub struct Dog;

impl Speak for Dog {
    fn speak(&self) -> &str { "woof" }
}

pub fn bark(d: &Dog) {
    let _ = d.speak();
}
"#;
    let (_tmp, loaded, scopes) = single_file_repo(src);
    let base_edges = resolve_edges(&loaded, &scopes);
    let impl_edges = derive_implements_trait(&loaded, &scopes);
    let cov_edges = derive_tests_covers(&loaded, &base_edges, 2);

    // Collect all symbol ids and range ids from the snapshot for O(1) lookup.
    let sym_ids: std::collections::HashSet<_> = loaded.symbols.iter().map(|s| s.id).collect();
    let ref_ids: std::collections::HashSet<_> = loaded.refs.iter().map(|r| r.id).collect();

    // File ids: the file field on symbols and refs (they refer to the file logical id).
    // The Loaded struct doesn't expose a file vec, but we can collect them from
    // symbols and refs.
    let file_ids: std::collections::HashSet<_> = loaded
        .symbols
        .iter()
        .map(|s| s.file)
        .chain(loaded.refs.iter().map(|r| r.file))
        .chain(loaded.imports.iter().map(|i| i.file))
        .collect();

    let all_edges: Vec<_> = base_edges
        .iter()
        .chain(impl_edges.iter())
        .chain(cov_edges.iter())
        .collect();

    for edge in &all_edges {
        check_endpoint(&edge.src, &sym_ids, &file_ids, &ref_ids, "src", edge);
        check_endpoint(&edge.dst, &sym_ids, &file_ids, &ref_ids, "dst", edge);
    }
}

fn check_endpoint(
    ep: &Endpoint,
    sym_ids: &std::collections::HashSet<codedb_store::Hash>,
    file_ids: &std::collections::HashSet<codedb_store::Hash>,
    ref_ids: &std::collections::HashSet<codedb_store::Hash>,
    role: &str,
    edge: &codedb_resolve::Edge,
) {
    match ep {
        Endpoint::Symbol(id) => {
            assert!(
                sym_ids.contains(id),
                "edge {role} Symbol({id}) not found in loaded.symbols; edge: {edge:#?}"
            );
        }
        Endpoint::File(id) => {
            assert!(
                file_ids.contains(id),
                "edge {role} File({id}) not found in snapshot file ids; edge: {edge:#?}"
            );
        }
        Endpoint::RefOccurrence(id) => {
            assert!(
                ref_ids.contains(id),
                "edge {role} RefOccurrence({id}) not found in loaded.refs; edge: {edge:#?}"
            );
        }
        // External and Opaque are synthetic — no snapshot lookup required.
        Endpoint::External { .. } | Endpoint::Opaque => {}
    }
}

// ---------------------------------------------------------------------------
// 7. Honesty property — no Exact edge to Opaque
// ---------------------------------------------------------------------------

/// No edge whose destination is `Endpoint::Opaque` may carry `Confidence::Exact`.
///
/// Opaque targets arise from macro invocations that the resolver cannot
/// statically analyse.  Claiming Exact confidence for such edges would be
/// dishonest (we have no evidence of the target).
#[test]
fn honesty_no_exact_edge_to_opaque() {
    // Use a macro-heavy fixture that is guaranteed to produce Opaque endpoints.
    let src = br#"
pub fn log_things() {
    println!("one");
    eprintln!("two");
    format!("three {}", 3);
}

#[test]
fn test_log() {
    log_things();
}
"#;
    let (_tmp, loaded, scopes) = single_file_repo(src);
    let base_edges = resolve_edges(&loaded, &scopes);
    let cov_edges = derive_tests_covers(&loaded, &base_edges, 2);

    let all: Vec<_> = base_edges.iter().chain(cov_edges.iter()).collect();

    // Verify macro edges exist (Unknown @ Opaque).
    let has_opaque = all.iter().any(|e| e.dst == Endpoint::Opaque);
    assert!(
        has_opaque,
        "fixture must produce at least one Opaque endpoint edge to test the honesty property"
    );

    // Assert: none of the Opaque-destination edges is Exact.
    for edge in &all {
        if edge.dst == Endpoint::Opaque {
            assert_ne!(
                edge.confidence,
                Confidence::Exact,
                "Exact confidence for Opaque dst is dishonest; edge: {edge:#?}"
            );
        }
    }
}

/// Verify that every `Opaque`-destination edge also carries `Unknown` confidence
/// (not just "not Exact" — the full contract).
#[test]
fn honesty_opaque_edges_are_unknown() {
    let src = b"pub fn f() { println!(\"hi\"); vec![1, 2, 3]; }\n";
    let (_tmp, loaded, scopes) = single_file_repo(src);
    let edges = resolve_edges(&loaded, &scopes);

    for edge in &edges {
        if edge.dst == Endpoint::Opaque {
            assert_eq!(
                edge.confidence,
                Confidence::Unknown,
                "Opaque dst must have Unknown confidence; got {:#?}: {edge:#?}",
                edge.confidence
            );
        }
    }
}
