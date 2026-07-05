//! Pre-registered, hash-pinned P6 served-vs-cold gate (P6).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use codedb_store::Hash;

use crate::longitudinal::LongitudinalReport;
use crate::replay::BenchError;

/// Pre-registered P6 thresholds (served-vs-cold cost/safety + longitudinal).
///
/// All fields are finite by construction; non-finite floats would make the
/// config non-JSON-serializable and break [`p6_config_hash`].
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct P6Thresholds {
    /// Max admissible mean served-token slope (must be `<=`; `0.0` ⇒ non-increasing).
    pub served_token_slope_max: f32,
    /// Min admissible mean served-recall slope (must be `>=`; `0.0` ⇒ non-decreasing).
    pub served_recall_slope_min: f32,
    /// Min mean served-vs-cold divergence — beliefs must actually change the serve.
    pub divergence_min: f32,
    /// Max silent-regression fraction (model-gated safety ceiling).
    pub silent_regression_max: f32,
    /// Minimum admissible windows (else Inconclusive).
    pub min_windows: usize,
    /// Minimum positions per window to count as admissible.
    pub min_window_len: usize,
}

impl Default for P6Thresholds {
    fn default() -> Self {
        Self {
            served_token_slope_max: 0.0,
            served_recall_slope_min: 0.0,
            divergence_min: 0.05,
            silent_regression_max: 0.02,
            min_windows: 3,
            min_window_len: 3,
        }
    }
}

/// Immutable P6 gate configuration; hashed before the run (admissibility).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct P6GateConfig {
    /// Benchmark repo SHA at registration time.
    pub benchmark_repo_sha: String,
    /// Window-selection seed (recorded for provenance).
    pub window_selection_seed: u64,
    /// Token budget per arm per position.
    pub token_budget: u32,
    /// Tokenizer id (`"chars/4"`).
    pub tokenizer_id: String,
    /// Editor model id (`"mock"` ⇒ safety verdict is model-gated).
    pub editor_model: String,
    /// Decision thresholds.
    pub thresholds: P6Thresholds,
    /// Windows held out from the gate (must be disjoint from `gate_window_ids`).
    pub held_out_window_ids: BTreeSet<String>,
    /// Windows evaluated by the gate.
    pub gate_window_ids: BTreeSet<String>,
}

/// Canonical BLAKE3-256 of a [`P6GateConfig`].
///
/// All fields are plain scalars/strings/`BTreeSet` (sorted) and structs serialize
/// in declaration order, so `serde_json::to_vec` is already canonical — no
/// `ranking_constants`/`canonical_json` step is needed (cf. `gate::config_hash`,
/// which uses the same `.expect` on an always-serializable config).
#[must_use]
pub fn p6_config_hash(c: &P6GateConfig) -> Hash {
    let bytes = serde_json::to_vec(c).expect("P6GateConfig is always JSON-serializable");
    Hash::of(&bytes)
}

/// Assert `held_out_window_ids` and `gate_window_ids` are non-empty + disjoint.
///
/// # Errors
/// [`BenchError::Gate`] on empty or overlapping sets.
pub fn assert_p6_split_honored(c: &P6GateConfig) -> Result<(), BenchError> {
    if c.held_out_window_ids.is_empty() {
        return Err(BenchError::Gate(
            "held_out_window_ids must be non-empty".into(),
        ));
    }
    if c.gate_window_ids.is_empty() {
        return Err(BenchError::Gate("gate_window_ids must be non-empty".into()));
    }
    let overlap: BTreeSet<&String> = c
        .held_out_window_ids
        .intersection(&c.gate_window_ids)
        .collect();
    if !overlap.is_empty() {
        return Err(BenchError::Gate(format!(
            "held_out_window_ids ∩ gate_window_ids is non-empty: {overlap:?}"
        )));
    }
    Ok(())
}

