# CodeDB v1 — Phase 04: Indexes and Queries — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Steps use checkbox (`- [ ]`) syntax. Subagents work fine on this crate (it pulls tree-sitter only transitively/cached — NOT the `codedb-extract` crate that stalls).

**Goal:** Build the read-side of CodeDB — in-memory derived indexes (path / symbol / range / edge) over a snapshot's facts+edges, and the six code-native queries `symbol_at`, `references`, `callers`, `callees`, `imports`, `tests_for`, each returning a `QueryResult<T>` stamped with snapshot/scope/truncation/confidence. No SQL. Deterministic.

**Architecture:** One new GPU-free crate `codedb-query` (folding the spec's `codedb-index`+`codedb-query` into modules: `index`, `result`, `query`). It depends on `codedb-store` (Snapshot scan), `codedb-extract` (`SymbolFact`/`RangeFact`/`FileFact` + `from_raw`), and `codedb-resolve` (`Edge`/`EdgeKind`/`Endpoint`/`Confidence` + `Edge::from_raw`). It scans the snapshot once into in-memory `Indexes`, then answers queries as pure functions. The `codedb` CLI gains `codedb query <name> …` (JSON output).

**Tech stack:** Rust, the three codedb crates, serde (for JSON CLI output — add `serde_json` to the bin or use a tiny manual JSON; prefer `serde` derive + `serde_json`), blake3 via Hash. Governance unchanged.

**Spec:** `~/Herd/lini/docs/superpowers/specs/2026-06-24-codedb-standalone/v1-structural-core/phase-04-indexes-and-queries.md` + `00-foundations.md`.

## v1 simplifications (documented deviations)
- **In-memory indexes, rebuilt per query run.** The spec's content-addressed index persistence into `manifest.indexes` (a self-contained-snapshot optimization) is DEFERRED — it doesn't affect the gate, and the spec itself says "v1 rebuilds indexes per ingest." Queries build `Indexes` from a single snapshot scan each run. (Record this in the crate's `LIMITATIONS`/docs.)
- **Single `codedb-query` crate** with `index`/`result`/`query` modules instead of two crates.
- **SymbolIndex = sorted/hashed `Vec` + maps** (no FST — deferred perf).

---

## File structure
```
~/Herd/codedb/crates/codedb-query/
  Cargo.toml ; AGENTS.md
  src/
    lib.rs        # docs + module wiring + re-exports
    result.rs     # QueryResult<T>, QueryMeta, Scope, SymbolRef, QueryOpts
    index.rs      # Indexes { path, symbol(by name/name_path/suffix), ranges_by_file, edges_in/out, symbols } + Indexes::build(&os, root)
    query.rs       # the six queries over &Indexes
  tests/
    queries.rs    # golden query tests + symbol_at + adjacency symmetry + determinism + metadata
~/Herd/codedb/crates/codedb/src/main.rs   # add `query` subcommands (JSON)
~/Herd/codedb/crates/codedb/Cargo.toml    # + codedb-query, serde_json
~/Herd/codedb/Cargo.toml                  # + codedb-query member; + serde_json workspace dep
```

---

## Task 0: Scaffold `codedb-query`
- [ ] Add member + workspace `serde_json = "1"`. Crate `Cargo.toml` deps: codedb-store, codedb-extract, codedb-resolve, serde, serde_json; dev tempfile. `lib.rs` (`#![forbid(unsafe_code)]` + `#![cfg_attr(not(test), deny(clippy::unwrap_used))]` + `pub mod result; pub mod index; pub mod query;`) + stub the three modules. `cargo build -p codedb-query` green. Commit `chore(query): scaffold codedb-query crate` (AGENTS.md if hook requires; `git -C` + ABSOLUTE paths; inline `-m`).

## Task 1: Result envelope (`result.rs`) — TDD
- [ ] Types (serde `Serialize` for JSON output):
```rust
pub enum Scope { WholeRepo, Crate(String), File(String), Symbol(String) }
pub struct QueryMeta { pub snapshot: String, pub git_commit: String, pub scope: Scope, pub truncated: bool, pub total_before_limit: u32, pub confidence_floor: Option<Confidence>, pub elapsed_micros: u64 }
pub struct QueryResult<T> { pub items: Vec<T>, pub meta: QueryMeta }
pub enum SymbolRef { NamePath(String), Id(Hash) }
pub struct QueryOpts { pub confidence_floor: Confidence, pub limit: usize, pub scope: Scope }  // default floor=Textual, limit=large
```
Tests: `QueryResult` serializes to JSON with a `meta` block; `QueryOpts::default()` floor=Textual. Commit `feat(query): QueryResult/QueryMeta/Scope/SymbolRef envelope`.

## Task 2: Build in-memory indexes (`index.rs`) — TDD
- [ ] `Indexes::build(os: &ObjectStore, root: Hash) -> Result<Indexes, StoreError>`: one scan of the snapshot → decode `FileFact`/`SymbolFact`/`RangeFact` (codedb-extract) + `Edge` (codedb-resolve). Populate:
  - `path: HashMap<String, (Hash /*file id*/, String /*blob*/)>`
  - `symbols: HashMap<Hash, SymbolFact>`; `by_name: HashMap<String, Vec<Hash>>`; `by_name_path: HashMap<String, Vec<Hash>>`; `by_suffix` (last `::` segment → ids, so `connect` finds `…::connect`)
  - `ranges_by_file: HashMap<Hash, Vec<RangeEntry{ start, end, symbol: Hash, depth }>>` sorted by `(start, Reverse(end))`; `depth` = containment depth (compute by nesting via `def_range` spans, or symbol `parent` chain length)
  - `edges_out: HashMap<Hash, Vec<EdgeRef>>`, `edges_in: HashMap<Hash, Vec<EdgeRef>>` where `EdgeRef{ kind: EdgeKind, other: Endpoint, confidence: Confidence, edge_id: Hash }`, keyed by the symbol/file/ref Hash of the endpoint; sorted within a slice by `(kind, Reverse(confidence), other)`.
  Also keep `manifest.source.git_commit` + `root` for the envelope.
- [ ] Test: build from a snapshot (extract+resolve a fixture first — reuse the git-fixture helper; call `codedb_extract::extract_commit` then `codedb_resolve::resolve_snapshot`, then `Indexes::build(&os, current_root)`); assert path/symbol/edge maps non-empty and a known symbol resolves by name_path + by suffix. Commit `feat(query): in-memory path/symbol/range/edge indexes`.

## Task 3: `symbol_at` + SymbolRef resolution — TDD
- [ ] `resolve_symbol_ref(&Indexes, &SymbolRef) -> Vec<Hash>` (NamePath via by_name_path then by_suffix; Id direct). `symbol_at(&Indexes, file: &str, byte: u32) -> QueryResult<SymbolHit>`: find the file's RangeEntries, binary-search/scan for the INNERMOST (max depth) range containing `byte`; map to its symbol. `SymbolHit{ symbol: Hash, name_path, kind, def_range: Hash, signature }`.
- [ ] Tests (golden, nested items): probe a byte inside a nested impl method → returns the innermost method symbol; probe whitespace/outside any item → empty items, `meta` populated. Commit `feat(query): symbol_at (innermost) + SymbolRef resolution`.

## Task 4: edge-traversing queries + imports — TDD
- [ ] `references` (edges_in where kind∈{References,Calls}), `callers` (edges_in kind=Calls), `callees` (edges_out kind=Calls), `tests_for` (edges_in kind=TestsCovers), `imports` (the file's Import facts/edges with resolved target+confidence). All take `QueryOpts`; filter by `confidence_floor`; sort by `(Reverse(confidence), name_path, id)`; apply `limit` setting `truncated`/`total_before_limit`; fill `confidence_floor` meta = lowest included edge confidence. Hit shapes per the spec (`RefHit`, `CallEdge`, `ImportHit`, `TestHit`).
- [ ] Tests (on extract+resolve goldens): `callers(decode)` includes the caller; `callees(connect)` includes decode; `confidence_floor=Probable` drops Textual edges; `limit=1` sets `truncated=true` + correct `total_before_limit`. Commit `feat(query): references/callers/callees/imports/tests_for over EdgeIndex`.

## Task 5: `codedb query` CLI + goldens + properties — TDD
- [ ] CLI: `codedb query symbol-at|references|callers|callees|imports|tests-for <store> [--file|--symbol|--byte|--min-confidence|--limit]` → builds `Indexes` for current root, runs the query, prints `QueryResult<T>` as pretty JSON (serde_json). Add deps.
- [ ] Tests: **adjacency symmetry property** — `callees(A)` contains B ⇔ `callers(B)` contains A at the same confidence; **determinism** — same `(snapshot,args)` → byte-identical JSON; **metadata** — snapshot/git_commit stamped correctly; a CLI smoke test (build store via extract+resolve, run `codedb query callers …`, assert JSON has `items`+`meta`).
- [ ] Run `cargo test --all` + clippy `-D warnings` + fmt; commit `feat(query): codedb query CLI + adjacency-symmetry/determinism/metadata tests`.

---

## Phase 04 Definition of Done
- [ ] Four in-memory indexes build from a snapshot (path/symbol/range/edge); a known symbol resolves by name_path and by suffix.
- [ ] All six queries return `QueryResult<T>` with full `meta` (snapshot, scope, truncated, total_before_limit, confidence_floor).
- [ ] `symbol_at` returns the innermost containing symbol; adjacency-symmetry property green.
- [ ] `confidence_floor` filtering works; `codedb query …` prints JSON with metadata; determinism (identical output for identical inputs).
- [ ] No SQL; no `context_for_task` (Phase 05); index persistence into `manifest.indexes` is a DOCUMENTED v1 deferral (in-memory rebuild).
- [ ] `just check` passes (fmt + clippy `-D warnings` + `cargo test --all`); release build clean.

## Carried-forward notes
- These six queries are exactly what Phase 05's `context_for_task` expands over (seed → typed graph expansion via EdgeIndex → rank → pack).
- A call site appears in BOTH `references` and `callers` — documented so Phase 05/06 don't double-count tokens.
- Index persistence (`manifest.indexes`) + freshness flags (`is_stale`) are deferred to a later iteration / v2.
