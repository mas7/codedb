//! Aggregated benchmark report types and rendering for the Phase 06 harness.
//!
//! All output is deterministic: `BTreeMap` for arm/bucket keying, sorted slices
//! for table rows, and the same [`crate::metrics::bootstrap_ci`] seeded LCG for CIs.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::metrics::{bootstrap_ci, pass_rate, tokens_to_correct_edit};
use crate::types::{SizeBucket, TaskClass};

// ---------------------------------------------------------------------------
// PerTaskRecord
// ---------------------------------------------------------------------------

/// A single per-task measurement row, one per (task, arm) pair.
///
/// All fields are public and `serde`-capable; downstream gate evaluators
/// (Task 07) read the JSON files produced by [`write_json`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PerTaskRecord {
    /// Unique task identifier.
    pub task_id: String,
    /// Size stratification bucket.
    pub bucket: SizeBucket,
    /// Task specificity class.
    pub class: TaskClass,
    /// Name of the arm that produced this record.
    pub arm: String,
    /// Total estimated tokens used by this arm for this task.
    pub total_tokens: u32,
    /// Recall@k (all items) for ground-truth files.  `None` if `gt_files` was empty.
    pub recall_k_files: Option<f32>,
    /// Recall@5 for ground-truth files.  `None` if `gt_files` was empty.
    pub recall_5_files: Option<f32>,
    /// Recall@10 for ground-truth files.  `None` if `gt_files` was empty.
    pub recall_10_files: Option<f32>,
    /// Recall@20 for ground-truth files.  `None` if `gt_files` was empty.
    pub recall_20_files: Option<f32>,
    /// Recall@k (all items) for ground-truth symbols.  `None` if `gt_symbols` was empty.
    pub recall_k_symbols: Option<f32>,
    /// Whether the edit-stage patch produced a passing test suite.
    pub passed: bool,
    /// Whether the edit-stage test runner was killed by the timeout.
    pub timed_out: bool,
    /// Whether the packet demonstrated a cross-file structural connection that
    /// the baseline did not surface.
    pub connection_surfaced: bool,
    /// Whether the served blast-radius frontier surfaced a ground-truth file the
    /// baseline never read (P1 kill-metric; `false` for baseline arms).
    #[serde(default)]
    pub frontier_surfaced: bool,
}

// ---------------------------------------------------------------------------
// ArmAggregate
// ---------------------------------------------------------------------------

/// Aggregated metrics for one benchmark arm over a set of tasks.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ArmAggregate {
    /// Arm name.
    pub arm: String,
    /// Mean recall@10 over ground-truth files (tasks with empty gt excluded).
    pub recall_10_files_mean: f32,
    /// 95% bootstrap CI for recall@10.
    pub recall_10_files_ci: (f32, f32),
    /// Mean recall@k (full packet) over ground-truth files.
    pub recall_k_files_mean: f32,
    /// Mean total tokens across all tasks.
    pub mean_total_tokens: f32,
    /// Median tokens among tasks whose edit passed.  `None` if no passes.
    pub median_tokens_to_edit: Option<f32>,
    /// Pass rate (fraction of tasks whose edit passed).
    pub pass_rate: f32,
    /// Mean tokens among tasks whose edit failed.  `None` if no failures.
    pub tokens_on_failures_mean: Option<f32>,
    /// Number of tasks where a genuine cross-file structural connection was surfaced.
    pub connection_surfacing_count: u32,
    /// Number of tasks where the served frontier surfaced blast-radius the
    /// baseline missed.
    pub frontier_surfacing_count: u32,
    /// Total number of tasks in this slice.
    pub n_tasks: usize,
}

// ---------------------------------------------------------------------------
// BucketRow
// ---------------------------------------------------------------------------

/// Per-bucket aggregate breakdown for one arm.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BucketRow {
    /// The size bucket (Small / Medium / Large).
    pub bucket: SizeBucket,
    /// Arm aggregate for this bucket.
    pub aggregate: ArmAggregate,
}

// ---------------------------------------------------------------------------
// Report
// ---------------------------------------------------------------------------

