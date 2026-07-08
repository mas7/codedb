//! TDD fixtures for the IMPACT axis: name-grep caller baseline (Task 3),
//! the codedb IMPACT arm (Task 4), and the attribution ablation (Task 5).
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

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command as Cmd;

use codedb_bench::impact::{
    impact_frontier, impact_frontier_filtered, namegrep_caller_files, seed_files_of,
};
use codedb_bench::metrics::{blast_recall, frontier_files, ripple_files};
use codedb_bench::snapshot::build_parent_snapshot;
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
