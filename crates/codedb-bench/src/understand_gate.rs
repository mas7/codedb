//! UNDERSTAND (b) — model-free SymbolNote surfacing metric + served-vs-cold gate.
//!
//! Layer-clean: measures the PLAIN packet carrier only (`codedb_context::beliefs`
//! on `ContextPacket`) — `codedb-bench` does not depend on `codedb-memory`. The
//! metric answers: for a git-replay task, does the served packet carry a
//! `SymbolNote` for each of the task's touched symbols? The gate mirrors
//! `gate_p6`: config-hash preregistration, disjoint split, and `PendingModel`
//! under the mock editor (surfacing is deterministic; the served-vs-cold safety
//! verdict — fewer wrong edits / less rework — is model-bound).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use codedb_context::beliefs::BeliefKind;
use codedb_context::packet::ContextPacket;
use codedb_store::Hash;

use crate::replay::BenchError;

/// One task's SymbolNote surfacing measurement over a served packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfacingRecord {
    /// Number of touched (ground-truth) symbols for the task.
    pub touched: usize,
    /// Touched symbols for which the packet carries at least one `SymbolNote`.
    pub with_note: usize,
}

impl SurfacingRecord {
    /// Surfacing fraction `with_note / touched` (0.0 when `touched == 0`).
    #[must_use]
    pub fn fraction(&self) -> f32 {
        if self.touched == 0 {
            0.0
        } else {
            self.with_note as f32 / self.touched as f32
        }
    }
}

/// Count how many `touched` symbols have a `SymbolNote` on `packet.beliefs`.
///
/// Deterministic: dedups via a `BTreeSet`. Only `BeliefKind::SymbolNote` beliefs
/// count (other kinds carried on the packet are ignored).
#[must_use]
pub fn symbolnote_surfacing(packet: &ContextPacket, touched: &BTreeSet<Hash>) -> SurfacingRecord {
    let noted: BTreeSet<Hash> = packet
        .beliefs
        .iter()
        .filter(|b| b.kind == BeliefKind::SymbolNote)
        .flat_map(|b| b.anchor_symbols.iter().copied())
        .filter(|h| touched.contains(h))
        .collect();
    SurfacingRecord {
        touched: touched.len(),
        with_note: noted.len(),
    }
}

/// Immutable gate configuration; hashed before the run (preregistration).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnderstandGateConfig {
    /// Benchmark repo SHA at registration time.
    pub benchmark_repo_sha: String,
    /// Token budget per arm.
    pub token_budget: u32,
    /// Tokenizer id (`"chars/4"`).
    pub tokenizer_id: String,
    /// Editor model id (`"mock"` ⇒ safety verdict is model-gated).
    pub editor_model: String,
    /// Minimum mean served surfacing fraction (deterministic bar).
    pub min_served_surfacing: f32,
    /// Maximum mean COLD surfacing fraction — beliefs must actually change the serve.
    pub max_cold_surfacing: f32,
    /// Windows held out from the gate (must be disjoint from `gate_window_ids`).
    pub held_out_window_ids: BTreeSet<String>,
    /// Windows evaluated by the gate.
    pub gate_window_ids: BTreeSet<String>,
}

/// Aggregated served-vs-cold surfacing report for a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnderstandReport {
    /// The embedded config hash (admissibility; `None` ⇒ voids).
    pub gate_config_hash: Option<String>,
    /// Mean served-arm surfacing fraction.
    pub served_surfacing: f32,
    /// Mean cold-arm surfacing fraction.
    pub cold_surfacing: f32,
    /// Number of admissible windows.
    pub windows: usize,
}

/// Canonical BLAKE3-256 of an [`UnderstandGateConfig`] (all fields plain / sorted).
#[must_use]
pub fn understand_config_hash(c: &UnderstandGateConfig) -> Hash {
    let bytes = serde_json::to_vec(c).expect("UnderstandGateConfig is always JSON-serializable");
    Hash::of(&bytes)
}