/// The complete Phase 06 benchmark report.
///
/// Consumed by the Task 07 gate evaluator.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Report {
    /// Tokenizer identifier.  Always `"chars/4"` in Phase 06.
    pub tokenizer_id: String,
    /// Per-arm, per-bucket breakdowns.  Keyed by arm name, then bucket order.
    pub by_bucket: BTreeMap<String, Vec<BucketRow>>,
    /// Per-arm overall aggregate (all buckets combined).
    pub overall: BTreeMap<String, ArmAggregate>,
    /// Flat per-task records in deterministic order (sorted by task_id, then arm).
    pub per_task: Vec<PerTaskRecord>,
    /// BLAKE3 hex hash of the [`crate::gate::GateConfig`] under which this report was
    /// produced.  `None` when the report was produced outside a formal gate run.
    ///
    /// The Phase 07 [`crate::gate::assert_preregistration_immutable`] check requires this
    /// to equal `config_hash(&config).to_string()`, blocking post-hoc threshold changes.
    #[serde(default)]
    pub gate_config_hash: Option<String>,
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Build an [`ArmAggregate`] from a slice of records for one arm.
fn arm_aggregate(arm: &str, records: &[&PerTaskRecord], ci_seed: u64) -> ArmAggregate {
    let n_tasks = records.len();

    // recall@10 samples (skip None).
    let r10_samples: Vec<f32> = records.iter().filter_map(|r| r.recall_10_files).collect();
    let recall_10_files_mean = if r10_samples.is_empty() {
        0.0
    } else {
        r10_samples.iter().sum::<f32>() / r10_samples.len() as f32
    };
    let recall_10_files_ci = bootstrap_ci(&r10_samples, 1_000, ci_seed);

    // recall@k samples.
    let rk_samples: Vec<f32> = records.iter().filter_map(|r| r.recall_k_files).collect();
    let recall_k_files_mean = if rk_samples.is_empty() {
        0.0
    } else {
        rk_samples.iter().sum::<f32>() / rk_samples.len() as f32
    };

    // Total tokens mean.
    let mean_total_tokens = if n_tasks == 0 {
        0.0
    } else {
        records.iter().map(|r| r.total_tokens as f64).sum::<f64>() as f32 / n_tasks as f32
    };

    // Token stats (pass/fail split).
    let per_task_tokens: Vec<(u32, bool)> =
        records.iter().map(|r| (r.total_tokens, r.passed)).collect();
    let tok_stats = tokens_to_correct_edit(&per_task_tokens);

    // Pass rate.
    let outcomes: Vec<bool> = records.iter().map(|r| r.passed).collect();
    let pr = pass_rate(&outcomes);

    // Connection surfacing count.
    let connection_surfacing_count =
        records.iter().filter(|r| r.connection_surfaced).count() as u32;

    // Frontier surfacing count.
    let frontier_surfacing_count = records.iter().filter(|r| r.frontier_surfaced).count() as u32;

    ArmAggregate {
        arm: arm.to_owned(),
        recall_10_files_mean,
        recall_10_files_ci,
        recall_k_files_mean,
        mean_total_tokens,
        median_tokens_to_edit: tok_stats.median_on_pass,
        pass_rate: pr,
        tokens_on_failures_mean: tok_stats.tokens_on_failures_mean,
        connection_surfacing_count,
        frontier_surfacing_count,
        n_tasks,
    }
}

// ---------------------------------------------------------------------------
// aggregate
// ---------------------------------------------------------------------------

