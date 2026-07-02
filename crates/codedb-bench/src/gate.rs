//! Phase 07 gate: frozen decision-rule evaluator and anti-gaming asserts.
//!
//! The gate evaluator applies a pre-registered [`GateConfig`] against a benchmark
//! [`Report`], producing a [`GateDecision`] with a clear [`Outcome`] and per-criterion
//! reason lines suitable for CI consumption.
//!
//! Anti-gaming relies on two frozen checks:
//!
//! - [`assert_split_honored`]: held-out and gate task sets must be disjoint and non-empty.
//! - [`assert_preregistration_immutable`]: the report must embed the BLAKE3 hash of the
//!   exact config it was run under; any post-hoc change to thresholds invalidates the hash.
//!
//! # Canonicalization
//!
//! [`config_hash`] passes `ranking_constants` through [`canonical_json`] before
//! hashing.  This guarantees key-sorted JSON for every nested object in
//! `ranking_constants` regardless of the insertion order used by the caller or
//! the `serde_json/preserve_order` feature flag.  Other fields are canonical
//! because:
//! - `serde_json` serializes structs in field-declaration order.
//! - [`std::collections::BTreeSet`] iterates (and serializes) in sorted order.
//! - The default `serde_json` map backend (`BTreeMap`) already emits object keys
//!   in alphabetical order when `preserve_order` is not enabled.

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use codedb_store::Hash;

use crate::replay::BenchError;
use crate::report::{BucketRow, Report};
use crate::types::SizeBucket;

// ---------------------------------------------------------------------------
// DecisionThresholds
// ---------------------------------------------------------------------------

/// Minimum performance lifts the `codedb` arm must achieve to pass the gate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DecisionThresholds {
    /// Minimum ratio `codedb_recall_10 / baseline_recall_10` required for a recall pass.
    /// Default: 1.30.
    pub recall_lift_min: f32,
    /// Maximum ratio `codedb_tokens / baseline_tokens` (cost ceiling).
    /// Default: 0.50.
    pub token_ratio_max: f32,
    /// Minimum fraction of Medium+Large tasks where a structural connection was surfaced.
    /// Default: 0.20.
    pub connection_frac_min: f32,
    /// Minimum fraction of Medium+Large codedb tasks whose served frontier must
    /// surface blast-radius the baseline missed (P1 kill-metric floor).
    /// Default: 0.20.
    pub frontier_surface_frac_min: f32,
}

impl Default for DecisionThresholds {
    fn default() -> Self {
        Self {
            recall_lift_min: 1.30,
            token_ratio_max: 0.50,
            connection_frac_min: 0.20,
            frontier_surface_frac_min: 0.20,
        }
    }
}

// ---------------------------------------------------------------------------
// GateConfig
// ---------------------------------------------------------------------------

/// Immutable gate configuration; must be registered (hashed) before the benchmark run.
///
/// The BLAKE3 hex hash of this struct is embedded in the [`Report`] via
/// [`Report::gate_config_hash`].  Any post-hoc change to thresholds or other fields
/// changes the hash, invalidating the report for formal gate purposes.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateConfig {
    /// Git SHA of the benchmark corpus repository at registration time.
    pub benchmark_repo_sha: String,
    /// Seed used to select tasks from the corpus.
    pub task_selection_seed: u64,
    /// Target number of tasks for this gate run.
    pub n_tasks_target: usize,
    /// Maximum tokens per task per arm.
    pub token_budget: u32,
    /// Tokenizer identifier (e.g. `"chars/4"`).
    pub tokenizer_id: String,
    /// Editor model identifier (e.g. `"mock"` or an LLM id).
    pub editor_model: String,
    /// Number of edit-stage seeds per (task, arm) pair.
    pub n_seeds: u32,
    /// Phase 05 ranking weights, gamma, and reserves actually used.
    /// Serialize with sorted keys for a stable hash (the default `serde_json`
    /// map backend is `BTreeMap`, ensuring alphabetical key order in JSON output).
    pub ranking_constants: serde_json::Value,
    /// Decision thresholds for the gate evaluation.
    pub thresholds: DecisionThresholds,
    /// Task IDs held out from training (must not overlap with [`GateConfig::gate_task_ids`]).
    pub held_out_task_ids: BTreeSet<String>,
    /// Task IDs used in this gate run (must not overlap with [`GateConfig::held_out_task_ids`]).
    pub gate_task_ids: BTreeSet<String>,
}

// ---------------------------------------------------------------------------
// canonical_json (private helper)
// ---------------------------------------------------------------------------

/// Recursively rebuild a [`serde_json::Value`] with object keys inserted in
/// sorted (lexicographic) order at every level.
///
/// This ensures a canonical representation independent of the map-insertion
/// order used by the caller *or* the `serde_json/preserve_order` feature flag.
/// Arrays are recursed into so that objects nested inside arrays are also
/// canonicalized.
fn canonical_json(v: &serde_json::Value) -> serde_json::Value {
    match v {
        serde_json::Value::Object(map) => {
            let mut sorted = serde_json::Map::new();
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            for k in keys {
                sorted.insert(k.clone(), canonical_json(&map[k]));
            }
            serde_json::Value::Object(sorted)
        }
        serde_json::Value::Array(arr) => {
            serde_json::Value::Array(arr.iter().map(canonical_json).collect())
        }
        other => other.clone(),
    }
}

// ---------------------------------------------------------------------------
// config_hash
// ---------------------------------------------------------------------------

