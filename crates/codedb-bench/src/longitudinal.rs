//! Longitudinal served-vs-cold driver + report (P6).

use std::collections::BTreeMap;
use std::path::Path;
use std::time::Duration;

use codedb_store::Hash;

use crate::edit_stage::EditorModel;
use crate::ground_truth::ground_truth;
use crate::metrics::{
    longitudinal_slope, ordered_files, recall_at_k, rework_turns, served_cold_divergence,
    silent_regression,
};
use crate::replay::{build_task, is_in_scope, selected_commits, BenchError};
use crate::run::run_edit_stage;
use crate::served::{deposits_from_ground_truth, serve_with_beliefs, BeliefStore, ServeMode};
use crate::snapshot::build_parent_snapshot;

/// A touched-area window: the oldest-first sequence of in-scope commits whose
/// diff touched a single `.rs` file.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TouchedWindow {
    /// Stable 64-hex id: `blake3(scope | first_commit | last_commit)`.
    pub window_id: String,
    /// The touched-area key: a repo-relative `.rs` file path.
    pub scope: String,
    /// In-scope commit SHAs touching `scope`, oldest-first.
    pub commits: Vec<String>,
}

/// Enumerate touched-area windows from git history.
///
/// For every in-scope commit (see [`is_in_scope`]), each changed `.rs` file is
/// credited; the per-file commit lists are then reversed to oldest-first,
/// filtered to `len >= min_len`, sorted by scope, and capped at `max_windows`.
/// Deterministic: `selected_commits` is newest-first and `BTreeMap` keeps scope
/// order stable.
///
/// # Errors
/// Returns [`BenchError`] on git failure.
pub fn touched_windows(
    repo: &Path,
    max_windows: usize,
    min_len: usize,
) -> Result<Vec<TouchedWindow>, BenchError> {
    let shas = selected_commits(repo, 100_000)?;
    let mut by_scope: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for sha in &shas {
        let task = match build_task(repo, sha)? {
            Some(t) => t,
            None => continue,
        };
        // build_task already enforces scope; this re-check keeps the touched set
        // to substantive .rs changes and documents the invariant.
        if !is_in_scope(repo, &task.parent, sha)? {
            continue;
        }
        for file in task.gt_files.iter().filter(|f| f.ends_with(".rs")) {
            by_scope.entry(file.clone()).or_default().push(sha.clone());
        }
    }

    let mut windows = Vec::new();
    for (scope, mut commits_newest_first) in by_scope {
        if commits_newest_first.len() < min_len {
            continue;
        }
        commits_newest_first.reverse(); // now oldest-first
        let commits = commits_newest_first;
        let first = commits.first().cloned().unwrap_or_default();
        let last = commits.last().cloned().unwrap_or_default();
        let key = format!("{scope}|{first}|{last}");
        let window_id = Hash::of(key.as_bytes()).to_string();
        windows.push(TouchedWindow {
            window_id,
            scope,
            commits,
        });
    }
    windows.sort_by(|a, b| a.scope.cmp(&b.scope));
    windows.truncate(max_windows);
    Ok(windows)
}

/// One measurement row per (window-position, arm) in a longitudinal run.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LongTaskRecord {
    /// The touched-area window this row belongs to.
    pub window_id: String,
    /// The touched-area scope (repo-relative `.rs` path).
    pub scope: String,
    /// 0-based position within the oldest-first window.
    pub position: u32,
    /// Replayed task id (short commit SHA from `build_task`).
    pub task_id: String,
    /// `"codedb-cold"` or `"codedb-served"` (see [`ServeMode::arm_label`]).
    pub arm: String,
    /// Estimated tokens the arm served for this task.
    pub total_tokens: u32,
    /// Recall@10 over ground-truth files (`None` if `gt_files` empty).
    pub recall_10_files: Option<f32>,
    /// Recall@k (full packet) over ground-truth files.
    pub recall_k_files: Option<f32>,
    /// Served-vs-cold file-set divergence (served rows only; `0.0` on cold).
    pub served_cold_divergence: f32,
    /// Whether the edit passed (model-gated; false under MockEditor).
    pub passed: bool,
    /// Whether the edit-stage test runner timed out.
    pub timed_out: bool,
    /// Rework turns beyond the first (model-gated; `0` under MockEditor).
    pub rework_turns: u32,
    /// Silent regression flag (model-gated; `false` under MockEditor).
    pub silent_regression: bool,
}

