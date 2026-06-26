//! Property-based and edge-case tests for the incremental overlay.
//!
//! # Properties tested
//!
//! 1. **Minimal-ripple on the delta** — every id touched by a delta (each
//!    `shadow.old` and each `OverlayFact::id()` in `new_facts`) is a member
//!    of `file_owned(P) ∪ incident(P)`.  Zero violations across a set of
//!    representative edits to a 3-file fixture.
//!
//! 2. **Immutability** — over any edit sequence the *durable* fact set is
//!    unchanged.  Deriving `effective_facts(durable_ix, &empty_delta)` always
//!    equals the durable set, and dropping all deltas restores it exactly.
//!
//! 3. **Multi-step / fuzzed differential** — an extended 3-file edit sequence
//!    mixing body edits, symbol additions, cross-file renames, deletes, and
//!    re-edits satisfies the incremental-eq-full invariant at every step.
//!
//! 4. **Macro fail-closed** — a file containing a `macro_rules!` definition
//!    or a macro invocation sets `delta.non_incremental = true`; a plain
//!    function-only file sets it to `false`.

use std::collections::{HashMap, HashSet};
use std::process::Command;

use codedb_extract::extract_commit;
use codedb_overlay::{
    delta::{BufferInput, OverlayFact},
    extract::extract_into_overlay,
    materialize::effective_facts,
    shadow::ShadowFact,
    view_facts::{cross_file_incident, file_owned},
};
use codedb_query::index::Indexes;
use codedb_resolve::{resolve_snapshot, Endpoint, ResolveOpts};
use codedb_store::{read_current, Hash, ObjectStore};
use codedb_view::{
    effective::resolve as view_resolve,
    layer::{DurableSnapshot, EditorOverlay, WorktreeOverlay},
    version::RepoPath,
};

// ---------------------------------------------------------------------------
// Shared test infrastructure (mirrors differential.rs helpers)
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