/// Compute a canonical BLAKE3-256 hash of a [`GateConfig`].
///
/// Canonicality is guaranteed by:
/// - `serde_json` struct field order (declaration order, stable).
/// - [`BTreeSet`] sorted iteration.
/// - [`canonical_json`] applied to `ranking_constants` so that object-key
///   insertion order never affects the hash (guards against future use of the
///   `serde_json/preserve_order` feature).
///
/// The returned [`Hash`] is stable across process restarts for identical configs.
#[must_use]
pub fn config_hash(c: &GateConfig) -> Hash {
    // Canonicalize ranking_constants so key insertion order never affects the hash.
    let mut canonical = c.clone();
    canonical.ranking_constants = canonical_json(&c.ranking_constants);
    let bytes = serde_json::to_vec(&canonical).expect("GateConfig is always JSON-serializable");
    Hash::of(&bytes)
}

// ---------------------------------------------------------------------------
// Outcome / GateDecision
// ---------------------------------------------------------------------------

/// The verdict of a gate evaluation.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum Outcome {
    /// All criteria met with statistical separation.
    Pass,
    /// At least one criterion hard-failed.
    Fail,
    /// Results are directional but not yet statistically conclusive, or sample
    /// size is below target.
    Inconclusive,
}

/// The result of a gate evaluation, including per-criterion reasoning.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateDecision {
    /// The overall outcome.
    pub outcome: Outcome,
    /// Human-readable per-criterion verdict lines (always populated).
    pub reasons: Vec<String>,
}

// ---------------------------------------------------------------------------
// Anti-gaming asserts
// ---------------------------------------------------------------------------

/// Assert that `held_out_task_ids` and `gate_task_ids` are disjoint and non-empty.
///
/// # Errors
///
/// Returns [`BenchError::Gate`] if either set is empty or the sets overlap.
pub fn assert_split_honored(c: &GateConfig) -> Result<(), BenchError> {
    if c.held_out_task_ids.is_empty() {
        return Err(BenchError::Gate(
            "held_out_task_ids must be non-empty".to_owned(),
        ));
    }
    if c.gate_task_ids.is_empty() {
        return Err(BenchError::Gate(
            "gate_task_ids must be non-empty".to_owned(),
        ));
    }
    let overlap: BTreeSet<&String> = c.held_out_task_ids.intersection(&c.gate_task_ids).collect();
    if !overlap.is_empty() {
        let ids: Vec<&str> = overlap.iter().map(|s| s.as_str()).collect();
        return Err(BenchError::Gate(format!(
            "held_out_task_ids ∩ gate_task_ids is non-empty: {ids:?}"
        )));
    }
    Ok(())
}

