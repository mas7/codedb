//! Longitudinal replay: build a micro-storyline, run both arms, measure recall.

use std::path::Path;

use codedb_context::context::context_for_task;
use codedb_context::packet::TaskRequest;
use codedb_extract::extract_commit;
use codedb_query::index::Indexes;
use codedb_resolve::Confidence;
use codedb_resolve::{resolve_snapshot, ResolveOpts};
use codedb_store::{read_current, Hash, ObjectStore};

use crate::change_fact::{ChangeFact, FileChange, FileOp, Provenance};
use crate::change_graph::{build_change_graph, persist_change_graph};
use crate::context_memory::context_for_task_with_memory;
use crate::store_log::{append_change, MemoryError};
use crate::view::load_memory_view;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// A single commit in a replay storyline.
#[derive(Debug, Clone)]
pub struct StorylineCommit {
    /// Files written in this commit: `(repo-relative path, content)`.
    pub files: Vec<(String, String)>,
    /// Optional reason attached to this commit's change fact.
    pub reason: Option<crate::change_fact::Reason>,
    /// Unix timestamp (seconds) of this commit.
    pub at: i64,
}

/// The task evaluated at the end of the storyline.
#[derive(Debug, Clone)]
pub struct ReplayTask {
    /// Human-readable description of the task.
    pub task_text: String,
    /// Seed symbol names for the context query.
    pub seed_symbols: Vec<String>,
    /// Seed files (kept for API completeness; not forwarded to the base request).
    pub seed_files: Vec<String>,
    /// Ground-truth file paths that the with-memory arm should surface.
    pub truth_files: Vec<String>,
    /// Unix timestamp used as `now` for co-change decay. Never wall-clock.
    pub at: i64,
}

/// Result of one arm (with-memory or without-memory).
#[derive(Debug, Clone)]
pub struct ArmResult {
    /// `|surfaced ∩ truth| / |truth|`.
    pub recall_at_k: f64,
    /// Total estimated tokens used by the returned context packet.
    pub tokens: u32,
    /// Which truth files were actually surfaced.
    pub surfaced_truth: Vec<String>,
}

/// The outcome of a full replay: both arms measured.
#[derive(Debug, Clone)]
pub struct ReplayOutcome {
    /// The with-memory (v3) arm.
    pub with_memory: ArmResult,
    /// The without-memory (v1 baseline) arm.
    pub without_memory: ArmResult,
}

// ---------------------------------------------------------------------------
// replay_storyline
// ---------------------------------------------------------------------------

/// Run a longitudinal replay storyline and return recall measurements for both arms.
///
/// # Algorithm
///
/// 1. Build a git repo from the UNION of all files (last content wins per path).
/// 2. Extract and resolve the structural store.
/// 3. Append each commit as a [`ChangeFact`] to a separate memory store.
/// 4. Build + persist the change graph; load the memory view.
/// 5. Run the with-memory arm via [`context_for_task_with_memory`].
/// 6. Run the without-memory arm via [`context_for_task`].
/// 7. Compute recall@k for each arm against `task.truth_files`.
///
/// # Errors
///
/// Returns [`MemoryError::External`] if git, extract, or resolve fails.
/// Returns [`MemoryError::Store`] on object-store failures.
pub fn replay_storyline(
    commits: &[StorylineCommit],
    task: &ReplayTask,
    k_budget: u32,
    mem_budget: u32,
    k_cc: usize,
) -> Result<ReplayOutcome, MemoryError> {
    let (outcome, _view) = replay_storyline_with_view(commits, task, k_budget, mem_budget, k_cc)?;
    Ok(outcome)
}

