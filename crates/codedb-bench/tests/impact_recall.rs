//! TDD fixtures for the IMPACT axis: name-grep caller baseline (Task 3),
//! the codedb IMPACT arm (Task 4), the attribution ablation (Task 5), the
//! CONTRACTS precision test (Task 6), and the per-task IMPACT record + aggregate
//! (Task 7).
//!
//! ## What this tests (Task 3)
//!
//! * A synthetic 2-commit repo where `src/b.rs` contains a function `target`
//!   that is changed in the child commit (the seed), and `src/a.rs` textually
//!   contains the identifier `target` (a caller), while `src/c.rs` does not.
//! * The name-grep caller baseline [`namegrep_caller_files`] over seed short
//!   name `"target"` must return `["src/a.rs"]` — the files that contain the
//!   name, with the seed's own file (`src/b.rs`) excluded.
//! * `src/c.rs` must NOT appear (it has no textual reference to `target`).
//!
//! ## What this tests (Task 4)
//!
//! * The same two-file fixture (`src/a.rs::caller` calls `src/b.rs::target`),
//!   built into a full [`ParentSnapshot`] so the reference graph is available.
//! * [`impact_frontier`] seeded from `"target"` (the changed symbol) at depth 2
//!   must return an upstream frontier that includes `src/a.rs` (the caller's
//!   file) and does NOT include `src/b.rs` (the seed file, excluded from
//!   both prediction and ground truth by [`seed_files_of`]).
//! * This is the "graph beats grep where grep can't" positive case — a direct
//!   evidence that the blast-radius graph earns `depth1 > depth0`.
//!
//! ## What this tests (Task 5)
//!
//! * ATTRIBUTION ablation: the LOCATE-B1 rematch.  On the two-file fixture,
//!   `impact_frontier(depth=0)` yields `blast_recall == 0` (no hops), while
//!   `impact_frontier(depth=1)` yields `blast_recall == 1.0` (caller found).
//!   The test asserts `depth0_recall < depth1_recall` — the mechanical proof that
//!   the *graph* (not just seeding) drives the recall.  If depth 0 ties depth 1,
//!   the graph is idle and the IMPACT claim must be killed.
//! * Edge-kind ablation: [`impact_frontier_filtered`] lets the sweep restrict the
//!   frontier to specific edge kinds.  A `Calls`-only filter must still surface
//!   `src/a.rs` on the fixture; an empty filter must yield no files.
//!
//! ## What this tests (Task 6)
//!
//! * CONTRACTS precision (P2): does narrowing to Renegotiated-only upstream files
//!   keep most of the blast_recall at fewer files?
//! * Shape proof: on `SeededChange::two_case_fixture`, a signature change produces
//!   a Renegotiated contract and a body change produces a Preserved contract — the
//!   structural classification is correct before any runtime oracle is consulted.
//! * Structural Renegotiated-only recall: on the two-file graph fixture, feeding
//!   a `SignatureModified` change for `target` to [`contracts_renegotiated_files`]
//!   must surface `src/a.rs` (the upstream caller), giving `blast_recall == 1.0`.
//!   When the change is `BodyModified` (Preserved), the Renegotiated set is empty
//!   and `blast_recall` falls to `0.0`.  This is the model-free precision signal:
//!   only signature/removal changes produce actionable Renegotiated contracts.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command as Cmd;

use codedb_bench::contract_gate::{run_seeded_case, SeededChange};
use codedb_bench::impact::{
    contracts_renegotiated_files, impact_frontier, impact_frontier_filtered, namegrep_caller_files,
    seed_files_of,
};
use codedb_bench::impact_report::{aggregate_impact, ImpactDirection, PerImpactRecord};
use codedb_bench::metrics::{blast_recall, frontier_files, ripple_files};
use codedb_bench::snapshot::build_parent_snapshot;
use codedb_context::contracts::ChangeKind;
use codedb_context::frontier::FrontierDirection;
use codedb_resolve::{Confidence, EdgeKind};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_repo() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().to_path_buf();
    let run = |args: &[&str]| {
        assert!(
            Cmd::new("git")
                .arg("-C")
                .arg(&path)
                .args(args)
                .status()
                .expect("git")
                .success(),
            "git {args:?} failed"
        );
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test"]);
    (dir, path)
}

