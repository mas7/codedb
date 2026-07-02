//! CodeDB context arm for the git-replay benchmark.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use codedb_context::context::context_for_task;
use codedb_context::packet::{ContextPacket, SliceMode, TaskRequest};
use codedb_resolve::Confidence;
use codedb_store::StoreError;

use crate::replay::BenchError;
use crate::snapshot::build_parent_snapshot;
use crate::tokens::count_tokens;
use crate::types::{ContextResult, ReplayTask, SurfacedItem};

/// Maximum number of content-grep-derived seed symbols fed to the CodeDB arm.
///
/// Matches the context seeder's own `MAX_SEEDS` cap so the seeder never has to
/// truncate; grep hits arrive in rank order (match-count desc), so the most
/// relevant symbols seed first.
const GREP_SEED_MAX: usize = 24;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Output from the CodeDB context arm.
pub struct CodedbArm {
    /// Benchmark-comparable result (token accounting, surfaced files/symbols).
    pub result: ContextResult,
    /// The raw packet (Task 5 needs `why` for connection-surfacing metrics).
    pub packet: ContextPacket,
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Run the CodeDB context arm for `task` against `parent_sha` in `repo`.
///
/// Builds the parent snapshot, calls `context_for_task`, and maps each
/// `PackedItem` into a `SurfacedItem` with exact content.
///
/// # Content materialization
///
/// - `SliceMode::Signature` items: use `item.text` (the stored signature string).
/// - `SliceMode::FullBody` / `SliceMode::Slice` items: read the file bytes at
///   `parent_sha` via `git show <parent>:<file>`, then slice `byte_range`.
///
/// In both cases `est_tokens == count_tokens(content.len() as u32)` is maintained
/// because the packer set `est_tokens = est_tokens(text.len())` for Signature and
/// `est_tokens = est_tokens(byte_range.1 - byte_range.0)` for FullBody — and
/// `content.len()` equals `text.len()` / `(end-start)` respectively (UTF-8 slice
/// of raw git bytes).
///
/// # Errors
///
/// Returns [`BenchError`] for git subprocess, UTF-8, or store failures.
pub fn codedb_arm(
    repo: &Path,
    parent_sha: &str,
    task: &ReplayTask,
    budget: u32,
) -> Result<CodedbArm, BenchError> {
    // Build the parent snapshot (extract + resolve + index).
    let snap = build_parent_snapshot(repo, parent_sha)?;

    // Seed the CodeDB arm from the SAME content-grep the baselines use, mapped to
    // enclosing symbols. Without this, CodeDB's lexical seeder only matches task
    // terms against symbol NAMES, so a task whose text names a concept (not a
    // symbol) seeds nothing and surfaces nothing — while the baselines' content
    // grep always finds a hit. Feeding these through `explicit_symbols` levels the
    // doorway; CodeDB's structural expansion then runs from the same start.
    let explicit_symbols = crate::baseline::grep_seed_symbols(
        repo,
        parent_sha,
        &task.task_text,
        &snap,
        GREP_SEED_MAX,
    )?;

    // Run context_for_task.
    let req = TaskRequest {
        text: task.task_text.clone(),
        cursor: None,
        explicit_symbols,
        token_budget: budget,
        confidence_floor: Confidence::Probable,
        memory_budget: None,
        advisory_candidates: vec![],
        memory_fragments: vec![],
        reclaim_mem: false,
        want_frontier: true,
        beliefs: vec![],
        proposed_change: None,
    };

    let packet = context_for_task(&snap.os, snap.root, &req)
        .map_err(|e: StoreError| BenchError::Io(std::io::Error::other(e.to_string())))?;

    // Map PackedItems → SurfacedItems.
    let mut items: Vec<SurfacedItem> = Vec::with_capacity(packet.items.len());
    let mut surfaced_files: BTreeSet<String> = BTreeSet::new();
    let mut surfaced_symbols: BTreeSet<String> = BTreeSet::new();

    for pi in &packet.items {
        let content = match pi.mode {
            SliceMode::Signature => {
                // Signature items carry the exact text in the packet.
                pi.text.clone().unwrap_or_default()
            }
            SliceMode::FullBody | SliceMode::Slice => {
                // Read the file bytes from the git object database.
                let bytes = git_show_bytes(repo, parent_sha, &pi.file)?;
                let start = pi.byte_range.0 as usize;
                let end = (pi.byte_range.1 as usize).min(bytes.len());
                let slice = bytes.get(start..end).unwrap_or(&[]);
                String::from_utf8_lossy(slice).into_owned()
            }
        };

        // Recompute est_tokens from content length to maintain the invariant.
        // The packer's value and the recomputed value should agree; use recomputed
        // to be defensive about any rounding differences.
        let est_tokens = count_tokens(content.len() as u32);

        items.push(SurfacedItem {
            file: pi.file.clone(),
            byte_range: pi.byte_range,
            est_tokens,
            content,
        });
        surfaced_files.insert(pi.file.clone());
        surfaced_symbols.insert(pi.name_path.clone());
    }

    let total_tokens = packet.used_tokens;

    let result = ContextResult {
        arm: "codedb".to_owned(),
        items,
        total_tokens,
        surfaced_files,
        surfaced_symbols,
    };

    Ok(CodedbArm { result, packet })
}

// ---------------------------------------------------------------------------
// Internal git helper
// ---------------------------------------------------------------------------

/// Fetch the raw bytes of `<parent>:<file>` from the git object database.
fn git_show_bytes(repo: &Path, parent: &str, file: &str) -> Result<Vec<u8>, BenchError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["show", &format!("{parent}:{file}")])
        .output()
        .map_err(BenchError::Io)?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(BenchError::Git(stderr.trim().to_owned()));
    }

    Ok(output.stdout)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{TaskClass, TestSignal};
    use std::process::Command as Cmd;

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

    fn write_commit(repo: &std::path::Path, files: &[(&str, &str)], message: &str) -> String {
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

    /// `codedb_arm` items satisfy `est_tokens == count_tokens(content.len())`.
    #[test]
    fn codedb_arm_est_tokens_matches_content_len() {
        let (dir, repo) = make_repo();

        let parent_sha = write_commit(
            &repo,
            &[
                ("src/lib.rs", "pub mod auth;\n"),
                (
                    "src/auth.rs",
                    "/// Authenticate.\npub fn authenticate_user() -> bool { true }\n",
                ),
            ],
            "initial implementation",
        );

        // Child commit (so parent_sha is a valid parent, not HEAD).
        write_commit(
            &repo,
            &[(
                "src/auth.rs",
                "/// Authenticate.\npub fn authenticate_user() -> bool { false }\n",
            )],
            "flip default",
        );

        let task = ReplayTask {
            id: "t1".to_owned(),
            parent: parent_sha.clone(),
            task_text: "authenticate user".to_owned(),
            gt_files: BTreeSet::from(["src/auth.rs".to_owned()]),
            gt_symbols: BTreeSet::new(),
            test_signal: TestSignal::RepoDefault,
            class: TaskClass::Clear,
            leakage_flag: false,
        };

        let arm = codedb_arm(&repo, &parent_sha, &task, 8192).expect("codedb_arm");

        for item in &arm.result.items {
            let expected = count_tokens(item.content.len() as u32);
            assert_eq!(
                item.est_tokens, expected,
                "est_tokens mismatch for {}: est={} expected={}",
                item.file, item.est_tokens, expected
            );
        }

        drop(dir);
    }
}