/// Assert the held-out / gate window sets are non-empty and disjoint.
///
/// # Errors
/// [`BenchError::Gate`] on empty or overlapping sets.
pub fn assert_understand_split_honored(c: &UnderstandGateConfig) -> Result<(), BenchError> {
    if c.held_out_window_ids.is_empty() {
        return Err(BenchError::Gate(
            "held_out_window_ids must be non-empty".into(),
        ));
    }
    if c.gate_window_ids.is_empty() {
        return Err(BenchError::Gate("gate_window_ids must be non-empty".into()));
    }
    if c.held_out_window_ids
        .intersection(&c.gate_window_ids)
        .next()
        .is_some()
    {
        return Err(BenchError::Gate(
            "held_out_window_ids ∩ gate_window_ids is non-empty".into(),
        ));
    }
    Ok(())
}

/// Assert the report embeds the exact config hash.
///
/// # Errors
/// [`BenchError::Gate`] when the hash is `None` or mismatched.
pub fn assert_understand_preregistration_immutable(
    c: &UnderstandGateConfig,
    r: &UnderstandReport,
) -> Result<(), BenchError> {
    let expected = understand_config_hash(c).to_string();
    match &r.gate_config_hash {
        None => Err(BenchError::Gate(
            "report gate_config_hash is None; not produced under a registered config".into(),
        )),
        Some(actual) if actual != &expected => Err(BenchError::Gate(format!(
            "gate config hash mismatch: report has {actual}, expected {expected}"
        ))),
        Some(_) => Ok(()),
    }
}

/// The gate verdict (mirrors [`crate::gate_p6::P6Verdict`]).
#[derive(Debug, Clone, PartialEq)]
pub enum UnderstandVerdict {
    /// Deterministic + safety criteria held.
    Pass,
    /// A criterion hard-failed (reason attached).
    Fail(String),
    /// Too few admissible windows.
    Inconclusive(String),
    /// Deterministic surfacing held; safety awaits a real editor.
    PendingModel(String),
}

/// Apply the frozen decision rule. Call the split + preregistration asserts first.
///
/// 1. `< 1` window → **Inconclusive**.
/// 2. served surfacing below floor OR cold surfacing above ceiling (beliefs don't
///    bite) → **Fail**.
/// 3. deterministic OK under `editor_model == "mock"` → **PendingModel**.
/// 4. deterministic OK + real editor → **Pass**.
#[must_use]
pub fn evaluate_understand(c: &UnderstandGateConfig, r: &UnderstandReport) -> UnderstandVerdict {
    if r.windows < 1 {
        return UnderstandVerdict::Inconclusive("0 admissible windows".into());
    }
    let surfaces = r.served_surfacing >= c.min_served_surfacing;
    let bites = r.cold_surfacing <= c.max_cold_surfacing;
    if !(surfaces && bites) {
        return UnderstandVerdict::Fail(format!(
            "served_surfacing={:.4} (>= {:.4}? {surfaces}), cold_surfacing={:.4} (<= {:.4}? {bites})",
            r.served_surfacing, c.min_served_surfacing, r.cold_surfacing, c.max_cold_surfacing
        ));
    }
    if c.editor_model == "mock" {
        return UnderstandVerdict::PendingModel(
            "deterministic surfacing holds; served-vs-cold safety (wrong-edits/rework) awaits a temp-0 editor".into(),
        );
    }
    UnderstandVerdict::Pass
}

