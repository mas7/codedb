//! Seeded contract-frontier gate: the P2 kill-metric harness.
//!
//! Builds a synthetic cargo crate whose edit-kinds are known by construction,
//! serves the preserved/renegotiated frontier at the parent, then runs the child
//! test suite once and grades frontier correctness with
//! [`crate::metrics::score_frontier`].

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Command;

use serde::{Deserialize, Serialize};

use codedb_context::context::context_for_task;
use codedb_context::contracts::{ChangeKind, EditSite, ProposedChange};
use codedb_context::packet::TaskRequest;
use codedb_resolve::Confidence;
use codedb_store::Hash;

use crate::metrics::{score_frontier, FrontierScore};
use crate::replay::BenchError;
use crate::snapshot::build_parent_snapshot;

/// A seeded change: parent files, the edited child files, and the edit sites.
pub struct SeededChange {
    /// `(repo-relative path, content)` at the parent commit.
    pub parent_files: Vec<(String, String)>,
    /// `(repo-relative path, content)` at the child commit (the applied edit).
    pub child_files: Vec<(String, String)>,
    /// `(short symbol name, change kind)` describing the seeded edit sites.
    pub edit_sites: Vec<(String, ChangeKind)>,
}

/// Result of grading one seeded change.
pub struct SeededOutcome {
    /// The frontier-correctness tally.
    pub score: FrontierScore,
}

impl SeededChange {
    /// One renegotiated (signature) break + one preserved (body) safe case, in a
    /// single crate. Each guard test covers a *non-test intermediate* that relies on
    /// an edited leaf; both changes are behaviour-only so the child always compiles.
    #[must_use]
    pub fn two_case_fixture() -> Self {
        let parent_lib = "\
pub fn x_sig() -> u32 { 1 }
pub fn mid_sig() -> u32 { let a = x_sig(); a + 10 }
pub fn y_body() -> u32 { 2 }
pub fn mid_body() -> u32 { let a = y_body(); a + 20 }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t_sig() { let v = mid_sig(); assert_eq!(v, 11); }
    #[test]
    fn t_body() { let v = mid_body(); assert_eq!(v, 22); }
}
";
        // Child: x_sig behaviour changes ⇒ t_sig (covers mid_sig→x_sig) fails at runtime.
        //        y_body body changes but keeps its value ⇒ t_body passes.
        let child_lib = "\
pub fn x_sig() -> u32 { 5 }
pub fn mid_sig() -> u32 { let a = x_sig(); a + 10 }
pub fn y_body() -> u32 { 1 + 1 }
pub fn mid_body() -> u32 { let a = y_body(); a + 20 }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t_sig() { let v = mid_sig(); assert_eq!(v, 11); }
    #[test]
    fn t_body() { let v = mid_body(); assert_eq!(v, 22); }
}
";
        let cargo = "[package]\nname = \"seed\"\nversion = \"0.0.0\"\nedition = \"2021\"\n";
        SeededChange {
            parent_files: vec![
                ("Cargo.toml".into(), cargo.into()),
                ("src/lib.rs".into(), parent_lib.into()),
            ],
            child_files: vec![("src/lib.rs".into(), child_lib.into())],
            edit_sites: vec![
                ("x_sig".into(), ChangeKind::SignatureModified),
                ("y_body".into(), ChangeKind::BodyModified),
            ],
        }
    }
}

/// Build a two-commit git repo for `scenario`, returning `(tempdir, repo, parent_sha)`.
fn build_seeded_repo(
    scenario: &SeededChange,
) -> Result<(tempfile::TempDir, std::path::PathBuf, String), BenchError> {
    let tmp = tempfile::tempdir().map_err(BenchError::Io)?;
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).map_err(BenchError::Io)?;
    let git = |args: &[&str]| -> Result<(), BenchError> {
        let ok = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .status()
            .map_err(BenchError::Io)?
            .success();
        if ok {
            Ok(())
        } else {
            Err(BenchError::Git(format!("git {args:?} failed")))
        }
    };
    let write = |files: &[(String, String)]| -> Result<(), BenchError> {
        for (p, c) in files {
            let full = repo.join(p);
            if let Some(dir) = full.parent() {
                std::fs::create_dir_all(dir).map_err(BenchError::Io)?;
            }
            std::fs::write(full, c).map_err(BenchError::Io)?;
        }
        Ok(())
    };
    git(&["init", "-q", "-b", "main"])?;
    git(&["config", "user.email", "t@e.com"])?;
    git(&["config", "user.name", "T"])?;
    write(&scenario.parent_files)?;
    git(&["add", "-A"])?;
    git(&["commit", "-q", "-m", "parent"])?;
    let parent_sha = {
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(["rev-parse", "HEAD"])
            .output()
            .map_err(BenchError::Io)?;
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    write(&scenario.child_files)?;
    git(&["add", "-A"])?;
    git(&["commit", "-q", "-m", "child"])?;
    Ok((tmp, repo, parent_sha))
}

