# CodeDB v3 — Phase 05: Longitudinal experiment & the gate — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Checkbox steps, TDD. Extends `codedb-memory` (the orchestrator crate, which already depends on context/query/resolve/store). Git: `git -C /path/to/codedb` + ABSOLUTE paths in `git add`. The lini hook blocks Bash commands with a relative `crates/<X>/` token — edit via Write/Edit, absolute `git add`, cargo `-p` flags only. Lints: `#![forbid(unsafe_code)]`, no production `.unwrap()`, doc pub items, clippy `-D warnings`, fmt. NO wall-clock: all `now`/`at` are passed-in `i64`; the gate must be reproducible.

**Goal:** Settle the v3 bet with numbers, **longitudinally** (memory accumulates: earlier changes record reasons + co-change, later tasks benefit). Build the two-arm (with-memory / `--no-memory`) replay instrument + the metrics + the **mechanical** gate evaluator, and RUN the **model-free** spine. Per the v1 precedent: **storyline A (schema recall lift) is model-free → RUN it for a real number; storyline B (perf-cap regression prevention) needs a real LLM editor → build the harness, DEFER the run (model-gated).** Produce a signed gate report.

**Architecture:** New modules in `codedb-memory`: `gate/longitudinal.rs` (the two-arm replay driver, forward-feeding memory), `gate/metrics_v3.rs` (`recall_at_k`, `schema_recall_lift`, freshness distribution, trace-rate), `gate/evaluate.rs` (the pre-registered mechanical PASS/PARTIAL/FAIL/PENDING evaluator). A `codedb v3-gate` CLI runs storyline A + the ablation and writes the report. Storyline B's `agent_edit` arm is a trait with a model-gated impl (NOT run here).

**Spec (authoritative — READ it):** `~/Herd/lini/docs/superpowers/specs/2026-06-24-codedb-standalone/v3-why-memory/phase-05-longitudinal-experiment-and-gate.md` + phases 01–04 + `../00-benchmark-methodology.md`.

**Scope guard (DEFERRED):** the LLM `agent_edit` run for storyline B (model-gated — built as a trait, not executed); real-multi-repo breadth (v6+); semantic/flowerRAG seeding (v4, explicitly excluded so we measure the memory bet alone). The model-free recall/ablation/distribution spine IS run.

## The pre-registered gate (fixed BEFORE running — no moving goalposts)
| Cond | Threshold | Branch |
|---|---|---|
| A schema recall lift | `schema_recall_lift ≥ +0.15` | advisory (co-change) |
| B regression prevented | `regression_prevented ≥ 0.30` | authority (constraints) — **MODEL-GATED** |
| C no cost/correctness regression | with-mem `edit_passes ≥ without − 0.02` AND tokens not worse > 10% on no-help tasks | both |
- PASS = A∧B∧C; PARTIAL = exactly one of A/B (keep the winner); FAIL = neither or C fails. **PENDING_B** = A (and C where measurable) computed, B not yet run (model-gated) — the honest v3-standalone outcome.

## File structure
```
~/Herd/codedb/crates/codedb-memory/src/gate/{mod.rs, longitudinal.rs, metrics_v3.rs, evaluate.rs}   # new
~/Herd/codedb/crates/codedb-memory/src/lib.rs                                                        # + module
~/Herd/codedb/crates/codedb-memory/tests/longitudinal_gate.rs                                        # new
~/Herd/codedb/crates/codedb/src/main.rs                                                              # + `v3-gate` subcommand
docs/superpowers/results/v3-gate-report.md                                                           # the RESULT (written by the run)
```

---

## Task 0: The two-arm longitudinal replay driver (`gate/longitudinal.rs`) — TDD

