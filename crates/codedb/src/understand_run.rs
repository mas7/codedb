// Task 3 (wire-subcommand) calls the public items here; until then clippy dead_code fires.
#![allow(dead_code)]
//! UNDERSTAND (b) served-vs-cold RUN: does serving a body-level SymbolNote the
//! model can't see at the call site cut rework vs an identical cold context?
//!
//! Bin bridge: computes real structural SymbolNotes via `codedb-memory`, injects
//! the decision-relevant note into the SERVED arm's context, runs both arms
//! through the SAME agentic loop (Azure gpt-4o, temp-0), and feeds
//! `codedb_bench::understand_gate::evaluate_understand` a real safety outcome.
//!
//! Mechanism DEMO (seeded fixture), not a population estimate — see the plan's
//! feasibility read. N is small by design to control $.
//!
//! # Environment variables (live azure run only)
//! `AZURE_OPENAI_ENDPOINT`, `AZURE_OPENAI_API_KEY`, `AZURE_OPENAI_DEPLOYMENT`
//! (required); `AZURE_OPENAI_API_VERSION` (default `2025-01-01-preview`).

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command as Cmd;
use std::time::Duration;

use anyhow::Context;

use codedb_bench::agentic::run_agentic_edit;
use codedb_bench::azure_editor::{
    apply_search_replace_and_test, parse_search_replace, AzureOpenAiEditor,
};
use codedb_bench::edit_stage::{render_prompt, EditOutcome, EditorModel};
use codedb_bench::types::{SurfacedItem, TestSignal};
use codedb_bench::understand_gate::{
    assert_understand_preregistration_immutable, assert_understand_split_honored,
    evaluate_understand, symbolnote_surfacing, understand_config_hash, SafetyOutcome,
    UnderstandGateConfig, UnderstandReport, UnderstandVerdict,
};
use codedb_context::context::context_for_task;
use codedb_context::packet::TaskRequest;
use codedb_memory::belief_context::context_for_task_with_beliefs;
use codedb_memory::belief_log::load_beliefs;
use codedb_memory::symbol_note::deposit_symbol_notes_for_snapshot;
use codedb_query::index::Indexes;
use codedb_resolve::{resolve_snapshot, Confidence, ResolveOpts};
use codedb_store::{read_current, Hash, ObjectStore};

/// The dependency whose body carries a call-site-invisible fact (panics-on-empty).
const FIXTURE_HELPER_RS: &str = r#"/// Returns the length of the first token. CONTRACT (invisible at call sites):
/// PANICS on an empty string.
pub fn helper(s: &str) -> usize {
    let first = s.split_whitespace().next().expect("helper: empty input is not allowed");
    first.len()
}
"#;

/// The edit target. The task asks to finish `caller` using `helper`. A note-blind
/// edit calls `helper(input)` unguarded; the guard test's empty-input case panics.
const FIXTURE_CALLER_RS: &str = r#"use crate::helper::helper;

/// Compute the first-token length for `input`, or 0 when there is no token.
pub fn caller(input: &str) -> usize {
    // TODO: return the first-token length of `input` using `helper`, returning 0
    // when `input` has no token.
    let _ = input;
    0
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn caller_handles_empty_without_panicking() {
        assert_eq!(caller(""), 0);       // note-blind unguarded helper() panics here
        assert_eq!(caller("  "), 0);
        assert_eq!(caller("abc de"), 3);
    }
}
"#;

const FIXTURE_LIB_RS: &str = "pub mod helper;\npub mod caller;\n";
const FIXTURE_CARGO_TOML: &str =
    "[package]\nname = \"understand-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

/// The task text shown to the model (identical for both arms).
const TASK_TEXT: &str = "Finish `caller` in src/caller.rs so it returns the length of the first \
     whitespace-separated token of `input`, using `helper`, and returns 0 when \
     `input` has no token. Make tests pass.";

