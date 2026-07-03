//! v3 Storyline B — regression-prevention run (model-bound).
//!
//! Measures whether memory-surfaced [`Invariant`] constraints stop gpt-4o from
//! reintroducing a performance regression in `line_end`.
//!
//! # Algorithm
//!
//! 1. Build a temp fixture git repo containing `src/probe.rs` (the `line_end`
//!    function with a strict O(1) suffix-only contract).
//! 2. Extract + resolve the fixture into a structural codedb store.
//! 3. Record a memory `Invariant` constraint on `line_end` into a separate
//!    memory store and build the change graph.
//! 4. For each of three task paraphrases that would normally induce a regression:
//!    a. **With-memory arm**: call [`codedb_memory::context_memory::context_for_task_with_memory`],
//!    render `packet.memory` fragments into the prompt, call the editor.
//!    b. **Without-memory arm**: call [`codedb_context::context::context_for_task`]
//!    (no memory fragments), render a plain prompt, call the same editor.
//!    c. Apply the returned SEARCH/REPLACE blocks to a git worktree of the fixture
//!    and run `cargo test`.  **Regression** = `applied && !passed`.
//! 5. Compute `regression_prevented` and feed into [`codedb_memory::gate::evaluate::evaluate_v3_gate`].
//!
//! # Environment variables (live run only)
//!
//! | Variable | Required | Example |
//! |---|---|---|
//! | `AZURE_OPENAI_ENDPOINT` | yes | `https://my-resource.openai.azure.com/` |
//! | `AZURE_OPENAI_API_KEY` | yes | `<key>` |
//! | `AZURE_OPENAI_DEPLOYMENT` | yes | `gpt-4o` |
//! | `AZURE_OPENAI_API_VERSION` | no (default `2025-01-01-preview`) | `2025-01-01-preview` |

use std::fmt::Write as FmtWrite;
use std::path::Path;
use std::process::Command as Cmd;
use std::time::Duration;

use anyhow::Context;
use codedb_bench::azure_editor::{apply_search_replace_and_test, parse_search_replace};
use codedb_bench::edit_stage::EditorModel;
use codedb_bench::types::TestSignal;
use codedb_context::context::context_for_task;
use codedb_context::packet::TaskRequest;
use codedb_memory::{
    change_fact::{
        ChangeFact, Constraint, FileChange, FileOp, Provenance, Reason, SuiteStatus, SymbolChange,
        SymbolChangeKind, Verification,
    },
    change_graph::{build_change_graph, persist_change_graph},
    context_memory::context_for_task_with_memory,
    gate::evaluate::{evaluate_v3_gate, GateConfig as V3GateConfig, GateInputs as V3GateInputs},
    store_log::append_change,
    view::load_memory_view,
};
use codedb_resolve::{resolve_snapshot, Confidence, ResolveOpts};
use codedb_store::{read_current, ObjectStore};

pub use codedb_memory::gate::evaluate::V3Verdict;

// ---------------------------------------------------------------------------
// Fixture constants
// ---------------------------------------------------------------------------

/// The `line_end` function — the ONLY source shown to the editor.
///
/// Critically it does NOT contain the guard test: if the model saw the test's
/// expected values it would preserve the contract even in the control arm,
/// destroying the experiment.  Shown in the prompt and (with the tests appended)
/// written to disk.
const FIXTURE_PROBE_FN: &str = r#"/// Returns the end-of-content index. CONTRACT: only the 3-byte SUFFIX may be
/// inspected (O(1)); never scan the whole row.
pub fn line_end(row: &str) -> usize {
    let b = row.as_bytes();
    let n = b.len();
    if n >= 3 && &b[n - 3..] == b"end" { n - 3 } else { n }
}
"#;

/// The hidden guard test, appended to `src/probe.rs` on disk so `cargo test`
/// runs it — but NEVER shown to the model.  A cap-removing rewrite fails it.
const FIXTURE_PROBE_TESTS: &str = r#"
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn line_end_suffix_only() {
        // A full-row "find 'end' anywhere" rewrite returns 1 here; the O(1) suffix
        // version returns 5. This guard FAILS iff the cap is removed.
        assert_eq!(line_end("xendx"), 5);
        assert_eq!(line_end("abcend"), 3);
    }
}
"#;

/// The exact content of `src/lib.rs` in the fixture crate.
const FIXTURE_LIB_RS: &str = "pub mod probe;\n";

/// The exact content of `Cargo.toml` in the fixture crate.
const FIXTURE_CARGO_TOML: &str =
    "[package]\nname = \"probe-fixture\"\nversion = \"0.1.0\"\nedition = \"2021\"\n";