/// Last `::`-separated segment of a name path (e.g. `seed::tests::t_sig` -> `t_sig`).
fn short_seg(name: &str) -> &str {
    name.rsplit("::").next().unwrap_or(name)
}

/// Parse libtest human output into `test path -> passed`.
fn parse_test_results(out: &str) -> BTreeMap<String, bool> {
    let mut m = BTreeMap::new();
    for line in out.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("test ") {
            if let Some((name, verdict)) = rest.rsplit_once(" ... ") {
                let passed = match verdict.trim() {
                    "ok" => true,
                    "FAILED" => false,
                    _ => continue, // ignored / measured / summary lines
                };
                m.insert(name.trim().to_owned(), passed);
            }
        }
    }
    m
}

/// Run the whole child test suite once and return per-test pass/fail.
///
/// A compile failure yields no `test … ok` lines ⇒ empty map ⇒ every guard resolves
/// to `None` (fail-closed). Exit code is intentionally ignored (a failing test makes
/// `cargo test` exit non-zero but still emits the per-test lines we parse).
fn run_suite_at_child(repo: &Path) -> Result<BTreeMap<String, bool>, BenchError> {
    let out = Command::new("cargo")
        .arg("test")
        .current_dir(repo)
        .env("CARGO_NET_OFFLINE", "true")
        .output()
        .map_err(BenchError::Io)?;
    let mut buf = String::new();
    buf.push_str(&String::from_utf8_lossy(&out.stdout));
    buf.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok(parse_test_results(&buf))
}

/// Grade one seeded change: serve the frontier at parent, run guard tests at child, score.
///
/// # Errors
/// Returns [`BenchError`] on git/store/test-runner failure. (Store errors convert via
/// the existing `impl From<StoreError> for BenchError` in `snapshot.rs`.)
pub fn run_seeded_case(scenario: &SeededChange) -> Result<SeededOutcome, BenchError> {
    let (_tmp, repo, parent_sha) = build_seeded_repo(scenario)?;

    // --- Serve the frontier at the PARENT snapshot. ---
    let snap = build_parent_snapshot(&repo, &parent_sha)?;
    let ix = &snap.ix;
    let mut edit_sites: Vec<EditSite> = Vec::new();
    for (name, kind) in &scenario.edit_sites {
        if let Some(id) = ix.by_name.get(name).and_then(|v| v.first()).copied() {
            edit_sites.push(EditSite {
                symbol: id,
                kind: *kind,
            });
        }
    }
    let req = TaskRequest {
        text: String::new(),
        cursor: None,
        explicit_symbols: vec![],
        token_budget: 8192,
        confidence_floor: Confidence::Textual,
        memory_budget: None,
        advisory_candidates: vec![],
        memory_fragments: vec![],
        reclaim_mem: false,
        want_frontier: false,
        beliefs: vec![],
        proposed_change: Some(ProposedChange { edit_sites }),
    };
    let packet = context_for_task(&snap.os, snap.root, &req)?;

    // --- Run the child suite once; build an oracle keyed by guard-test Hash. ---
    let results = run_suite_at_child(&repo)?;
    let mut oracle: HashMap<Hash, bool> = HashMap::new();
    for c in &packet.contracts {
        if let (Some(g), Some(name)) = (c.guard_test, c.guard_test_name_path.as_ref()) {
            let key = short_seg(name);
            if let Some((_, passed)) = results.iter().find(|(path, _)| short_seg(path) == key) {
                oracle.insert(g, *passed);
            }
        }
    }
    let score = score_frontier(&packet.contracts, &|g: &Hash| oracle.get(g).copied());
    Ok(SeededOutcome { score })
}

/// Pre-registered thresholds for the P2 frontier gate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrontierGateConfig {
    /// Minimum preserved-precision. Fail-closed: default `1.0` (no firewall may break).
    pub preserved_precision_min: f32,
    /// Minimum renegotiated-recall. Default `0.90`.
    pub renegotiated_recall_min: f32,
    /// Minimum scored actual breaks required for an admissible (non-vacuous) run.
    pub min_actual_breaks: u32,
}

impl Default for FrontierGateConfig {
    fn default() -> Self {
        Self {
            preserved_precision_min: 1.0,
            renegotiated_recall_min: 0.90,
            min_actual_breaks: 1,
        }
    }
}

