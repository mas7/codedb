# CodeDB v1 — Phases 06–07: Git-Replay Benchmark Harness + Gate Scaffolding — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Checkbox steps. Subagents work on this crate (tree-sitter only transitive/cached). Git: `git -C /path/to/codedb` + ABSOLUTE paths in `git add` (lini hook false-blocks relative `crates/`); inline `-m`. AGENTS.md per new crate if the hook requires.

**Goal:** Build the **measurement instrument** for v1's gate — a git-replay benchmark (`codedb-bench`) that turns a Rust repo's history into tasks with objective ground truth, runs the **CodeDB arm** (`context_for_task`) and a **grep+read baseline** under one token-accounting regime, computes the spine metrics (recall@k of touched files/symbols, tokens-to-correct-edit, edit-passes-tests, connection-surfacing), and a Phase 07 **gate evaluator** (pre-registered config + frozen decision rule + anti-gaming asserts). **Scope = the instrument only.** The editor model is a `trait` with a `MockEditor`; the shared tokenizer is `chars/4`. **The actual gate RUN (real repo + real editor model) is DEFERRED** per user decision — this plan builds everything needed to run it, not the run.

**Architecture:** New GPU-free crate `codedb-bench` (may shell out to `git`/`ripgrep`/`cargo`), depending on `codedb-store`, `codedb-extract`, `codedb-resolve`, `codedb-query`, `codedb-context`, serde/serde_json. Both arms emit the identical `ContextResult`. The CodeDB arm calls `context_for_task` at the parent snapshot; the baseline shells `ripgrep` + whole-file read. Token accounting reuses **the exact** `codedb_context::pack::est_tokens` so the comparison is apples-to-apples. CLI: `codedb bench run` + `codedb gate eval`.

**Specs (authoritative — READ before each task):** `~/Herd/lini/docs/superpowers/specs/2026-06-24-codedb-standalone/00-benchmark-methodology.md`, `…/v1-structural-core/phase-06-benchmark-harness.md`, `…/phase-07-experiment-and-gate.md`.

## Shared types (`lib.rs` / `types.rs`) — define once in Task 0
```rust
pub struct SurfacedItem { pub file: String, pub byte_range: (u32, u32), pub est_tokens: u32 }
pub struct ContextResult { pub arm: String, pub items: Vec<SurfacedItem>,
    pub total_tokens: u32, pub surfaced_files: BTreeSet<String>, pub surfaced_symbols: BTreeSet<String> }
pub enum TaskClass { Clear, Vague, Untyped }
pub enum TestSignal { CommitTests(Vec<String>), RepoDefault }   // serialized
pub struct ReplayTask { pub id: String, pub parent: String /*sha*/, pub task_text: String,
    pub gt_files: BTreeSet<String>, pub gt_symbols: BTreeSet<String>,
    pub test_signal: TestSignal, pub class: TaskClass, pub leakage_flag: bool }
pub enum SizeBucket { Small /*1*/, Medium /*2-4*/, Large /*5+*/ }
```
All `Serialize`. Determinism: use `BTreeSet`/`BTreeMap` everywhere output-bearing (no HashMap iteration into output).

---

## Task 0: Scaffold `codedb-bench` + shared tokenizer (`tokens.rs`, `types.rs`) — TDD
- [ ] Add workspace member; crate deps (the 5 codedb crates + serde + serde_json; dev tempfile). `lib.rs` `#![forbid(unsafe_code)]` + `#![cfg_attr(not(test), deny(clippy::unwrap_used))]` + module decls. AGENTS.md if the hook requires.
- [ ] `tokens.rs`: `pub use codedb_context::pack::est_tokens as count_tokens;` (THE shared fn — guarantees identical accounting). `pub fn account(ranges: &[(String, (u32,u32))]) -> u32`: group by file, **dedup/merge overlapping `(start,end)` ranges per file**, sum merged byte-lengths, return `count_tokens(total_len)`. Property test: `account` is invariant to input ordering and dedups overlaps (e.g. `[(f,0..10),(f,5..15)]` counts 15 bytes not 25).
- [ ] `types.rs`: the shared types above. Test: a `ContextResult` round-trips through serde_json. Commit `chore+feat(bench): scaffold codedb-bench + shared chars/4 tokenizer + result types`.

