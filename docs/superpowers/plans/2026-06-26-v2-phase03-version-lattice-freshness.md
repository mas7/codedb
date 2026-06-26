# CodeDB v2 — Phase 03: Version-Lattice Freshness (the exact-branch core) — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Checkbox steps, TDD. New crate `codedb-freshness`. Git: `git -C /path/to/codedb` + ABSOLUTE paths in `git add`; inline `-m`. AGENTS.md per new crate if the hook requires. Lints: `#![forbid(unsafe_code)]`, no production `.unwrap()`, doc pub items, clippy `-D warnings`, fmt. Use `proptest` (workspace dev-dep) for the lattice-law properties.

**Goal:** Make freshness an **exact, decidable predicate**: model each fact's inputs as a **version vector**, form a **join-semilattice** over version vectors, and define freshness as **dominance** in that lattice — returning one of **six named states** (`Current`/`Stale`/`Orphaned`/`Conflicted`/`Unknown`/`AheadOfView`). Only `Current` is fresh; everything else is fail-closed not-fresh. This is v2's central falsifiable claim (Phase 05 proves zero false-negatives); the math here is the authority — no approximation/ranking participates.

**Architecture:** New crate `codedb-freshness` depending on `codedb-view` (`EffectiveView`/`FileVersion`/`RepoPath`), `codedb-overlay` (`ShadowFact` for the supersession lineage; the fact types), `codedb-store` (`Hash`), serde. Pure data + pure functions. `freshness(fact_vector, view_vector, &Lineage) -> Freshness`. The `Lineage` is a memoized reachability index built from Phase-02 `SupersededBy`/`MovedSource` chains.

**Spec (authoritative — READ it):** `~/Herd/lini/.../v2-freshness-lattice/phase-03-version-lattice-freshness.md` + `phase-01`/`phase-02`. **Record the citations in module docs:** Denning, *A Lattice Model of Secure Information Flow*, CACM 1976; Lamport, *Time, Clocks…*, CACM 1978; Mattern, *Virtual Time and Global States*, 1988; Fidge, *Timestamps in Message-Passing Systems*, 1988.

**Scope guard (DEFERRED):** enumerating stale facts over a scope + the write barrier (Phase 04), latency (Phase 05), multi-writer vector clocks (v6+). Phase 03 = the vector, the lattice, the classifier, the lineage index.

## File structure
```
~/Herd/codedb/crates/codedb-freshness/{Cargo.toml, AGENTS.md, LIMITATIONS.md, src/{lib.rs, vector.rs, lattice.rs, lineage.rs, classify.rs, view_vector.rs}, tests/properties.rs}
~/Herd/codedb/Cargo.toml   # + member
```

---

## Task 0: Scaffold + `VersionVector` + lattice ops (`vector.rs`, `lattice.rs`) — TDD
- [ ] Add member; deps `codedb-view`, `codedb-overlay`, `codedb-store`, serde, serde_json; dev tempfile + proptest. `lib.rs` (`#![forbid(unsafe_code)]` + clippy deny + module decls + the citation note in `//!` docs). AGENTS.md if needed.
- [ ] `vector.rs`: `pub enum InputId { File(RepoPath), Extractor, Resolver, UpstreamFact(Hash) }` (Ord, serde). `pub enum VersionCoord { Content(Hash), Tool{ semver: String, commit: String } }` (Eq, serde). `pub struct VersionVector { pub entries: BTreeMap<InputId, VersionCoord> }` (canonical sorted; serde; `Clone`/`Eq`). Helpers: `empty()` (= ⊥), `with(id, coord)`, `coord(&id)`.
- [ ] `lattice.rs`: the join-semilattice over `VersionVector` PARAMETERIZED by a coordinate order (a `&Lineage` decides `coord_x ≤ coord_y`). `pub fn leq(a: &VersionVector, b: &VersionVector, lin: &Lineage) -> bool` (b dominates a iff for every id in `a`, `b` has the same-or-later coord per `lin`); `pub fn join(a, b, lin) -> Result<VersionVector, Conflict>` (per-id take the later coord; **incomparable same-id ⇒ `Err(Conflict)`** — never silently resolve); `bottom() = empty`.
- [ ] **Property tests (proptest)** with a TRIVIAL lineage (equality-only order, so the laws are pure): `join` idempotent/commutative/associative; `leq` reflexive, transitive, antisymmetric-up-to-coord-equality; `bottom ≤ x` for all `x`. Commit `chore+feat(freshness): scaffold + VersionVector + join-semilattice (lattice-law proptests)`.

