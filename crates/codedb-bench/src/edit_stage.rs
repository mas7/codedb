//! Editor-model trait, mock, and sandboxed apply-and-test harness.
//!
//! This module provides:
//!
//! - [`EditorModel`] — a trait for models that produce unified-diff patches.
//! - [`MockEditor`] — a test double that returns a fixed patch string.
//! - [`render_prompt`] — renders a deterministic edit prompt from a task and context items.
//! - [`EditOutcome`] — the result of applying and testing a patch.
//! - [`apply_and_test`] — applies a patch to a git worktree and runs `cargo test`.

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::replay::BenchError;
use crate::types::{SurfacedItem, TestSignal};

// ---------------------------------------------------------------------------
// EditorModel trait
// ---------------------------------------------------------------------------

/// A model that produces a unified-diff patch for a given prompt.
pub trait EditorModel {
    /// Generate a unified-diff patch for the given `prompt`.
    ///
    /// # Errors
    ///
    /// Returns [`BenchError`] if the model call fails.
    fn edit(&self, prompt: &str) -> Result<String, BenchError>;

    /// A short identifier for this editor model, used to stamp the benchmark report.
    ///
    /// Must be stable and deterministic (same binary → same id).
    fn id(&self) -> String;
}

// ---------------------------------------------------------------------------
// MockEditor
// ---------------------------------------------------------------------------

/// A mock editor that always returns a fixed patch string.
///
/// Useful for deterministic tests that do not require a real language model.
pub struct MockEditor {
    patch: String,
}

impl MockEditor {
    /// Create a `MockEditor` that returns `patch` for every `edit` call.
    pub fn returning(patch: impl Into<String>) -> Self {
        Self {
            patch: patch.into(),
        }
    }
}

impl EditorModel for MockEditor {
    fn edit(&self, _prompt: &str) -> Result<String, BenchError> {
        Ok(self.patch.clone())
    }

    fn id(&self) -> String {
        "mock".to_owned()
    }
}

// ---------------------------------------------------------------------------
// render_prompt
// ---------------------------------------------------------------------------

/// Render the edit prompt from a task description and a list of surfaced items.
///
/// The template is identical for ALL arms; it embeds the task text followed by
/// each item's file, byte range, and exact content.  The result is deterministic:
/// same inputs → identical string.
pub fn render_prompt(task_text: &str, items: &[SurfacedItem]) -> String {
    let mut buf = String::new();
    buf.push_str("Task: ");
    buf.push_str(task_text);
    buf.push_str("\n\n");
    buf.push_str("Context:\n");
    for item in items {
        buf.push_str(&format!(
            "File: {}\nRange: {}..{}\n```\n{}\n```\n\n",
            item.file, item.byte_range.0, item.byte_range.1, item.content
        ));
    }
    buf
}

// ---------------------------------------------------------------------------
// EditOutcome
// ---------------------------------------------------------------------------

/// The result of applying a patch to a worktree and running the test suite.
///
/// The `turns_used` / `edited_files` / `recovered_tests` fields are the
/// **reflection accumulator** for the inner-loop feedback path (P5): a task that
/// recovered a test it had broken (an R1 repeat-hazard) exposes the hazard sites
/// and the catching tests here, so the bin can distill + deposit a `FailureFact`.
/// One-shot editors leave `turns_used = 1` and `recovered_tests` empty (no R1).
#[derive(Debug, Clone, Default)]
pub struct EditOutcome {
    /// `true` if `git apply` succeeded.
    pub applied: bool,
    /// `true` if `cargo test` passed (only meaningful when `applied` is `true`).
    pub passed: bool,
    /// `true` if the test suite was killed due to the timeout.
    pub timed_out: bool,
    /// Turns the loop actually used (1 for a one-shot editor). `rework_turns` is
    /// `turns_used - 1`.
    pub turns_used: u32,
    /// Repo-relative files the task edited (hazard sites for a failure lesson).
    pub edited_files: std::collections::BTreeSet<String>,
    /// Test names that flipped fail→pass across the loop (the catching tests).
    pub recovered_tests: std::collections::BTreeSet<String>,
}

