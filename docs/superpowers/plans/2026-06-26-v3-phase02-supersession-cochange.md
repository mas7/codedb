# CodeDB v3 — Phase 02: Supersession & Co-change edges — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Checkbox steps, TDD. Extends the existing `codedb-memory` crate (no new crate). Git: `git -C /path/to/codedb` + ABSOLUTE paths in `git add`; inline `-m`. The lini create-first hook blocks Bash commands containing a relative `crates/<X>/` token — edit via Write/Edit, absolute paths in `git add`, cargo with `-p` package flags only. Lints: `#![forbid(unsafe_code)]`, no production `.unwrap()`, doc all pub items, clippy `-D warnings`, fmt. NO wall-clock: `now` is always a passed-in `i64` (unix secs), never `SystemTime::now()` — this is what makes decay deterministic + order-independent.

**Goal:** Turn phase-01's immutable change-facts into a queryable provenance graph: two **exact authority** edges — `ChangedBy` (target was touched by a change) and `SupersededBy` (a change replaced a target's *contract*) — plus one **advisory probable** edge — `CoChange` (files that historically move together), made useful-without-pollution via **TF-IDF-for-edits size-weighting + exponential time decay**. The edges land as facts; nothing here decides correctness.

**Architecture:** New modules in `codedb-memory`: `edges.rs` (shapes + content addresses), `supersede.rs` (`derive_supersession`), `cochange.rs` (`idf_weight`/`decay`/`churn_balance` + the `CoChangeBackend` trait with `StoredDecayed` and `EventLog` impls), `change_graph.rs` (build the graph from the change-log, persist, the schema-case differential). Co-change weight is anchored to `max(c.at)` so it is **order-independent** (the central correctness property).

**Spec (authoritative — READ it):** `~/Herd/lini/docs/superpowers/specs/2026-06-24-codedb-standalone/v3-why-memory/phase-02-supersession-and-cochange-edges.md` + `phase-01`.

**Scope guard (DEFERRED):** querying these edges (`lineage`/`co_changed_with`/`reason_still_applies?`) → phase-03; using co-change in retrieval → phase-04; semantic similarity → v4. Symbol-level co-change is feature-flagged off (file-level is primary).

## File structure
```
~/Herd/codedb/crates/codedb-memory/src/{edges.rs, supersede.rs, cochange.rs, change_graph.rs}   # new
~/Herd/codedb/crates/codedb-memory/src/lib.rs                                                     # + module decls
~/Herd/codedb/crates/codedb-memory/tests/change_graph_differential.rs                             # new
~/Herd/codedb/crates/codedb/src/main.rs                                                            # + `build-change-graph` subcommand
```

---

## Task 0: Edge fact shapes (`edges.rs`) — TDD

- [ ] **Types** (serde, `Clone, Debug, PartialEq`; use `codedb_store::Hash`, `crate::change_fact::ChangeId`, `codedb_resolve::Confidence`, `crate::change_fact::SymbolChangeKind`):
```rust
pub enum Target { Symbol(Hash), File(Hash) }
pub struct ChangedBy { pub target: Target, pub change: ChangeId, pub confidence: Confidence }
pub struct SupersededBy { pub old_change: ChangeId, pub new_change: ChangeId, pub target: Target, pub kind: SymbolChangeKind, pub confidence: Confidence }
pub struct MovedSource { pub old_path: String, pub new_path: String, pub change: ChangeId }
pub struct CoChange { pub a: Hash, pub b: Hash, pub weight: f32, pub support: u32, pub last_seen: i64, pub confidence: Confidence }  // a < b canonical
```
- [ ] **Content addresses + canonical pair:** `ChangedBy::id()`/`SupersededBy::id()` = `Hash::of(&postcard::to_stdvec(self)?)`. `CoChange::pair_key(x: Hash, y: Hash) -> (Hash, Hash)` returns `(min,max)` so `{a,b}` is unordered/canonical. `ChangedBy`/`SupersededBy` carry `confidence = Confidence::Exact` (assert in a constructor); `CoChange::new(...)` ALWAYS sets `confidence = Confidence::Probable`.
- [ ] **Tests:** each shape round-trips serde; `pair_key(x,y) == pair_key(y,x)`; `CoChange::new` is always `Probable` (no constructor path yields `Exact`); a `ChangedBy` built from a `Syntactic` `SymbolChange` carries `Syntactic`. Commit `feat(memory): provenance edge shapes (ChangedBy/SupersededBy/CoChange; canonical pair; probable co-change)`.