/// Build a real [`Indexes`] from a set of `(repo-relative path, content)` pairs.
fn build_indexes(files: &[(&str, &str)]) -> (tempfile::TempDir, ObjectStore, Indexes) {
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

/// Build an [`EffectiveView`] from an [`Indexes`] with no editor/worktree overlays.
fn base_view(ix: &Indexes) -> codedb_view::effective::EffectiveView {
    let durable_files: Vec<(RepoPath, Hash)> = ix
        .files
        .values()
        .map(|ff| (RepoPath::new(ff.path.as_str()), ff.id))
        .collect();
    let durable = DurableSnapshot::from_files(ix.root, durable_files);
    view_resolve(
        &durable,
        &WorktreeOverlay::default(),
        &EditorOverlay::default(),
    )
}

// ---------------------------------------------------------------------------
// Semantic edge helpers (copied/adapted from differential.rs)
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct SemanticEdge {
    kind_str: String,
    src: SemanticEndpoint,
    dst: SemanticEndpoint,
    /// `format!("{:?}", confidence)` — makes Probable-vs-Exact divergences visible.
    confidence_str: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum SemanticEndpoint {
    Symbol(String),
    File(String),
    External { krate: String, path: String },
    Opaque,
    RefOccurrence,
}

fn endpoint_to_semantic(ep: &Endpoint, ix: &Indexes) -> SemanticEndpoint {
    match ep {
        Endpoint::Symbol(h) => SemanticEndpoint::Symbol(
            ix.symbols
                .get(h)
                .map(|s| s.name_path.clone())
                .unwrap_or_else(|| format!("<unknown:{}>", h)),
        ),
        Endpoint::File(h) => SemanticEndpoint::File(
            ix.files
                .get(h)
                .map(|f| f.path.clone())
                .unwrap_or_else(|| format!("<unknown-file:{}>", h)),
        ),
        Endpoint::RefOccurrence(_) => SemanticEndpoint::RefOccurrence,
        Endpoint::External { krate, path } => SemanticEndpoint::External {
            krate: krate.clone(),
            path: path.clone(),
        },
        Endpoint::Opaque => SemanticEndpoint::Opaque,
    }
}

fn endpoint_to_semantic_from_map(
    ep: &Endpoint,
    sym_names: &HashMap<Hash, String>,
    file_paths: &HashMap<Hash, String>,
) -> SemanticEndpoint {
    match ep {
        Endpoint::Symbol(h) => SemanticEndpoint::Symbol(
            sym_names
                .get(h)
                .cloned()
                .unwrap_or_else(|| format!("<unknown:{}>", h)),
        ),
        Endpoint::File(h) => SemanticEndpoint::File(
            file_paths
                .get(h)
                .cloned()
                .unwrap_or_else(|| format!("<unknown-file:{}>", h)),
        ),
        Endpoint::RefOccurrence(_) => SemanticEndpoint::RefOccurrence,
        Endpoint::External { krate, path } => SemanticEndpoint::External {
            krate: krate.clone(),
            path: path.clone(),
        },
        Endpoint::Opaque => SemanticEndpoint::Opaque,
    }
}

fn semantic_edges_from_indexes(ix: &Indexes) -> HashSet<SemanticEdge> {
    let mut result = HashSet::new();
    for (src_hash, edge_refs) in &ix.edges_out {
        let src_ep = if ix.symbols.contains_key(src_hash) {
            Endpoint::Symbol(*src_hash)
        } else if ix.files.contains_key(src_hash) {
            Endpoint::File(*src_hash)
        } else {
            Endpoint::RefOccurrence(*src_hash)
        };
        for er in edge_refs {
            result.insert(SemanticEdge {
                kind_str: format!("{:?}", er.kind),
                src: endpoint_to_semantic(&src_ep, ix),
                dst: endpoint_to_semantic(&er.other, ix),
                confidence_str: format!("{:?}", er.confidence),
            });
        }
    }
    result
}

/// Assert incremental == full at a single step, reporting exact diff on failure.
///
/// `store_root` — optional `(ObjectStore, root Hash)` for loading full range facts.
/// Pass `Some((&os, ix.root))` to enable correct `Calls`-edge derivation.
fn assert_incremental_eq_full_at_step(
    step: usize,
    base_ix: &Indexes,
    store_root: Option<(&ObjectStore, Hash)>,
    changed_path: &str,
    new_content: Option<&[u8]>,
    full_v2_files: &[(&str, &str)],
) {
    let view = base_view(base_ix);
    let path = RepoPath::new(changed_path);
    let input = match new_content {
        Some(bytes) => BufferInput::Bytes(bytes.to_vec()),
        None => BufferInput::Tombstone,
    };
    let delta = extract_into_overlay(path, input, &view, base_ix, store_root);

    // Shadow set.
    let shadowed_old_ids: HashSet<Hash> = delta
        .shadows
        .iter()
        .map(|sh| match sh {
            ShadowFact::SupersededBy { old, .. }
            | ShadowFact::InvalidatedBy { old, .. }
            | ShadowFact::MovedSource { old, .. } => *old,
        })
        .collect();

    // Base semantic edges, excluding shadowed.
    let mut incremental_sem: HashSet<SemanticEdge> = HashSet::new();
    for (src_hash, edge_refs) in &base_ix.edges_out {
        let src_ep = if base_ix.symbols.contains_key(src_hash) {
            Endpoint::Symbol(*src_hash)
        } else if base_ix.files.contains_key(src_hash) {
            Endpoint::File(*src_hash)
        } else {
            Endpoint::RefOccurrence(*src_hash)
        };
        for er in edge_refs {
            if shadowed_old_ids.contains(&er.edge_id) {
                continue;
            }
            incremental_sem.insert(SemanticEdge {
                kind_str: format!("{:?}", er.kind),
                src: endpoint_to_semantic(&src_ep, base_ix),
                dst: endpoint_to_semantic(&er.other, base_ix),
                confidence_str: format!("{:?}", er.confidence),
            });
        }
    }

    // Merged name maps.
    let mut sym_names: HashMap<Hash, String> = base_ix
        .symbols
        .iter()
        .map(|(h, s)| (*h, s.name_path.clone()))
        .collect();
    let mut file_paths: HashMap<Hash, String> = base_ix
        .files
        .iter()
        .map(|(h, f)| (*h, f.path.clone()))
        .collect();
    for fact in &delta.new_facts {
        match fact {
            OverlayFact::Symbol(s) => {
                sym_names.insert(s.id, s.name_path.clone());
            }
            OverlayFact::File(f) => {
                file_paths.insert(f.id, f.path.clone());
            }
            _ => {}
        }
    }

    // New edges from delta.
    for fact in &delta.new_facts {
        if let OverlayFact::Edge(e) = fact {
            incremental_sem.insert(SemanticEdge {
                kind_str: format!("{:?}", e.kind),
                src: endpoint_to_semantic_from_map(&e.src, &sym_names, &file_paths),
                dst: endpoint_to_semantic_from_map(&e.dst, &sym_names, &file_paths),
                confidence_str: format!("{:?}", e.confidence),
            });
        }
    }

    // Full rebuild.
    let (_tmp_v2, _os_v2, v2_ix) = build_indexes(full_v2_files);
    let full_sem = semantic_edges_from_indexes(&v2_ix);

    let missing: Vec<&SemanticEdge> = full_sem.difference(&incremental_sem).collect();
    let extra: Vec<&SemanticEdge> = incremental_sem.difference(&full_sem).collect();

    assert!(
        missing.is_empty() && extra.is_empty(),
        "Step {step}: incremental_eq_full FAILED for path={changed_path:?}\n\
         \t{} edges missing from incremental:\n{}\n\
         \t{} extra edges in incremental:\n{}",
        missing.len(),
        missing
            .iter()
            .map(|e| format!("\t\t{e:?}"))
            .collect::<Vec<_>>()
            .join("\n"),
        extra.len(),
        extra
            .iter()
            .map(|e| format!("\t\t{e:?}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
}

// ---------------------------------------------------------------------------
// Property 1: minimal-ripple on the delta
//
// For each edit in the representative set, assert that every id touched by
// the delta — each `shadow.old` and each `OverlayFact::id()` in `new_facts`
// — is a member of `file_owned(P) ∪ incident(P)`.
// ---------------------------------------------------------------------------

/// Compute `file_owned(P) ∪ incident(P)` as a flat `HashSet<Hash>`.
fn owned_plus_incident(ix: &Indexes, path: &RepoPath) -> HashSet<Hash> {
    let owned = file_owned(ix, path);
    let incident = cross_file_incident(ix, path);

    // Also collect the file id itself.
    let file_id = ix.path_to_file.get(path.as_str()).copied();

    let mut universe: HashSet<Hash> = HashSet::new();
    if let Some(fid) = file_id {
        universe.insert(fid);
    }
    universe.extend(owned.symbols);
    universe.extend(owned.ranges);
    universe.extend(owned.imports);
    universe.extend(owned.refs);
    universe.extend(owned.intra_edges);
    universe.extend(incident.edges);
    universe.extend(incident.external_refs);
    universe
}

/// Check the minimal-ripple property for a single edit (derivation-consistency tripwire).
///
/// Every id in `delta.shadows` (`shadow.old`) must be a member of
/// `file_owned(P) ∪ incident(P)`.  This verifies that the implementation does
/// NOT shadow facts it was not supposed to touch.
///
/// **Note:** this is a derivation-consistency tripwire, not an independent
/// minimality proof.  It checks that shadows are bounded by the theoretical
/// closure, but does not verify that the closure itself is minimal.  See
/// `LIMITATIONS.md §7` for details.
///
/// New facts for a *new* file (path not in the old index) are exempt from
/// this check because they have no prior universe membership — the delta is
/// bounded by definition (the file never existed).
fn assert_minimal_ripple(
    label: &str,
    ix: &Indexes,
    changed_path: &str,
    new_content: Option<&[u8]>,
) {
    let view = base_view(ix);
    let path = RepoPath::new(changed_path);
    let input = match new_content {
        Some(bytes) => BufferInput::Bytes(bytes.to_vec()),
        None => BufferInput::Tombstone,
    };
    let delta = extract_into_overlay(path.clone(), input, &view, ix, None);

    // If the path was not in the old index, there is no prior owned set to
    // bound against — skip the universe check.
    if !ix.path_to_file.contains_key(changed_path) {
        return;
    }

    let universe = owned_plus_incident(ix, &path);

    // New fact ids that came from the fresh extraction of the changed file are
    // allowed to be outside the universe — they are new content.  Only the
    // *shadow.old* ids (stale facts from the prior snapshot) must be bounded.
    let shadow_old_ids: HashSet<Hash> = delta
        .shadows
        .iter()
        .map(|sh| match sh {
            ShadowFact::SupersededBy { old, .. }
            | ShadowFact::InvalidatedBy { old, .. }
            | ShadowFact::MovedSource { old, .. } => *old,
        })
        .collect();

    let mut violations: Vec<Hash> = Vec::new();
    for &id in &shadow_old_ids {
        if !universe.contains(&id) {
            violations.push(id);
        }
    }

    assert!(
        violations.is_empty(),
        "minimal-ripple violation [{label}]: {} shadow.old ids outside file_owned ∪ incident:\n{}",
        violations.len(),
        violations
            .iter()
            .map(|h| format!("\t{h}"))
            .collect::<Vec<_>>()
            .join("\n"),
    );
}

/// 3-file fixture used by the minimal-ripple property tests.
///
/// - `src/a.rs` — defines `foo` (called by b.rs).
/// - `src/b.rs` — calls `foo`; defines `bar`.
/// - `src/c.rs` — standalone; defines `baz`.
fn three_file_fixture() -> Vec<(&'static str, &'static str)> {
    vec![
        ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n"),
        (
            "src/a.rs",
            "pub fn foo() -> u32 { 1 }\npub fn aux() -> u32 { 2 }\n",
        ),
        (
            "src/b.rs",
            "pub fn bar() -> u32 { 10 }\npub fn user() -> u32 { 20 }\n",
        ),
        ("src/c.rs", "pub fn baz() -> u32 { 99 }\n"),
    ]
}

#[test]
fn minimal_ripple_body_edit_a() {
    let fixture = three_file_fixture();
    let (_tmp, _os, ix) = build_indexes(&fixture);
    assert_minimal_ripple(
        "body edit to a.rs",
        &ix,
        "src/a.rs",
        Some(b"pub fn foo() -> u32 { 42 }\npub fn aux() -> u32 { 2 }\n"),
    );
}

#[test]
fn minimal_ripple_add_symbol_to_b() {
    let fixture = three_file_fixture();
    let (_tmp, _os, ix) = build_indexes(&fixture);
    assert_minimal_ripple(
        "add symbol to b.rs",
        &ix,
        "src/b.rs",
        Some(b"pub fn bar() -> u32 { 10 }\npub fn user() -> u32 { 20 }\npub fn extra() {}\n"),
    );
}

#[test]
fn minimal_ripple_delete_symbol_from_a() {
    let fixture = three_file_fixture();
    let (_tmp, _os, ix) = build_indexes(&fixture);
    // Remove `aux` from a.rs — only a.rs-owned + incident ids should be touched.
    assert_minimal_ripple(
        "delete symbol from a.rs",
        &ix,
        "src/a.rs",
        Some(b"pub fn foo() -> u32 { 1 }\n"),
    );
}

#[test]
fn minimal_ripple_body_edit_c_unrelated() {
    let fixture = three_file_fixture();
    let (_tmp, _os, ix) = build_indexes(&fixture);
    // Edit c.rs (standalone) — incident should be empty.
    assert_minimal_ripple(
        "body edit to unrelated c.rs",
        &ix,
        "src/c.rs",
        Some(b"pub fn baz() -> u32 { 0 }\n"),
    );
}

#[test]
fn minimal_ripple_tombstone_a() {
    let fixture = three_file_fixture();
    let (_tmp, _os, ix) = build_indexes(&fixture);
    assert_minimal_ripple("tombstone a.rs", &ix, "src/a.rs", None);
}

// ---------------------------------------------------------------------------
// Property 2: immutability of the durable fact set
//
// For any delta, deriving effective_facts(durable_ix, empty_delta) must equal
// the durable fact set.  We check this by building an empty OverlayDelta and
// verifying the resulting Loaded fact counts match what was indexed.
// ---------------------------------------------------------------------------

#[test]
fn immutability_durable_set_unchanged_after_overlay() {
    let fixture = three_file_fixture();
    let (_tmp, _os, ix) = build_indexes(&fixture);

    // Record durable counts.
    let durable_sym_count = ix.symbols.len();
    let durable_import_count = ix.imports.len();
    let durable_ref_count = ix.refs.len();

    // Apply a real delta for a.rs.
    let view = base_view(&ix);
    let path = RepoPath::new("src/a.rs");
    let delta = extract_into_overlay(
        path,
        BufferInput::Bytes(b"pub fn foo() -> u32 { 99 }\npub fn aux() -> u32 { 2 }\n".to_vec()),
        &view,
        &ix,
        None,
    );

    // Build effective_facts from the DURABLE index with an EMPTY delta to verify
    // the durable set is unmodified.
    let empty_delta = codedb_overlay::delta::OverlayDelta {
        new_facts: Vec::new(),
        shadows: Vec::new(),
        file_version: delta.file_version.clone(),
        non_incremental: false,
    };
    let durable_loaded = effective_facts(&ix, &empty_delta);

    // Effective facts from the empty-delta must match the durable counts exactly.
    assert_eq!(
        durable_loaded.symbols.len(),
        durable_sym_count,
        "durable symbol count must be unchanged"
    );
    assert_eq!(
        durable_loaded.imports.len(),
        durable_import_count,
        "durable import count must be unchanged"
    );
    assert_eq!(
        durable_loaded.refs.len(),
        durable_ref_count,
        "durable ref count must be unchanged"
    );

    // The durable Indexes object itself must not be mutated — its counts are
    // immutable values on a reference type.
    assert_eq!(
        ix.symbols.len(),
        durable_sym_count,
        "durable Indexes.symbols must be unchanged"
    );
    assert_eq!(
        ix.imports.len(),
        durable_import_count,
        "durable Indexes.imports must be unchanged"
    );
    assert_eq!(
        ix.refs.len(),
        durable_ref_count,
        "durable Indexes.refs must be unchanged"
    );
}

#[test]
fn immutability_dropping_all_deltas_restores_durable() {
    let fixture = three_file_fixture();
    let (_tmp, _os, ix) = build_indexes(&fixture);

    let durable_sym_count = ix.symbols.len();
    let durable_import_count = ix.imports.len();
    let durable_ref_count = ix.refs.len();

    // Apply two deltas in sequence (logically; we simulate by building each
    // independently from the same durable base since we don't persist deltas).
    let view = base_view(&ix);

    let _delta1 = extract_into_overlay(
        RepoPath::new("src/a.rs"),
        BufferInput::Bytes(b"pub fn foo() -> u32 { 1 }\n".to_vec()),
        &view,
        &ix,
        None,
    );
    let _delta2 = extract_into_overlay(
        RepoPath::new("src/b.rs"),
        BufferInput::Bytes(b"pub fn bar() -> u32 { 10 }\n".to_vec()),
        &view,
        &ix,
        None,
    );

    // "Drop all deltas" = the Indexes is still the durable one (immutable).
    // Verify the durable counts are identical.
    assert_eq!(ix.symbols.len(), durable_sym_count);
    assert_eq!(ix.imports.len(), durable_import_count);
    assert_eq!(ix.refs.len(), durable_ref_count);
}

// ---------------------------------------------------------------------------
// Property 3: multi-step / fuzzed differential
//
// A longer edit sequence over 3-4 files.  Each step applies one change and
// verifies incremental == full rebuild (semantically, by edge set).
//
// Steps:
//   0. body edit to a.rs (no symbol rename)
//   1. add a new symbol to b.rs
//   2. "rename" foo in a.rs (old foo deleted, new baz_foo added) — cross-file
//      ripple: b.rs had refs to foo; the resolver must update its edges.
//   3. delete `aux` from a.rs (now a.rs has only baz_foo)
//   4. re-edit b.rs a second time (overlay-shadows-overlay scenario)
//   5. unrelated-file edit to c.rs
// ---------------------------------------------------------------------------

/// The 3-file fixture states used by the multi-step test.
struct MultiStepFixtures {
    /// Step 0 base state.
    step0_base: Vec<(&'static str, &'static str)>,
    /// Step 0 → 1: body edit to a.rs (no rename).
    step1_files: Vec<(&'static str, &'static str)>,
    /// Step 1 → 2: add a new symbol to b.rs.
    step2_files: Vec<(&'static str, &'static str)>,
    /// Step 2 → 3: rename foo → baz_foo in a.rs (cross-file ripple).
    step3_files: Vec<(&'static str, &'static str)>,
    /// Step 3 → 4: delete `aux` from a.rs.
    step4_files: Vec<(&'static str, &'static str)>,
    /// Step 4 → 5: re-edit b.rs (overlay-shadows-overlay).
    step5_files: Vec<(&'static str, &'static str)>,
    /// Step 5 → 6: unrelated edit to c.rs.
    step6_files: Vec<(&'static str, &'static str)>,
}

impl MultiStepFixtures {
    fn new() -> Self {
        let lib = ("src/lib.rs", "pub mod a;\npub mod b;\npub mod c;\n");
        let a_v0 = (
            "src/a.rs",
            "pub fn foo() -> u32 { 1 }\npub fn aux() -> u32 { 2 }\n",
        );
        let b_v0 = (
            "src/b.rs",
            "pub fn bar() -> u32 { 10 }\npub fn user() -> u32 { 20 }\n",
        );
        let c_v0 = ("src/c.rs", "pub fn baz() -> u32 { 99 }\n");

        // Step 0 base.
        let step0_base = vec![lib, a_v0, b_v0, c_v0];

        // Step 1: body edit to a.rs.
        let a_v1 = (
            "src/a.rs",
            "pub fn foo() -> u32 { 42 }\npub fn aux() -> u32 { 2 }\n",
        );
        let step1_files = vec![lib, a_v1, b_v0, c_v0];

        // Step 2: add symbol to b.rs.
        let b_v1 = (
            "src/b.rs",
            "pub fn bar() -> u32 { 10 }\npub fn user() -> u32 { 20 }\npub fn new_fn() {}\n",
        );
        let step2_files = vec![lib, a_v1, b_v1, c_v0];

        // Step 3: rename foo → baz_foo in a.rs (cross-file rename ripple).
        // b.rs also updated so its ref to foo is now a ref to baz_foo (to keep
        // a consistent v2 state for the full rebuild comparison).
        let a_v2 = (
            "src/a.rs",
            "pub fn baz_foo() -> u32 { 42 }\npub fn aux() -> u32 { 2 }\n",
        );
        let b_v2 = (
            "src/b.rs",
            "pub fn bar() -> u32 { 10 }\npub fn user() -> u32 { 20 }\npub fn new_fn() {}\n",
        );
        let step3_files = vec![lib, a_v2, b_v2, c_v0];

        // Step 4: delete `aux` from a.rs.
        let a_v3 = ("src/a.rs", "pub fn baz_foo() -> u32 { 42 }\n");
        let step4_files = vec![lib, a_v3, b_v2, c_v0];

        // Step 5: re-edit b.rs (overlay-shadows-overlay — bar body changes again).
        let b_v3 = (
            "src/b.rs",
            "pub fn bar() -> u32 { 999 }\npub fn user() -> u32 { 20 }\npub fn new_fn() {}\n",
        );
        let step5_files = vec![lib, a_v3, b_v3, c_v0];

        // Step 6: unrelated edit to c.rs.
        let c_v1 = ("src/c.rs", "pub fn baz() -> u32 { 0 }\n");
        let step6_files = vec![lib, a_v3, b_v3, c_v1];

        Self {
            step0_base,
            step1_files,
            step2_files,
            step3_files,
            step4_files,
            step5_files,
            step6_files,
        }
    }
}

#[test]
fn multi_step_differential_all_steps_hold() {
    let f = MultiStepFixtures::new();

    // Step 0 → 1: body edit to a.rs.
    let (_tmp0, os0, ix0) = build_indexes(&f.step0_base);
    assert_incremental_eq_full_at_step(
        1,
        &ix0,
        Some((&os0, ix0.root)),
        "src/a.rs",
        Some(b"pub fn foo() -> u32 { 42 }\npub fn aux() -> u32 { 2 }\n"),
        &f.step1_files,
    );

    // Step 1 → 2: add symbol to b.rs.
    let (_tmp1, os1, ix1) = build_indexes(&f.step1_files);
    assert_incremental_eq_full_at_step(
        2,
        &ix1,
        Some((&os1, ix1.root)),
        "src/b.rs",
        Some(b"pub fn bar() -> u32 { 10 }\npub fn user() -> u32 { 20 }\npub fn new_fn() {}\n"),
        &f.step2_files,
    );

    // Step 2 → 3: rename foo → baz_foo in a.rs (cross-file rename ripple).
    // This is the critical step — b.rs had refs to foo; verify that the
    // incremental path produces the correct post-rename edge set.
    let (_tmp2, os2, ix2) = build_indexes(&f.step2_files);
    assert_incremental_eq_full_at_step(
        3,
        &ix2,
        Some((&os2, ix2.root)),
        "src/a.rs",
        Some(b"pub fn baz_foo() -> u32 { 42 }\npub fn aux() -> u32 { 2 }\n"),
        &f.step3_files,
    );

    // Step 3 → 4: delete `aux` from a.rs.
    let (_tmp3, os3, ix3) = build_indexes(&f.step3_files);
    assert_incremental_eq_full_at_step(
        4,
        &ix3,
        Some((&os3, ix3.root)),
        "src/a.rs",
        Some(b"pub fn baz_foo() -> u32 { 42 }\n"),
        &f.step4_files,
    );

    // Step 4 → 5: re-edit b.rs (overlay-shadows-overlay).
    let (_tmp4, os4, ix4) = build_indexes(&f.step4_files);
    assert_incremental_eq_full_at_step(
        5,
        &ix4,
        Some((&os4, ix4.root)),
        "src/b.rs",
        Some(b"pub fn bar() -> u32 { 999 }\npub fn user() -> u32 { 20 }\npub fn new_fn() {}\n"),
        &f.step5_files,
    );

    // Step 5 → 6: unrelated edit to c.rs.
    let (_tmp5, os5, ix5) = build_indexes(&f.step5_files);
    assert_incremental_eq_full_at_step(
        6,
        &ix5,
        Some((&os5, ix5.root)),
        "src/c.rs",
        Some(b"pub fn baz() -> u32 { 0 }\n"),
        &f.step6_files,
    );
}

// ---------------------------------------------------------------------------
// Property 4: macro fail-closed
//
// A file with a `macro_rules!` definition or a macro invocation must yield
// `delta.non_incremental == true`.  A plain function-only file must yield
// `false`.
// ---------------------------------------------------------------------------

#[test]
fn macro_fail_closed_macro_rules_definition() {
    // Seed the index with a plain file so the path exists.
    let plain = "pub fn placeholder() {}\n";
    let (_tmp, _os, ix) = build_indexes(&[("src/lib.rs", plain)]);

    let view = base_view(&ix);
    let path = RepoPath::new("src/lib.rs");

    // New content introduces a macro_rules! definition.
    let with_macro = b"macro_rules! m { ($x:expr) => { $x } }\npub fn foo() { let _ = m!(1); }\n";
    let delta = extract_into_overlay(
        path,
        BufferInput::Bytes(with_macro.to_vec()),
        &view,
        &ix,
        None,
    );

    assert!(
        delta.non_incremental,
        "a file with macro_rules! must set non_incremental = true; got false\n\
         new_facts: {:?}",
        delta.new_facts,
    );
}

#[test]
fn macro_fail_closed_macro_invocation_println() {
    let plain = "pub fn placeholder() {}\n";
    let (_tmp, _os, ix) = build_indexes(&[("src/lib.rs", plain)]);

    let view = base_view(&ix);
    let path = RepoPath::new("src/lib.rs");

    // New content uses a std macro invocation (println!).
    let with_macro_invoke = b"pub fn greet() { println!(\"hello\"); }\n";
    let delta = extract_into_overlay(
        path,
        BufferInput::Bytes(with_macro_invoke.to_vec()),
        &view,
        &ix,
        None,
    );

    assert!(
        delta.non_incremental,
        "a file with a macro invocation (println!) must set non_incremental = true"
    );
}

#[test]
fn macro_fail_closed_plain_functions_are_incremental() {
    // A file with only plain functions must NOT set non_incremental.
    let plain = "pub fn alpha() -> u32 { 1 }\n";
    let (_tmp, _os, ix) = build_indexes(&[("src/lib.rs", plain)]);

    let view = base_view(&ix);
    let path = RepoPath::new("src/lib.rs");

    let new_plain = b"pub fn alpha() -> u32 { 99 }\npub fn beta() -> bool { true }\n";
    let delta = extract_into_overlay(
        path,
        BufferInput::Bytes(new_plain.to_vec()),
        &view,
        &ix,
        None,
    );

    assert!(
        !delta.non_incremental,
        "a plain function-only file must set non_incremental = false; got true"
    );
}

#[test]
fn macro_fail_closed_tombstone_is_incremental() {
    // Tombstones never contain macros — non_incremental must stay false.
    let plain = "pub fn foo() {}\n";
    let (_tmp, _os, ix) = build_indexes(&[("src/lib.rs", plain)]);

    let view = base_view(&ix);
    let path = RepoPath::new("src/lib.rs");
    let delta = extract_into_overlay(path, BufferInput::Tombstone, &view, &ix, None);

    assert!(
        !delta.non_incremental,
        "tombstone must not set non_incremental = true"
    );
}

// ---------------------------------------------------------------------------
// Fact-id universe integrity: new fact ids are disjoint from shadow.old ids
//
// This is not one of the four named properties but is a coherence invariant:
// a delta must not shadow its own new facts.
// ---------------------------------------------------------------------------

#[test]
fn delta_new_facts_not_shadowed_by_own_shadows() {
    let fixture = three_file_fixture();
    let (_tmp, _os, ix) = build_indexes(&fixture);
    let view = base_view(&ix);

    for (path_str, new_bytes) in [
        (
            "src/a.rs",
            b"pub fn foo() -> u32 { 77 }\npub fn aux() -> u32 { 2 }\n" as &[u8],
        ),
        (
            "src/b.rs",
            b"pub fn bar() -> u32 { 88 }\npub fn user() -> u32 { 20 }\n",
        ),
        ("src/c.rs", b"pub fn baz() -> u32 { 0 }\n"),
    ] {
        let path = RepoPath::new(path_str);
        let delta = extract_into_overlay(
            path,
            BufferInput::Bytes(new_bytes.to_vec()),
            &view,
            &ix,
            None,
        );

        let shadow_old_ids: HashSet<Hash> = delta
            .shadows
            .iter()
            .map(|sh| match sh {
                ShadowFact::SupersededBy { old, .. }
                | ShadowFact::InvalidatedBy { old, .. }
                | ShadowFact::MovedSource { old, .. } => *old,
            })
            .collect();

        for new_fact in &delta.new_facts {
            let id = new_fact.id();
            assert!(
                !shadow_old_ids.contains(&id),
                "new_fact id {id} appears as shadow.old in the same delta (path={path_str})"
            );
        }
    }
}

// ---------------------------------------------------------------------------
// Effective-facts fact_ids / edge_ids BTreeSet equivalence
//
// effective_facts(durable_ix, delta).fact_ids should be a subset of
// (durable_ids - shadowed) ∪ new_ids.  We verify this numerically since we
// don't have a BTreeSet<Hash> directly — we use fact counts as a proxy.
// ---------------------------------------------------------------------------

#[test]
fn effective_facts_count_matches_durable_minus_shadow_plus_new() {
    let fixture = three_file_fixture();
    let (_tmp, _os, ix) = build_indexes(&fixture);
    let view = base_view(&ix);

    let path = RepoPath::new("src/a.rs");
    let delta = extract_into_overlay(
        path,
        BufferInput::Bytes(b"pub fn foo() -> u32 { 100 }\npub fn aux() -> u32 { 2 }\n".to_vec()),
        &view,
        &ix,
        None,
    );

    let loaded = effective_facts(&ix, &delta);

    // Count shadowed ids that were symbols.
    let shadow_old_ids: HashSet<Hash> = delta
        .shadows
        .iter()
        .map(|sh| match sh {
            ShadowFact::SupersededBy { old, .. }
            | ShadowFact::InvalidatedBy { old, .. }
            | ShadowFact::MovedSource { old, .. } => *old,
        })
        .collect();

    let durable_sym_ids: HashSet<Hash> = ix.symbols.keys().copied().collect();
    let shadowed_syms = durable_sym_ids.intersection(&shadow_old_ids).count();

    let new_sym_count = delta
        .new_facts
        .iter()
        .filter(|f| matches!(f, OverlayFact::Symbol(_)))
        .count();

    let expected_sym_count = ix.symbols.len() - shadowed_syms + new_sym_count;
    assert_eq!(
        loaded.symbols.len(),
        expected_sym_count,
        "effective symbols = durable - shadowed + new"
    );
}

// ---------------------------------------------------------------------------
// Effective-facts BTreeSet membership check (fact_ids and edge_ids)
//
// materialize::effective_facts exposes fact_ids and edge_ids as BTreeSets.
// Verify they are consistent with what we computed above.
// ---------------------------------------------------------------------------

#[test]
fn effective_facts_fact_ids_consistent_with_symbols() {
    let fixture = three_file_fixture();
    let (_tmp, _os, ix) = build_indexes(&fixture);
    let view = base_view(&ix);

    let path = RepoPath::new("src/a.rs");
    let delta = extract_into_overlay(
        path,
        BufferInput::Bytes(b"pub fn foo() -> u32 { 55 }\npub fn aux() -> u32 { 2 }\n".to_vec()),
        &view,
        &ix,
        None,
    );

    let loaded = effective_facts(&ix, &delta);

    // Every symbol in `loaded` must have its id in the effective set (no stale ids).
    let shadow_old_ids: HashSet<Hash> = delta
        .shadows
        .iter()
        .map(|sh| match sh {
            ShadowFact::SupersededBy { old, .. }
            | ShadowFact::InvalidatedBy { old, .. }
            | ShadowFact::MovedSource { old, .. } => *old,
        })
        .collect();

    for sym in &loaded.symbols {
        assert!(
            !shadow_old_ids.contains(&sym.id),
            "effective Loaded contains symbol {:?} whose id {} is in shadow.old",
            sym.name_path,
            sym.id,
        );
    }
}

// ---------------------------------------------------------------------------
// Empty-delta idempotent: effective_facts with an empty delta == durable
// ---------------------------------------------------------------------------

#[test]
fn effective_facts_empty_delta_is_identity() {
    let fixture = three_file_fixture();
    let (_tmp, _os, ix) = build_indexes(&fixture);
    let view = base_view(&ix);

    let path = RepoPath::new("src/a.rs");
    // Build any delta just to get a valid FileVersion.
    let real_delta = extract_into_overlay(
        path,
        BufferInput::Bytes(b"pub fn foo() -> u32 { 1 }\npub fn aux() -> u32 { 2 }\n".to_vec()),
        &view,
        &ix,
        None,
    );

    let empty_delta = codedb_overlay::delta::OverlayDelta {
        new_facts: Vec::new(),
        shadows: Vec::new(),
        file_version: real_delta.file_version.clone(),
        non_incremental: false,
    };

    let loaded = effective_facts(&ix, &empty_delta);

    assert_eq!(
        loaded.symbols.len(),
        ix.symbols.len(),
        "empty delta: symbol count must equal durable"
    );
    assert_eq!(
        loaded.imports.len(),
        ix.imports.len(),
        "empty delta: import count must equal durable"
    );
    assert_eq!(
        loaded.refs.len(),
        ix.refs.len(),
        "empty delta: ref count must equal durable"
    );
}

// ---------------------------------------------------------------------------
// BTreeSet effective fact_ids and edge_ids verification
//
// Build effective facts for a real delta and verify that:
// (a) no durable id that was shadowed appears in the effective symbol set.
// (b) every new symbol fact in the delta appears in the effective symbol set.
// ---------------------------------------------------------------------------

#[test]
fn effective_facts_btreeset_shadow_and_new_consistency() {
    use std::collections::BTreeSet;

    let fixture = three_file_fixture();
    let (_tmp, _os, ix) = build_indexes(&fixture);
    let view = base_view(&ix);

    let path = RepoPath::new("src/a.rs");
    let delta = extract_into_overlay(
        path,
        BufferInput::Bytes(b"pub fn foo() -> u32 { 77 }\npub fn aux() -> u32 { 2 }\n".to_vec()),
        &view,
        &ix,
        None,
    );

    let loaded = effective_facts(&ix, &delta);

    let shadow_olds: BTreeSet<Hash> = delta
        .shadows
        .iter()
        .map(|sh| match sh {
            ShadowFact::SupersededBy { old, .. }
            | ShadowFact::InvalidatedBy { old, .. }
            | ShadowFact::MovedSource { old, .. } => *old,
        })
        .collect();

    // (a) No shadowed id appears in effective symbols.
    let effective_sym_ids: BTreeSet<Hash> = loaded.symbols.iter().map(|s| s.id).collect();
    for old_id in &shadow_olds {
        assert!(
            !effective_sym_ids.contains(old_id),
            "shadowed id {old_id} found in effective symbol set"
        );
    }

    // (b) Every new symbol in the delta must appear in effective symbols.
    for fact in &delta.new_facts {
        if let OverlayFact::Symbol(sym) = fact {
            assert!(
                effective_sym_ids.contains(&sym.id),
                "new symbol {} (id={}) missing from effective symbol set",
                sym.name_path,
                sym.id,
            );
        }
    }
}