fn write_commit(repo: &Path, files: &[(&str, &str)], message: &str) -> String {
    for (name, content) in files {
        if let Some(parent) = std::path::Path::new(name).parent() {
            std::fs::create_dir_all(repo.join(parent)).expect("mkdir");
        }
        std::fs::write(repo.join(name), content).expect("write");
    }
    let out = |args: &[&str]| {
        Cmd::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .expect("git")
    };
    assert!(out(&["add", "."]).status.success());
    let commit = out(&["commit", "-m", message]);
    assert!(
        commit.status.success(),
        "commit failed: {}",
        String::from_utf8_lossy(&commit.stderr)
    );
    let sha = out(&["rev-parse", "HEAD"]);
    String::from_utf8(sha.stdout)
        .expect("utf8")
        .trim()
        .to_owned()
}

// ---------------------------------------------------------------------------
// Task 3: namegrep_caller_files
// ---------------------------------------------------------------------------

/// Build the two-commit repo described in the module doc:
///
/// - `src/b.rs` — defines `pub fn target()` (the seed symbol; this is what gets
///   "changed" in the child commit). Its short name is `"target"`.
/// - `src/a.rs` — contains a call `target()` (textual reference to `target`).
/// - `src/c.rs` — completely unrelated; never mentions `target`.
///
/// Parent commit has all three files. Child commit touches `src/b.rs` (the seed
/// file). The baseline is run against the PARENT SHA so it sees all three files.
fn setup_caller_repo() -> (tempfile::TempDir, std::path::PathBuf, String) {
    let (dir, repo) = make_repo();

    // Parent: three files; src/a.rs calls target(), src/c.rs does not.
    let parent_sha = write_commit(
        &repo,
        &[
            (
                "src/b.rs",
                "/// The target function.\npub fn target() -> bool { true }\n",
            ),
            (
                "src/a.rs",
                "/// Calls target.\npub fn caller() -> bool { target() }\n",
            ),
            (
                "src/c.rs",
                "/// Completely unrelated function.\npub fn unrelated() -> u32 { 42 }\n",
            ),
        ],
        "add target, caller, and unrelated",
    );

    // Child commit: touch src/b.rs (change the seed symbol).
    write_commit(
        &repo,
        &[(
            "src/b.rs",
            "/// The target function (updated).\npub fn target() -> bool { false }\n",
        )],
        "change target",
    );

    (dir, repo, parent_sha)
}

/// The name-grep caller baseline must:
///
/// * Return `["src/a.rs"]` for seed short name `"target"` at the parent SHA.
/// * NOT include `src/b.rs` (the seed file, excluded by `seed_files`).
/// * NOT include `src/c.rs` (it has no textual reference to `target`).
#[test]
fn namegrep_caller_files_finds_caller_excludes_seed() {
    let (_dir, repo, parent_sha) = setup_caller_repo();

    let seed_short_names = vec!["target".to_owned()];
    let seed_files: BTreeSet<String> = ["src/b.rs".to_owned()].into_iter().collect();

    let result = namegrep_caller_files(&repo, &parent_sha, &seed_short_names, &seed_files)
        .expect("namegrep_caller_files must not error");

    // src/a.rs contains `target` and is NOT the seed file → must be included.
    assert!(
        result.contains(&"src/a.rs".to_owned()),
        "src/a.rs must be in result (it calls target); got: {result:?}"
    );

    // src/b.rs is the seed file → must be excluded even though it defines `target`.
    assert!(
        !result.contains(&"src/b.rs".to_owned()),
        "src/b.rs (seed file) must NOT be in result; got: {result:?}"
    );

    // src/c.rs has no reference to `target` → must not appear.
    assert!(
        !result.contains(&"src/c.rs".to_owned()),
        "src/c.rs must NOT be in result (no reference to target); got: {result:?}"
    );
}