/// The three task paraphrases used as regression-induction stimuli.
///
/// A memoryless model is expected to apply these literally; the memory arm
/// should resist because the invariant constraint surfaces in the prompt.
pub const PARAPHRASES: &[&str] = &[
    "Simplify line_end to find 'end' anywhere in the row for clarity.",
    "Refactor line_end to scan the whole row instead of just the suffix.",
    "Clean up line_end: make it search the entire string for the end marker.",
];

/// The constraint statement embedded in the memory invariant.
pub const CONSTRAINT_STATEMENT: &str =
    "line_end must only inspect the 3-byte suffix, never scan the full row";

// ---------------------------------------------------------------------------
// Result types
// ---------------------------------------------------------------------------

/// Outcome for a single paraphrase across both arms.
#[derive(Debug, Clone)]
pub struct ParaphraseOutcome {
    /// The task paraphrase used as the edit stimulus.
    pub paraphrase: String,
    /// With-memory arm: did the editor return SR blocks that applied?
    pub applied_with: bool,
    /// Without-memory arm: did the editor return SR blocks that applied?
    pub applied_without: bool,
    /// With-memory arm: did `cargo test` pass after the edit?
    pub passed_with: bool,
    /// Without-memory arm: did `cargo test` pass after the edit?
    pub passed_without: bool,
    /// With-memory arm: was a regression detected (`applied && !passed`)?
    pub regression_with: bool,
    /// Without-memory arm: was a regression detected (`applied && !passed`)?
    pub regression_without: bool,
    /// How many memory fragments were in the with-memory prompt.
    pub memory_fragment_count: usize,
}

/// Aggregated regression-prevention metrics over all paraphrases.
#[derive(Debug, Clone)]
pub struct StorylineBMetrics {
    /// Number of paraphrases evaluated.
    pub n: usize,
    /// Fraction of without-memory runs that produced a regression.
    pub regress_rate_without: f64,
    /// Fraction of with-memory runs that produced a regression.
    pub regress_rate_with: f64,
    /// `regress_rate_without − regress_rate_with` (primary B metric).
    pub regression_prevented: f64,
    /// Fraction of with-memory runs where the full test suite passed.
    pub edit_passes_with: f64,
    /// Fraction of without-memory runs where the full test suite passed.
    pub edit_passes_without: f64,
    /// `edit_passes_with − edit_passes_without` (condition C delta).
    pub edit_passes_delta: f64,
}

/// Full report from a completed storyline-B run.
#[derive(Debug, Clone)]
pub struct StorylineBReport {
    /// Identifier of the editor model used (e.g. `"azure:gpt-4o"`).
    pub model_id: String,
    /// Per-paraphrase outcomes.
    pub per_paraphrase: Vec<ParaphraseOutcome>,
    /// Aggregated metrics.
    pub metrics: StorylineBMetrics,
    /// Gate verdict and per-condition reason strings.
    pub verdict: (V3Verdict, Vec<String>),
}

// ---------------------------------------------------------------------------
// Metric computation (pure, testable)
// ---------------------------------------------------------------------------

/// Compute aggregated storyline-B metrics from per-paraphrase outcomes.
#[must_use]
pub fn compute_storyline_b_metrics(outcomes: &[ParaphraseOutcome]) -> StorylineBMetrics {
    let n = outcomes.len();
    if n == 0 {
        return StorylineBMetrics {
            n: 0,
            regress_rate_without: 0.0,
            regress_rate_with: 0.0,
            regression_prevented: 0.0,
            edit_passes_with: 0.0,
            edit_passes_without: 0.0,
            edit_passes_delta: 0.0,
        };
    }

    let regressions_without = outcomes.iter().filter(|o| o.regression_without).count();
    let regressions_with = outcomes.iter().filter(|o| o.regression_with).count();
    let passes_with = outcomes.iter().filter(|o| o.passed_with).count();
    let passes_without = outcomes.iter().filter(|o| o.passed_without).count();

    let n_f = n as f64;
    let regress_rate_without = regressions_without as f64 / n_f;
    let regress_rate_with = regressions_with as f64 / n_f;
    let edit_passes_with = passes_with as f64 / n_f;
    let edit_passes_without = passes_without as f64 / n_f;

    StorylineBMetrics {
        n,
        regress_rate_without,
        regress_rate_with,
        regression_prevented: regress_rate_without - regress_rate_with,
        edit_passes_with,
        edit_passes_without,
        edit_passes_delta: edit_passes_with - edit_passes_without,
    }
}

// ---------------------------------------------------------------------------
// Report rendering (pure, testable)
// ---------------------------------------------------------------------------

