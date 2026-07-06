//! Top-level benchmark orchestration: Task 6 (`codedb bench run`).
//!
//! [`run_benchmark`] drives the full pipeline:
//!
//! 1. Select commits → build replay tasks (newest-first, stop at `max_tasks`).
//! 2. For each task: build the parent snapshot, derive ground truth, run all
//!    three arms (codedb, baseline, baseline-fn), run the edit stage `seeds`
//!    times per arm, build [`PerTaskRecord`]s.
//! 3. Aggregate all records into a [`Report`], write JSON to `out_dir`, return.
//!
//! No wall-clock timestamps are emitted to the report so the JSON is
//! byte-identical across two runs on the same inputs.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;
use std::time::Duration;

use crate::baseline::{baseline, baseline_fn};
use crate::codedb_arm::codedb_arm;
use crate::edit_stage::{apply_and_test, render_prompt, EditorModel};
use crate::ground_truth::{ground_truth, GroundTruth};
use crate::metrics::{connection_surfaced, frontier_surfaced, ordered_files, recall_at_k};
use crate::replay::{build_task, selected_commits, BenchError};
use crate::report::{aggregate, write_json, PerTaskRecord, Report};
use crate::snapshot::{build_parent_snapshot, ParentSnapshot};
use crate::types::{ReplayTask, SizeBucket, SurfacedItem};

/// Degrade a task's text for the leakage stress test (`CODEDB_DEGRADE_TASK`):
/// remove every task token that also appears in a ground-truth file's content,
/// so the residual query cannot ride commit-message→file keyword overlap. The
/// ground truth (what recall is scored against) is unchanged; only the *query*
/// is degraded, uniformly for every arm.
fn degrade_task_text(task: &ReplayTask, gt: &GroundTruth, snap: &ParentSnapshot) -> ReplayTask {
    fn toks(s: &str) -> impl Iterator<Item = String> + '_ {
        s.split(|c: char| !c.is_alphanumeric())
            .filter(|t| t.len() >= 3)
            .map(str::to_lowercase)
    }
    let mut gt_tokens: BTreeSet<String> = BTreeSet::new();
    for path in &gt.files {
        let Some(fid) = snap.ix.path_to_file.get(path) else {
            continue;
        };
        let Some(f) = snap.ix.files.get(fid) else {
            continue;
        };
        if let Ok(bytes) = snap.os.get(f.blob) {
            if let Ok(text) = String::from_utf8(bytes) {
                gt_tokens.extend(toks(&text));
            }
        }
    }
    let kept: Vec<String> = toks(&task.task_text)
        .filter(|t| !gt_tokens.contains(t))
        .collect();
    ReplayTask {
        task_text: kept.join(" "),
        ..task.clone()
    }
}

// ---------------------------------------------------------------------------
// RunConfig
// ---------------------------------------------------------------------------

/// Configuration for a single benchmark run.
pub struct RunConfig {
    /// Path to the git repository to benchmark against.
    pub repo: std::path::PathBuf,
    /// Maximum number of in-scope replay tasks to evaluate.
    pub max_tasks: usize,
    /// Token budget passed to the context arm and baseline arms.
    pub budget: u32,
    /// Number of edit-stage trials per (task, arm) pair.
    ///
    /// Majority-vote determines `passed` (with `seeds=1`, the single trial decides).
    pub seeds: u32,
    /// Wall-clock timeout for each `cargo test` invocation.
    pub test_timeout: Duration,
    /// BLAKE3 hex hash of the pre-registered [`crate::gate::GateConfig`] this run
    /// is executed under, stamped into [`Report::gate_config_hash`].
    ///
    /// `None` for exploratory runs; `Some(hash)` makes the report admissible to
    /// the formal gate (`gate eval` rejects a `None` report as un-pre-registered).
    pub gate_config_hash: Option<String>,
    /// Exact task-id allowlist (the pre-registered gate set). When `Some`, the
    /// run evaluates precisely these task ids (scanning history to find them all)
    /// instead of the newest-first `max_tasks` — so the gate touches only its
    /// pinned set. `None` = newest-first selection (exploratory runs).
    pub gate_task_ids: Option<std::collections::BTreeSet<String>>,
}

// ---------------------------------------------------------------------------
// run_benchmark
// ---------------------------------------------------------------------------