---

## Task 1: `ChangedBy` derivation — TDD

**Files:** add to `edges.rs` (or `change_graph.rs`).

- [ ] `pub fn derive_changed_by(change: &ChangeFact) -> Vec<ChangedBy>`: one `ChangedBy{ Target::Symbol(sc.symbol), change.change_id, sc.confidence }` per `SymbolChange`, plus one `ChangedBy{ Target::File(fc.file), change.change_id, Confidence::Exact }` per `FileChange`. Dedup by `(target, change)`.
- [ ] **Tests:** a change touching 2 symbols + 1 file → 3 `ChangedBy` with the right targets; a `Syntactic` symbol attribution → a `Syntactic` `ChangedBy`; file edges are `Exact`. Commit `feat(memory): derive_changed_by (exact target↔change inversion)`.

---

## Task 2: `SupersededBy` derivation (`supersede.rs`) — TDD

- [ ] `pub fn derive_supersession(change: &ChangeFact, prior_of: &dyn Fn(Hash /*symbol*/) -> Option<ChangeId>) -> Vec<SupersededBy>`:
  - For each `SymbolChange sc` whose `kind ∈ {SignatureModified, Removed, Moved, Added}`: if `prior_of(sc.symbol)` is `Some(old)`, emit `SupersededBy{ old_change: old, new_change: change.change_id, target: Symbol(sc.symbol), kind: sc.kind, confidence: Exact }`.
  - `BodyModified` ⇒ **no** `SupersededBy` (contract unchanged) — it only yields a `ChangedBy`.
  - For `Added` with no prior ⇒ no supersession (nothing replaced). For `Moved`/renames also emit a `MovedSource` (from the `FileChange` with `FileOp::Renamed{from}`) so lineage follows identity.
  - `prior_of` is the caller-supplied "latest prior change touching this symbol, reachable via `parents`" lookup (built in Task 4 from the change-log in seq order; for linear history = the most recent earlier change touching the symbol).
- [ ] **Tests:** a `SignatureModified` with a prior change on the symbol → one `SupersededBy{kind:SignatureModified}`; a `BodyModified` → **no** `SupersededBy`; an `Added` symbol with no prior → none; a `Removed` with a prior → `SupersededBy{kind:Removed}`; the prior is the most-recent earlier one when several exist. Commit `feat(memory): derive_supersession (contract-only; BodyModified never supersedes)`.

---

## Task 3: Co-change math + the two backends (`cochange.rs`) — TDD  ← the hard part