- [ ] Types: `pub struct StorylineCommit { pub files: Vec<(String /*path*/, String /*content*/)>, pub reason: Option<Reason>, pub at: i64 }`. `pub struct ReplayTask { pub task_text: String, pub seed_symbols: Vec<String>, pub seed_files: Vec<String>, pub truth_files: Vec<String> /*git-replay ground truth*/, pub at: i64 }`. `pub struct ArmResult { pub recall_at_k: f64, pub tokens: u32, pub surfaced_truth: Vec<String> }`. `pub struct ReplayOutcome { pub with_memory: ArmResult, pub without_memory: ArmResult }`.
- [ ] `pub fn replay_storyline(commits: &[StorylineCommit], task: &ReplayTask, k_budget: u32, mem_budget: u32, k_cc: usize) -> Result<ReplayOutcome, MemoryError>`: build a temp git repo + store; ingest each commit (rich path when `reason: Some` and it passes the guard, else observed) so the change-graph + co-change accumulate; build the `MemoryView`; then run BOTH arms for `task` against the SAME prepared store — `with_memory = context_for_task_with_memory(...)`, `without_memory = context_for_task(...)` (identical seeds/budget minus B_mem) — and compute `recall_at_k` (Task 1) of `task.truth_files` for each. The forward-feeding ingest is what makes it longitudinal.
- [ ] Tests: a 2-commit storyline runs both arms deterministically (fixed `at`/seeds → reproducible `recall_at_k`/`tokens`); the no-memory arm's items are a subset-or-equal of v1 (no memory plumbing leaks). Commit `feat(memory): two-arm longitudinal replay driver (forward-feeding memory, with/without arms)`.

## Task 1: v3 metrics (`gate/metrics_v3.rs`) — TDD

- [ ] `pub fn recall_at_k(surfaced_files: &[String], truth_files: &[String]) -> f64` = |surfaced ∩ truth| / |truth| (truth non-empty; empty truth → 1.0, documented). A file is "surfaced" if any packed item's file path is in the set.
- [ ] `pub fn schema_recall_lift(outcome: &ReplayOutcome) -> f64` = `with.recall_at_k − without.recall_at_k`.
- [ ] `pub struct FreshnessDist { pub applies: usize, pub stale: usize, pub unknown: usize, pub no_reason: usize }` + `pub fn freshness_distribution(view: &MemoryView) -> FreshnessDist` (run `reason_still_applies?` over all rich change-facts). `pub fn trace_rate(view) -> f64` (reuse phase-03).
- [ ] Tests: `recall_at_k` on known sets (full/partial/zero); `schema_recall_lift` sign + magnitude on a hand-built outcome; `freshness_distribution` counts on a fixture. Commit `feat(memory): v3 metrics — recall@k, schema_recall_lift, freshness distribution, trace-rate`.

## Task 2: The mechanical gate evaluator (`gate/evaluate.rs`) — TDD

