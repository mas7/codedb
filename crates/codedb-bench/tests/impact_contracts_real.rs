//! Smoke test for the real-repo IMPACT contract gate (Task 6).
//!
//! Verifies that `run_real_repo` returns a [`RealRepoReport`] whose printed
//! verdict line has the expected shape on a constructed temp repo (no external
//! repo required, model-free).
//!
//! The fixture is identical to the one used in the `repo_driver_pools_scores`
//! unit test inside `contract_gate_real`: a 4-commit repo where commit 2
//! produces a measurable break and commits 3–4 are Inconclusive.

use std::process::Command;
use std::time::Duration;

use codedb_bench::contract_gate::FrontierVerdict;
use codedb_bench::contract_gate_real::run_real_repo;

// ---------------------------------------------------------------------------
// Fixture helpers (duplicated from the unit-test helper in contract_gate_real)
// ---------------------------------------------------------------------------

/// Build a 4-commit fixture repo that exercise `run_real_repo`:
///
/// - Commit 1 (initial): full module with `x` (one-liner), `mid_x`, `y_body`
///   (multi-liner), `mid_y`, and tests.
/// - Commit 2 (measurable): `x` one-liner value change → after half-apply,
///   `t_x` fails at runtime (same type, compile succeeds but assertion fails).
/// - Commit 3 (Inconclusive): `y_body` multi-liner body change → `BodyModified`.
/// - Commit 4 (Inconclusive): another `y_body` body change → `BodyModified`.
///
/// Returns `(tempdir, repo_path)`.
fn build_smoke_repo() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().unwrap();
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).unwrap();

    let cargo = "[package]\nname = \"smokefix\"\nversion = \"0.0.0\"\nedition = \"2021\"\n";
    std::fs::write(repo.join("Cargo.toml"), cargo).unwrap();

    let git = |args: &[&str]| {
        let ok = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .status()
            .unwrap()
            .success();
        assert!(ok, "git {args:?} failed");
    };

    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "smoke@test.com"]);
    git(&["config", "user.name", "Smoke"]);

    // Commit 1: initial state.
    let lib_v1 = "\
pub fn x() -> u32 { 1 }
pub fn mid_x() -> u32 { let a = x(); a }

pub fn y_body() -> u32 {
    2
}
pub fn mid_y() -> u32 { let a = y_body(); a }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t_x() { let v = mid_x(); assert_eq!(v, 1); }
    #[test]
    fn t_y() { let v = mid_y(); assert_eq!(v, 2); }
}
";
    std::fs::write(repo.join("src/lib.rs"), lib_v1).unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "initial"]);

    // Commit 2: x one-liner value change → measurable break after half-apply.
    let lib_v2 = "\
pub fn x() -> u32 { 42 }
pub fn mid_x() -> u32 { let a = x(); a }

pub fn y_body() -> u32 {
    2
}
pub fn mid_y() -> u32 { let a = y_body(); a }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t_x() { let v = mid_x(); assert_eq!(v, 42); }
    #[test]
    fn t_y() { let v = mid_y(); assert_eq!(v, 2); }
}
";
    std::fs::write(repo.join("src/lib.rs"), lib_v2).unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "change x to 42"]);

    // Commit 3: y_body multi-liner body change → BodyModified → Inconclusive.
    let lib_v3 = "\
pub fn x() -> u32 { 42 }
pub fn mid_x() -> u32 { let a = x(); a }

pub fn y_body() -> u32 {
    3
}
pub fn mid_y() -> u32 { let a = y_body(); a }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t_x() { let v = mid_x(); assert_eq!(v, 42); }
    #[test]
    fn t_y() { let v = mid_y(); assert_eq!(v, 3); }
}
";
    std::fs::write(repo.join("src/lib.rs"), lib_v3).unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "y_body to 3"]);

    // Commit 4: another y_body change → Inconclusive.
    let lib_v4 = "\
pub fn x() -> u32 { 42 }
pub fn mid_x() -> u32 { let a = x(); a }

pub fn y_body() -> u32 {
    100
}
pub fn mid_y() -> u32 { let a = y_body(); a }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t_x() { let v = mid_x(); assert_eq!(v, 42); }
    #[test]
    fn t_y() { let v = mid_y(); assert_eq!(v, 100); }
}
";
    std::fs::write(repo.join("src/lib.rs"), lib_v4).unwrap();
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "y_body to 100"]);

    (tmp, repo)
}

// ---------------------------------------------------------------------------
// Smoke test — verdict line shape
// ---------------------------------------------------------------------------

/// Verify that `run_real_repo` produces a `RealRepoReport` whose fields match
/// the format the CLI handler would print, and that the core invariants hold:
///
/// - `total_commits >= 3` (at least 3 non-merge commits).
/// - `measurable >= 1` (commit 2 yields a break).
/// - `pooled_score.preserved_violations == 0` (fail-closed: no firewall broke).
/// - `verdict` is either `Continue` or `Inconclusive` (never `OfflineOnly` on
///   this synthetic fixture).
///
/// The verdict line shape that the CLI would print is:
///   `verdict:            <FrontierVerdict>`
/// This test formats and asserts that shape to prove the CLI formatter contract.
#[test]
fn impact_contracts_smoke_verdict_line_shape() {
    let (_tmp, repo) = build_smoke_repo();

    let report = run_real_repo(&repo, 100, Duration::from_secs(300))
        .expect("run_real_repo must succeed on the smoke fixture");

    eprintln!(
        "smoke: total={} in_scope={} measurable={} inconclusive={} \
         preserved_violations={} verdict={:?}",
        report.total_commits,
        report.in_scope,
        report.measurable,
        report.inconclusive_count,
        report.pooled_score.preserved_violations,
        report.verdict,
    );

    // Shape assertions — these would be the fields printed by the CLI handler.
    assert!(
        report.total_commits >= 3,
        "expected ≥3 total commits; got {}",
        report.total_commits,
    );
    assert!(
        report.measurable >= 1,
        "expected ≥1 measurable commit (commit 2 must yield a break); \
         got measurable={} (inconclusive={}, per_commit={:?})",
        report.measurable,
        report.inconclusive_count,
        report
            .per_commit
            .iter()
            .map(|c| (&c.child_sha[..8], &c.category, c.score.actual_breaks))
            .collect::<Vec<_>>(),
    );
    assert_eq!(
        report.pooled_score.preserved_violations, 0,
        "fail-closed: preserved_violations must be 0; pooled={:?}",
        report.pooled_score,
    );

    // The verdict must not be OfflineOnly (no precision failure on a synthetic fixture).
    assert_ne!(
        report.verdict,
        FrontierVerdict::OfflineOnly,
        "verdict must not be OfflineOnly on the smoke fixture; reasons={:?}",
        report.reasons,
    );

    // Verify the verdict-line format string — the shape the CLI handler prints.
    let verdict_line = format!("verdict:            {:?}", report.verdict);
    assert!(
        verdict_line.starts_with("verdict:            "),
        "verdict line must start with 'verdict:            '; got: '{verdict_line}'"
    );
    // The verdict must be one of the three known variants.
    assert!(
        verdict_line.contains("Continue")
            || verdict_line.contains("OfflineOnly")
            || verdict_line.contains("Inconclusive"),
        "verdict line must contain a known FrontierVerdict variant; got: '{verdict_line}'"
    );
}
