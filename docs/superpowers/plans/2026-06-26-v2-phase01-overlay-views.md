# CodeDB v2 — Phase 01: Overlay Views (EffectiveView layering) — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Checkbox steps, TDD per task. New crate `codedb-view` (no tree-sitter — builds fast). Git: `git -C /path/to/codedb` + ABSOLUTE paths in `git add` (a lini hook false-blocks relative `crates/` tokens); inline `-m`. Create `crates/codedb-view/AGENTS.md` if the create-first hook requires it. Lints: `#![forbid(unsafe_code)]`, no production `.unwrap()`, doc all pub items, clippy `-D warnings`, fmt.

**Goal:** Deliver the **EffectiveView** substrate that defines "what is *current*" when three sources disagree about a file — a durable snapshot, a dirty worktree, and an unsaved editor buffer — by layering them (Editor > Worktree > Durable, highest-present-wins incl. tombstones), giving each resolved view a deterministic content-derived **ViewStamp**, enforcing the **no-silent-view-mixing** invariant via a **ViewGuard**, and stamping a **ResultViewHeader** into query/context results. This is the foundation Phase 03 (freshness lattice) and Phase 04 (write barrier) stand on.

**Architecture:** New GPU-free crate `codedb-view` depending only on `codedb-store` (for `Hash` = Blake3 and the snapshot-root `Hash` as `SnapshotId`). Pure data structures + pure functions — no I/O, no tree-sitter. `codedb-query` and `codedb-context` gain an **optional** `&EffectiveView` input; when supplied they attach a `ResultViewHeader` (so pure-v1 callers are byte-unchanged — "v2 active" = a view was passed).

**Spec (authoritative — READ it):** `~/Herd/lini/docs/superpowers/specs/2026-06-24-codedb-standalone/v2-freshness-lattice/phase-01-overlay-views.md` + `v2-overview.md` + `00-foundations.md`.

**Scope guard (DEFERRED — do NOT build):** re-extraction of overlay bytes into facts (Phase 02), dominance/freshness math (Phase 03), the stale-query + write barrier (Phase 04), real IDE/fs drivers, persisted-across-restart overlays. Phase 01 is **layering + stamping + the mixing guard + the result header**, with **in-memory** overlay impls for the (future) harness.

## File structure
```
~/Herd/codedb/crates/codedb-view/{Cargo.toml, AGENTS.md, src/{lib.rs, version.rs, layer.rs, effective.rs, stamp.rs, guard.rs, header.rs}, tests/properties.rs}
~/Herd/codedb/crates/codedb-query/...   # + optional EffectiveView → ResultViewHeader on QueryResult
~/Herd/codedb/crates/codedb-context/... # + optional EffectiveView → ResultViewHeader on ContextPacket
~/Herd/codedb/Cargo.toml                 # + codedb-view member
```

---

## Task 0: Scaffold `codedb-view`
- [ ] Add workspace member. `Cargo.toml`: deps `codedb-store = { path = "../codedb-store" }`, `serde.workspace=true`, `serde_json.workspace=true`; dev `tempfile.workspace=true`; `[lints] workspace = true`. `lib.rs`: `#![forbid(unsafe_code)]` + `#![cfg_attr(not(test), deny(clippy::unwrap_used))]` + `pub mod version; pub mod layer; pub mod effective; pub mod stamp; pub mod guard; pub mod header;` (stub each with a `//!` line). `cargo build -p codedb-view` green. Commit `chore(view): scaffold codedb-view crate`.

