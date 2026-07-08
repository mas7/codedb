//! Driver-level TDD test for the model-free IMPACT sweep
//! ([`codedb_bench::sweep_impact::run_impact_sweep`]).
//!
//! Builds the same two-file blast fixture used by `impact_recall.rs`
//! (`src/a.rs::caller` calls `src/b.rs::target`, child commit changes `target`),
//! runs the full driver over it, and asserts:
//!
//! * the codedb arm's depth-1 `blast_recall` is `> 0` and strictly greater than
//!   its depth-0 `blast_recall` (the graph earns its keep — the LOCATE-B1
//!   rematch, proved end-to-end through the driver, not just the arm function);
//! * the grep arm is computed (a `namegrep-caller` aggregate exists);
//! * the emitted table names both arms and states the interpretation caveat.
//!
//! This exercises the SAME task enumeration the sweep uses in production: the
//! child commit is a real in-scope replay task built by `build_task`, so the
//! driver walks the identical `selected_commits → build_task → ground_truth`
//! path as `bench run`.

use std::path::Path;
use std::process::Command as Cmd;

use codedb_bench::impact_report::ImpactReport;
use codedb_bench::sweep_impact::{
    render_impact_table, run_impact_sweep, ImpactSweepConfig, ARM_CODEDB, ARM_GREP,
};

// ---------------------------------------------------------------------------
// Repo fixture helpers (mirrors impact_recall.rs::setup_impact_repo)
// ---------------------------------------------------------------------------

