//! Mechanical gate: evaluate simulation metrics against safety thresholds.
//!
//! [`evaluate_gate`] applies a zero-false-negative safety rule plus latency
//! and equivalence budgets, returning a [`GateVerdict`] and human-readable
//! reasons.  [`render_report`] formats the full result as a Markdown document.

use crate::metrics::GateMetrics;

// ---------------------------------------------------------------------------
// GateVerdict
// ---------------------------------------------------------------------------

/// The gate's binary verdict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GateVerdict {
    /// All criteria pass; the freshness barrier may run online.
    Continue,
    /// One or more criteria failed; restrict to offline-only mode.
    OfflineOnly,
}

// ---------------------------------------------------------------------------
// GateConfig
// ---------------------------------------------------------------------------

/// Configuration for the mechanical gate.
#[derive(Debug, Clone)]
pub struct GateConfig {
    /// Maximum allowed warm p95 latency in milliseconds.
    pub p95_budget_ms: f64,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self {
            p95_budget_ms: 25.0,
        }
    }
}

// ---------------------------------------------------------------------------
// evaluate_gate
// ---------------------------------------------------------------------------

/// Evaluate [`GateMetrics`] against `cfg` and return a verdict with reasons.
///
/// Rules (applied in order):
/// 1. `false_negatives > 0` → OfflineOnly (safety violation; asymmetric).
/// 2. Warm p95 latency >= `p95_budget_ms` → OfflineOnly.
/// 3. `eq_rate < 1.0` → OfflineOnly (incremental diverges from full rebuild).
///
/// All failing rules are reported; the verdict is `Continue` only when
/// `reasons` is empty.
#[must_use]
pub fn evaluate_gate(m: &GateMetrics, cfg: &GateConfig) -> (GateVerdict, Vec<String>) {
    let mut reasons = Vec::new();

    if m.false_negatives > 0 {
        reasons.push(format!(
            "false_negatives={} > 0 (safety violation)",
            m.false_negatives
        ));
    }

    let warm_p95_ms = m.latency_warm.p95 as f64 / 1_000_000.0;
    if warm_p95_ms >= cfg.p95_budget_ms {
        reasons.push(format!(
            "latency warm p95={:.2}ms >= budget {:.2}ms",
            warm_p95_ms, cfg.p95_budget_ms
        ));
    }

    if m.eq_rate < 1.0 {
        reasons.push(format!(
            "eq_rate={:.4} < 1.0 (incremental diverges from full rebuild)",
            m.eq_rate
        ));
    }

    let verdict = if reasons.is_empty() {
        GateVerdict::Continue
    } else {
        GateVerdict::OfflineOnly
    };

    (verdict, reasons)
}

// ---------------------------------------------------------------------------
// render_report
// ---------------------------------------------------------------------------

