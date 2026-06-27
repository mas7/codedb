# CodeDB v3 — Phase 04: Memory in context_for_task — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Checkbox steps, TDD. Touches TWO crates: `codedb-context` (v1 — plain-data seam, NO dep on codedb-memory) and `codedb-memory` (the orchestration). Git: `git -C /path/to/codedb` + ABSOLUTE paths in `git add`. The lini hook blocks Bash commands with a relative `crates/<X>/` token — edit via Write/Edit, absolute `git add`, cargo `-p` flags only. Lints: `#![forbid(unsafe_code)]`, no production `.unwrap()`, doc pub items, clippy `-D warnings`, fmt. NO wall-clock: co-change `now` is a passed-in `i64`.

**Goal:** Wire provenance into `context_for_task` two ways, without letting the advisory branch override authority: (1) inject relevant **reason fragments** as a **reserved Memory role** (their own token sub-budget, so memory never crowds out code); (2) use **co-change** as a **capped advisory retrieval signal** that widens the candidate set (surfacing no-code-edge dependencies the graph can't see) but can **never reorder** two candidates the graph scores differently. Plus a `--no-memory` arm that reproduces v1+v2 **byte-identically** (the gate's control).

**Architecture (layering-clean):** `codedb-context` defines plain-data `AdvisoryCandidate`/`MemoryFragment` types and accepts them via `TaskRequest`; it has **no** `codedb-memory` dependency. `codedb-memory` (which depends on context) builds those from `lineage`/`reason_still_applies?`/`co_changed_with` and calls `context_for_task`. The seam: advisory candidates enter `rank` at a score **strictly below all structural candidates** (CoChange) or at structural strength (ExactCoupling, agent-authored); reason fragments pack into a reserved `mem_budget`; `memory_budget = None` ⇒ pure v1.

**Spec (authoritative — READ it):** `~/Herd/lini/docs/superpowers/specs/2026-06-24-codedb-standalone/v3-why-memory/phase-04-memory-in-context-for-task.md` + phases 02/03 + v1 phase-05 (`context_for_task`).

**Scope guard (DEFERRED):** semantic seed-finding/embedding rerank → v4; auto-writing `CouplesWith` from surfaced co-change (needs human confirm); multi-language → v6+.

## Key existing seam (from the codebase map)
- `context_for_task(os, root, req: &TaskRequest) -> Result<ContextPacket, StoreError>` (`codedb-context/src/context.rs:35`). Pipeline: `seed` → `expand` (→ `Vec<Candidate>`) → `rank` (→ `Vec<Scored>`, sort: score desc, conf desc, name asc, hash asc) → `pack` (budget split seeds35/tests15/sigs20/free30) → assemble.
- `Candidate{symbol, depth, why:Vec<EdgeStep>, path_weight}`; `Scored{symbol, score:f32, depth, why}` where `score = path_weight + bonus` (bonus ≤ 0.2, always ≥ 0). `TaskRequest{text, cursor, explicit_symbols, token_budget, confidence_floor}`. `ContextPacket{..., items, advisory_seeds:Vec<Value>(always[]), view_header:Option<_>(None, skip_if_none)}`.
- `EdgeStep{from:Hash, kind:EdgeKind, confidence:Confidence}` (reuse to tag provenance).

## File structure
```
~/Herd/codedb/crates/codedb-context/src/advisory.rs                          # new: plain-data memory types
~/Herd/codedb/crates/codedb-context/src/{packet.rs, rank.rs, pack.rs, context.rs, lib.rs}   # modified
~/Herd/codedb/crates/codedb-memory/src/context_memory.rs                      # new: builders + orchestrator
~/Herd/codedb/crates/codedb-memory/tests/memory_context.rs                    # new
~/Herd/codedb/crates/codedb/src/main.rs                                       # + flags + memory path
```

---

## Task 0: Plain-data types + TaskRequest/ContextPacket extension (`codedb-context`) — TDD — the no-memory guarantee

