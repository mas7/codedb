//! Inner-loop feedback: distill a finished task's outcome into a verified
//! `FailureFact` and deposit it, so a later task at the same site is warned (P5).
//!
//! This is the "verified beliefs fed back" step of the engineering inner loop:
//! `d/e/f` (the agentic edit + verify) produces an [`EditOutcome`]; when the task
//! broke a test and then recovered it (an R1 repeat-hazard), we anchor a
//! `FailureFact` to the edited sites + the catching test and deposit it. The
//! belief is then served fresh-or-silent by `a/b/c` (LOCATE/UNDERSTAND/IMPACT).
//!
//! Model-gated: only the multi-turn agentic editor produces `recovered_tests`; a
//! one-shot editor recovers nothing, so `distill_failure` returns `None` and this
//! is a no-op.

use std::collections::BTreeSet;
use std::path::Path;

use anyhow::Context;
use codedb_bench::edit_stage::EditOutcome;
use codedb_context::packet::TaskRequest;
use codedb_extract::extract_commit;
use codedb_memory::belief::Belief;
use codedb_memory::belief_context::context_for_task_with_beliefs;
use codedb_memory::belief_log::load_beliefs;
use codedb_memory::failure::{deposit_failure_fact, distill_failure, TaskOutcome};
use codedb_query::index::Indexes;
use codedb_resolve::{resolve_snapshot, Confidence, ResolveOpts};
use codedb_store::{read_current, Hash, ObjectStore};

/// Distill an [`EditOutcome`] into a `FailureFact` and deposit it, if it is an R1
/// repeat-hazard (the task passed after recovering a test it had broken).
///
/// Hazard sites are the symbols defined in the edited files; the catching tests
/// are the recovered test names resolved to test symbols (by leaf name). Returns
/// the deposited belief, or `None` for an R2 fumble (nothing recovered, the task
/// did not pass, or nothing resolvable to anchor).
///
/// # Errors
/// Returns an error if the belief log cannot be written.
pub fn record_failure_lesson(
    outcome: &EditOutcome,
    ix: &Indexes,
    store: &ObjectStore,
    store_root: &Path,
    claim: &str,
) -> anyhow::Result<Option<Belief>> {
    // Hazard sites = every symbol defined in an edited file (deterministic order).
    let edited_file_ids: Vec<Hash> = outcome
        .edited_files
        .iter()
        .filter_map(|p| ix.path_to_file.get(p).copied())
        .collect();
    let mut edit_sites: Vec<Hash> = ix
        .symbols
        .iter()
        .filter(|(_, sym)| edited_file_ids.contains(&sym.file))
        .map(|(id, _)| *id)
        .collect();
    edit_sites.sort_unstable();
    edit_sites.dedup();

    // Catching tests = recovered test names resolved to symbols by leaf name.
    let mut tests_recovered: Vec<Hash> = outcome
        .recovered_tests
        .iter()
        .filter_map(|name| {
            let leaf = name.rsplit("::").next().unwrap_or(name);
            ix.by_name.get(leaf).and_then(|hits| hits.first()).copied()
        })
        .collect();
    tests_recovered.sort_unstable();
    tests_recovered.dedup();

    let task = TaskOutcome {
        passed: outcome.passed,
        tests_recovered,
        edit_sites,
    };
    match distill_failure(&task) {
        Some(d) => Ok(Some(deposit_failure_fact(
            store,
            store_root,
            claim,
            &d.hazard_symbols,
            Some(d.catching_test),
        )?)),
        None => Ok(None),
    }
}

