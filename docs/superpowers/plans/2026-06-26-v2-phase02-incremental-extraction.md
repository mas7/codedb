# CodeDB v2 — Phase 02: Incremental Extraction (overlay re-extract + shadowing) — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Checkbox steps, TDD. New crate `codedb-overlay` (pulls tree-sitter transitively — CACHED, builds fine; if any cargo cmd >10min report BLOCKED). Git: `git -C /path/to/codedb` + ABSOLUTE paths in `git add`; inline `-m`. AGENTS.md per new crate if the hook requires. Lints: `#![forbid(unsafe_code)]`, no production `.unwrap()`, doc pub items, clippy `-D warnings`, fmt.

**Goal:** When one file changes, re-extract **only that file** into the active overlay and **shadow** the now-stale facts via immutable superseding facts — never mutating a durable fact, never re-extracting the rest of the repo. The load-bearing correctness claim (half the v2 gate): the incremental effective fact graph is **bit-for-bit equal** to extracting the whole repo from scratch at the same effective bytes — proven by a differential test that holds at **every intermediate step**.

**Architecture:** New crate `codedb-overlay` depending on `codedb-view` (EffectiveView/FileVersion/ViewStamp), `codedb-extract` (per-file `walk_file`), `codedb-resolve` (edge resolution), `codedb-query` (Indexes for the affected-set computation), `codedb-store`. `extract_into_overlay(path, input, view) -> OverlayDelta`. **The differential harness `incremental_eq_full` is the oracle** — it forces the affected-set (minimal ripple) computation to be complete: if incident-set misses a dependency, equivalence fails and we widen until green.

**Spec (authoritative — READ it):** `~/Herd/lini/docs/superpowers/specs/2026-06-24-codedb-standalone/v2-freshness-lattice/phase-02-incremental-extraction.md` + `phase-01-overlay-views.md`.

**Scope guard (DEFERRED):** the freshness/dominance verdict that *consumes* shadows (Phase 03), the stale-query + write barrier (Phase 04), latency tuning (Phase 05), multi-language, predictive extraction. Phase 02 = produce overlay facts + shadows + prove equivalence.

## Key invariants (the whole phase serves these)
1. **Immutability**: no durable fact is ever mutated/removed; dropping the overlay restores the exact durable fact set.
2. **Minimal ripple**: an edit to `P` produces/shadows only facts in `file_owned(P) ∪ incident(P)` — nothing owned by some `Q≠P` and not incident to `P`.
3. **Equivalence**: effective-graph(durable + overlay deltas) == full-extract-at-effective-bytes, **at every step**.

## File structure
```
~/Herd/codedb/crates/codedb-overlay/{Cargo.toml, AGENTS.md, LIMITATIONS.md, src/{lib.rs, delta.rs, shadow.rs, view_facts.rs, extract.rs, incident.rs, materialize.rs}, tests/differential.rs}
~/Herd/codedb/Cargo.toml   # + codedb-overlay member
```

---