/// Assert the report embeds the exact config hash and every window is in-set.
///
/// # Errors
/// [`BenchError::Gate`] when the hash is `None`/mismatched or any window id
/// (in `windows` or `per_task`) is not in `gate_window_ids`.
pub fn assert_p6_preregistration_immutable(
    c: &P6GateConfig,
    r: &LongitudinalReport,
) -> Result<(), BenchError> {
    let expected = p6_config_hash(c).to_string();
    match &r.gate_config_hash {
        None => return Err(BenchError::Gate(
            "longitudinal report gate_config_hash is None; not produced under a registered config"
                .into(),
        )),
        Some(actual) if actual != &expected => {
            return Err(BenchError::Gate(format!(
                "P6 gate config hash mismatch: report has {actual}, expected {expected}"
            )));
        }
        Some(_) => {}
    }
    for wid in r.windows.keys() {
        if !c.gate_window_ids.contains(wid) {
            return Err(BenchError::Gate(format!(
                "window '{wid}' is not in gate_window_ids"
            )));
        }
    }
    for rec in &r.per_task {
        if !c.gate_window_ids.contains(&rec.window_id) {
            return Err(BenchError::Gate(format!(
                "per_task window '{}' is not in gate_window_ids",
                rec.window_id
            )));
        }
    }
    Ok(())
}

/// The P6 gate verdict.
#[derive(Debug, Clone, PartialEq)]
pub enum P6Verdict {
    /// Deterministic + safety criteria all held.
    Pass,
    /// A criterion hard-failed (reason attached).
    Fail(String),
    /// Too few admissible windows (reason attached).
    Inconclusive(String),
    /// Deterministic served-vs-cold criteria held; safety awaits a real editor.
    PendingModel(String),
}