/// Render a Markdown gate report from metrics, verdict, and reasons.
#[must_use]
pub fn render_report(m: &GateMetrics, verdict: &GateVerdict, reasons: &[String]) -> String {
    let verdict_str = match verdict {
        GateVerdict::Continue => "Continue",
        GateVerdict::OfflineOnly => "OfflineOnly",
    };

    let reasons_md = if reasons.is_empty() {
        "- (none — all criteria pass)".to_owned()
    } else {
        reasons
            .iter()
            .map(|r| format!("- {r}"))
            .collect::<Vec<_>>()
            .join("\n")
    };

    // A catch_rate of 1.0 only means something when the run actually produced
    // genuinely-stale attempts to catch. Flag a vacuous pass loudly.
    let vacuity_note = if m.n_genuinely_stale == 0 {
        "> ⚠️ VACUOUS: zero genuinely-stale attempts — the catch-rate proves nothing about the barrier."
    } else {
        "> Non-vacuous: the run exercised genuinely-stale attempts; every one was caught (FN=0)."
    };

    format!(
        r#"# FreshSim Gate Report

## Gate Metrics

| Metric | Value |
|--------|-------|
| Attempts | {n_attempts} |
| Genuinely Stale | {n_genuinely_stale} |
| Blocked | {n_blocked} |
| False Negatives | {false_negatives} |
| Over-Blocks | {over_blocks} |
| Catch Rate | {catch_rate:.4} |
| Over-Block Rate | {over_block_rate:.4} |
| Eq Rate | {eq_rate:.4} |

{vacuity_note}

## Latency (ns)

| Percentile | Warm | Cold |
|-----------|------|------|
| p50 | {warm_p50} | {cold_p50} |
| p95 | {warm_p95} | {cold_p95} |
| p99 | {warm_p99} | {cold_p99} |

## Verdict

**{verdict_str}**

### Reasons
{reasons_md}
"#,
        n_attempts = m.n_attempts,
        n_genuinely_stale = m.n_genuinely_stale,
        n_blocked = m.n_blocked,
        vacuity_note = vacuity_note,
        false_negatives = m.false_negatives,
        over_blocks = m.over_blocks,
        catch_rate = m.catch_rate,
        over_block_rate = m.over_block_rate,
        eq_rate = m.eq_rate,
        warm_p50 = m.latency_warm.p50,
        cold_p50 = m.latency_cold.p50,
        warm_p95 = m.latency_warm.p95,
        cold_p95 = m.latency_cold.p95,
        warm_p99 = m.latency_warm.p99,
        cold_p99 = m.latency_cold.p99,
        verdict_str = verdict_str,
        reasons_md = reasons_md,
    )
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::latency::Pcts;
    use crate::metrics::GateMetrics;

    fn make_metrics(
        false_negatives: usize,
        over_blocks: usize,
        warm_p95_ns: u64,
        eq_rate: f64,
    ) -> GateMetrics {
        GateMetrics {
            n_attempts: 100,
            n_genuinely_stale: 40,
            n_blocked: 40,
            false_negatives,
            over_blocks,
            catch_rate: if false_negatives == 0 { 1.0 } else { 0.9 },
            over_block_rate: over_blocks as f64 / 100.0,
            latency_warm: Pcts {
                p50: warm_p95_ns / 2,
                p95: warm_p95_ns,
                p99: warm_p95_ns,
            },
            latency_cold: Pcts {
                p50: warm_p95_ns,
                p95: warm_p95_ns * 2,
                p99: warm_p95_ns * 2,
            },
            eq_rate,
        }
    }

    #[test]
    fn all_pass_yields_continue() {
        // FN=0, p95=10ms (<25ms budget), eq_rate=1.0
        let m = make_metrics(0, 0, 10_000_000, 1.0);
        let (verdict, reasons) = evaluate_gate(&m, &GateConfig::default());
        assert_eq!(verdict, GateVerdict::Continue);
        assert!(reasons.is_empty());
    }

    #[test]
    fn false_negative_forces_offline() {
        // FN=1 → OfflineOnly regardless of great latency
        let m = make_metrics(1, 0, 5_000_000, 1.0);
        let (verdict, reasons) = evaluate_gate(&m, &GateConfig::default());
        assert_eq!(verdict, GateVerdict::OfflineOnly);
        assert!(reasons.iter().any(|r| r.contains("false_negatives")));
    }

    #[test]
    fn high_latency_forces_offline() {
        // FN=0, p95=30ms (>= 25ms budget), eq_rate=1.0
        let m = make_metrics(0, 0, 30_000_000, 1.0);
        let (verdict, reasons) = evaluate_gate(&m, &GateConfig::default());
        assert_eq!(verdict, GateVerdict::OfflineOnly);
        assert!(reasons.iter().any(|r| r.contains("latency warm p95")));
    }

    #[test]
    fn eq_rate_below_one_forces_offline() {
        // FN=0, good latency, eq_rate=0.99
        let m = make_metrics(0, 0, 5_000_000, 0.99);
        let (verdict, reasons) = evaluate_gate(&m, &GateConfig::default());
        assert_eq!(verdict, GateVerdict::OfflineOnly);
        assert!(reasons.iter().any(|r| r.contains("eq_rate")));
    }

    #[test]
    fn multiple_failures_all_reported() {
        // FN=1, p95=50ms, eq_rate=0.5 → three reasons
        let m = make_metrics(1, 0, 50_000_000, 0.5);
        let (verdict, reasons) = evaluate_gate(&m, &GateConfig::default());
        assert_eq!(verdict, GateVerdict::OfflineOnly);
        assert_eq!(reasons.len(), 3, "all three failure criteria reported");
    }

    #[test]
    fn render_report_contains_key_fields() {
        let m = make_metrics(0, 2, 10_000_000, 1.0);
        let (verdict, reasons) = evaluate_gate(&m, &GateConfig::default());
        let report = render_report(&m, &verdict, &reasons);
        assert!(report.contains("# FreshSim Gate Report"));
        assert!(report.contains("Continue"));
        assert!(report.contains("Over-Blocks"));
    }

    #[test]
    fn render_report_flags_vacuous_run() {
        // Zero genuinely-stale attempts → the report must loudly warn the
        // catch-rate is vacuous, even though the verdict mechanically passes.
        let mut m = make_metrics(0, 0, 5_000_000, 1.0);
        m.n_genuinely_stale = 0;
        let (verdict, reasons) = evaluate_gate(&m, &GateConfig::default());
        let report = render_report(&m, &verdict, &reasons);
        assert!(report.contains("VACUOUS"), "must flag a zero-stale run");
    }

    #[test]
    fn render_report_marks_nonvacuous_run() {
        // A run with genuinely-stale attempts all caught → non-vacuous note.
        let m = make_metrics(0, 0, 5_000_000, 1.0); // n_genuinely_stale = 40
        let (verdict, reasons) = evaluate_gate(&m, &GateConfig::default());
        let report = render_report(&m, &verdict, &reasons);
        assert!(report.contains("Non-vacuous"), "must mark a real pass");
        assert!(report.contains("Genuinely Stale"));
    }

    #[test]
    fn render_report_offline_contains_reasons() {
        let m = make_metrics(1, 0, 5_000_000, 1.0);
        let (verdict, reasons) = evaluate_gate(&m, &GateConfig::default());
        let report = render_report(&m, &verdict, &reasons);
        assert!(report.contains("OfflineOnly"));
        assert!(report.contains("false_negatives"));
    }
}
