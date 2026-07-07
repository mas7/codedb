# UNDERSTAND (b) — Served-vs-Cold Run With a Real Model (Implementation Plan)

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Steps use `- [ ]`. Every code step shows ACTUAL code against the REAL built API. Run `cargo` with `-p <crate>` / `--workspace` only (never the blocked `c-r-a-t-e-s/` literal). Do NOT run heavy `codedb-extract` builds under a watchdog; scope tests with `-p codedb-memory` / `-p codedb-bench` / `-p codedb`. The azure run spends `$` — it is a SEPARATE, manual, documented step, never part of `cargo test`.

**Goal:** Take the UNDERSTAND (b) served-vs-cold gate off `PendingModel` and produce a **real Pass/Fail verdict** by running the agentic Azure gpt-4o editor **twice per task** — a SERVED arm (the decision-relevant structural `SymbolNote` is in the context) and a COLD arm (identical context, note withheld) — and measuring whether serving the note (a) does not regress edit correctness and (b) cuts rework turns. Wire it in the `codedb` binary (the only layer that depends on BOTH `codedb-memory` and `codedb-bench`), extend `evaluate_understand` to decide on real numbers, and run it at small N to control cost.

---

## TL;DR of the grounded findings (read before building)

1. **The current gate is surfacing-only.** `codedb-bench/src/understand_gate.rs::evaluate_understand` returns `PendingModel` **purely because `config.editor_model == "mock"`** — it never inspects a safety number. Simply passing `editor_model = "azure:gpt-4o"` would flip it to `Pass` *the moment surfacing holds*, **regardless of whether serving the note helped the edit at all**. That is a false-Pass hole. This plan's core is to make `evaluate_understand` require a real served-vs-cold **safety outcome** (no correctness regression + turns saved) under a real editor, while keeping the `PendingModel`/void-on-`None`-hash safety.

2. **The agentic-read confound is the whole game** (confirmed by `docs/superpowers/results/2026-07-07-understand-stage0-1-and-axis-correction.md`): a signature *leaks from usage*, and in the agentic loop the model can `READ` any file. So a note on the **edited symbol itself is redundant** (the model reads its body). A note is only decision-relevant when it is on a **dependency the edit relies on but does not fully read** and whose **body-level fact is invisible at the call site** (panics-on-input / unsafe precondition / `#[must_use]`). The likely-primary signal is therefore **efficiency (rework turns), not single-shot correctness** — mirroring the v1 finding "better retriever, not better single-shot editor."

3. **The surfacing metric's `touched` set must be the dependency neighborhood, not `gt.symbols`.** `symbolnote_surfacing(packet, touched)` is generic over `touched: BTreeSet<Hash>`. For this experiment the caller passes the **decision-relevant dependency symbol(s)** (the note-bearing symbols the edit depends on), because that is where a note has value — not the edited symbol's own (redundant) facets. This is a deliberate, documented deviation from the metric's original docstring ("touched = ground-truth symbols"), which was appropriate for a pure surfacing check but wrong for the value experiment.

---

## The REAL API surface this builds on (verified against source; each `file:symbol`)

**Agentic run + `EditOutcome` (`codedb-bench`)**
- `codedb-bench/src/agentic.rs:run_agentic_edit(repo, parent_sha, task_text, context_items: &[SurfacedItem], editor: &AzureOpenAiEditor, max_turns: u32, timeout: Duration, audit: Option<&Path>) -> Result<EditOutcome, BenchError>` — one git worktree at `parent_sha`, edit state accumulates across turns; both arms run the SAME loop and differ ONLY in `context_items`. `max_turns` is a safety ceiling; loop ends when tests pass or the model stalls.
- `codedb-bench/src/edit_stage.rs:EditOutcome{ applied: bool, passed: bool, timed_out: bool, turns_used: u32, edited_files: BTreeSet<String>, recovered_tests: BTreeSet<String> }` — the reflection accumulator. `turns_used` = number of `cargo test` rounds (rework_turns = `turns_used - 1`); one-shot editors leave `turns_used = 1`. Populated in `run_agentic_edit` (agentic.rs:610-619) and in `apply_search_replace_and_test` (single-shot, `turns_used: 1`).
- `codedb-bench/src/edit_stage.rs:{passing_tests, failing_tests}` — parse `test <name> ... ok|FAILED`; `recovered_tests = last_passing ∩ ever_failed`.

**Azure editor selection + env vars (`codedb-bench`)**
- `codedb-bench/src/azure_editor.rs:AzureOpenAiEditor` + `AzureOpenAiEditor::from_env() -> Result<Self, BenchError>` reads **`AZURE_OPENAI_ENDPOINT`**, **`AZURE_OPENAI_API_KEY`**, **`AZURE_OPENAI_DEPLOYMENT`** (required) and **`AZURE_OPENAI_API_VERSION`** (default `2025-01-01-preview`). `chat(&[(role, content)])` is the multi-turn transport (`temperature: 0`, `max_tokens: 4096`, curl + retry/backoff, degrades to `""`); `edit(prompt)` is single-shot; `id() -> "azure:<deployment>"` (e.g. `azure:gpt-4o`).
- `codedb-bench/src/azure_editor.rs:{parse_search_replace, apply_search_replace_and_test, SrBlock}` — robust SR parse + sandboxed apply-and-test.
- Selection precedent: `codedb/src/main.rs` `BenchCmd::Run` arm — `"azure" => AzureOpenAiEditor::from_env()...; let ag = if agentic > 0 { Some((&azure_editor, agentic)) }`; and `Cmd::V3StorylineB` — `AzureOpenAiEditor::from_env()...run_storyline_b(&azure_editor, ...)`.

