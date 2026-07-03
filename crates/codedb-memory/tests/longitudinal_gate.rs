//! Integration tests for the v3 longitudinal gate: storyline A + ablations.

use codedb_memory::{
    change_fact::{Reason, SuiteStatus, Verification},
    gate::{
        longitudinal::{replay_storyline, ReplayTask, StorylineCommit},
        metrics_v3::schema_recall_lift,
    },
};

// ---------------------------------------------------------------------------
// Shared fixture helpers
// ---------------------------------------------------------------------------

fn storyline_a_commits() -> Vec<StorylineCommit> {
    vec![
        StorylineCommit {
            files: vec![
                (
                    "src/lib.rs".into(),
                    "pub mod record;\npub mod sql_keys;\n".into(),
                ),
                ("src/record.rs".into(), "pub fn record() {}\n".into()),
                (
                    "src/sql_keys.rs".into(),
                    "pub fn sql_keys() -> Vec<String> { vec![] }\n".into(),
                ),
            ],
            reason: Some(Reason {
                intent: "record and sql_keys co-evolve: must be updated together".into(),
                constraints: vec![],
                verification: Verification {
                    tests_passed: vec![],
                    suite_status: SuiteStatus::NotRun,
                    anchors_at_verify: vec![],
                },
            }),
            at: 1_000,
        },
        StorylineCommit {
            files: vec![
                (
                    "src/record.rs".into(),
                    "pub fn record() { /* v2 */ }\n".into(),
                ),
                (
                    "src/sql_keys.rs".into(),
                    "pub fn sql_keys() -> Vec<String> { vec![\"v2\".to_string()] }\n".into(),
                ),
            ],
            reason: None,
            at: 2_000,
        },
    ]
}

fn storyline_a_task() -> ReplayTask {
    ReplayTask {
        task_text: "update record serialization".into(),
        seed_symbols: vec!["record".into()],
        seed_files: vec![],
        truth_files: vec!["src/sql_keys.rs".into()],
        // ~11.5 days after last commit; co-change weight ≈ 0.91 >> SURFACE_THRESHOLD
        at: 1_000_000,
    }
}

// ---------------------------------------------------------------------------
// Test 1: with-memory recalls sql_keys; without-memory does not
// ---------------------------------------------------------------------------

#[test]
fn storyline_a_with_memory_recalls_sql_keys() {
    let commits = storyline_a_commits();
    let task = storyline_a_task();

    let outcome =
        replay_storyline(&commits, &task, 4000, 400, 10).expect("replay_storyline (full)");

    assert_eq!(
        outcome.with_memory.recall_at_k, 1.0,
        "with_memory arm must surface sql_keys.rs (recall@k = 1.0)"
    );
    assert_eq!(
        outcome.without_memory.recall_at_k, 0.0,
        "without_memory (v1 baseline) must NOT surface sql_keys.rs (recall@k = 0.0)"
    );

    let lift = schema_recall_lift(
        outcome.with_memory.recall_at_k,
        outcome.without_memory.recall_at_k,
    );
    assert!(
        lift >= 0.15,
        "schema_recall_lift must be ≥ 0.15 (gate condition A); got {lift:.3}"
    );
}

// ---------------------------------------------------------------------------
// Test 2: co-change OFF (k_cc=0) kills the lift
// ---------------------------------------------------------------------------

#[test]
fn ablation_cochange_off_kills_lift() {
    let commits = storyline_a_commits();
    let task = storyline_a_task();

    // k_cc=0: co-change neighbours disabled; reasons still enabled via mem_budget=400
    let outcome =
        replay_storyline(&commits, &task, 4000, 400, 0).expect("replay_storyline (cc-off)");

    assert_eq!(
        outcome.with_memory.recall_at_k, 0.0,
        "co-change OFF must kill recall@k (expected 0.0, got {})",
        outcome.with_memory.recall_at_k
    );
}

// ---------------------------------------------------------------------------
// Test 3: reasons OFF (mem_budget=0) preserves lift via co-change
// ---------------------------------------------------------------------------

#[test]
fn ablation_reasons_off_preserves_lift() {
    let commits = storyline_a_commits();
    let task = storyline_a_task();

    // mem_budget=0: reason fragments disabled; co-change still active via k_cc=10
    let outcome =
        replay_storyline(&commits, &task, 4000, 0, 10).expect("replay_storyline (reasons-off)");

    assert_eq!(
        outcome.with_memory.recall_at_k,
        1.0,
        "reasons OFF must NOT kill recall@k — co-change still surfaces sql_keys (expected 1.0, got {})",
        outcome.with_memory.recall_at_k
    );
}
