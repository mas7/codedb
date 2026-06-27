# CodeDB v3 — Phase 03: Lineage & history queries — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Checkbox steps, TDD. Extends `codedb-memory` (no new crate). Git: `git -C /path/to/codedb` + ABSOLUTE paths in `git add`; inline `-m`. The lini create-first hook blocks Bash commands containing a relative `crates/<X>/` token — edit via Write/Edit, absolute paths in `git add`, cargo with `-p` flags only. Lints: `#![forbid(unsafe_code)]`, no production `.unwrap()`, doc all pub items, clippy `-D warnings`, fmt. NO wall-clock: `now` (for co-change decay) is always a passed-in `i64`.

**Goal:** Expose the phase-02 provenance graph as code-native queries (never SQL): `lineage`, `changed_by`, `co_changed_with`, `untraced_changes`, and the decision query `reason_still_applies?` that flips a recorded reason to `Stale` once the code it was about is superseded — so memory never serves outdated reasons as current truth. These are the substrate phase-04 injects into `context_for_task`.

**Architecture:** A read substrate `MemoryView { graph: ChangeGraph, facts: BTreeMap<ChangeId, ChangeFact>, by_seq: Vec<ChangeId> }` loaded once from the store (phase-01 change-log + phase-02 `change_graph.bin`). Five query functions + `freshness_bridge.rs`. `reason_still_applies?` decides via the **SupersededBy partial order** — phase-02's stated change-analogue of the v2 version lattice (exact over single-writer seq order; fail-closed to `Unknown` when a target is absent or merge-ambiguous). A full v2 `EffectiveView`/version-vector integration is a v6+ (live-IDE) concern; v3 decides over recorded history, which is what the gate (case B: perf-cap flips Stale on supersession) needs.

**Spec (authoritative — READ it):** `~/Herd/lini/docs/superpowers/specs/2026-06-24-codedb-standalone/v3-why-memory/phase-03-lineage-and-history-queries.md` + phases 01/02 + the v2 phase-03/04 freshness specs for the domination semantics.

**Scope guard (DEFERRED):** injecting results into the context budget → phase-04; ranking/blending co-change with structural neighbors → phase-04; semantic re-ranking → v4. Merge-commit DAG fan-out: lineage walks the first-parent meaning chain (single-writer linear history is the norm); `--all-parents` is out of scope (documented).

## File structure
```
~/Herd/codedb/crates/codedb-memory/src/{view.rs, freshness_bridge.rs}                         # new
~/Herd/codedb/crates/codedb-memory/src/queries/{mod.rs, lineage.rs, changed_by.rs, co_changed_with.rs, untraced.rs, registry.rs}   # new
~/Herd/codedb/crates/codedb-memory/src/lib.rs                                                  # + module decls
~/Herd/codedb/crates/codedb-memory/tests/queries.rs                                            # new
~/Herd/codedb/crates/codedb/src/main.rs                                                         # + 5 query subcommands
```

---

## Task 0: The read substrate (`view.rs`) — TDD

- [ ] `pub struct MemoryView { pub graph: ChangeGraph, pub facts: BTreeMap<ChangeId, ChangeFact>, pub by_seq: Vec<ChangeId> /* ascending seq */ }`.
- [ ] `pub fn load_memory_view(os: &ObjectStore, store_root: &Path) -> Result<MemoryView, MemoryError>`: `read_change_log` → `load_change` each → build `facts` map + `by_seq` (sorted by `fact.seq`); `load_change_graph(store_root)` for `graph`. Helpers: `fact(&self, id) -> Option<&ChangeFact>`, `seq_of(&self, id) -> Option<u64>`, `Target` accessors.
- [ ] Tests: load over a small persisted store round-trips; `by_seq` is ascending; `fact`/`seq_of` resolve. Commit `feat(memory): MemoryView read substrate (change-log + change-graph)`.

## Task 1: `reason_still_applies?` (`freshness_bridge.rs`) — TDD — the decision query

