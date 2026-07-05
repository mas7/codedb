//! P6 KILL-metric: the longitudinal served-vs-cold instrument is deterministic
//! and admissible (byte-identical report; gate voids on tamper; PendingModel
//! under the mock editor).

use std::collections::BTreeSet;
use std::process::Command as Cmd;
use std::time::Duration;

use codedb_bench::edit_stage::MockEditor;
use codedb_bench::gate_p6::{
    assert_p6_preregistration_immutable, assert_p6_split_honored, evaluate_p6, p6_config_hash,
    P6GateConfig, P6Thresholds, P6Verdict,
};
use codedb_bench::longitudinal::{run_longitudinal, touched_windows, LongitudinalConfig};

fn repo_touching_one_file(commits: usize) -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    let repo = dir.path();
    let git = |a: &[&str]| {
        assert!(Cmd::new("git")
            .arg("-C")
            .arg(repo)
            .args(a)
            .status()
            .unwrap()
            .success())
    };
    git(&["init", "-b", "main"]);
    git(&["config", "user.email", "t@e.com"]);
    git(&["config", "user.name", "T"]);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    for i in 0..commits {
        std::fs::write(
            repo.join("src/lib.rs"),
            format!("/// f\npub fn compute() -> u32 {{ {i} }}\n"),
        )
        .unwrap();
        git(&["add", "."]);
        git(&[
            "commit",
            "-m",
            &format!("update compute constant to iteration {i}"),
        ]);
    }
    dir
}

fn cfg_for(
    repo: &std::path::Path,
    hash: Option<String>,
    allow: Option<BTreeSet<String>>,
) -> LongitudinalConfig {
    LongitudinalConfig {
        repo: repo.to_path_buf(),
        max_windows: 8,
        min_window_len: 2,
        budget: 4000,
        mem_budget: Some(600),
        seeds: 1,
        test_timeout: Duration::from_secs(30),
        gate_config_hash: hash,
        gate_window_ids: allow,
    }
}

#[test]
fn longitudinal_report_is_byte_identical_across_two_runs() {
    let dir = repo_touching_one_file(4);
    let editor = MockEditor::returning("");
    let out1 = tempfile::TempDir::new().unwrap();
    let out2 = tempfile::TempDir::new().unwrap();
    run_longitudinal(&cfg_for(dir.path(), None, None), &editor, out1.path()).unwrap();
    run_longitudinal(&cfg_for(dir.path(), None, None), &editor, out2.path()).unwrap();
    let a = std::fs::read(out1.path().join("longitudinal_report.json")).unwrap();
    let b = std::fs::read(out2.path().join("longitudinal_report.json")).unwrap();
    assert_eq!(
        a, b,
        "longitudinal_report.json must be byte-identical across runs"
    );
}

#[test]
fn gate_voids_on_none_hash_and_split_violations() {
    let dir = repo_touching_one_file(4);
    let windows = touched_windows(dir.path(), 8, 2).unwrap();
    let gate_ids: BTreeSet<String> = windows.iter().map(|w| w.window_id.clone()).collect();
    assert!(!gate_ids.is_empty(), "need at least one window");

    let cfg = P6GateConfig {
        benchmark_repo_sha: "synthetic".into(),
        window_selection_seed: 1,
        token_budget: 4000,
        tokenizer_id: "chars/4".into(),
        editor_model: "mock".into(),
        thresholds: P6Thresholds {
            min_windows: 1,
            min_window_len: 2,
            ..P6Thresholds::default()
        },
        held_out_window_ids: BTreeSet::from(["held-out-sentinel".into()]),
        gate_window_ids: gate_ids.clone(),
    };
    assert!(assert_p6_split_honored(&cfg).is_ok());

    // A report produced WITHOUT the hash must VOID.
    let editor = MockEditor::returning("");
    let out_none = tempfile::TempDir::new().unwrap();
    let rep_none = run_longitudinal(
        &cfg_for(dir.path(), None, Some(gate_ids.clone())),
        &editor,
        out_none.path(),
    )
    .unwrap();
    assert!(assert_p6_preregistration_immutable(&cfg, &rep_none).is_err());

    // Non-disjoint split must VOID.
    let mut bad = cfg.clone();
    if let Some(w) = gate_ids.iter().next() {
        bad.held_out_window_ids.insert(w.clone());
    }
    assert!(assert_p6_split_honored(&bad).is_err());
}

#[test]
fn admissible_mock_run_is_pending_model_not_pass() {
    let dir = repo_touching_one_file(5);
    let windows = touched_windows(dir.path(), 8, 2).unwrap();
    let gate_ids: BTreeSet<String> = windows.iter().map(|w| w.window_id.clone()).collect();

    // Loosen ONLY divergence (the single-file window has file-set divergence 0);
    // slope bars stay at default 0.0 (flat slopes == 0.0 satisfy them). All
    // FINITE — INFINITY/NAN would panic p6_config_hash.
    let cfg = P6GateConfig {
        benchmark_repo_sha: "synthetic".into(),
        window_selection_seed: 1,
        token_budget: 4000,
        tokenizer_id: "chars/4".into(),
        editor_model: "mock".into(),
        thresholds: P6Thresholds {
            divergence_min: 0.0,
            silent_regression_max: 1.0,
            min_windows: 1,
            min_window_len: 2,
            ..P6Thresholds::default()
        },
        held_out_window_ids: BTreeSet::from(["held-out-sentinel".into()]),
        gate_window_ids: gate_ids.clone(),
    };
    let hash = p6_config_hash(&cfg).to_string();

    let editor = MockEditor::returning("");
    let out = tempfile::TempDir::new().unwrap();
    let rep = run_longitudinal(
        &cfg_for(dir.path(), Some(hash), Some(gate_ids)),
        &editor,
        out.path(),
    )
    .unwrap();

    assert!(assert_p6_split_honored(&cfg).is_ok());
    assert!(
        assert_p6_preregistration_immutable(&cfg, &rep).is_ok(),
        "hash-stamped, in-set report must be admissible"
    );
    assert!(
        matches!(evaluate_p6(&cfg, &rep), P6Verdict::PendingModel(_)),
        "a mock run must never yield a false Pass"
    );
}