/// Test names reported `ok` in a `cargo test` output block.
///
/// Parses the stable `test <name> ... ok` lines cargo prints per test. Pure and
/// deterministic; ignores summary/`FAILED`/`ignored` lines.
#[must_use]
pub fn passing_tests(output: &str) -> std::collections::BTreeSet<String> {
    parse_test_lines(output, "ok")
}

/// Test names reported `FAILED` in a `cargo test` output block.
#[must_use]
pub fn failing_tests(output: &str) -> std::collections::BTreeSet<String> {
    parse_test_lines(output, "FAILED")
}

fn parse_test_lines(output: &str, status: &str) -> std::collections::BTreeSet<String> {
    output
        .lines()
        .filter_map(|line| {
            let rest = line.trim().strip_prefix("test ")?;
            // Form: "test <name> ... <status>". Split off the " ... " suffix.
            let (name, tail) = rest.split_once(" ... ")?;
            (tail.trim() == status && !name.is_empty()).then(|| name.trim().to_owned())
        })
        .collect()
}

// ---------------------------------------------------------------------------
// RAII worktree guard
// ---------------------------------------------------------------------------

struct WorktreeGuard<'a> {
    repo: &'a Path,
    worktree_path: std::path::PathBuf,
    active: bool,
}

impl<'a> WorktreeGuard<'a> {
    fn new(repo: &'a Path, worktree_path: std::path::PathBuf) -> Self {
        Self {
            repo,
            worktree_path,
            active: true,
        }
    }
}

impl Drop for WorktreeGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            // Best-effort: ignore errors in cleanup.
            let _ = Command::new("git")
                .arg("-C")
                .arg(self.repo)
                .args(["worktree", "remove", "--force"])
                .arg(&self.worktree_path)
                .output();
            // Also remove the directory if it still exists.
            let _ = std::fs::remove_dir_all(&self.worktree_path);
        }
    }
}

// ---------------------------------------------------------------------------
// apply_and_test
// ---------------------------------------------------------------------------