/// Aggregate a flat slice of per-task records into a [`Report`].
///
/// - Buckets tasks into Small / Medium / Large by [`SizeBucket`].
/// - Computes per-arm, per-bucket aggregates and an Overall row for each arm.
/// - Uses `ci_seed` for all bootstrap CI computations (deterministic).
///
/// The `per_task` field in the returned report is sorted by `(task_id, arm)`.
#[must_use]
pub fn aggregate(records: &[PerTaskRecord], ci_seed: u64) -> Report {
    // Collect all arm names in deterministic order.
    let mut arm_names: Vec<String> = {
        let mut set: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for r in records {
            set.insert(r.arm.clone());
        }
        set.into_iter().collect()
    };
    arm_names.sort();

    let buckets = [SizeBucket::Small, SizeBucket::Medium, SizeBucket::Large];

    let mut by_bucket: BTreeMap<String, Vec<BucketRow>> = BTreeMap::new();
    let mut overall: BTreeMap<String, ArmAggregate> = BTreeMap::new();

    for arm in &arm_names {
        let arm_records: Vec<&PerTaskRecord> = records.iter().filter(|r| &r.arm == arm).collect();

        // Per-bucket rows.
        let mut bucket_rows: Vec<BucketRow> = Vec::with_capacity(buckets.len());
        for &bkt in &buckets {
            let bkt_records: Vec<&PerTaskRecord> = arm_records
                .iter()
                .copied()
                .filter(|r| r.bucket == bkt)
                .collect();
            let agg = arm_aggregate(arm, &bkt_records, ci_seed);
            bucket_rows.push(BucketRow {
                bucket: bkt,
                aggregate: agg,
            });
        }
        by_bucket.insert(arm.clone(), bucket_rows);

        // Overall aggregate.
        let overall_agg = arm_aggregate(arm, &arm_records, ci_seed);
        overall.insert(arm.clone(), overall_agg);
    }

    // Sorted per-task records.
    let mut per_task = records.to_vec();
    per_task.sort_by(|a, b| a.task_id.cmp(&b.task_id).then(a.arm.cmp(&b.arm)));

    Report {
        tokenizer_id: "chars/4".to_owned(),
        by_bucket,
        overall,
        per_task,
        gate_config_hash: None,
    }
}

// ---------------------------------------------------------------------------
// write_json
// ---------------------------------------------------------------------------

/// Write the report as JSON files into `dir`.
///
/// Creates two files:
/// - `report.json` — the full [`Report`] (overall + per-bucket + per-task).
/// - `per_task.json` — only the flat [`PerTaskRecord`] slice (for quick inspection).
///
/// # Errors
///
/// Returns [`std::io::Error`] if directory creation or file writing fails.
pub fn write_json(report: &Report, dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;

    let report_json = serde_json::to_string_pretty(report).map_err(std::io::Error::other)?;
    std::fs::write(dir.join("report.json"), report_json)?;

    let per_task_json =
        serde_json::to_string_pretty(&report.per_task).map_err(std::io::Error::other)?;
    std::fs::write(dir.join("per_task.json"), per_task_json)?;

    Ok(())
}

// ---------------------------------------------------------------------------
// render_table
// ---------------------------------------------------------------------------

/// Render a deterministic text table of the report for console output.
///
/// The column layout matches the Phase 07 gate evaluator's expected shape:
///
/// ```text
/// tokenizer: chars/4
///
/// Overall
/// Arm        | N  | R@10  | R@k   | Tokens | MedianTok | PassRate | ConnSurf
/// ...
///
/// Small (1 gt-file)
/// ...
///
/// Medium (2-4 gt-files)
/// ...
///
/// Large (5+ gt-files)
/// ...
/// ```
///
/// The output is byte-identical across two calls with the same [`Report`].
#[must_use]
pub fn render_table(report: &Report) -> String {
    let mut out = String::new();

    out.push_str(&format!("tokenizer: {}\n", report.tokenizer_id));
    out.push('\n');

    let header = format!(
        "{:<20} | {:>5} | {:>6} | {:>6} | {:>8} | {:>9} | {:>8} | {:>8}",
        "Arm", "N", "R@10", "R@k", "Tokens", "MedianTok", "PassRate", "ConnSurf"
    );
    let sep = "-".repeat(header.len());

    // Overall.
    out.push_str("Overall\n");
    out.push_str(&header);
    out.push('\n');
    out.push_str(&sep);
    out.push('\n');
    for arm in report.overall.keys() {
        let agg = &report.overall[arm];
        append_arm_row(&mut out, agg);
    }
    out.push('\n');

    // Per-bucket sections.
    let bucket_labels = [
        (SizeBucket::Small, "Small (1 gt-file)"),
        (SizeBucket::Medium, "Medium (2-4 gt-files)"),
        (SizeBucket::Large, "Large (5+ gt-files)"),
    ];

    for (bkt, label) in &bucket_labels {
        out.push_str(label);
        out.push('\n');
        out.push_str(&header);
        out.push('\n');
        out.push_str(&sep);
        out.push('\n');
        // Iterate arms in sorted order (by_bucket keys are BTreeMap → sorted).
        for arm in report.by_bucket.keys() {
            if let Some(rows) = report.by_bucket.get(arm) {
                for row in rows {
                    if row.bucket == *bkt {
                        append_arm_row(&mut out, &row.aggregate);
                    }
                }
            }
        }
        out.push('\n');
    }

    out
}