/// Run the full Phase 06 benchmark and return the aggregated [`Report`].
///
/// ## Algorithm
///
/// 1. Call [`selected_commits`] to get up to `cfg.max_tasks * 4` candidate
///    SHAs newest-first, then [`build_task`] each; keep the first `cfg.max_tasks`
///    `Some(..)` results (preserves newest-first order).
///
/// 2. For each task:
///    - Build the parent snapshot once (shared across arms).
///    - Derive [`GroundTruth`][crate::ground_truth::GroundTruth] (`gt`).
///    - Run the codedb arm → `codedb_result` + `codedb_packet`.
///    - Run the baseline and baseline-fn arms.
///    - For each arm, run the edit stage `cfg.seeds` times:
///      `render_prompt → editor.edit → apply_and_test`.
///      Majority-vote on `passed`; `timed_out = any seed timed out`.
///    - Build one [`PerTaskRecord`] per arm.
///
/// 3. [`aggregate`] all records, [`write_json`] to `out_dir`, return the report.
///
/// ## Reproducibility
///
/// No wall-clock timestamps are included in the report.  The same inputs and
/// `cfg` produce byte-identical `report.json` / `per_task.json`.
///
/// # Errors
///
/// Returns [`BenchError`] for git subprocess, I/O, or store failures.
pub fn run_benchmark(
    cfg: &RunConfig,
    editor: &dyn EditorModel,
    agentic: Option<(&crate::azure_editor::AzureOpenAiEditor, u32)>,
    out_dir: &Path,
) -> Result<Report, BenchError> {
    // -----------------------------------------------------------------------
    // Step 1: collect tasks
    // -----------------------------------------------------------------------
    let mut tasks = Vec::new();
    match &cfg.gate_task_ids {
        // Pre-registered gate set: evaluate EXACTLY these task ids. Scan history
        // deeply (the ids may be an older window) and keep only the allowlisted
        // ones; stop once all are found.
        Some(allow) => {
            let candidate_shas = selected_commits(&cfg.repo, 100_000)?;
            for sha in &candidate_shas {
                if tasks.len() >= allow.len() {
                    break;
                }
                if let Some(task) = build_task(&cfg.repo, sha)? {
                    if allow.contains(&task.id) {
                        tasks.push(task);
                    }
                }
            }
        }
        // Exploratory: newest-first, up to `max_tasks` in-scope. Over-sample by
        // 4× to account for out-of-scope commits.
        None => {
            let candidate_shas = selected_commits(&cfg.repo, cfg.max_tasks.saturating_mul(4))?;
            for sha in &candidate_shas {
                if tasks.len() >= cfg.max_tasks {
                    break;
                }
                match build_task(&cfg.repo, sha)? {
                    Some(task) => tasks.push(task),
                    None => continue,
                }
            }
        }
    }

    // -----------------------------------------------------------------------
    // Step 2: per-task evaluation
    // -----------------------------------------------------------------------
    let mut records: Vec<PerTaskRecord> = Vec::new();

    for task in &tasks {
        // Build the parent snapshot once; shared by all arms for this task.
        let snap = build_parent_snapshot(&cfg.repo, &task.parent)?;

        // Derive ground truth (fills gt.files and gt.symbols).
        let gt = ground_truth(&cfg.repo, task, &snap)?;

        // Leakage stress test (`CODEDB_DEGRADE_TASK`): strip task tokens that
        // appear in the ground-truth file content, so no arm can ride the
        // commit-message→file keyword overlap. Ground truth is unchanged.
        let degraded_task;
        let task: &ReplayTask = if std::env::var_os("CODEDB_DEGRADE_TASK").is_some() {
            degraded_task = degrade_task_text(task, &gt, &snap);
            &degraded_task
        } else {
            task
        };

        // ----------------------------------------------------------------
        // Codedb arm
        // ----------------------------------------------------------------
        let codedb = codedb_arm(&cfg.repo, &task.parent, task, cfg.budget)?;

        // Edit stage for codedb arm.
        let (codedb_passed, codedb_timed_out) = run_edit_stage(
            &cfg.repo,
            &task.parent,
            &task.test_signal,
            cfg.seeds,
            cfg.test_timeout,
            editor,
            agentic,
            Some(
                out_dir
                    .join("transcripts")
                    .join(format!("{}__codedb.md", task.id)),
            ),
            &task.task_text,
            &codedb.result.items,
        )?;

        // ----------------------------------------------------------------
        // Baseline arm.
        // ----------------------------------------------------------------
        let bl = baseline(&cfg.repo, &task.parent, task, cfg.budget, &snap)?;

        // Did codedb surface a structural connection / frontier into the changed
        // code? Intra-file connections count (see `connection_surfaced`), so this
        // no longer needs the baseline's read set.
        let conn_surfaced = connection_surfaced(&codedb.packet, &gt.files);
        let front_surfaced = frontier_surfaced(&codedb.packet, &gt.files);

        // Build codedb PerTaskRecord.
        let codedb_files_ordered = ordered_files(&codedb.result.items);
        let gt_symbols_str: BTreeSet<String> = gt.symbols.clone();
        let codedb_symbols_ordered: Vec<String> =
            codedb.result.surfaced_symbols.iter().cloned().collect();

        records.push(PerTaskRecord {
            task_id: task.id.clone(),
            bucket: SizeBucket::of(task.gt_files.len()),
            class: task.class,
            arm: "codedb".to_owned(),
            total_tokens: codedb.result.total_tokens,
            recall_k_files: recall_at_k(&codedb_files_ordered, &gt.files, usize::MAX),
            recall_5_files: recall_at_k(&codedb_files_ordered, &gt.files, 5),
            recall_10_files: recall_at_k(&codedb_files_ordered, &gt.files, 10),
            recall_20_files: recall_at_k(&codedb_files_ordered, &gt.files, 20),
            recall_k_symbols: recall_at_k(&codedb_symbols_ordered, &gt_symbols_str, usize::MAX),
            passed: codedb_passed,
            timed_out: codedb_timed_out,
            connection_surfaced: conn_surfaced,
            frontier_surfaced: front_surfaced,
        });

        // Baseline edit stage + PerTaskRecord (bl already computed above).
        let (bl_passed, bl_timed_out) = run_edit_stage(
            &cfg.repo,
            &task.parent,
            &task.test_signal,
            cfg.seeds,
            cfg.test_timeout,
            editor,
            agentic,
            Some(
                out_dir
                    .join("transcripts")
                    .join(format!("{}__baseline.md", task.id)),
            ),
            &task.task_text,
            &bl.items,
        )?;

        let bl_files_ordered = ordered_files(&bl.items);
        let bl_symbols_ordered: Vec<String> = bl.surfaced_symbols.iter().cloned().collect();
        records.push(PerTaskRecord {
            task_id: task.id.clone(),
            bucket: SizeBucket::of(task.gt_files.len()),
            class: task.class,
            arm: "baseline".to_owned(),
            total_tokens: bl.total_tokens,
            recall_k_files: recall_at_k(&bl_files_ordered, &gt.files, usize::MAX),
            recall_5_files: recall_at_k(&bl_files_ordered, &gt.files, 5),
            recall_10_files: recall_at_k(&bl_files_ordered, &gt.files, 10),
            recall_20_files: recall_at_k(&bl_files_ordered, &gt.files, 20),
            recall_k_symbols: recall_at_k(&bl_symbols_ordered, &gt_symbols_str, usize::MAX),
            passed: bl_passed,
            timed_out: bl_timed_out,
            connection_surfaced: false,
            frontier_surfaced: false,
        });

        // ----------------------------------------------------------------
        // Baseline-fn arm
        // ----------------------------------------------------------------
        let bl_fn = baseline_fn(&cfg.repo, &task.parent, task, cfg.budget, &snap)?;

        let (blfn_passed, blfn_timed_out) = run_edit_stage(
            &cfg.repo,
            &task.parent,
            &task.test_signal,
            cfg.seeds,
            cfg.test_timeout,
            editor,
            agentic,
            Some(
                out_dir
                    .join("transcripts")
                    .join(format!("{}__baseline-fn.md", task.id)),
            ),
            &task.task_text,
            &bl_fn.items,
        )?;

        let blfn_files_ordered = ordered_files(&bl_fn.items);
        let blfn_symbols_ordered: Vec<String> = bl_fn.surfaced_symbols.iter().cloned().collect();
        records.push(PerTaskRecord {
            task_id: task.id.clone(),
            bucket: SizeBucket::of(task.gt_files.len()),
            class: task.class,
            arm: "baseline-fn".to_owned(),
            total_tokens: bl_fn.total_tokens,
            recall_k_files: recall_at_k(&blfn_files_ordered, &gt.files, usize::MAX),
            recall_5_files: recall_at_k(&blfn_files_ordered, &gt.files, 5),
            recall_10_files: recall_at_k(&blfn_files_ordered, &gt.files, 10),
            recall_20_files: recall_at_k(&blfn_files_ordered, &gt.files, 20),
            recall_k_symbols: recall_at_k(&blfn_symbols_ordered, &gt_symbols_str, usize::MAX),
            passed: blfn_passed,
            timed_out: blfn_timed_out,
            connection_surfaced: false,
            frontier_surfaced: false,
        });
    }

    // -----------------------------------------------------------------------
    // Step 3: aggregate + write
    // -----------------------------------------------------------------------
    // Fixed CI seed: 0xC0DEDB.
    let mut report = aggregate(&records, 0x00C0_DEDB);
    // Stamp the pre-registration hash so `gate eval` accepts this report as
    // produced under a registered config (recall@k/tokens stay bit-identical).
    report.gate_config_hash = cfg.gate_config_hash.clone();
    write_json(&report, out_dir).map_err(BenchError::Io)?;

    Ok(report)
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Run the edit stage `seeds` times for one (task, arm) pair.
///
/// Returns `(passed, timed_out)` where:
/// - `passed` = majority vote among seeds (`> seeds/2` passed; with seeds=1, =
///   that single run).
/// - `timed_out` = any seed was killed by the timeout.
#[allow(clippy::too_many_arguments)]
pub(crate) fn run_edit_stage(
    repo: &Path,
    parent_sha: &str,
    test_signal: &crate::types::TestSignal,
    seeds: u32,
    timeout: Duration,
    editor: &dyn EditorModel,
    agentic: Option<(&crate::azure_editor::AzureOpenAiEditor, u32)>,
    audit: Option<std::path::PathBuf>,
    task_text: &str,
    items: &[SurfacedItem],
) -> Result<(bool, bool), BenchError> {
    let prompt = render_prompt(task_text, items);

    let mut pass_count: u32 = 0;
    let mut any_timed_out = false;

    for _ in 0..seeds.max(1) {
        let outcome = if let Some((azure, turns)) = agentic {
            // Multi-step agentic loop: the model reads files, edits, sees test
            // output, and revises over up to `turns` turns. Writes a per-arm
            // turn-by-turn transcript to `audit` for after-the-fact inspection.
            crate::agentic::run_agentic_edit(
                repo,
                parent_sha,
                task_text,
                items,
                azure,
                turns,
                timeout,
                audit.as_deref(),
            )?
        } else {
            let patch = editor.edit(&prompt)?;
            // Auto-detect the edit format: a SEARCH/REPLACE response (e.g. from the
            // Azure gpt-4o editor) is applied via the robust string-replace path; a
            // unified-diff response (e.g. MockEditor) goes through `git apply`.
            let sr = crate::azure_editor::parse_search_replace(&patch);
            if sr.is_empty() {
                apply_and_test(repo, parent_sha, &patch, test_signal, timeout)?
            } else {
                crate::azure_editor::apply_search_replace_and_test(
                    repo,
                    parent_sha,
                    &sr,
                    test_signal,
                    timeout,
                )?
            }
        };
        if outcome.passed {
            pass_count += 1;
        }
        if outcome.timed_out {
            any_timed_out = true;
        }
    }

    // Majority vote: strictly more than half the seeds must pass.
    let passed = pass_count > seeds / 2;
    Ok((passed, any_timed_out))
}

/// Get the HEAD SHA of `repo` (used to stamp run-level pins in report headers).
///
/// Returns an empty string on failure rather than propagating an error, since
/// this is purely informational.
#[must_use]
pub fn repo_head_sha(repo: &Path) -> String {
    Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-parse", "HEAD"])
        .output()
        .ok()
        .and_then(|o| {
            if o.status.success() {
                String::from_utf8(o.stdout)
                    .ok()
                    .map(|s| s.trim().to_owned())
            } else {
                None
            }
        })
        .unwrap_or_default()
}
