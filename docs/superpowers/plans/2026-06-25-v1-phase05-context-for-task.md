# CodeDB v1 — Phase 05: context_for_task (structural-only) — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Checkbox steps. Subagents work on this crate (tree-sitter only transitive/cached — NOT the `codedb-extract` crate that stalls).

**Goal:** Implement the v1 **structural-only** `context_for_task`: task text (+ optional cursor/explicit symbols) → a budget-bounded `ContextPacket` of the most-relevant code, by seeding (explicit/cursor/lexical) → typed graph expansion over the EdgeIndex → explicit-weight ranking → reserve-based budget packing, with per-item `why` provenance and surfaced blind-spot flags. No embeddings. Deterministic. This is the artifact Phase 07's gate measures against grep+read.

**Architecture:** New GPU-free crate `codedb-context` depending on `codedb-store`, `codedb-extract` (facts), `codedb-resolve` (Confidence/EdgeKind/Endpoint), `codedb-query` (`Indexes`, `symbol_at`), serde/serde_json. `context_for_task(os, root, TaskRequest) -> ContextPacket` builds `Indexes` once then runs seed→expand→rank→pack. A `codedb context` CLI emits the packet as JSON.

**Spec:** `~/Herd/lini/docs/superpowers/specs/2026-06-24-codedb-standalone/v1-structural-core/phase-05-context-for-task.md` (READ IT — it has the exact shapes, constants, and algorithm) + `00-foundations.md §3`.

**Constants (from spec — use verbatim):** EDGE_WEIGHT { Calls 0.90, TestsCovers 0.85, ImplementsTrait 0.70, References 0.60, Imports 0.45, ModuleContains 0.35 }; CONFIDENCE_MULT { exact 1.0, probable 0.7, syntactic 0.45, textual 0.2, unknown 0.1 }; DISTANCE_DECAY gamma=0.55 (gamma^depth); RESERVES { seeds_full_body 0.35, tests 0.15, signatures 0.20, free 0.30 }; defaults max_depth 2, max_frontier 400, max_seeds 24, token≈chars/4, confidence_floor default Probable.

## File structure
```
~/Herd/codedb/crates/codedb-context/{Cargo.toml, AGENTS.md, src/{lib.rs, packet.rs, seed.rs, expand.rs, rank.rs, pack.rs, context.rs}, tests/context.rs}
~/Herd/codedb/crates/codedb/src/main.rs   # + `context` subcommand
~/Herd/codedb/Cargo.toml                   # + codedb-context member
```

---

## Task 0: Scaffold + packet types (`packet.rs`, `TaskRequest`) — TDD
- [ ] Add member; crate deps (codedb-store/extract/resolve/query + serde + serde_json; dev tempfile); `lib.rs` (`#![forbid(unsafe_code)]` + `#![cfg_attr(not(test), deny(clippy::unwrap_used))]` + `pub mod packet; ... ; pub mod context;`). `cargo build -p codedb-context` green; AGENTS.md if hook requires.
- [ ] `packet.rs` (serde `Serialize`): `TaskRequest{ text:String, cursor:Option<(String,u32)>, explicit_symbols:Vec<String>, token_budget:u32, confidence_floor:Confidence }`; `SliceMode{FullBody,Signature,Slice}`; `SeedSource{Explicit,Cursor,Lexical}`; `SeedTrace{symbol:Hash,name_path:String,source:SeedSource,strength:f32}`; `EdgeStep{from:Hash,kind:EdgeKind,confidence:Confidence}`; `PackedItem{symbol:Hash,name_path:String,file:String,byte_range:(u32,u32),mode:SliceMode,score:f32,why:Vec<EdgeStep>,est_tokens:u32}`; `FlagKind{MacroOpaque,LowConfidenceEdge,AmbiguousResolution,BudgetTruncated}`; `ContextFlag{kind:FlagKind,detail:String,related:Option<Hash>}`; `ContextPacket{ task, snapshot:String, git_commit:String, budget:u32, used_tokens:u32, truncated:bool, dropped_count:u32, seeds:Vec<SeedTrace>, items:Vec<PackedItem>, flags:Vec<ContextFlag>, advisory_seeds:Vec<serde_json::Value> /* RESERVED v4, empty */ }`. Test: a packet serializes to JSON with all sections; `advisory_seeds` empty. Commit `chore+feat(context): scaffold + ContextPacket types`.

## Task 1: Seeding (`seed.rs`) — TDD
- [ ] `seed(ix: &Indexes, req: &TaskRequest) -> Vec<SeedTrace>`: (A) explicit_symbols → `Indexes` name_path/suffix lookup, strength 1.0; (B) cursor → `codedb_query::symbol_at`, strength 1.0; (C) lexical — extract identifiers from `req.text` (split camelCase/snake_case, lowercase, drop Rust keywords + short stopwords), for each look up exact/suffix in the SymbolIndex; strength 0.3–0.7 scaled by RARITY (rarer name = stronger; use `by_name`/`by_name_path` posting-list length: strength = clamp(0.3..0.7, 0.7 - 0.1*log2(posting_len))). Cap at `max_seeds=24`, keep strongest. Dedup by symbol id (keep max strength).
- [ ] Tests (on an extract+resolve fixture → Indexes): an explicit symbol seeds at 1.0; a task text mentioning `connect` lexically seeds the connect symbol; a very common token doesn't dominate; cap respected. Commit `feat(context): structural seeding (explicit/cursor/lexical + rarity)`.