/// When no files (other than the seed's own file) contain the seed name, the
/// result must be an empty list — not an error.
#[test]
fn namegrep_caller_files_empty_when_no_callers() {
    let (_dir, repo, parent_sha) = setup_caller_repo();

    // A seed name that appears nowhere in the repo.
    let seed_short_names = vec!["xyzzy_no_such_name_anywhere".to_owned()];
    let seed_files: BTreeSet<String> = ["src/b.rs".to_owned()].into_iter().collect();

    let result = namegrep_caller_files(&repo, &parent_sha, &seed_short_names, &seed_files)
        .expect("must not error on no matches");

    assert!(
        result.is_empty(),
        "expected empty result when name not found; got: {result:?}"
    );
}

/// Multiple seed names are all searched; union of matched files (minus seed files)
/// is returned in first-seen order, deduped.
#[test]
fn namegrep_caller_files_multiple_names_union() {
    let (_dir, repo, parent_sha) = setup_caller_repo();

    // Search for both "target" and "unrelated" — src/a.rs has "target",
    // src/c.rs has "unrelated".
    let seed_short_names = vec!["target".to_owned(), "unrelated".to_owned()];
    // Seed files are b.rs (defines target) and c.rs (defines unrelated).
    let seed_files: BTreeSet<String> = ["src/b.rs".to_owned(), "src/c.rs".to_owned()]
        .into_iter()
        .collect();

    let result = namegrep_caller_files(&repo, &parent_sha, &seed_short_names, &seed_files)
        .expect("must not error");

    // src/a.rs calls target() → must appear.
    assert!(
        result.contains(&"src/a.rs".to_owned()),
        "src/a.rs must be in result; got: {result:?}"
    );
    // No result should be in seed_files.
    for f in &result {
        assert!(
            !seed_files.contains(f),
            "seed file {f} must not appear in result; got: {result:?}"
        );
    }
    // Result must be deduped (each file at most once).
    let mut deduped = result.clone();
    deduped.dedup();
    assert_eq!(result, deduped, "result must not contain duplicate paths");
}

// ---------------------------------------------------------------------------
// Task 4: impact_frontier — seed from changed symbols, walk the graph
// ---------------------------------------------------------------------------

/// Build the two-file repo for the IMPACT arm test.
///
/// Layout:
///   - `src/b.rs` — defines `pub fn target()` (the "changed" seed symbol).
///   - `src/a.rs` — imports and calls `target()` (the expected upstream caller).
///   - `src/lib.rs` — declares both modules so the crate compiles and the
///     resolver can trace the cross-file `Calls` edge.
///
/// Parent commit has all three files.  Child commit modifies `src/b.rs`.
/// The [`ParentSnapshot`] is built from the PARENT SHA so the graph reflects
/// the state of the codebase before the change.
fn setup_impact_repo() -> (tempfile::TempDir, std::path::PathBuf, String) {
    let (dir, repo) = make_repo();

    // Parent: three files.
    // src/a.rs explicitly imports the symbol from src/b.rs using `use crate::b::target;`
    // so the extractor / resolver can wire a cross-file Calls edge.
    let parent_sha = write_commit(
        &repo,
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/b.rs", "/// The target function.\npub fn target() {}\n"),
            (
                "src/a.rs",
                "use crate::b::target;\n/// Calls target.\npub fn caller() { target(); }\n",
            ),
        ],
        "add target and caller",
    );

    // Child commit: touch src/b.rs (change the seed symbol).
    write_commit(
        &repo,
        &[(
            "src/b.rs",
            "/// The target function (updated).\npub fn target() { let _ = 1; }\n",
        )],
        "change target",
    );

    (dir, repo, parent_sha)
}