fn make_repo() -> (tempfile::TempDir, std::path::PathBuf) {
    let dir = tempfile::TempDir::new().expect("tempdir");
    let path = dir.path().to_path_buf();
    let run = |args: &[&str]| {
        assert!(
            Cmd::new("git")
                .arg("-C")
                .arg(&path)
                .args(args)
                .status()
                .expect("git")
                .success(),
            "git {args:?} failed"
        );
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test"]);
    (dir, path)
}

fn write_commit(repo: &Path, files: &[(&str, &str)], message: &str) -> String {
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
    assert!(out(&["add", "."]).status.success());
    let commit = out(&["commit", "-m", message]);
    assert!(
        commit.status.success(),
        "commit failed: {}",
        String::from_utf8_lossy(&commit.stderr)
    );
    let sha = out(&["rev-parse", "HEAD"]);
    String::from_utf8(sha.stdout)
        .expect("utf8")
        .trim()
        .to_owned()
}

/// Build the two-file blast fixture as a two-commit repo.
///
/// The child commit changes `src/b.rs` (the seed — `target`'s body is modified,
/// so `target` is the sole changed parent symbol) and APPENDS a brand-new
/// function to `src/a.rs`. The appended code is a pure addition, so it maps to no
/// parent symbol: `src/a.rs` lands in `gt_files` but NOT in `seed_files`, making
/// it the observed cross-file ripple. Because the parent graph already carries a
/// `caller → target` Calls edge, the codedb upstream frontier at depth ≥ 1
/// recovers `src/a.rs`; at depth 0 it recovers nothing. That asymmetry is exactly
/// what the driver-level test asserts.
fn setup_blast_repo() -> (tempfile::TempDir, std::path::PathBuf) {
    let (dir, repo) = make_repo();

    // Parent: three files, a cross-file Calls edge caller → target.
    write_commit(
        &repo,
        &[
            ("src/lib.rs", "pub mod a;\npub mod b;\n"),
            ("src/b.rs", "/// The target function.\npub fn target() {}\n"),
            (
                "src/a.rs",
                "use crate::b::target;\n/// Calls target.\npub fn caller() { target(); }\n",
            ),
        ],
        "add target and caller for the blast fixture",
    );

    // Child: modify target's body (the sole changed parent symbol → seed) AND
    // append a NEW function to src/a.rs (a pure addition → src/a.rs is in gt_files
    // but not seed_files → the ripple).
    write_commit(
        &repo,
        &[
            (
                "src/b.rs",
                "/// The target function (updated).\npub fn target() { let _ = 1; }\n",
            ),
            (
                "src/a.rs",
                "use crate::b::target;\n/// Calls target.\npub fn caller() { target(); }\n\n/// Newly added helper.\npub fn helper() -> u32 { 7 }\n",
            ),
        ],
        "update target and add a helper alongside for throughput",
    );

    (dir, repo)
}

// ---------------------------------------------------------------------------
// Per-(arm, depth) mean over the flat per_task slice (skipping None).
// ---------------------------------------------------------------------------

fn mean_at(report: &ImpactReport, arm: &str, depth: u32) -> Option<f64> {
    let mut sum = 0.0f64;
    let mut n = 0usize;
    for r in &report.per_task {
        if r.arm == arm && r.depth == depth {
            if let Some(v) = r.blast_recall {
                sum += f64::from(v);
                n += 1;
            }
        }
    }
    if n == 0 {
        None
    } else {
        Some(sum / n as f64)
    }
}

// ---------------------------------------------------------------------------
// The driver-level test.
// ---------------------------------------------------------------------------

/// The driver, run over the two-file blast fixture, must produce a report where
/// the codedb arm's depth-1 blast_recall is `> 0` and `> depth-0`, and the grep
/// arm is computed.
#[test]
fn driver_produces_depth1_gt_depth0_and_computes_grep() {
    let (_dir, repo) = setup_blast_repo();

    let cfg = ImpactSweepConfig::new(repo.clone(), 5, vec![0, 1, 2]);
    let result = run_impact_sweep(&cfg).expect("impact sweep must succeed on the fixture");

    // The child commit is the single in-scope replay task with a non-empty ripple.
    assert_eq!(
        result.n_total, 1,
        "exactly one in-scope replay task expected; got n_total={}",
        result.n_total
    );
    assert_eq!(
        result.n_scored, 1,
        "the task's ripple (src/a.rs) must be non-empty; got n_scored={}",
        result.n_scored
    );

    // codedb depth-0 vs depth-1.
    let d0 = mean_at(&result.report, ARM_CODEDB, 0)
        .expect("codedb depth-0 must have a scored sample on the fixture");
    let d1 = mean_at(&result.report, ARM_CODEDB, 1)
        .expect("codedb depth-1 must have a scored sample on the fixture");

    assert!(
        d1 > 0.0,
        "codedb depth-1 blast_recall must be > 0 (it should recover src/a.rs); got {d1}"
    );
    assert!(
        d1 > d0,
        "codedb depth-1 ({d1}) must beat depth-0 ({d0}) — the graph must earn its keep"
    );
    // On this fixture depth 0 finds nothing (seeds never emit themselves).
    assert!(
        (d0 - 0.0).abs() < 1e-9,
        "codedb depth-0 must be 0 on the fixture (no hops); got {d0}"
    );

    // The grep arm must be present in the aggregate (computed, not skipped).
    assert!(
        result.report.by_arm.contains_key(ARM_GREP),
        "grep arm ({ARM_GREP}) must be aggregated; keys: {:?}",
        result.report.by_arm.keys().collect::<Vec<_>>()
    );

    // The rendered table must name both arms and carry the interpretation caveat.
    let table = render_impact_table(std::slice::from_ref(&result));
    assert!(
        table.contains("grep") && table.contains("codedb@d1"),
        "table must have grep + codedb depth columns; got:\n{table}"
    );
    assert!(
        table.contains("codedb/grep ratio") || table.contains("ratio"),
        "table must expose the codedb/grep ratio; got:\n{table}"
    );
    assert!(
        table.to_lowercase().contains("not interpretable")
            || table.to_lowercase().contains("bundle"),
        "table header must state absolute recall is not interpretable; got:\n{table}"
    );
}