## Task 1: Replay task generator (`replay.rs`) — TDD
- [ ] Helpers shelling `git` (use `std::process::Command`, `-C <repo>`): `selected_commits(repo, filters) -> Vec<Sha>` (walk `git log --no-merges --format=%H`, drop merges); `strip_diff(message) -> String` (the task text = message subject+body with any diff/patch/file-path lines removed — strip lines matching `diff --git`, `+++/---`, `@@`, and bare `*.rs` path tokens). `build_task(repo, sha) -> ReplayTask` (parent = `git rev-parse <sha>^`; classify Clear/Vague/Untyped from message; `test_signal` from whether the commit touched `*test*`/`#[test]` files else `RepoDefault`).
- [ ] Filters per spec: keep `.rs`-only commits, drop pure-formatting/rename/dep-bump (heuristic: diff touches only whitespace, or only `Cargo.toml`/`Cargo.lock`, or is `git`-detected rename). `leakage_flag` set if `task_text` still contains a `gt_file` path substring.
- [ ] Tests use a SYNTHETIC git repo built in a tempdir (`git init`, a few commits with known messages/diffs — create it in a test helper). Assert: merges excluded; `strip_diff` removes file paths (a `task_text` containing no `gt_file` substring); class tagging; deterministic ordering. **Leakage audit test:** a commit whose message names a file → `leakage_flag == true`. Commit `feat(bench): git-replay task generator + strip_diff + leakage flag`.

## Task 2: Ground-truth extraction (`ground_truth.rs`) — TDD
- [ ] `ground_truth(repo, task) -> (BTreeSet<String> gt_files, BTreeSet<String> gt_symbols)`: `git diff <parent> <sha>` → changed `.rs` files (gt_files) + changed hunk byte ranges; build the **parent** snapshot (extract+resolve the parent worktree into a temp store, `Indexes::build`) and map each hunk's start byte → innermost symbol via `codedb_query::symbol_at` → `gt_symbols` (added-only files contribute to gt_files only). Reuse the extract→resolve→store helper from earlier crates' tests.
- [ ] **As-of guard:** assert the snapshot used is the parent's (no fact from `<sha>`). Tests: a golden synthetic commit with hand-verified touched files+symbols → assert exact match; an added-only file appears in gt_files but not gt_symbols. Commit `feat(bench): diff→gt_files/gt_symbols via parent RangeIndex (as-of parent)`.

## Task 3: Baseline arm (`baseline.rs`) — TDD
- [ ] `baseline(repo_at_parent, task, budget) -> ContextResult` (arm `"baseline"`): `terms = codedb_context::seed`-style identifier extraction from `task_text` (REUSE the Phase 05 tokenizer/splitter — call into codedb-context or mirror it; note which); `ripgrep` the terms over the parent worktree (shell `rg --json` or `rg -l`), rank hits by match count then path; read whole files in hit order, counting tokens via `tokens::account`, until `budget` exhausted; `surfaced_files` = files read, `surfaced_symbols` = symbols whose def-range falls within read bytes (via the parent Indexes). `baseline_fn` variant (arm `"baseline-fn"`): read only the matching function (innermost symbol per hit) instead of the whole file.
- [ ] Tests on a synthetic repo: a task whose answer is a single grep-able fn → baseline recall is high (NON-strawman sanity); `total_tokens <= budget`; identical tokenizer to the codedb arm (assert both call `tokens::count_tokens`). Commit `feat(bench): grep+read baseline (+ baseline-fn) on shared token budget`.