/// Per-window longitudinal rollup — the section the P6 gate reads.
#[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct LongitudinalAggregate {
    /// Window id.
    pub window_id: String,
    /// Window scope.
    pub scope: String,
    /// Number of served positions.
    pub positions: usize,
    /// OLS slope of served token cost over position (< 0 = N+1 cheaper).
    pub served_token_slope: f32,
    /// OLS slope of served recall@10 over position (> 0 = N+1 easier).
    pub served_recall_slope: f32,
    /// OLS slope of COLD token cost (control; should be ~flat).
    pub cold_token_slope: f32,
    /// Mean served-vs-cold divergence across positions.
    pub mean_divergence: f32,
    /// Total rework turns across served positions (model-gated).
    pub rework_total: u32,
    /// Total silent regressions across served positions (model-gated).
    pub silent_regression_total: u32,
}

/// The complete P6 longitudinal report (self-contained; no v1 `Report` reuse).
///
/// Carries NO wall-clock, so its JSON is byte-identical across runs (the
/// reproducibility invariant, mirroring the v1 `Report`).
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LongitudinalReport {
    /// Tokenizer id — always `"chars/4"` in P6.
    pub tokenizer_id: String,
    /// Per-window rollups, keyed by `window_id` (`BTreeMap` → deterministic).
    pub windows: BTreeMap<String, LongitudinalAggregate>,
    /// Flat per-(position,arm) rows, sorted by `(window_id, position, arm)`.
    pub per_task: Vec<LongTaskRecord>,
    /// BLAKE3 hex of the [`crate::gate_p6::P6GateConfig`] this run was produced
    /// under; `None` for exploratory runs. Admissibility hinges on this.
    #[serde(default)]
    pub gate_config_hash: Option<String>,
}

/// Aggregate flat rows into a [`LongitudinalReport`] (deterministic).
#[must_use]
pub fn aggregate_longitudinal(
    records: &[LongTaskRecord],
    gate_config_hash: Option<String>,
) -> LongitudinalReport {
    let served = ServeMode::Served.arm_label();
    let cold = ServeMode::Cold.arm_label();

    let mut by_window: BTreeMap<String, Vec<&LongTaskRecord>> = BTreeMap::new();
    for r in records {
        by_window.entry(r.window_id.clone()).or_default().push(r);
    }

    let mut windows: BTreeMap<String, LongitudinalAggregate> = BTreeMap::new();
    for (wid, mut rows) in by_window {
        rows.sort_by(|a, b| a.position.cmp(&b.position).then_with(|| a.arm.cmp(&b.arm)));
        let scope = rows.first().map(|r| r.scope.clone()).unwrap_or_default();

        let mut served_rows: Vec<&LongTaskRecord> =
            rows.iter().copied().filter(|r| r.arm == served).collect();
        served_rows.sort_by_key(|r| r.position);
        let mut cold_rows: Vec<&LongTaskRecord> =
            rows.iter().copied().filter(|r| r.arm == cold).collect();
        cold_rows.sort_by_key(|r| r.position);

        let tokens: Vec<f32> = served_rows.iter().map(|r| r.total_tokens as f32).collect();
        let recall: Vec<f32> = served_rows
            .iter()
            .map(|r| r.recall_10_files.unwrap_or(0.0))
            .collect();
        let cold_tokens: Vec<f32> = cold_rows.iter().map(|r| r.total_tokens as f32).collect();
        let mean_divergence = if served_rows.is_empty() {
            0.0
        } else {
            served_rows
                .iter()
                .map(|r| r.served_cold_divergence)
                .sum::<f32>()
                / served_rows.len() as f32
        };

        windows.insert(
            wid.clone(),
            LongitudinalAggregate {
                window_id: wid,
                scope,
                positions: served_rows.len(),
                served_token_slope: longitudinal_slope(&tokens),
                served_recall_slope: longitudinal_slope(&recall),
                cold_token_slope: longitudinal_slope(&cold_tokens),
                mean_divergence,
                rework_total: served_rows.iter().map(|r| r.rework_turns).sum(),
                silent_regression_total: served_rows.iter().filter(|r| r.silent_regression).count()
                    as u32,
            },
        );
    }

    let mut per_task = records.to_vec();
    per_task.sort_by(|a, b| {
        a.window_id
            .cmp(&b.window_id)
            .then_with(|| a.position.cmp(&b.position))
            .then_with(|| a.arm.cmp(&b.arm))
    });

    LongitudinalReport {
        tokenizer_id: "chars/4".to_owned(),
        windows,
        per_task,
        gate_config_hash,
    }
}

