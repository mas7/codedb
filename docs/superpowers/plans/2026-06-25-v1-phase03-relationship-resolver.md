# CodeDB v1 — Phase 03: Relationship Resolver — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax.

**Goal:** Turn Phase 02's unresolved node facts (`Symbol`, `Import`, `RefOccurrence`) into the typed, directed **relationship graph** — `Defines`, `ModuleContains`, `Imports`, `References`, `Calls`, `ImplementsTrait`, `TestsCovers` — every edge carrying a **confidence** from the ladder (`exact > probable > syntactic > textual > unknown`) computed from *how* it was resolved. Honest by construction: anything tree-sitter-without-types can't prove (re-exports, method dispatch, macros, generics) is emitted at `probable`/`syntactic`/`unknown` with a `review_reason`, never silently promoted. Committed as new edge segments chaining the Phase-02 snapshot.

**Architecture:** A new GPU-free crate `codedb-resolve` depends on `codedb-store` + `codedb-extract` (for the typed fact structs). It loads the Phase-02 snapshot's facts via `Snapshot::scan` + `from_raw`, builds a per-crate name-resolution model (module tree + per-file `ScopeTable`), resolves each `RefOccurrence`/`Import` to target symbol(s) with a rule-based confidence, derives `ImplementsTrait`/`TestsCovers`, and publishes `Edge` segments via Phase 01. A `codedb resolve` CLI drives it.

**Tech Stack:** Rust 2021, `codedb-store`, `codedb-extract`, `serde`/`postcard`, `blake3`. No tree-sitter dependency directly (it reads facts, not source) — though `codedb-extract` pulls it transitively. Governance unchanged.

**Spec source:** `~/Herd/lini/docs/superpowers/specs/2026-06-24-codedb-standalone/v1-structural-core/phase-03-relationship-resolver.md` + `00-foundations.md`.

---

## Key design decisions (locked here)

