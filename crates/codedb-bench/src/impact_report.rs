//! Per-task IMPACT records and blast-recall aggregation.
//!
//! This module is the IMPACT counterpart of `report.rs` for the LOCATE axis.
//! It emits a **separate** `impact_report.json` rather than extending
//! [`crate::report::PerTaskRecord`], keeping the v1 gate JSON untouched.
//!
//! ## Output shape
//!
//! Per task:
//! ```json
//! { "task_id": "sha:n", "arm": "codedb-impact", "blast_recall": 0.75,
//!   "frontier_tokens": 1200, "n_ripple": 3, "depth": 2,
//!   "direction": "Upstream" }
//! ```
//!
//! Per repo / per arm: mean `blast_recall` (over non-`None` tasks) +
//! 95% bootstrap CI (reusing [`crate::metrics::bootstrap_ci`]).
//!
//! All output is byte-deterministic: [`BTreeMap`] for arm keying, sorted
//! `Vec` for per-task rows (same discipline as `report.rs`).

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::metrics::bootstrap_ci;

// ---------------------------------------------------------------------------
// ImpactDirection
// ---------------------------------------------------------------------------

/// The direction of the frontier arm being scored.
///
/// `Upstream` = inbound callers/tests/impls (the blast direction).
/// `Downstream` = outbound dependencies.
/// `Both` = all frontier items regardless of direction.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum ImpactDirection {
    /// Inbound edges only: callers, tests, implementors.
    Upstream,
    /// Outbound edges only: dependencies.
    Downstream,
    /// Both inbound and outbound edges.
    Both,
}

// ---------------------------------------------------------------------------
// PerImpactRecord
// ---------------------------------------------------------------------------

/// A single per-task measurement row for the IMPACT axis.
///
/// One row per `(task_id, arm)` pair.  Stored in the `impact_report.json` flat
/// array and consumed by the sweep aggregator.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PerImpactRecord {
    /// Unique task identifier (commit SHA + sequence index).
    pub task_id: String,
    /// Name of the arm: `"codedb-impact"` or `"namegrep-caller"`.
    pub arm: String,
    /// Blast recall: fraction of the ripple (`other_changed` = `gt_files \
    /// seed_files`) recovered by this arm.
    ///
    /// `None` when the ripple is empty (a self-contained commit whose only
    /// changed file is the seed's own file).  Empty-ripple tasks are excluded
    /// from the mean — they carry no signal for a blast-radius predictor.
    pub blast_recall: Option<f32>,
    /// Estimated tokens in the files surfaced by this arm.
    ///
    /// For the codedb arm: `count_tokens(byte span of all frontier files)`.
    /// For the grep arm: `count_tokens(byte span of all matched files)`.
    pub frontier_tokens: u32,
    /// Number of files in the ripple (denominator of `blast_recall`).
    ///
    /// `0` when `blast_recall` is `None` (empty ripple).
    pub n_ripple: usize,
    /// Frontier depth lever used for this record.
    ///
    /// `0` = seeds only (attribution baseline); `1`/`2`/`3` = one/two/three
    /// BFS hops over blast-relevant edges.  Always `0` for the grep arm (grep
    /// has no depth concept; depth-0 is the structural-seeding-only baseline).
    pub depth: u32,
    /// Frontier direction scored for this record.
    pub direction: ImpactDirection,
}

// ---------------------------------------------------------------------------
// ImpactArmAggregate
// ---------------------------------------------------------------------------

/// Per-arm aggregate over all IMPACT tasks in one repo.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ImpactArmAggregate {
    /// Arm name.
    pub arm: String,
    /// Mean `blast_recall` over tasks where `blast_recall` is `Some` (non-None).
    ///
    /// `None` when every task in this arm has an empty ripple (no signal).
    pub blast_recall_mean: Option<f32>,
    /// 95% bootstrap confidence interval for `blast_recall_mean`.
    ///
    /// `None` when fewer than two non-None samples are available (CI is
    /// degenerate with a single point).
    pub blast_recall_ci: Option<(f32, f32)>,
    /// Mean `frontier_tokens` across ALL tasks (including skipped ones).
    pub frontier_tokens_mean: f32,
    /// Number of tasks where `blast_recall` is `Some` (contributed to the mean).
    pub n_scored: usize,
    /// Total tasks in this arm (including empty-ripple skipped tasks).
    pub n_total: usize,
}

// ---------------------------------------------------------------------------
// ImpactReport
// ---------------------------------------------------------------------------

/// The complete IMPACT-axis benchmark report for one repo.
///
/// Written to `impact_report.json`.  Byte-deterministic: `BTreeMap` for arm
/// keying, sorted `per_task` slice.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ImpactReport {
    /// Per-arm aggregate (keyed by arm name, `BTreeMap` for deterministic order).
    pub by_arm: BTreeMap<String, ImpactArmAggregate>,
    /// Flat per-task records, sorted by `(task_id, arm)`.
    pub per_task: Vec<PerImpactRecord>,
}