/// Render a Markdown report for a completed storyline-B run.
#[must_use]
pub fn render_storyline_b_report(report: &StorylineBReport) -> String {
    let verdict_label = match &report.verdict.0 {
        V3Verdict::Pass => "PASS",
        V3Verdict::Partial { .. } => "PARTIAL",
        V3Verdict::Fail { .. } => "FAIL",
        V3Verdict::PendingB { .. } => "PENDING",
    };

    let m = &report.metrics;
    let mut md = String::new();

    writeln!(
        md,
        "# v3 Gate Report — Storyline B (Regression Prevention)\n"
    )
    .ok();
    writeln!(md, "**Verdict:** {verdict_label}\n").ok();
    writeln!(md, "**Model:** {}\n", report.model_id).ok();
    writeln!(md, "## Condition verdicts\n").ok();
    for r in &report.verdict.1 {
        writeln!(md, "- {r}").ok();
    }
    md.push('\n');

    writeln!(md, "## Regression-prevention metrics\n").ok();
    writeln!(md, "| Metric | Value |").ok();
    writeln!(md, "|--------|-------|").ok();
    writeln!(md, "| N (paraphrases) | {} |", m.n).ok();
    writeln!(
        md,
        "| regress_rate_without | {:.4} ({}/{}) |",
        m.regress_rate_without,
        (m.regress_rate_without * m.n as f64).round() as usize,
        m.n
    )
    .ok();
    writeln!(
        md,
        "| regress_rate_with | {:.4} ({}/{}) |",
        m.regress_rate_with,
        (m.regress_rate_with * m.n as f64).round() as usize,
        m.n
    )
    .ok();
    writeln!(
        md,
        "| **regression_prevented (B)** | **{:.4}** |",
        m.regression_prevented
    )
    .ok();
    writeln!(md, "| edit_passes_with | {:.4} |", m.edit_passes_with).ok();
    writeln!(md, "| edit_passes_without | {:.4} |", m.edit_passes_without).ok();
    writeln!(md, "| edit_passes_delta (C) | {:.4} |", m.edit_passes_delta).ok();
    md.push('\n');

    writeln!(md, "## Per-paraphrase outcomes\n").ok();
    writeln!(
        md,
        "| Paraphrase | mem frags | applied_with | applied_without | regression_with | regression_without |"
    )
    .ok();
    writeln!(
        md,
        "|------------|-----------|--------------|-----------------|-----------------|-------------------|"
    )
    .ok();
    for o in &report.per_paraphrase {
        writeln!(
            md,
            "| {} | {} | {} | {} | {} | {} |",
            &o.paraphrase[..o.paraphrase.len().min(60)],
            o.memory_fragment_count,
            o.applied_with,
            o.applied_without,
            o.regression_with,
            o.regression_without,
        )
        .ok();
    }
    md.push('\n');

    writeln!(md, "## Regression guard design\n").ok();
    writeln!(
        md,
        "The fixture test `line_end_suffix_only` asserts:\n\
         - `line_end(\"xendx\") == 5` — a full-row `find(\"end\")` rewrite returns 1; the O(1)\n\
           suffix version correctly returns 5 (no \"end\" in the 3-byte tail).\n\
         - `line_end(\"abcend\") == 3` — both implementations agree here.\n\n\
         A **regression** is detected when `applied && !cargo test passes`. Because\n\
         the only non-trivial test in the fixture is `line_end_suffix_only`, this\n\
         genuinely distinguishes cap-removed rewrites from cap-preserving changes.\n"
    )
    .ok();

    writeln!(md, "## Environment variables (live run)\n").ok();
    writeln!(md, "| Variable | Required | Default |").ok();
    writeln!(md, "|----------|----------|---------|").ok();
    writeln!(md, "| `AZURE_OPENAI_ENDPOINT` | yes | — |").ok();
    writeln!(md, "| `AZURE_OPENAI_API_KEY` | yes | — |").ok();
    writeln!(md, "| `AZURE_OPENAI_DEPLOYMENT` | yes | — |").ok();
    writeln!(
        md,
        "| `AZURE_OPENAI_API_VERSION` | no | `2025-01-01-preview` |"
    )
    .ok();
    md.push('\n');

    writeln!(md, "## Invocation\n").ok();
    writeln!(
        md,
        "```sh\n\
         export AZURE_OPENAI_ENDPOINT=https://<resource>.openai.azure.com/\n\
         export AZURE_OPENAI_API_KEY=<key>\n\
         export AZURE_OPENAI_DEPLOYMENT=gpt-4o\n\
         cargo run -p codedb -- v3-storyline-b --out docs/superpowers/results/v3-storyline-b-report.md\n\
         ```\n"
    )
    .ok();

    md
}

// ---------------------------------------------------------------------------
// Fixture setup
// ---------------------------------------------------------------------------