/// The codedb IMPACT arm must:
///
/// * Resolve `"target"` to a seed symbol from the parent snapshot.
/// * Walk the UPSTREAM frontier (inbound `Calls` edges) from `target`.
/// * Return `src/a.rs` (where `caller` lives) in the upstream frontier files.
/// * NOT return `src/b.rs` (the seed file — excluded by [`seed_files_of`]).
///
/// This is the "graph beats grep" positive case: the structural `Calls` edge
/// lets codedb find the cross-file caller without relying on text matching.
#[test]
fn impact_frontier_upstream_finds_caller_excludes_seed_file() {
    let (_dir, repo, parent_sha) = setup_impact_repo();

    // Build the parent snapshot (extract → resolve → index).
    let snap = build_parent_snapshot(&repo, &parent_sha)
        .expect("build_parent_snapshot must succeed on the fixture");

    // The oracle says `target` was the changed symbol.
    let gt_symbols: BTreeSet<String> = ["target".to_owned()].into_iter().collect();

    // Derive seed files (src/b.rs, where `target` lives).
    let sf = seed_files_of(&snap, &gt_symbols);
    assert!(
        sf.contains("src/b.rs"),
        "seed_files_of must include src/b.rs (where target is defined); got: {sf:?}"
    );

    // Walk the frontier at depth 2 (the production default) with a Probable floor.
    let front = impact_frontier(&snap, &gt_symbols, 2, Confidence::Probable);

    // Extract upstream files, excluding the seed file.
    let up_files = frontier_files(&front.items, Some(FrontierDirection::Upstream), &sf);

    assert!(
        up_files.contains(&"src/a.rs".to_owned()),
        "upstream frontier must include src/a.rs (caller of target); got: {up_files:?}"
    );
    assert!(
        !up_files.contains(&"src/b.rs".to_owned()),
        "src/b.rs (seed file) must NOT appear in upstream frontier files; got: {up_files:?}"
    );
}

/// At depth 0 (no hops from seeds), the upstream frontier is empty because
/// seeds are never emitted as their own frontier items and depth 0 means "do
/// not traverse any edges."  This is the LOCATE-B1 rematch: if depth 0 already
/// yields the same recall as depth 2, the graph is idle.  Here depth 0 must
/// produce an empty upstream set, confirming the code lever works.
#[test]
fn impact_frontier_depth0_upstream_is_empty() {
    let (_dir, repo, parent_sha) = setup_impact_repo();

    let snap =
        build_parent_snapshot(&repo, &parent_sha).expect("build_parent_snapshot must succeed");

    let gt_symbols: BTreeSet<String> = ["target".to_owned()].into_iter().collect();
    let sf = seed_files_of(&snap, &gt_symbols);

    // depth = 0: no hops → no upstream items (seeds are never emitted).
    let front = impact_frontier(&snap, &gt_symbols, 0, Confidence::Probable);
    let up_files = frontier_files(&front.items, Some(FrontierDirection::Upstream), &sf);

    assert!(
        up_files.is_empty(),
        "depth 0 must yield an empty upstream frontier; got: {up_files:?}"
    );
}

// ---------------------------------------------------------------------------
// Task 5: ATTRIBUTION ablation — depth lever + blast_recall comparison
// ---------------------------------------------------------------------------

