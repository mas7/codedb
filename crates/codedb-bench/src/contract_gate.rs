//! Seeded contract-frontier gate: the P2 kill-metric harness.
//!
//! Builds a synthetic cargo crate whose edit-kinds are known by construction,
//! serves the preserved/renegotiated frontier at the parent, then runs the child
//! test suite once and grades frontier correctness with
//! [`crate::metrics::score_frontier`].

use std::collections::{BTreeMap, HashMap};
use std::io::Read as _;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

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

/// Run the whole test suite at `repo` and return per-test pass/fail.
///
/// The process is polled every 10 ms; if it has not exited within `timeout` it is
/// killed and an empty map is returned (fail-closed: every guard resolves to `None`).
/// A compile failure also yields no `test … ok` lines ⇒ empty map ⇒ fail-closed.
/// Exit code is intentionally ignored (a failing test makes `cargo test` exit
/// non-zero but still emits the per-test lines we parse).
///
/// # Errors
///
/// Returns [`BenchError::Io`] if spawning the cargo process fails.
pub(crate) fn run_suite_at(
    repo: &Path,
    timeout: Duration,
) -> Result<BTreeMap<String, bool>, BenchError> {
    let mut child = Command::new("cargo")
        .arg("test")
        .current_dir(repo)
        .env("CARGO_NET_OFFLINE", "true")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(BenchError::Io)?;

    // Drain stdout and stderr in background threads so the pipe buffers never fill
    // and block the child (which would cause a deadlock on large test output).
    let mut stdout_pipe = child.stdout.take().expect("stdout piped");
    let mut stderr_pipe = child.stderr.take().expect("stderr piped");
    let stdout_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stdout_pipe.read_to_end(&mut buf);
        buf
    });
    let stderr_thread = std::thread::spawn(move || {
        let mut buf = Vec::new();
        let _ = stderr_pipe.read_to_end(&mut buf);
        buf
    });

    // Poll with timeout.
    let start = Instant::now();
    let timed_out = loop {
        match child.try_wait().map_err(BenchError::Io)? {
            Some(_status) => break false,
            None => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait(); // reap to avoid zombie
                    break true;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    };

    // Collect the output (threads finish once the child has exited / been killed).
    let stdout_bytes = stdout_thread.join().unwrap_or_default();
    let stderr_bytes = stderr_thread.join().unwrap_or_default();

    if timed_out {
        return Ok(BTreeMap::new());
    }

    let mut buf = String::new();
    buf.push_str(&String::from_utf8_lossy(&stdout_bytes));
    buf.push_str(&String::from_utf8_lossy(&stderr_bytes));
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
    let results = run_suite_at(&repo, Duration::from_secs(600))?;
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

    /// Helper: build a minimal Cargo crate at `dir` with the given `src/lib.rs` content.
    fn write_minimal_crate(dir: &std::path::Path, lib_rs: &str) {
        let cargo = "[package]\nname = \"tout\"\nversion = \"0.0.0\"\nedition = \"2021\"\n";
        std::fs::create_dir_all(dir.join("src")).unwrap();
        std::fs::write(dir.join("Cargo.toml"), cargo).unwrap();
        std::fs::write(dir.join("src/lib.rs"), lib_rs).unwrap();
    }

    /// `run_suite_at` returns an empty map when the timeout fires before the suite
    /// completes, and the seeded fixture still grades correctly under a large timeout.
    #[test]
    fn run_suite_at_timeout_is_honored() {
        // --- Part 1: tiny timeout kills cargo before it can finish ---
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("tout");
        write_minimal_crate(
            &repo,
            r#"
#[cfg(test)]
mod tests {
    #[test]
    fn slow_test() {
        std::thread::sleep(std::time::Duration::from_secs(30));
    }
}
"#,
        );
        // 1 ms is far shorter than any cargo build; process is killed immediately.
        let result = run_suite_at(&repo, Duration::from_millis(1))
            .expect("run_suite_at should not error on timeout");
        assert!(
            result.is_empty(),
            "timed-out run must return empty map (fail-closed); got {result:?}"
        );

        // --- Part 2: seeded fixture still passes under a generous timeout ---
        let scenario = SeededChange::two_case_fixture();
        let (_tmp2, seeded_repo, parent_sha) =
            build_seeded_repo(&scenario).expect("build seeded repo");
        // Check out the child (HEAD) — run_suite_at runs at whatever HEAD is in the repo.
        // build_seeded_repo leaves HEAD at the child commit, so run directly.
        let suite = run_suite_at(&seeded_repo, Duration::from_secs(600))
            .expect("run_suite_at on seeded repo");
        // The child commit keeps t_body passing; t_sig fails at runtime.
        // Either way the map must be non-empty (tests ran, not timed out).
        assert!(
            !suite.is_empty(),
            "seeded fixture must produce test results under large timeout; got empty map"
        );
        // Confirm t_body passes and t_sig fails (the seeded oracle contract).
        let t_body = suite
            .iter()
            .find(|(k, _)| k.ends_with("t_body"))
            .map(|(_, v)| *v);
        let t_sig = suite
            .iter()
            .find(|(k, _)| k.ends_with("t_sig"))
            .map(|(_, v)| *v);
        assert_eq!(
            t_body,
            Some(true),
            "t_body must pass in child (body-only change)"
        );
        assert_eq!(
            t_sig,
            Some(false),
            "t_sig must fail in child (value changed from 1 to 5)"
        );

        // Ensure parent_sha is used (suppress unused warning for the binding).
        let _ = parent_sha;
    }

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
