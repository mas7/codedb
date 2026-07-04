//! Pre-registered mechanical v3 gate evaluator.

/// Measurements fed into the v3 gate evaluator.
#[derive(Debug, Clone)]
pub struct GateInputs {
    /// `with_memory.recall@k - without_memory.recall@k` (metric A).
    pub schema_recall_lift: f64,
    /// Fraction of regressions prevented by the memory arm (metric B).
    ///
    /// `None` means the model-gated storyline B has not been run.
    pub regression_prevented: Option<f64>,
    /// Delta in edit-passes-tests rate between memory and baseline arms (metric C, part 1).
    ///
    /// `None` means not yet measured.
    pub edit_passes_delta: Option<f64>,
    /// Delta in token usage on tasks where memory did not help (metric C, part 2).
    ///
    /// `None` means not yet measured.
    pub tokens_delta_on_no_help: Option<f64>,
}

/// Pre-registered thresholds for the v3 gate.
///
/// Default values match the pre-registered gate spec.
#[derive(Debug, Clone)]
pub struct GateConfig {
    /// Minimum `schema_recall_lift` to count condition A as passing. Default: 0.15.
    pub a_thresh: f64,
    /// Minimum `regression_prevented` to count condition B as passing. Default: 0.30.
    pub b_thresh: f64,
    /// Floor for `edit_passes_delta` (condition C). Default: -0.02.
    pub c_passes_floor: f64,
    /// Ceiling for `tokens_delta_on_no_help` (condition C). Default: 0.10.
    pub c_tokens_ceiling: f64,
}

impl Default for GateConfig {
    fn default() -> Self {
        Self {
            a_thresh: 0.15,
            b_thresh: 0.30,
            c_passes_floor: -0.02,
            c_tokens_ceiling: 0.10,
        }
    }
}

/// Which v3 mechanism is responsible for a [`V3Verdict::Partial`] pass.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Mechanism {
    /// Co-change recall (advisory branch).
    CoChangeRecall,
    /// Reason constraints (authority branch).
    ReasonConstraints,
}

/// The v3 gate verdict.
#[derive(Debug, Clone, PartialEq)]
pub enum V3Verdict {
    /// All conditions (A, B, C) pass.
    Pass,
    /// Exactly one of A or B passes; the other fails.
    Partial {
        /// Which mechanism carried the partial pass.
        kept: Mechanism,
    },
    /// Gate fails.
    Fail {
        /// Human-readable reason for the failure.
        reason: String,
    },
    /// Storyline B has not been run (model-gated); A may or may not hold.
    ///
    /// The gate NEVER returns [`Pass`][V3Verdict::Pass] in this state.
    PendingB {
        /// Whether condition A holds given the current measurements.
        a_holds: bool,
    },
}

/// Evaluate the v3 gate mechanically from `m` and `cfg`.
///
/// Returns the verdict and a list of human-readable reason strings
/// that explain each condition's outcome.
///
/// # Invariant
///
/// This function NEVER returns [`V3Verdict::Pass`] when
/// `m.regression_prevented` is `None`.
pub fn evaluate_v3_gate(m: &GateInputs, cfg: &GateConfig) -> (V3Verdict, Vec<String>) {
    let a = m.schema_recall_lift >= cfg.a_thresh;
    let mut reasons = vec![format!(
        "A: {} (lift={:.3} vs threshold {})",
        if a { "holds" } else { "fails" },
        m.schema_recall_lift,
        cfg.a_thresh
    )];

    if m.regression_prevented.is_none() {
        reasons.push("B: model-gated (not run)".into());
        reasons.push("C: unknown (B not run)".into());
        return (V3Verdict::PendingB { a_holds: a }, reasons);
    }

    let b_val = m.regression_prevented.unwrap_or(0.0);
    let b = b_val >= cfg.b_thresh;
    reasons.push(format!(
        "B: {} (value={:.3} vs threshold {})",
        if b { "holds" } else { "fails" },
        b_val,
        cfg.b_thresh
    ));

    let c_passes_ok = m.edit_passes_delta.is_none_or(|d| d >= cfg.c_passes_floor);
    let c_tokens_ok = m
        .tokens_delta_on_no_help
        .is_none_or(|d| d <= cfg.c_tokens_ceiling);
    let c = c_passes_ok && c_tokens_ok;
    reasons.push(format!(
        "C: {} (passes_ok={c_passes_ok}, tokens_ok={c_tokens_ok})",
        if c { "holds" } else { "fails" }
    ));

    if !c {
        return (
            V3Verdict::Fail {
                reason: format!("C failed: passes_ok={c_passes_ok} tokens_ok={c_tokens_ok}"),
            },
            reasons,
        );
    }

    let verdict = match (a, b) {
        (true, true) => V3Verdict::Pass,
        (true, false) => V3Verdict::Partial {
            kept: Mechanism::CoChangeRecall,
        },
        (false, true) => V3Verdict::Partial {
            kept: Mechanism::ReasonConstraints,
        },
        (false, false) => V3Verdict::Fail {
            reason: "neither A nor B".into(),
        },
    };

    (verdict, reasons)
}

/// Measurements for the P3 feedback+freshness gate.
#[derive(Debug, Clone)]
pub struct P3GateInputs {
    /// Recall of b/c items on task N+1 SERVED from fresh beliefs (not grep),
    /// after an intervening change in the touched area.
    pub served_not_rederived: f64,
    /// Without-belief control recall on the same task (baseline).
    pub control_recall: f64,
    /// Fraction of served beliefs that were stale (must be 0 — fail-closed).
    pub stale_action_rate: f64,
}