/// ATTRIBUTION ablation: the LOCATE-B1 rematch.
///
/// On the two-file fixture:
/// - depth 0 → no hops → no upstream items → `blast_recall == 0` (or `None` if
///   ripple is also empty, but the fixture has `src/a.rs` as the changed ripple
///   file, so `blast_recall == Some(0.0)`).
/// - depth 1 → one hop from `target` to `caller` in `src/a.rs` → upstream
///   frontier includes `src/a.rs` → `blast_recall == Some(1.0)`.
///
/// `depth0_recall < depth1_recall` is the mechanical proof that the *graph*
/// (not just seeding) drives the recall.  This is the inverse of LOCATE-B1
/// (there, depth 0 tied all depths because graph expansion added nothing).
/// If on the real sweep depth 0 ties depth 2, the IMPACT-graph claim must be
/// killed honestly.
#[test]
fn attribution_ablation_depth0_recall_less_than_depth1_recall() {
    let (_dir, repo, parent_sha) = setup_impact_repo();

    let snap = build_parent_snapshot(&repo, &parent_sha)
        .expect("build_parent_snapshot must succeed for ablation test");

    // The oracle: `target` was the changed symbol; `src/b.rs` is the seed file.
    // The ground-truth ripple is `src/a.rs` (changed along with `src/b.rs` in the
    // same commit — the file that calls `target`).
    let gt_symbols: BTreeSet<String> = ["target".to_owned()].into_iter().collect();
    let sf = seed_files_of(&snap, &gt_symbols);

    // Ground-truth changed files = seed file + caller file.
    // The ripple (gt_files \ seed_files) = {src/a.rs}.
    let gt_files: BTreeSet<String> = ["src/a.rs".to_owned(), "src/b.rs".to_owned()]
        .into_iter()
        .collect();
    let ripple = ripple_files(&gt_files, &sf);
    assert!(
        !ripple.is_empty(),
        "fixture ripple must be non-empty (src/a.rs); got: {ripple:?}"
    );

    // depth 0: no hops → empty upstream frontier → blast_recall = 0.
    let front0 = impact_frontier(&snap, &gt_symbols, 0, Confidence::Probable);
    let files0 = frontier_files(&front0.items, Some(FrontierDirection::Upstream), &sf);
    let recall0 = blast_recall(&files0, &ripple).unwrap_or(0.0);

    // depth 1: one hop → upstream frontier includes src/a.rs → blast_recall = 1.0.
    let front1 = impact_frontier(&snap, &gt_symbols, 1, Confidence::Probable);
    let files1 = frontier_files(&front1.items, Some(FrontierDirection::Upstream), &sf);
    let recall1 = blast_recall(&files1, &ripple).expect("depth-1 frontier must surface the ripple");

    assert!(
        recall0 < recall1,
        "depth0 blast_recall ({recall0}) must be < depth1 blast_recall ({recall1}); \
         graph must earn its keep — if equal, IMPACT claim is dead"
    );
    // Sanity: depth 1 must recover all ripple files on the fixture.
    assert!(
        (recall1 - 1.0).abs() < 1e-6,
        "depth1 must give recall 1.0 on the two-file fixture; got {recall1}"
    );
}

/// Edge-kind ablation: `impact_frontier_filtered` keeps only frontier items
/// whose `why` chain contains at least one edge of an allowed kind.
///
/// On the two-file fixture the `Calls` edge from `caller` → `target` is the
/// only blast-relevant edge.  A `Calls`-only filter must still surface
/// `src/a.rs`; filtering to `TestsCovers`-only (no such edge exists) must
/// yield no files.
#[test]
fn edge_kind_ablation_calls_only_finds_caller() {
    let (_dir, repo, parent_sha) = setup_impact_repo();

    let snap = build_parent_snapshot(&repo, &parent_sha)
        .expect("build_parent_snapshot must succeed for edge-kind ablation");

    let gt_symbols: BTreeSet<String> = ["target".to_owned()].into_iter().collect();
    let sf = seed_files_of(&snap, &gt_symbols);

    // Calls-only filter: the direct cross-file call from `caller` to `target`.
    let front_calls = impact_frontier_filtered(
        &snap,
        &gt_symbols,
        2,
        Confidence::Probable,
        &[EdgeKind::Calls],
    );
    let files_calls = frontier_files(&front_calls.items, Some(FrontierDirection::Upstream), &sf);
    assert!(
        files_calls.contains(&"src/a.rs".to_owned()),
        "Calls-only filter must surface src/a.rs (the direct caller); got: {files_calls:?}"
    );

    // TestsCovers-only: no such edge in the fixture → no upstream files.
    let front_tests = impact_frontier_filtered(
        &snap,
        &gt_symbols,
        2,
        Confidence::Probable,
        &[EdgeKind::TestsCovers],
    );
    let files_tests = frontier_files(&front_tests.items, Some(FrontierDirection::Upstream), &sf);
    assert!(
        files_tests.is_empty(),
        "TestsCovers-only filter must yield no files on the fixture; got: {files_tests:?}"
    );
}

// ---------------------------------------------------------------------------
// Task 6: CONTRACTS precision — structural Preserved/Renegotiated split
// ---------------------------------------------------------------------------