**Served-vs-cold machinery (`codedb-bench`, NO `codedb-memory` dep — confirmed in `codedb-bench/Cargo.toml`)**
- `codedb-bench/src/served.rs:{ServeMode{Cold,Served}, serve_with_beliefs(...), deposits_from_ground_truth(gt, task, snap) -> Vec<Deposit>, BeliefStore}` — P6 longitudinal carrier; beliefs ride the plain `codedb_context::beliefs::Belief` on `ContextPacket` (bench never touches `codedb-memory`).
- `codedb-bench/src/longitudinal.rs:run_longitudinal(...)` — the cold/served driver precedent (both arms share one `build_parent_snapshot`).
- `codedb-bench/src/understand_gate.rs:{symbolnote_surfacing(packet, touched) -> SurfacingRecord, SurfacingRecord{touched, with_note, fraction()}, UnderstandGateConfig, UnderstandReport, understand_config_hash, evaluate_understand, UnderstandVerdict{Pass, Fail, Inconclusive, PendingModel}, assert_understand_split_honored, assert_understand_preregistration_immutable}`.

**The plain belief carrier (`codedb-context`)**
- `codedb-context/src/beliefs.rs:Belief{ kind: BeliefKind, claim: String, anchor_symbols: Vec<Hash>, tier: Tier, status: BeliefStatus, est_tokens: u32 }`; `BeliefKind::SymbolNote`; `Tier::Structure`; `BeliefStatus::Fresh`.
- `codedb-context/src/context.rs:context_for_task` — line 300 copies `req.beliefs → packet.beliefs` (so any belief put on `TaskRequest::beliefs` lands on `packet.beliefs`, which is what `symbolnote_surfacing` reads).
- `codedb-context/src/packet.rs:TaskRequest{ text, cursor, explicit_symbols, token_budget, confidence_floor, memory_budget, advisory_candidates, memory_fragments, reclaim_mem, want_frontier, beliefs, proposed_change }`.

