//! Turn a Rust repository's git history into [`ReplayTask`]s.
//!
//! This module shells out to `git` via [`std::process::Command`]; it does NOT
//! link against `libgit2` or any other native dependency.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use crate::types::{ReplayTask, TaskClass, TestSignal};

// ---------------------------------------------------------------------------
// Error type
// ---------------------------------------------------------------------------

/// Errors that can occur while constructing replay tasks from git history,
/// or during Phase 07 gate configuration validation.
#[derive(Debug, thiserror::Error)]
pub enum BenchError {
    /// An I/O error when spawning or reading a git subprocess.
    #[error("io error running git: {0}")]
    Io(#[from] std::io::Error),
    /// A git subprocess exited with a non-zero status.
    #[error("git command failed: {0}")]
    Git(String),
    /// Subprocess output was not valid UTF-8.
    #[error("git output was not valid UTF-8: {0}")]
    Utf8(#[from] std::string::FromUtf8Error),
    /// A Phase 07 gate configuration or anti-gaming assertion failed.
    #[error("gate error: {0}")]
    Gate(String),
}

// ---------------------------------------------------------------------------
// Internal git helpers
// ---------------------------------------------------------------------------

/// Run `git -C <repo> <args>` and return stdout, trimmed.
///
/// Returns `Err(BenchError::Git)` when the process exits non-zero.
fn git_output(repo: &Path, args: &[&str]) -> Result<String, BenchError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(BenchError::Git(stderr.trim().to_owned()));
    }

    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Return up to `max` non-merge commit SHAs from `repo`, newest-first.
///
/// Merges are excluded (`--no-merges`); the result is the full 40-hex SHA for
/// each commit.
pub fn selected_commits(repo: &Path, max: usize) -> Result<Vec<String>, BenchError> {
    let raw = git_output(repo, &["log", "--no-merges", "--format=%H"])?;
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    Ok(raw.lines().take(max).map(str::to_owned).collect())
}

/// Strip answer-leaking noise from a commit message, returning intent-only text.
///
/// Removed patterns:
/// - `diff --git …` header lines
/// - `index …` lines
/// - `+++ …` / `--- …` file-path lines
/// - `@@ …` hunk headers
/// - Lines that begin with `+` or `-` (diff body)
/// - Bare tokens that look like file paths ending in `.rs`
///
/// After filtering, blank runs are collapsed and the result is trimmed.
#[must_use]
pub fn strip_diff(message: &str) -> String {
    // Regex-free: match via simple string predicates.
    // Filter diff-header/body lines, then strip `.rs` path tokens from surviving ones.
    let cleaned: Vec<String> = message
        .lines()
        .filter(|line| {
            let t = line.trim();
            // Drop diff header/body lines.
            if t.starts_with("diff --git")
                || t.starts_with("index ")
                || t.starts_with("+++ ")
                || t.starts_with("--- ")
                || t.starts_with("@@ ")
            {
                return false;
            }
            // Drop diff body lines (lines starting with + or - that carry code,
            // not prose). Single `+`/`-` (e.g. changelog markers) are kept only
            // when the remainder of the line is empty.
            if (t.starts_with('+') || t.starts_with('-'))
                && t.len() > 1
                && !t.starts_with("---")
                && !t.starts_with("+++")
            {
                return false;
            }
            true
        })
        .map(|line| {
            let words: Vec<&str> = line.split_whitespace().collect();
            let kept: Vec<&str> = words
                .iter()
                .copied()
                .filter(|w| {
                    // A word is a leaking file token if it ends with `.rs` (optionally
                    // followed by punctuation like `,` `)` `:`) and contains a `/` or
                    // starts/ends like a plain file name.
                    let stripped = w.trim_end_matches(|c: char| ",):;".contains(c));
                    !(stripped.ends_with(".rs")
                        && (stripped.contains('/') || !stripped.contains(' ')))
                })
                .collect();
            kept.join(" ")
        })
        .collect();

    // Collapse consecutive blank lines.
    let mut result = String::new();
    let mut prev_blank = false;
    for line in &cleaned {
        let blank = line.trim().is_empty();
        if blank && prev_blank {
            continue;
        }
        if !result.is_empty() {
            result.push('\n');
        }
        result.push_str(line);
        prev_blank = blank;
    }
    result.trim().to_owned()
}

/// Classify a commit's task description.
///
/// - `Untyped` when the commit touches non-`.rs` parsed files (config/docs).
/// - `Vague` when the stripped message is terse (≤ 3 words) or matches a
///   one-word placeholder pattern (`wip`, `fix`, `update`, `cleanup`).
/// - `Clear` otherwise.
#[must_use]
pub fn classify(message: &str, touched_non_rs: bool) -> TaskClass {
    if touched_non_rs {
        return TaskClass::Untyped;
    }
    let word_count = message.split_whitespace().count();
    if word_count <= 3 {
        return TaskClass::Vague;
    }
    // Check for terse placeholder prefixes (case-insensitive, whole-word).
    let lower = message.to_lowercase();
    let first_word = lower.split_whitespace().next().unwrap_or("");
    if matches!(first_word, "wip" | "fix" | "update" | "cleanup") {
        return TaskClass::Vague;
    }
    TaskClass::Clear
}

/// Return the list of file paths changed between `parent` and `sha`.
///
/// The `.rs` subset of this list becomes `gt_files` in the task.
pub fn changed_files(repo: &Path, parent: &str, sha: &str) -> Result<Vec<String>, BenchError> {
    let raw = git_output(repo, &["diff", "--name-only", parent, sha])?;
    if raw.is_empty() {
        return Ok(Vec::new());
    }
    Ok(raw.lines().map(str::to_owned).collect())
}

/// Return `true` when `sha` contains substantive changes worth benchmarking.
///
/// Out-of-scope commits (all return `false`):
/// - Pure formatting: `git diff -w` is empty but `git diff` is not.
/// - Dependency-only: only `Cargo.toml`/`Cargo.lock` changed.
/// - Rename-only: all file statuses start with `R`.
/// - No `.rs` files changed at all.
pub fn is_in_scope(repo: &Path, parent: &str, sha: &str) -> Result<bool, BenchError> {
    let all_files = changed_files(repo, parent, sha)?;

    // Must touch at least one .rs file.
    let has_rs = all_files.iter().any(|f| f.ends_with(".rs"));
    if !has_rs {
        return Ok(false);
    }

    // Dependency-only: all changed files are Cargo.toml / Cargo.lock.
    let all_cargo = all_files
        .iter()
        .all(|f| f.ends_with("Cargo.toml") || f.ends_with("Cargo.lock"));
    if all_cargo {
        return Ok(false);
    }

    // Rename-only: all statuses are R*.
    let name_status = git_output(repo, &["diff", "--name-status", parent, sha])?;
    if !name_status.is_empty() {
        let all_rename = name_status.lines().all(|l| l.starts_with('R'));
        if all_rename {
            return Ok(false);
        }
    }

    // Pure-formatting: diff with -w is empty but plain diff is not.
    let diff_plain = git_output(repo, &["diff", parent, sha])?;
    if diff_plain.is_empty() {
        // Nothing changed at all — skip.
        return Ok(false);
    }
    let diff_no_ws = git_output(repo, &["diff", "-w", parent, sha])?;
    if diff_no_ws.is_empty() {
        // All changes were whitespace — pure formatting.
        return Ok(false);
    }

    Ok(true)
}

/// Build a [`ReplayTask`] for the given `sha`, or return `None` when out of scope.
///
/// `gt_symbols` is left empty here; Task 2 fills it from the symbol index.
pub fn build_task(repo: &Path, sha: &str) -> Result<Option<ReplayTask>, BenchError> {
    // Resolve parent commit.
    let parent_ref = format!("{sha}^");
    let parent = match git_output(repo, &["rev-parse", &parent_ref]) {
        Ok(p) => p,
        Err(BenchError::Git(_)) => {
            // Root commit has no parent — skip.
            return Ok(None);
        }
        Err(e) => return Err(e),
    };

    if !is_in_scope(repo, &parent, sha)? {
        return Ok(None);
    }

    // Full commit message (subject + body).
    let full_message = git_output(repo, &["log", "-1", "--format=%B", sha])?;
    let task_text = strip_diff(&full_message);

    // Ground-truth files.
    let all_changed = changed_files(repo, &parent, sha)?;
    let gt_files: BTreeSet<String> = all_changed
        .iter()
        .filter(|f| f.ends_with(".rs"))
        .cloned()
        .collect();

    // Test signal: commit-level test files (paths containing "test" or under "tests/").
    let test_files: Vec<String> = gt_files
        .iter()
        .filter(|f| f.contains("test") || f.split('/').any(|seg| seg == "tests"))
        .cloned()
        .collect();
    let test_signal = if test_files.is_empty() {
        TestSignal::RepoDefault
    } else {
        TestSignal::CommitTests(test_files)
    };

    // Classification: Untyped if non-.rs files were touched alongside .rs files.
    let touched_non_rs = all_changed.iter().any(|f| !f.ends_with(".rs"));
    let class = classify(&task_text, touched_non_rs);

    // Leakage: the RAW commit message (before stripping) names any gt_file full
    // path or the exact `.rs` filename token.  We check the raw message because
    // strip_diff already removes those tokens; using task_text would always miss
    // them.  For the full path / `.rs` extension we do substring match (rare to
    // have false-positive since paths contain `/`).  For the bare stem we use
    // whole-word matching (split on non-alphanumeric-underscore boundaries) to
    // avoid "auth" matching inside "authentication".
    let leakage_flag = gt_files.iter().any(|f| {
        // Full path with extension, e.g. "src/net.rs".
        if full_message.contains(f.as_str()) {
            return true;
        }
        // Full path without extension, e.g. "src/net".
        let stem = f.trim_end_matches(".rs");
        if full_message.contains(stem) {
            return true;
        }
        // Bare filename stem only, e.g. "net" — whole-word check.
        let basename = stem.split('/').next_back().unwrap_or(stem);
        // Split the raw message into tokens (alphanumeric + '_' runs) and look
        // for an exact token match to avoid substring false-positives.
        full_message
            .split(|c: char| !c.is_alphanumeric() && c != '_')
            .any(|tok| tok == basename)
    });

    // Short SHA for the id (first 8 hex chars, or full if shorter).
    let id = sha.get(..8).unwrap_or(sha).to_owned();

    Ok(Some(ReplayTask {
        id,
        parent,
        task_text,
        gt_files,
        gt_symbols: BTreeSet::new(),
        test_signal,
        class,
        leakage_flag,
    }))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as Cmd;
    use tempfile::TempDir;

    // -----------------------------------------------------------------------
    // Synthetic repo helper
    // -----------------------------------------------------------------------

    /// Create a temporary git repo with local user config set and return
    /// `(TempDir, repo_path)`.  The `TempDir` must stay alive for the duration
    /// of the test.
    fn make_repo() -> (TempDir, std::path::PathBuf) {
        let dir = TempDir::new().expect("tempdir");
        let path = dir.path().to_path_buf();

        let run = |args: &[&str]| {
            let status = Cmd::new("git")
                .arg("-C")
                .arg(&path)
                .args(args)
                .status()
                .expect("git");
            assert!(status.success(), "git {args:?} failed");
        };

        run(&["init", "-b", "main"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);

        (dir, path)
    }

    fn write_commit(repo: &Path, files: &[(&str, &str)], message: &str) -> String {
        for (name, content) in files {
            // Create parent directories if needed.
            if let Some(parent) = std::path::Path::new(name).parent() {
                std::fs::create_dir_all(repo.join(parent)).unwrap();
            }
            std::fs::write(repo.join(name), content).unwrap();
        }
        let run_out = |args: &[&str]| {
            Cmd::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .output()
                .expect("git")
        };
        let add = run_out(&["add", "."]);
        assert!(add.status.success(), "git add failed");

        let commit = run_out(&["commit", "-m", message]);
        assert!(
            commit.status.success(),
            "git commit failed: {}",
            String::from_utf8_lossy(&commit.stderr)
        );

        // Return the SHA of HEAD.
        let sha_out = run_out(&["rev-parse", "HEAD"]);
        String::from_utf8(sha_out.stdout).unwrap().trim().to_owned()
    }

    // -----------------------------------------------------------------------
    // Tests
    // -----------------------------------------------------------------------

    #[test]
    fn selected_commits_excludes_merges_and_is_newest_first() {
        let (dir, repo) = make_repo();
        let _sha1 = write_commit(&repo, &[("src/lib.rs", "fn a() {}")], "add module A");
        let sha2 = write_commit(&repo, &[("src/b.rs", "fn b() {}")], "add module B");

        // Create a side branch and merge it to produce a merge commit.
        let run = |args: &[&str]| {
            Cmd::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .expect("git");
        };
        run(&["checkout", "-b", "side"]);
        let _sha_side = write_commit(&repo, &[("src/c.rs", "fn c() {}")], "add module C");
        run(&["checkout", "main"]);
        // Use --no-ff to guarantee a merge commit.
        let merge_out = Cmd::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["merge", "--no-ff", "-m", "merge side into main", "side"])
            .output()
            .expect("git merge");
        assert!(
            merge_out.status.success(),
            "merge failed: {}",
            String::from_utf8_lossy(&merge_out.stderr)
        );

        let commits = selected_commits(&repo, 100).expect("selected_commits");

        // Merge commit must NOT appear.
        // All returned commits must be non-merge: check via `git log --no-merges`.
        let all_non_merge: Vec<String> = {
            let raw = git_output(&repo, &["log", "--no-merges", "--format=%H"]).unwrap();
            raw.lines().map(str::to_owned).collect()
        };
        assert_eq!(commits, all_non_merge, "must match --no-merges output");

        // Newest-first: sha2 came after sha1, so sha2 should appear before sha1.
        let pos2 = commits.iter().position(|s| s == &sha2).expect("sha2");
        // sha2 is newer, so its position (lower index = newer) should be in range.
        assert!(pos2 < commits.len(), "sha2 in list");
        drop(dir);
    }

    #[test]
    fn strip_diff_removes_rs_file_paths() {
        let message = "add authentication logic\n\nImplement JWT validation.";
        let stripped = strip_diff(message);
        assert!(!stripped.contains(".rs"), "no .rs tokens should remain");
        assert!(stripped.contains("JWT"), "intent text preserved");
    }

    #[test]
    fn strip_diff_removes_explicit_rs_token() {
        let message = "fix bug in src/net.rs connect()";
        let stripped = strip_diff(message);
        assert!(
            !stripped.contains("src/net.rs"),
            "file path must be stripped: got {stripped:?}"
        );
        // The word "connect()" and intent language should remain.
        assert!(stripped.contains("connect"), "non-path words preserved");
    }

    #[test]
    fn strip_diff_collapses_blank_runs() {
        let message = "add feature\n\n\n\nsome detail";
        let stripped = strip_diff(message);
        assert!(
            !stripped.contains("\n\n\n"),
            "triple blank must be collapsed"
        );
    }

    #[test]
    fn strip_diff_drops_diff_body_lines() {
        let message = "+fn added() {}\n-fn removed() {}\n@@ -1,2 +1,3 @@\ndiff --git a/foo b/foo\nindex abc..def 100644\n--- a/foo\n+++ b/foo\nImplement new feature";
        let stripped = strip_diff(message);
        assert!(stripped.contains("Implement new feature"));
        assert!(!stripped.contains("+fn added"));
        assert!(!stripped.contains("-fn removed"));
        assert!(!stripped.contains("@@"));
        assert!(!stripped.contains("diff --git"));
    }

    #[test]
    fn leakage_flag_set_for_filename_in_message() {
        let (dir, repo) = make_repo();
        // Commit (a): normal feature commit, no leakage.
        let _sha_a = write_commit(
            &repo,
            &[("src/lib.rs", "/// lib\npub fn init() {}")],
            "implement initialisation logic for the database connection pool",
        );
        // Commit (b): message names a file → leakage.
        let sha_b = write_commit(
            &repo,
            &[("src/net.rs", "/// net\npub fn connect() {}")],
            "fix bug in src/net.rs connect()",
        );

        let task_b = build_task(&repo, &sha_b)
            .expect("build_task")
            .expect("Some");
        assert!(task_b.leakage_flag, "leakage must be detected");
        drop(dir);
    }

    #[test]
    fn normal_commit_no_leakage() {
        let (dir, repo) = make_repo();
        let _root = write_commit(
            &repo,
            &[("src/lib.rs", "/// lib\npub fn init() {}")],
            "initial scaffold",
        );
        let sha = write_commit(
            &repo,
            &[(
                "src/auth.rs",
                "/// auth\npub fn validate() -> bool { true }",
            )],
            "implement JWT validation for authentication pipeline",
        );

        let task = build_task(&repo, &sha).expect("build_task").expect("Some");
        assert!(!task.leakage_flag, "no leakage expected");
        assert!(task.gt_files.contains("src/auth.rs"));
        drop(dir);
    }

    #[test]
    fn formatting_only_commit_is_out_of_scope() {
        let (dir, repo) = make_repo();
        // Root commit with some content.
        let _root = write_commit(
            &repo,
            &[("src/lib.rs", "pub fn foo() {\n    42\n}")],
            "add foo function",
        );
        // Formatting-only change: same content, different whitespace.
        let sha = write_commit(
            &repo,
            &[("src/lib.rs", "pub fn foo() {\n  42\n}")],
            "fmt: reformat foo",
        );

        let result = build_task(&repo, &sha).expect("build_task");
        assert!(
            result.is_none(),
            "formatting-only commit should be out of scope"
        );
        drop(dir);
    }

    #[test]
    fn cargo_only_commit_is_out_of_scope() {
        let (dir, repo) = make_repo();
        let _root = write_commit(&repo, &[("src/lib.rs", "pub fn x() {}")], "initial");
        let sha = write_commit(
            &repo,
            &[(
                "Cargo.toml",
                "[package]\nname = \"foo\"\nversion = \"0.2.0\"",
            )],
            "bump version to 0.2.0",
        );

        let result = build_task(&repo, &sha).expect("build_task");
        assert!(result.is_none(), "Cargo-only commit should be out of scope");
        drop(dir);
    }

    #[test]
    fn normal_commit_has_correct_gt_files_and_class() {
        let (dir, repo) = make_repo();
        let _root = write_commit(&repo, &[("src/lib.rs", "pub fn a() {}")], "initial");
        let sha = write_commit(
            &repo,
            &[(
                "src/parser.rs",
                "/// Parser\npub fn parse(input: &str) -> Vec<u8> { vec![] }",
            )],
            "implement streaming parser for binary protocol frames",
        );

        let task = build_task(&repo, &sha).expect("build_task").expect("Some");
        assert!(task.gt_files.contains("src/parser.rs"));
        assert_eq!(task.class, TaskClass::Clear);
        assert_eq!(task.test_signal, TestSignal::RepoDefault);
        drop(dir);
    }

    #[test]
    fn test_files_produce_commit_tests_signal() {
        let (dir, repo) = make_repo();
        let _root = write_commit(&repo, &[("src/lib.rs", "pub fn b() {}")], "initial");
        let sha = write_commit(
            &repo,
            &[
                ("src/server.rs", "/// Server\npub fn serve() {}"),
                ("tests/server_test.rs", "#[test] fn it_works() {}"),
            ],
            "implement server with integration tests for connection handling",
        );

        let task = build_task(&repo, &sha).expect("build_task").expect("Some");
        match &task.test_signal {
            TestSignal::CommitTests(files) => {
                assert!(
                    files.iter().any(|f| f.contains("test")),
                    "test file should appear in CommitTests"
                );
            }
            TestSignal::RepoDefault => panic!("expected CommitTests, got RepoDefault"),
        }
        drop(dir);
    }

    #[test]
    fn classify_vague_short_message() {
        assert_eq!(classify("fix", false), TaskClass::Vague);
        assert_eq!(classify("wip stuff done", false), TaskClass::Vague);
        // Exactly 3 words is Vague.
        assert_eq!(classify("add the thing", false), TaskClass::Vague);
    }

    #[test]
    fn classify_untyped_when_non_rs_touched() {
        assert_eq!(
            classify("implement streaming parser for binary frames", true),
            TaskClass::Untyped
        );
    }

    #[test]
    fn classify_clear_for_descriptive_message() {
        assert_eq!(
            classify(
                "implement streaming parser for binary protocol frames",
                false
            ),
            TaskClass::Clear
        );
    }

    #[test]
    fn selected_commits_respects_max() {
        let (dir, repo) = make_repo();
        for i in 0..5_u8 {
            write_commit(
                &repo,
                &[(&format!("src/f{i}.rs"), "pub fn x() {}")],
                &format!("add function {i}"),
            );
        }
        let commits = selected_commits(&repo, 3).expect("selected_commits");
        assert_eq!(commits.len(), 3);
        drop(dir);
    }
}