## Task 4: CodeDB arm adapter + edit stage (`codedb_arm.rs`, `edit_stage.rs`) — TDD
- [ ] `codedb_arm(parent_store_root, task, budget) -> ContextResult` (arm `"codedb"`): call `context_for_task` with `task_text` + `token_budget=budget`; map `ContextPacket.items` → `SurfacedItem` (`total_tokens = used_tokens`, `surfaced_files`/`surfaced_symbols` from items). Connection data retained from packet `why` (cross-file edges) for metrics.
- [ ] `edit_stage.rs`: `pub trait EditorModel { fn edit(&self, prompt: &str) -> Result<String, EditError>; }` (returns a unified-diff patch). `MockEditor { good: bool }` returns a canned good/bad patch. `render_prompt(task_text, &[SurfacedItem], get_bytes) -> String` (identical template for both arms; only the items differ). `apply_and_test(repo, parent, patch, test_signal, timeout) -> EditOutcome{ applied: bool, passed: bool }`: in a FRESH temp worktree at `parent`, `git apply` the patch, run the test signal (`cargo test` scoped) with a hard timeout + captured output; never run in the real repo.
- [ ] Tests: MockEditor good patch → `applied && passed`; bad patch → `applied && !passed` (or `!applied`); assert the test run is sandboxed (temp dir, not the source repo) + time-limited; identical prompt template across arms (snapshot the rendered string for fixed inputs). Commit `feat(bench): codedb arm adapter + editor-model trait/mock + sandboxed apply-and-test`.

