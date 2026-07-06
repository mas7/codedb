# codedb-locate Extraction — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development.
> Fresh subagent per task, two-stage review (spec then quality). `just check`
> (fmt + clippy -D warnings + test --all) must be green before advancing.

**Goal:** Extract the *validated* retrieval core (seed → rank → pack, incl. the
content-grep pass) into a new `codedb-locate` crate behind `locate_core()`, so the
proven LOCATE + token-efficiency axis is a stable, pluggable component that
experiments (graph expansion, freshness, memory) can't silently regress.

**Architecture:** `codedb-locate` owns lean core types (`LocateRequest`,
`LocatePacket`, and the packed/seed item types) and the seed/rank/pack logic.
`codedb-context` depends on `codedb-locate`, keeps the full `ContextPacket` /
`TaskRequest` / `context_for_task`, and composes `locate_core` + **post-hoc
labeled layers** (graph expansion, frontier, contracts). A locked regression gate
pins the core's recall so any change that drops it fails.

**Tech stack:** Rust 2021 workspace; deps store/extract/resolve/query/view; serde.
Governance: per-crate `AGENTS.md` charter, `#![forbid(unsafe_code)]` +
`#![cfg_attr(not(test), deny(clippy::unwrap_used))]`, `[lints] workspace = true`,
`missing_docs = warn` promoted to `-D warnings` by `just check`.

**Design decisions (locked):** separate crate; expansion attaches as a **post-hoc
labeled section** (not re-integrated into the core packer). Lean core types
(`LocateRequest`/`LocatePacket`) to avoid the whole-pipeline `TaskRequest`/
`ContextPacket` entanglement; `codedb-context` re-exports core types for callers.

**Reference map:** exact current signatures/types are in the extraction map (this
session). Key facts: `context_for_task` is the only pipeline entry in
codedb-context; `pack` returns `PackedWithMemory`; `pack::est_tokens` is
re-exported workspace-wide via `codedb-bench/src/tokens.rs`; the memory wrappers
live in `codedb-memory` and call back into `context_for_task`.

---

### Task 0: Scaffold the `codedb-locate` crate

**Files:**
- Create: `crates/codedb-locate/Cargo.toml`, `crates/codedb-locate/src/lib.rs`, `crates/codedb-locate/AGENTS.md`
- Modify: root `Cargo.toml` (`[workspace] members`)

- [ ] `Cargo.toml`: `version/edition/license.workspace = true`; deps `codedb-store`, `codedb-extract`, `codedb-resolve`, `codedb-query` (all `path`), `serde` (workspace), `serde_json` (workspace); dev-dep `tempfile`; `[lints] workspace = true`. (No `codedb-view` yet — the core packet carries no `view_header`.)
- [ ] `src/lib.rs`: module doc + `#![forbid(unsafe_code)]` + `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`. Empty for now.
- [ ] `AGENTS.md`: charter matching the codedb-context template — `# codedb-locate — Charter` / `## Purpose` (the validated LOCATE core: seed → rank → pack; produces a `LocatePacket`) / `## Public API contract` (per-module) / `## Allowed dependencies` (store/extract/resolve/query; no memory, no view, no async/network/GPU) / `## Lint policy` (the two attrs + docs + `-D warnings`).
- [ ] Register `"crates/codedb-locate"` in root `Cargo.toml` members (place after `codedb-query`).
- [ ] `just check` green (empty crate compiles).
- [ ] Commit: `feat(locate): scaffold codedb-locate crate (charter-first)`.

### Task 1: Core types in `codedb-locate::packet`

**Files:** Create `crates/codedb-locate/src/packet.rs`; Modify `lib.rs` (`pub mod packet;`)

Move the core (layer-free) types out of codedb-context's packet.rs, verbatim except renames:
- [ ] Types: `SeedSource`, `SeedTrace`, `EdgeStep`, `SliceMode`, `PackedItem`, `FlagKind`, `ContextFlag`, `est_tokens`/`CHARS_PER_TOKEN` stay with pack (Task 4) — here just the data types. Imports: `Hash` (codedb_store), `Confidence`/`EdgeKind` (codedb_resolve).
- [ ] `LocateRequest` (the core input — the layer-free subset of TaskRequest): `{ text: String, cursor: Option<(String,u32)>, explicit_symbols: Vec<String>, token_budget: u32, confidence_floor: Confidence }`. `#[derive(Clone, Debug)]`.
- [ ] `LocatePacket` (the core output — ContextPacket minus all layer fields): `{ task: String, snapshot: String, git_commit: String, budget: u32, used_tokens: u32, truncated: bool, dropped_count: u32, seeds: Vec<SeedTrace>, items: Vec<PackedItem>, flags: Vec<ContextFlag> }`. `#[derive(Clone, Debug, Serialize, Deserialize)]`.
- [ ] **Test (TDD):** `locate_packet_serde_roundtrip` — build a `LocatePacket` with one `PackedItem` + one flag, serialize→deserialize, assert equal.
- [ ] `just check` green. Commit.