- [ ] **Pure math + config:**
```rust
pub const HALFLIFE_SECS: i64 = 90 * 86_400;   // 90 days, tunable (recorded in phase-05 log)
pub const MAX_FANOUT: usize = 100;            // changes touching > this many files contribute ~0 weight
pub const SURFACE_THRESHOLD: f32 = 0.15;      // weight below which a CoChange is not surfaced (phase-04)

pub fn idf_weight(n_files: usize) -> f64 { 1.0 / ((2 + n_files) as f64).log2() }     // n>=1
pub fn churn_balance(churn_a: u32, churn_b: u32) -> f64 {                            // [0,1]
    let (mn, mx) = (churn_a.min(churn_b), churn_a.max(churn_b));
    if mx == 0 { 0.0 } else { mn as f64 / mx as f64 }
}
pub fn decay(at: i64, now: i64, halflife: i64) -> f64 { 0.5_f64.powf((now - at) as f64 / halflife as f64) }
/// Per-change contribution to a pair, BEFORE decay (decay is applied by the backend at the anchor/read).
pub fn pair_contrib(n_files: usize, churn_a: u32, churn_b: u32) -> f64 { idf_weight(n_files) * churn_balance(churn_a, churn_b) }
```
- [ ] **The backend trait:**
```rust
pub struct PairUpdate { pub a: Hash, pub b: Hash, pub at: i64, pub contrib: f64 }   // a<b
pub trait CoChangeBackend {
    fn record(&mut self, u: PairUpdate);                 // one pair from one change
    fn weight(&self, a: Hash, b: Hash, now: i64) -> f32; // decayed to `now`
    fn support(&self, a: Hash, b: Hash) -> u32;
    fn last_seen(&self, a: Hash, b: Hash) -> i64;
    fn pairs(&self) -> Vec<(Hash, Hash)>;
}
```
- [ ] **`EventLog` backend (the reference — obviously order-independent):** store `Vec<(at, contrib)>` per pair. `weight(a,b,now) = Σ contrib_i * decay(at_i, now, HALFLIFE)`. `support` = count. `last_seen` = max at. This is the differential oracle.
- [ ] **`StoredDecayed` backend (O(1) update, must MATCH EventLog):** per pair store `{ weight_at_anchor: f64, anchor: i64, support: u32, last_seen: i64 }`. On `record(u)`:
```
if pair absent: insert { weight_at_anchor: u.contrib, anchor: u.at, support: 1, last_seen: u.at }; return
if u.at >= e.anchor:  e.weight_at_anchor = e.weight_at_anchor * decay(e.anchor, u.at, H) + u.contrib;  e.anchor = u.at
else:                 e.weight_at_anchor += u.contrib * decay(u.at, e.anchor, H)     // decay the new term UP to the anchor; anchor unchanged
e.support += 1;  e.last_seen = max(e.last_seen, u.at)
```
`weight(a,b,now) = (e.weight_at_anchor * decay(e.anchor, now, H)) as f32`. **Invariant:** `anchor == max(at_i)` and `weight_at_anchor == Σ contrib_i * decay(at_i, anchor, H)` — independent of `record` order (this is THE property; prove it).
- [ ] **The incremental update (both backends, single-writer):** `pub fn ingest_change<B: CoChangeBackend>(backend: &mut B, files: &[(Hash, u32)] /* (file_id, churn) */, at: i64)`: `let n = files.len(); if n < 2 { return }`. If `n > MAX_FANOUT`: for each pair bump `support`/`last_seen` only (contrib = 0). Else: for each unordered pair `{(a,ca),(b,cb)}`: `let (lo,hi)=pair_key(a,b); backend.record(PairUpdate{ a:lo, b:hi, at, contrib: pair_contrib(n, ca, cb) })`.
- [ ] **Property tests (proptest where natural):**
  - **Backends agree (differential):** for a random list of `PairUpdate`s applied to both backends, `weight(now)` matches within `1e-4` for any `now` ≥ all `at` (and for `now` between/after). THE key test.
  - **Order independence:** shuffle the update list → `StoredDecayed.weight(now)` identical (within float tol) regardless of order. (Proves the anchor math.)
  - **Pollution bound:** ingest one 200-file mega-change and one focused 2-file change (disjoint file sets, same `at`); assert the 2-file pair's weight ≫ any mega-commit pair's weight (e.g. ≥ 3×), and each mega pair ≤ a small ε.
  - **Decay monotonicity:** with no new evidence, `weight(now+Δ) < weight(now)` for Δ>0, and `weight(now+H) ≈ weight(now)/2` within tol.
  - **Confidence:** any `CoChange` materialized from a backend (Task 4) is `Probable`.
  Commit `feat(memory): co-change TF-IDF+decay, order-independent stored-decayed + event-log backends (differentially tested)`.

---

## Task 4: Build + persist the change graph (`change_graph.rs`) — TDD