1. **`Confidence` is a small total order (lattice).** `Exact(4) > Probable(3) > Syntactic(2) > Textual(1) > Unknown(0)`. The invariant **"confidence only decreases along a resolution path"** is realized as `min`. Define `Confidence` + `Edge` in `codedb-resolve` (v1; could move to a shared crate later).
2. **Edges reference Phase-02 facts by their logical `Loc`** (= `codedb_store::Hash`), the same content-derived id Phase 02 uses. `External`/`Opaque` endpoints are synthetic (resolver-local), NOT stored objects — they must not pollute GC reachability (they're values inside the edge payload, not object refs).
3. **Edge `Loc` id** = content hash of `(kind, src, dst, via)` so re-resolving the same snapshot is deterministic/idempotent.
4. **Syntactic only** — no type inference/trait solving/macro expansion. The honest ceiling (method dispatch → `probable`/`syntactic`) is documented and measured (Task 7 + Phase 07).
5. **`--strict` mode** emits only `Exact`+`Probable` edges (precision arm); default also emits `Syntactic`/`Textual` (recall arm). `Unknown` edges are always emitted (they surface blind spots) but excluded from `--strict`.
6. Edge segments **chain** the Phase-02 manifest (`parent_manifest`); the resolver reads the latest snapshot and publishes a new one adding the edge segment.

---

## File structure

```
~/Herd/codedb/crates/codedb-resolve/
  Cargo.toml ; AGENTS.md
  src/
    lib.rs        # docs + module wiring + re-exports
    edge.rs       # Confidence, EdgeKind, Endpoint, Edge + to_raw/from_raw
    load.rs       # load Phase-02 facts from a snapshot into in-memory tables
    scope.rs      # ScopeTable, module tree, glob/import fixpoint
    resolve.rs    # occurrence → candidates + confidence; emit Defines/ModuleContains/Imports/References/Calls
    impls.rs      # ImplementsTrait derivation
    tests_cover.rs# TestsCovers BFS derivation
    diagnostics.rs# confidence histograms + unresolved report
    resolve_snapshot.rs # top-level: load → resolve → derive → publish
  tests/
    fixtures/     # one fixture per ladder rung (checked in)
    rungs.rs      # golden resolution tests + monotonicity + honesty
~/Herd/codedb/crates/codedb/src/main.rs  # add `resolve` subcommand
~/Herd/codedb/Cargo.toml                  # add codedb-resolve member
```

---

## Task 0: Scaffold `codedb-resolve`
- [ ] Add member + crate (`Cargo.toml` deps: `codedb-store`, `codedb-extract`, serde, postcard, blake3; dev: tempfile). `src/lib.rs` with `#![forbid(unsafe_code)]` + `#![cfg_attr(not(test), deny(clippy::unwrap_used))]` + `pub mod edge;`. Stub `edge.rs`. `cargo build` green. Commit `chore(resolve): scaffold codedb-resolve crate` (create `AGENTS.md` if the hook requires). Use `git -C` + ABSOLUTE paths.

## Task 1: Edge fact type + confidence lattice + codec (TDD)
- [ ] **Test:** `Confidence` ordering (`Exact > … > Unknown`), `Confidence::min` (path rule), `Edge` round-trips through `RawFact` (kind `FactKind::Edge`), and `Edge.id` is deterministic from `(kind, src, dst, via)`.
- [ ] **Implement** in `edge.rs`:
```rust
use codedb_store::{FactKind, Hash, RawFact, StoreError};
use serde::{Deserialize, Serialize};

/// Confidence ladder (a small total order; higher = more certain).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Confidence { Unknown, Textual, Syntactic, Probable, Exact }
impl Confidence {
    /// The minimum (a path is only as confident as its weakest hop).
    #[must_use] pub fn min(self, other: Self) -> Self { core::cmp::min(self, other) }
}

/// Relationship kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EdgeKind { Defines, ModuleContains, Imports, References, Calls, ImplementsTrait, TestsCovers }

/// An edge endpoint.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Endpoint {
    /// A symbol fact (by logical id).
    Symbol(Hash),
    /// A file fact (by logical id).
    File(Hash),
    /// A reference occurrence (by logical id).
    RefOccurrence(Hash),
    /// An external (out-of-repo) target — synthetic, not stored.
    External { krate: String, path: String },
    /// A macro/parse-opaque target — synthetic.
    Opaque,
}

/// A typed, directed relationship edge with confidence + provenance.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    /// Content-derived logical id (from kind+src+dst+via).
    pub id: Hash,
    /// Relationship kind.
    pub kind: EdgeKind,
    /// Source endpoint.
    pub src: Endpoint,
    /// Destination endpoint.
    pub dst: Endpoint,
    /// Confidence from the ladder.
    pub confidence: Confidence,
    /// Why this is probable/unknown/ambiguous (set for those; flagged for review).
    pub review_reason: Option<String>,
    /// The Import/RefOccurrence that produced this edge (provenance).
    pub via: Option<Hash>,
    /// Manifest root this was resolved against (honesty stamp).
    pub snapshot: Hash,
}
```
Provide `Edge::new(kind, src, dst, confidence, review_reason, via, snapshot)` computing `id` from a length-prefixed hash of `(kind tag, src, dst, via)`, and `to_raw`/`from_raw` (postcard, `FactKind::Edge`, kind-check on decode). Commit `feat(resolve): Edge fact + confidence lattice + codec`.

## Task 2: Load Phase-02 facts from a snapshot (TDD)
- [ ] **Test:** ingest a fixture repo with Phase 02 (or hand-build a snapshot), then `load_snapshot(store, root)` returns tables: `symbols: Vec<SymbolFact>`, `imports`, `refs`, `ranges`, indexed by `Loc` and by file. (Use a small fixture built via `codedb_extract::extract_commit` — Phase 02 Task 6 — or, if 02 isn't merged yet, build the snapshot directly from `walk_file` output + Phase 01 commit.)
- [ ] **Implement** `load.rs`: `Snapshot::scan_kind(FactKind::Symbol)` etc., `SymbolFact::from_raw`, build `HashMap<Loc, SymbolFact>` + per-file groupings + a `name_path → [Loc]` index. Commit.

## Task 3: ScopeTable + module tree + import fixpoint (TDD)
- [ ] **Test:** golden — for the `sample_crate` fixture, `ScopeTable(net.rs)` has module_path `crate::net`, `imports["Duration"] -> std::time::Duration`, `local_items` containing `Client`/`decode`; the module tree links `crate` → `net`.
- [ ] **Implement** `scope.rs`: build the crate module tree from `Mod` symbols + file modules; per-file `ScopeTable { module_path, imports, glob_imports, local_items, prelude }`; a bounded fixpoint following re-export (`pub use`) chains. Commit.

## Task 4: Resolve occurrences → edges + confidence (TDD, the core)
- [ ] **Test (golden, the contract):** fixtures per rung (Task 7 adds more) — at minimum: a free-fn call resolves `Calls @ Exact`; a local `use` lands `Imports @ Exact`; `Defines`/`ModuleContains` are `Exact`.
- [ ] **Implement** `resolve.rs`: emit `Defines`(file→symbol) + `ModuleContains`(mod→symbol) at `Exact` from containment; resolve each `Import` → `Imports` edge at confidence per route; resolve each `RefOccurrence` via `ScopeTable` to candidate symbols and emit `References` (+ `Calls` for `CallCallee`) per the ladder rules:
  - 0 candidates & external/prelude → `Endpoint::External` @ `Textual`
  - 0 candidates & opaque region → `Endpoint::Opaque` @ `Unknown` (`review_reason="macro/parse-opaque"`)
  - 1 candidate, unambiguous → `Exact` (free fn / unique `use`) or `Probable` (method-by-name, re-export chain, alias/generic — set `review_reason`)
  - >1 candidates → one edge per candidate @ `Syntactic` (mark ambiguous; cap at 8, flag overflow)
  - **Invariant:** confidence only decreases along a path (`min`); never auto-promote. Commit.

## Task 5: ImplementsTrait + TestsCovers (TDD)
- [ ] **Test:** `impl Trait for Type` → `ImplementsTrait(impl→trait) @ Exact` when both resolve uniquely (else Probable). A `#[test]` fn's `TestsCovers` targets = in-crate symbols reachable via `Calls`/`References` up to depth `D_test` (default 2), each at the min confidence along the path.
- [ ] **Implement** `impls.rs` + `tests_cover.rs` (BFS with depth + min-confidence floor; configurable). Commit.

## Task 6: `codedb resolve` CLI + publish + diagnostics (TDD)
- [ ] **Test (integration):** extract a fixture repo (Phase 02), then `resolve_snapshot(store, root, opts)` publishes a new snapshot chaining the Phase-02 manifest whose scan yields the expected edge counts; `--strict` excludes Syntactic/Textual/Unknown.
- [ ] **Implement** `resolve_snapshot.rs` (load → resolve → derive → `put_segment_bytes(Edge facts)` → `publish` chaining parent) + `diagnostics.rs` (counts by `(kind, confidence)`, unresolved report) + the `codedb resolve <store> [--strict] [--test-depth N]` subcommand. Commit.

## Task 7: Golden rungs + monotonicity + honesty (TDD)
- [ ] Fixtures + tests for every ladder rung: **exact** (free-fn call, local use, unique impl), **probable** (method call → one impl; `pub use` re-export chain), **syntactic** (method name on two types → edge to each, ambiguous), **textual** (`Vec::new()` → External stub, excluded under `--strict`), **unknown** (macro-generated call + occurrence in macro body → Opaque/Unknown).
- [ ] **Property:** confidence never increases along a multi-hop path. **Property:** every emitted edge's `src`/`dst` Loc exists in the snapshot (for non-synthetic endpoints). **Honesty:** no edge touching a macro/parse-error region is `Exact`.
- [ ] Produce the advisory rust-analyzer differential limitations table (measurement, NOT a gate) for Phase 07. Commit.

---

## Phase 03 Definition of Done
- [ ] `codedb resolve` publishes edge segments chaining the Phase-02 snapshot.
- [ ] Every edge carries a confidence; probable/unknown/ambiguous-syntactic carry `review_reason`; no macro/parse edge is `Exact`.
- [ ] Golden fixtures pass for all five rungs; confidence-monotonicity property green.
- [ ] `--strict` yields only Exact+Probable.
- [ ] Diagnostics report edge counts by `(kind, confidence)` + unresolved report.
- [ ] `just check` passes (fmt + clippy `-D warnings` + `cargo test --all`); release build clean.

## Carried-forward notes
- Method-dispatch precision is the v1 ceiling (probable/syntactic). `--strict` isolates the high-confidence subgraph; Phase 07 reports both arms — this is what `context_for_task` (Phase 05) ranks over.
- `External`/`Opaque` endpoints are payload values, not object references — confirm they don't enter `gc` root reachability.
- The `Calls` edges (callers/callees) and `TestsCovers` are exactly what Phase 04's `callers`/`callees`/`tests_for` queries read.