### Task 2: Move `seed` into `codedb-locate::seed`

**Files:** Create `crates/codedb-locate/src/seed.rs` (+ `pub mod seed;`, `pub use seed::extract_identifiers;`)

- [ ] Move seed.rs verbatim: passes A–E (explicit/cursor/lexical/name-subword Content/content-grep), `seed`, `seed_with_content`, `seed_impl`, `extract_identifiers`, `tokenize`, `split_camel`, `STOPWORDS`, `MAX_SEEDS`, `CONTENT_*` consts, and all `#[cfg(test)]` tests. Change the request type from `crate::packet::TaskRequest` to `crate::packet::LocateRequest` (seed only reads `.text`, `.cursor`, `.explicit_symbols` — all present in LocateRequest). Env toggles `CODEDB_NO_CONTENT_SEED`/`CODEDB_NO_CONTENT_GREP` unchanged.
- [ ] Update test `TaskRequest {...}` literals → `LocateRequest {...}` (drop the layer fields).
- [ ] `just check` green (all seed tests pass in the new crate). Commit.

### Task 3: Move `rank` into `codedb-locate::rank`

**Files:** Create `crates/codedb-locate/src/rank.rs` (+ `pub mod rank;`)

- [ ] Move rank.rs verbatim (`rank`, `Scored`, `edge_weight`, `confidence_mult`, `GAMMA`, `ADVISORY_*`, `EXACT_COUPLING_BASE`, tests). Change `req: &crate::packet::TaskRequest` → `&crate::packet::LocateRequest`. **Note:** rank currently reads `req.advisory_candidates` (a layer field) for the advisory tier — since the core has no advisory input, drop the advisory-candidate branch here (advisory ranking becomes a layer concern in codedb-context). Keep the structural scoring (edge/confidence/depth/same-file/covering-test).
- [ ] Adjust/keep rank tests for the core (drop advisory-specific test cases; they move to codedb-context).
- [ ] `just check` green. Commit.

### Task 4: Move `pack` into `codedb-locate::pack`

**Files:** Create `crates/codedb-locate/src/pack.rs` (+ `pub mod pack;`, `pub use pack::est_tokens;`)