## Task 1: Lineage reachability (`lineage.rs`) — TDD
- [ ] `pub struct Lineage { succ: BTreeMap<VersionCoord, BTreeSet<VersionCoord>>, /* memo */ }`. `pub fn from_shadows(shadows: &[ShadowFact]) -> Lineage`: build `coord_old → coord_new` edges from `SupersededBy{old,new}`/`MovedSource{old,new}` (map the fact `Hash`es to `VersionCoord::Content`). Also `pub fn add_tool_chain(&mut self, kind, versions: &[(semver,commit)])` for the linear extractor/resolver history.
- [ ] `pub fn compare(&self, x: &VersionCoord, y: &VersionCoord) -> Cmp` where `pub enum Cmp { Equal, XBeforeY /*y later*/, YBeforeX /*x later*/, Incomparable, NotComparable }`: `Equal` if `x==y`; `XBeforeY` if `y` reachable from `x` via supersession (memoized transitive closure / BFS over `succ`); `YBeforeX` if `x` reachable from `y`; `Incomparable` if both unreachable but both are known coords of the same `InputId` lineage (a fork); `NotComparable` if a coord is absent from the lineage entirely (tool gap / codegen — can't order). Memoize reachability.
- [ ] Tests: a 3-link chain `h0→h1→h2` → `compare(h0,h2)==XBeforeY`, `compare(h2,h0)==YBeforeX`, `compare(h1,h1)==Equal`; a fork `h0→h1`, `h0→h2` → `compare(h1,h2)==Incomparable`; an unknown coord → `NotComparable`. Commit `feat(freshness): lineage reachability index + coordinate compare (supersession order)`.

## Task 2: The six-state classifier (`classify.rs`) — TDD
- [ ] `pub enum Freshness { Current, Stale, Orphaned, Conflicted, Unknown, AheadOfView }` (Eq, serde, Display). `pub fn freshness(fact_v: &VersionVector, view_v: &ViewVector, lin: &Lineage) -> Freshness` per the spec algorithm: iterate `fact_v.entries`; for each `(id, coord)`: if the view has no coord for `id` AND the view tombstones that file ⇒ `Orphaned`; else if the view has no coord ⇒ `Unknown`; else `match lin.compare(coord, view_coord)`: `Equal`→continue; `XBeforeY` (view newer)→remember stale; `YBeforeX` (fact newer than view)→`AheadOfView` (return immediately); `Incomparable`→`Conflicted` (return); `NotComparable`→`Unknown` (return). After the loop: `Stale` if any-stale else `Current`. (`ViewVector` carries the view's coords + a tombstone set — define it here or in Task 3; for now a thin struct `ViewVector{ coords: BTreeMap<InputId,VersionCoord>, tombstoned: BTreeSet<InputId> }`.)
- [ ] **Fail-closed default:** any path not provably `Current` resolves to a not-fresh state; the catch-all is `Unknown`. No "assume fresh".
- [ ] Unit tests — one minimal case per state: `Current` (equal vectors), `Stale` (view one supersession ahead), `Orphaned` (fact's file tombstoned in view), `Conflicted` (forked lineage), `Unknown` (view missing a tool coord / codegen input), `AheadOfView` (fact coord newer than view's — overlay fact under a durable-only view). Commit `feat(freshness): six-state freshness classifier (fail-closed)`.

## Task 3: View vector + dominance/differential properties (`view_vector.rs` + `tests/`) — TDD
- [ ] `pub fn view_vector_for(view: &EffectiveView, inputs: &[InputId], extractor: VersionCoord, resolver: VersionCoord) -> ViewVector`: for each `InputId::File(p)` in `inputs`, the coord = `Content(view.resolved[p].content_hash)` if Present, else mark `p` tombstoned (Tombstone in view); for `Extractor`/`Resolver`, the currently-running tool coords. A `fact_vector_of(file_version: &FileVersion, upstreams, extractor, resolver) -> VersionVector` helper to build a fact's vector from the `FileVersion` it was parsed from.
- [ ] **Property (dominance ⇔ derived-from-older):** build a fact from bytes `B0` and a view presenting `Bn` reachable from `B0` via a supersession chain of length `n` (construct the `Lineage` from synthetic `SupersededBy` shadows): `n==0 ⇒ Current`; `n≥1 ⇒ Stale`. Zero misclassification (proptest over chain lengths).
- [ ] **Differential (the zero-false-negative property — reuse Phase 02):** drive Phase 02's `incremental_eq_full`-style edit; for every fact the full rebuild REPLACES (i.e. is shadowed by the post-edit overlay), assert `freshness(fact_v, post_edit_view_v, lineage) != Current` (it must be `Stale`/`Orphaned`/`Conflicted`). **No genuinely-stale fact is ever `Current`.**
- [ ] **Fail-closed audit (proptest):** fuzz vectors with deliberately un-versionable / unknown-lineage entries; assert the classifier NEVER returns `Current` for them. Commit `feat(freshness): view-vector derivation + dominance/differential/fail-closed properties`.

## Task 4: whole-crate check + docs
- [ ] `cargo test --all` + clippy `-D warnings` + fmt clean. `LIMITATIONS.md`: lineage gaps → `Unknown`/`Conflicted` (over-block, acceptable for the gate; over-blocking is a usability risk measured in Phase 05's false-POSITIVE rate, not a correctness one); tool upgrades must be recorded as supersession events else all facts flip `Stale`; `AheadOfView` is a view-construction error, surfaced loudly. Confirm the Denning/Lamport/Mattern/Fidge citations are in the module docs. Commit `docs(freshness): phase-03 limitations + lattice citations`.

---

## Phase 03 Definition of Done
- [ ] `VersionVector` lattice ops; lattice-law proptests green.
- [ ] `freshness` returns the correct one of six states for every unit case.
- [ ] Dominance ⇔ stale-ness property green (zero misclassification).
- [ ] Differential: no genuinely-stale fact is ever `Current` (zero false negatives).
- [ ] Fail-closed: un-versionable inputs never classify as `Current`.
- [ ] Denning + vector-clock citations in module docs.
- [ ] `just check`-equivalent clean.

## Carried-forward notes
- The `Lineage` here is consumed by Phase 04 (the barrier enumerates stale facts over a scope using `freshness`).
- `compare`'s transitive-closure cost is bounded by chain length, not repo size — flagged for Phase 05.
- Phase 02 should eventually record the `VersionVector` ON each fact at extraction time; here we build it from the `FileVersion` + tool coords (sufficient for the classifier + tests).
