//! Smoke tests for [`run_benchmark`] (Task 6).
//!
//! These tests use a synthetic git repo (a minimal Cargo crate with ≥1 commit
//! that changes a `.rs` fn and has tests).  They verify:
//!
//! - `report.json` and `per_task.json` are written to the out directory.
//! - The report contains records for all three arms (`codedb`, `baseline`,
//!   `baseline-fn`).
//! - `report.overall` maps contain all three arm keys.
//! - `render_table` produces a non-empty string.
//!
//! **Reproducibility test:** two `run_benchmark` calls on identical inputs
//! produce byte-identical `report.json`.

use std::process::Command as Cmd;
use std::time::Duration;

use codedb_bench::{
    edit_stage::MockEditor,
    report::{render_table, Report},
    run::{run_benchmark, RunConfig},
};
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Synthetic repo helpers
// ---------------------------------------------------------------------------

fn make_git_repo() -> (TempDir, std::path::PathBuf) {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().to_path_buf();

    let run = |args: &[&str]| {
        let status = Cmd::new("git")
            .arg("-C")
            .arg(&path)
            .args(args)
            .status()
            .expect("git");
        assert!(status.success(), "git {args:?} failed");
    };

    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test"]);

    (dir, path)
}

/// Write files and create a commit; returns the HEAD SHA.
fn write_commit(repo: &std::path::Path, files: &[(&str, &str)], message: &str) -> String {
    for (name, content) in files {
        if let Some(parent) = std::path::Path::new(name).parent() {
            std::fs::create_dir_all(repo.join(parent)).expect("mkdir");
        }
        std::fs::write(repo.join(name), content).expect("write");
    }
    let out = |args: &[&str]| {
        Cmd::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .expect("git")
    };
    let add = out(&["add", "."]);
    assert!(add.status.success(), "git add failed");
    let commit = out(&["commit", "-m", message]);
    assert!(
        commit.status.success(),
        "git commit failed: {}",
        String::from_utf8_lossy(&commit.stderr)
    );
    let sha = out(&["rev-parse", "HEAD"]);
    String::from_utf8(sha.stdout)
        .expect("utf8")
        .trim()
        .to_owned()
}