/// Run a deterministic, self-contained demonstration of the closed inner loop:
/// a first task recovers a test it broke (R1) → a `FailureFact` is deposited →
/// a second task at the same site is served that warning fresh-or-silent.
///
/// No editor model or network needed — the R1 outcome is synthesized so the
/// deposit→serve machinery is visible end-to-end.
///
/// # Errors
/// Returns an error if the temp repo / extract / resolve / serve steps fail.
pub fn run_demo() -> anyhow::Result<()> {
    let tmp = tempfile::tempdir().context("tempdir")?;
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).context("mkdir")?;
    std::fs::write(
        repo.join("src/lib.rs"),
        b"pub mod results;\npub mod checks;\n",
    )?;
    std::fs::write(
        repo.join("src/results.rs"),
        b"pub fn page(n: usize) -> usize { n + 1 }\npub fn total() -> usize { 0 }\n",
    )?;
    std::fs::write(
        repo.join("src/checks.rs"),
        b"pub fn test_page() { let _ = 1; }\n",
    )?;
    let git = |args: &[&str]| -> anyhow::Result<()> {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .status()
            .context("spawn git")?
            .success();
        anyhow::ensure!(ok, "git {args:?} failed");
        Ok(())
    };
    git(&["init", "-q"])?;
    git(&["config", "user.email", "d@e.com"])?;
    git(&["config", "user.name", "demo"])?;
    git(&["add", "-A"])?;
    git(&["commit", "-q", "-m", "v1"])?;

    let store = tmp.path().join("store");
    extract_commit(&repo, "HEAD", &store).context("extract")?;
    resolve_snapshot(
        &store,
        ResolveOpts {
            strict: false,
            test_depth: 2,
        },
    )
    .context("resolve")?;
    let os = ObjectStore::open(&store).context("open store")?;
    let root = read_current(&store).context("read_current")?;
    let ix = Indexes::build(&os, root).context("index")?;

    let results_path = {
        let page = *ix
            .by_name
            .get("page")
            .and_then(|v| v.first())
            .context("page symbol")?;
        let file_id = ix.symbols.get(&page).context("page fact")?.file;
        ix.files.get(&file_id).context("results file")?.path.clone()
    };

    println!("== Inner-loop feedback demo ==\n");
    println!("Task 1: intent \"fix pagination off-by-one\" edits {results_path}.");
    println!("  The agent breaks `checks::test_page`, sees it fail, then fixes it (R1 recovery).");

    // Task 1's synthesized outcome: passed, edited results.rs, recovered test_page.
    let mut edited_files = BTreeSet::new();
    edited_files.insert(results_path.clone());
    let mut recovered_tests = BTreeSet::new();
    recovered_tests.insert("checks::test_page".to_owned());
    let outcome = EditOutcome {
        applied: true,
        passed: true,
        timed_out: false,
        turns_used: 3,
        edited_files,
        recovered_tests,
    };
    let claim = "off-by-one in pagination recurs here; re-check the page boundary before editing";
    match record_failure_lesson(&outcome, &ix, &os, &store, claim)? {
        Some(b) => println!(
            "  → DEPOSITED FailureFact (id {}): \"{}\"\n",
            b.belief_id, b.claim
        ),
        None => {
            println!("  → no lesson (unexpected)\n");
            return Ok(());
        }
    }

    // Task 2: a later task at the same site is served the warning.
    println!("Task 2 (later): intent \"tweak pagination bounds\" seeds the same site.");
    let beliefs = load_beliefs(&os, &store).context("load beliefs")?;
    let req = TaskRequest {
        text: "tweak pagination bounds".to_owned(),
        cursor: None,
        explicit_symbols: vec!["page".to_owned()],
        token_budget: 2000,
        confidence_floor: Confidence::Textual,
        memory_budget: None,
        advisory_candidates: vec![],
        memory_fragments: vec![],
        reclaim_mem: false,
        want_frontier: false,
        beliefs: vec![],
        proposed_change: None,
    };
    let packet = context_for_task_with_beliefs(&os, root, &req, &beliefs).context("serve")?;
    let served: Vec<&str> = packet
        .beliefs
        .iter()
        .filter(|b| b.kind == codedb_context::beliefs::BeliefKind::FailureFact)
        .map(|b| b.claim.as_str())
        .collect();
    if served.is_empty() {
        println!("  → (no warning served)");
    } else {
        for claim in served {
            println!("  → SERVED warning: \"{claim}\"");
        }
        println!("\nThe loop closed: a verified failure lesson from Task 1 warns Task 2.");
    }
    println!("\n(It stays live until the hazard is structurally gone; a real editor model");
    println!(" produces the R1 recovery signal that this demo synthesizes.)");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snapshot() -> (tempfile::TempDir, ObjectStore, std::path::PathBuf, Indexes) {
        let tmp = tempfile::tempdir().expect("tmp");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(
            repo.join("src/lib.rs"),
            b"pub mod results;\npub mod checks;\n",
        )
        .expect("w");
        std::fs::write(
            repo.join("src/results.rs"),
            b"pub fn page(n: usize) -> usize { n + 1 }\npub fn total() -> usize { 0 }\n",
        )
        .expect("w");
        std::fs::write(
            repo.join("src/checks.rs"),
            b"pub fn test_page() { let _ = 1; }\n",
        )
        .expect("w");
        let git = |a: &[&str]| {
            assert!(std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(a)
                .status()
                .expect("git")
                .success());
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "d@e.com"]);
        git(&["config", "user.name", "d"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "v1"]);
        let store = tmp.path().join("store");
        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(
            &store,
            ResolveOpts {
                strict: false,
                test_depth: 2,
            },
        )
        .expect("resolve");
        let os = ObjectStore::open(&store).expect("open");
        let root = read_current(&store).expect("root");
        let ix = Indexes::build(&os, root).expect("ix");
        (tmp, os, store, ix)
    }

    fn results_path(ix: &Indexes) -> String {
        let page = *ix
            .by_name
            .get("page")
            .and_then(|v| v.first())
            .expect("page");
        let file_id = ix.symbols.get(&page).expect("sym").file;
        ix.files.get(&file_id).expect("file").path.clone()
    }

    #[test]
    fn r1_outcome_deposits_a_failurefact_anchored_to_edited_sites_and_catching_test() {
        let (tmp, os, store, ix) = snapshot();
        let page = *ix
            .by_name
            .get("page")
            .and_then(|v| v.first())
            .expect("page");
        let test_sym = *ix
            .by_name
            .get("test_page")
            .and_then(|v| v.first())
            .expect("test_page");

        let mut edited = BTreeSet::new();
        edited.insert(results_path(&ix));
        let mut recovered = BTreeSet::new();
        recovered.insert("checks::test_page".to_owned());
        let outcome = EditOutcome {
            applied: true,
            passed: true,
            timed_out: false,
            turns_used: 3,
            edited_files: edited,
            recovered_tests: recovered,
        };

        let belief = record_failure_lesson(&outcome, &ix, &os, &store, "recurring hazard here")
            .expect("ok")
            .expect("R1 deposits a lesson");
        assert_eq!(belief.kind, codedb_memory::belief::BeliefKind::FailureFact);
        assert!(
            belief.anchor.symbols.contains(&page),
            "hazard = edited sites"
        );
        assert_eq!(belief.anchor.test, Some(test_sym), "catching test anchored");

        // It is loadable from the store.
        let loaded = codedb_memory::belief_log::load_beliefs(&os, &store).expect("load");
        assert!(loaded.iter().any(|b| b.belief_id == belief.belief_id));
        drop(tmp);
    }

    #[test]
    fn r2_fumble_deposits_nothing() {
        let (_tmp, os, store, ix) = snapshot();
        let mut edited = BTreeSet::new();
        edited.insert(results_path(&ix));
        // Passed, edited a site, but recovered NO test → R2 fumble → None.
        let outcome = EditOutcome {
            applied: true,
            passed: true,
            timed_out: false,
            turns_used: 1,
            edited_files: edited,
            recovered_tests: BTreeSet::new(),
        };
        assert!(record_failure_lesson(&outcome, &ix, &os, &store, "x")
            .expect("ok")
            .is_none());
    }
}