- [ ] `pub struct ChangeGraph { pub changed_by: Vec<ChangedBy>, pub superseded_by: Vec<SupersededBy>, pub cochange: <backend> }` + per-target indexes (`HashMap<Hash, Vec<usize>>` into `changed_by`/`superseded_by`) so phase-03 is O(degree).
- [ ] `pub fn build_change_graph(facts: &[ChangeFact], backend_kind: BackendKind) -> ChangeGraph`: iterate facts **in seq order**; maintain a running `HashMap<Hash /*symbol*/, ChangeId>` of "latest prior change per symbol" to feed `derive_supersession`'s `prior_of` (update it AFTER deriving for each fact); accumulate `derive_changed_by`; `ingest_change` the file-set into the backend with `at = fact.at`. (Loading the facts from the store: `read_change_log` + `load_change`, from phase-01.)
- [ ] **Persistence:** `pub fn persist_change_graph(store_root, &ChangeGraph)` / `load_change_graph(store_root)` — serialize the `changed_by`/`superseded_by` vecs + the backend's raw state to `<store>/change_graph.bin` (postcard) atomically (tmp+rename, mirror `store_log`). (Edges are derived/idempotent, so a full rewrite-on-rebuild is fine for v3.)
- [ ] **Tests:** build a graph from 3 hand-built `ChangeFact`s (a symbol gets BodyModified then SignatureModified across commits) → exactly one `SupersededBy` (on the signature change, old=the body-change's id) + the right `ChangedBy` count; persist→load round-trips; rebuild is deterministic. Commit `feat(memory): build_change_graph (seq-ordered derivation + indexes) + persist/load`.

---

## Task 5: CLI + the real-history differential + whole-crate check — TDD

**Files:** modify `crates/codedb/src/main.rs`; create `tests/change_graph_differential.rs`.

- [ ] **CLI:** `codedb build-change-graph { store, --now <unix_secs> }` — `read_change_log` → `load_change` all facts → `build_change_graph` → `persist` → print stats (n changed_by, n superseded_by, n co-change pairs, top-5 pairs by `weight(now)`).
- [ ] **Differential test (real-ish history):** build a temp git repo whose history includes a commit touching BOTH `src/store/record.rs` and `src/query/sql_keys.rs` together TWICE (the schema case) with NO call/ref edge between them, plus unrelated commits; `ingest-commits` (phase-01) then `build_change_graph`; assert the `(record.rs, sql_keys.rs)` file pair has `weight > 0`, `support >= 2`, and ranks above an incidental pair that co-occurred once in a large commit. Assert top-N pairs are identical across two builds (determinism).
- [ ] **Pollution/confidence guards:** assert no emitted `CoChange` is `Exact`; assert a 200-file commit in the history does not push any of its pairs above the schema pair.
- [ ] Whole-crate gate: `cargo test --all` + clippy `-D warnings` + fmt clean. Commit `feat(memory): build-change-graph CLI + schema-case co-change differential (positive weight, support>=2, outranks mega-commit)`.

---

## Phase 02 Definition of Done
- [ ] `ChangedBy` (exact) + `SupersededBy` (exact, contract-only; BodyModified never supersedes) derived + indexed O(degree).
- [ ] `CoChange` with TF-IDF-for-edits size-weighting + exponential decay; always `Probable`; MAX_FANOUT-bounded.
- [ ] Stored-decayed and event-log backends **agree differentially**; update is **order-independent** (anchored to `c.at`).
- [ ] Pollution-bound + decay-monotonicity property tests green.
- [ ] Schema-case pair surfaces with positive weight + `support ≥ 2` on real history; outranks a mega-commit pair.
- [ ] No path emits co-change as authority/exact. `cargo test --all` + clippy + fmt clean; ≥90% coverage.

## Carried-forward notes
- The order-independent anchor math (Task 3 `StoredDecayed`) is the subtle correctness core — the differential vs `EventLog` + the shuffle test are its proof. An adversarial reviewer should attack it with extreme `at` gaps (float underflow) and out-of-order ingestion.
- `SupersededBy` forms the partial order phase-03 `lineage` walks; `prior_of` must respect `parents` reachability (linear history here; merges are a documented v3 limitation).
- Co-change stays advisory: phase-04's injector MUST branch on `confidence == Probable` and present support/weight, never auto-apply.