/// Like [`replay_storyline`], but also returns the fully-owned [`MemoryView`] for
/// freshness and trace-rate analysis over the fixture history.
///
/// The view is backed entirely by in-memory data; the temp-dir used during
/// construction is dropped before this function returns.
///
/// # Errors
///
/// Returns [`MemoryError::External`] if git, extract, or resolve fails.
/// Returns [`MemoryError::Store`] on object-store failures.
pub fn replay_storyline_with_view(
    commits: &[StorylineCommit],
    task: &ReplayTask,
    k_budget: u32,
    mem_budget: u32,
    k_cc: usize,
) -> Result<(ReplayOutcome, crate::view::MemoryView), MemoryError> {
    let tmp = tempfile::tempdir().map_err(|e| MemoryError::External(e.to_string()))?;
    let repo_path = tmp.path().join("repo");
    let store_path = tmp.path().join("store");
    let mem_store_path = tmp.path().join("mem");

    std::fs::create_dir_all(&repo_path).map_err(|e| MemoryError::External(e.to_string()))?;
    // ObjectStore::open creates the objects/ sub-directory on first call.

    // --- Build git repo from UNION of all files (last content wins) ---
    let mut all_files: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    for commit in commits {
        for (path, content) in &commit.files {
            all_files.insert(path.clone(), content.clone());
        }
    }

    for (path, content) in &all_files {
        let full_path = repo_path.join(path);
        if let Some(parent) = full_path.parent() {
            std::fs::create_dir_all(parent).map_err(|e| MemoryError::External(e.to_string()))?;
        }
        std::fs::write(&full_path, content.as_bytes())
            .map_err(|e| MemoryError::External(e.to_string()))?;
    }

    run_git(&repo_path, &["init", "-q"])?;
    run_git(&repo_path, &["config", "user.email", "test@test.com"])?;
    run_git(&repo_path, &["config", "user.name", "Test"])?;
    run_git(&repo_path, &["add", "-A"])?;
    run_git(&repo_path, &["commit", "-q", "-m", "fixture"])?;

    // --- Extract and resolve ---
    extract_commit(&repo_path, "HEAD", &store_path)
        .map_err(|e| MemoryError::External(format!("extract: {e}")))?;
    resolve_snapshot(
        &store_path,
        ResolveOpts {
            strict: false,
            test_depth: 2,
        },
    )
    .map_err(|e| MemoryError::External(format!("resolve: {e}")))?;

    // --- Open structural store ---
    let os = ObjectStore::open(&store_path).map_err(MemoryError::Store)?;
    let root = read_current(&store_path).map_err(MemoryError::Store)?;
    let ix = Indexes::build(&os, root).map_err(MemoryError::Store)?;

    // --- Open memory store ---
    let mem_os = ObjectStore::open(&mem_store_path).map_err(MemoryError::Store)?;

    // --- Append change facts ---
    for (i, commit) in commits.iter().enumerate() {
        let diff_bytes = format!("fake-diff-commit-{i}").into_bytes();
        let diff_blob = mem_os.put(&diff_bytes).map_err(MemoryError::Store)?;

        let file_changes: Vec<FileChange> = commit
            .files
            .iter()
            .map(|(path, _)| {
                let file_hash = ix
                    .path_to_file
                    .get(path.as_str())
                    .copied()
                    .unwrap_or_else(|| Hash::of(path.as_bytes()));
                FileChange {
                    file: file_hash,
                    path: path.clone(),
                    op: FileOp::Modified,
                    hunks: vec![],
                    churn: 1,
                }
            })
            .collect();

        let change_id =
            ChangeFact::compute_change_id(&[], &None, &root, &file_changes, &[], &diff_blob);

        let provenance = match &commit.reason {
            Some(_) => Provenance::Rich {
                agent: "replay".into(),
                session: "fixture".into(),
            },
            None => Provenance::Observed,
        };

        let fact = ChangeFact {
            change_id,
            parents: vec![],
            commit: None,
            at: commit.at,
            seq: i as u64,
            files: file_changes,
            symbols: vec![],
            diff_blob,
            input_version: root,
            reason: commit.reason.clone(),
            provenance,
        };

        append_change(&mem_os, &mem_store_path, &fact)?;
    }

    // --- Build + persist change graph; load memory view ---
    let graph = build_change_graph(&mem_os, &mem_store_path)?;
    persist_change_graph(&mem_store_path, &graph).map_err(MemoryError::Store)?;
    let view = load_memory_view(&mem_os, &mem_store_path)?;

    // --- Build base task request ---
    let base_req = TaskRequest {
        text: task.task_text.clone(),
        cursor: None,
        explicit_symbols: task.seed_symbols.clone(),
        token_budget: k_budget,
        confidence_floor: Confidence::Unknown,
        memory_budget: None,
        advisory_candidates: vec![],
        memory_fragments: vec![],
        reclaim_mem: false,
        want_frontier: false,
        beliefs: vec![],
        proposed_change: None,
    };

    // --- With-memory arm ---
    let with_pkt =
        context_for_task_with_memory(&os, root, &base_req, &view, mem_budget, k_cc, task.at)
            .map_err(MemoryError::Store)?;

    // --- Without-memory arm ---
    let without_pkt = context_for_task(&os, root, &base_req).map_err(MemoryError::Store)?;

    // --- Extract surfaced file paths ---
    let surfaced_with = extract_surfaced_files(&with_pkt);
    let surfaced_without = extract_surfaced_files(&without_pkt);

    let outcome = ReplayOutcome {
        with_memory: make_arm_result(&surfaced_with, &task.truth_files, with_pkt.used_tokens),
        without_memory: make_arm_result(
            &surfaced_without,
            &task.truth_files,
            without_pkt.used_tokens,
        ),
    };
    // tmp is dropped here; MemoryView is fully owned (no file-system references).
    drop(tmp);
    Ok((outcome, view))
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn run_git(repo: &Path, args: &[&str]) -> Result<(), MemoryError> {
    let status = std::process::Command::new("git")
        .args(args)
        .current_dir(repo)
        .status()
        .map_err(|e| MemoryError::External(format!("git {}: {e}", args[0])))?;
    if !status.success() {
        return Err(MemoryError::External(format!(
            "git {} failed: {status}",
            args[0]
        )));
    }
    Ok(())
}

fn extract_surfaced_files(pkt: &codedb_context::packet::ContextPacket) -> Vec<String> {
    let mut files: Vec<String> = pkt.items.iter().map(|i| i.file.clone()).collect();
    files.sort();
    files.dedup();
    files
}

fn make_arm_result(surfaced: &[String], truth: &[String], tokens: u32) -> ArmResult {
    let surfaced_truth: Vec<String> = truth
        .iter()
        .filter(|t| surfaced.contains(t))
        .cloned()
        .collect();
    let recall = super::metrics_v3::recall_at_k(surfaced, truth);
    ArmResult {
        recall_at_k: recall,
        tokens,
        surfaced_truth,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change_fact::{Reason, SuiteStatus, Verification};

    fn build_two_commit_fixture() -> (Vec<StorylineCommit>, ReplayTask) {
        let commits = vec![
            StorylineCommit {
                files: vec![
                    (
                        "src/lib.rs".into(),
                        "pub mod record;\npub mod sql_keys;\n".into(),
                    ),
                    ("src/record.rs".into(), "pub fn record() {}\n".into()),
                    (
                        "src/sql_keys.rs".into(),
                        "pub fn sql_keys() -> Vec<String> { vec![] }\n".into(),
                    ),
                ],
                reason: Some(Reason {
                    intent: "record and sql_keys co-evolve".into(),
                    constraints: vec![],
                    verification: Verification {
                        tests_passed: vec![],
                        suite_status: SuiteStatus::NotRun,
                        anchors_at_verify: vec![],
                    },
                }),
                at: 1_000,
            },
            StorylineCommit {
                files: vec![
                    (
                        "src/record.rs".into(),
                        "pub fn record() { /* v2 */ }\n".into(),
                    ),
                    (
                        "src/sql_keys.rs".into(),
                        "pub fn sql_keys() -> Vec<String> { vec![\"v2\".to_string()] }\n".into(),
                    ),
                ],
                reason: None,
                at: 2_000,
            },
        ];
        let task = ReplayTask {
            task_text: "update record serialization".into(),
            seed_symbols: vec!["record".into()],
            seed_files: vec![],
            truth_files: vec!["src/sql_keys.rs".into()],
            at: 1_000_000,
        };
        (commits, task)
    }

    #[test]
    fn replay_storyline_two_commits_deterministic() {
        let (commits, task) = build_two_commit_fixture();
        let r1 = replay_storyline(&commits, &task, 4000, 400, 10).expect("replay 1");
        let r2 = replay_storyline(&commits, &task, 4000, 400, 10).expect("replay 2");

        assert!(
            (r1.with_memory.recall_at_k - r2.with_memory.recall_at_k).abs() < 1e-9,
            "with_memory recall must be deterministic: {} vs {}",
            r1.with_memory.recall_at_k,
            r2.with_memory.recall_at_k
        );
        assert!(
            (r1.without_memory.recall_at_k - r2.without_memory.recall_at_k).abs() < 1e-9,
            "without_memory recall must be deterministic"
        );
        // Memory arm must not hurt recall vs baseline.
        assert!(
            r1.with_memory.recall_at_k >= r1.without_memory.recall_at_k,
            "with_memory recall ({}) must be >= without_memory ({})",
            r1.with_memory.recall_at_k,
            r1.without_memory.recall_at_k
        );
    }

    #[test]
    fn without_memory_arm_matches_v1_baseline() {
        let (commits, task) = build_two_commit_fixture();
        let outcome = replay_storyline(&commits, &task, 4000, 400, 10).expect("replay");
        // V1 baseline: no co-change edge between record and sql_keys in structural graph.
        assert_eq!(
            outcome.without_memory.recall_at_k, 0.0,
            "v1 baseline must not surface sql_keys (no structural edge)"
        );
    }
}