- [ ] `pub enum ReasonFreshness { Applies, Stale, Unknown, NoReason }` (serde, Display).
- [ ] Helpers:
  - `pub fn latest_supersession_seq(view: &MemoryView, target: &Target) -> Option<u64>`: the max `seq` among changes that are the `new_change` of a `SupersededBy{target}` (the newest contract change on `target`). `None` if target never superseded.
  - `fn resolve_constraint_targets(reason: &Reason) -> Vec<Target>`: from each `Constraint::CouplesWith{ other }` → the `FileOrSymbol` as a `Target`; `Constraint::Invariant{ guard_test: Some(t) }` → `Target::Symbol(t)`. `Convention`/unresolvable → none.
- [ ] `pub fn reason_still_applies(view: &MemoryView, owner: &ChangeFact) -> ReasonFreshness`:
  - `owner.reason` is `None` → `NoReason`.
  - `targets = owner.symbols (as Target::Symbol) ∪ resolve_constraint_targets(reason)`. If `targets` is empty (reason names nothing resolvable and the change touched no symbol) → inherit via the change's files: if any file later superseded → Stale, else Applies; if none determinable → `Unknown` (fail-closed).
  - For each `t`: if `t` has NO `ChangedBy`/presence in the graph → `Unknown` (fail-closed, can't decide). Else if `latest_supersession_seq(view, t) > owner.seq` → `Stale` (code moved past what the reason knew). Else continue.
  - After the loop → `Applies`.
- [ ] **Tests:** `None` reason → `NoReason`; a reason whose target is never superseded → `Applies`; a target superseded by a later change (seq > owner.seq) → `Stale`; a target absent from the graph → `Unknown`. **Property:** `reason_still_applies` NEVER returns `Applies` when some target has `latest_supersession_seq > owner.seq`. Commit `feat(memory): reason_still_applies? via supersession order (fail-closed; Stale on later supersession)`.

## Task 2: `lineage` (`queries/lineage.rs`) — TDD — the headline compounding query

- [ ] `pub struct LineageEntry { pub change: ChangeId, pub at: i64, pub commit: Option<String>, pub kind: SymbolChangeKind, pub reason: Option<Reason>, pub freshness: ReasonFreshness, pub provenance: Provenance }` (serde).
- [ ] `pub fn lineage(view: &MemoryView, target: &Target) -> Vec<LineageEntry>`: collect all `SupersededBy{target}` edges; order their `new_change`s by `seq` DESC (newest meaning first); for each, build a `LineageEntry` from the owner `ChangeFact` (`kind` = the edge's `kind`, `reason`/`provenance` from the fact, `freshness = reason_still_applies(view, fact)`). Follow `MovedSource` so a renamed target's pre-rename history is included (map old→new path/target and continue the walk). Returns newest→oldest.
- [ ] **Tests:** a hand-built chain (Body@0, Sig@1 with reason, Sig@2 with reason on one symbol) → `lineage` returns the two signature changes newest→oldest with their reasons + freshness; a `BodyModified`-only history → **empty** lineage (no supersession) but `changed_by` (Task 3) non-empty; identity-across-rename: a `Moved`/`MovedSource` link → lineage spans the rename. Commit `feat(memory): lineage (supersession walk, newest→oldest, reason+freshness, follows renames)`.

## Task 3: `changed_by` + `co_changed_with` + `untraced_changes` (`queries/`) — TDD

- [ ] `pub struct ChangeRef { pub change: ChangeId, pub at: i64, pub commit: Option<String>, pub seq: u64, pub provenance: Provenance }`.
- [ ] `changed_by.rs`: `pub fn changed_by(view: &MemoryView, target: &Target) -> Vec<ChangeRef>` — all `ChangedBy{target}` (the phase-02 O(degree) index), ordered by `seq` DESC. Includes `BodyModified` (everything that touched it).
- [ ] `co_changed_with.rs`: `pub struct CoChangeHit { pub other: Hash, pub weight: f32, pub support: u32, pub last_seen: i64, pub confidence: Confidence /* always Probable */ }`. `pub fn co_changed_with(view: &MemoryView, file: Hash, k: usize, now: i64) -> Vec<CoChangeHit>` — the file's co-change neighbors, decayed `weight(now)`, top-k DESC, ties broken by `other` Hash for determinism. Filter `weight == 0`. Every hit `confidence == Probable`.
- [ ] `untraced.rs`: `pub enum Scope { File(Hash), Symbol(Hash), All }`. `pub fn untraced_changes(view: &MemoryView, scope: &Scope) -> Vec<ChangeRef>` — change-facts with `provenance == Observed && reason.is_none()` whose touched files/symbols fall in `scope` (`All` = every observed change). `pub fn trace_rate(view) -> f64` = traced / (traced + untraced).
- [ ] **Tests:** `changed_by` returns all touchers incl. body edits, seq-desc; `co_changed_with` top-k is decayed + Probable + deterministic + excludes zero-weight; `untraced_changes` returns exactly the observed-path changes in scope; `trace_rate` correct on a mixed history. Commit `feat(memory): changed_by + co_changed_with (advisory, probable) + untraced_changes + trace_rate`.

## Task 4: Query registry + CLI + differential + whole-crate check — TDD

- [ ] `queries/registry.rs`: `pub struct QueryDef { pub name: &'static str, pub help: &'static str }`. `pub fn registry() -> &'static [QueryDef]` listing exactly `lineage`, `changed_by`, `co_changed_with`, `untraced_changes`, `reason_applies`. No SQL surface exists (assert in a test that there is no raw-query export). This satisfies the "no-SQL / code-native" invariant.
- [ ] **CLI** (`main.rs`): `codedb lineage { store, --target <symbol_name|file_path> }`, `codedb changed-by { store, --target }`, `codedb co-changed { store, --file, -k N, --now <secs> }`, `codedb untraced { store, [--file|--symbol] }`, `codedb reason-applies { store, --change <change_id_hex> }`. Each loads `MemoryView`, resolves the target (name→Hash via the durable v1 `Indexes` where needed; or accept a hex id), runs the query, prints JSON.
- [ ] **Differential test (`tests/queries.rs`):** build a temp git repo, `ingest_observed_change` the history, `build_change_graph`; assert `changed_by(file)` commit set == `git log --follow --format=%H -- <file>` set (modulo the initial commit / merge handling — document the modulo). **Untraced honesty:** after all-observed ingest + one `record_change_rich`, `untraced_changes(All)` returns exactly the observed ones and `trace_rate` matches. **Freshness:** a reason on a symbol later superseded → `lineage` shows that entry `freshness == Stale`; an un-superseded reason → `Applies`.
- [ ] Whole-crate gate: `cargo test --all` + clippy `-D warnings` + fmt clean. Commit `feat(memory): query registry + lineage/changed-by/co-changed/untraced/reason-applies CLI + git-log differential`.

---

## Phase 03 Definition of Done
- [ ] `lineage`, `changed_by`, `co_changed_with`, `untraced_changes` implemented + registered; lineage follows renames + carries reason & freshness.
- [ ] `reason_still_applies?` decides via the supersession order; fail-closed to `Unknown`; never `Applies` when a target was superseded after the reason.
- [ ] `co_changed_with` is typed `Probable`, decayed, deterministic.
- [ ] Differential parity with `git log --follow`; untraced-honesty + trace-rate green.
- [ ] No raw SQL surface; all access via the registry. `cargo test --all` + clippy + fmt clean; ≥90% coverage.

## Carried-forward notes
- `reason_still_applies?` is the bridge that stops memory becoming a liability — the gate's case B depends on it flipping `Stale` exactly when `line_end` is superseded. The adversarial reviewer should attack: does it return `Applies` for a target superseded after the reason (must not)? Is the constraint-target resolution honest (free-text invariants inherit change freshness, not silently Applies)? Is the git-log differential a genuine independent oracle (real `git log --follow`, not re-derived from the change-graph)?
- `co_changed_with` stays advisory; phase-04's injector must branch on `Probable` and present support/weight, never auto-apply.
- Lineage's first-parent assumption is a documented limitation; merge-DAG fan-out is deferred.
