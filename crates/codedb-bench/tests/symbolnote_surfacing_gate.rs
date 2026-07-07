//! UNDERSTAND (b) bench kill-metric: served-vs-cold SymbolNote surfacing divergence
//! on the packet carrier; deterministic report; gate voids on tamper; PendingModel under mock.

use std::collections::BTreeSet;
use std::process::Command as Cmd;

use codedb_bench::snapshot::build_parent_snapshot;
use codedb_context::beliefs::{Belief, BeliefKind, BeliefStatus, Tier};
use codedb_context::context::context_for_task;
use codedb_context::packet::TaskRequest;
use codedb_store::Hash;

fn repo_with_panicking_fn() -> (tempfile::TempDir, String) {
    let dir = tempfile::TempDir::new().unwrap();
    let repo = dir.path();
    let git = |a: &[&str]| {
        assert!(Cmd::new("git")
            .arg("-C")
            .arg(repo)
            .args(a)
            .status()
            .unwrap()
            .success());
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.email", "t@e.com"]);
    git(&["config", "user.name", "T"]);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(
        repo.join("src/lib.rs"),
        "/// p\npub fn parse(s: &str) -> u32 { s.parse().unwrap() }\n",
    )
    .unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "add parse with unwrap"]);
    let sha = String::from_utf8(
        Cmd::new("git")
            .arg("-C")
            .arg(repo)
            .args(["rev-parse", "HEAD"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_owned();
    (dir, sha)
}

fn req(text: &str, beliefs: Vec<Belief>) -> TaskRequest {
    TaskRequest {
        text: text.into(),
        cursor: None,
        explicit_symbols: vec!["parse".into()],
        token_budget: 4000,
        confidence_floor: codedb_resolve::Confidence::Textual,
        memory_budget: None,
        advisory_candidates: vec![],
        memory_fragments: vec![],
        reclaim_mem: false,
        want_frontier: false,
        beliefs,
        proposed_change: None,
    }
}

#[test]
fn served_surfaces_note_cold_does_not_and_gate_is_pending_model() {
    let (dir, sha) = repo_with_panicking_fn();
    let snap = build_parent_snapshot(dir.path(), &sha).unwrap();
    let parse = *snap
        .ix
        .by_name
        .get("parse")
        .and_then(|v| v.first())
        .expect("parse");
    let touched: BTreeSet<Hash> = std::iter::once(parse).collect();

    // SERVED: inject a SymbolNote for the touched symbol (plain carrier).
    let note = Belief {
        kind: BeliefKind::SymbolNote,
        claim: "may panic: body uses `.unwrap(`".into(),
        anchor_symbols: vec![parse],
        tier: Tier::Structure,
        status: BeliefStatus::Fresh,
        est_tokens: 6,
    };
    let served_packet =
        context_for_task(&snap.os, snap.root, &req("edit parse", vec![note])).unwrap();
    let cold_packet = context_for_task(&snap.os, snap.root, &req("edit parse", vec![])).unwrap();

    let served = codedb_bench::understand_gate::symbolnote_surfacing(&served_packet, &touched);
    let cold = codedb_bench::understand_gate::symbolnote_surfacing(&cold_packet, &touched);
    assert_eq!(
        served.with_note, 1,
        "served packet carries the note for the touched symbol"
    );
    assert_eq!(cold.with_note, 0, "cold packet surfaces nothing (control)");
    // Determinism: recomputing is byte-identical.
    assert_eq!(
        served,
        codedb_bench::understand_gate::symbolnote_surfacing(&served_packet, &touched)
    );

    // Gate: PendingModel under mock; voids on a None hash.
    let cfg = codedb_bench::understand_gate::UnderstandGateConfig {
        benchmark_repo_sha: sha.clone(),
        token_budget: 4000,
        tokenizer_id: "chars/4".into(),
        editor_model: "mock".into(),
        min_served_surfacing: 1.0,
        max_cold_surfacing: 0.0,
        min_turns_saved: 0.0,
        held_out_window_ids: BTreeSet::from(["hold".into()]),
        gate_window_ids: BTreeSet::from(["w1".into()]),
    };
    let report = codedb_bench::understand_gate::UnderstandReport {
        gate_config_hash: Some(
            codedb_bench::understand_gate::understand_config_hash(&cfg).to_string(),
        ),
        served_surfacing: served.fraction(),
        cold_surfacing: cold.fraction(),
        windows: 1,
        safety: None,
    };
    assert!(codedb_bench::understand_gate::assert_understand_split_honored(&cfg).is_ok());
    assert!(
        codedb_bench::understand_gate::assert_understand_preregistration_immutable(&cfg, &report)
            .is_ok()
    );
    assert!(matches!(
        codedb_bench::understand_gate::evaluate_understand(&cfg, &report),
        codedb_bench::understand_gate::UnderstandVerdict::PendingModel(_)
    ));
    // Tamper: a report without the hash voids.
    let void = codedb_bench::understand_gate::UnderstandReport {
        gate_config_hash: None,
        ..report
    };
    assert!(
        codedb_bench::understand_gate::assert_understand_preregistration_immutable(&cfg, &void)
            .is_err()
    );
}