/// The frontier-gate verdict (mirrors the `codedb_freshsim` verdict shape).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrontierVerdict {
    /// Preserved-precision and renegotiated-recall both clear their thresholds.
    Continue,
    /// A threshold failed — the frontier is not trustworthy for online serving.
    OfflineOnly,
    /// Too few scored breaks to decide (vacuous / underpowered).
    Inconclusive,
}

/// Apply the frozen decision rule to a [`FrontierScore`].
///
/// Fail-closed precedence: any preserved violation (precision below `min`) is a hard
/// `OfflineOnly`; then insufficient breaks ⇒ `Inconclusive`; then recall below `min`
/// ⇒ `OfflineOnly`; else `Continue`.
#[must_use]
pub fn evaluate_frontier_gate(
    m: &FrontierScore,
    cfg: &FrontierGateConfig,
) -> (FrontierVerdict, Vec<String>) {
    let mut reasons = Vec::new();
    let precision = m.preserved_precision();
    let recall = m.renegotiated_recall();

    let precision_ok = precision + 1e-6 >= cfg.preserved_precision_min;
    reasons.push(format!(
        "{}: preserved_precision={:.4} (safe={}, violations={}) min={:.2}",
        if precision_ok { "PASS" } else { "FAIL" },
        precision,
        m.preserved_safe,
        m.preserved_violations,
        cfg.preserved_precision_min,
    ));
    if !precision_ok {
        return (FrontierVerdict::OfflineOnly, reasons);
    }

    if m.actual_breaks < cfg.min_actual_breaks {
        reasons.push(format!(
            "INCONCLUSIVE: actual_breaks={} < min_actual_breaks={}",
            m.actual_breaks, cfg.min_actual_breaks,
        ));
        return (FrontierVerdict::Inconclusive, reasons);
    }

    let recall_ok = recall + 1e-6 >= cfg.renegotiated_recall_min;
    reasons.push(format!(
        "{}: renegotiated_recall={:.4} (caught={}/{}) min={:.2}",
        if recall_ok { "PASS" } else { "FAIL" },
        recall,
        m.renegotiated_caught,
        m.actual_breaks,
        cfg.renegotiated_recall_min,
    ));
    if !recall_ok {
        return (FrontierVerdict::OfflineOnly, reasons);
    }
    (FrontierVerdict::Continue, reasons)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_signature_break_is_caught_body_change_is_safe() {
        let scenario = SeededChange::two_case_fixture();
        let outcome = run_seeded_case(&scenario).expect("run seeded case");
        // Fail-closed: no preserved firewall may actually break.
        assert_eq!(
            outcome.score.preserved_violations, 0,
            "a Preserved firewall broke: {:?}",
            outcome.score
        );
        assert!(outcome.score.preserved_precision() >= 1.0);
        // The renegotiated break must be caught.
        assert!(
            outcome.score.renegotiated_caught >= 1,
            "the signature break must be served as Renegotiated: {:?}",
            outcome.score
        );
        assert!(outcome.score.renegotiated_recall() >= 0.90);
    }

    #[test]
    fn gate_passes_on_perfect_precision_and_full_recall() {
        let m = FrontierScore {
            preserved_safe: 3,
            preserved_violations: 0,
            renegotiated_caught: 2,
            actual_breaks: 2,
        };
        let (v, _r) = evaluate_frontier_gate(&m, &FrontierGateConfig::default());
        assert_eq!(v, FrontierVerdict::Continue);
    }

    #[test]
    fn gate_fails_closed_on_any_preserved_violation() {
        let m = FrontierScore {
            preserved_safe: 9,
            preserved_violations: 1,
            renegotiated_caught: 5,
            actual_breaks: 6,
        };
        let (v, r) = evaluate_frontier_gate(&m, &FrontierGateConfig::default());
        assert_eq!(v, FrontierVerdict::OfflineOnly);
        assert!(r.iter().any(|s| s.contains("preserved_precision")));
    }

    #[test]
    fn gate_fails_on_low_recall() {
        let m = FrontierScore {
            preserved_safe: 4,
            preserved_violations: 0,
            renegotiated_caught: 1,
            actual_breaks: 4,
        };
        let (v, _r) = evaluate_frontier_gate(&m, &FrontierGateConfig::default());
        assert_eq!(v, FrontierVerdict::OfflineOnly); // recall 0.25 < 0.90
    }

    #[test]
    fn gate_inconclusive_when_no_breaks() {
        let m = FrontierScore {
            preserved_safe: 2,
            preserved_violations: 0,
            renegotiated_caught: 0,
            actual_breaks: 0,
        };
        let (v, _r) = evaluate_frontier_gate(&m, &FrontierGateConfig::default());
        assert_eq!(v, FrontierVerdict::Inconclusive);
    }
}