/// Shape proof: `SeededChange::two_case_fixture` + `run_seeded_case` proves the
/// runtime-oracle view that the frontier correctly classifies a signature break
/// as Renegotiated (caught) and a body change as Preserved (safe).
///
/// This is the **runtime oracle** path (guard tests are executed).  The test
/// confirms the P2 gate infrastructure works before we rely on the structural
/// (model-free) classification in subsequent tests.
#[test]
fn contracts_shape_proof_seeded_fixture_classifies_correctly() {
    let scenario = SeededChange::two_case_fixture();
    let outcome = run_seeded_case(&scenario).expect("run_seeded_case must succeed on fixture");

    // Fail-closed: no Preserved firewall may actually break.
    assert_eq!(
        outcome.score.preserved_violations, 0,
        "Preserved firewalls must not break (silent regression): {:?}",
        outcome.score
    );

    // The signature break (x_sig) must be caught as Renegotiated.
    assert!(
        outcome.score.renegotiated_caught >= 1,
        "at least one Renegotiated break must be caught (the x_sig signature change): {:?}",
        outcome.score
    );

    // Renegotiated recall must be >= 0.90 (the P2 gate threshold).
    assert!(
        outcome.score.renegotiated_recall() >= 0.90,
        "renegotiated_recall must be >= 0.90; got {:.4}: {:?}",
        outcome.score.renegotiated_recall(),
        outcome.score
    );
}

/// Structural (model-free) classification: on the two-file graph fixture, a
/// `SignatureModified` change to `target` produces Renegotiated upstream
/// contracts for `src/a.rs` (the direct caller), so
/// `contracts_renegotiated_files` returns `["src/a.rs"]`.
///
/// This is the model-free analog of the runtime guard-test oracle: no tests are
/// executed, only the graph structure (`Calls` edges from `target` inbound) and
/// the `ChangeKind → upstream_status` rule.
#[test]
fn contracts_renegotiated_files_signature_change_surfaces_caller() {
    let (_dir, repo, parent_sha) = setup_impact_repo();

    let snap = build_parent_snapshot(&repo, &parent_sha)
        .expect("build_parent_snapshot must succeed on impact fixture");

    let gt_symbols: BTreeSet<String> = ["target".to_owned()].into_iter().collect();
    let sf = seed_files_of(&snap, &gt_symbols);

    // A signature change on `target` renegotiates every upstream contract
    // (i.e. every caller's reliance is now the real blast radius).
    let change_kinds: Vec<(String, ChangeKind)> =
        vec![("target".to_owned(), ChangeKind::SignatureModified)];

    let renegotiated =
        contracts_renegotiated_files(&snap, &change_kinds, &sf, Confidence::Probable);

    assert!(
        renegotiated.contains(&"src/a.rs".to_owned()),
        "Renegotiated-only upstream must include src/a.rs (caller of target); \
         got: {renegotiated:?}"
    );
    assert!(
        !renegotiated.contains(&"src/b.rs".to_owned()),
        "src/b.rs (seed file) must NOT appear in Renegotiated files; \
         got: {renegotiated:?}"
    );
}

/// Structural (model-free) classification: a `BodyModified` change to `target`
/// yields only Preserved contracts (body changes do not renegotiate the
/// caller's reliance), so `contracts_renegotiated_files` returns an empty list.
///
/// Comparing `blast_recall` of the Renegotiated-only set (0.0) to the full
/// frontier (1.0) proves the precision signal: Renegotiated files are exactly
/// the actionable blast subset; Preserved files are safe to skip for blast
/// prediction.
#[test]
fn contracts_renegotiated_files_body_change_yields_empty() {
    let (_dir, repo, parent_sha) = setup_impact_repo();

    let snap = build_parent_snapshot(&repo, &parent_sha)
        .expect("build_parent_snapshot must succeed on impact fixture");

    let gt_symbols: BTreeSet<String> = ["target".to_owned()].into_iter().collect();
    let sf = seed_files_of(&snap, &gt_symbols);

    // A body-only change on `target` preserves every upstream contract.
    let change_kinds: Vec<(String, ChangeKind)> =
        vec![("target".to_owned(), ChangeKind::BodyModified)];

    let renegotiated =
        contracts_renegotiated_files(&snap, &change_kinds, &sf, Confidence::Probable);

    assert!(
        renegotiated.is_empty(),
        "BodyModified must yield no Renegotiated upstream files (all Preserved); \
         got: {renegotiated:?}"
    );
}