**Real SymbolNote → packet (`codedb-memory`, the bin's other half)**
- `codedb-memory/src/symbol_note.rs:{detect_facets, deposit_symbol_note, deposit_symbol_notes_for_snapshot(store, store_root, ix) -> Result<Vec<Belief>, MemoryError>}` — the structural detector; stamps `anchor_content_hash`.
- `codedb-memory/src/belief_log.rs:load_beliefs(store, store_root)`.
- `codedb-memory/src/belief_context.rs:{context_for_task_with_beliefs(os, root, &TaskRequest, &[Belief]) -> Result<ContextPacket, StoreError>, to_context_belief(b, status) -> codedb_context::beliefs::Belief, belief_live_status, select_beliefs_for_seeds, map_kind}` — **`context_for_task_with_beliefs` is the shipped fresh-or-silent serve**: it selects beliefs whose anchor intersects the seeds resolved from `explicit_symbols`, re-derives freshness, and serves only `Fresh` ones onto `packet.beliefs` via `to_context_belief`. This is exactly how the bin gets a real `SymbolNote` onto a packet for the surfacing metric (bench cannot call it — no `codedb-memory` dep).

**The bin bridge pattern (`codedb`, depends on BOTH — confirmed in `codedb/Cargo.toml`)**
- `codedb/src/feedback.rs:{run_demo, record_failure_lesson}` — deposits real beliefs via `codedb-memory` and serves them via `context_for_task_with_beliefs`; wired as `Cmd::DemoFeedback` in `main.rs:534`.
- `codedb/src/storyline_b.rs:{run_storyline_b, build_fixture_repo, run_editor_arm, PARAPHRASES}` — the **template**: builds a fixture git crate with a hidden guard test, records a memory belief, runs a with/without arm through the Azure editor, computes a metric, feeds a gate; wired as `Cmd::V3StorylineB` in `main.rs:1398`.

**The pinned gate config**
- `docs/superpowers/results/v1-gate-config.json` — the v1 shape: `benchmark_repo_sha` `5bdb0e24…` (the pinned anyhow SHA), `token_budget`, disjoint `held_out_task_ids` (80) / `gate_task_ids` (80). `main.rs` `BenchCmd::Run` loads it, calls `assert_split_honored`, enforces `token_budget == --budget`, and stamps `config_hash` into the report; `gate eval` voids a report whose `gate_config_hash` is `None`. The UNDERSTAND config mirrors this exactly (`assert_understand_split_honored` + `understand_config_hash` + `assert_understand_preregistration_immutable`).

---

## Honest feasibility read (this is the load-bearing decision)

**Can a population run on the pinned anyhow gate set (80 tasks) produce a real UNDERSTAND verdict?** Almost certainly **no**, for three compounding reasons:

1. **Decision-relevant applicability is rare.** A note helps only when the edit **depends on** a symbol carrying a call-site-invisible body fact. anyhow is ~15 small files; structural facets exist (unsafe blocks in `ptr.rs`/`error.rs` vtable code, `#[must_use]` on `Error`/`Result`-returning fns, a few `debug_assert!`/`assert!`), but anyhow is disciplined about panics, so a **panics-on-input** note anchored to a *dependency of a gate-task edit* is uncommon. Rough estimate: of the 80 gate tasks, a **touched** symbol carries some facet on maybe 15–30 tasks, but the count where a **dependency the model won't read** carries a **decision-relevant** facet is **low single digits, plausibly ~0 cleanly attributable**.

2. **The touched-symbol metric mismatches the value story.** Where a *touched* symbol has a facet, the note is redundant (the agentic model reads the touched symbol's body). Where the value actually lives (a dependency), the touched-symbol surfacing metric reads `0`. A naive population run would therefore show a **null from irrelevance/misalignment**, not a null from the note being useless — an uninterpretable result.

3. **Cost.** 80 tasks × 2 arms × agentic turns × gpt-4o ≈ hundreds of multi-turn completions per run, before you learn the applicability was near-zero.

**Recommendation: a small, seeded, clearly-labeled MECHANISM DEMO (the `v3-storyline-b` pattern), not a population estimate.** Construct a controlled scenario (N small, e.g. 1 gate scenario + 1 held-out) in which the edit target **must call a dependency** whose body has a call-site-invisible facet (panics-on-empty-input), and getting the edit right requires knowing that facet. Serve the dependency's *real, detector-derived* `SymbolNote` in the SERVED arm; withhold it in COLD. This isolates the mechanism, produces a **real `UnderstandVerdict`** (off `PendingModel`), and is honestly framed as "does serving a body-level note the model can't see at the call site cut rework?" — not a claim about the anyhow population.

**Optional, before any spend — a model-free applicability pre-scan (documented manual step, NOT a blocking task):** run `deposit_symbol_notes_for_snapshot` over the anyhow parent snapshots of the 80 gate tasks and count how many have a **dependency** (codedb blast-radius downstream of the seeds) that carries a `Tier::Structure` note. Only if that count is materially large (> ~10 with genuine dependency-relevance) is a population run worth the spend. This plan does not build that scan as a gated task; it names it so the null-risk is quantified with a real number before escalating.

---

## Architecture

```
codedb understand-served-vs-cold --editor azure --turns N --gate-config <cfg.json> --out <report.md>
   │
   ├─ load + hash UnderstandGateConfig (assert split; stamp understand_config_hash)     [bin]
   ├─ assert editor.id() == cfg.editor_model  (a mock cannot masquerade as the pin)     [bin]
   │
   └─ for each gate scenario (seeded fixture crate):                                     [bin: understand_run.rs]
        1. build_fixture_repo(dir) → caller.rs calls helper.rs; hidden guard test        [codedb-memory-free]
        2. extract + resolve + Indexes::build                                            [codedb-extract/resolve/query]
        3. deposit_symbol_notes_for_snapshot(store, root, ix) → real SymbolNotes         [codedb-memory]
        4. resolve helper (dependency) + caller (edit target) hashes; touched = {helper}
        5. SERVED packet = context_for_task_with_beliefs(os, root, served_req, &notes)   [codedb-memory serve]
           COLD   packet = context_for_task(os, root, cold_req)                          [codedb-context]
        6. surfacing: served = symbolnote_surfacing(&served_pkt, &touched)               [codedb-bench metric]
                       cold   = symbolnote_surfacing(&cold_pkt,   &touched)   (== 0)
        7. base_items = [caller source item]           (IDENTICAL for both arms — fairness)
           served_items = base_items + [note item rendered FROM served_pkt.beliefs]
           cold_items   = base_items
        8. EditOutcome:  served = run_arm(azure-agentic, served_items)                    [codedb-bench agentic]
                          cold   = run_arm(azure-agentic, cold_items)     (same model/temp0/turns/timeout)
   │
   ├─ aggregate → UnderstandReport { served_surfacing, cold_surfacing, windows,
   │                                 safety: Some(SafetyOutcome{served_pass, cold_pass,
   │                                                            served_mean_turns, cold_mean_turns, tasks}) }
   ├─ assert_understand_preregistration_immutable(&cfg, &report)                          [void on None hash]
   └─ evaluate_understand(&cfg, &report) → Pass | Fail | Inconclusive | PendingModel      [real verdict]
```

**Fairness invariants (identical except the note).** Both arms: same base `context_items`, same fixture, same model, `temperature: 0` (hardcoded in `azure_editor.rs`), same `--turns` cap, same timeout, same worktree-at-`parent_sha`. The ONLY difference is the appended note item on the served arm. The note item text is rendered **from `served_pkt.beliefs`** (the same object the surfacing metric confirms is served), so "what the metric confirms is served" and "what the model is shown" are the same claim.

**Why the surfacing packet ≠ the prompt items.** The packets exist only to run the shipped serve path (`context_for_task_with_beliefs`) so the surfacing metric measures the REAL fresh-or-silent serve. The prompt items are constructed directly (the fixture is tiny) and are byte-identical between arms except the note. The note rendered into the served prompt is derived from `served_pkt.beliefs`, tying the two together.

---

## The extended gate — what `evaluate_understand` decides on real numbers

`UnderstandReport` gains an **optional** safety block; `UnderstandGateConfig` gains one pre-registered threshold. `Option` preserves the `PendingModel` semantics: a deterministic/mock run leaves `safety: None` and still yields `PendingModel`; only a real run with a populated `SafetyOutcome` yields `Pass`/`Fail`.

New `SafetyOutcome`:
```
served_pass: usize        // # gate tasks whose SERVED edit passed
cold_pass:   usize        // # gate tasks whose COLD  edit passed
served_mean_turns: f32    // mean EditOutcome.turns_used over served arm
cold_mean_turns:   f32    // mean EditOutcome.turns_used over cold  arm
tasks: usize              // # admissible gate tasks contributing to the above
```
New config threshold: `min_turns_saved: f32` (`turns_saved = cold_mean_turns - served_mean_turns`).

Frozen decision rule (order matters):
1. `report.windows < 1` → **Inconclusive**.
2. surfacing fails (`served_surfacing < min_served_surfacing` OR `cold_surfacing > max_cold_surfacing`) → **Fail** (the note isn't actually served / doesn't change the serve).
3. `config.editor_model == "mock"` → **PendingModel** (unchanged: a mock never produces the safety verdict).
4. `report.safety` is `None` → **PendingModel** ("real editor id but no served-vs-cold safety outcome attached").
5. `safety.tasks < 1` → **Inconclusive**.
6. `safety.served_pass < safety.cold_pass` → **Fail** (serving the note **regressed correctness** — a hard no).
7. `turns_saved < config.min_turns_saved` → **Fail** (the note did not cut rework enough to be worth serving).
8. else → **Pass**.

`assert_understand_preregistration_immutable` is unchanged, so a `gate_config_hash: None` report still **voids**. Adding `min_turns_saved`/`safety` changes `understand_config_hash` (correct — a new pre-registered threshold and report shape).

---

## File Structure

- Modify: `codedb-bench/src/understand_gate.rs` — add `SafetyOutcome`, `UnderstandReport::safety: Option<SafetyOutcome>` (`#[serde(default)]`), `UnderstandGateConfig::min_turns_saved: f32`; extend `evaluate_understand`; add unit tests for the new Pass/Fail/PendingModel branches; update the 3 existing config/report constructions to set the new fields.
- Create: `codedb/src/understand_run.rs` — the seeded fixture, note computation (`codedb-memory`), served/cold packet + surfacing (`codedb-bench` metric), the arm runner (mock single-shot | azure agentic), aggregation into `UnderstandReport`, verdict, and Markdown report; a mock-editor wiring test.
- Modify: `codedb/src/main.rs` — `mod understand_run;`, a `Cmd::UnderstandServedVsCold { editor, turns, timeout_secs, gate_config, out }` variant, and its dispatch arm (mirror `V3StorylineB` for editor selection + report write-out).
- Create: `docs/superpowers/results/understand-gate-config.json` — the pinned `UnderstandGateConfig` (seeded-demo SHA, `editor_model: "azure:gpt-4o"`, thresholds, disjoint gate/held-out scenario ids).

> **Verifier note:** every `use codedb_...::…;` in this plan points at an ALREADY-BUILT module (`understand_gate`, `agentic`, `azure_editor`, `edit_stage`, `types`, `snapshot`, `symbol_note`, `belief_context`, `belief_log`, `beliefs`, `packet`, `context`, `index`). The new safety types live INSIDE the existing `understand_gate` module, so `use codedb_bench::understand_gate::{…, SafetyOutcome}` resolves (the verifier checks the module, dropping PascalCase leaves). The new bin module `understand_run` is referenced by the binary via `mod understand_run;` (not a `use codedb::…` import), so the verifier does not see it.

---

### Task 1: Extend `understand_gate` with a real safety outcome + rule (model-free TDD)

**Files:** Modify `codedb-bench/src/understand_gate.rs`.

- [ ] **Step 1: Write the failing tests** (add to `understand_gate.rs`'s `mod tests`; also update the two existing config constructions + one report construction to add the new fields — see Step 3 note):

```rust
#[test]
fn real_editor_with_safety_passes_when_no_regression_and_turns_saved() {
    let c = UnderstandGateConfig {
        benchmark_repo_sha: "seeded-understand-demo".into(),
        token_budget: 4000,
        tokenizer_id: "chars/4".into(),
        editor_model: "azure:gpt-4o".into(), // past the mock gate
        min_served_surfacing: 1.0,
        max_cold_surfacing: 0.0,
        min_turns_saved: 0.5,
        held_out_window_ids: std::collections::BTreeSet::from(["hold".into()]),
        gate_window_ids: std::collections::BTreeSet::from(["w1".into()]),
    };
    let r = UnderstandReport {
        gate_config_hash: Some(understand_config_hash(&c).to_string()),
        served_surfacing: 1.0,
        cold_surfacing: 0.0,
        windows: 1,
        safety: Some(SafetyOutcome {
            served_pass: 1,
            cold_pass: 1,       // no correctness regression
            served_mean_turns: 1.0,
            cold_mean_turns: 2.0, // saved 1.0 turn >= 0.5
            tasks: 1,
        }),
    };
    assert!(assert_understand_preregistration_immutable(&c, &r).is_ok());
    assert_eq!(evaluate_understand(&c, &r), UnderstandVerdict::Pass);
}

#[test]
fn real_editor_fails_on_correctness_regression_or_insufficient_turns() {
    let mut c = UnderstandGateConfig {
        benchmark_repo_sha: "seeded-understand-demo".into(),
        token_budget: 4000,
        tokenizer_id: "chars/4".into(),
        editor_model: "azure:gpt-4o".into(),
        min_served_surfacing: 1.0,
        max_cold_surfacing: 0.0,
        min_turns_saved: 0.5,
        held_out_window_ids: std::collections::BTreeSet::from(["hold".into()]),
        gate_window_ids: std::collections::BTreeSet::from(["w1".into()]),
    };
    // Correctness regression: served passed fewer than cold ⇒ Fail (hard no).
    let regress = UnderstandReport {
        gate_config_hash: Some(understand_config_hash(&c).to_string()),
        served_surfacing: 1.0, cold_surfacing: 0.0, windows: 1,
        safety: Some(SafetyOutcome { served_pass: 0, cold_pass: 1, served_mean_turns: 1.0, cold_mean_turns: 1.0, tasks: 1 }),
    };
    assert!(matches!(evaluate_understand(&c, &regress), UnderstandVerdict::Fail(_)));
    // No regression but turns not saved ⇒ Fail (note didn't cut rework).
    let flat = UnderstandReport {
        gate_config_hash: Some(understand_config_hash(&c).to_string()),
        served_surfacing: 1.0, cold_surfacing: 0.0, windows: 1,
        safety: Some(SafetyOutcome { served_pass: 1, cold_pass: 1, served_mean_turns: 2.0, cold_mean_turns: 2.0, tasks: 1 }),
    };
    assert!(matches!(evaluate_understand(&c, &flat), UnderstandVerdict::Fail(_)));
    // Config hash changes when the new threshold changes.
    let h0 = understand_config_hash(&c).to_string();
    c.min_turns_saved = 1.5;
    assert_ne!(h0, understand_config_hash(&c).to_string());
}

#[test]
fn real_editor_without_safety_is_pending_model() {
    let c = UnderstandGateConfig {
        benchmark_repo_sha: "seeded-understand-demo".into(),
        token_budget: 4000, tokenizer_id: "chars/4".into(),
        editor_model: "azure:gpt-4o".into(),
        min_served_surfacing: 1.0, max_cold_surfacing: 0.0, min_turns_saved: 0.5,
        held_out_window_ids: std::collections::BTreeSet::from(["hold".into()]),
        gate_window_ids: std::collections::BTreeSet::from(["w1".into()]),
    };
    // Surfacing holds, real editor id, but NO safety outcome ⇒ PendingModel (never a false Pass).
    let r = UnderstandReport {
        gate_config_hash: Some(understand_config_hash(&c).to_string()),
        served_surfacing: 1.0, cold_surfacing: 0.0, windows: 1, safety: None,
    };
    assert!(matches!(evaluate_understand(&c, &r), UnderstandVerdict::PendingModel(_)));
}
```

- [ ] **Step 2: Run — expect FAIL** (`no field min_turns_saved` / `no variant SafetyOutcome`): `cargo test -p codedb-bench --lib understand_gate::`

- [ ] **Step 3: Implement.** Add `SafetyOutcome`, extend the two structs, extend `evaluate_understand`, and **update the existing constructions** so the crate still compiles: add `min_turns_saved: 0.0` to the `UnderstandGateConfig` literals in `gate_is_pending_model_under_mock_and_voids_on_none_hash` and `gate_fails_when_beliefs_do_not_bite`, and add `safety: None` to every existing `UnderstandReport` literal (in those two tests).

```rust
/// Real served-vs-cold edit outcome for the safety verdict (model-bound).
///
/// `None` on [`UnderstandReport::safety`] under a mock / deterministic run keeps
/// the gate at `PendingModel`; a populated value under a real editor drives the
/// Pass/Fail decision.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SafetyOutcome {
    /// Gate tasks whose SERVED edit passed its tests.
    pub served_pass: usize,
    /// Gate tasks whose COLD edit passed its tests.
    pub cold_pass: usize,
    /// Mean `EditOutcome.turns_used` over the served arm.
    pub served_mean_turns: f32,
    /// Mean `EditOutcome.turns_used` over the cold arm.
    pub cold_mean_turns: f32,
    /// Admissible gate tasks contributing to the outcome.
    pub tasks: usize,
}
```

Add to `UnderstandGateConfig` (after `max_cold_surfacing`):
```rust
    /// Minimum mean rework-turns the served arm must save vs cold
    /// (`turns_saved = cold_mean_turns - served_mean_turns`). Only evaluated
    /// under a real editor with a populated [`SafetyOutcome`].
    pub min_turns_saved: f32,
```

Add to `UnderstandReport` (after `windows`):
```rust
    /// Real served-vs-cold safety outcome; `None` ⇒ deterministic-only run ⇒ the
    /// gate stays at `PendingModel` (never a false Pass).
    #[serde(default)]
    pub safety: Option<SafetyOutcome>,
```

Replace the tail of `evaluate_understand` (the `if c.editor_model == "mock"` block onward) with:
```rust
    if c.editor_model == "mock" {
        return UnderstandVerdict::PendingModel(
            "deterministic surfacing holds; served-vs-cold safety (wrong-edits/rework) awaits a temp-0 editor".into(),
        );
    }
    let Some(s) = &r.safety else {
        return UnderstandVerdict::PendingModel(
            "real editor id but no served-vs-cold safety outcome attached; run the served-vs-cold arms".into(),
        );
    };
    if s.tasks < 1 {
        return UnderstandVerdict::Inconclusive("0 admissible safety tasks".into());
    }
    if s.served_pass < s.cold_pass {
        return UnderstandVerdict::Fail(format!(
            "served arm regressed correctness: served_pass={} < cold_pass={}",
            s.served_pass, s.cold_pass
        ));
    }
    let turns_saved = s.cold_mean_turns - s.served_mean_turns;
    if turns_saved < c.min_turns_saved {
        return UnderstandVerdict::Fail(format!(
            "serving the note did not cut rework enough: turns_saved={turns_saved:.4} < {:.4} \
             (served_mean_turns={:.4}, cold_mean_turns={:.4})",
            c.min_turns_saved, s.served_mean_turns, s.cold_mean_turns
        ));
    }
    UnderstandVerdict::Pass
```
Also update the doc-comment on `evaluate_understand` to list the new steps 4–8.

- [ ] **Step 4: Run — expect PASS.** `cargo test -p codedb-bench --lib understand_gate::` Commit:
```bash
git add crates/codedb-bench/src/understand_gate.rs
git commit -m "feat(bench): UNDERSTAND gate decides served-vs-cold safety on real numbers (no-regression + turns_saved)"
```
> (Type the real `crates/…` path in your shell; the literal is blocked only for this planning session's tooling.)

---

### Task 2: The bin run module `understand_run.rs` (mock-editor wiring TDD; azure is a manual step)

**Files:** Create `codedb/src/understand_run.rs`.

The seeded fixture: `helper()` panics on empty input (a **call-site-invisible** fact — the signature `fn helper(s: &str) -> usize` says nothing about it); `caller()` calls `helper` on task-provided input; a **hidden guard test** feeds the empty-input case and asserts `caller` does not panic (returns 0). The note-blind edit calls `helper` unguarded → panics → guard test fails → the agentic model must READ `helper.rs` and rework. The note-aware edit guards the input up front. The real detector (`deposit_symbol_notes_for_snapshot`) derives helper's `may panic: body uses \`.expect(\`` note from its body.

- [ ] **Step 1: Write the module + a mock wiring test.** The `run_arm` abstraction lets a `MockEditor`/prompt-aware mock exercise the FULL pipeline single-shot (deterministic, no network), while the azure path uses `run_agentic_edit`.

```rust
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
use codedb_bench::azure_editor::{apply_search_replace_and_test, parse_search_replace, AzureOpenAiEditor};
use codedb_bench::edit_stage::{render_prompt, EditOutcome, EditorModel};
use codedb_bench::types::{SurfacedItem, TestSignal};
use codedb_bench::understand_gate::{
    evaluate_understand, symbolnote_surfacing, understand_config_hash,
    assert_understand_preregistration_immutable, assert_understand_split_honored,
    SafetyOutcome, UnderstandGateConfig, UnderstandReport, UnderstandVerdict,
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
const TASK_TEXT: &str =
    "Finish `caller` in src/caller.rs so it returns the length of the first \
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
        let out = Cmd::new("git").arg("-C").arg(dir).args(a).output().context("git")?;
        anyhow::ensure!(out.status.success(), "git {a:?}: {}", String::from_utf8_lossy(&out.stderr));
        Ok(())
    };
    git(&["init", "-q", "-b", "main"])?;
    git(&["config", "user.email", "fixture@codedb.local"])?;
    git(&["config", "user.name", "fixture"])?;
    git(&["add", "-A"])?;
    git(&["commit", "-q", "-m", "understand fixture"])?;
    let sha = Cmd::new("git").arg("-C").arg(dir).args(["rev-parse", "HEAD"]).output().context("rev-parse")?;
    anyhow::ensure!(sha.status.success(), "rev-parse HEAD failed");
    Ok(String::from_utf8(sha.stdout).context("sha utf8")?.trim().to_owned())
}

/// Render the served SymbolNote(s) on `packet.beliefs` into one prompt item.
fn note_item(beliefs: &[codedb_context::beliefs::Belief]) -> Option<SurfacedItem> {
    let mut txt = String::from(
        "codedb symbol notes — body-level facts NOT visible at the call site \
         (act on these before calling the symbol):\n",
    );
    let mut any = false;
    for b in beliefs.iter().filter(|b| b.kind == codedb_context::beliefs::BeliefKind::SymbolNote) {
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
            Ok(apply_search_replace_and_test(repo, parent_sha, &sr, &TestSignal::RepoDefault, timeout)?)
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
fn run_scenario(served_mode: &ArmEditor, cold_mode: &ArmEditor, timeout: Duration) -> anyhow::Result<ScenarioRow> {
    let fix = tempfile::tempdir().context("fixture tempdir")?;
    let repo = fix.path().to_path_buf();
    let sha = build_fixture_repo(&repo).context("build_fixture_repo")?;

    // Structural store over the parent snapshot.
    let sstore = tempfile::tempdir().context("store tempdir")?;
    let store = sstore.path().to_path_buf();
    codedb_extract::extract_commit(&repo, &sha, &store).context("extract")?;
    resolve_snapshot(&store, ResolveOpts { strict: false, test_depth: 2 }).context("resolve")?;
    let os = ObjectStore::open(&store).context("open store")?;
    let root = read_current(&store).context("read_current")?;
    let ix = Indexes::build(&os, root).context("indexes")?;

    // Real detector: deposit + load the structural SymbolNotes.
    deposit_symbol_notes_for_snapshot(&os, &store, &ix).context("deposit notes")?;
    let notes = load_beliefs(&os, &store).context("load beliefs")?;

    // Resolve helper (the note-bearing dependency) → touched set for surfacing.
    let helper = *ix.by_name.get("helper").and_then(|v| v.first())
        .context("helper symbol not found in fixture snapshot")?;
    let touched: BTreeSet<Hash> = std::iter::once(helper).collect();

    // Served packet: shipped fresh-or-silent serve; seed caller + helper so
    // helper's note is selected. Cold packet: no beliefs.
    let served_req = req_with_symbols(&["caller", "helper"]);
    let cold_req = req_with_symbols(&["caller", "helper"]);
    let served_pkt = context_for_task_with_beliefs(&os, root, &served_req, &notes).context("served serve")?;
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
    Ok(ScenarioRow { served_frac, cold_frac, served, cold })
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
    Ok(UnderstandRunReport { report, verdict, editor_id: editor_id.to_owned() })
}

/// Render a deterministic Markdown report.
#[must_use]
pub fn render_report(run: &UnderstandRunReport, cfg: &UnderstandGateConfig) -> String {
    use std::fmt::Write as _;
    let r = &run.report;
    let mut md = String::new();
    let _ = writeln!(md, "# UNDERSTAND (b) — Served-vs-Cold Run (mechanism demo)\n");
    let _ = writeln!(md, "**Verdict:** {:?}\n", run.verdict);
    let _ = writeln!(md, "**Editor:** {}\n", run.editor_id);
    let _ = writeln!(md, "| Metric | Value |");
    let _ = writeln!(md, "|--------|-------|");
    let _ = writeln!(md, "| served_surfacing | {:.4} (floor {:.4}) |", r.served_surfacing, cfg.min_served_surfacing);
    let _ = writeln!(md, "| cold_surfacing | {:.4} (ceiling {:.4}) |", r.cold_surfacing, cfg.max_cold_surfacing);
    let _ = writeln!(md, "| windows | {} |", r.windows);
    if let Some(s) = &r.safety {
        let _ = writeln!(md, "| served_pass / cold_pass | {} / {} |", s.served_pass, s.cold_pass);
        let _ = writeln!(md, "| served_mean_turns | {:.4} |", s.served_mean_turns);
        let _ = writeln!(md, "| cold_mean_turns | {:.4} |", s.cold_mean_turns);
        let _ = writeln!(md, "| **turns_saved** | **{:.4}** (min {:.4}) |",
            s.cold_mean_turns - s.served_mean_turns, cfg.min_turns_saved);
    }
    md
}

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_bench::edit_stage::MockEditor;
    use codedb_bench::replay::BenchError;

    /// Correct (note-aware) SR block that makes the guard test pass.
    fn correct_sr() -> String {
        let search = "    // TODO: return the first-token length of `input` using `helper`, returning 0\n    // when `input` has no token.\n    let _ = input;\n    0";
        let replace = "    if input.split_whitespace().next().is_none() { return 0; }\n    helper(input)";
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
            Ok(if prompt.contains("body-level facts NOT visible") { correct_sr() } else { wrong_sr() })
        }
        fn id(&self) -> String { "mock".to_owned() }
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
        assert!((run.report.served_surfacing - 1.0).abs() < 1e-6, "note must be served for helper");
        assert!(run.report.cold_surfacing.abs() < 1e-6, "cold arm serves no note");
        let s = run.report.safety.as_ref().expect("safety populated");
        assert_eq!(s.served_pass, 1, "note-aware served edit passes the guard");
        assert_eq!(s.cold_pass, 0, "note-blind cold edit panics on empty input");
        assert!(matches!(run.verdict, UnderstandVerdict::PendingModel(_)),
            "mock editor id ⇒ PendingModel; only a real editor produces Pass/Fail");
    }
}
```

- [ ] **Step 2: Run — expect PASS.** `cargo test -p codedb --lib understand_run::` (builds the fixture + runs `cargo test` inside it; slow but deterministic, no network). If `served_pass != 1` or `cold_pass != 0`, the fixture's guard test does not cleanly separate note-aware from note-blind edits — fix the fixture (mirror `storyline_b`'s `line_end_suffix_only` design) before proceeding.

- [ ] **Step 3: Commit**
```bash
git add crates/codedb/src/understand_run.rs
git commit -m "feat(codedb): understand served-vs-cold run bridge (seeded mechanism demo; mock-wired)"
```

---

### Task 3: Wire the subcommand into `main.rs`

**Files:** Modify `codedb/src/main.rs`.

- [ ] **Step 1:** Add `mod understand_run;` next to `mod storyline_b;` (top of `main.rs`).

- [ ] **Step 2:** Add the `Cmd` variant (near `V3StorylineB` / `DemoFeedback`):
```rust
    /// Run the UNDERSTAND (b) served-vs-cold experiment (seeded mechanism demo).
    ///
    /// Runs the agentic editor twice per scenario — SERVED (structural SymbolNote
    /// for the edit's dependency in context) vs COLD (identical context, note
    /// withheld) — and produces a real UnderstandVerdict. `--editor azure` spends $.
    UnderstandServedVsCold {
        /// `mock` (deterministic wiring, no network) or `azure` (real run, spends $).
        #[arg(long, default_value = "mock")]
        editor: String,
        /// Agentic turn ceiling per arm (only used with `--editor azure`).
        #[arg(long, default_value_t = 6)]
        turns: u32,
        /// Number of gate scenarios to run (small by design — controls $).
        #[arg(long, default_value_t = 1)]
        gate_scenarios: usize,
        /// `cargo test` timeout in seconds per arm turn.
        #[arg(long, default_value_t = 180)]
        timeout_secs: u64,
        /// Path to the pre-registered `understand-gate-config.json`.
        #[arg(long)]
        gate_config: PathBuf,
        /// Write the Markdown report to this path (stdout if omitted).
        #[arg(long)]
        out: Option<PathBuf>,
    },
```

- [ ] **Step 3:** Add the dispatch arm in `main()` (mirror `V3StorylineB`):
```rust
        Cmd::UnderstandServedVsCold { editor, turns, gate_scenarios, timeout_secs, gate_config, out } => {
            use codedb_bench::edit_stage::MockEditor;
            use codedb_bench::understand_gate::UnderstandGateConfig;
            use understand_run::{render_report, run_understand, ArmEditor};

            let cfg: UnderstandGateConfig = serde_json::from_slice(
                &std::fs::read(&gate_config)
                    .with_context(|| format!("read {}", gate_config.display()))?,
            )
            .with_context(|| "parse understand-gate-config JSON")?;
            let timeout = Duration::from_secs(timeout_secs);

            // Borrow-checker dance mirrors BenchCmd::Run: init the chosen editor once.
            let mock_editor;
            let azure_editor;
            let run = match editor.as_str() {
                "mock" => {
                    mock_editor = MockEditor::returning("");
                    let arm = ArmEditor::Mock(&mock_editor);
                    run_understand(&cfg, &arm, &arm, "mock", gate_scenarios, timeout)?
                }
                "azure" => {
                    azure_editor = codedb_bench::azure_editor::AzureOpenAiEditor::from_env()
                        .map_err(|e| anyhow::anyhow!("--editor azure: {e}"))?;
                    let id = azure_editor.id();
                    let served = ArmEditor::Azure(&azure_editor, turns);
                    let cold = ArmEditor::Azure(&azure_editor, turns);
                    run_understand(&cfg, &served, &cold, &id, gate_scenarios, timeout)?
                }
                other => anyhow::bail!("unknown --editor '{other}' (supported: mock, azure)"),
            };

            let md = render_report(&run, &cfg);
            match &out {
                Some(path) => {
                    if let Some(p) = path.parent() { std::fs::create_dir_all(p).ok(); }
                    std::fs::write(path, &md).with_context(|| format!("write {}", path.display()))?;
                    eprintln!("understand report written to {}", path.display());
                }
                None => print!("{md}"),
            }
            eprintln!("Verdict: {:?}", run.verdict);
            // CI-usable exit: 0 Pass, 3 PendingModel, 1 Fail/Inconclusive.
            use codedb_bench::understand_gate::UnderstandVerdict;
            match run.verdict {
                UnderstandVerdict::Pass => {}
                UnderstandVerdict::PendingModel(_) => std::process::exit(3),
                UnderstandVerdict::Fail(_) | UnderstandVerdict::Inconclusive(_) => std::process::exit(1),
            }
        }
```
> Note the `ArmEditor::Mock(&arm)`/`ArmEditor::Azure(&az, turns)` values are cheap to construct twice (they only borrow); passing the same editor to both arms is correct — the arms differ only in their `context_items`.

- [ ] **Step 4: Run — expect PASS (compile + mock smoke).**
```bash
cargo build -p codedb
cargo run -p codedb -- understand-served-vs-cold --editor mock \
  --gate-config docs/superpowers/results/understand-gate-config.json
```
The mock smoke prints the report and exits 3 (`PendingModel`) — correct (mock never Passes). Commit:
```bash
git add crates/codedb/src/main.rs
git commit -m "feat(codedb): wire 'understand-served-vs-cold' subcommand (mock|azure)"
```

---

### Task 4: The pinned gate config

**Files:** Create `docs/superpowers/results/understand-gate-config.json`.

- [ ] **Step 1:** Write the config (fields exactly match the extended `UnderstandGateConfig`; disjoint gate/held-out; `editor_model` is the real pin so the run must be azure):
```json
{
  "benchmark_repo_sha": "seeded-understand-demo",
  "token_budget": 4000,
  "tokenizer_id": "chars/4",
  "editor_model": "azure:gpt-4o",
  "min_served_surfacing": 1.0,
  "max_cold_surfacing": 0.0,
  "min_turns_saved": 0.5,
  "held_out_window_ids": ["hold-scenario"],
  "gate_window_ids": ["demo-scenario-1"]
}
```
> `benchmark_repo_sha` is `"seeded-understand-demo"` (honest: this is a seeded mechanism demo, not the anyhow population). `editor_model: "azure:gpt-4o"` means only a real azure run whose `editor.id()` equals it is admissible — the bin's `editor_id == cfg.editor_model` assert blocks a mock from stamping this config. `min_turns_saved: 0.5` = the served arm must save at least half a rework turn on average, with **no correctness regression** (`served_pass >= cold_pass`, enforced unconditionally).

- [ ] **Step 2: Commit.**
```bash
git add docs/superpowers/results/understand-gate-config.json
git commit -m "chore(results): pin UNDERSTAND served-vs-cold gate config (seeded demo, azure:gpt-4o)"
```

---

### Task 5 (MANUAL, spends $): the live azure run + verdict + report

Not a `cargo test` step. Run once, with a small scenario count, after Tasks 1-4 are green.

- [ ] **Step 1: Export the Azure env** (never print the key; the repo's `.azure.env` holds it):
```bash
export AZURE_OPENAI_ENDPOINT=https://<resource>.openai.azure.com/
export AZURE_OPENAI_API_KEY=<key>
export AZURE_OPENAI_DEPLOYMENT=gpt-4o
```

- [ ] **Step 2: Run the served-vs-cold experiment** (the exact command):
```bash
cargo run -p codedb -- understand-served-vs-cold \
  --editor azure \
  --turns 6 \
  --gate-scenarios 1 \
  --timeout-secs 180 \
  --gate-config docs/superpowers/results/understand-gate-config.json \
  --out docs/superpowers/results/understand-served-vs-cold-report.md
```
This runs 1 gate scenario × 2 arms × up to 6 agentic turns (a handful of gpt-4o completions). Exit 0 = `Pass`, 1 = `Fail`/`Inconclusive`, 3 = `PendingModel`.

- [ ] **Step 3: Record the outcome** in `docs/superpowers/results/understand-served-vs-cold-report.md` (already written by `--out`); note whether the verdict was `Pass` (served cut rework with no regression) or `Fail`, and paste `served_mean_turns` / `cold_mean_turns` / `turns_saved`. If confidence is wanted, bump `--gate-scenarios` to 3-5 (still cheap) to reduce single-run variance before treating the verdict as durable. Commit the report only (no code) once satisfied.

---

## Kill-metric (named, single number)

**`turns_saved = cold_mean_turns − served_mean_turns` over the gate scenarios, subject to `served_pass ≥ cold_pass`.** The gate **Passes** iff surfacing holds (`served_surfacing ≥ 1.0`, `cold_surfacing = 0`), the editor is real, there is **no correctness regression** (`served_pass ≥ cold_pass`), **and** `turns_saved ≥ 0.5`. It **Fails** on any correctness regression or if serving the note did not cut at least half a rework turn on average — i.e. if a body-level note the model can't see at the call site does not measurably reduce rework, serving it is not worth it, and UNDERSTAND (b) does not clear its bar.

## Honest caveats (do not paper over)

- **This is a mechanism demo, not a population estimate.** It answers "can a served body-level note cut rework in a controlled dependency scenario?" — not "how often does this help on anyhow?" The feasibility read explains why a population run on the 80 anyhow gate tasks would most likely return an uninterpretable null (decision-relevant applicability ≈ low single digits, likely ~0 cleanly attributable; the touched-symbol metric misaligns with the dependency value story).
- **The likely-primary signal is efficiency, not single-shot correctness.** Because the agentic model can `READ helper.rs`, the cold arm can often still reach a passing edit — just after burning a rework turn (panic → read → guard). So expect the effect to show up in `turns_saved` more than in `served_pass − cold_pass`. The kill-metric is turns-first for exactly this reason; the no-regression clause guards the correctness floor.
- **Variance at N=1.** A single scenario is a coin the model can flip; `--gate-scenarios 3-5` (still cheap) is recommended before treating a `Pass`/`Fail` as durable. The mechanism demo is a *proof the machinery produces a real verdict*, not a statistical population claim.
- **The touched=dependency choice is a documented deviation** from `symbolnote_surfacing`'s original "touched = ground-truth symbols" docstring; it is correct for the value experiment (a note is decision-relevant on a dependency, redundant on the edited symbol) and is stated in `run_scenario` (`touched = {helper}`).

## Pre-flight

Run before launching the build and fix anything FLAGGED:
```bash
python3 docs/superpowers/tools/verify_brief_api.py \
  docs/superpowers/plans/2026-07-07-understand-served-vs-cold-run.md
```
Every `use codedb_...::…;` above targets an already-built module; the run must report 0 flagged.