#[cfg(test)]
fn minimal_test_packet() -> ContextPacket {
    ContextPacket {
        task: "t".into(),
        snapshot: "snap".into(),
        git_commit: "abc".into(),
        budget: 100,
        used_tokens: 0,
        truncated: false,
        dropped_count: 0,
        seeds: vec![],
        items: vec![],
        flags: vec![],
        advisory_seeds: vec![],
        view_header: None,
        memory: vec![],
        mem_used_tokens: 0,
        beliefs: vec![],
        frontier: vec![],
        contracts: vec![],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_store::Hash;

    fn note_belief(sym: Hash) -> codedb_context::beliefs::Belief {
        codedb_context::beliefs::Belief {
            kind: codedb_context::beliefs::BeliefKind::SymbolNote,
            claim: "may panic: body uses `.unwrap(`".into(),
            anchor_symbols: vec![sym],
            tier: codedb_context::beliefs::Tier::Structure,
            status: codedb_context::beliefs::BeliefStatus::Fresh,
            est_tokens: 6,
        }
    }

    #[test]
    fn surfacing_counts_touched_symbols_with_a_symbolnote_on_the_packet() {
        let sym = Hash::of(b"parse");
        let other = Hash::of(b"total");
        let touched: std::collections::BTreeSet<Hash> = [sym, other].into_iter().collect();

        // A packet carrying a SymbolNote for `sym` only.
        let mut packet = minimal_test_packet();
        packet.beliefs = vec![note_belief(sym)];
        let rec = symbolnote_surfacing(&packet, &touched);
        assert_eq!(rec.touched, 2);
        assert_eq!(rec.with_note, 1);
        assert!((rec.fraction() - 0.5).abs() < 1e-6);

        // A cold packet (no beliefs) surfaces nothing.
        let cold = minimal_test_packet();
        assert_eq!(symbolnote_surfacing(&cold, &touched).with_note, 0);
    }

    #[test]
    fn gate_is_pending_model_under_mock_and_voids_on_none_hash() {
        let c = UnderstandGateConfig {
            benchmark_repo_sha: "synthetic".into(),
            token_budget: 4000,
            tokenizer_id: "chars/4".into(),
            editor_model: "mock".into(),
            min_served_surfacing: 0.5,
            max_cold_surfacing: 0.0,
            held_out_window_ids: std::collections::BTreeSet::from(["hold".into()]),
            gate_window_ids: std::collections::BTreeSet::from(["w1".into()]),
        };
        assert!(assert_understand_split_honored(&c).is_ok());
        // A report WITHOUT the config hash must VOID.
        let none = UnderstandReport {
            gate_config_hash: None,
            served_surfacing: 1.0,
            cold_surfacing: 0.0,
            windows: 1,
        };
        assert!(assert_understand_preregistration_immutable(&c, &none).is_err());
        // Hash-stamped + deterministic-holds under mock ⇒ PendingModel (never a false Pass).
        let good = UnderstandReport {
            gate_config_hash: Some(understand_config_hash(&c).to_string()),
            served_surfacing: 1.0,
            cold_surfacing: 0.0,
            windows: 1,
        };
        assert!(assert_understand_preregistration_immutable(&c, &good).is_ok());
        assert!(matches!(
            evaluate_understand(&c, &good),
            UnderstandVerdict::PendingModel(_)
        ));
    }

    #[test]
    fn gate_fails_when_beliefs_do_not_bite() {
        let mut c = UnderstandGateConfig {
            benchmark_repo_sha: "synthetic".into(),
            token_budget: 4000,
            tokenizer_id: "chars/4".into(),
            editor_model: "real-temp0".into(), // past the PendingModel gate
            min_served_surfacing: 0.5,
            max_cold_surfacing: 0.0,
            held_out_window_ids: std::collections::BTreeSet::from(["hold".into()]),
            gate_window_ids: std::collections::BTreeSet::from(["w1".into()]),
        };
        // served surfacing below the floor ⇒ Fail.
        let r = UnderstandReport {
            gate_config_hash: Some(understand_config_hash(&c).to_string()),
            served_surfacing: 0.1,
            cold_surfacing: 0.0,
            windows: 1,
        };
        assert!(matches!(
            evaluate_understand(&c, &r),
            UnderstandVerdict::Fail(_)
        ));
        // config hash changes when a threshold changes.
        let h0 = understand_config_hash(&c).to_string();
        c.min_served_surfacing = 0.9;
        assert_ne!(h0, understand_config_hash(&c).to_string());
    }
}