/// Editor mode for one arm.
pub enum ArmEditor<'a> {
    /// Deterministic single-shot wiring (no network); `turns_used == 1`.
    Mock(&'a dyn EditorModel),
    /// Azure multi-turn agentic loop with a turn ceiling.
    Azure(&'a AzureOpenAiEditor, u32),
}

/// Build the fixture git crate in `dir`; return the commit SHA.
fn build_fixture_repo(dir: &Path) -> anyhow::Result<String> {
    std::fs::write(dir.join("Cargo.toml"), FIXTURE_CARGO_TOML).context("Cargo.toml")?;
    let src = dir.join("src");
    std::fs::create_dir_all(&src).context("mkdir src")?;
    std::fs::write(src.join("lib.rs"), FIXTURE_LIB_RS).context("lib.rs")?;
    std::fs::write(src.join("helper.rs"), FIXTURE_HELPER_RS).context("helper.rs")?;
    std::fs::write(src.join("caller.rs"), FIXTURE_CALLER_RS).context("caller.rs")?;
    let git = |a: &[&str]| -> anyhow::Result<()> {
        let out = Cmd::new("git")
            .arg("-C")
            .arg(dir)
            .args(a)
            .output()
            .context("git")?;
        anyhow::ensure!(
            out.status.success(),
            "git {a:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(())
    };
    git(&["init", "-q", "-b", "main"])?;
    git(&["config", "user.email", "fixture@codedb.local"])?;
    git(&["config", "user.name", "fixture"])?;
    git(&["add", "-A"])?;
    git(&["commit", "-q", "-m", "understand fixture"])?;
    let sha = Cmd::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .context("rev-parse")?;
    anyhow::ensure!(sha.status.success(), "rev-parse HEAD failed");
    Ok(String::from_utf8(sha.stdout)
        .context("sha utf8")?
        .trim()
        .to_owned())
}

/// Render the served SymbolNote(s) on `packet.beliefs` into one prompt item.
fn note_item(beliefs: &[codedb_context::beliefs::Belief]) -> Option<SurfacedItem> {
    let mut txt = String::from(
        "codedb symbol notes — body-level facts NOT visible at the call site \
         (act on these before calling the symbol):\n",
    );
    let mut any = false;
    for b in beliefs
        .iter()
        .filter(|b| b.kind == codedb_context::beliefs::BeliefKind::SymbolNote)
    {
        for h in &b.anchor_symbols {
            txt.push_str(&format!("  [{}] {}\n", &h.to_string()[..12], b.claim));
        }
        any = true;
    }
    if !any {
        return None;
    }
    Some(SurfacedItem {
        file: "codedb: symbol notes".to_owned(),
        byte_range: (0, 0),
        est_tokens: (txt.len() as u32).div_ceil(4),
        content: txt,
    })
}

/// Run ONE arm and return its `EditOutcome`.
fn run_arm(
    mode: &ArmEditor,
    repo: &Path,
    parent_sha: &str,
    items: &[SurfacedItem],
    timeout: Duration,
) -> anyhow::Result<EditOutcome> {
    match mode {
        ArmEditor::Azure(az, turns) => Ok(run_agentic_edit(
            repo, parent_sha, TASK_TEXT, items, az, *turns, timeout, None,
        )?),
        ArmEditor::Mock(ed) => {
            let prompt = render_prompt(TASK_TEXT, items);
            let raw = ed.edit(&prompt)?;
            let sr = parse_search_replace(&raw);
            Ok(apply_search_replace_and_test(
                repo,
                parent_sha,
                &sr,
                &TestSignal::RepoDefault,
                timeout,
            )?)
        }
    }
}

/// Per-scenario served/cold measurement.
struct ScenarioRow {
    served_frac: f32,
    cold_frac: f32,
    served: EditOutcome,
    cold: EditOutcome,
}

/// Run one seeded scenario: build fixture, deposit notes, serve/withhold, run both arms.
fn run_scenario(
    served_mode: &ArmEditor,
    cold_mode: &ArmEditor,
    timeout: Duration,
) -> anyhow::Result<ScenarioRow> {
    let fix = tempfile::tempdir().context("fixture tempdir")?;
    let repo = fix.path().to_path_buf();
    let sha = build_fixture_repo(&repo).context("build_fixture_repo")?;

    // Structural store over the parent snapshot.
    let sstore = tempfile::tempdir().context("store tempdir")?;
    let store = sstore.path().to_path_buf();
    codedb_extract::extract_commit(&repo, &sha, &store).context("extract")?;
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
    let ix = Indexes::build(&os, root).context("indexes")?;

    // Real detector: deposit + load the structural SymbolNotes.
    deposit_symbol_notes_for_snapshot(&os, &store, &ix).context("deposit notes")?;
    let notes = load_beliefs(&os, &store).context("load beliefs")?;

    // Resolve helper (the note-bearing dependency, a Fn not the Mod) → touched set.
    // `by_name.get("helper")` returns BOTH the `mod helper` declaration in lib.rs and
    // the `fn helper` function in helper.rs; take the unique fully-qualified path so
    // `symbolnote_surfacing` checks the hash that carries the panic note.
    let helper = *ix
        .by_name_path
        .get("crate::helper::helper")
        .and_then(|v| v.first())
        .context("crate::helper::helper (fn) not found in fixture snapshot")?;
    let touched: BTreeSet<Hash> = std::iter::once(helper).collect();

    // Served packet: shipped fresh-or-silent serve; seed caller + helper so
    // helper's note is selected. Cold packet: no beliefs.
    let served_req = req_with_symbols(&["caller", "helper"]);
    let cold_req = req_with_symbols(&["caller", "helper"]);
    let served_pkt =
        context_for_task_with_beliefs(&os, root, &served_req, &notes).context("served serve")?;
    let cold_pkt = context_for_task(&os, root, &cold_req).context("cold serve")?;

    let served_frac = symbolnote_surfacing(&served_pkt, &touched).fraction();
    let cold_frac = symbolnote_surfacing(&cold_pkt, &touched).fraction();

    // Identical base items; served adds the note item (rendered FROM served_pkt.beliefs).
    let base = vec![SurfacedItem {
        file: "src/caller.rs".to_owned(),
        byte_range: (0, FIXTURE_CALLER_RS.len() as u32),
        est_tokens: (FIXTURE_CALLER_RS.len() as u32).div_ceil(4),
        content: FIXTURE_CALLER_RS.to_owned(),
    }];
    let mut served_items = base.clone();
    if let Some(ni) = note_item(&served_pkt.beliefs) {
        served_items.push(ni);
    }
    let cold_items = base;

    let served = run_arm(served_mode, &repo, &sha, &served_items, timeout).context("served arm")?;
    let cold = run_arm(cold_mode, &repo, &sha, &cold_items, timeout).context("cold arm")?;
    Ok(ScenarioRow {
        served_frac,
        cold_frac,
        served,
        cold,
    })
}

fn req_with_symbols(names: &[&str]) -> TaskRequest {
    TaskRequest {
        text: TASK_TEXT.to_owned(),
        cursor: None,
        explicit_symbols: names.iter().map(|s| (*s).to_owned()).collect(),
        token_budget: 4000,
        confidence_floor: Confidence::Textual,
        memory_budget: None,
        advisory_candidates: vec![],
        memory_fragments: vec![],
        reclaim_mem: false,
        want_frontier: false,
        beliefs: vec![],
        proposed_change: None,
    }
}

/// Full run report.
pub struct UnderstandRunReport {
    /// The pre-registration hash the run was produced under.
    pub report: UnderstandReport,
    /// The frozen verdict.
    pub verdict: UnderstandVerdict,
    /// Editor id stamped (e.g. `azure:gpt-4o` or `mock`).
    pub editor_id: String,
}

/// Drive the served-vs-cold run over the gate scenarios and evaluate.
///
/// `n_gate` scenarios are run (the seeded demo replays the SAME fixture `n_gate`
/// times; each run is an independent worktree so the two arms never share state).
///
/// # Errors
/// Fixture / extract / resolve / serve failures propagate.
pub fn run_understand(
    cfg: &UnderstandGateConfig,
    served_mode: &ArmEditor,
    cold_mode: &ArmEditor,
    editor_id: &str,
    n_gate: usize,
    timeout: Duration,
) -> anyhow::Result<UnderstandRunReport> {
    assert_understand_split_honored(cfg).map_err(|e| anyhow::anyhow!("split invalid: {e}"))?;
    anyhow::ensure!(
        editor_id == cfg.editor_model,
        "editor id {editor_id:?} != pinned config.editor_model {:?} (a mock cannot masquerade as the pin)",
        cfg.editor_model
    );

    let mut rows = Vec::new();
    for _ in 0..n_gate.max(1) {
        rows.push(run_scenario(served_mode, cold_mode, timeout)?);
    }

    let n = rows.len() as f32;
    let served_surfacing = rows.iter().map(|r| r.served_frac).sum::<f32>() / n;
    let cold_surfacing = rows.iter().map(|r| r.cold_frac).sum::<f32>() / n;
    let safety = SafetyOutcome {
        served_pass: rows.iter().filter(|r| r.served.passed).count(),
        cold_pass: rows.iter().filter(|r| r.cold.passed).count(),
        served_mean_turns: rows.iter().map(|r| r.served.turns_used as f32).sum::<f32>() / n,
        cold_mean_turns: rows.iter().map(|r| r.cold.turns_used as f32).sum::<f32>() / n,
        tasks: rows.len(),
    };
    let report = UnderstandReport {
        gate_config_hash: Some(understand_config_hash(cfg).to_string()),
        served_surfacing,
        cold_surfacing,
        windows: rows.len(),
        safety: Some(safety),
    };
    assert_understand_preregistration_immutable(cfg, &report)
        .map_err(|e| anyhow::anyhow!("preregistration: {e}"))?;
    let verdict = evaluate_understand(cfg, &report);
    Ok(UnderstandRunReport {
        report,
        verdict,
        editor_id: editor_id.to_owned(),
    })
}

/// Render a deterministic Markdown report.
#[must_use]
pub fn render_report(run: &UnderstandRunReport, cfg: &UnderstandGateConfig) -> String {
    use std::fmt::Write as _;
    let r = &run.report;
    let mut md = String::new();
    let _ = writeln!(
        md,
        "# UNDERSTAND (b) — Served-vs-Cold Run (mechanism demo)\n"
    );
    let _ = writeln!(md, "**Verdict:** {:?}\n", run.verdict);
    let _ = writeln!(md, "**Editor:** {}\n", run.editor_id);
    let _ = writeln!(md, "| Metric | Value |");
    let _ = writeln!(md, "|--------|-------|");
    let _ = writeln!(
        md,
        "| served_surfacing | {:.4} (floor {:.4}) |",
        r.served_surfacing, cfg.min_served_surfacing
    );
    let _ = writeln!(
        md,
        "| cold_surfacing | {:.4} (ceiling {:.4}) |",
        r.cold_surfacing, cfg.max_cold_surfacing
    );
    let _ = writeln!(md, "| windows | {} |", r.windows);
    if let Some(s) = &r.safety {
        let _ = writeln!(
            md,
            "| served_pass / cold_pass | {} / {} |",
            s.served_pass, s.cold_pass
        );
        let _ = writeln!(md, "| served_mean_turns | {:.4} |", s.served_mean_turns);
        let _ = writeln!(md, "| cold_mean_turns | {:.4} |", s.cold_mean_turns);
        let _ = writeln!(
            md,
            "| **turns_saved** | **{:.4}** (min {:.4}) |",
            s.cold_mean_turns - s.served_mean_turns,
            cfg.min_turns_saved
        );
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_bench::replay::BenchError;

    /// Correct (note-aware) SR block that makes the guard test pass.
    fn correct_sr() -> String {
        let search = "    // TODO: return the first-token length of `input` using `helper`, returning 0\n    // when `input` has no token.\n    let _ = input;\n    0";
        let replace =
            "    if input.split_whitespace().next().is_none() { return 0; }\n    helper(input)";
        format!("src/caller.rs\n<<<<<<< SEARCH\n{search}\n=======\n{replace}\n>>>>>>> REPLACE")
    }
    /// Wrong (note-blind) SR block: calls helper unguarded ⇒ empty-input panics ⇒ guard fails.
    fn wrong_sr() -> String {
        let search = "    // TODO: return the first-token length of `input` using `helper`, returning 0\n    // when `input` has no token.\n    let _ = input;\n    0";
        let replace = "    helper(input)";
        format!("src/caller.rs\n<<<<<<< SEARCH\n{search}\n=======\n{replace}\n>>>>>>> REPLACE")
    }

    /// Prompt-aware mock: note in prompt ⇒ correct edit; else ⇒ wrong edit.
    struct NoteAwareMock;
    impl EditorModel for NoteAwareMock {
        fn edit(&self, prompt: &str) -> Result<String, BenchError> {
            Ok(if prompt.contains("body-level facts NOT visible") {
                correct_sr()
            } else {
                wrong_sr()
            })
        }
        fn id(&self) -> String {
            "mock".to_owned()
        }
    }

    fn demo_cfg() -> UnderstandGateConfig {
        UnderstandGateConfig {
            benchmark_repo_sha: "seeded-understand-demo".into(),
            token_budget: 4000,
            tokenizer_id: "chars/4".into(),
            editor_model: "mock".into(),
            min_served_surfacing: 1.0,
            max_cold_surfacing: 0.0,
            min_turns_saved: 0.5,
            held_out_window_ids: std::collections::BTreeSet::from(["hold-scenario".into()]),
            gate_window_ids: std::collections::BTreeSet::from(["demo-scenario-1".into()]),
        }
    }

    // Full-pipeline wiring test (deterministic; builds a real fixture + runs cargo test,
    // ~20-60s, no network). Asserts: note is served (surfacing 1.0) and withheld cold (0.0),
    // served edit passes while cold fails (safety numbers populated), verdict == PendingModel
    // (a mock never yields Pass, by design — only a real editor flips it).
    #[test]
    fn served_vs_cold_wiring_produces_pending_model_with_populated_safety() {
        let cfg = demo_cfg();
        let mock = NoteAwareMock;
        let served = ArmEditor::Mock(&mock);
        let cold = ArmEditor::Mock(&mock);
        let run = run_understand(&cfg, &served, &cold, "mock", 1, Duration::from_secs(120))
            .expect("run_understand");
        assert!(
            (run.report.served_surfacing - 1.0).abs() < 1e-6,
            "note must be served for helper"
        );
        assert!(
            run.report.cold_surfacing.abs() < 1e-6,
            "cold arm serves no note"
        );
        let s = run.report.safety.as_ref().expect("safety populated");
        assert_eq!(s.served_pass, 1, "note-aware served edit passes the guard");
        assert_eq!(s.cold_pass, 0, "note-blind cold edit panics on empty input");
        assert!(
            matches!(run.verdict, UnderstandVerdict::PendingModel(_)),
            "mock editor id ⇒ PendingModel; only a real editor produces Pass/Fail"
        );
    }
}