## Task 1: Versions + layers + ingestion (`version.rs`, `layer.rs`) — TDD
- [ ] `version.rs`: `RepoPath(String)` (repo-relative; constructor normalizes separators to `/`, strips leading `./`); `LayerKind { Durable = 0, Worktree = 1, Editor = 2 }` (`#[repr(u8)]`, derive `Ord` so numeric = priority); `FileState { Present, Tombstone }`; `FileVersion { path: RepoPath, content_hash: Hash, layer: LayerKind, layer_seq: u64, state: FileState }`. All `serde` + `Clone`+`Eq`. A `Hash::ZERO`-style sentinel for tombstones (use a documented all-zero `Hash` constant — add `pub const EMPTY: Hash` helper here if store lacks one).
- [ ] `layer.rs`: `pub trait OverlaySource { fn put(&mut self, path: RepoPath, bytes: Option<&[u8]>); fn get(&self, path: &RepoPath) -> Option<&FileVersion>; fn paths(&self) -> impl Iterator<Item = &RepoPath>; }` — `put(Some(bytes))` stores a `Present` `FileVersion` with `content_hash = blake3(bytes)` and a per-path bumped `layer_seq`; `put(None)` stores a `Tombstone` (sentinel hash, bumped seq). In-memory impls `DurableSnapshot{ base: SnapshotId, map }`, `WorktreeOverlay`, `EditorOverlay`, each a `BTreeMap<RepoPath, FileVersion>` tagged with its `LayerKind`. (Durable is normally read-only/seeded; give it a `from_files(SnapshotId, iter)` constructor.)
- [ ] Tests: `put` then `get` round-trips; `put(Some)` after `put(None)` bumps `layer_seq` and flips state; same bytes → same `content_hash`; tombstone has the sentinel hash + `Tombstone` state. Commit `feat(view): FileVersion + layer types + OverlaySource ingestion`.

## Task 2: EffectiveView + resolve (`effective.rs`) — TDD
- [ ] `EffectiveView { resolved: BTreeMap<RepoPath, FileVersion>, base_snapshot: SnapshotId, stamp: ViewStamp }` (drop `captured_at` — advisory only, omit in v1). `pub fn resolve(durable: &DurableSnapshot, worktree: &WorktreeOverlay, editor: &EditorOverlay) -> EffectiveView`: for every path present in ANY layer, pick the entry from the **highest `LayerKind`** that has one (Editor > Worktree > Durable), **including tombstones** (a higher tombstone shadows lower layers — the resolved entry is that tombstone). Never blend layers. `base_snapshot = durable.base`. Compute `stamp` via Task 3's whole-view stamp. Total function over the union of paths.
- [ ] Tests (unit): editor beats worktree beats durable for the same path; an editor tombstone shadows a worktree-present file (resolved = Tombstone); empty worktree+editor ⇒ `resolved` equals the durable map exactly; a path only in worktree appears with its worktree version. Commit `feat(view): EffectiveView::resolve (priority + tombstone shadowing)`.

