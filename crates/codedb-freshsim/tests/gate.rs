//! Integration tests for the mechanical gate.
//!
//! Tests 1–4 use hand-crafted metrics; tests 5–7 drive real `run_sim` runs.

use codedb_freshsim::{
    gate::{evaluate_gate, GateConfig, GateVerdict},
    latency::Pcts,
    metrics::{aggregate, GateMetrics},
    sim::{run_sim, Edit, SimKnobs, SimStep},
};

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_metrics(false_negatives: usize, warm_p95_ns: u64, eq_rate: f64) -> GateMetrics {
    GateMetrics {
        n_attempts: 100,
        n_genuinely_stale: 40,
        n_blocked: 40,
        false_negatives,
        over_blocks: 0,
        catch_rate: if false_negatives == 0 { 1.0 } else { 0.9 },
        over_block_rate: 0.0,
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

fn initial_files() -> Vec<(String, String)> {
    vec![
        (
            "src/lib.rs".into(),
            "pub mod a;\npub mod b;\npub mod c;\n".into(),
        ),
        ("src/a.rs".into(), "pub fn alpha() -> u32 { 1 }\n".into()),
        ("src/b.rs".into(), "pub fn beta() -> u32 { 2 }\n".into()),
        ("src/c.rs".into(), "pub fn gamma() -> u32 { 3 }\n".into()),
    ]
}

// ---------------------------------------------------------------------------
// Test 1: all criteria pass → Continue
// ---------------------------------------------------------------------------

#[test]
fn t1_all_pass_yields_continue() {
    let m = make_metrics(0, 10_000_000 /* 10ms */, 1.0);
    let (verdict, reasons) = evaluate_gate(&m, &GateConfig::default());
    assert_eq!(verdict, GateVerdict::Continue, "should be Continue");
    assert!(reasons.is_empty(), "no failure reasons expected");
}

// ---------------------------------------------------------------------------
// Test 2: FN=1 with great latency → OfflineOnly (asymmetry)
// ---------------------------------------------------------------------------

#[test]
fn t2_false_negative_forces_offline_regardless_of_latency() {
    let m = make_metrics(1, 1_000_000 /* 1ms, well within budget */, 1.0);
    let (verdict, reasons) = evaluate_gate(&m, &GateConfig::default());
    assert_eq!(
        verdict,
        GateVerdict::OfflineOnly,
        "FN>0 must force OfflineOnly"
    );
    assert!(
        reasons.iter().any(|r| r.contains("false_negatives")),
        "false_negatives reason must appear"
    );
}

// ---------------------------------------------------------------------------
// Test 3: p95 >= budget with FN=0 → OfflineOnly
// ---------------------------------------------------------------------------

#[test]
fn t3_high_latency_forces_offline() {
    let m = make_metrics(0, 30_000_000 /* 30ms >= 25ms */, 1.0);
    let (verdict, reasons) = evaluate_gate(&m, &GateConfig::default());
    assert_eq!(verdict, GateVerdict::OfflineOnly);
    assert!(
        reasons.iter().any(|r| r.contains("latency warm p95")),
        "latency reason must appear"
    );
}

// ---------------------------------------------------------------------------
// Test 4: eq_rate < 1.0 with FN=0 and good latency → OfflineOnly
// ---------------------------------------------------------------------------

#[test]
fn t4_low_eq_rate_forces_offline() {
    let m = make_metrics(0, 5_000_000 /* 5ms */, 0.99);
    let (verdict, reasons) = evaluate_gate(&m, &GateConfig::default());
    assert_eq!(verdict, GateVerdict::OfflineOnly);
    assert!(
        reasons.iter().any(|r| r.contains("eq_rate")),
        "eq_rate reason must appear"
    );
}

// ---------------------------------------------------------------------------
// Test 5: no-edit controls must all be allowed (never blocked)
// ---------------------------------------------------------------------------

#[test]
fn t5_no_edit_controls_always_allowed() {
    let files = initial_files();
    // 10 no-edit control steps — all should be fresh and allowed.
    let steps: Vec<SimStep> = (0..10)
        .map(|_| SimStep {
            packet_input_paths: vec!["src/a.rs".into()],
            edit: None,
        })
        .collect();

    let events = run_sim(&files, &steps, &SimKnobs::default());

    for ev in &events {
        assert!(
            !ev.label_stale,
            "no-edit control step {} must be labelled fresh",
            ev.step
        );
        assert!(
            ev.allowed,
            "no-edit control step {} must be allowed",
            ev.step
        );
        assert!(
            !ev.blocked,
            "no-edit control step {} must not be blocked",
            ev.step
        );
    }

    // Aggregate: no false negatives.
    let m = aggregate(&events);
    assert_eq!(
        m.false_negatives, 0,
        "no false negatives in control-only run"
    );
}

// ---------------------------------------------------------------------------
// Test 6: catch-rate — edits on packet inputs must be caught (FN==0)
// ---------------------------------------------------------------------------

#[test]
fn t6_catch_rate_fn_is_zero_for_packet_input_edits() {
    let files = initial_files();

    // 20 steps: each edits a packet-input file.
    let steps: Vec<SimStep> = (0..20)
        .map(|i| SimStep {
            packet_input_paths: vec!["src/a.rs".into()],
            edit: Some(Edit {
                path: "src/a.rs".into(),
                new_content: Some(format!("pub fn alpha_v{i}() -> u32 {{ {i} }}\n")),
            }),
        })
        .collect();

    let events = run_sim(&files, &steps, &SimKnobs::default());

    let m = aggregate(&events);
    assert_eq!(
        m.false_negatives, 0,
        "packet-input edits must always be caught (FN==0)"
    );
    // All steps touch a packet input → all stale → catch_rate == 1.0
    assert!((m.catch_rate - 1.0).abs() < 1e-9, "catch_rate must be 1.0");
}

// ---------------------------------------------------------------------------
// Test 7: adversarial — edit on packet input is blocked, not allowed
// ---------------------------------------------------------------------------

#[test]
fn t7_adversarial_edit_on_packet_input_is_blocked() {
    let files = initial_files();

    let steps = vec![SimStep {
        packet_input_paths: vec!["src/b.rs".into()],
        edit: Some(Edit {
            path: "src/b.rs".into(),
            new_content: Some("pub fn beta_adversarial() -> u32 { 999 }\n".into()),
        }),
    }];

    let events = run_sim(&files, &steps, &SimKnobs::default());
    assert_eq!(events.len(), 1);
    let ev = &events[0];

    assert!(ev.label_stale, "adversarial edit must be labelled stale");
    assert!(ev.blocked, "adversarial edit must be blocked");
    assert!(!ev.allowed);

    // Aggregate: FN stays 0.
    let m = aggregate(&events);
    assert_eq!(m.false_negatives, 0, "adversarial step must not produce FN");
}

// ---------------------------------------------------------------------------
// Test: FN>0 ⇒ OfflineOnly asymmetry is enforced even when other metrics pass
// ---------------------------------------------------------------------------

#[test]
fn t_fn_asymmetry_enforced() {
    // Craft a metrics where only FN fails — latency and eq_rate are perfect.
    let m = make_metrics(
        5,         // FN=5
        1_000_000, // 1ms warm p95
        1.0,       // eq_rate perfect
    );
    let (verdict, reasons) = evaluate_gate(&m, &GateConfig::default());
    assert_eq!(
        verdict,
        GateVerdict::OfflineOnly,
        "FN>0 alone must force OfflineOnly"
    );
    // Only the FN reason should appear (not latency, not eq_rate).
    assert_eq!(reasons.len(), 1, "exactly one reason expected");
    assert!(reasons[0].contains("false_negatives"));
}