## Task 5: Metrics + report (`metrics.rs`, `report.rs`) — TDD
- [ ] `metrics.rs`: `recall_at_k(surfaced_in_score_order: &[String], gt: &BTreeSet<String>, k: usize) -> f32` (|top-k ∩ gt|/|gt|); aggregate per `SizeBucket`; `tokens_to_correct_edit` (total_tokens on passing tasks; ∞/excluded on misses, reported separately); `pass_rate`; `connection_surfacing(packet_why, baseline_read_set, gt_files) -> u32` (count tasks where codedb's `why` has a cross-file Calls/TestsCovers/ImplementsTrait edge to a gt_file the baseline never read); `bootstrap_ci(samples, iters) -> (f32,f32)` (95% percentile CI — deterministic given a fixed seed passed in, NO `Math.random`: use an explicit seeded LCG/index-permutation so runs are reproducible).
- [ ] `report.rs`: per-task JSON records + the aggregate results table (the Phase 07 column shape) as JSON + a pretty text table; bucketed (small/medium/large) + Overall, each with CIs. Determinism: stable ordering.
- [ ] Tests: hand-built surfaced/gt sets → known recall@k; bucketing correct; `tokens_to_correct_edit` excludes misses; connection-surfacing counts only genuinely-unread files; bootstrap CI deterministic for a fixed seed. Commit `feat(bench): recall@k/tokens/pass-rate/connection-surfacing + bucketed report with CIs`.

## Task 6: `codedb bench run` CLI — TDD
- [ ] `codedb bench run --repo <path> --tasks <selection|all> --budget N --editor <mock|...> --out <dir> [--seeds S]`: generate tasks → for each, build parent snapshot + ground truth, run all arms (codedb, baseline, baseline-fn), run the edit stage S times with the chosen editor (mock for now), compute metrics, write per-task JSON + aggregate report to `--out`. Pin everything (repo SHA, tokenizer id `chars/4`, editor id, task seed) into the report header.
- [ ] Smoke test: on the synthetic repo with `--editor mock`, `bench run` produces a report JSON with both arms, per-task records, and an aggregate table; reproducible across two runs (byte-identical sans wall-clock). Commit `feat(bench): codedb bench run CLI over a repo (mock editor) + reproducibility smoke`.

## Task 7 (Phase 07 scaffolding): gate config + frozen decision rule (`gate.rs`, `codedb gate eval`) — TDD
- [ ] `gate.rs`: `GateConfig` serde struct mirroring phase-07 pre-registration (`benchmark_repo_sha, task_selection_seed, n_tasks, size_buckets, token_budget, tokenizer_id, editor_model, n_seeds, ranking_constants, decision_rule_thresholds{ recall_lift_min: f32 /*1.30*/, token_ratio_max: f32 /*0.50*/, connection_frac_min: f32 /*0.20 of medium+large*/ }, held_out_vs_gate_split }`); `config_hash(&GateConfig) -> Hash` (blake3 over canonical JSON). `evaluate(config, aggregate_report) -> GateDecision{ outcome: Pass|Fail|Inconclusive, reasons: Vec<String> }` applying the FROZEN rule: PASS requires ALL of (recall@k_files ≥ 1.30× baseline with CI-lower > baseline) AND (median tokens-to-correct-edit ≤ 0.50× baseline OR ≥ pass-rate at ≤0.50× tokens) AND (connection-surfacing > 0 on ≥20% medium+large) AND (edit-passes-tests ≥ baseline within CI) AND (holds/trends in medium+large). FAIL if recall OR token criterion misses (CI wrong-direction/overlap). INCONCLUSIVE if directional-but-in-noise or n_tasks < target.
- [ ] **Anti-gaming asserts:** `assert_preregistration_immutable(config, report)` (report's embedded `config_hash` == recomputed) ; `assert_split_honored` (gate task ids ∩ held_out task ids == ∅). `codedb gate eval --config <json> --report <json>` → prints the decision + the mechanical justification; exits nonzero on FAIL/INCONCLUSIVE so it's CI-usable.
- [ ] Tests: synthetic aggregate tables hitting EACH branch — a clear PASS table, a recall-miss FAIL, a token-miss FAIL, a CI-straddle INCONCLUSIVE, a low-n INCONCLUSIVE; a tampered `config_hash` → immutability assert fails; overlapping held-out/gate ids → split assert fails. Commit `feat(bench): Phase 07 gate config + frozen decision-rule evaluator + anti-gaming asserts`.

## Task 8: whole-instrument check + docs
- [ ] `cargo test --all` + `cargo clippy --all-targets -- -D warnings` + `cargo fmt --all --check` green. Update `codedb-bench/AGENTS.md`/`LIMITATIONS.md` and the root README: the instrument is built; the **gate RUN is deferred** pending (1) the pinned benchmark Rust repo + commit window and (2) the real editor model; the chars/4 tokenizer is a documented approximation used identically for both arms (must match the editor's tokenizer for the real run, or stay chars/4 for both); single-shot edit (no agentic iteration) is a v1 assumption. Commit `docs(bench): instrument complete; record deferred-run inputs + v1 assumptions`.

---

## Phase 06–07 Definition of Done (instrument)
- [ ] `codedb bench run` produces per-task JSON + bucketed aggregate table over a repo with the mock editor, reproducible from recorded pins.
- [ ] Ground truth (files+symbols) matches hand-verified golden commits; as-of-parent enforced.
- [ ] Both arms use the identical `count_tokens`; leakage audit passes; baseline is non-strawman (sanity test green).
- [ ] Edit stage is sandboxed + time-limited; metrics attributed correctly; bucketed with deterministic CIs.
- [ ] `codedb gate eval` applies the frozen decision rule (PASS/FAIL/INCONCLUSIVE) with anti-gaming asserts; each branch tested.
- [ ] `just check` / `cargo xtask check`-equivalent clean.
- [ ] **DEFERRED (not in this plan):** pinning the benchmark repo + commit window, wiring a real `EditorModel`, and executing the single gate run to fill the real results table + decision memo.

## Carried-forward / open inputs for the RUN (Phase 07 execution)
- Pin the benchmark Rust repo + commit window (methodology §3 — still a parameter `R`).
- Choose + wire the real editor model (temp 0) and its tokenizer (or keep chars/4 for both arms, documented).
- Tune the Phase 05 ranking constants on the HELD-OUT split only; touch the gate set once.