/// Write `longitudinal_report.json` into `dir` (pretty, deterministic).
///
/// # Errors
/// Returns [`std::io::Error`] on directory-create/write/serialize failure.
pub fn write_longitudinal_json(report: &LongitudinalReport, dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    let json = serde_json::to_string_pretty(report).map_err(std::io::Error::other)?;
    std::fs::write(dir.join("longitudinal_report.json"), json)
}

/// Render a deterministic, byte-identical text table of the longitudinal report.
#[must_use]
pub fn render_longitudinal_table(report: &LongitudinalReport) -> String {
    let mut out = format!("tokenizer: {}\n\n", report.tokenizer_id);
    let header = format!(
        "{:<20} | {:>4} | {:>10} | {:>12} | {:>9} | {:>7}",
        "scope", "pos", "tok_slope", "recall_slope", "mean_div", "regress"
    );
    let sep = "-".repeat(header.len());
    out.push_str(&header);
    out.push('\n');
    out.push_str(&sep);
    out.push('\n');
    for agg in report.windows.values() {
        out.push_str(&format!(
            "{:<20} | {:>4} | {:>10.4} | {:>12.4} | {:>9.4} | {:>7}\n",
            agg.scope,
            agg.positions,
            agg.served_token_slope,
            agg.served_recall_slope,
            agg.mean_divergence,
            agg.silent_regression_total,
        ));
    }
    out
}

/// Configuration for a longitudinal served-vs-cold run.
pub struct LongitudinalConfig {
    /// Git repository to replay.
    pub repo: std::path::PathBuf,
    /// Maximum touched-area windows to evaluate.
    pub max_windows: usize,
    /// Minimum positions per window (short windows are dropped).
    pub min_window_len: usize,
    /// Token budget per arm per position.
    pub budget: u32,
    /// Belief sub-budget carved for the served arm (`None` disables serving).
    pub mem_budget: Option<u32>,
    /// Edit-stage seeds per (position, arm).
    pub seeds: u32,
    /// `cargo test` timeout per seed.
    pub test_timeout: Duration,
    /// Pre-registration hash stamped into the report (admissibility).
    pub gate_config_hash: Option<String>,
    /// Exact window-id allowlist (the pinned gate set); `None` = all windows.
    pub gate_window_ids: Option<std::collections::BTreeSet<String>>,
}

