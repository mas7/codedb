//! Ground-truth extraction: derive the oracle set of changed files and symbols.
//!
//! [`ground_truth`] takes a [`ReplayTask`] (which already carries `gt_files`)
//! and the parent-commit [`ParentSnapshot`] built by [`crate::snapshot`], then
//! uses tight `git diff --unified=0` hunks to identify which parent-side byte
//! ranges were changed and maps each range start byte to its innermost
//! containing symbol via [`codedb_query::query::symbol_at`].
//!
//! **As-of guard:** only `parent_sha` content is read into the index (via
//! `ParentSnapshot`). The child commit's file content is never indexed; only
//! `git show <parent>:<file>` byte offsets are used for hunk line mapping.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use codedb_query::query::symbol_at;

use crate::replay::BenchError;
use crate::snapshot::ParentSnapshot;
use crate::types::ReplayTask;

// ---------------------------------------------------------------------------
// Public return type
// ---------------------------------------------------------------------------

/// The oracle ground truth for a single replay task.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GroundTruth {
    /// Repo-relative paths of changed `.rs` files.
    ///
    /// Identical to [`ReplayTask::gt_files`]; included here for
    /// self-containedness when the caller only has `GroundTruth`.
    pub files: BTreeSet<String>,
    /// Fully-qualified symbol `name_path`s of the innermost symbols that
    /// contain at least one changed parent-side line.
    ///
    /// Files whose content was pure additions (no parent content) contribute
    /// to `files` only; they do NOT contribute to `symbols`.
    pub symbols: BTreeSet<String>,
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Run `git -C <repo> <args>` and return raw stdout bytes (no UTF-8 requirement).
fn git_bytes(repo: &Path, args: &[&str]) -> Result<Vec<u8>, BenchError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(BenchError::Io)?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(BenchError::Git(stderr.trim().to_owned()));
    }

    Ok(output.stdout)
}

/// Run `git -C <repo> <args>` and return stdout as a trimmed UTF-8 string.
fn git_str(repo: &Path, args: &[&str]) -> Result<String, BenchError> {
    let bytes = git_bytes(repo, args)?;
    Ok(String::from_utf8(bytes)?.trim().to_owned())
}

/// Build a line-to-byte-offset table for `content`.
///
/// Returns a `Vec<u32>` where `line_starts[i]` is the byte offset of the
/// first byte of 1-based line `i+1` (so `line_starts[0]` = byte offset of
/// line 1, which is always 0).
///
/// The returned vec has exactly `line_count` entries, where `line_count` is
/// the number of `\n`-terminated lines plus any unterminated trailing content.
fn build_line_starts(content: &[u8]) -> Vec<u32> {
    let mut starts = vec![0u32];
    for (i, &b) in content.iter().enumerate() {
        if b == b'\n' {
            // The next line starts after this newline.
            starts.push((i + 1) as u32);
        }
    }
    starts
}

/// Return the byte offset of 1-based line `line` in `line_starts`.
///
/// Clamps to the last valid line if `line` is out of range; never panics.
fn line_to_byte(line_starts: &[u32], line: u32) -> u32 {
    if line_starts.is_empty() {
        return 0;
    }
    // 1-based line → 0-based index.
    let idx = (line as usize).saturating_sub(1);
    let idx = idx.min(line_starts.len() - 1);
    line_starts[idx]
}

/// A single parent-side hunk range: lines `[start, start + count)` (1-based,
/// `count` lines).  If `count == 0` it is a pure addition — use `anchor` as
/// the fallback line (the parent line the additions are inserted after).
#[derive(Debug)]
struct Hunk {
    /// 1-based start line on the parent side.
    start: u32,
    /// Number of parent-side lines removed/changed (0 = pure addition).
    count: u32,
    /// For pure additions (`count == 0`): the parent line number to anchor on.
    anchor: u32,
}