- [ ] Move pack.rs. Return a lean `PackedCore { items: Vec<PackedItem>, used: u32, truncated: bool, dropped: u32 }` (drop `memory`/`mem_used` — those are a layer). Remove the memory-fragment packing branch (it moves to codedb-context's memory layer). Keep `est_tokens`, `CHARS_PER_TOKEN`, the four-reserve budget split. Change `req` → `LocateRequest`.
- [ ] Keep pack tests (drop memory-packing cases). 
- [ ] `just check` green. Commit.

### Task 5: `locate_core()` entry point

**Files:** Create `crates/codedb-locate/src/locate.rs` (+ `pub mod locate;`, `pub use locate::locate_core;`)

- [ ] `pub fn locate_core(os: &ObjectStore, root: Hash, req: &LocateRequest) -> Result<LocatePacket, StoreError>`: build `Indexes`; prefetch lowercased blobs from `ix.files` via `os.get(f.blob)`; `seed_with_content`; `rank(&ix, &seeds, &[], req)` (**empty candidate slice — no expansion; the core is seed-only, exactly the depth-0 config B1 validated**); `pack`; assemble `LocatePacket` (flags = budget-truncation + ambiguous-resolution only; no skipped-edge flags since no expansion). Carry `CODEDB_CTX_DEBUG` dump if desired (optional).
- [ ] **Test (TDD):** a two-file fixture (extract+resolve a tiny repo) where a content-token in file B's body → `locate_core` surfaces file B's symbol. Assert `items` contains it.
- [ ] `just check` green. Commit.

### Task 6: Locked LOCATE regression gate

**Files:** Create `crates/codedb-locate/tests/locate_gate.rs`

- [ ] Deterministic in-crate gate: build a fixture repo with N known files where a task's tokens appear in K ground-truth files' content; run `locate_core`; assert recall (surfaced ∩ gt / gt) **≥ a pinned floor** and token usage **≤ a pinned ceiling**. This locks the core's contract so any future edit that regresses seeding/packing fails CI.
- [ ] Add a doc-comment pointing at the external 10-repo gate (`docs/superpowers/results/2026-07-06-locate-cross-architecture.md`) as the full validation, with the reproduce command.
- [ ] `just check` green. Commit.

### Task 7: Re-home `codedb-context` onto `codedb-locate` + post-hoc layers

**Files:** Modify `crates/codedb-context/Cargo.toml` (add `codedb-locate` dep); `crates/codedb-context/src/{lib.rs,context.rs,packet.rs,seed.rs,rank.rs,pack.rs}`

- [ ] Add `codedb-locate` path dep. In codedb-context, **re-export** the moved core types so existing callers keep working: `pub use codedb_locate::packet::{SeedSource, SeedTrace, EdgeStep, SliceMode, PackedItem, FlagKind, ContextFlag}; pub use codedb_locate::{seed, rank, pack}; pub use codedb_locate::extract_identifiers; pub use codedb_locate::pack::est_tokens;`. Delete the now-duplicated code from codedb-context's seed.rs/rank.rs/pack.rs (or make them thin re-export modules).
- [ ] `context_for_task` becomes: build a `LocateRequest` from the `TaskRequest` core fields → `locate_core` → seed the full `ContextPacket` from the `LocatePacket` (task/snapshot/items/seeds/flags/budget/used) → then run **post-hoc layers**, each appending clearly:
  - **Expansion layer:** run `expand` from the seeds; rank+pack the *expanded* candidates into additional `PackedItem`s tagged so they're distinguishable from core items (e.g. via their `why` non-empty edge chain — already the case), appended after core items; add skipped-edge flags. (Behavior note: core items are packed first under the core budget; expansion items fill remaining budget. B1 guarantees recall is unchanged.)
  - **Frontier layer** (`req.want_frontier`), **Contracts layer** (`req.proposed_change`) — unchanged logic, appended as today.
  - `beliefs`/`memory`/`advisory` fields: populated from `req` as today (memory crate still injects via augmented TaskRequest).
- [ ] Keep `context_for_task`'s public signature and `ContextPacket` shape **identical** so bench/binary/memory don't change.
- [ ] `just check` green (workspace-wide). Commit.

### Task 8: Fix call sites + token-counter re-export

**Files:** Modify `crates/codedb-bench/src/tokens.rs` and any direct `codedb_context::{seed,rank,pack,packet}` imports in codedb-bench, codedb, codedb-memory, codedb-freshsim, codedb-barrier.

- [ ] `codedb-bench/src/tokens.rs`: `pub use codedb_context::pack::est_tokens as count_tokens;` still resolves via the re-export (verify; else point at `codedb_locate::pack::est_tokens`).
- [ ] Verify all `use codedb_context::...` in dependents still resolve via re-exports; fix any that don't. No behavior change intended.
- [ ] `just check` green workspace-wide. Commit.

### Task 9: Confirm no regression (external gate) + final review

- [ ] Re-run the model-free LOCATE bench on 3 repos (anyhow, ripgrep, tokio) via the codedb-context path (which now routes through `locate_core`), assert recall/lift match `docs/superpowers/results/2026-07-06-locate-cross-architecture.md` within noise. (`connection-surfacing`/tokens may shift slightly due to post-hoc packing; **recall must not regress**.)
- [ ] Final whole-branch code review (spec + quality). Update the charter/limitations if anything deferred.
- [ ] Commit + finish the branch (superpowers:finishing-a-development-branch).

---

## Self-review notes
- **Circular-dep guard:** `codedb-locate` must NOT depend on `codedb-context`. All shared core types live in `codedb-locate`; `codedb-context` re-exports them. Verify at Task 7.
- **Behavior preservation:** the only intended behavior change is *packing order* (core seeds first, expansion appended) — recall is invariant (B1). Everything else (ContextPacket shape, context_for_task signature, memory wrappers) is unchanged.
- **Token counter:** `est_tokens` must remain the single authoritative counter; keep it re-exported so `codedb-bench/tokens.rs` is untouched behaviorally.
