//! TDD fixtures for the IMPACT axis: name-grep caller baseline (Task 3).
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
//! This is the honest grep caller-finder the blast-recall claim is measured
//! against: `git grep -l -F -e <short_name> <parent> -- '*.rs'` with seed files
//! removed, no-checkout, exactly as the LOCATE baselines do it.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command as Cmd;

use codedb_bench::impact::namegrep_caller_files;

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