// ---------------------------------------------------------------------------
// aggregate_impact
// ---------------------------------------------------------------------------

/// Aggregate a flat slice of per-task IMPACT records into an [`ImpactReport`].
///
/// - Collects all arm names in deterministic (`BTreeMap`) order.
/// - Computes per-arm `blast_recall_mean` + 95% bootstrap CI over the non-`None`
///   samples, reusing [`bootstrap_ci`] with `ci_seed` for determinism.
/// - Skips tasks with `blast_recall == None` (empty-ripple) from the mean.
/// - `per_task` is sorted by `(task_id, arm)`.
#[must_use]
pub fn aggregate_impact(records: &[PerImpactRecord], ci_seed: u64) -> ImpactReport {
    // Collect all arm names in deterministic order.
    let arm_names: Vec<String> = {
        let mut set: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
        for r in records {
            set.insert(r.arm.clone());
        }
        set.into_iter().collect()
    };

    let mut by_arm: BTreeMap<String, ImpactArmAggregate> = BTreeMap::new();

    for arm in &arm_names {
        let arm_records: Vec<&PerImpactRecord> = records.iter().filter(|r| &r.arm == arm).collect();

        let n_total = arm_records.len();

        // Collect non-None blast_recall samples.
        let samples: Vec<f32> = arm_records.iter().filter_map(|r| r.blast_recall).collect();
        let n_scored = samples.len();

        let blast_recall_mean = if samples.is_empty() {
            None
        } else {
            Some(samples.iter().sum::<f32>() / samples.len() as f32)
        };

        // CI only meaningful with >= 2 samples.
        let blast_recall_ci = if samples.len() >= 2 {
            let (lo, hi) = bootstrap_ci(&samples, 1_000, ci_seed);
            Some((lo, hi))
        } else {
            None
        };

        // Mean frontier tokens (over ALL tasks, including skipped).
        let frontier_tokens_mean = if n_total == 0 {
            0.0
        } else {
            arm_records
                .iter()
                .map(|r| r.frontier_tokens as f64)
                .sum::<f64>() as f32
                / n_total as f32
        };

        by_arm.insert(
            arm.clone(),
            ImpactArmAggregate {
                arm: arm.clone(),
                blast_recall_mean,
                blast_recall_ci,
                frontier_tokens_mean,
                n_scored,
                n_total,
            },
        );
    }

    // Sorted per-task records.
    let mut per_task = records.to_vec();
    per_task.sort_by(|a, b| a.task_id.cmp(&b.task_id).then(a.arm.cmp(&b.arm)));

    ImpactReport { by_arm, per_task }
}

// ---------------------------------------------------------------------------
// write_impact_json
// ---------------------------------------------------------------------------

