//! Smoke: `codedb bench longitudinal` writes a report; `gate eval-p6` returns
//! PendingModel (exit 3) under the mock editor — never a false Pass.
use std::collections::BTreeSet;
use std::process::Command;

use codedb_bench::gate_p6::{p6_config_hash, P6GateConfig, P6Thresholds};
use codedb_bench::longitudinal::touched_windows;

fn codedb() -> Command {
    Command::new(env!("CARGO_BIN_EXE_codedb"))
}

fn synthetic_repo(commits: usize) -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    let repo = dir.path();
    let git = |a: &[&str]| {
        assert!(Command::new("git")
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

#[test]
fn bench_longitudinal_writes_report_and_gate_eval_p6_is_pending_model() {
    let dir = synthetic_repo(5);
    let repo = dir.path();

    // Pin the gate config to the repo's actual windows (divergence_min=0.0 so
    // the flat single-file mock run clears the deterministic bar → PendingModel).
    let windows = touched_windows(repo, 8, 2).unwrap();
    let gate_ids: BTreeSet<String> = windows.iter().map(|w| w.window_id.clone()).collect();
    assert!(!gate_ids.is_empty(), "need at least one window");
    let cfg = P6GateConfig {
        benchmark_repo_sha: "synthetic".into(),
        window_selection_seed: 1,
        token_budget: 4000,
        tokenizer_id: "chars/4".into(),
        editor_model: "mock".into(),
        thresholds: P6Thresholds {
            divergence_min: 0.0,
            min_windows: 1,
            min_window_len: 2,
            ..P6Thresholds::default()
        },
        held_out_window_ids: BTreeSet::from(["held-out-sentinel".into()]),
        gate_window_ids: gate_ids,
    };
    let _ = p6_config_hash(&cfg); // finite/serializable (would panic otherwise)
    let cfg_dir = tempfile::TempDir::new().unwrap();
    let cfg_path = cfg_dir.path().join("p6-gate-config.json");
    std::fs::write(&cfg_path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();

    let out_dir = tempfile::TempDir::new().unwrap();
    let out = codedb()
        .args(["bench", "longitudinal", "--repo"])
        .arg(repo)
        .args(["--min-window-len", "2", "--budget", "4000", "--out"])
        .arg(out_dir.path())
        .args(["--gate-config"])
        .arg(&cfg_path)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "bench longitudinal failed: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let report_path = out_dir.path().join("longitudinal_report.json");
    assert!(
        report_path.is_file(),
        "longitudinal_report.json must be written"
    );

    let eval = codedb()
        .args(["gate", "eval-p6", "--config"])
        .arg(&cfg_path)
        .args(["--report"])
        .arg(&report_path)
        .output()
        .unwrap();
    assert_eq!(
        eval.status.code(),
        Some(3),
        "expected PendingModel exit 3; stderr={}",
        String::from_utf8_lossy(&eval.stderr)
    );
}