## Task 2: Typed expansion + ranking (`expand.rs` + `rank.rs`) — TDD
- [ ] `expand(ix, seeds, max_depth, max_frontier, floor) -> Vec<Candidate{ symbol:Hash, depth:u32, best_path:Vec<EdgeStep> }>`: BFS from seed symbols over `edges_out` AND `edges_in` (both directions), following edges with `confidence >= floor`; edges below floor or `Unknown`/macro-opaque are NOT traversed but recorded for flagging. Bounded by `max_depth=2`, `max_frontier=400` (stop adding when frontier full; flag BudgetTruncated/over-frontier). Track, per reached symbol, the best (highest-scoring) path.
- [ ] `rank(ix, seeds, candidates) -> Vec<Scored{ symbol, score:f32, why:Vec<EdgeStep>, depth }>`: `score(n) = max over reaching edges of [ parent_score * EDGE_WEIGHT[kind] * CONFIDENCE_MULT[conf] * gamma^depth ]`; seeds start at SeedStrength; +0.1 if n is a test covering a seed; +0.1 if n shares a file with a seed. Ties broken `(score desc, confidence desc, name_path)`. Deterministic.
- [ ] Tests: from a seed, callers+callees+tests appear as candidates with `why` paths; a node 2 hops out scores ~gamma^2 of a 1-hop; `confidence_floor=Exact` excludes lower-confidence edges from traversal/why. Commit `feat(context): typed BFS expansion + explicit-weight ranking`.

## Task 3: Budget packing + assembly (`pack.rs` + `context.rs`) — TDD
- [ ] `pack(ix, scored, seeds, budget, est_fn) -> (Vec<PackedItem>, used, truncated, dropped)`: reserves { seeds_full_body 0.35, tests 0.15, signatures 0.20, free 0.30 }. Emit slices: seeds get FullBody first (downgrade to Signature + flag if body overflows; a seed ALWAYS gets ≥ its signature); covering tests reserved; high-score neighbors get Signature; free budget = remaining by score (bodies then signatures). Token est = `chars/4` over the slice bytes (configurable ratio). Unused reserves spill to free. Hard cap `budget`; set `truncated`/`dropped_count`. Each item's byte_range from its `def_range`/signature range (look up via Indexes ranges).
- [ ] `context_for_task(os, root, req) -> Result<ContextPacket, _>`: build `Indexes` → seed → expand → rank → pack → collect flags (MacroOpaque from unknown edges, AmbiguousResolution, LowConfidenceEdge, BudgetTruncated) → stamp snapshot+git_commit. `advisory_seeds` empty.
- [ ] Tests (golden, the contract): seed an explicit symbol on a fixture; assert the packet includes its callers/callees/tests with `why` paths AND a caller IN A DIFFERENT FILE is present (the connection a text reader misses); `used_tokens <= budget` ALWAYS; every seed has ≥ its signature; reserves respected. Commit `feat(context): reserve-based budget packing + context_for_task assembly`.

## Task 4: CLI + properties — TDD
- [ ] `codedb context <store> --task "<text>" [--cursor file:byte] [--symbol <name_path>]... [--budget N] [--min-confidence <…>]` → builds for current root, prints `ContextPacket` JSON.
- [ ] Property/golden tests: **budget discipline** (`used_tokens <= budget` over many requests); **determinism** (identical `(snapshot,req)` → byte-identical packet sans any timing); **floor monotonicity** (lowering `confidence_floor` only adds items/why-edges, never removes); **flag surfacing** (a macro-opaque-dependency fixture yields a `MacroOpaque` flag, not a fabricated edge); a CLI smoke test (build store via extract+resolve, run `codedb context … --task …`, assert JSON has `seeds`/`items`/`flags`).
- [ ] `cargo test --all` + clippy `-D warnings` + fmt clean. Commit `feat(context): codedb context CLI + budget/determinism/floor/flag property tests`.

---

## Phase 05 Definition of Done
- [ ] `context_for_task` seeds (explicit/cursor/lexical), expands typed edges both directions, ranks by explicit weights, packs to budget with reserves; emits `ContextPacket` with per-item `why` provenance.
- [ ] `used_tokens <= budget`; seeds always ≥ signature; reserves respected; deterministic.
- [ ] `confidence_floor` monotonicity; macro-opaque → flag (not fabricated edge); `advisory_seeds` present+empty (v4 seam); NO embedding code.
- [ ] `codedb context` emits JSON packets consumable by the Phase 06 harness.
- [ ] `just check` passes (fmt + clippy `-D warnings` + `cargo test --all`); release build clean.

## Carried-forward notes
- Edge weights / gamma / reserves are the central tuning knobs — Phase 07 must tune them on a HELD-OUT slice (never the gate set) and record the constants used.
- Token estimator must match the Phase 06 benchmark tokenizer for a fair ≤50%-tokens comparison (Phase 06 fixes the same estimator for both arms).
- `advisory_seeds` slot is the v4 flowerRAG seam (geometric seeds add candidates; never vote on edges).