/// Append one arm row to `out`.
fn append_arm_row(out: &mut String, agg: &ArmAggregate) {
    let median_str = agg
        .median_tokens_to_edit
        .map_or("      N/A".to_owned(), |v| format!("{v:>9.1}"));
    out.push_str(&format!(
        "{:<20} | {:>5} | {:>6.3} | {:>6.3} | {:>8.1} | {} | {:>8.3} | {:>8}\n",
        agg.arm,
        agg.n_tasks,
        agg.recall_10_files_mean,
        agg.recall_k_files_mean,
        agg.mean_total_tokens,
        median_str,
        agg.pass_rate,
        agg.connection_surfacing_count,
    ));
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::TaskClass;

    #[allow(clippy::too_many_arguments)]
    fn make_record(
        task_id: &str,
        arm: &str,
        gt_file_count: usize,
        total_tokens: u32,
        recall_10: Option<f32>,
        recall_k: Option<f32>,
        passed: bool,
        connection: bool,
    ) -> PerTaskRecord {
        let bucket = SizeBucket::of(gt_file_count);
        PerTaskRecord {
            task_id: task_id.to_owned(),
            bucket,
            class: TaskClass::Clear,
            arm: arm.to_owned(),
            total_tokens,
            recall_k_files: recall_k,
            recall_5_files: None,
            recall_10_files: recall_10,
            recall_20_files: None,
            recall_k_symbols: None,
            passed,
            timed_out: false,
            connection_surfaced: connection,
            frontier_surfaced: false,
        }
    }

    // -----------------------------------------------------------------------
    // aggregate buckets correctly
    // -----------------------------------------------------------------------

    #[test]
    fn aggregate_buckets_correctly() {
        let records = vec![
            make_record("t1", "codedb", 1, 100, Some(0.8), Some(0.9), true, false), // Small
            make_record("t2", "codedb", 3, 200, Some(0.5), Some(0.6), false, true), // Medium
            make_record("t3", "codedb", 6, 300, Some(0.3), Some(0.4), true, false), // Large
        ];

        let report = aggregate(&records, 42);

        // Verify arm present.
        assert!(report.overall.contains_key("codedb"));

        // Overall has all 3 tasks.
        assert_eq!(report.overall["codedb"].n_tasks, 3);

        // per_task is sorted by task_id.
        let ids: Vec<&str> = report.per_task.iter().map(|r| r.task_id.as_str()).collect();
        assert_eq!(ids, vec!["t1", "t2", "t3"]);

        // Bucket breakdowns: each bucket should have 1 task for codedb.
        let bucket_rows = &report.by_bucket["codedb"];
        let small_row = bucket_rows
            .iter()
            .find(|r| r.bucket == SizeBucket::Small)
            .expect("Small row");
        assert_eq!(small_row.aggregate.n_tasks, 1);

        let medium_row = bucket_rows
            .iter()
            .find(|r| r.bucket == SizeBucket::Medium)
            .expect("Medium row");
        assert_eq!(medium_row.aggregate.n_tasks, 1);

        let large_row = bucket_rows
            .iter()
            .find(|r| r.bucket == SizeBucket::Large)
            .expect("Large row");
        assert_eq!(large_row.aggregate.n_tasks, 1);

        // Overall spans all tasks.
        let overall = &report.overall["codedb"];
        assert_eq!(overall.n_tasks, 3);
    }

    #[test]
    fn aggregate_overall_spans_all_buckets() {
        let records = vec![
            // 1 Small, 1 Medium, 1 Large.
            make_record("a", "arm1", 1, 100, Some(1.0), Some(1.0), true, true),
            make_record("b", "arm1", 3, 200, Some(0.5), Some(0.5), false, false),
            make_record("c", "arm1", 7, 300, Some(0.0), Some(0.0), false, false),
        ];
        let report = aggregate(&records, 1);
        assert_eq!(report.overall["arm1"].n_tasks, 3);
    }

    // -----------------------------------------------------------------------
    // render_table is byte-identical across two calls
    // -----------------------------------------------------------------------

    #[test]
    fn render_table_deterministic() {
        let records = vec![
            make_record("t1", "baseline", 1, 512, Some(0.7), Some(0.8), true, false),
            make_record("t2", "codedb", 1, 256, Some(0.9), Some(0.95), true, true),
            make_record("t3", "baseline", 4, 800, Some(0.4), Some(0.5), false, false),
            make_record("t4", "codedb", 4, 400, Some(0.6), Some(0.7), true, true),
        ];
        let report = aggregate(&records, 99);
        let table1 = render_table(&report);
        let table2 = render_table(&report);
        assert_eq!(table1, table2, "render_table must be byte-identical");
    }

    #[test]
    fn render_table_contains_header_pins() {
        let records = vec![make_record(
            "t1",
            "codedb",
            2,
            100,
            Some(1.0),
            Some(1.0),
            true,
            false,
        )];
        let report = aggregate(&records, 7);
        let table = render_table(&report);
        assert!(
            table.contains("tokenizer: chars/4"),
            "table must pin tokenizer id"
        );
        assert!(table.contains("Overall"), "table must have Overall section");
        assert!(table.contains("R@10"), "table must have R@10 column");
        assert!(
            table.contains("PassRate"),
            "table must have PassRate column"
        );
        assert!(
            table.contains("ConnSurf"),
            "table must have ConnSurf column"
        );
    }

    // -----------------------------------------------------------------------
    // write_json roundtrip
    // -----------------------------------------------------------------------

    #[test]
    fn write_json_roundtrip() {
        let records = vec![make_record(
            "task-abc",
            "codedb",
            1,
            512,
            Some(0.9),
            Some(1.0),
            true,
            true,
        )];
        let report = aggregate(&records, 42);

        let dir = tempfile::TempDir::new().expect("tempdir");
        write_json(&report, dir.path()).expect("write_json");

        // report.json must exist and be valid JSON.
        let report_bytes =
            std::fs::read(dir.path().join("report.json")).expect("report.json must exist");
        let decoded: Report =
            serde_json::from_slice(&report_bytes).expect("report.json must be valid Report JSON");
        assert_eq!(decoded.tokenizer_id, "chars/4");
        assert_eq!(decoded.per_task.len(), 1);
        assert_eq!(decoded.per_task[0].task_id, "task-abc");

        // per_task.json must exist and be valid JSON.
        let per_task_bytes =
            std::fs::read(dir.path().join("per_task.json")).expect("per_task.json must exist");
        let per_task: Vec<PerTaskRecord> =
            serde_json::from_slice(&per_task_bytes).expect("per_task.json must be valid JSON");
        assert_eq!(per_task.len(), 1);
    }

    // -----------------------------------------------------------------------
    // PerTaskRecord serde roundtrip
    // -----------------------------------------------------------------------

    #[test]
    fn per_task_record_serde_roundtrip() {
        let rec = make_record("r1", "baseline", 3, 1024, Some(0.5), Some(0.6), false, true);
        let json = serde_json::to_string(&rec).expect("serialize");
        let decoded: PerTaskRecord = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(rec, decoded);
    }

    // -----------------------------------------------------------------------
    // Two-arm aggregate
    // -----------------------------------------------------------------------

    #[test]
    fn two_arm_aggregate() {
        let records = vec![
            make_record("t1", "baseline", 1, 400, Some(0.5), Some(0.6), false, false),
            make_record("t1", "codedb", 1, 200, Some(0.9), Some(1.0), true, true),
        ];
        let report = aggregate(&records, 5);

        // Both arms present.
        assert!(report.overall.contains_key("baseline"));
        assert!(report.overall.contains_key("codedb"));

        // Sorted order in per_task: same task_id → sort by arm.
        assert_eq!(report.per_task[0].arm, "baseline");
        assert_eq!(report.per_task[1].arm, "codedb");

        // codedb arm has 1 pass → pass_rate = 1.0.
        assert!((report.overall["codedb"].pass_rate - 1.0).abs() < 1e-6);
        // baseline arm has 0 passes → pass_rate = 0.0.
        assert!((report.overall["baseline"].pass_rate - 0.0).abs() < 1e-6);
    }
}