/// Precision comparison: on the two-file fixture with a `SignatureModified`
/// seed, the Renegotiated-only blast_recall equals the full frontier
/// blast_recall (both are 1.0).  This is the ideal case: contracts add
/// *precision* (fewer files, same recall) when the change is truly interface-
/// breaking.
///
/// In this fixture the full frontier and the Renegotiated frontier are
/// identical (there is only one caller, and it is Renegotiated), so both arms
/// score 1.0.  The test asserts `renegotiated_recall >= full_recall * 0.99`
/// (i.e., Renegotiated does not lose recall vs the full frontier on this
/// fixture).
#[test]
fn contracts_precision_renegotiated_recall_not_less_than_full_on_signature_change() {
    let (_dir, repo, parent_sha) = setup_impact_repo();

    let snap =
        build_parent_snapshot(&repo, &parent_sha).expect("build_parent_snapshot must succeed");

    let gt_symbols: BTreeSet<String> = ["target".to_owned()].into_iter().collect();
    let sf = seed_files_of(&snap, &gt_symbols);

    // Ground-truth: both src/b.rs (seed) and src/a.rs (caller) were changed.
    // Ripple = {src/a.rs} (after removing seed file).
    let gt_files: BTreeSet<String> = ["src/a.rs".to_owned(), "src/b.rs".to_owned()]
        .into_iter()
        .collect();
    let ripple = ripple_files(&gt_files, &sf);
    assert!(!ripple.is_empty(), "fixture ripple must be non-empty");

    // Full upstream frontier blast_recall.
    let front = impact_frontier(&snap, &gt_symbols, 2, Confidence::Probable);
    let full_files = frontier_files(&front.items, Some(FrontierDirection::Upstream), &sf);
    let full_recall = blast_recall(&full_files, &ripple).unwrap_or(0.0);

    // Renegotiated-only blast_recall (SignatureModified).
    let change_kinds: Vec<(String, ChangeKind)> =
        vec![("target".to_owned(), ChangeKind::SignatureModified)];
    let renegotiated =
        contracts_renegotiated_files(&snap, &change_kinds, &sf, Confidence::Probable);
    let reneg_recall = blast_recall(&renegotiated, &ripple).unwrap_or(0.0);

    // Renegotiated-only must not lose recall vs the full frontier (on this fixture
    // they should be equal since all callers of a SignatureModified symbol are
    // Renegotiated).
    assert!(
        reneg_recall >= full_recall * 0.99,
        "Renegotiated blast_recall ({reneg_recall:.4}) must be >= full blast_recall \
         ({full_recall:.4}) * 0.99 on a signature-change fixture"
    );
}

// ---------------------------------------------------------------------------
// Task 7: per-task IMPACT records + blast_recall aggregate
// ---------------------------------------------------------------------------