/// Assert that the report's embedded gate config hash matches `config_hash(c)`,
/// and that every per-task task_id is a member of `c.gate_task_ids`.
///
/// # Errors
///
/// Returns [`BenchError::Gate`] if:
/// - `report.gate_config_hash` is `None` (report not produced under a registered config).
/// - The stored hash does not match `config_hash(c)` (thresholds were changed post-hoc).
/// - Any per-task task_id is not in `c.gate_task_ids` (out-of-set tasks).
pub fn assert_preregistration_immutable(c: &GateConfig, r: &Report) -> Result<(), BenchError> {
    let expected = config_hash(c).to_string();
    match &r.gate_config_hash {
        None => {
            return Err(BenchError::Gate(
                "report.gate_config_hash is None; \
                 report was not produced under a registered gate config"
                    .to_owned(),
            ));
        }
        Some(actual) if actual != &expected => {
            return Err(BenchError::Gate(format!(
                "gate config hash mismatch: report has {actual}, expected {expected}; \
                 thresholds or config fields may have been changed post-hoc"
            )));
        }
        Some(_) => {}
    }

    for rec in &r.per_task {
        if !c.gate_task_ids.contains(&rec.task_id) {
            return Err(BenchError::Gate(format!(
                "per_task record '{}' is not in gate_task_ids; \
                 report may contain out-of-set tasks",
                rec.task_id
            )));
        }
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Internal: medium+large weighted recall
// ---------------------------------------------------------------------------

/// Compute the weighted-average recall@10 over Medium and Large buckets for `arm`.
///
/// Weights are `n_tasks` per bucket.  Returns `0.0` if the arm is absent or has
/// no Medium/Large tasks.
fn medium_large_recall(report: &Report, arm: &str) -> f32 {
    let rows: &[BucketRow] = match report.by_bucket.get(arm) {
        Some(r) => r,
        None => return 0.0,
    };
    let mut total_n = 0usize;
    let mut weighted_sum = 0.0f64;
    for row in rows {
        if row.bucket == SizeBucket::Medium || row.bucket == SizeBucket::Large {
            let n = row.aggregate.n_tasks;
            weighted_sum += row.aggregate.recall_10_files_mean as f64 * n as f64;
            total_n += n;
        }
    }
    if total_n == 0 {
        0.0
    } else {
        (weighted_sum / total_n as f64) as f32
    }
}

// ---------------------------------------------------------------------------
// evaluate (frozen decision rule)
// ---------------------------------------------------------------------------

/// Apply the frozen Phase-07 gate decision rule to a benchmark report.
///
/// Reads `report.overall["codedb"]` vs `report.overall["baseline"]` for the
/// primary criteria, and `report.by_bucket` / `report.per_task` for the
/// medium+large hold and connection-surfacing checks.
///
/// The `reasons` field of the returned [`GateDecision`] is always fully
/// populated with concrete numbers for every criterion.
///
/// **Call [`assert_split_honored`] and [`assert_preregistration_immutable`] before
/// calling this function.**
///
/// # Decision precedence
///
/// 1. `!enough_n` → **Inconclusive** (low sample).
/// 2. All criteria pass → **Pass**.
/// 3. `recall_fail_hard || token_fail_hard || cheap_wrong` → **Fail**.
///    `cheap_wrong` fires when `token_pass && !correctness_pass`: a token win
///    bought by delivering worse-correct edits is a failed benchmark
///    ("faster wrong answers are failed benchmarks").
/// 4. Otherwise → **Inconclusive** (directional but in noise).
#[must_use]
pub fn evaluate(c: &GateConfig, r: &Report) -> GateDecision {
    let mut reasons: Vec<String> = Vec::new();

    let cd = match r.overall.get("codedb") {
        Some(a) => a,
        None => {
            reasons.push("FAIL: 'codedb' arm missing from report.overall".to_owned());
            return GateDecision {
                outcome: Outcome::Fail,
                reasons,
            };
        }
    };
    let bl = match r.overall.get("baseline") {
        Some(a) => a,
        None => {
            reasons.push("FAIL: 'baseline' arm missing from report.overall".to_owned());
            return GateDecision {
                outcome: Outcome::Fail,
                reasons,
            };
        }
    };

    // -----------------------------------------------------------------------
    // 1. Sufficient sample size
    // -----------------------------------------------------------------------
    let enough_n = cd.n_tasks >= c.n_tasks_target;
    reasons.push(format!(
        "{}: enough_n: cd.n_tasks={} >= n_tasks_target={} → {}",
        if enough_n { "PASS" } else { "INCONCLUSIVE" },
        cd.n_tasks,
        c.n_tasks_target,
        if enough_n {
            "sufficient"
        } else {
            "insufficient — short-circuit to Inconclusive"
        }
    ));
    if !enough_n {
        return GateDecision {
            outcome: Outcome::Inconclusive,
            reasons,
        };
    }

    // -----------------------------------------------------------------------
    // 2. Recall lift
    // -----------------------------------------------------------------------
    let recall_ratio = if bl.recall_10_files_mean < f32::EPSILON {
        f32::INFINITY
    } else {
        cd.recall_10_files_mean / bl.recall_10_files_mean
    };
    let recall_pass = recall_ratio >= c.thresholds.recall_lift_min
        && cd.recall_10_files_ci.0 > bl.recall_10_files_mean;
    let recall_fail_hard = recall_ratio < 1.0 || cd.recall_10_files_ci.1 < bl.recall_10_files_mean;

    reasons.push(format!(
        "{}: recall: ratio={:.4} (cd={:.4}/bl={:.4}), ci=({:.4},{:.4}), \
         lift_min={:.2} → recall_pass={recall_pass}, recall_fail_hard={recall_fail_hard}",
        if recall_pass {
            "PASS"
        } else if recall_fail_hard {
            "FAIL"
        } else {
            "INCONCLUSIVE"
        },
        recall_ratio,
        cd.recall_10_files_mean,
        bl.recall_10_files_mean,
        cd.recall_10_files_ci.0,
        cd.recall_10_files_ci.1,
        c.thresholds.recall_lift_min,
    ));

    // -----------------------------------------------------------------------
    // 3. Token efficiency
    // -----------------------------------------------------------------------
    let (token_pass, token_fail_hard) = match (cd.median_tokens_to_edit, bl.median_tokens_to_edit) {
        (Some(cd_med), Some(bl_med)) => {
            let pass_by_median = cd_med <= c.thresholds.token_ratio_max * bl_med;
            let pass_by_rate_mean = cd.pass_rate >= bl.pass_rate
                && cd.mean_total_tokens <= c.thresholds.token_ratio_max * bl.mean_total_tokens;
            let tok_pass = pass_by_median || pass_by_rate_mean;
            // Hard fail: codedb is more expensive on every measured axis.
            let tok_fail_hard = cd_med > bl_med && cd.mean_total_tokens > bl.mean_total_tokens;
            (tok_pass, tok_fail_hard)
        }
        _ => {
            // At least one median unavailable — fall back to pass-rate+mean check.
            let pass_by_rate_mean = cd.pass_rate >= bl.pass_rate
                && cd.mean_total_tokens <= c.thresholds.token_ratio_max * bl.mean_total_tokens;
            (pass_by_rate_mean, false)
        }
    };

    reasons.push(format!(
        "{}: tokens: cd_med={:?}, bl_med={:?}, cd_mean={:.1}, bl_mean={:.1}, \
         ratio_max={:.2} → token_pass={token_pass}, token_fail_hard={token_fail_hard}",
        if token_pass {
            "PASS"
        } else if token_fail_hard {
            "FAIL"
        } else {
            "INCONCLUSIVE"
        },
        cd.median_tokens_to_edit,
        bl.median_tokens_to_edit,
        cd.mean_total_tokens,
        bl.mean_total_tokens,
        c.thresholds.token_ratio_max,
    ));

    // -----------------------------------------------------------------------
    // 4. Connection surfacing (Medium + Large tasks only)
    // -----------------------------------------------------------------------
    // Numerator: codedb per-task records in M/L that surfaced a connection.
    let connection_surfaced_count = r
        .per_task
        .iter()
        .filter(|rec| {
            rec.arm == "codedb"
                && (rec.bucket == SizeBucket::Medium || rec.bucket == SizeBucket::Large)
                && rec.connection_surfaced
        })
        .count();

    // Denominator: distinct task_ids in M/L (any arm).
    let distinct_ml_task_ids: BTreeSet<&str> = r
        .per_task
        .iter()
        .filter(|rec| rec.bucket == SizeBucket::Medium || rec.bucket == SizeBucket::Large)
        .map(|rec| rec.task_id.as_str())
        .collect();
    let distinct_ml_count = distinct_ml_task_ids.len();

    let connection_frac = if distinct_ml_count == 0 {
        0.0_f32
    } else {
        connection_surfaced_count as f32 / distinct_ml_count as f32
    };
    let connection_pass = connection_frac >= c.thresholds.connection_frac_min;

    reasons.push(format!(
        "{}: connection_frac={:.4} ({connection_surfaced_count}/{distinct_ml_count} \
         distinct M+L tasks), min={:.2}",
        if connection_pass { "PASS" } else { "FAIL" },
        connection_frac,
        c.thresholds.connection_frac_min,
    ));

    // -----------------------------------------------------------------------
    // 5. Correctness (pass_rate must not regress)
    // -----------------------------------------------------------------------
    let correctness_pass = cd.pass_rate + 1e-6 >= bl.pass_rate;
    reasons.push(format!(
        "{}: correctness: cd.pass_rate={:.4} vs bl.pass_rate={:.4}",
        if correctness_pass { "PASS" } else { "FAIL" },
        cd.pass_rate,
        bl.pass_rate,
    ));

    // "Faster wrong answers are failed benchmarks."
    // A token win bought by worse correctness is a hard fail: the benchmark
    // must not reward codedb for being cheaper if it causes more test failures.
    let cheap_wrong = token_pass && !correctness_pass;
    reasons.push(format!(
        "{}: cheap_wrong (faster wrong answers are failed benchmarks): \
         token_pass={token_pass}, correctness_pass={correctness_pass} \
         → cheap_wrong={cheap_wrong}",
        if cheap_wrong { "FAIL" } else { "PASS" },
    ));

    // -----------------------------------------------------------------------
    // 6. Medium+Large recall hold (codedb ≥ baseline on heavier tasks)
    // -----------------------------------------------------------------------
    let cd_ml_recall = medium_large_recall(r, "codedb");
    let bl_ml_recall = medium_large_recall(r, "baseline");
    let medium_large_hold = cd_ml_recall >= bl_ml_recall;
    reasons.push(format!(
        "{}: medium+large recall hold: cd={:.4} vs bl={:.4}",
        if medium_large_hold { "PASS" } else { "FAIL" },
        cd_ml_recall,
        bl_ml_recall,
    ));

    // -----------------------------------------------------------------------
    // 4b. Frontier blast-coverage (Medium + Large codedb tasks only)
    // -----------------------------------------------------------------------
    let frontier_surfaced_count = r
        .per_task
        .iter()
        .filter(|rec| {
            rec.arm == "codedb"
                && (rec.bucket == SizeBucket::Medium || rec.bucket == SizeBucket::Large)
                && rec.frontier_surfaced
        })
        .count();
    // Same denominator as connection_frac: distinct M+L task_ids across ANY arm.
    let frontier_ml_task_ids: BTreeSet<&str> = r
        .per_task
        .iter()
        .filter(|rec| rec.bucket == SizeBucket::Medium || rec.bucket == SizeBucket::Large)
        .map(|rec| rec.task_id.as_str())
        .collect();
    let frontier_ml_count = frontier_ml_task_ids.len();
    let frontier_frac = if frontier_ml_count == 0 {
        0.0_f32
    } else {
        frontier_surfaced_count as f32 / frontier_ml_count as f32
    };
    let frontier_pass = frontier_frac >= c.thresholds.frontier_surface_frac_min;

    reasons.push(format!(
        "{}: frontier_frac={:.4} ({frontier_surfaced_count}/{frontier_ml_count} \
         distinct M+L tasks), min={:.2}",
        if frontier_pass { "PASS" } else { "FAIL" },
        frontier_frac,
        c.thresholds.frontier_surface_frac_min,
    ));

    // -----------------------------------------------------------------------
    // Decision precedence
    // -----------------------------------------------------------------------
    let outcome = if recall_pass
        && token_pass
        && connection_pass
        && frontier_pass
        && correctness_pass
        && medium_large_hold
    {
        Outcome::Pass
    } else if recall_fail_hard || token_fail_hard || cheap_wrong {
        Outcome::Fail
    } else {
        Outcome::Inconclusive
    };

    GateDecision { outcome, reasons }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::collections::BTreeMap;

    use super::*;
    use crate::report::{ArmAggregate, BucketRow, PerTaskRecord, Report};
    use crate::types::{SizeBucket, TaskClass};

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    fn make_agg(
        arm: &str,
        recall_10: f32,
        ci: (f32, f32),
        mean_tokens: f32,
        median_tokens: Option<f32>,
        pass_rate: f32,
        n_tasks: usize,
    ) -> ArmAggregate {
        ArmAggregate {
            arm: arm.to_owned(),
            recall_10_files_mean: recall_10,
            recall_10_files_ci: ci,
            recall_k_files_mean: recall_10,
            mean_total_tokens: mean_tokens,
            median_tokens_to_edit: median_tokens,
            pass_rate,
            tokens_on_failures_mean: None,
            connection_surfacing_count: 0,
            frontier_surfacing_count: 0,
            n_tasks,
        }
    }

    fn make_bucket_row(bucket: SizeBucket, arm: &str, recall_10: f32, n: usize) -> BucketRow {
        BucketRow {
            bucket,
            aggregate: make_agg(
                arm,
                recall_10,
                (recall_10 * 0.9, recall_10 * 1.1),
                500.0,
                None,
                0.8,
                n,
            ),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_per_task(
        task_id: &str,
        arm: &str,
        bucket: SizeBucket,
        connection: bool,
        frontier: bool,
    ) -> PerTaskRecord {
        PerTaskRecord {
            task_id: task_id.to_owned(),
            bucket,
            class: TaskClass::Clear,
            arm: arm.to_owned(),
            total_tokens: 500,
            recall_k_files: Some(0.8),
            recall_5_files: None,
            recall_10_files: Some(0.8),
            recall_20_files: None,
            recall_k_symbols: None,
            passed: true,
            timed_out: false,
            connection_surfaced: connection,
            frontier_surfaced: frontier,
        }
    }

    fn base_config() -> GateConfig {
        GateConfig {
            benchmark_repo_sha: "abc123".to_owned(),
            task_selection_seed: 42,
            n_tasks_target: 10,
            token_budget: 4000,
            tokenizer_id: "chars/4".to_owned(),
            editor_model: "mock".to_owned(),
            n_seeds: 1,
            ranking_constants: serde_json::Value::Null,
            thresholds: DecisionThresholds::default(),
            held_out_task_ids: BTreeSet::from(["hold-1".to_owned(), "hold-2".to_owned()]),
            gate_task_ids: BTreeSet::from([
                "m1".to_owned(),
                "m2".to_owned(),
                "l1".to_owned(),
                "l2".to_owned(),
                "s1".to_owned(),
            ]),
        }
    }

    /// Build a Report that should PASS when evaluated against `base_config`.
    fn passing_report(n_tasks: usize) -> Report {
        // cd: recall=0.9, ci=(0.7,1.0), median=400, mean=400, pass_rate=0.8
        // bl: recall=0.6, ci=(0.5,0.7), median=1000, mean=800, pass_rate=0.7
        // recall_ratio = 1.5 >= 1.30; ci.0=0.7 > bl_mean=0.6 → recall_pass
        // token: 400 <= 0.50*1000=500 → token_pass
        // connection: 2 out of 4 distinct M+L tasks (0.5 >= 0.20) → connection_pass
        // correctness: 0.8 >= 0.7 → pass
        // M+L hold: cd_ml=0.865 >= bl_ml=0.525 → hold
        let mut overall = BTreeMap::new();
        overall.insert(
            "codedb".to_owned(),
            make_agg("codedb", 0.9, (0.7, 1.0), 400.0, Some(400.0), 0.8, n_tasks),
        );
        overall.insert(
            "baseline".to_owned(),
            make_agg(
                "baseline",
                0.6,
                (0.5, 0.7),
                800.0,
                Some(1000.0),
                0.7,
                n_tasks,
            ),
        );

        let mut by_bucket = BTreeMap::new();
        by_bucket.insert(
            "codedb".to_owned(),
            vec![
                make_bucket_row(SizeBucket::Small, "codedb", 0.92, 2),
                make_bucket_row(SizeBucket::Medium, "codedb", 0.85, 2),
                make_bucket_row(SizeBucket::Large, "codedb", 0.88, 2),
            ],
        );
        by_bucket.insert(
            "baseline".to_owned(),
            vec![
                make_bucket_row(SizeBucket::Small, "baseline", 0.65, 2),
                make_bucket_row(SizeBucket::Medium, "baseline", 0.55, 2),
                make_bucket_row(SizeBucket::Large, "baseline", 0.50, 2),
            ],
        );

        // per_task: 4 M+L tasks (2 codedb connected+frontier, 2 not) → both
        // connection_frac and frontier_frac = 2/4 = 0.5.
        let per_task = vec![
            make_per_task("m1", "codedb", SizeBucket::Medium, true, true),
            make_per_task("m2", "codedb", SizeBucket::Medium, false, false),
            make_per_task("m1", "baseline", SizeBucket::Medium, false, false),
            make_per_task("m2", "baseline", SizeBucket::Medium, false, false),
            make_per_task("l1", "codedb", SizeBucket::Large, true, true),
            make_per_task("l2", "codedb", SizeBucket::Large, false, false),
            make_per_task("l1", "baseline", SizeBucket::Large, false, false),
            make_per_task("l2", "baseline", SizeBucket::Large, false, false),
            make_per_task("s1", "codedb", SizeBucket::Small, false, false),
            make_per_task("s1", "baseline", SizeBucket::Small, false, false),
        ];

        Report {
            tokenizer_id: "chars/4".to_owned(),
            by_bucket,
            overall,
            per_task,
            gate_config_hash: None,
        }
    }

    // -----------------------------------------------------------------------
    // PASS
    // -----------------------------------------------------------------------

    #[test]
    fn evaluate_pass() {
        let config = base_config();
        let report = passing_report(10);
        let decision = evaluate(&config, &report);
        assert_eq!(
            decision.outcome,
            Outcome::Pass,
            "should PASS; reasons: {:?}",
            decision.reasons
        );
        // All criteria should be present in reasons.
        let combined = decision.reasons.join("\n");
        assert!(combined.contains("enough_n"));
        assert!(combined.contains("recall"));
        assert!(combined.contains("token"));
        assert!(combined.contains("connection_frac"));
        assert!(combined.contains("correctness"));
        assert!(combined.contains("medium+large recall hold"));
    }

    // -----------------------------------------------------------------------
    // recall hard-FAIL: ratio ok but ci.1 < bl_mean → hard fail
    // -----------------------------------------------------------------------

    #[test]
    fn evaluate_recall_hard_fail() {
        // cd recall=0.65, bl=0.60 → ratio=1.083 (< 1.30, not enough for pass)
        // ci=(0.50, 0.58) → ci.1=0.58 < bl_mean=0.60 → recall_fail_hard=true
        let mut overall = BTreeMap::new();
        overall.insert(
            "codedb".to_owned(),
            make_agg("codedb", 0.65, (0.50, 0.58), 400.0, Some(400.0), 0.8, 10),
        );
        overall.insert(
            "baseline".to_owned(),
            make_agg("baseline", 0.60, (0.50, 0.70), 800.0, Some(1000.0), 0.7, 10),
        );

        let report = Report {
            tokenizer_id: "chars/4".to_owned(),
            by_bucket: BTreeMap::new(),
            overall,
            per_task: vec![],
            gate_config_hash: None,
        };

        let config = base_config();
        let decision = evaluate(&config, &report);
        assert_eq!(
            decision.outcome,
            Outcome::Fail,
            "ci.1 < bl_mean must be a hard fail; reasons: {:?}",
            decision.reasons
        );
        let combined = decision.reasons.join("\n");
        assert!(combined.contains("recall_fail_hard=true"));
    }

    // -----------------------------------------------------------------------
    // token hard-FAIL: cd more expensive everywhere
    // -----------------------------------------------------------------------

    #[test]
    fn evaluate_token_hard_fail() {
        // recall ok (ratio=1.35, ci separated) but cd_med=1200>bl_med=1000 AND cd_mean>bl_mean
        let mut overall = BTreeMap::new();
        overall.insert(
            "codedb".to_owned(),
            make_agg("codedb", 0.81, (0.65, 0.95), 1500.0, Some(1200.0), 0.8, 10),
        );
        overall.insert(
            "baseline".to_owned(),
            make_agg(
                "baseline",
                0.60,
                (0.50, 0.70),
                1000.0,
                Some(1000.0),
                0.7,
                10,
            ),
        );

        let report = Report {
            tokenizer_id: "chars/4".to_owned(),
            by_bucket: BTreeMap::new(),
            overall,
            per_task: vec![],
            gate_config_hash: None,
        };

        let config = base_config();
        let decision = evaluate(&config, &report);
        assert_eq!(
            decision.outcome,
            Outcome::Fail,
            "cd more expensive everywhere must be a hard fail; reasons: {:?}",
            decision.reasons
        );
        let combined = decision.reasons.join("\n");
        assert!(combined.contains("token_fail_hard=true"));
    }

    // -----------------------------------------------------------------------
    // CI-straddle INCONCLUSIVE: ratio passes but ci.0 not separated
    // -----------------------------------------------------------------------

    #[test]
    fn evaluate_ci_straddle_inconclusive() {
        // recall_ratio=0.81/0.60=1.35 >= 1.30 → condition 1 met
        // ci.0=0.55 <= bl_mean=0.60 → recall_pass=false
        // ci.1=0.90 > bl_mean=0.60 → recall_fail_hard=false
        // No other hard fails → Inconclusive
        let mut overall = BTreeMap::new();
        overall.insert(
            "codedb".to_owned(),
            make_agg("codedb", 0.81, (0.55, 0.90), 400.0, Some(400.0), 0.8, 10),
        );
        overall.insert(
            "baseline".to_owned(),
            make_agg("baseline", 0.60, (0.50, 0.70), 800.0, Some(1000.0), 0.7, 10),
        );

        let report = Report {
            tokenizer_id: "chars/4".to_owned(),
            by_bucket: BTreeMap::new(),
            overall,
            per_task: vec![],
            gate_config_hash: None,
        };

        let config = base_config();
        let decision = evaluate(&config, &report);
        assert_eq!(
            decision.outcome,
            Outcome::Inconclusive,
            "CI straddles bl_mean without hard fail → Inconclusive; reasons: {:?}",
            decision.reasons
        );
        let combined = decision.reasons.join("\n");
        assert!(combined.contains("recall_pass=false"));
        assert!(combined.contains("recall_fail_hard=false"));
    }

    // -----------------------------------------------------------------------
    // Token miss INCONCLUSIVE (not hard fail either direction)
    // -----------------------------------------------------------------------

    #[test]
    fn evaluate_token_miss_inconclusive() {
        // recall: ratio=1.15 (< 1.30, not pass); ci=(0.55,0.80), bl_mean=0.60
        //   → recall_pass=false, recall_fail_hard=false (ratio>=1.0, ci.1>bl_mean)
        // token: cd_med=900 > 0.50*1000=500 (not pass); cd_med=900 < bl_med=1000 → not hard fail
        let mut overall = BTreeMap::new();
        overall.insert(
            "codedb".to_owned(),
            make_agg("codedb", 0.69, (0.55, 0.80), 950.0, Some(900.0), 0.8, 10),
        );
        overall.insert(
            "baseline".to_owned(),
            make_agg("baseline", 0.60, (0.50, 0.70), 800.0, Some(1000.0), 0.7, 10),
        );

        let report = Report {
            tokenizer_id: "chars/4".to_owned(),
            by_bucket: BTreeMap::new(),
            overall,
            per_task: vec![],
            gate_config_hash: None,
        };

        let config = base_config();
        let decision = evaluate(&config, &report);
        assert_eq!(
            decision.outcome,
            Outcome::Inconclusive,
            "directional but no hard fail → Inconclusive; reasons: {:?}",
            decision.reasons
        );
        let combined = decision.reasons.join("\n");
        assert!(combined.contains("token_fail_hard=false"));
        assert!(combined.contains("token_pass=false"));
    }

    // -----------------------------------------------------------------------
    // Low-n INCONCLUSIVE: otherwise-PASS table but n_tasks < target
    // -----------------------------------------------------------------------

    #[test]
    fn evaluate_low_n_inconclusive() {
        // passing_report(5) has cd.n_tasks=5 < n_tasks_target=10 → Inconclusive
        let config = base_config();
        let report = passing_report(5);
        let decision = evaluate(&config, &report);
        assert_eq!(
            decision.outcome,
            Outcome::Inconclusive,
            "insufficient sample size → Inconclusive; reasons: {:?}",
            decision.reasons
        );
        let combined = decision.reasons.join("\n");
        assert!(combined.contains("insufficient"));
    }

    // -----------------------------------------------------------------------
    // assert_preregistration_immutable: hash mismatch → Err
    // -----------------------------------------------------------------------

    #[test]
    fn immutability_hash_mismatch_returns_err() {
        let config = base_config();
        let correct_hash = config_hash(&config).to_string();
        assert_eq!(correct_hash.len(), 64, "hash must be 64-char hex");

        // A report with a wrong hash.
        let report = Report {
            tokenizer_id: "chars/4".to_owned(),
            by_bucket: BTreeMap::new(),
            overall: BTreeMap::new(),
            per_task: vec![],
            gate_config_hash: Some("0".repeat(64)),
        };

        let err = assert_preregistration_immutable(&config, &report)
            .expect_err("hash mismatch must return Err");
        let msg = err.to_string();
        assert!(
            msg.contains("hash mismatch") || msg.contains("gate error"),
            "error message should mention hash mismatch; got: {msg}"
        );
    }

    #[test]
    fn immutability_none_hash_returns_err() {
        let config = base_config();
        let report = Report {
            tokenizer_id: "chars/4".to_owned(),
            by_bucket: BTreeMap::new(),
            overall: BTreeMap::new(),
            per_task: vec![],
            gate_config_hash: None,
        };
        assert!(assert_preregistration_immutable(&config, &report).is_err());
    }

    #[test]
    fn immutability_out_of_set_task_returns_err() {
        let config = base_config();
        let correct_hash = config_hash(&config).to_string();

        // per_task contains a task_id not in gate_task_ids.
        let report = Report {
            tokenizer_id: "chars/4".to_owned(),
            by_bucket: BTreeMap::new(),
            overall: BTreeMap::new(),
            per_task: vec![make_per_task(
                "UNKNOWN-TASK",
                "codedb",
                SizeBucket::Small,
                false,
                false,
            )],
            gate_config_hash: Some(correct_hash),
        };

        let err = assert_preregistration_immutable(&config, &report)
            .expect_err("out-of-set task must return Err");
        assert!(err.to_string().contains("UNKNOWN-TASK"));
    }

    #[test]
    fn immutability_passes_when_correct() {
        let config = base_config();
        let correct_hash = config_hash(&config).to_string();

        // per_task only contains task_ids in gate_task_ids.
        let report = Report {
            tokenizer_id: "chars/4".to_owned(),
            by_bucket: BTreeMap::new(),
            overall: BTreeMap::new(),
            per_task: vec![make_per_task(
                "m1",
                "codedb",
                SizeBucket::Medium,
                false,
                false,
            )],
            gate_config_hash: Some(correct_hash),
        };

        assert!(assert_preregistration_immutable(&config, &report).is_ok());
    }

    // -----------------------------------------------------------------------
    // assert_split_honored: overlap → Err
    // -----------------------------------------------------------------------

    #[test]
    fn split_overlap_returns_err() {
        let mut config = base_config();
        // Inject an overlapping task_id.
        config.gate_task_ids.insert("hold-1".to_owned());

        let err = assert_split_honored(&config).expect_err("overlap must return Err");
        let msg = err.to_string();
        assert!(
            msg.contains("hold-1") || msg.contains("non-empty"),
            "error should name the overlapping id; got: {msg}"
        );
    }

    #[test]
    fn split_empty_held_out_returns_err() {
        let mut config = base_config();
        config.held_out_task_ids.clear();
        assert!(assert_split_honored(&config).is_err());
    }

    #[test]
    fn split_empty_gate_returns_err() {
        let mut config = base_config();
        config.gate_task_ids.clear();
        assert!(assert_split_honored(&config).is_err());
    }

    #[test]
    fn split_disjoint_passes() {
        let config = base_config();
        assert!(assert_split_honored(&config).is_ok());
    }

    // -----------------------------------------------------------------------
    // config_hash: stable + sensitive
    // -----------------------------------------------------------------------

    // -----------------------------------------------------------------------
    // config_hash: canonical_json independence (I3)
    // -----------------------------------------------------------------------

    /// Two GateConfigs with identical ranking_constants key-value pairs but
    /// built with different insertion orders must hash to the same value.
    ///
    /// This guards against the `serde_json/preserve_order` feature: without
    /// `canonical_json`, enabling that feature would change key emission order
    /// and break the hash invariant.
    #[test]
    fn config_hash_equal_for_reordered_ranking_constants() {
        let sorted_keys = serde_json::json!({
            "alpha": 1.0,
            "beta":  2.0,
            "gamma": 3.0,
        });

        // Build a map with reverse-insertion order.  With `preserve_order` ON
        // this would serialize as {"gamma":…,"beta":…,"alpha":…}; with it OFF
        // BTreeMap already sorts, but canonical_json guarantees the hash either way.
        let reverse_order = {
            let mut m = serde_json::Map::new();
            m.insert("gamma".to_owned(), serde_json::json!(3.0));
            m.insert("beta".to_owned(), serde_json::json!(2.0));
            m.insert("alpha".to_owned(), serde_json::json!(1.0));
            serde_json::Value::Object(m)
        };

        let mut cfg_sorted = base_config();
        cfg_sorted.ranking_constants = sorted_keys;

        let mut cfg_reversed = base_config();
        cfg_reversed.ranking_constants = reverse_order;

        assert_eq!(
            config_hash(&cfg_sorted).to_string(),
            config_hash(&cfg_reversed).to_string(),
            "config_hash must be equal for configs with same key-values but different insertion order"
        );
    }

    #[test]
    fn config_hash_different_for_changed_ranking_value() {
        let mut cfg_a = base_config();
        cfg_a.ranking_constants = serde_json::json!({ "alpha": 1.0 });

        let mut cfg_b = base_config();
        cfg_b.ranking_constants = serde_json::json!({ "alpha": 2.0 });

        assert_ne!(
            config_hash(&cfg_a).to_string(),
            config_hash(&cfg_b).to_string(),
            "config_hash must differ when ranking_constants values change"
        );
    }

    // -----------------------------------------------------------------------
    // evaluate: cheap_wrong → Fail (M5)
    // -----------------------------------------------------------------------

    /// A token win paired with worse correctness (pass_rate regression) must be
    /// a hard Fail, not Inconclusive.  "Faster wrong answers are failed benchmarks."
    #[test]
    fn evaluate_cheap_wrong_is_fail() {
        // cd: recall great, tokens great (200 < 0.50 * 1000), but pass_rate WORSE.
        // → token_pass=true, correctness_pass=false → cheap_wrong=true → Fail.
        let mut overall = BTreeMap::new();
        overall.insert(
            "codedb".to_owned(),
            make_agg("codedb", 0.9, (0.7, 1.0), 200.0, Some(200.0), 0.5, 10),
        );
        overall.insert(
            "baseline".to_owned(),
            make_agg("baseline", 0.6, (0.5, 0.7), 800.0, Some(1000.0), 0.8, 10),
        );

        let report = Report {
            tokenizer_id: "chars/4".to_owned(),
            by_bucket: BTreeMap::new(),
            overall,
            per_task: vec![],
            gate_config_hash: None,
        };

        let config = base_config();
        let decision = evaluate(&config, &report);
        assert_eq!(
            decision.outcome,
            Outcome::Fail,
            "token win with worse correctness must be Fail (cheap_wrong); reasons: {:?}",
            decision.reasons
        );
        let combined = decision.reasons.join("\n");
        assert!(
            combined.contains("cheap_wrong=true"),
            "reasons must mention cheap_wrong=true; got:\n{combined}"
        );
    }

    #[test]
    fn config_hash_is_stable() {
        let config = base_config();
        let h1 = config_hash(&config).to_string();
        let h2 = config_hash(&config).to_string();
        assert_eq!(h1, h2, "config_hash must be identical across two calls");
        assert_eq!(h1.len(), 64, "hash must be 64-char hex");
    }

    #[test]
    fn config_hash_changes_on_threshold_change() {
        let config = base_config();
        let h_before = config_hash(&config).to_string();

        let mut modified = config;
        modified.thresholds.recall_lift_min = 1.50; // was 1.30

        let h_after = config_hash(&modified).to_string();
        assert_ne!(
            h_before, h_after,
            "changing a threshold must change the config hash"
        );
    }

    #[test]
    fn config_hash_changes_on_seed_change() {
        let config = base_config();
        let h_before = config_hash(&config).to_string();

        let mut modified = config;
        modified.task_selection_seed = 999;

        let h_after = config_hash(&modified).to_string();
        assert_ne!(h_before, h_after, "changing the seed must change the hash");
    }

    #[test]
    fn config_hash_changes_on_frontier_threshold_change() {
        let config = base_config();
        let h_before = config_hash(&config).to_string();

        let mut modified = config;
        modified.thresholds.frontier_surface_frac_min = 0.50; // was 0.20

        let h_after = config_hash(&modified).to_string();
        assert_ne!(
            h_before, h_after,
            "changing the frontier threshold must change the config hash"
        );
    }

    #[test]
    fn frontier_frac_below_threshold_is_not_pass() {
        // Start from the all-criteria-pass fixture, then zero out every frontier
        // surfacing → frontier_frac = 0 < 0.20 → must NOT Pass.
        let config = base_config();
        let mut report = passing_report(10);
        for rec in &mut report.per_task {
            rec.frontier_surfaced = false;
        }
        let decision = evaluate(&config, &report);
        assert_ne!(
            decision.outcome,
            Outcome::Pass,
            "zero frontier coverage cannot Pass; reasons: {:?}",
            decision.reasons
        );
    }
}