/// Parse `@@ -a[,b] +c[,d] @@` headers from unified-0 diff output.
///
/// Only the parent side (`-a,b`) is extracted.  Returns one [`Hunk`] per `@@`
/// header line found in `diff_text`.
fn parse_hunks(diff_text: &str) -> Vec<Hunk> {
    let mut hunks = Vec::new();

    for line in diff_text.lines() {
        let line = line.trim();
        if !line.starts_with("@@") {
            continue;
        }

        // Format: @@ -a,b +c,d @@ [optional context]
        // Also: @@ -a +c,d @@ (b defaults to 1 when omitted)
        // Also: @@ -0,0 +c,d @@ (added-file: a=0, b=0)
        //
        // Find the segment between the first `-` and the next ` +`.
        let after_at = match line.find(" -") {
            Some(pos) => &line[pos + 2..],
            None => continue,
        };
        let end = match after_at.find(" +") {
            Some(pos) => pos,
            None => continue,
        };
        let parent_range = &after_at[..end]; // e.g. "5,3" or "5" or "0,0"

        let (a_str, b_str) = if let Some(comma) = parent_range.find(',') {
            (&parent_range[..comma], &parent_range[comma + 1..])
        } else {
            // No comma — b defaults to 1 (git's --unified=0 convention).
            (parent_range, "1")
        };

        let a: u32 = a_str.trim().parse().unwrap_or(0);
        let b: u32 = b_str.trim().parse().unwrap_or(0);

        hunks.push(Hunk {
            start: a,
            count: b,
            anchor: a,
        });
    }

    hunks
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Derive oracle ground truth for `task` given its parent snapshot.
///
/// ## Algorithm
///
/// For each file `f` in `task.gt_files`:
///
/// 1. Attempt `git show <parent>:<f>` to get the parent-side bytes.  If the
///    command fails (file did not exist in the parent — pure addition), the
///    file contributes to `files` only, not to `symbols`.
///
/// 2. Build a line-to-byte-start table over the parent content.
///
/// 3. Run `git diff --unified=0 <parent> <sha> -- <f>` and parse `@@` headers
///    to get tight parent-side hunk ranges.
///
/// 4. For each hunk, compute the relevant parent-side byte offset:
///    - Modified lines (`count > 0`): use `line_starts[start]`.
///    - Pure addition (`count == 0`): use `line_starts[max(anchor, 1)]` — the
///      insertion point's anchor line in the parent.
///
/// 5. Call `symbol_at(&snap.ix, f, byte)` for each byte offset and insert any
///    returned `name_path` into `symbols`.
///
/// ## As-of guarantee
///
/// No child-commit content is read into the index.  Only `git show <parent>:…`
/// bytes are used for the line-to-byte table; the snapshot was built from
/// `parent_sha` exclusively.
///
/// # Errors
///
/// Returns [`BenchError`] for git subprocess failures or UTF-8 decode errors.
pub fn ground_truth(
    repo: &Path,
    task: &ReplayTask,
    snap: &ParentSnapshot,
) -> Result<GroundTruth, BenchError> {
    let mut symbols: BTreeSet<String> = BTreeSet::new();

    for file in &task.gt_files {
        // 1. Attempt to read the parent-side content.
        //    `git show <parent>:<file>` exits non-zero for added-only files.
        let parent_content_result =
            git_bytes(repo, &["show", &format!("{}:{}", task.parent, file)]);

        let parent_bytes = match parent_content_result {
            Ok(bytes) => bytes,
            Err(_) => {
                // File did not exist in the parent: pure addition.
                // Contributes to `files` only.
                continue;
            }
        };

        // 2. Build line-start table from parent content.
        let line_starts = build_line_starts(&parent_bytes);

        // 3. Parse tight hunks from `git diff --unified=0 <parent> <sha> -- <f>`.
        let diff_text = match git_str(
            repo,
            &["diff", "--unified=0", &task.parent, &task.id, "--", file],
        ) {
            Ok(s) => s,
            Err(_) => {
                // No diff output (e.g. unrelated file) — skip.
                continue;
            }
        };

        // If the diff is empty, no parent-side lines changed.
        if diff_text.is_empty() {
            continue;
        }

        let hunks = parse_hunks(&diff_text);

        // 4 + 5. Map each hunk to a parent-side byte and query symbol_at.
        for hunk in &hunks {
            let parent_line = if hunk.count == 0 {
                // Pure addition: anchor on the parent line the additions follow.
                hunk.anchor.max(1)
            } else {
                hunk.start.max(1)
            };

            let byte = line_to_byte(&line_starts, parent_line);
            let result = symbol_at(&snap.ix, file, byte);

            if let Some(hit) = result.items.into_iter().next() {
                symbols.insert(hit.name_path);
            }
        }
    }

    Ok(GroundTruth {
        files: task.gt_files.clone(),
        symbols,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::replay::build_task;
    use crate::snapshot::build_parent_snapshot;
    use std::process::Command as Cmd;

    // -----------------------------------------------------------------------
    // Synthetic repo helpers
    // -----------------------------------------------------------------------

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
        String::from_utf8(sha.stdout).unwrap().trim().to_owned()
    }

    // -----------------------------------------------------------------------
    // Tests
    // -----------------------------------------------------------------------

    /// A modified function body should appear in `symbols`; the file in `files`.
    #[test]
    fn ground_truth_modified_function_in_symbols_and_files() {
        let (dir, repo) = make_repo();

        // Parent: src/lib.rs with a single top-level function `compute`.
        // We deliberately keep the content simple so the extractor produces
        // a known `name_path`.
        let _parent_sha = write_commit(
            &repo,
            &[(
                "src/lib.rs",
                "/// Compute a value.\npub fn compute() -> u32 { 1 }\n",
            )],
            "add compute function to handle calculations",
        );

        // Child: modify the body of `compute`.
        let child_sha = write_commit(
            &repo,
            &[(
                "src/lib.rs",
                "/// Compute a value.\npub fn compute() -> u32 { 2 }\n",
            )],
            "update compute to return a different constant value",
        );

        // Build the replay task to get the ReplayTask (with parent SHA + gt_files).
        let task = build_task(&repo, &child_sha)
            .expect("build_task")
            .expect("Some(task)");

        // Build the parent snapshot.
        let snap = build_parent_snapshot(&repo, &task.parent).expect("build_parent_snapshot");

        // Verify snapshot is non-empty (symbols present in indexes).
        assert!(
            !snap.ix.symbols.is_empty(),
            "parent snapshot must contain at least one symbol"
        );

        // Compute ground truth.
        let gt = ground_truth(&repo, &task, &snap).expect("ground_truth");

        // `src/lib.rs` must be in files.
        assert!(
            gt.files.contains("src/lib.rs"),
            "src/lib.rs must be in gt.files; got: {:?}",
            gt.files
        );

        // The `compute` function's name_path must appear in symbols.
        let has_compute = gt.symbols.iter().any(|s| s.contains("compute"));
        assert!(
            has_compute,
            "expected 'compute' in gt.symbols; got: {:?}",
            gt.symbols
        );

        drop(dir);
    }

    /// A pure-addition file contributes to `files` but not to `symbols`.
    #[test]
    fn ground_truth_added_only_file_not_in_symbols() {
        let (dir, repo) = make_repo();

        // Parent: only src/lib.rs exists.
        let _parent_sha = write_commit(
            &repo,
            &[("src/lib.rs", "/// lib\npub fn init() {}\n")],
            "initial scaffold with library entry point",
        );

        // Child: add a brand-new file src/extra.rs.
        let child_sha = write_commit(
            &repo,
            &[("src/extra.rs", "/// extra\npub fn helper() {}\n")],
            "add extra helper module for utility functions",
        );

        let task = build_task(&repo, &child_sha)
            .expect("build_task")
            .expect("Some(task)");
        let snap = build_parent_snapshot(&repo, &task.parent).expect("build_parent_snapshot");
        let gt = ground_truth(&repo, &task, &snap).expect("ground_truth");

        // `src/extra.rs` must be in files (it is a .rs file changed by the commit).
        assert!(
            gt.files.contains("src/extra.rs"),
            "src/extra.rs must be in gt.files; got: {:?}",
            gt.files
        );

        // No symbol from `src/extra.rs` should appear in symbols (added-only).
        let extra_syms: Vec<_> = gt.symbols.iter().filter(|s| s.contains("helper")).collect();
        assert!(
            extra_syms.is_empty(),
            "added-only file must not contribute symbols; got: {:?}",
            extra_syms
        );

        drop(dir);
    }

    /// Multiple hunks inside the same function should produce exactly one symbol entry.
    #[test]
    fn ground_truth_multi_hunk_same_function_deduped() {
        let (dir, repo) = make_repo();

        // Parent: a function with multiple lines in the body.
        let _parent_sha = write_commit(
            &repo,
            &[(
                "src/lib.rs",
                concat!(
                    "/// Process items.\n",
                    "pub fn process() -> u32 {\n",
                    "    let a = 1;\n",
                    "    let b = 2;\n",
                    "    let c = 3;\n",
                    "    a + b + c\n",
                    "}\n",
                ),
            )],
            "add process function for item handling pipeline",
        );

        // Child: change two separate lines within `process` (non-adjacent hunks with --unified=0).
        let child_sha = write_commit(
            &repo,
            &[(
                "src/lib.rs",
                concat!(
                    "/// Process items.\n",
                    "pub fn process() -> u32 {\n",
                    "    let a = 10;\n", // line 3 changed
                    "    let b = 2;\n",
                    "    let c = 30;\n", // line 5 changed
                    "    a + b + c\n",
                    "}\n",
                ),
            )],
            "update process function constants for improved throughput",
        );

        let task = build_task(&repo, &child_sha)
            .expect("build_task")
            .expect("Some(task)");
        let snap = build_parent_snapshot(&repo, &task.parent).expect("build_parent_snapshot");
        let gt = ground_truth(&repo, &task, &snap).expect("ground_truth");

        // Both hunks are inside `process`; BTreeSet deduplication should give exactly one symbol.
        let process_syms: Vec<_> = gt
            .symbols
            .iter()
            .filter(|s| s.contains("process"))
            .collect();
        assert!(
            process_syms.len() == 1,
            "expected exactly 1 'process' symbol after dedup; got: {:?}",
            process_syms
        );

        drop(dir);
    }

    /// `build_parent_snapshot` produces a non-empty `Indexes` (symbols present).
    #[test]
    fn build_parent_snapshot_has_symbols() {
        let (dir, repo) = make_repo();

        let _parent_sha = write_commit(
            &repo,
            &[(
                "src/lib.rs",
                "/// Alpha function.\npub fn alpha() -> u8 { 0 }\n",
            )],
            "add alpha function for configuration bootstrap",
        );
        let child_sha = write_commit(
            &repo,
            &[(
                "src/lib.rs",
                "/// Alpha function.\npub fn alpha() -> u8 { 1 }\n",
            )],
            "update alpha return value to reflect new default",
        );

        let task = build_task(&repo, &child_sha)
            .expect("build_task")
            .expect("Some(task)");
        let snap = build_parent_snapshot(&repo, &task.parent).expect("build_parent_snapshot");

        assert!(
            !snap.ix.symbols.is_empty(),
            "expected at least one symbol in parent snapshot"
        );
        assert!(
            !snap.ix.path_to_file.is_empty(),
            "expected at least one file in parent snapshot"
        );

        drop(dir);
    }

    // -----------------------------------------------------------------------
    // Unit tests for internal helpers
    // -----------------------------------------------------------------------

    #[test]
    fn build_line_starts_empty_content() {
        let starts = build_line_starts(b"");
        // An empty file has one "line" starting at byte 0.
        assert_eq!(starts, vec![0u32]);
    }

    #[test]
    fn build_line_starts_two_newlines() {
        // "ab\ncd\n" → lines start at 0, 3, 6.
        let starts = build_line_starts(b"ab\ncd\n");
        assert_eq!(starts, vec![0, 3, 6]);
    }

    #[test]
    fn line_to_byte_clamps_out_of_range() {
        let starts = vec![0u32, 5, 10];
        // Line 100 → clamped to last entry (10).
        assert_eq!(line_to_byte(&starts, 100), 10);
        // Line 1 → 0.
        assert_eq!(line_to_byte(&starts, 1), 0);
        // Line 2 → 5.
        assert_eq!(line_to_byte(&starts, 2), 5);
    }

    #[test]
    fn parse_hunks_standard_header() {
        let diff = "@@ -5,3 +7,2 @@ fn foo() {";
        let hunks = parse_hunks(diff);
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0].start, 5);
        assert_eq!(hunks[0].count, 3);
    }

    #[test]
    fn parse_hunks_pure_addition() {
        // @@ -5,0 +6,3 @@ means 0 parent lines removed (pure addition after line 5).
        let diff = "@@ -5,0 +6,3 @@ context";
        let hunks = parse_hunks(diff);
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0].start, 5);
        assert_eq!(hunks[0].count, 0);
        assert_eq!(hunks[0].anchor, 5);
    }

    #[test]
    fn parse_hunks_no_comma_in_parent_range() {
        // @@ -7 +8 @@ — b defaults to 1.
        let diff = "@@ -7 +8 @@ context";
        let hunks = parse_hunks(diff);
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0].start, 7);
        assert_eq!(hunks[0].count, 1);
    }

    #[test]
    fn parse_hunks_multiple_headers() {
        let diff = "\
@@ -1,2 +1,2 @@ first
-old
+new
@@ -10,1 +10,1 @@ second
-x
+y";
        let hunks = parse_hunks(diff);
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0].start, 1);
        assert_eq!(hunks[0].count, 2);
        assert_eq!(hunks[1].start, 10);
        assert_eq!(hunks[1].count, 1);
    }
}
