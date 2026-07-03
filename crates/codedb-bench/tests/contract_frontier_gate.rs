//! P2 kill-metric: seeded contract-frontier correctness → frozen gate verdict.

use codedb_bench::contract_gate::{
    evaluate_frontier_gate, run_seeded_case, FrontierGateConfig, FrontierVerdict, SeededChange,
};

#[test]
fn seeded_frontier_clears_the_frozen_gate() {
    let scenario = SeededChange::two_case_fixture();
    let outcome = run_seeded_case(&scenario).expect("run seeded case");

    // Fail-closed invariant: a served firewall must never actually break.
    assert_eq!(
        outcome.score.preserved_violations, 0,
        "preserved-that-broke = silent regression: {:?}",
        outcome.score
    );

    let (verdict, reasons) = evaluate_frontier_gate(&outcome.score, &FrontierGateConfig::default());
    assert_eq!(
        verdict,
        FrontierVerdict::Continue,
        "frontier gate must Continue on the seeded corpus; reasons:\n{}",
        reasons.join("\n")
    );
}