/// Write the IMPACT report as JSON files into `dir`.
///
/// Creates two files:
/// - `impact_report.json` — the full [`ImpactReport`] (aggregates + per-task).
/// - `impact_per_task.json` — only the flat [`PerImpactRecord`] slice.
///
/// The gate JSON (`report.json` / `per_task.json`) produced by
/// [`crate::report::write_json`] is NOT touched: the IMPACT sweep is a distinct
/// instrument.
///
/// # Errors
///
/// Returns [`std::io::Error`] if directory creation or file writing fails.
pub fn write_impact_json(report: &ImpactReport, dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;

    let report_json = serde_json::to_string_pretty(report).map_err(std::io::Error::other)?;
    std::fs::write(dir.join("impact_report.json"), report_json)?;

    let per_task_json =
        serde_json::to_string_pretty(&report.per_task).map_err(std::io::Error::other)?;
    std::fs::write(dir.join("impact_per_task.json"), per_task_json)?;

    Ok(())
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn make_record(
        task_id: &str,
        arm: &str,
        blast_recall: Option<f32>,
        frontier_tokens: u32,
        n_ripple: usize,
    ) -> PerImpactRecord {
        PerImpactRecord {
            task_id: task_id.to_owned(),
            arm: arm.to_owned(),
            blast_recall,
            frontier_tokens,
            n_ripple,
            depth: 2,
            direction: ImpactDirection::Upstream,
        }
    }

    // -----------------------------------------------------------------------
    // aggregate_impact — basic mean + CI
    // -----------------------------------------------------------------------

    #[test]
    fn aggregate_skips_none_and_computes_mean() {
        let records = vec![
            make_record("t1", "codedb-impact", Some(1.0), 100, 2),
            make_record("t1", "namegrep-caller", Some(0.5), 200, 2),
            make_record("t2", "codedb-impact", Some(0.5), 80, 1),
            make_record("t2", "namegrep-caller", Some(0.0), 160, 1),
            make_record("t3", "codedb-impact", None, 0, 0), // empty ripple → skip
            make_record("t3", "namegrep-caller", None, 0, 0),
        ];

        let report = aggregate_impact(&records, 42);

        // Both arms present.
        assert!(report.by_arm.contains_key("codedb-impact"));
        assert!(report.by_arm.contains_key("namegrep-caller"));

        // codedb-impact mean: (1.0 + 0.5) / 2 = 0.75.
        let codedb = &report.by_arm["codedb-impact"];
        let mean = codedb.blast_recall_mean.expect("Some");
        assert!(
            (mean - 0.75).abs() < 1e-5,
            "codedb-impact mean must be 0.75; got {mean}"
        );
        assert_eq!(codedb.n_scored, 2, "n_scored must be 2");
        assert_eq!(codedb.n_total, 3, "n_total must be 3");

        // namegrep mean: (0.5 + 0.0) / 2 = 0.25.
        let grep = &report.by_arm["namegrep-caller"];
        let grep_mean = grep.blast_recall_mean.expect("Some");
        assert!(
            (grep_mean - 0.25).abs() < 1e-5,
            "namegrep-caller mean must be 0.25; got {grep_mean}"
        );
    }

    #[test]
    fn aggregate_all_none_yields_none_mean() {
        let records = vec![
            make_record("t1", "codedb-impact", None, 0, 0),
            make_record("t2", "codedb-impact", None, 0, 0),
        ];
        let report = aggregate_impact(&records, 1);
        let agg = &report.by_arm["codedb-impact"];
        assert!(
            agg.blast_recall_mean.is_none(),
            "all-None → mean must be None"
        );
        assert!(agg.blast_recall_ci.is_none(), "all-None → CI must be None");
        assert_eq!(agg.n_scored, 0);
        assert_eq!(agg.n_total, 2);
    }

    #[test]
    fn aggregate_single_sample_has_no_ci() {
        // A single non-None sample: mean is defined but CI is degenerate.
        let records = vec![make_record("t1", "arm1", Some(0.8), 50, 1)];
        let report = aggregate_impact(&records, 7);
        let agg = &report.by_arm["arm1"];
        assert!(agg.blast_recall_mean.is_some());
        // With only 1 sample, CI is not meaningful → None.
        assert!(
            agg.blast_recall_ci.is_none(),
            "single-sample CI must be None; got {:?}",
            agg.blast_recall_ci
        );
    }

    // -----------------------------------------------------------------------
    // per_task sorting
    // -----------------------------------------------------------------------

    #[test]
    fn per_task_sorted_by_task_id_then_arm() {
        let records = vec![
            make_record("z", "codedb-impact", Some(0.5), 10, 1),
            make_record("a", "namegrep-caller", Some(0.1), 20, 1),
            make_record("a", "codedb-impact", Some(0.9), 30, 1),
            make_record("z", "namegrep-caller", Some(0.3), 40, 1),
        ];
        let report = aggregate_impact(&records, 0);
        let ids_arms: Vec<(&str, &str)> = report
            .per_task
            .iter()
            .map(|r| (r.task_id.as_str(), r.arm.as_str()))
            .collect();
        assert_eq!(
            ids_arms,
            vec![
                ("a", "codedb-impact"),
                ("a", "namegrep-caller"),
                ("z", "codedb-impact"),
                ("z", "namegrep-caller"),
            ]
        );
    }

    // -----------------------------------------------------------------------
    // write_impact_json roundtrip
    // -----------------------------------------------------------------------

    #[test]
    fn write_impact_json_roundtrip() {
        let records = vec![
            make_record("t1", "codedb-impact", Some(0.8), 100, 2),
            make_record("t1", "namegrep-caller", Some(0.4), 150, 2),
        ];
        let report = aggregate_impact(&records, 99);

        let dir = tempfile::TempDir::new().expect("tempdir");
        write_impact_json(&report, dir.path()).expect("write_impact_json must succeed");

        // impact_report.json must exist and deserialize.
        let bytes =
            std::fs::read(dir.path().join("impact_report.json")).expect("impact_report.json");
        let decoded: ImpactReport =
            serde_json::from_slice(&bytes).expect("valid ImpactReport JSON");
        assert_eq!(decoded.per_task.len(), 2);
        assert_eq!(decoded.per_task[0].task_id, "t1");

        // impact_per_task.json must exist and deserialize.
        let pt_bytes =
            std::fs::read(dir.path().join("impact_per_task.json")).expect("impact_per_task.json");
        let per_task: Vec<PerImpactRecord> =
            serde_json::from_slice(&pt_bytes).expect("valid PerImpactRecord JSON array");
        assert_eq!(per_task.len(), 2);
    }

    // -----------------------------------------------------------------------
    // CI bounds
    // -----------------------------------------------------------------------

    #[test]
    fn ci_lo_le_mean_le_hi() {
        let records: Vec<PerImpactRecord> = (0..10)
            .map(|i| make_record(&format!("t{i}"), "arm", Some(i as f32 / 10.0), 0, 1))
            .collect();
        let report = aggregate_impact(&records, 42);
        let agg = &report.by_arm["arm"];
        let mean = agg.blast_recall_mean.expect("Some");
        let (lo, hi) = agg.blast_recall_ci.expect("CI present");
        assert!(lo <= mean, "lo ({lo}) <= mean ({mean})");
        assert!(mean <= hi, "mean ({mean}) <= hi ({hi})");
    }
}