- [ ] `pub struct GateInputs { pub schema_recall_lift: f64, pub regression_prevented: Option<f64> /*None = model-gated, not run*/, pub edit_passes_delta: Option<f64>, pub tokens_delta_on_no_help: Option<f64> }`. `pub struct GateConfig { pub a_thresh: f64 /*0.15*/, pub b_thresh: f64 /*0.30*/, pub c_passes_floor: f64 /*-0.02*/, pub c_tokens_ceiling: f64 /*0.10*/ }` (Default = the pre-registered values).
- [ ] `pub enum V3Verdict { Pass, Partial { kept: Mechanism }, Fail { reason: String }, PendingB { a_holds: bool } }` where `Mechanism { CoChangeRecall, ReasonConstraints }`. `pub fn evaluate_v3_gate(m: &GateInputs, cfg: &GateConfig) -> (V3Verdict, Vec<String> /*reasons*/)`:
  - `a = schema_recall_lift ≥ a_thresh`.
  - If `regression_prevented` is `None` → **PendingB { a_holds: a }** (B not run; honest standalone outcome) — UNLESS `a` is false AND C fails, in which case still PendingB (we don't FAIL without B). Always report the A and C status in `reasons`.
  - Else `b = regression_prevented ≥ b_thresh`; `c = edit_passes_delta ≥ c_passes_floor && tokens_delta_on_no_help ≤ c_tokens_ceiling` (None C inputs → treat C as unknown, surfaced in reasons). PASS = a∧b∧c; PARTIAL = (a xor b) → keep the winner; FAIL = (!a && !b) or !c.
- [ ] **Tests (the decision is mechanical, not interpretive):** fixture inputs for each outcome — A∧B∧C → Pass; A only → Partial{CoChangeRecall}; B only → Partial{ReasonConstraints}; neither → Fail; C fails → Fail; `regression_prevented = None` → PendingB with correct `a_holds`. Commit `feat(memory): pre-registered mechanical v3 gate evaluator (PASS/PARTIAL/FAIL/PendingB)`.

## Task 3: RUN storyline A + ablation + report + CLI — TDD + the RUN

- [ ] **Storyline A fixture (model-free, controlled):** a longitudinal chain where `src/store/record.rs` and `src/query/sql_keys.rs` co-change TWICE (a recorded `CouplesWith` reason on the first) with NO call/ref edge between them; then a later `ReplayTask` seeded on `record.rs` whose `truth_files` include `sql_keys.rs`. Build it in `tests/longitudinal_gate.rs` AND as the data the CLI runs.
- [ ] **Ablation (independent attribution):** run storyline A with (i) full memory, (ii) co-change OFF / reasons ON, (iii) co-change ON / reasons OFF. Assert `schema_recall_lift` is driven by co-change (ii kills the lift, iii preserves it) — confirming A is attributable to the advisory branch, not reasons.
- [ ] **CLI `codedb v3-gate [--out <report.md>] [--run-b]`:** runs storyline A + the ablation + the freshness/trace-rate distributions over the fixture history; builds `GateInputs` with the REAL `schema_recall_lift` and `regression_prevented: None` (unless `--run-b`, which is NOT implemented here — print "storyline B is model-gated; supply an editor model to run" and keep B None); `evaluate_v3_gate`; render + write `docs/superpowers/results/v3-gate-report.md` (the three conditions, the measured A, the ablation, the freshness/trace distributions, and the **PendingB** verdict with the explicit note that B needs a real LLM editor — mirroring v1's deferred-model decision).
- [ ] **RUN it:** execute `codedb v3-gate --out docs/superpowers/results/v3-gate-report.md` and paste the real numbers (the measured `schema_recall_lift`, the ablation deltas, the verdict). The report MUST state honestly: A measured (model-free); B model-gated/deferred; the controlled-fixture caveat (real-history breadth is future work).
- [ ] Whole-crate gate: `cargo test --all` + clippy `-D warnings` + fmt clean. Commit `feat(memory): v3-gate CLI + storyline-A run + ablation + gate report (A measured model-free; B model-gated)`.

---

## Phase 05 Definition of Done
- [ ] Two-arm longitudinal replay driver (forward-feeding memory) — deterministic.
- [ ] `schema_recall_lift`, `recall@k`, freshness distribution, trace-rate computed.
- [ ] Mechanical gate evaluator (A∧B∧C → PASS/PARTIAL/FAIL; B None → PendingB) — unit-tested per outcome.
- [ ] **Storyline A RUN** model-free → real `schema_recall_lift` number; ablation confirms co-change↔A attribution.
- [ ] Gate report written with the measured A, the ablation, the distributions, and the honest **PendingB** verdict (storyline B deferred as model-gated, like v1).
- [ ] `cargo test --all` + clippy + fmt clean; ≥90% coverage.

## Carried-forward notes
- This mirrors v1's gate decision: build the instrument + run the model-free spine; the binding model-dependent arm (B regression prevention, like v1's edit-passes-tests) is deferred pending a real editor model + $ (user has Azure gpt-4o). The recall spine is model-free and gives a real signal NOW.
- The adversarial reviewer should attack: is `schema_recall_lift` real (does `sql_keys.rs` genuinely surface ONLY via co-change, with no graph path leaking it into the no-memory arm)? Is the ablation honest (co-change OFF truly removes the lift)? Is the gate evaluator's PendingB logic honest (it must NOT report PASS without B)?
- After v3 phase-05: the v3 verdict (PendingB on the model-free spine) propagates to the v4 overview. v4 (flowerRAG semantic) is authorized to PROCEED as the next ladder rung regardless, since it is an independent semantic bet; but the v3 B-arm run should be offered to the user before claiming v3 fully PASSes.