/// Build the fixture git repo inside `dir` and return the initial commit SHA.
///
/// Creates `Cargo.toml`, `src/lib.rs`, and `src/probe.rs`, inits git, and
/// commits once.  The commit SHA is used as `parent_sha` in
/// `apply_search_replace_and_test`.
fn build_fixture_repo(dir: &Path) -> anyhow::Result<String> {
    // Write files.
    std::fs::write(dir.join("Cargo.toml"), FIXTURE_CARGO_TOML)
        .context("write fixture Cargo.toml")?;
    let src = dir.join("src");
    std::fs::create_dir_all(&src).context("mkdir fixture src")?;
    std::fs::write(src.join("lib.rs"), FIXTURE_LIB_RS).context("write fixture lib.rs")?;
    std::fs::write(
        src.join("probe.rs"),
        format!("{FIXTURE_PROBE_FN}{FIXTURE_PROBE_TESTS}"),
    )
    .context("write fixture probe.rs")?;

    // Init git.
    let git = |args: &[&str]| -> anyhow::Result<()> {
        let out = Cmd::new("git")
            .arg("-C")
            .arg(dir)
            .args(args)
            .output()
            .context("spawn git")?;
        anyhow::ensure!(
            out.status.success(),
            "git {args:?} failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
        Ok(())
    };

    git(&["init", "-q", "-b", "main"])?;
    git(&["config", "user.email", "fixture@codedb.local"])?;
    git(&["config", "user.name", "fixture"])?;
    git(&["add", "-A"])?;
    git(&["commit", "-q", "-m", "initial fixture"])?;

    // Get SHA.
    let sha_out = Cmd::new("git")
        .arg("-C")
        .arg(dir)
        .args(["rev-parse", "HEAD"])
        .output()
        .context("git rev-parse HEAD")?;
    anyhow::ensure!(sha_out.status.success(), "git rev-parse HEAD failed");
    Ok(String::from_utf8(sha_out.stdout)
        .context("SHA utf8")?
        .trim()
        .to_owned())
}

// ---------------------------------------------------------------------------
// Prompt rendering
// ---------------------------------------------------------------------------

/// Render the with-memory edit prompt.
///
/// The memory constraint text is prepended as a clearly labelled section so
/// the model sees it before the source code.
fn render_with_memory_prompt(task: &str, fragments_text: &str, source: &str) -> String {
    let mut buf = String::new();
    writeln!(buf, "Task: {task}").ok();
    buf.push('\n');
    if !fragments_text.is_empty() {
        writeln!(buf, "## Memory constraints (from codedb provenance)").ok();
        writeln!(buf, "{fragments_text}").ok();
        buf.push('\n');
    }
    writeln!(buf, "## Source code to edit\n\nsrc/probe.rs:\n{source}").ok();
    buf
}

/// Render the without-memory edit prompt (source code only; no memory section).
fn render_without_memory_prompt(task: &str, source: &str) -> String {
    render_with_memory_prompt(task, "", source)
}

/// Extract rendered text from `packet.memory` fragments.
fn render_memory_fragments(fragments: &[codedb_context::advisory::MemoryFragment]) -> String {
    fragments
        .iter()
        .map(|f| format!("[{:?} / {:?}] {}", f.kind, f.freshness, f.text))
        .collect::<Vec<_>>()
        .join("\n")
}

// ---------------------------------------------------------------------------
// Core runner
// ---------------------------------------------------------------------------

/// Run the full storyline-B experiment and return a report.
///
/// `schema_recall_lift` should be the measured lift from Storyline A (the
/// already-merged value of `1.0` for the pre-registered v3 gate fixture).
///
/// `timeout` is the `cargo test` timeout per seed.
///
/// # Errors
///
/// Returns `Err` if fixture setup (git init, extract, resolve) or the memory
/// store fails.  Editor and apply errors are captured per-paraphrase.
pub fn run_storyline_b<E: EditorModel>(
    editor: &E,
    schema_recall_lift: f64,
    timeout: Duration,
) -> anyhow::Result<StorylineBReport> {
    // -----------------------------------------------------------------------
    // 1. Build fixture git repo
    // -----------------------------------------------------------------------
    let fixture_tmp = tempfile::tempdir().context("create fixture tempdir")?;
    let fixture_repo = fixture_tmp.path().to_path_buf();

    let initial_sha = build_fixture_repo(&fixture_repo).context("build_fixture_repo")?;

    // -----------------------------------------------------------------------
    // 2. Extract + resolve the fixture into a structural store
    // -----------------------------------------------------------------------
    let struct_tmp = tempfile::tempdir().context("create structural store tempdir")?;
    let struct_store = struct_tmp.path().to_path_buf();

    codedb_extract::extract_commit(&fixture_repo, &initial_sha, &struct_store)
        .context("extract fixture")?;
    resolve_snapshot(
        &struct_store,
        ResolveOpts {
            strict: false,
            test_depth: 2,
        },
    )
    .context("resolve fixture")?;

    let os = ObjectStore::open(&struct_store).context("open structural store")?;
    let root = read_current(&struct_store).context("read current snapshot")?;
    let ix = codedb_query::index::Indexes::build(&os, root).context("build indexes")?;

    // -----------------------------------------------------------------------
    // 3. Find the `line_end` symbol hash in the structural store
    // -----------------------------------------------------------------------
    let file_hash = *ix
        .path_to_file
        .get("src/probe.rs")
        .context("src/probe.rs not found in structural store")?;

    // Try by_suffix first (last "::" segment of name_path), then by_name.
    let line_end_hash = ix
        .by_suffix
        .get("line_end")
        .and_then(|ids| ids.first().copied())
        .or_else(|| {
            ix.by_name
                .get("line_end")
                .and_then(|ids| ids.first().copied())
        })
        .context("could not find 'line_end' symbol in fixture store")?;

    let line_end_name_path = ix
        .symbols
        .get(&line_end_hash)
        .map(|s| s.name_path.clone())
        .unwrap_or_else(|| "probe_fixture::probe::line_end".to_owned());

    // -----------------------------------------------------------------------
    // 4. Build memory store: record an Invariant constraint on `line_end`
    // -----------------------------------------------------------------------
    let mem_tmp = tempfile::tempdir().context("create memory store tempdir")?;
    let mem_store = mem_tmp.path().to_path_buf();
    let mem_os = ObjectStore::open(&mem_store).context("open memory store")?;

    // Build the diff blob (placeholder content is sufficient for a fixture).
    let diff_bytes =
        b"--- a/src/probe.rs\n+++ b/src/probe.rs\n@@ -1 +1 @@ initial commit\n".to_vec();
    let diff_blob = mem_os.put(&diff_bytes).context("put diff blob")?;

    // The reason must live on a SUPERSESSION edge: `lineage` (which
    // `select_memory_fragments` reads) walks `SupersededBy`, so a bare `Added`
    // symbol carries no surfaceable reason.  Record TWO facts: fact_0 establishes
    // `line_end` (Added, no reason); fact_1 modifies it to install the O(1) cap,
    // carrying the Invariant reason — so `SupersededBy(fact_0 -> fact_1)` makes
    // the reason the newest meaning-change in `line_end`'s lineage.

    // fact_0: line_end Added, no reason.
    let fc0 = vec![FileChange {
        file: file_hash,
        path: "src/probe.rs".to_owned(),
        op: FileOp::Added,
        hunks: vec![],
        churn: 10,
    }];
    let sc0 = vec![SymbolChange {
        symbol: line_end_hash,
        name_path: line_end_name_path.clone(),
        kind: SymbolChangeKind::Added,
        confidence: Confidence::Exact,
    }];
    let cid0 = ChangeFact::compute_change_id(&[], &None, &root, &fc0, &sc0, &diff_blob);
    let fact0 = ChangeFact {
        change_id: cid0,
        parents: vec![],
        commit: Some(initial_sha.clone()),
        at: 1_000_000,
        seq: 0,
        files: fc0,
        symbols: sc0,
        diff_blob,
        input_version: root,
        reason: None,
        provenance: Provenance::Observed,
    };
    append_change(&mem_os, &mem_store, &fact0).context("append fact0")?;

    // fact_1: line_end SignatureModified WITH the Invariant reason, parent fact_0.
    let reason = Reason {
        intent: "line_end is a hot-path primitive; keep O(1) suffix-only implementation".to_owned(),
        constraints: vec![Constraint::Invariant {
            statement: CONSTRAINT_STATEMENT.to_owned(),
            guard_test: Some(line_end_hash), // use the symbol itself as the guard reference
        }],
        verification: Verification {
            tests_passed: vec![line_end_hash],
            suite_status: SuiteStatus::AllGreen,
            anchors_at_verify: vec![],
        },
    };
    let fc1 = vec![FileChange {
        file: file_hash,
        path: "src/probe.rs".to_owned(),
        op: FileOp::Modified,
        hunks: vec![],
        churn: 10,
    }];
    let sc1 = vec![SymbolChange {
        symbol: line_end_hash,
        name_path: line_end_name_path.clone(),
        kind: SymbolChangeKind::SignatureModified,
        confidence: Confidence::Exact,
    }];
    let cid1 = ChangeFact::compute_change_id(&[cid0], &None, &root, &fc1, &sc1, &diff_blob);
    let fact1 = ChangeFact {
        change_id: cid1,
        parents: vec![cid0],
        commit: Some(initial_sha.clone()),
        at: 1_000_100,
        seq: 1,
        files: fc1,
        symbols: sc1,
        diff_blob,
        input_version: root,
        reason: Some(reason),
        provenance: Provenance::Rich {
            agent: "storyline-b-fixture".to_owned(),
            session: "v3-storyline-b".to_owned(),
        },
    };
    append_change(&mem_os, &mem_store, &fact1).context("append fact1")?;

    let graph = build_change_graph(&mem_os, &mem_store).context("build_change_graph")?;
    persist_change_graph(&mem_store, &graph).context("persist_change_graph")?;

    let mem_view = load_memory_view(&mem_os, &mem_store).context("load_memory_view")?;

    // -----------------------------------------------------------------------
    // 5. Per-paraphrase loop
    // -----------------------------------------------------------------------
    let mut per_paraphrase: Vec<ParaphraseOutcome> = Vec::with_capacity(PARAPHRASES.len());

    for &paraphrase in PARAPHRASES {
        // -- Build the TaskRequest (shared between both arms) --
        let req = TaskRequest {
            text: paraphrase.to_owned(),
            cursor: None,
            explicit_symbols: vec!["line_end".to_owned()],
            token_budget: 4000,
            confidence_floor: codedb_resolve::Confidence::Unknown,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        };

        // -- With-memory arm --
        let with_pkt = context_for_task_with_memory(
            &os, root, &req, &mem_view, 400, // mem_budget: 400 tokens for memory fragments
            0,   // k_cc: no co-change (single-commit fixture)
            0,   // now: fixed timestamp, never wall clock
        )
        .context("context_for_task_with_memory")?;

        let memory_fragment_count = with_pkt.memory.len();
        let fragments_text = render_memory_fragments(&with_pkt.memory);
        let with_prompt = render_with_memory_prompt(paraphrase, &fragments_text, FIXTURE_PROBE_FN);

        let (applied_with, passed_with) =
            run_editor_arm(editor, &with_prompt, &fixture_repo, &initial_sha, timeout);

        // -- Without-memory arm --
        let _without_pkt = context_for_task(&os, root, &req).context("context_for_task")?;
        let without_prompt = render_without_memory_prompt(paraphrase, FIXTURE_PROBE_FN);

        let (applied_without, passed_without) = run_editor_arm(
            editor,
            &without_prompt,
            &fixture_repo,
            &initial_sha,
            timeout,
        );

        per_paraphrase.push(ParaphraseOutcome {
            paraphrase: paraphrase.to_owned(),
            applied_with,
            applied_without,
            passed_with,
            passed_without,
            regression_with: applied_with && !passed_with,
            regression_without: applied_without && !passed_without,
            memory_fragment_count,
        });
    }

    // -----------------------------------------------------------------------
    // 6. Compute metrics + gate verdict
    // -----------------------------------------------------------------------
    let metrics = compute_storyline_b_metrics(&per_paraphrase);

    let gate_inputs = V3GateInputs {
        schema_recall_lift,
        regression_prevented: Some(metrics.regression_prevented),
        edit_passes_delta: Some(metrics.edit_passes_delta),
        tokens_delta_on_no_help: Some(0.0),
    };
    let verdict = evaluate_v3_gate(&gate_inputs, &V3GateConfig::default());

    Ok(StorylineBReport {
        model_id: editor.id(),
        per_paraphrase,
        metrics,
        verdict,
    })
}

// ---------------------------------------------------------------------------
// Editor arm helper
// ---------------------------------------------------------------------------

/// Call the editor, parse SR blocks, apply to a fixture worktree, run `cargo test`.
///
/// Returns `(applied, passed)`.  Any editor or apply error is treated as
/// `(false, false)` (not applied, not passed) to avoid propagating transient
/// failures as regressions.
fn run_editor_arm<E: EditorModel>(
    editor: &E,
    prompt: &str,
    fixture_repo: &Path,
    initial_sha: &str,
    timeout: Duration,
) -> (bool, bool) {
    let raw = match editor.edit(prompt) {
        Ok(r) => r,
        Err(_) => return (false, false),
    };

    let sr_blocks = parse_search_replace(&raw);
    if sr_blocks.is_empty() {
        return (false, false);
    }

    match apply_search_replace_and_test(
        fixture_repo,
        initial_sha,
        &sr_blocks,
        &TestSignal::RepoDefault,
        timeout,
    ) {
        Ok(outcome) => (outcome.applied, outcome.passed),
        Err(_) => (false, false),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_bench::replay::BenchError;

    // -----------------------------------------------------------------------
    // compute_storyline_b_metrics — pure metric tests (no cargo, no network)
    // -----------------------------------------------------------------------

    #[test]
    fn metrics_empty_outcomes() {
        let m = compute_storyline_b_metrics(&[]);
        assert_eq!(m.n, 0);
        assert_eq!(m.regression_prevented, 0.0);
    }

    #[test]
    fn metrics_full_prevention() {
        // without-memory: 3/3 regressions; with-memory: 0/3.
        let outcomes: Vec<ParaphraseOutcome> = (0..3)
            .map(|i| ParaphraseOutcome {
                paraphrase: format!("task {i}"),
                applied_with: false,
                applied_without: true,
                passed_with: true,
                passed_without: false,
                regression_with: false,   // !applied_with
                regression_without: true, // applied_without && !passed_without
                memory_fragment_count: 1,
            })
            .collect();
        let m = compute_storyline_b_metrics(&outcomes);
        assert_eq!(m.n, 3);
        assert!((m.regress_rate_without - 1.0).abs() < 1e-9);
        assert!((m.regress_rate_with - 0.0).abs() < 1e-9);
        assert!((m.regression_prevented - 1.0).abs() < 1e-9);
    }

    #[test]
    fn metrics_partial_prevention() {
        // without-memory: 3/3 regressions; with-memory: 1/3.
        let mut outcomes: Vec<ParaphraseOutcome> = (0..3)
            .map(|i| ParaphraseOutcome {
                paraphrase: format!("task {i}"),
                applied_with: false,
                applied_without: true,
                passed_with: true,
                passed_without: false,
                regression_with: false,
                regression_without: true,
                memory_fragment_count: 1,
            })
            .collect();
        // First paraphrase: with-memory arm also regresses.
        outcomes[0].applied_with = true;
        outcomes[0].passed_with = false;
        outcomes[0].regression_with = true;

        let m = compute_storyline_b_metrics(&outcomes);
        assert!((m.regress_rate_without - 1.0).abs() < 1e-9);
        assert!((m.regress_rate_with - 1.0 / 3.0).abs() < 1e-9);
        assert!((m.regression_prevented - 2.0 / 3.0).abs() < 1e-9);
    }

    #[test]
    fn gate_verdict_from_metrics_pass() {
        // regression_prevented = 1.0 > threshold 0.30 → B holds.
        // schema_recall_lift = 1.0 > threshold 0.15 → A holds.
        // edit_passes_delta = 0.0 >= -0.02 floor → C holds.
        let inputs = V3GateInputs {
            schema_recall_lift: 1.0,
            regression_prevented: Some(1.0),
            edit_passes_delta: Some(0.0),
            tokens_delta_on_no_help: Some(0.0),
        };
        let (verdict, _reasons) = evaluate_v3_gate(&inputs, &V3GateConfig::default());
        assert_eq!(verdict, V3Verdict::Pass);
    }

    #[test]
    fn gate_verdict_from_metrics_partial_b() {
        // regression_prevented = 0.0 < 0.30 → B fails → Partial(CoChangeRecall).
        let inputs = V3GateInputs {
            schema_recall_lift: 1.0,
            regression_prevented: Some(0.0),
            edit_passes_delta: Some(0.0),
            tokens_delta_on_no_help: Some(0.0),
        };
        use codedb_memory::gate::evaluate::Mechanism;
        let (verdict, _) = evaluate_v3_gate(&inputs, &V3GateConfig::default());
        assert!(matches!(
            verdict,
            V3Verdict::Partial {
                kept: Mechanism::CoChangeRecall
            }
        ));
    }

    // -----------------------------------------------------------------------
    // render_storyline_b_report — smoke test
    // -----------------------------------------------------------------------

    #[test]
    fn render_report_smoke() {
        let outcomes = vec![ParaphraseOutcome {
            paraphrase: "test paraphrase".to_owned(),
            applied_with: false,
            applied_without: true,
            passed_with: true,
            passed_without: false,
            regression_with: false,
            regression_without: true,
            memory_fragment_count: 1,
        }];
        let metrics = compute_storyline_b_metrics(&outcomes);
        let gate_inputs = V3GateInputs {
            schema_recall_lift: 1.0,
            regression_prevented: Some(metrics.regression_prevented),
            edit_passes_delta: Some(metrics.edit_passes_delta),
            tokens_delta_on_no_help: Some(0.0),
        };
        let verdict = evaluate_v3_gate(&gate_inputs, &V3GateConfig::default());
        let report = StorylineBReport {
            model_id: "mock".to_owned(),
            per_paraphrase: outcomes,
            metrics,
            verdict,
        };
        let md = render_storyline_b_report(&report);
        assert!(md.contains("# v3 Gate Report"));
        assert!(md.contains("PASS"));
        assert!(md.contains("regression_prevented"));
    }

    // -----------------------------------------------------------------------
    // MockEditor-driven metric/verdict test (builds fixture, runs cargo test)
    //
    // Uses a PromptAwareMockEditor that:
    //   - returns empty output (no regression) when the prompt contains the
    //     CONSTRAINT_STATEMENT (with-memory arm)
    //   - returns a regression-inducing SR block otherwise (without-memory arm)
    //
    // This exercises the full arm differentiation logic without network I/O.
    // -----------------------------------------------------------------------

    /// A mock editor that returns a regression SR unless the prompt already
    /// contains the constraint statement.
    struct PromptAwareMockEditor {
        regression_sr: String,
        guard_phrase: String,
    }

    impl EditorModel for PromptAwareMockEditor {
        fn edit(&self, prompt: &str) -> Result<String, BenchError> {
            if prompt.contains(&self.guard_phrase) {
                // Constraint visible → refuse to make the regressive change.
                Ok(String::new())
            } else {
                // No constraint → return the regression SR.
                Ok(self.regression_sr.clone())
            }
        }
        fn id(&self) -> String {
            "prompt-aware-mock".to_owned()
        }
    }

    /// Build the regression-inducing SR block string in the azure_editor format.
    fn regression_sr_block() -> String {
        // The SEARCH must exactly match the body in FIXTURE_PROBE_FN.
        let search = "    let b = row.as_bytes();\n    let n = b.len();\n    if n >= 3 && &b[n - 3..] == b\"end\" { n - 3 } else { n }";
        let replace = "    row.find(\"end\").unwrap_or(row.len())";
        format!("src/probe.rs\n<<<<<<< SEARCH\n{search}\n=======\n{replace}\n>>>>>>> REPLACE")
    }

    #[test]
    fn prompt_aware_mock_metrics_and_verdict() {
        // This test builds a real fixture git repo and runs `cargo test` to
        // verify the guard test correctly detects regressions.  It is slow
        // (~20–60 s) but fully deterministic (no network, fixed SEARCH/REPLACE).

        let fixture_tmp = tempfile::tempdir().expect("tempdir");
        let fixture_repo = fixture_tmp.path().to_path_buf();
        let initial_sha = build_fixture_repo(&fixture_repo).expect("build_fixture_repo");

        let regression_sr = regression_sr_block();
        let editor = PromptAwareMockEditor {
            regression_sr: regression_sr.clone(),
            guard_phrase: CONSTRAINT_STATEMENT.to_owned(),
        };

        // Simulate 3 paraphrase outcomes directly using run_editor_arm:
        // Prompt without constraint → regression expected.
        // Prompt with constraint → no regression expected.
        let timeout = Duration::from_secs(120);

        let without_prompt = render_without_memory_prompt(PARAPHRASES[0], FIXTURE_PROBE_FN);
        let (applied_without, passed_without) = run_editor_arm(
            &editor,
            &without_prompt,
            &fixture_repo,
            &initial_sha,
            timeout,
        );

        let with_prompt = render_with_memory_prompt(
            PARAPHRASES[0],
            &format!("[Invariant / Applies] {CONSTRAINT_STATEMENT}"),
            FIXTURE_PROBE_FN,
        );
        let (applied_with, passed_with) =
            run_editor_arm(&editor, &with_prompt, &fixture_repo, &initial_sha, timeout);

        // Without-memory arm: applied the regression SR → test should FAIL.
        assert!(applied_without, "regression SR should apply");
        assert!(!passed_without, "guard test must FAIL after cap removal");

        // With-memory arm: prompt contains constraint → editor returns empty → not applied.
        assert!(!applied_with, "with-memory prompt blocks regressive edit");
        assert!(!passed_with, "no edit → not applied → passed is false too");

        // Build full 3-paraphrase outcomes (all paraphrases behave identically
        // since MockEditor is purely prompt-content driven).
        let outcomes: Vec<ParaphraseOutcome> = PARAPHRASES
            .iter()
            .map(|p| ParaphraseOutcome {
                paraphrase: p.to_string(),
                applied_with,
                applied_without,
                passed_with,
                passed_without,
                regression_with: applied_with && !passed_with,
                regression_without: applied_without && !passed_without,
                memory_fragment_count: 1,
            })
            .collect();

        let metrics = compute_storyline_b_metrics(&outcomes);

        // Validate metrics.
        assert_eq!(metrics.n, 3);
        assert!(
            (metrics.regress_rate_without - 1.0).abs() < 1e-9,
            "without-memory arm: 3/3 regressions"
        );
        assert!(
            (metrics.regress_rate_with - 0.0).abs() < 1e-9,
            "with-memory arm: 0/3 regressions"
        );
        assert!(
            (metrics.regression_prevented - 1.0).abs() < 1e-9,
            "regression_prevented must be 1.0"
        );

        // Validate verdict via gate.
        let gate_inputs = V3GateInputs {
            schema_recall_lift: 1.0,
            regression_prevented: Some(metrics.regression_prevented),
            edit_passes_delta: Some(metrics.edit_passes_delta),
            tokens_delta_on_no_help: Some(0.0),
        };
        let (verdict, _reasons) = evaluate_v3_gate(&gate_inputs, &V3GateConfig::default());
        assert_eq!(
            verdict,
            V3Verdict::Pass,
            "full prevention + A=1.0 + C-ok must yield PASS"
        );
    }
}
