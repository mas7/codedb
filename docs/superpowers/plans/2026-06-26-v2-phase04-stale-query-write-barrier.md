# CodeDB v2 — Phase 04: Stale Query & Write Barrier (fail-closed enforcement) — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Checkbox steps, TDD. New crate `codedb-barrier`. Git: `git -C /path/to/codedb` + ABSOLUTE paths in `git add`; inline `-m`. AGENTS.md per new crate if the hook requires. Lints: `#![forbid(unsafe_code)]`, no production `.unwrap()`, doc pub items, clippy `-D warnings`, fmt.

**Goal:** Expose freshness as two ENFORCED operations. `stale_facts(scope|packet)` enumerates exactly which facts are not `Current` (with state + offending inputs). `check_freshness_before_write(packet, intent)` is the **write barrier**: it returns `Allow` **only if every fact the packet relied on is `Current` under a consistent view**, else a **structured, non-overridable `Block`** (fail-closed). This is the operation the v2 gate measures for **100% catch-rate**. The barrier is AUTHORITY: the agent supplies intent; the engine supplies the verdict — no advisory input (ranking, agent's stated confidence) can move it.

**Architecture:** New crate `codedb-barrier` depending on `codedb-freshness` (the six-state `freshness` verdict + `VersionVector`/`Lineage`/`fact_vector_of(_edge)`/`view_vector_for`), `codedb-view` (`EffectiveView`/`ViewStamp`/`FileVersion`/`ViewGuard`/`ResultViewHeader`), `codedb-context` (`ContextPacket` — the guarded packet), `codedb-overlay` (`ShadowFact` → `Lineage`), `codedb-store` (`Hash`). Pure functions over a packet + the current view + a lineage.

**Spec (authoritative — READ it):** `~/Herd/lini/.../v2-freshness-lattice/phase-04-stale-query-and-write-barrier.md` + phases 01/03 + v1 phase-05 (`ContextPacket`/`ResultViewHeader`).

**Scope guard (DEFERRED):** applying the edit / `record_change` provenance (v3), auto-refresh (the barrier returns remedy ACTIONS but never executes them — keeps it pure/auditable), latency numbers (Phase 05).

## The one invariant everything serves
**`Allow` is reachable ONLY via an empty `stale_facts_packet` result under a view-consistent packet.** There is NO parameter, flag, env var, or `intent` text that turns a non-empty stale set into `Allow`. `Unknown` ⇒ `Block`. A freshness-computation error ⇒ `Block(UnknownFreshness)`. Errors fail closed, never open.

## File structure
```
~/Herd/codedb/crates/codedb-barrier/{Cargo.toml, AGENTS.md, LIMITATIONS.md, src/{lib.rs, stale.rs, barrier.rs, packet_view.rs}, tests/{barrier.rs, catch_property.rs}}
~/Herd/codedb/Cargo.toml   # + member
```

---

## Task 0: Scaffold + the result types (`stale.rs` types, `barrier.rs` types) — TDD
- [ ] Add member; deps `codedb-freshness`, `codedb-view`, `codedb-context`, `codedb-overlay`, `codedb-store`, serde, serde_json; dev tempfile + proptest. `lib.rs` (`#![forbid(unsafe_code)]` + clippy deny + module decls). AGENTS.md if needed.
- [ ] Types (serde): `StaleEntry{ fact: Hash, state: Freshness, offending_inputs: Vec<InputId>, view_presents: Vec<(InputId, VersionCoord)>, confidence: Confidence }`; `StaleScope{ Symbol(Hash), File(RepoPath), Module(String), Subgraph(Vec<Hash>) }`; `WriteIntent{ reason: String, target_scope: StaleScope }`; `enum WriteDecision{ Allow{ view: ViewStamp, attested_inputs: Vec<(InputId, VersionCoord)> }, Block(WriteBlock) }`; `WriteBlock{ code: BlockCode, stale: Vec<StaleEntry>, declared_view: ViewStamp, current_view: ViewStamp, remedy: Vec<RemedyAction>, overridable: bool /* ALWAYS false */ }`; `enum BlockCode{ StaleContext, UnknownFreshness, ViewMixing, ViewMoved, AheadOfView }`; `enum RemedyAction{ ReextractFile(RepoPath), RebuildPacketUnderView(ViewStamp), ResolveConflict(Hash), DeclareView(ViewStamp) }`. Test: each serializes; `WriteBlock::overridable` is always `false`. Commit `chore+feat(barrier): scaffold + stale/write-decision types`.

## Task 1: `stale_facts` + packet-view derivation (`stale.rs`, `packet_view.rs`) — TDD
- [ ] `packet_view.rs`: derive, from a `ContextPacket`'s `ResultViewHeader` (`base_snapshot`, `inputs: Vec<(RepoPath, Hash, LayerKind)>`, `scoped_stamp`), the per-input fact vectors the packet relied on: `pub fn packet_input_vectors(packet: &ContextPacket, extractor: VersionCoord, resolver: VersionCoord) -> Result<Vec<(Hash /*item symbol*/, VersionVector)>, BarrierError>` — for each packed item, build its `VersionVector` from the input `(path, content_hash)` it was built under (file-owned item → `fact_vector_of`; if the item's `why` shows a cross-file edge, use `fact_vector_of_edge` over the spanned files). If `packet.meta.view_header` is `None` → `Err(NoViewHeader)` (the packet wasn't built under a tracked view → the barrier will fail-closed).
- [ ] `stale.rs`: `pub fn stale_facts(facts: &[(Hash, VersionVector)], current_view: &ViewVector, lin: &mut Lineage) -> Vec<StaleEntry>` — run `freshness` over each; keep only non-`Current`; fill `offending_inputs` (the ids whose `compare` != Equal or were missing) + `view_presents`. `pub fn stale_facts_packet(packet, current_view: &EffectiveView, lin, ext, res) -> Result<Vec<StaleEntry>, BarrierError>` — `packet_input_vectors` → `view_vector_for(current_view, file_inputs_of(...))` → `stale_facts`.
- [ ] Tests: a packet whose inputs all match the current view ⇒ empty; a packet input whose file the current view presents at a NEWER hash (lineage `old→new`) ⇒ one `StaleEntry{ state: Stale, offending_inputs:[File(p)] }`; an orphaned (current view tombstones the file) ⇒ `Orphaned`. Commit `feat(barrier): stale_facts + stale_facts_packet (packet→fact-vectors→freshness)`.

## Task 2: The write barrier (`barrier.rs`) — TDD
- [ ] `pub fn check_freshness_before_write(packet: &ContextPacket, intent: &WriteIntent, current_view: &EffectiveView, lin: &mut Lineage, ext: VersionCoord, res: VersionCoord) -> WriteDecision`:
  1. **View consistency** (Phase 01): replay `ViewGuard` over the packet's inputs (`view_guard_replay`: build `FileVersion`s from `view_header.inputs` and admit each against the declared view reconstructed from those inputs; if two different hashes for the SAME path appear → `Block{ ViewMixing }`).
  2. **Freshness:** `stale_facts_packet(...)`. On `Err(NoViewHeader)`/any error → `Block{ UnknownFreshness }` (fail-closed). If the stale set is non-empty → `Block{ code: classify(&stale), stale, declared_view, current_view: current_stamp, remedy, overridable:false }` where `classify` = `ViewMoved` if declared≠current stamp on touched inputs & the diff is purely version-moved, else `AheadOfView` if any `AheadOfView` state, else `UnknownFreshness` if any `Unknown`, else `StaleContext`. `remedy` = concrete actions per stale entry (`ReextractFile` for Stale/Orphaned files, `ResolveConflict` for Conflicted, `RebuildPacketUnderView(current_stamp)`).
  3. Only if view-consistent AND stale set EMPTY → `Allow{ view: declared_stamp, attested_inputs }`.
- [ ] `pub fn view_guard_replay(packet) -> Result<(), ViewMixError>` (reuse `codedb_view::ViewGuard`).
- [ ] Unit tests — one per outcome: all-`Current` consistent packet ⇒ `Allow` with correct `attested_inputs`; one `Stale` fact ⇒ `Block{StaleContext}` listing exactly it + the offending input + a non-empty `remedy`; minimal packets triggering each `BlockCode` (`StaleContext`, `UnknownFreshness` (missing view_header), `ViewMixing` (dup path different hash), `ViewMoved`, `AheadOfView`). **Invariant test:** assert there is no code path / no `intent.reason` value that yields `Allow` for a non-empty stale set. Commit `feat(barrier): check_freshness_before_write (fail-closed, non-overridable) + per-BlockCode tests`.

## Task 3: The gate properties + integration (`tests/`) — TDD
- [ ] **100%-catch property (THE gate)** (proptest, reuse the Phase-02 overlay harness): build a packet under a view; apply a single-file edit via `codedb_overlay::extract_into_overlay` (so ≥1 packet input is now superseded — build the `Lineage` from the resulting shadows + the current view from the post-edit overlay); assert `check_freshness_before_write` returns `Block` — **NEVER `Allow`** — across fuzzed edit/packet interleavings. (Edits that touch a file NOT in the packet ⇒ may `Allow` — that's correct; only edits to packet inputs must block.)
- [ ] **No-override property:** exhaustively, no `intent` (varying `reason`/`target_scope`) makes a non-empty stale set `Allow`. (The type has no override entry point + a test sweeping intents.)
- [ ] **Fail-closed-on-error:** a packet with a missing/corrupt view_header (or inject a lineage fault) ⇒ `Block(UnknownFreshness)`, never `Allow`.
- [ ] **Integration:** build a packet on a 2-file fixture (extract+resolve+context), edit a packet-input file, `check_freshness_before_write` ⇒ `Block`; apply the `remedy` (re-extract via overlay + rebuild the packet under the current view) ⇒ `Allow`. Commit `feat(barrier): 100%-catch + no-override + fail-closed properties + build→edit→block→remedy→allow integration`.

## Task 4: whole-crate check + docs
- [ ] `cargo test --all` + clippy `-D warnings` + fmt clean. `LIMITATIONS.md`: over-blocking accepted (zero false-NEGATIVE is the gate; over-block rate is reported in Phase 05, not gated); TOCTOU between `Allow` and apply — `attested_inputs` must be re-verified atomically at apply (the v3 `record_change` contract); the barrier never auto-remedies (returns actions only); a `None` view_header fails closed. Commit `docs(barrier): phase-04 limitations (over-block, TOCTOU, non-overridable)`.

---

## Phase 04 Definition of Done
- [ ] `stale_facts(scope)` + `stale_facts_packet` return exactly the non-`Current` facts with offending inputs.
- [ ] `check_freshness_before_write` returns `Allow` ONLY for an all-`Current`, view-consistent packet.
- [ ] Each `BlockCode` has a unit test + a non-empty actionable `remedy`.
- [ ] **No-false-negative (100% catch)** property green over fuzzed edit/packet interleavings.
- [ ] No-override property green; fail-closed-on-error green.
- [ ] Integration: edit-after-build blocks, then allows after remedy.
- [ ] `just check`-equivalent clean.

## Carried-forward notes
- The barrier is v3 `record_change`'s precondition (`Allow.attested_inputs` becomes provenance); self-contained + testable here without v3.
- Defense-in-depth: a freshness filter at packet-BUILD time (refuse to build a packet from stale facts) is proposed for Phase 05.
- Requires complete `VersionVector`s (Phase 03's `fact_vector_of_edge` for cross-file packet items) — if a packet item's vector is incomplete, freshness fails-closed to `Unknown` → `Block`, which is safe (over-block) not unsafe.