- [ ] `advisory.rs` (serde, all `Default` where sensible):
```rust
pub enum AdvisorySource { CoChange, ExactCoupling }   // ExactCoupling = agent-authored, authority strength
pub struct AdvisoryCandidate { pub symbol: Hash, pub name_path: String, pub strength: f32 /*[0,1]*/, pub source: AdvisorySource }
pub enum FreshnessTag { Applies, Stale, Unknown }     // mirrors codedb-memory's ReasonFreshness (plain copy)
pub enum FragKind { Invariant, Coupling, Intent }
pub struct MemoryFragment { pub text: String, pub source_change: String /*change_id hex*/, pub freshness: FreshnessTag, pub kind: FragKind, pub confidence: Confidence /*Exact for agent reasons*/, pub est_tokens: u32 }
```
- [ ] Extend `TaskRequest` (packet.rs) with **defaulted** fields so existing construction still works — add `#[derive(Default)]` (or a `..Default::default()` path) and update EVERY `TaskRequest{...}` literal in the workspace (grep `TaskRequest {` — CLI, context tests, bench): `pub memory_budget: Option<u32>` (None ⇒ pure v1), `pub advisory_candidates: Vec<AdvisoryCandidate>`, `pub memory_fragments: Vec<MemoryFragment>`, `pub reclaim_mem: bool`.
- [ ] Extend `ContextPacket` (packet.rs) with `#[serde(skip_serializing_if = "Vec::is_empty")] pub memory: Vec<MemoryFragment>` and `pub mem_used_tokens: u32` (also skip if 0). Update EVERY `ContextPacket{...}` literal (grep — context.rs, codedb-freshsim `sim.rs` make_sim_packet, any barrier test).
- [ ] **Tests (THE no-memory guarantee):** a `TaskRequest` with `memory_budget: None` + empty advisory/fragments produces a `ContextPacket` whose `serde_json` is **byte-identical** to the same request built the v1 way (the `memory`/`mem_used_tokens` keys are absent). `MemoryFragment`/`AdvisoryCandidate` round-trip serde. Commit `feat(context): plain-data advisory/memory types + TaskRequest/ContextPacket extension (memory=None is byte-identical v1)`.

## Task 1: Capped advisory candidate injection (`codedb-context` `rank.rs`/`expand`) — TDD — the FOL discipline