/// Apply `patch` to a detached worktree at `parent_sha` and run `cargo test`.
///
/// # Sandbox guarantee
///
/// The source `repo` is never modified.  All changes live in a temporary git
/// worktree that is removed (via [`WorktreeGuard`]) before this function
/// returns, even on error.
///
/// # Algorithm
///
/// 1. Acquire a unique worktree path and add it via `git worktree add --detach`.
/// 2. Write `patch` to a temp file and apply it with `git apply`.
///    - On failure: return `EditOutcome { applied: false, .. }`.
/// 3. Spawn `cargo test` in the worktree, capturing output.
/// 4. Poll `child.try_wait()` every 10 ms until the process exits or `timeout`
///    elapses.  On timeout: `child.kill()` then `timed_out = true`.
/// 5. The RAII guard removes the worktree on drop.
///
/// # Errors
///
/// Returns [`BenchError`] for git subprocess or I/O failures in the setup phase.
/// Test-runner failures are captured in [`EditOutcome`], not propagated.
pub fn apply_and_test(
    repo: &Path,
    parent_sha: &str,
    patch: &str,
    test_signal: &TestSignal,
    timeout: Duration,
) -> Result<EditOutcome, BenchError> {
    // Generate a unique worktree path that does NOT yet exist.
    // We create a TempDir to get a unique name, then drop it (deleting the dir)
    // so that `git worktree add` can recreate it.
    let wt_tmp = tempfile::TempDir::new().map_err(BenchError::Io)?;
    let wt_path = wt_tmp.path().to_path_buf();
    drop(wt_tmp);

    // Add the worktree at parent_sha.
    let add_out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["worktree", "add", "--detach"])
        .arg(&wt_path)
        .arg(parent_sha)
        .output()
        .map_err(BenchError::Io)?;

    if !add_out.status.success() {
        let stderr = String::from_utf8_lossy(&add_out.stderr);
        return Err(BenchError::Git(format!("worktree add failed: {stderr}")));
    }

    // RAII guard — cleans up the worktree even on early return.
    let _guard = WorktreeGuard::new(repo, wt_path.clone());

    // Write the patch to a file inside the worktree directory.
    let patch_file = wt_path.join("__bench_patch.diff");
    std::fs::write(&patch_file, patch).map_err(BenchError::Io)?;

    // Apply the patch.
    let apply_out = Command::new("git")
        .arg("-C")
        .arg(&wt_path)
        .args(["apply"])
        .arg(&patch_file)
        .output()
        .map_err(BenchError::Io)?;

    if !apply_out.status.success() {
        return Ok(EditOutcome {
            applied: false,
            passed: false,
            timed_out: false,
            ..Default::default()
        });
    }

    // Build the test command.
    // Oracle = unit + integration tests (`--lib --tests`); doctests are SKIPPED.
    // On the benchmark repos doctests are documentation examples — empirically
    // ~100% of the test runtime but ~0% of a bug fix's pass/fail signal, which
    // lives in the unit/integration tests. Running them per turn is pure overhead.
    // (cargo still cannot scope by source file, so the whole unit+integration
    // suite runs — the honest, arm-agnostic correctness oracle.)
    let _ = test_signal;
    let mut cmd = Command::new("cargo");
    cmd.arg("test")
        .args(["--lib", "--tests"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(&wt_path);

    let mut child = cmd.spawn().map_err(BenchError::Io)?;

    // Poll with timeout.
    let start = Instant::now();
    let passed;
    let timed_out;
    loop {
        match child.try_wait().map_err(BenchError::Io)? {
            Some(status) => {
                passed = status.success();
                timed_out = false;
                break;
            }
            None => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait(); // reap to avoid zombie
                    passed = false;
                    timed_out = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    Ok(EditOutcome {
        applied: true,
        passed,
        timed_out,
        turns_used: 1,
        ..Default::default()
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tokens::count_tokens;
    use std::collections::BTreeSet;
    use std::process::Command as Cmd;

    // -----------------------------------------------------------------------
    // render_prompt tests
    // -----------------------------------------------------------------------

    #[test]
    fn parse_passing_and_failing_test_names() {
        let output = concat!(
            "running 3 tests\n",
            "test mod::a_ok ... ok\n",
            "test mod::b_fails ... FAILED\n",
            "test mod::c_ignored ... ignored\n",
            "\nfailures:\n    mod::b_fails\n",
            "test result: FAILED. 1 passed; 1 failed; 1 ignored;\n",
        );
        let pass = passing_tests(output);
        assert!(pass.contains("mod::a_ok"));
        assert!(!pass.contains("mod::b_fails"));
        assert!(!pass.contains("mod::c_ignored"));
        let fail = failing_tests(output);
        assert!(fail.contains("mod::b_fails"));
        assert!(!fail.contains("mod::a_ok"));
        // Empty / non-test output yields empty sets.
        assert!(passing_tests("Compiling foo v0.1.0\nFinished\n").is_empty());
    }

    #[test]
    fn render_prompt_deterministic() {
        let items = vec![
            SurfacedItem {
                file: "src/lib.rs".to_owned(),
                byte_range: (0, 14),
                est_tokens: count_tokens(14),
                content: "pub mod auth;\n".to_owned(),
            },
            SurfacedItem {
                file: "src/auth.rs".to_owned(),
                byte_range: (0, 42),
                est_tokens: count_tokens(42),
                content: "pub fn authenticate() -> bool { true }\n".to_owned(),
            },
        ];

        let p1 = render_prompt("authenticate user", &items);
        let p2 = render_prompt("authenticate user", &items);
        assert_eq!(p1, p2, "render_prompt must be deterministic");

        // Spot-check structure.
        assert!(p1.starts_with("Task: authenticate user\n\n"));
        assert!(p1.contains("File: src/lib.rs\n"));
        assert!(p1.contains("Range: 0..14\n"));
        assert!(p1.contains("pub mod auth;\n"));
        assert!(p1.contains("File: src/auth.rs\n"));
    }

    #[test]
    fn render_prompt_snapshot() {
        let items = vec![SurfacedItem {
            file: "src/main.rs".to_owned(),
            byte_range: (10, 50),
            est_tokens: count_tokens(40),
            content: "fn main() {}\n".to_owned(),
        }];

        let expected = concat!(
            "Task: do something\n\n",
            "Context:\n",
            "File: src/main.rs\n",
            "Range: 10..50\n",
            "```\n",
            "fn main() {}\n",
            "\n", // content has trailing \n, so the template adds another \n before ```
            "```\n\n",
        );

        assert_eq!(render_prompt("do something", &items), expected);
    }

    #[test]
    fn render_prompt_empty_items() {
        let p = render_prompt("task text", &[]);
        assert_eq!(p, "Task: task text\n\nContext:\n");
    }

    // -----------------------------------------------------------------------
    // MockEditor tests
    // -----------------------------------------------------------------------

    #[test]
    fn mock_editor_returns_fixed_patch() {
        let editor = MockEditor::returning("the patch");
        assert_eq!(editor.edit("any prompt").expect("edit"), "the patch");
        // Calling again with a different prompt still returns the same patch.
        assert_eq!(editor.edit("other prompt").expect("edit"), "the patch");
    }

    // -----------------------------------------------------------------------
    // Timeout mechanism test (direct, no cargo involved)
    // -----------------------------------------------------------------------

    /// Tests the polling-and-kill loop directly using `sleep 10` as the child.
    ///
    /// This verifies the timeout mechanism without paying a cargo build cost.
    #[cfg(unix)]
    #[test]
    fn timeout_kills_child() {
        use std::time::{Duration, Instant};

        let mut child = Cmd::new("sleep")
            .arg("10")
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn sleep");

        let timeout = Duration::from_millis(50);
        let start = Instant::now();
        let timed_out;
        loop {
            match child.try_wait().expect("try_wait") {
                Some(_) => {
                    timed_out = false;
                    break;
                }
                None => {
                    if start.elapsed() >= timeout {
                        child.kill().expect("kill");
                        child.wait().expect("wait");
                        timed_out = true;
                        break;
                    }
                    std::thread::sleep(Duration::from_millis(5));
                }
            }
        }
        assert!(timed_out, "sleep 10 should time out with 50ms timeout");
    }

    // -----------------------------------------------------------------------
    // Synthetic cargo-crate apply_and_test tests
    // -----------------------------------------------------------------------

    fn init_git_repo(path: &std::path::Path) {
        let run = |args: &[&str]| {
            assert!(
                Cmd::new("git")
                    .arg("-C")
                    .arg(path)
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
    }

    fn git_commit_all(path: &std::path::Path, message: &str) -> String {
        let out = |args: &[&str]| {
            Cmd::new("git")
                .arg("-C")
                .arg(path)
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

    /// Build a minimal cargo workspace in `dir` with a failing test.
    ///
    /// Returns the SHA of the commit (the "parent" for `apply_and_test`).
    fn build_failing_crate(dir: &std::path::Path) -> String {
        init_git_repo(dir);

        // Write a minimal Cargo.toml.
        std::fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"bench-test-crate\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .expect("write Cargo.toml");

        // src/lib.rs with a FAILING test.
        std::fs::create_dir_all(dir.join("src")).expect("mkdir src");
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn answer() -> u32 { 0 }\n\n#[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    fn check_answer() {\n        assert_eq!(answer(), 42);\n    }\n}\n",
        )
        .expect("write src/lib.rs");

        git_commit_all(dir, "initial failing test")
    }

    /// Unified diff that fixes `answer()` to return `42`.
    fn passing_patch() -> &'static str {
        concat!(
            "--- a/src/lib.rs\n",
            "+++ b/src/lib.rs\n",
            "@@ -1,4 +1,4 @@\n",
            "-pub fn answer() -> u32 { 0 }\n",
            "+pub fn answer() -> u32 { 42 }\n",
            " \n",
            " #[cfg(test)]\n",
            " mod tests {\n",
        )
    }

    /// Unified diff that leaves the function still wrong (returns 1, still fails).
    fn still_failing_patch() -> &'static str {
        concat!(
            "--- a/src/lib.rs\n",
            "+++ b/src/lib.rs\n",
            "@@ -1,4 +1,4 @@\n",
            "-pub fn answer() -> u32 { 0 }\n",
            "+pub fn answer() -> u32 { 1 }\n",
            " \n",
            " #[cfg(test)]\n",
            " mod tests {\n",
        )
    }

    /// A patch with nonsense content that cannot apply.
    fn malformed_patch() -> &'static str {
        "this is not a valid unified diff\n"
    }

    #[test]
    fn apply_and_test_passing_patch_succeeds() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let repo = dir.path();
        let sha = build_failing_crate(repo);

        let outcome = apply_and_test(
            repo,
            &sha,
            passing_patch(),
            &TestSignal::RepoDefault,
            Duration::from_secs(120),
        )
        .expect("apply_and_test");

        assert!(outcome.applied, "patch should apply");
        assert!(outcome.passed, "fixed test should pass");
        assert!(!outcome.timed_out, "should not time out");
    }

    #[test]
    fn apply_and_test_failing_patch_applied_but_fails() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let repo = dir.path();
        let sha = build_failing_crate(repo);

        let outcome = apply_and_test(
            repo,
            &sha,
            still_failing_patch(),
            &TestSignal::RepoDefault,
            Duration::from_secs(120),
        )
        .expect("apply_and_test");

        assert!(outcome.applied, "patch should apply");
        assert!(!outcome.passed, "still-failing test should not pass");
        assert!(!outcome.timed_out, "should not time out");
    }

    #[test]
    fn apply_and_test_malformed_patch_not_applied() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let repo = dir.path();
        let sha = build_failing_crate(repo);

        let outcome = apply_and_test(
            repo,
            &sha,
            malformed_patch(),
            &TestSignal::RepoDefault,
            Duration::from_secs(120),
        )
        .expect("apply_and_test");

        assert!(!outcome.applied, "malformed patch must not apply");
        assert!(!outcome.passed);
        assert!(!outcome.timed_out);
    }

    /// Verify sandbox: source repo is byte-unchanged and worktree dir is cleaned up.
    #[test]
    fn apply_and_test_sandbox_isolation() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let repo = dir.path();
        let sha = build_failing_crate(repo);

        // Capture the original content of src/lib.rs.
        let original = std::fs::read(repo.join("src/lib.rs")).expect("read src/lib.rs");

        // We need to track the worktree path to verify cleanup.
        // We'll do this by counting git worktree list entries before and after.
        let worktrees_before: usize = {
            let out = Cmd::new("git")
                .arg("-C")
                .arg(repo)
                .args(["worktree", "list"])
                .output()
                .expect("git worktree list");
            String::from_utf8_lossy(&out.stdout).lines().count()
        };

        apply_and_test(
            repo,
            &sha,
            passing_patch(),
            &TestSignal::RepoDefault,
            Duration::from_secs(120),
        )
        .expect("apply_and_test");

        // Source repo's src/lib.rs must be unchanged.
        let after = std::fs::read(repo.join("src/lib.rs")).expect("read src/lib.rs after");
        assert_eq!(
            original, after,
            "source repo src/lib.rs must be byte-unchanged after apply_and_test"
        );

        // Worktree count must return to what it was before (cleanup worked).
        let worktrees_after: usize = {
            let out = Cmd::new("git")
                .arg("-C")
                .arg(repo)
                .args(["worktree", "list"])
                .output()
                .expect("git worktree list");
            String::from_utf8_lossy(&out.stdout).lines().count()
        };
        assert_eq!(
            worktrees_before, worktrees_after,
            "worktree count must return to baseline after cleanup"
        );
    }

    /// Verify that surfaced_files and surfaced_symbols in a BTreeSet work correctly.
    #[test]
    fn surfaced_sets_populated() {
        let items = [
            SurfacedItem {
                file: "src/a.rs".to_owned(),
                byte_range: (0, 10),
                est_tokens: count_tokens(10),
                content: "a".repeat(10),
            },
            SurfacedItem {
                file: "src/b.rs".to_owned(),
                byte_range: (0, 20),
                est_tokens: count_tokens(20),
                content: "b".repeat(20),
            },
        ];
        let files: BTreeSet<String> = items.iter().map(|i| i.file.clone()).collect();
        assert!(files.contains("src/a.rs"));
        assert!(files.contains("src/b.rs"));
    }
}