## Task 0: Scaffold `codedb-overlay` + the differential test scaffolding
- [ ] Add member; deps `codedb-view`, `codedb-extract`, `codedb-resolve`, `codedb-query`, `codedb-store`, serde, serde_json; dev tempfile. `lib.rs` (`#![forbid(unsafe_code)]` + clippy deny + `pub mod delta; pub mod shadow; pub mod view_facts; pub mod extract; pub mod incident; pub mod materialize;`). Stub modules.
- [ ] In `tests/differential.rs`, build (don't yet assert) the harness scaffolding: a helper that extracts+resolves a fixture repo at given file-bytes into an in-memory fact set (reuse the codedb-query/codedb-resolve test helpers: `extract_commit`→`resolve_snapshot`→`Indexes::build`), so later tasks can compare incremental vs full. `cargo build -p codedb-overlay` green. Commit `chore(overlay): scaffold codedb-overlay + differential test harness skeleton`.

## Task 1: Delta + shadow + input types (`delta.rs`, `shadow.rs`) — TDD
- [ ] `delta.rs`: `pub enum BufferInput { Bytes(Vec<u8>), Tombstone }`; `pub struct OverlayDelta { pub new_facts: Vec<OverlayFact>, pub shadows: Vec<ShadowFact>, pub file_version: FileVersion }`. `OverlayFact` = an enum/wrapper over the v1 fact + edge kinds (`SymbolFact`/`RangeFact`/`ImportFact`/`RefOccurrenceFact`/`FileFact` from codedb-extract + `Edge` from codedb-resolve) tagged with the originating `FileVersion`. Each carries its content-derived `Loc`/`FactId` (= `Hash`).
- [ ] `shadow.rs`: `pub enum ShadowFact { SupersededBy{ old: Hash, new: Hash, in_view: ViewStamp }, InvalidatedBy{ old: Hash, cause: FileVersion, in_view: ViewStamp }, MovedSource{ old: Hash, new_path: RepoPath, new: Hash, in_view: ViewStamp } }` (serde). Test: each variant round-trips serde; an `OverlayDelta` serializes. Commit `feat(overlay): OverlayDelta + BufferInput + ShadowFact kinds`.

## Task 2: Affected-set computation (`view_facts.rs`) — TDD
- [ ] Over a built `Indexes` (the current effective view's fact set): `pub fn file_owned(ix: &Indexes, path: &RepoPath) -> FileOwned` — the symbols, ranges, imports, ref-occurrences, and INTRA-file edges owned by `path` (file-determined facts). `pub fn cross_file_incident(ix: &Indexes, path: &RepoPath) -> Incident` — the cross-file edges that an edit to `path` could change: (a) edges whose source file is `path`, (b) edges whose target/endpoint is in `path`, AND **(c) ref-occurrences in OTHER files that resolve (by name) to a symbol DEFINED in `path`** (so renaming/removing a symbol in P correctly re-resolves callers elsewhere — the name-dependency closure). Use the `Indexes` `by_name`/`by_name_path`/`edges_in`/`edges_out`/`path_to_file` maps.
- [ ] Tests (on an extract+resolve fixture): for a leaf file with only intra-file refs, `cross_file_incident` is empty; for a file `P` defining `foo` that another file calls, incident includes that caller's edge AND (per (c)) the caller's ref-by-name. Document that (c) is the dependency-closure that makes equivalence hold. Commit `feat(overlay): file-owned + cross-file-incident affected-set (name-dependency closure)`.

## Task 3: `extract_into_overlay` — file-owned re-extract + shadows (`extract.rs`) — TDD
- [ ] `pub fn extract_into_overlay(path: RepoPath, input: BufferInput, view: &EffectiveView, ix: &Indexes) -> OverlayDelta`: compute `new_fv = FileVersion` for the input (hash, layer from view, seq); parse `Bytes` via `codedb_extract::walk_file(path, bytes)` → new file-owned facts keyed to `new_fv` (Tombstone → none); compute `old_owned = file_owned(ix, path)`; build file-owned shadows — each old owned fact → `SupersededBy(new equivalent by name/range)` if a counterpart exists in `new_owned`, else `InvalidatedBy(new_fv)` (deleted symbol or tombstone); each `in_view = ViewStamp::for_scope(&view.resolved, &[path])`. (Incident edges handled in Task 4 — leave `new_facts` = file-owned for now.)
- [ ] Tests: editing a leaf file's function body → file-owned shadows only, all `SupersededBy`; deleting a symbol → that symbol's fact gets `InvalidatedBy` (no replacement); a tombstone input → all old owned facts `InvalidatedBy`, no new facts. Commit `feat(overlay): extract_into_overlay file-owned re-extract + superseding shadows`.

## Task 4: Incident re-resolution (`incident.rs`) — TDD
- [ ] `pub fn resolve_incident(path: &RepoPath, new_owned: &[OverlayFact], view: &EffectiveView, ix: &Indexes) -> (Vec<OverlayFact>/*new edges*/, Vec<ShadowFact>/*incident shadows*/)`: re-resolve the incident edges from Task 2 using the v1 resolver semantics, against the effective fact set = (new_owned for P) + (other files' facts as seen in `view`/`ix`). For each old incident edge → `SupersededBy(new edge)` if it re-resolves to an equivalent, else `InvalidatedBy`. New edges that didn't exist before are added to `new_facts`. Wire into `extract_into_overlay` so the returned `OverlayDelta.new_facts` includes incident edges and `.shadows` includes incident shadows. Detect **rename** (tombstone at P + the same symbol-set now owned by a different path's overlay) → emit `MovedSource`; keep it conservative (exact symbol-set match) else delete+add.
- [ ] Tests: file `P` defines `foo`; file `Q` calls `foo()`. Edit `P` renaming `foo`→`bar`: incident yields `Q`'s call edge `SupersededBy`/`InvalidatedBy` correctly (the old `Q→P::foo` edge is invalidated; a new edge appears iff `Q` now resolves). Editing `P`'s body without touching its API → incident edges unchanged (no spurious incident shadows). Commit `feat(overlay): incident cross-file edge re-resolution + rename (MovedSource)`.

## Task 5: Materialize + the differential & property tests (`materialize.rs` + `tests/`) — TDD
- [ ] `materialize.rs`: `pub fn effective_facts(durable_ix: &Indexes, deltas: &[OverlayDelta]) -> EffectiveFactSet` — apply the overlay deltas + shadows to the durable fact set to produce the *effective* graph (a fact is present iff not shadowed by a later `SupersededBy`/`InvalidatedBy` valid under the view; superseding replacements + new facts included; `layer_seq` breaks ties). This is the test-time stand-in for Phase 04's query barrier.
- [ ] **Differential harness** `pub fn incremental_eq_full(repo, edit_sequence) -> Result<(), Mismatch>` (in `tests/` or lib, shared with Phase 05): start from a durable snapshot; apply each single-file edit via `extract_into_overlay`, accumulating deltas; after EACH edit, assert `effective_facts(durable, deltas)` equals a **full** extract+resolve at the current effective bytes — **same FactId set, same edges, same content hashes**. Compare as sorted sets of `Hash`/edge-tuples.
- [ ] Tests: (1) **minimal-ripple property** — for a random edit to `P`, every fact in the delta is in `file_owned(P) ∪ incident(P)`; zero violations. (2) **immutability property** — over any edit sequence, the durable fact set is byte-unchanged; clearing deltas restores it. (3) **differential** — `incremental_eq_full` over a multi-file fixture with an edit sequence (a body edit, an API rename that ripples to a caller, a symbol delete, a file tombstone, a re-edit) is bit-for-bit equal at every step. (4) **codegen/macro fail-closed** — a fact depending on a macro/codegen (not a pure function of source bytes) is detected and marked non-incremental (a `NonIncremental` flag on the delta) rather than silently re-used. Commit `feat(overlay): effective-facts materialize + incremental==full differential + ripple/immutability/fail-closed property tests`.

## Task 6: whole-crate check + docs
- [ ] `cargo test --all` + clippy `-D warnings` + fmt clean. `LIMITATIONS.md`: incident-set conservatism (over-includes for safety; equivalence > minimality when they conflict), rename heuristic is exact-symbol-set-only (else delete+add), macro/codegen facts routed to fail-closed `NonIncremental`, no persistence (in-memory overlay). Commit `docs(overlay): phase-02 limitations + invariants`.

---

## Phase 02 Definition of Done
- [ ] `extract_into_overlay` produces overlay facts keyed to the new `FileVersion`, **never mutating durables**.
- [ ] Shadows emit `SupersededBy`/`InvalidatedBy`/`MovedSource`, each stamped with `in_view`.
- [ ] Minimal-ripple property green (nothing outside `file_owned(P) ∪ incident(P)`).
- [ ] Immutability property green (drop overlay ⇒ durable set unchanged).
- [ ] `incremental_eq_full` green at the **final state AND every intermediate step**, over a multi-file edit sequence (and fuzzed edits).
- [ ] Macro/codegen facts detected → fail-closed `NonIncremental`, not silently re-used.
- [ ] `just check`-equivalent clean.

## Carried-forward notes
- The name-dependency closure in `cross_file_incident` (refs elsewhere that resolve INTO P) is what makes equivalence hold — if the differential test fails, widen the incident set here first.
- Equivalence requires v1 resolver determinism (stable ordering, no HashMap order in FactIds). If the differential test flaps, that's a v1 determinism bug surfaced here — fix it in the resolver.
- `effective_facts` here is the test-time materialization; Phase 04 makes the real query layer consult shadows under the dominance verdict (Phase 03).
- A heavily-referenced file (core trait) has a large incident set → large per-edit delta → flagged for Phase 05's <25ms budget (capping/deferral allowed only if it never breaks equivalence).