/// Run the longitudinal served-vs-cold experiment.
///
/// For every touched-area window (oldest-first), a fresh [`BeliefStore`] carries
/// deposits across positions: each position runs the COLD arm (no beliefs) and
/// the SERVED arm (beliefs from prior positions in the same scope), then deposits
/// this position's ground-truth beliefs for the next. Both arms share one parent
/// snapshot. No wall-clock is recorded, so the JSON is byte-identical across runs.
///
/// # Errors
/// Returns [`BenchError`] on git/store/io failure.
pub fn run_longitudinal(
    cfg: &LongitudinalConfig,
    editor: &dyn EditorModel,
    out_dir: &Path,
) -> Result<LongitudinalReport, BenchError> {
    let mut windows = touched_windows(&cfg.repo, cfg.max_windows, cfg.min_window_len)?;
    if let Some(allow) = &cfg.gate_window_ids {
        windows.retain(|w| allow.contains(&w.window_id));
    }

    let mut records: Vec<LongTaskRecord> = Vec::new();

    for window in &windows {
        let mut store = BeliefStore::new();
        let scopes: std::collections::BTreeSet<String> =
            std::iter::once(window.scope.clone()).collect();

        for (pos, sha) in window.commits.iter().enumerate() {
            let task = match build_task(&cfg.repo, sha)? {
                Some(t) => t,
                None => continue,
            };
            let snap = build_parent_snapshot(&cfg.repo, &task.parent)?;
            let gt = ground_truth(&cfg.repo, &task, &snap)?;

            // Cold arm: empty store, no belief budget (== codedb_arm).
            let cold = serve_with_beliefs(
                &cfg.repo,
                &task.parent,
                &snap,
                &task,
                cfg.budget,
                vec![],
                vec![],
                None,
            )?;
            // Served arm: beliefs accumulated for this scope so far.
            let (cands, frags) = store.serve(&scopes);
            let served = serve_with_beliefs(
                &cfg.repo,
                &task.parent,
                &snap,
                &task,
                cfg.budget,
                cands,
                frags,
                cfg.mem_budget,
            )?;

            // Single-shot edit stage (agentic = None ⇒ audit is ignored, so pass
            // None; MockEditor ⇒ deterministic passed=false, timed_out=false).
            let (cold_passed, cold_timed) = run_edit_stage(
                &cfg.repo,
                &task.parent,
                &task.test_signal,
                cfg.seeds,
                cfg.test_timeout,
                editor,
                None,
                None,
                &task.task_text,
                &cold.result.items,
            )?;
            let (served_passed, served_timed) = run_edit_stage(
                &cfg.repo,
                &task.parent,
                &task.test_signal,
                cfg.seeds,
                cfg.test_timeout,
                editor,
                None,
                None,
                &task.task_text,
                &served.result.items,
            )?;

            let cold_files = ordered_files(&cold.result.items);
            let served_files = ordered_files(&served.result.items);
            let divergence = served_cold_divergence(&cold.packet, &served.packet);

            let pos = pos as u32;
            records.push(LongTaskRecord {
                window_id: window.window_id.clone(),
                scope: window.scope.clone(),
                position: pos,
                task_id: task.id.clone(),
                arm: ServeMode::Cold.arm_label().to_owned(),
                total_tokens: cold.result.total_tokens,
                recall_10_files: recall_at_k(&cold_files, &gt.files, 10),
                recall_k_files: recall_at_k(&cold_files, &gt.files, usize::MAX),
                served_cold_divergence: 0.0,
                passed: cold_passed,
                timed_out: cold_timed,
                // VERIFY (model-gated deferral): real rework/regression need turn
                // count out of agentic::run_agentic_edit (EditOutcome) + a
                // parent/post full-suite run. run_edit_stage returns only
                // (passed, timed_out) today, so under MockEditor these are
                // 0/false and evaluate_p6 → PendingModel.
                rework_turns: rework_turns(1),
                silent_regression: silent_regression(cold_passed, cold_passed, cold_passed),
            });
            records.push(LongTaskRecord {
                window_id: window.window_id.clone(),
                scope: window.scope.clone(),
                position: pos,
                task_id: task.id.clone(),
                arm: ServeMode::Served.arm_label().to_owned(),
                total_tokens: served.result.total_tokens,
                recall_10_files: recall_at_k(&served_files, &gt.files, 10),
                recall_k_files: recall_at_k(&served_files, &gt.files, usize::MAX),
                served_cold_divergence: divergence,
                passed: served_passed,
                timed_out: served_timed,
                rework_turns: rework_turns(1),
                silent_regression: silent_regression(served_passed, served_passed, served_passed),
            });

            // Deposit AFTER serving so position p+1 is served by p's beliefs.
            let deposits = deposits_from_ground_truth(&gt, &task, &snap);
            store.deposit(&deposits);
        }
    }

    let report = aggregate_longitudinal(&records, cfg.gate_config_hash.clone());
    write_longitudinal_json(&report, out_dir).map_err(BenchError::Io)?;
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as Cmd;

    fn tiny_repo_touching_one_file(n: usize) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = dir.path().to_path_buf();
        let git = |a: &[&str]| {
            assert!(Cmd::new("git")
                .arg("-C")
                .arg(&repo)
                .args(a)
                .status()
                .unwrap()
                .success())
        };
        git(&["init", "-b", "main"]);
        git(&["config", "user.email", "t@e.com"]);
        git(&["config", "user.name", "T"]);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        for i in 0..n {
            std::fs::write(
                repo.join("src/lib.rs"),
                format!("/// f\npub fn compute() -> u32 {{ {i} }}\n"),
            )
            .unwrap();
            git(&["add", "."]);
            git(&[
                "commit",
                "-m",
                &format!("update compute constant to iteration {i} value"),
            ]);
        }
        (dir, repo)
    }

    #[test]
    fn touched_windows_groups_one_file_oldest_first() {
        let (_d, repo) = tiny_repo_touching_one_file(4);
        // The root commit has no parent (skipped); 3 in-scope child commits touch src/lib.rs.
        let windows = touched_windows(&repo, 8, 2).unwrap();
        let w = windows
            .iter()
            .find(|w| w.scope == "src/lib.rs")
            .expect("window for src/lib.rs");
        assert!(w.commits.len() >= 2, "min_len honored");
        assert_eq!(w.window_id.len(), 64);
        assert_eq!(windows, touched_windows(&repo, 8, 2).unwrap());
    }

    #[test]
    fn touched_windows_drops_windows_below_min_len() {
        let (_d, repo) = tiny_repo_touching_one_file(2); // only 1 in-scope child
        let windows = touched_windows(&repo, 8, 3).unwrap();
        assert!(windows.iter().all(|w| w.commits.len() >= 3));
    }

    #[test]
    fn run_longitudinal_produces_both_arms_per_position() {
        use crate::edit_stage::MockEditor;
        let (_d, repo) = tiny_repo_touching_one_file(4);
        let cfg = LongitudinalConfig {
            repo: repo.clone(),
            max_windows: 8,
            min_window_len: 2,
            budget: 4000,
            mem_budget: Some(600),
            seeds: 1,
            test_timeout: std::time::Duration::from_secs(30),
            gate_config_hash: None,
            gate_window_ids: None,
        };
        let editor = MockEditor::returning("");
        let dir = tempfile::TempDir::new().unwrap();
        let report = run_longitudinal(&cfg, &editor, dir.path()).unwrap();

        let served = crate::served::ServeMode::Served.arm_label();
        let cold = crate::served::ServeMode::Cold.arm_label();
        let n_served = report.per_task.iter().filter(|r| r.arm == served).count();
        let n_cold = report.per_task.iter().filter(|r| r.arm == cold).count();
        assert!(
            n_served > 0 && n_served == n_cold,
            "served/cold rows must pair up"
        );
        assert!(!report.windows.is_empty());
    }

    #[test]
    fn aggregate_longitudinal_computes_served_slopes_per_window() {
        let recs = vec![
            long_rec("w1", "src/a.rs", 0, "codedb-served", 300, Some(0.4), 0.2),
            long_rec("w1", "src/a.rs", 1, "codedb-served", 200, Some(0.6), 0.3),
            long_rec("w1", "src/a.rs", 2, "codedb-served", 100, Some(0.9), 0.5),
            long_rec("w1", "src/a.rs", 0, "codedb-cold", 300, Some(0.4), 0.0),
            long_rec("w1", "src/a.rs", 1, "codedb-cold", 300, Some(0.4), 0.0),
            long_rec("w1", "src/a.rs", 2, "codedb-cold", 300, Some(0.4), 0.0),
        ];
        let report = aggregate_longitudinal(&recs, Some("hash123".to_owned()));
        let agg = report.windows.get("w1").expect("w1 aggregate");
        assert_eq!(agg.positions, 3);
        assert!(agg.served_token_slope < 0.0, "served tokens compound down");
        assert!(agg.served_recall_slope > 0.0, "served recall compounds up");
        assert!(
            (agg.cold_token_slope - 0.0).abs() < 1e-4,
            "cold arm is flat (control)"
        );
        assert!(agg.mean_divergence > 0.0);
        assert_eq!(report.gate_config_hash.as_deref(), Some("hash123"));
    }

    #[test]
    fn write_longitudinal_json_is_valid_and_present() {
        let recs = vec![long_rec(
            "w1",
            "src/a.rs",
            0,
            "codedb-served",
            100,
            Some(0.5),
            0.1,
        )];
        let report = aggregate_longitudinal(&recs, None);
        let dir = tempfile::TempDir::new().unwrap();
        write_longitudinal_json(&report, dir.path()).unwrap();
        let bytes = std::fs::read(dir.path().join("longitudinal_report.json")).unwrap();
        let decoded: LongitudinalReport = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(decoded.tokenizer_id, "chars/4");
        assert_eq!(decoded.per_task.len(), 1);
    }

    fn long_rec(
        win: &str,
        scope: &str,
        pos: u32,
        arm: &str,
        tokens: u32,
        recall10: Option<f32>,
        div: f32,
    ) -> LongTaskRecord {
        LongTaskRecord {
            window_id: win.to_owned(),
            scope: scope.to_owned(),
            position: pos,
            task_id: format!("{win}-{pos}"),
            arm: arm.to_owned(),
            total_tokens: tokens,
            recall_10_files: recall10,
            recall_k_files: recall10,
            served_cold_divergence: div,
            passed: false,
            timed_out: false,
            rework_turns: 0,
            silent_regression: false,
        }
    }
}