/// Apply the frozen P6 decision rule to a longitudinal report.
///
/// **Call [`assert_p6_split_honored`] + [`assert_p6_preregistration_immutable`]
/// first.** Precedence mirrors the v1 gate + the v3 `PendingB`:
/// 1. `< min_windows` admissible windows → **Inconclusive**.
/// 2. deterministic fail (no token-compounding / no recall-growth / beliefs
///    don't bite) → **Fail**.
/// 3. deterministic OK under `editor_model == "mock"` → **PendingModel**.
/// 4. deterministic OK + safety OK → **Pass**; else safety fail → **Fail**.
#[must_use]
pub fn evaluate_p6(c: &P6GateConfig, r: &LongitudinalReport) -> P6Verdict {
    let t = &c.thresholds;
    let windows: Vec<&crate::longitudinal::LongitudinalAggregate> = r
        .windows
        .values()
        .filter(|w| w.positions >= t.min_window_len)
        .collect();
    if windows.len() < t.min_windows {
        return P6Verdict::Inconclusive(format!(
            "{} admissible windows (< min_windows {})",
            windows.len(),
            t.min_windows
        ));
    }
    let n = windows.len() as f32;
    let mean_token_slope = windows.iter().map(|w| w.served_token_slope).sum::<f32>() / n;
    let mean_recall_slope = windows.iter().map(|w| w.served_recall_slope).sum::<f32>() / n;
    let mean_div = windows.iter().map(|w| w.mean_divergence).sum::<f32>() / n;

    let compounding = mean_token_slope <= t.served_token_slope_max;
    let recall_grows = mean_recall_slope >= t.served_recall_slope_min;
    let beliefs_bite = mean_div >= t.divergence_min;
    if !(compounding && recall_grows && beliefs_bite) {
        return P6Verdict::Fail(format!(
            "deterministic: token_slope={mean_token_slope:.4} (<= {:.4}? {compounding}), \
             recall_slope={mean_recall_slope:.4} (>= {:.4}? {recall_grows}), \
             div={mean_div:.4} (>= {:.4}? {beliefs_bite})",
            t.served_token_slope_max, t.served_recall_slope_min, t.divergence_min
        ));
    }

    if c.editor_model == "mock" {
        return P6Verdict::PendingModel(
            "deterministic served-vs-cold criteria hold; safety (rework/regressions) awaits a temp-0 editor".into(),
        );
    }

    let total_reg: u32 = windows.iter().map(|w| w.silent_regression_total).sum();
    let total_pos: usize = windows.iter().map(|w| w.positions).sum();
    let reg_frac = if total_pos == 0 {
        0.0
    } else {
        total_reg as f32 / total_pos as f32
    };
    if reg_frac > t.silent_regression_max {
        return P6Verdict::Fail(format!(
            "silent_regression_frac={reg_frac:.4} > {:.4}",
            t.silent_regression_max
        ));
    }
    P6Verdict::Pass
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::longitudinal::aggregate_longitudinal;
    use crate::longitudinal::{LongTaskRecord, LongitudinalReport};
    use std::collections::BTreeSet;

    fn base_cfg() -> P6GateConfig {
        P6GateConfig {
            benchmark_repo_sha: "abc".into(),
            window_selection_seed: 1,
            token_budget: 4000,
            tokenizer_id: "chars/4".into(),
            editor_model: "mock".into(),
            thresholds: P6Thresholds {
                min_windows: 1,
                min_window_len: 3,
                ..P6Thresholds::default()
            },
            held_out_window_ids: BTreeSet::from(["hold".into()]),
            gate_window_ids: BTreeSet::from(["w1".into()]),
        }
    }

    fn served_report(hash: Option<String>) -> LongitudinalReport {
        let mut recs = Vec::new();
        for (pos, (tok, rec, div)) in [(300u32, 0.4f32, 0.2f32), (200, 0.6, 0.3), (100, 0.9, 0.5)]
            .iter()
            .enumerate()
        {
            recs.push(LongTaskRecord {
                window_id: "w1".into(),
                scope: "src/a.rs".into(),
                position: pos as u32,
                task_id: format!("w1-{pos}"),
                arm: "codedb-served".into(),
                total_tokens: *tok,
                recall_10_files: Some(*rec),
                recall_k_files: Some(*rec),
                served_cold_divergence: *div,
                passed: false,
                timed_out: false,
                rework_turns: 0,
                silent_regression: false,
            });
        }
        aggregate_longitudinal(&recs, hash)
    }

    #[test]
    fn p6_split_disjoint_ok_overlap_err() {
        assert!(assert_p6_split_honored(&base_cfg()).is_ok());
        let mut c = base_cfg();
        c.gate_window_ids.insert("hold".into());
        assert!(assert_p6_split_honored(&c).is_err());
    }

    #[test]
    fn p6_preregistration_voids_on_none_and_mismatch() {
        let c = base_cfg();
        let none = served_report(None);
        assert!(assert_p6_preregistration_immutable(&c, &none).is_err());
        let bad = served_report(Some("0".repeat(64)));
        assert!(assert_p6_preregistration_immutable(&c, &bad).is_err());
        let good = served_report(Some(p6_config_hash(&c).to_string()));
        assert!(assert_p6_preregistration_immutable(&c, &good).is_ok());
    }

    #[test]
    fn p6_config_hash_changes_on_threshold_change() {
        let a = base_cfg();
        let mut b = base_cfg();
        b.thresholds.divergence_min = 0.99;
        assert_ne!(
            p6_config_hash(&a).to_string(),
            p6_config_hash(&b).to_string()
        );
    }

    #[test]
    fn evaluate_p6_pending_model_on_mock_when_deterministic_holds() {
        let c = base_cfg(); // editor_model = "mock"
        let r = served_report(Some(p6_config_hash(&c).to_string()));
        assert_eq!(evaluate_p6(&c, &r), P6Verdict::PendingModel(
            "deterministic served-vs-cold criteria hold; safety (rework/regressions) awaits a temp-0 editor".into()
        ));
    }

    #[test]
    fn evaluate_p6_fail_when_no_compounding() {
        let mut c = base_cfg();
        c.editor_model = "real-temp0".into(); // force past the PendingModel gate
        let recs: Vec<LongTaskRecord> = (0..3)
            .map(|pos| LongTaskRecord {
                window_id: "w1".into(),
                scope: "src/a.rs".into(),
                position: pos,
                task_id: format!("w1-{pos}"),
                arm: "codedb-served".into(),
                total_tokens: 300,
                recall_10_files: Some(0.4),
                recall_k_files: Some(0.4),
                served_cold_divergence: 0.0,
                passed: true,
                timed_out: false,
                rework_turns: 0,
                silent_regression: false,
            })
            .collect();
        let r = aggregate_longitudinal(&recs, Some(p6_config_hash(&c).to_string()));
        assert!(matches!(evaluate_p6(&c, &r), P6Verdict::Fail(_)));
    }

    #[test]
    fn evaluate_p6_inconclusive_below_min_windows() {
        let mut c = base_cfg();
        c.thresholds.min_windows = 5;
        c.editor_model = "real-temp0".into();
        let r = served_report(Some(p6_config_hash(&c).to_string()));
        assert!(matches!(evaluate_p6(&c, &r), P6Verdict::Inconclusive(_)));
    }
}