- [ ] After `expand` produces structural candidates, fold in `req.advisory_candidates` before/within `rank`:
  - **`ExactCoupling`** (agent-authored, exact): inject as a structural-strength candidate — score = a high tier (e.g. treated like a depth-1 structural neighbor: `score = STRUCT_BASE + strength`), `why = [EdgeStep{from: seed, kind: ImplementsTrait?/synthetic, confidence: Exact}]` (use an existing `EdgeKind`; tag via confidence Exact). It MAY rank among structural (it's authority).
  - **`CoChange`** (advisory, probable): inject at a score in a **separate sub-tier strictly below ALL structural scores**. Structural `score ≥ 0`; give CoChange `score = ADVISORY_TIER + strength*ADVISORY_SPAN` where `ADVISORY_TIER < 0` and `ADVISORY_SPAN` small enough that the whole advisory band stays `< 0` (e.g. tier `-1.0`, span `0.5` → advisory scores in `[-1.0,-0.5)`, always below structural `≥0`). Skip a CoChange candidate already present as a structural candidate (don't double-add / don't boost it). `why = [EdgeStep{from: seed_file, kind: References (or a marked kind), confidence: Probable}]` so the packet TAGS it as co-change-surfaced.
- [ ] **The hard rule (property test):** for ANY structural candidate set + any CoChange advisory set, sorting never places a CoChange candidate above a structural candidate, and never reorders two structural candidates relative to their v1 order. Concretely: a CoChange candidate with `strength = 1.0` still ranks below a structural candidate with the minimum possible structural score. **Differential:** with `advisory_candidates = []`, `rank` output is identical to v1; with CoChange candidates that are NOT structurally reachable, they appear AFTER all structural candidates (filling empty slots = recall lift) and are tagged.
- [ ] Commit `feat(context): capped advisory candidate injection (CoChange strictly below structural; ExactCoupling at authority; tagged in why)`.

## Task 2: Reserved memory budget packing (`codedb-context` `pack.rs`/`context.rs`) — TDD

- [ ] Budget model: when `req.memory_budget = Some(m)`, the CODE pipeline packs into `code_budget = token_budget.saturating_sub(m)` and reason fragments pack into `m` (the reserved Memory role). When `None`, code uses the full `token_budget` and no memory role (pure v1). `reclaim_mem = true` ⇒ unused `m` after fragment packing is added back to the code free-fill; default `false` (the gate runs reclaim off).
- [ ] Fragment packing: greedy by a provided per-fragment score (the memory builder pre-sorts/【scores】; pack just fills `m` by `est_tokens` in order, recording `mem_used_tokens`). Put selected fragments in `ContextPacket.memory`.
- [ ] **Tests:** **Budget isolation** — two calls BOTH with `memory_budget = Some(m)`, one with fragments + advisory and one with neither, return the **identical** `items` (code spans) — code budget = `token_budget - m` in both, so memory never steals code budget. A `memory_budget = None` call returns the full-budget v1 `items`. `reclaim_mem = true` with no fragments returns the same items as `None`. Commit `feat(context): reserved B_mem packing for the Memory role (code budget isolated; reclaim flag)`.

## Task 3: Memory builders + orchestrator (`codedb-memory` `context_memory.rs`) — TDD

- [ ] `pub fn build_advisory_candidates(view: &MemoryView, ix: &Indexes, seed_files: &[Hash], seed_symbols: &[Hash], k_cc: usize, now: i64) -> Vec<AdvisoryCandidate>`:
  - For each seed file: `co_changed_with(view, file, k_cc, now)` → `AdvisoryCandidate{ symbol: <a representative symbol of hit.other, or the file id>, name_path, strength: normalize(weight), source: CoChange }`. (The schema case: `sql_keys.rs` surfaces here.)
  - For each `Applies` `Coupling` constraint among the seeds' reasons (via `lineage` + `reason_still_applies?`): `AdvisoryCandidate{ source: ExactCoupling, strength: 1.0, .. }` for the coupled target.
- [ ] `pub fn select_memory_fragments(view: &MemoryView, ix: &Indexes, seed_symbols: &[Hash], task_text: &str, mem_budget: u32, now: i64) -> Vec<MemoryFragment>`:
  - Candidates = for each seed (∪ graph neighbors) `lineage(view, sym)` entries with `reason: Some`. `score = relevance(reason.intent, task_text) * fresh_weight(entry.freshness) * kind_weight(kind)` where `relevance` = lexical token Jaccard (lowercased, len≥3), `fresh_weight` = Applies 1.0 / Stale 0.3 / Unknown 0.3, `kind_weight` = Invariant 1.0 / Coupling 0.7 / Intent 0.4.
  - Render: `Applies Invariant` → `"CONSTRAINT (still applies{guard}): {intent}. {constraint statements}"`; `Stale`/`Unknown` → `"(historical, may be outdated) {intent}"`. Map to `MemoryFragment{ freshness: tag, kind, confidence: Exact, est_tokens: chars/4 }`. Greedy knapsack into `mem_budget` by score/est_tokens; return in score-desc order.
- [ ] `pub fn context_for_task_with_memory(os, root, base_req: &TaskRequest, view: &MemoryView, mem_budget: u32, k_cc: usize, now: i64) -> Result<ContextPacket, ...>`: build `ix`; resolve seed symbols→files; `build_advisory_candidates` + `select_memory_fragments`; clone `base_req` with `memory_budget: Some(mem_budget)`, the advisory candidates + fragments; call `context_for_task`.
- [ ] **Tests:** **schema case** — a fixture where `sql_keys.rs` co-changes with `record.rs` (no code edge): `context_for_task_with_memory` includes a `record.rs`-seeded packet that surfaces `sql_keys.rs` as a CoChange-tagged item, and the `--no-memory` (`context_for_task`) one does NOT. **perf-cap case** — an `Applies Invariant` reason on `line_end` produces a `MemoryFragment` in `.memory` with the "do not …" constraint text + guard-test ref; absent without memory. **Freshness rendering** — a `Stale` reason renders as "(historical…)", never as an active CONSTRAINT. Commit `feat(memory): advisory/fragment builders + context_for_task_with_memory orchestrator (schema + perf-cap demonstrated)`.

## Task 4: CLI + whole-crate check — TDD

- [ ] CLI (`main.rs` `Cmd::Context`): add `--no-memory` (bool), `--mem-budget <u32>` (default = 15% of `--budget`), `--cc-k <usize>` (default 8), `--now <i64>` (default: pass a fixed/0 or require it — NO wall-clock; document that `--now` defaults to the latest change `at` in the store if omitted). Default path (memory on): load `MemoryView`, call `context_for_task_with_memory`. `--no-memory`: call plain `context_for_task` (pure v1). Print JSON.
- [ ] **Whole-crate gate:** `cargo test --all` + clippy `-D warnings` + fmt clean. Add a **regression test** asserting `--no-memory` output equals a v1 `context_for_task` call byte-for-byte. Commit `feat(context+memory): context-for-task --no-memory/--mem-budget/--cc-k CLI + no-memory==v1 regression`.

---

## Phase 04 Definition of Done
- [ ] `ContextPacket` has a reserved `Memory` role; `memory_budget = None` ⇒ byte-identical v1.
- [ ] Reasons selected by relevance × freshness × kind; `Applies` rendered as active constraint, `Stale/Unknown` as history.
- [ ] Co-change widens candidates (advisory, tagged); `ExactCoupling` injected at authority.
- [ ] Co-change bonus is **capped — provably cannot reorder differing structural scores** (property test).
- [ ] `--no-memory` reproduces v1+v2 exactly (regression test); budget isolation (memory never steals code budget).
- [ ] Schema-case recall lift + perf-cap constraint delivery demonstrated. `cargo test --all` + clippy + fmt clean; ≥90% coverage.

## Carried-forward notes
- The capped-advisory property is the literal FOL enforcement (advisory never votes on an exact decision) — the adversarial reviewer must try to construct a CoChange candidate that displaces a structural one.
- `relevance` is lexical only (v3); semantic matching is the v4 flowerRAG lift, measured separately.
- This is also the natural home for the deferred `view_header` wiring (have `context_for_task` stamp a real header) — OPTIONAL here; only do it if it doesn't risk the no-memory==v1 byte-identity (it would change output, so gate it behind the memory path or defer). Default: DEFER to keep the byte-identity guarantee clean.