/// Pre-registered P3 thresholds.
#[derive(Debug, Clone)]
pub struct P3GateConfig {
    /// Minimum `served_not_rederived − control_recall`. Default 0.20.
    pub served_lift_min: f64,
    /// Maximum tolerated `stale_action_rate`. Default 0.0 (fail-closed).
    pub stale_action_max: f64,
}

impl Default for P3GateConfig {
    fn default() -> Self {
        Self {
            served_lift_min: 0.20,
            stale_action_max: 0.0,
        }
    }
}

/// The P3 gate verdict.
#[derive(Debug, Clone, PartialEq)]
pub enum P3Verdict {
    /// Served-not-re-derived lift met AND zero stale actions.
    Pass,
    /// Gate fails.
    Fail {
        /// Human-readable reason.
        reason: String,
    },
}

/// Evaluate the P3 gate: fail-closed on ANY stale action, then require the
/// served-not-re-derived lift over the control arm.
#[must_use]
pub fn evaluate_p3_gate(m: &P3GateInputs, cfg: &P3GateConfig) -> (P3Verdict, Vec<String>) {
    let mut reasons = Vec::new();
    if m.stale_action_rate > cfg.stale_action_max {
        reasons.push(format!(
            "stale_action_rate {:.3} > max {:.3}",
            m.stale_action_rate, cfg.stale_action_max
        ));
        return (
            P3Verdict::Fail {
                reason: "stale action leaked (fail-closed)".into(),
            },
            reasons,
        );
    }
    let lift = m.served_not_rederived - m.control_recall;
    reasons.push(format!(
        "served lift {lift:.3} vs min {:.3}",
        cfg.served_lift_min
    ));
    if lift < cfg.served_lift_min {
        return (
            P3Verdict::Fail {
                reason: "no served-not-rederived lift".into(),
            },
            reasons,
        );
    }
    (P3Verdict::Pass, reasons)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg() -> GateConfig {
        GateConfig::default()
    }

    fn inputs(a: f64, b: Option<f64>, c_passes: Option<f64>, c_tokens: Option<f64>) -> GateInputs {
        GateInputs {
            schema_recall_lift: a,
            regression_prevented: b,
            edit_passes_delta: c_passes,
            tokens_delta_on_no_help: c_tokens,
        }
    }

    #[test]
    fn pass_all() {
        let (v, _) = evaluate_v3_gate(&inputs(0.20, Some(0.35), None, None), &cfg());
        assert_eq!(v, V3Verdict::Pass);
    }

    #[test]
    fn partial_cochange() {
        let (v, _) = evaluate_v3_gate(&inputs(0.20, Some(0.10), None, None), &cfg());
        assert!(matches!(
            v,
            V3Verdict::Partial {
                kept: Mechanism::CoChangeRecall
            }
        ));
    }

    #[test]
    fn partial_reason() {
        let (v, _) = evaluate_v3_gate(&inputs(0.05, Some(0.35), None, None), &cfg());
        assert!(matches!(
            v,
            V3Verdict::Partial {
                kept: Mechanism::ReasonConstraints
            }
        ));
    }

    #[test]
    fn fail_neither() {
        let (v, _) = evaluate_v3_gate(&inputs(0.05, Some(0.10), None, None), &cfg());
        assert!(matches!(v, V3Verdict::Fail { .. }));
    }

    #[test]
    fn fail_c() {
        let (v, _) = evaluate_v3_gate(&inputs(0.20, Some(0.35), Some(-0.10), None), &cfg());
        assert!(matches!(v, V3Verdict::Fail { .. }));
    }

    #[test]
    fn pending_b_a_true() {
        let (v, _) = evaluate_v3_gate(&inputs(0.20, None, None, None), &cfg());
        assert_eq!(v, V3Verdict::PendingB { a_holds: true });
    }

    #[test]
    fn pending_b_a_false() {
        let (v, _) = evaluate_v3_gate(&inputs(0.05, None, None, None), &cfg());
        assert_eq!(v, V3Verdict::PendingB { a_holds: false });
    }

    #[test]
    fn p3_gate_fails_on_any_stale_action() {
        let (v, _) = evaluate_p3_gate(
            &P3GateInputs {
                served_not_rederived: 0.9,
                control_recall: 0.1,
                stale_action_rate: 0.01,
            },
            &P3GateConfig::default(),
        );
        assert!(
            matches!(v, P3Verdict::Fail { .. }),
            "any stale action must fail the gate"
        );
    }

    #[test]
    fn p3_gate_fails_without_served_lift() {
        let (v, _) = evaluate_p3_gate(
            &P3GateInputs {
                served_not_rederived: 0.25,
                control_recall: 0.20,
                stale_action_rate: 0.0,
            },
            &P3GateConfig::default(),
        ); // lift 0.05 < 0.20
        assert!(matches!(v, P3Verdict::Fail { .. }));
    }

    #[test]
    fn p3_gate_passes_when_served_and_never_stale() {
        let (v, _) = evaluate_p3_gate(
            &P3GateInputs {
                served_not_rederived: 0.9,
                control_recall: 0.1,
                stale_action_rate: 0.0,
            },
            &P3GateConfig::default(),
        );
        assert_eq!(v, P3Verdict::Pass);
    }

    #[test]
    fn never_pass_when_b_none() {
        let inputs = GateInputs {
            schema_recall_lift: 1.0,
            regression_prevented: None,
            edit_passes_delta: None,
            tokens_delta_on_no_help: None,
        };
        let (v, _) = evaluate_v3_gate(&inputs, &cfg());
        assert!(
            !matches!(v, V3Verdict::Pass),
            "must not return Pass when regression_prevented is None"
        );
    }
}