## Task 3: ViewStamp (`stamp.rs`) — TDD
- [ ] `pub struct ViewStamp(Hash)` (serde, Eq). `ViewStamp::of(view: &EffectiveView) -> ViewStamp`: hash, over paths **sorted**, the tuple `(path.as_str(), content_hash, state, layer)` for every resolved entry (use `codedb_store::Hash`/blake3 of a canonical byte serialization). `ViewStamp::for_scope(view: &EffectiveView, paths: &[RepoPath]) -> ViewStamp`: same, but only over the resolved entries whose path is in `paths` (sorted; ignore paths not in the view). Deterministic: identical resolved content → identical stamp regardless of insertion order. (Take `paths: &[RepoPath]`, NOT query's `Scope` — keep `codedb-view` independent of `codedb-query`.)
- [ ] Tests (unit + property): same final bytes inserted in different orders across layers → identical `ViewStamp::of`; `for_scope` over a subset depends only on that subset (changing an out-of-scope file doesn't change the scoped stamp); changing one in-scope byte changes it. Commit `feat(view): deterministic ViewStamp + for_scope`.

## Task 4: ViewGuard + ViewMixError (`guard.rs`) — TDD
- [ ] `pub enum ViewMixError { WrongVersion { path: RepoPath, expected: Hash, got: Hash }, OutOfView { path: RepoPath } }` (Display + std::error::Error). `pub struct ViewGuard { declared: EffectiveView, seen: BTreeMap<RepoPath, Hash> }`; `ViewGuard::new(view)`; `pub fn admit(&mut self, fv: &FileVersion) -> Result<(), ViewMixError>`: look up `declared.resolved[fv.path]` → if absent → `OutOfView`; if present with a **different** `content_hash` → `WrongVersion`; else record in `seen` and `Ok(())`. (Admitting the same path+hash twice is fine.) `pub fn consumed(&self) -> &BTreeMap<RepoPath, Hash>`.
- [ ] Tests (unit + property): admitting facts all consistent with the view never errors; admitting two **different** content-hashes for the **same** path errors `WrongVersion`; a path absent from the view errors `OutOfView`; **property: `admit` errors iff two distinct hashes for one path are admitted — ZERO false negatives** (the spec's hard requirement). Commit `feat(view): ViewGuard + ViewMixError (no-silent-view-mixing, fail-closed)`.

## Task 5: ResultViewHeader + envelope integration (`header.rs` + query/context) — TDD
- [ ] `header.rs`: `pub struct ResultViewHeader { base_snapshot: SnapshotId, scoped_stamp: ViewStamp, layers_in_play: Vec<LayerKind>, inputs: Vec<(RepoPath, Hash, LayerKind)> }` (serde). `pub fn header_for(view: &EffectiveView, touched: &[RepoPath]) -> ResultViewHeader`: scoped_stamp = `ViewStamp::for_scope`; `inputs` = the resolved `(path, content_hash, layer)` for each touched path (sorted); `layers_in_play` = distinct layers among them.
- [ ] **Integration (additive, backward-compatible):** add an **optional** `view: Option<&EffectiveView>` path to the query + context result builders. When `Some`, attach `Option<ResultViewHeader>` to `QueryResult.meta` (and `ContextPacket`) computed over the files the result touched (the items' files → `RepoPath`s). When `None` (all existing v1 callers/CLI), the field is `None` and output is **byte-identical to before** (serde `skip_serializing_if = "Option::is_none"`). Do NOT change existing call sites' behavior.
- [ ] Tests: `header_for` over an empty-overlay (all-Durable) view of a few files → header with `layers_in_play == [Durable]`, correct inputs, stamp matching `for_scope`. **Differential:** a `QueryResult` built with `view = None` serializes identically to the pre-change v1 output (the existing query tests stay green unchanged); built with `view = Some(empty-overlay)` it carries a `ResultViewHeader` whose inputs are all `Durable`. Commit `feat(view): ResultViewHeader + optional view-stamping on query/context results`.

## Task 6: whole-crate check + docs
- [ ] `cargo test --all` + `cargo clippy --all-targets -- -D warnings` + `cargo fmt --all --check` green. `codedb-view/AGENTS.md` + a short `LIMITATIONS.md`: in-memory overlays only (no persistence across restart), no fact↔FileVersion linkage yet (Phase 02), no dominance/freshness (Phase 03), whole-repo stamp is O(files) so queries must use `for_scope`. Commit `docs(view): phase-01 scope, deferrals, and stamp-cost note`.

---

## Phase 01 Definition of Done
- [ ] `EffectiveView::resolve` — Editor > Worktree > Durable incl. tombstone shadowing; total over the union of paths.
- [ ] `ViewStamp` deterministic + scopeable (order-independent; property test green).
- [ ] `ViewGuard` rejects same-path version mixing with **zero false negatives** (property test green).
- [ ] Query/context results carry a `ResultViewHeader` when a view is supplied; pure-v1 output unchanged (differential test green).
- [ ] `OverlaySource` trait + in-memory impls usable by a future harness.
- [ ] `just check` / `cargo xtask check`-equivalent clean; no tree-sitter dependency in `codedb-view`.

## Carried-forward notes
- `ViewStamp::for_scope` is the cheap per-query path; whole-repo `of` is for diagnostics. The <25 ms freshness budget (Phase 05) constrains scoped-stamp size.
- Phase 02 makes each fact carry the `FileVersion`(s) it derived from, which is what `ViewGuard.admit` is fed during real assembly (here it's mechanism + property-tested standalone).
- The tombstone/present primitives here are what Phase 02's rename (`MovedSource`) linking builds on.