/// Build a synthetic Cargo crate repo with:
/// - Commit 1 (root): `src/lib.rs` + `Cargo.toml` with a function and a failing test.
/// - Commit 2: modifies the function body so the test passes.
///
/// Returns `(TempDir, repo_path)`.  The `TempDir` must stay alive.
fn build_synthetic_repo() -> (TempDir, std::path::PathBuf) {
    let (dir, repo) = make_git_repo();

    // Commit 1: minimal Cargo crate with a failing test.
    write_commit(
        &repo,
        &[
            (
                "Cargo.toml",
                "[package]\nname = \"bench-smoke\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
            ),
            (
                "src/lib.rs",
                concat!(
                    "/// Compute the answer.\n",
                    "pub fn compute_answer() -> u32 { 0 }\n",
                    "\n",
                    "#[cfg(test)]\n",
                    "mod tests {\n",
                    "    use super::*;\n",
                    "    #[test]\n",
                    "    fn check_answer() {\n",
                    "        assert_eq!(compute_answer(), 42);\n",
                    "    }\n",
                    "}\n",
                ),
            ),
        ],
        "add initial compute_answer function with test suite",
    );

    // Commit 2: fix the function so tests pass.
    write_commit(
        &repo,
        &[(
            "src/lib.rs",
            concat!(
                "/// Compute the answer.\n",
                "pub fn compute_answer() -> u32 { 42 }\n",
                "\n",
                "#[cfg(test)]\n",
                "mod tests {\n",
                "    use super::*;\n",
                "    #[test]\n",
                "    fn check_answer() {\n",
                "        assert_eq!(compute_answer(), 42);\n",
                "    }\n",
                "}\n",
            ),
        )],
        "fix compute_answer to return the correct value",
    );

    (dir, repo)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_run_cfg(repo: &std::path::Path) -> RunConfig {
    RunConfig {
        repo: repo.to_path_buf(),
        max_tasks: 1,
        budget: 4_000,
        seeds: 1,
        // Short timeout: the mock editor returns an empty/malformed patch so
        // `git apply` fails instantly; `cargo test` is never invoked.
        test_timeout: Duration::from_secs(30),
        gate_config_hash: None,
        gate_task_ids: None,
    }
}

// ---------------------------------------------------------------------------
// Smoke test: files written, three arms present, render_table non-empty
// ---------------------------------------------------------------------------

#[test]
fn smoke_report_files_written_and_three_arms() {
    let (dir, repo) = build_synthetic_repo();
    let out_dir = dir.path().join("bench-out");
    let editor = MockEditor::returning(""); // empty patch → git apply fails fast

    let report = run_benchmark(&make_run_cfg(&repo), &editor, None, &out_dir)
        .expect("run_benchmark must succeed on synthetic repo");

    // -- Files written -------------------------------------------------------
    assert!(
        out_dir.join("report.json").exists(),
        "report.json must be written"
    );
    assert!(
        out_dir.join("per_task.json").exists(),
        "per_task.json must be written"
    );

    // -- All three arms in overall -------------------------------------------
    assert!(
        report.overall.contains_key("codedb"),
        "overall must contain 'codedb'"
    );
    assert!(
        report.overall.contains_key("baseline"),
        "overall must contain 'baseline'"
    );
    assert!(
        report.overall.contains_key("baseline-fn"),
        "overall must contain 'baseline-fn'"
    );

    // -- Per-task records for all three arms ---------------------------------
    let arm_names: Vec<&str> = report.per_task.iter().map(|r| r.arm.as_str()).collect();
    assert!(
        arm_names.contains(&"codedb"),
        "per_task must contain codedb record; got: {arm_names:?}"
    );
    assert!(
        arm_names.contains(&"baseline"),
        "per_task must contain baseline record; got: {arm_names:?}"
    );
    assert!(
        arm_names.contains(&"baseline-fn"),
        "per_task must contain baseline-fn record; got: {arm_names:?}"
    );

    // -- render_table non-empty ----------------------------------------------
    let table = render_table(&report);
    assert!(
        !table.is_empty(),
        "render_table must return a non-empty string"
    );
    assert!(table.contains("Overall"), "table must contain 'Overall'");
    assert!(
        table.contains("codedb"),
        "table must contain arm name 'codedb'"
    );

    // P1: the codedb arm records the frontier_surfaced field (deterministic).
    for rec in report.per_task.iter().filter(|r| r.arm == "codedb") {
        // Field exists and is a plain bool; presence is the compile-time guarantee.
        let _ = rec.frontier_surfaced;
    }
    // Aggregate exposes the frontier surfacing count for the codedb arm.
    let codedb_agg = report.overall.get("codedb").expect("codedb overall");
    assert!(codedb_agg.frontier_surfacing_count <= codedb_agg.n_tasks as u32);

    drop(dir);
}

// ---------------------------------------------------------------------------
// Reproducibility test: two calls produce byte-identical report.json
// ---------------------------------------------------------------------------

#[test]
fn reproducibility_byte_identical_report_json() {
    let (dir, repo) = build_synthetic_repo();
    let out1 = dir.path().join("out1");
    let out2 = dir.path().join("out2");
    let editor = MockEditor::returning("");

    let cfg = make_run_cfg(&repo);

    run_benchmark(&cfg, &editor, None, &out1).expect("first run_benchmark");
    run_benchmark(&cfg, &editor, None, &out2).expect("second run_benchmark");

    let json1 = std::fs::read(out1.join("report.json")).expect("read out1/report.json");
    let json2 = std::fs::read(out2.join("report.json")).expect("read out2/report.json");

    // Sanity: both are valid JSON deserializing to Report.
    let _: Report = serde_json::from_slice(&json1).expect("out1/report.json must be valid Report");
    let _: Report = serde_json::from_slice(&json2).expect("out2/report.json must be valid Report");

    assert_eq!(
        json1, json2,
        "report.json must be byte-identical across two runs on the same inputs"
    );

    drop(dir);
}