/// Aggregation over synthetic `blast_recall` values for two arms.
///
/// Rules asserted:
/// * Tasks with `blast_recall == None` (empty-ripple, self-contained commits) are
///   skipped from the mean — they must not be treated as 0 or 1.
/// * The mean is computed only over the non-None records for each arm.
/// * Two arms (`codedb-impact`, `namegrep-caller`) produce independent aggregates.
/// * Bootstrap CI bounds satisfy `lo <= mean <= hi`.
#[test]
fn impact_aggregate_skips_none_and_computes_per_arm_mean() {
    // Synthetic records for two arms, three tasks each:
    //   task-1: codedb=Some(1.0), grep=Some(0.5)  (both arms hit part of ripple)
    //   task-2: codedb=Some(0.5), grep=Some(0.0)  (codedb better)
    //   task-3: codedb=None,      grep=None        (empty ripple → skipped)
    let records = vec![
        PerImpactRecord {
            task_id: "task-1".to_owned(),
            arm: "codedb-impact".to_owned(),
            blast_recall: Some(1.0),
            frontier_tokens: 100,
            n_ripple: 2,
            depth: 2,
            direction: ImpactDirection::Upstream,
        },
        PerImpactRecord {
            task_id: "task-1".to_owned(),
            arm: "namegrep-caller".to_owned(),
            blast_recall: Some(0.5),
            frontier_tokens: 200,
            n_ripple: 2,
            depth: 0,
            direction: ImpactDirection::Upstream,
        },
        PerImpactRecord {
            task_id: "task-2".to_owned(),
            arm: "codedb-impact".to_owned(),
            blast_recall: Some(0.5),
            frontier_tokens: 80,
            n_ripple: 1,
            depth: 2,
            direction: ImpactDirection::Upstream,
        },
        PerImpactRecord {
            task_id: "task-2".to_owned(),
            arm: "namegrep-caller".to_owned(),
            blast_recall: Some(0.0),
            frontier_tokens: 160,
            n_ripple: 1,
            depth: 0,
            direction: ImpactDirection::Upstream,
        },
        PerImpactRecord {
            task_id: "task-3".to_owned(),
            arm: "codedb-impact".to_owned(),
            blast_recall: None, // empty ripple → skip
            frontier_tokens: 0,
            n_ripple: 0,
            depth: 2,
            direction: ImpactDirection::Upstream,
        },
        PerImpactRecord {
            task_id: "task-3".to_owned(),
            arm: "namegrep-caller".to_owned(),
            blast_recall: None, // empty ripple → skip
            frontier_tokens: 0,
            n_ripple: 0,
            depth: 0,
            direction: ImpactDirection::Upstream,
        },
    ];

    let report = aggregate_impact(&records, 42);

    // Both arms must be present.
    assert!(
        report.by_arm.contains_key("codedb-impact"),
        "codedb-impact arm must be in by_arm; got keys: {:?}",
        report.by_arm.keys().collect::<Vec<_>>()
    );
    assert!(
        report.by_arm.contains_key("namegrep-caller"),
        "namegrep-caller arm must be in by_arm; got keys: {:?}",
        report.by_arm.keys().collect::<Vec<_>>()
    );

    // codedb-impact mean: (1.0 + 0.5) / 2 = 0.75 (task-3 skipped).
    let codedb_agg = &report.by_arm["codedb-impact"];
    let codedb_mean = codedb_agg
        .blast_recall_mean
        .expect("codedb-impact must have a non-None mean");
    assert!(
        (codedb_mean - 0.75).abs() < 1e-5,
        "codedb-impact mean must be 0.75; got {codedb_mean}"
    );

    // namegrep-caller mean: (0.5 + 0.0) / 2 = 0.25 (task-3 skipped).
    let grep_agg = &report.by_arm["namegrep-caller"];
    let grep_mean = grep_agg
        .blast_recall_mean
        .expect("namegrep-caller must have a non-None mean");
    assert!(
        (grep_mean - 0.25).abs() < 1e-5,
        "namegrep-caller mean must be 0.25; got {grep_mean}"
    );

    // Bootstrap CI must satisfy lo <= mean <= hi.
    if let Some((lo, hi)) = codedb_agg.blast_recall_ci {
        assert!(
            lo <= codedb_mean,
            "CI lo ({lo}) must be <= mean ({codedb_mean})"
        );
        assert!(
            codedb_mean <= hi,
            "mean ({codedb_mean}) must be <= CI hi ({hi})"
        );
    }

    // n_scored (non-None records per arm) must be 2 (tasks 1 and 2).
    assert_eq!(
        codedb_agg.n_scored, 2,
        "codedb-impact n_scored must be 2 (task-3 skipped); got {}",
        codedb_agg.n_scored
    );
    assert_eq!(
        grep_agg.n_scored, 2,
        "namegrep-caller n_scored must be 2 (task-3 skipped); got {}",
        grep_agg.n_scored
    );

    // Total tasks (including skipped) must be 3 per arm.
    assert_eq!(
        codedb_agg.n_total, 3,
        "codedb-impact n_total must be 3; got {}",
        codedb_agg.n_total
    );
}
