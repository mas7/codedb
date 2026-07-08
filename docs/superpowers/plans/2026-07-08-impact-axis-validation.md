# IMPACT Axis — Model-Free Cross-Architecture Validation (Plan, 2026-07-08)

**Status: PLAN ONLY. No production code written. This document is a build+run
plan plus an adversarial feasibility read.** Model this on the LOCATE
cross-architecture sweep (`docs/superpowers/results/2026-07-06-locate-cross-architecture.md`),
which is the direct precedent — and the *rematch*: LOCATE's **B1** finding was
that structural graph expansion added **zero** file recall over seeding+packing
(depth 0/1/2/3 identical on anyhow). IMPACT is the axis where the graph *should*
earn its keep, because "who calls X" is reachability that grep approximates
badly.

---

## The claim under test (fixed)

codedb's blast-radius frontier — the UPSTREAM callers/tests/impls of the symbols
a change edits, walked over the reference graph (`edges_in`: `Calls` /
`TestsCovers` / `ImplementsTrait` / `References`) — predicts the OTHER files a
real change had to touch (the ripple), **better than grep-for-the-symbol-name**,
across architectures. **Model-free** (recall/tokens from the frontier vs the
commit's changed-file set), **zero LLM**.

- **Seed** = the symbols a git-replay commit changed (known at edit time; the
  `gt_symbols` set the oracle already derives from the diff).
- **Prediction** = codedb's frontier from those seeds: UPSTREAM (`edges_in`) +
  optionally DOWNSTREAM (`edges_out`), each with its edge chain.
- **Answer / ground truth** = the OTHER changed files in the same commit,
  EXCLUDING the seed symbols' own files (the observed ripple). Non-circular:
  seed = origin, answer = what else had to change.
- **Metric** = `blast_recall = |frontier files ∩ other-changed files| /
  |other-changed files|`, plus frontier token cost.
- **Baseline** = grep-for-the-seed-symbol-name → files containing it (textual
  caller-finding). Also compared to the whole-file / function-grep LOCATE arms.

---

## Goal

Produce a **model-free, deterministic, zero-LLM** verdict on whether codedb's
reference-graph blast-radius frontier beats a name-grep caller finder at
predicting a commit's ripple files, across the 10 LOCATE architectures — with an
honest **attribution** ablation (does the *graph* drive it, unlike LOCATE-B1?), a
**direction** split (upstream vs downstream), a **contracts** precision test (P2),
and an honesty-ceiling estimate.

---

## Architecture & Tech

### The real API surface (file:symbol, verified against source)

**Frontier compute — `codedb-context`:**

- `codedb_context::frontier::frontier(ix: &Indexes, seeds: &[SeedTrace], max_depth: u32, max_items: usize, floor: Confidence) -> Frontier`
  (`crates/codedb-context/src/frontier.rs:207`). Walks `ix.edges_in`
  (`FrontierDirection::Upstream` — the blast direction) then `ix.edges_out`
  (`Downstream`), BFS to `max_depth`, over blast-relevant edges only
  (`is_blast_kind`, `frontier.rs:68`: `Calls | References | ImplementsTrait |
  TestsCovers`), confidence `>= floor` and `!= Unknown` (`frontier.rs:122`), global
  cap `max_items`. Seeds are **never** emitted as their own frontier items
  (`frontier.rs:129`). Only neighbours whose endpoint is
  `Endpoint::Symbol(h)` present in `ix.symbols` are traversed (`frontier.rs:125-128`)
  — External/Opaque endpoints are dropped.
- `codedb_context::frontier::FrontierItem` (`frontier.rs:27`): `{ symbol: Hash,
  name_path: String, file: String, direction: FrontierDirection, depth: u32,
  min_confidence: Confidence, why: Vec<EdgeStep> }`.
- `codedb_context::frontier::Frontier` (`frontier.rs:46`): `{ items:
  Vec<FrontierItem>, truncated: bool }`.
- `codedb_context::frontier::FrontierDirection` (`frontier.rs:16`): `Upstream |
  Downstream`.
- Constants: `FRONTIER_MAX_DEPTH: u32 = 2` (`frontier.rs:59`), `FRONTIER_MAX_ITEMS:
  usize = 200` (`frontier.rs:62`). **The frontier depth is NOT env-overridable**
  (`CODEDB_MAX_DEPTH` only overrides *expansion* depth in
  `context.rs:157`, not the frontier). Depth ablation therefore requires a **code
  lever** (pass an explicit `depth` argument into `frontier(...)`), not an env var.

**How `context_for_task` builds the frontier (important — and why this plan does
NOT use it):**

- `codedb_context::context::context_for_task(os, root, req) -> Result<ContextPacket, StoreError>`
  (`crates/codedb-context/src/context.rs:116`). When `req.want_frontier == true`
  it calls `frontier(&ix, &seeds, FRONTIER_MAX_DEPTH, FRONTIER_MAX_ITEMS,
  req.confidence_floor)` at `context.rs:177-183`. **Crucially, `seeds` is the SAME
  seed set built from the task TEXT** (`seed_with_content` over
  `req.explicit_symbols` + lexical + cursor + content-grep, `context.rs:149`) — it
  is NOT the commit's changed symbols. `packet.frontier = front.items`
  (`context.rs:301`).
- **Design decision for this eval:** to honor "seed = the symbols the commit
  changed," we do NOT go through `context_for_task`. We call
  `frontier::frontier(&ix, &seeds, depth, items, floor)` **directly**, with
  `seeds` built from the oracle's `gt_symbols` (resolved to symbol Hashes). This
  is a pure library call and is the honest, non-circular seeding. (It also gives
  us the depth lever `context_for_task` lacks.)

**Existing IMPACT metrics — `codedb-bench/src/metrics.rs` (READ their exact
current semantics; a recent fix, commit ~3637637, changed them):**

- `frontier_surfaced(packet: &ContextPacket, gt_files: &BTreeSet<String>) -> bool`
  (`metrics.rs:202`): `packet.frontier.iter().any(|fi| gt_files.contains(&fi.file))`.
  This is a **boolean, over `gt_files` (ALL changed files including the seeds'
  own files), and it credits ANY frontier file hitting a gt file, cross-file or
  intra-file.** It answers "did the frontier reach at least one changed file?"
  — NOT "what fraction of the *ripple* did it recover?" It also takes the raw
  `ContextPacket.frontier`, which (per above) is text-seeded, not
  changed-symbol-seeded.
- `connection_surfaced(packet, gt_files) -> bool` (`metrics.rs:177`): true iff
  some `packet.items` item is in `gt_files` AND its `why` chain contains a
  `Calls | TestsCovers | ImplementsTrait` `EdgeStep`. Also boolean; also over
  packed items, not the frontier; also over all gt_files.
- **Verdict: `frontier_surfaced` is NOT `blast_recall`.** It is (a) boolean not a
  ratio, (b) scored against all gt_files not the ripple-only set, and (c) fed the
  text-seeded packet frontier. A **new metric is needed** (see next section). We
  will REUSE the existing `recall_at_k(ordered: &[String], gt: &BTreeSet<String>,
  k: usize) -> Option<f32>` (`metrics.rs:47`) as the ratio primitive.

**Git-replay ground truth & seed derivation — `codedb-bench`:**

- `codedb_bench::replay::build_task(repo, sha) -> Result<Option<ReplayTask>, BenchError>`
  (`src/replay.rs:233`): resolves `parent = sha^`, checks `is_in_scope`, fills
  `gt_files` = the `.rs` subset of `git diff --name-only parent sha`
  (`replay.rs:174,254`), leaves `gt_symbols` empty (Task-2 fills it).
- `codedb_bench::ground_truth::ground_truth(repo, task, snap) -> Result<GroundTruth, BenchError>`
  (`src/ground_truth.rs:211`). `GroundTruth { files: BTreeSet<String>, symbols:
  BTreeSet<String> }` (`ground_truth.rs:37`). `symbols` = fully-qualified
  `name_path`s of the innermost parent-side symbols containing a changed line,
  via `git diff --unified=0` hunks + `codedb_query::query::symbol_at`. **v1
  limitation:** pure additions (`hunk.count == 0`) credit files only, not symbols
  (`ground_truth.rs:256`, `LIMITATIONS.md` "existing symbols only"). So
  `gt_symbols` = existing symbols the commit **modified or deleted** — exactly the
  seeds we want (they existed at the parent snapshot, so they resolve to Hashes).
- `ParentSnapshot` (from `snapshot::build_parent_snapshot(repo, parent_sha)`)
  carries `snap.ix: Indexes`, `snap.os: ObjectStore`, `snap.root: Hash`. **As-of
  guard:** only parent content is indexed; the child is never extracted.

**Seed resolution (changed symbols → Hashes):**

- `codedb_query::query::resolve_symbol_ref(ix: &Indexes, sym_ref: &SymbolRef) -> Vec<Hash>`
  (`crates/codedb-query/src/query.rs:90`); `SymbolRef::NamePath(String)`
  (`crates/codedb-query/src/result.rs:86`). This is exactly how `seed_impl`'s
  Explicit pass resolves `explicit_symbols` (`codedb-locate/src/seed.rs:96-105`).
- `SeedTrace { symbol: Hash, name_path: String, source: SeedSource, strength: f32 }`
  and `SeedSource` are re-exported as `codedb_context::packet::{SeedTrace,
  SeedSource}` (`crates/codedb-context/src/packet.rs:10-11`, defined in
  `codedb-locate/src/packet.rs:40`). We build `SeedTrace { symbol, name_path,
  source: SeedSource::Explicit, strength: 1.0 }` for each resolved changed symbol.

**Baseline — `codedb-bench/src/baseline.rs`:**

- `baseline(...)` (whole-file, `baseline.rs:307`) and `baseline_fn(...)`
  (innermost-symbol, `baseline.rs:442`) grep the **task text** identifiers, not a
  symbol name. They are the LOCATE arms; they are NOT a "grep-for-the-seed-symbol
  caller finder." We add a **new** name-grep caller baseline (see Task 3) that
  greps each seed symbol's short name over `*.rs` at the parent and takes the
  files that contain it — the textual analogue of "who calls X." It reuses the
  same no-checkout git-grep discipline (`git grep -F -e <name> <parent> -- '*.rs'`,
  `baseline.rs:104-121`; `<rev>:` prefix strip at `baseline.rs:133`).

**P2 contracts — `codedb-context/src/contracts.rs` + `codedb-bench/src/contract_gate.rs`:**

- `codedb_context::contracts::contract_frontier(ix, change: &ProposedChange,
  max_depth, floor) -> Vec<EdgeContract>` (`contracts.rs:167`). Up-chain inbound
  BFS over `Calls` edges from each `EditSite`, classified Preserved/Renegotiated
  by `upstream_status(kind)` (`contracts.rs:107`), tiered T1 iff a `TestsCovers`
  guard covers the relier (`guard_test_for`, `contracts.rs:126`). `EdgeContract`
  (`contracts.rs:75`), `ProposedChange { edit_sites: Vec<EditSite> }`
  (`contracts.rs:68`), `EditSite { symbol: Hash, kind: ChangeKind }`
  (`contracts.rs:59`).
- Wired into the bench via `context_for_task` when `req.proposed_change.is_some()`
  (`context.rs:270-280` → `packet.contracts`). The P2 gate template is
  `codedb_bench::contract_gate` (`src/contract_gate.rs`):
  `run_seeded_case(&SeededChange) -> SeededOutcome`, `score_frontier` (in
  `metrics.rs:260`), `evaluate_frontier_gate(&FrontierScore, &FrontierGateConfig)
  -> (FrontierVerdict, Vec<String>)`. **This existing harness already seeds
  contracts from named edit sites** (`contract_gate.rs:200`, `ix.by_name.get(name)`)
  — the exact "seed = changed symbols" mechanism, and the template for Task 6.

**Run harness & repo set:**

- `codedb_bench::run::run_benchmark(cfg: &RunConfig, editor, agentic, out_dir)`
  (`src/run.rs:126`). `RunConfig` (`run.rs:68`): `repo, max_tasks, budget, seeds,
  test_timeout, gate_config_hash, gate_task_ids`. CLI: `codedb bench run --repo
  <path> --tasks <N|all> --budget <u32=4000> --editor <mock|azure> --out <dir>
  --seeds <u32=1> --test_timeout_secs <u64=120>` (`crates/codedb/src/main.rs:386-419`;
  `RunConfig` built at `main.rs:727-735`). `--editor mock` = model-free, no API key
  (`main.rs:744`).
- **On-disk repos (verified present 2026-07-08):** anyhow at
  `/path/to/anyhow`; the other nine at `/tmp/bench-<name>`
  (`/tmp/bench-{bytes,serde_json,itertools,hashbrown,httparse,syn,ripgrep,clap,tokio}`).
  syn extracts fine under **codedb's own extractor** (`/tmp/bench-syn` is a valid
  git repo at `0ac7929`); the syn failure noted elsewhere was **rust-analyzer
  LSIF only** (`tools/understand/coverage_gate.py` uses RA as an oracle) — this
  eval is codedb-graph-based, so syn is IN.
- N per repo (mirror LOCATE): anyhow 80; bytes/serde_json/itertools/hashbrown/
  httparse/syn 60; ripgrep/clap 40; tokio 25.

**Env knobs (all read via `std::env::var*`):** `CODEDB_NO_GREP_SEED`
(`codedb_arm.rs:82`), `CODEDB_DEGRADE_TASK` (`run.rs:185`), `CODEDB_MAX_DEPTH`
(`context.rs:157`, *expansion* only), `CODEDB_NO_CONTENT_GREP`
(`codedb-locate/src/seed.rs:239`), `CODEDB_CTX_DEBUG` (`context.rs:194`). **None
of these control the frontier depth**, confirming the code-lever requirement.

**Charter (`crates/codedb-bench/AGENTS.md`):** measurement/reporting only; allowed
deps `codedb-{store,extract,resolve,query,context}`, `serde`, `serde_json`, dev
`tempfile`; `#![forbid(unsafe_code)]`, `deny(clippy::unwrap_used)` (non-test),
every `pub` documented, clippy `-D warnings`. **All new code lives in
`codedb-bench` and obeys this.** No new crate dependency is introduced (frontier +
resolve + query are already allowed deps).

---

## The `blast_recall` metric — new, exact definition

A NEW metric is required (`frontier_surfaced` is a boolean over all-gt-files fed a
text-seeded packet; it does not measure ripple recall). Add to
`codedb-bench/src/metrics.rs`:

```rust
/// The ripple-only ground truth for one replay task: the changed files MINUS the
/// files that the seed (changed-symbol) set already lives in.
///
/// `seed_files` are the parent-side files of the seed symbols (the origin of the
/// change). `other_changed = gt_files \ seed_files` is the observed ripple — the
/// files a change had to touch that are NOT where the edit itself sits. Scoring a
/// blast-radius predictor against `other_changed` (not `gt_files`) makes the test
/// non-circular: a frontier trivially "reaches" the seed's own file, so crediting
/// that would inflate every arm equally and measure nothing.
#[must_use]
pub fn ripple_files(
    gt_files: &BTreeSet<String>,
    seed_files: &BTreeSet<String>,
) -> BTreeSet<String> {
    gt_files.difference(seed_files).cloned().collect()
}

/// Blast recall: the fraction of the ripple (`other_changed`) that `frontier_files`
/// reaches. `frontier_files` is the deduped, ordered file list surfaced by a
/// blast-radius arm (codedb frontier OR the name-grep caller baseline), already
/// with the seed files removed.
///
/// Returns `None` when `other_changed` is empty (a self-contained commit whose
/// only changed file is the seed's own file — the data point is skipped, exactly
/// as `recall_at_k` skips empty gt).
#[must_use]
pub fn blast_recall(
    frontier_files: &[String],
    other_changed: &BTreeSet<String>,
) -> Option<f32> {
    // Reuses the same ratio semantics as recall_at_k with k = all.
    recall_at_k(frontier_files, other_changed, usize::MAX)
}
```

**Why `ripple_files` (seed-file exclusion) fixes circularity:** the seeds are the
changed symbols; their parent-side files are in `gt_files`. A frontier item can be
in the seed's own file (an intra-file caller). Scoring against `gt_files` would
credit that trivially and identically for grep (grep-for-name always hits the
definition's own file). Excluding `seed_files` isolates the *cross-file ripple* —
the only thing "who calls X across the repo" can non-trivially predict. Both arms
are scored against the identical `other_changed`, so any residual bundling noise
cancels in the codedb/grep ratio.

**Frontier → files, with direction control** (add to `metrics.rs`, or compute in
the arm): from a `&[FrontierItem]`, filter by an optional `FrontierDirection`,
drop empty `file`s, drop files in `seed_files`, dedup preserving order (reuse the
`ordered_files` pattern, `metrics.rs:25`). Upstream-only, downstream-only, and
both are three cheap views over the same frontier.

---

## File structure (all under `crates/codedb-bench/`)

```
src/impact.rs            NEW  — the model-free IMPACT arm + ripple derivation + arms
src/metrics.rs           EDIT — add ripple_files, blast_recall (+ frontier→files helper)
src/lib.rs               EDIT — `pub mod impact;`
tests/impact_recall.rs   NEW  — TDD fixtures for the metric + arm (synthetic git repos)
docs/superpowers/results/2026-07-08-impact-cross-architecture.md   NEW (run output; created by the run step, not the build)
```

No changes to `codedb-context` (we call its public `frontier` fn). No new crate
dep. `impact.rs` reuses `snapshot`, `ground_truth`, `replay`, `baseline`'s git
helpers pattern, `metrics`.

---

## TDD tasks (bite-sized; each = a failing test first, then code)

### Task 1 — `ripple_files` + `blast_recall` metric primitives

**Test first** (`metrics.rs` `#[cfg(test)] mod tests`):

```rust
#[test]
fn ripple_excludes_seed_files() {
    let gt: BTreeSet<String> =
        ["a.rs", "b.rs", "c.rs"].iter().map(|s| s.to_string()).collect();
    let seed: BTreeSet<String> = ["a.rs".to_owned()].into_iter().collect();
    let ripple = ripple_files(&gt, &seed);
    assert_eq!(
        ripple,
        ["b.rs", "c.rs"].iter().map(|s| s.to_string()).collect()
    );
}

#[test]
fn blast_recall_half_and_none_on_empty_ripple() {
    let front = vec!["b.rs".to_owned(), "z.rs".to_owned()];
    let ripple: BTreeSet<String> =
        ["b.rs", "c.rs"].iter().map(|s| s.to_string()).collect();
    // Frontier hits b.rs (1 of 2 ripple files) → 0.5.
    assert!((blast_recall(&front, &ripple).expect("some") - 0.5).abs() < 1e-6);
    // Empty ripple (self-contained commit) → None (skip).
    assert!(blast_recall(&front, &BTreeSet::new()).is_none());
}
```

**Then** implement `ripple_files` + `blast_recall` exactly as defined above.
Deterministic, no RNG. `blast_recall` delegates to `recall_at_k` so the ratio
semantics and the empty-gt → `None` skip rule are shared with LOCATE.

### Task 2 — Frontier → files, with direction filtering + seed-file exclusion

**Test first** (in `tests/impact_recall.rs` or `metrics.rs` tests): construct a
`Vec<FrontierItem>` with one `Upstream` item in `src/a.rs` and one `Downstream`
item in `src/b.rs`, plus one `Upstream` item in the seed file `src/seed.rs`.
Assert the helper returns:
- `[src/a.rs, src/b.rs]` for direction=None (seed file excluded),
- `[src/a.rs]` for `Some(Upstream)`,
- `[src/b.rs]` for `Some(Downstream)`.

```rust
#[must_use]
pub fn frontier_files(
    items: &[codedb_context::frontier::FrontierItem],
    dir: Option<codedb_context::frontier::FrontierDirection>,
    seed_files: &BTreeSet<String>,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for fi in items {
        if fi.file.is_empty() || seed_files.contains(&fi.file) {
            continue;
        }
        if let Some(d) = dir {
            if fi.direction != d {
                continue;
            }
        }
        if seen.insert(fi.file.clone()) {
            out.push(fi.file.clone());
        }
    }
    out
}
```

`FrontierDirection` derives `PartialEq` (`frontier.rs:15`), so the `!=` compiles.

### Task 3 — Name-grep caller baseline (`impact.rs`)

**Test first** (`tests/impact_recall.rs`): a synthetic 2-commit repo where
`src/b.rs::target` is changed (seed), and `src/a.rs` textually contains `target`
(a caller) while `src/c.rs` does not. The name-grep caller baseline over seed name
`target` must return `["src/a.rs"]` (files containing the name, minus the seed's
own `src/b.rs`).

**Then** implement:

```rust
/// Name-grep caller baseline: the textual analogue of "who calls X". For each
/// seed symbol's SHORT name, `git grep -F -e <name> <parent> -- '*.rs'` and take
/// the files that contain it, minus the seed files. Reuses the no-checkout
/// tree-grep discipline of `baseline.rs` (strip the `<rev>:` prefix).
pub fn namegrep_caller_files(
    repo: &Path,
    parent: &str,
    seed_short_names: &[String],
    seed_files: &BTreeSet<String>,
) -> Result<Vec<String>, BenchError> { /* git grep -l per name; dedup; exclude seed_files */ }
```

Grep short names (last `::` segment of each `gt_symbol` name_path). Use
`git grep -l -F -e <name> <parent> -- '*.rs'` (files-with-matches). Dedup in
first-seen order; drop `seed_files`. This is the honest grep caller-finder the
claim is measured against. Token cost for grep = `count_tokens` over the surfaced
file bytes (reuse `tokens::{account, count_tokens}`) so the token comparison is
fair — OR score grep's file list at full recall and report tokens = the bytes of
the files it would have to read (whole-file), matching the LOCATE baseline's
whole-file token model.

### Task 4 — The codedb IMPACT arm: seed from changed symbols, walk the frontier

**Test first** (`tests/impact_recall.rs`): the `frontier.rs` two-file fixture
pattern (`src/a.rs::caller` calls `src/b.rs::target`; cross-file Exact `Calls`).
Seed from `target` (the changed symbol); assert the arm's UPSTREAM frontier files
include `src/a.rs` (the caller's file) and NOT `src/b.rs` (the seed file). This is
the "graph beats grep where grep can't" positive case.

**Then** implement:

```rust
/// Build blast-radius frontier seeds from the oracle's changed symbols, walking
/// the parent snapshot's reference graph directly (NOT via context_for_task,
/// which text-seeds).
///
/// `depth` is an explicit lever (env-independent) so Task 5 can ablate 0/1/2/3.
pub fn impact_frontier(
    snap: &ParentSnapshot,
    gt_symbols: &BTreeSet<String>,
    depth: u32,
    floor: Confidence,
) -> codedb_context::frontier::Frontier {
    use codedb_context::frontier::{frontier, FRONTIER_MAX_ITEMS};
    use codedb_context::packet::{SeedSource, SeedTrace};
    use codedb_query::{query::resolve_symbol_ref, result::SymbolRef};

    let ix = &snap.ix;
    let mut seeds: Vec<SeedTrace> = Vec::new();
    for name in gt_symbols {
        for id in resolve_symbol_ref(ix, &SymbolRef::NamePath(name.clone())) {
            let name_path = ix
                .symbols
                .get(&id)
                .map(|s| s.name_path.clone())
                .unwrap_or_else(|| name.clone());
            seeds.push(SeedTrace {
                symbol: id,
                name_path,
                source: SeedSource::Explicit,
                strength: 1.0,
            });
        }
    }
    frontier(ix, &seeds, depth, FRONTIER_MAX_ITEMS, floor)
}

/// Parent-side files of the seed symbols (to build `seed_files` for exclusion).
pub fn seed_files_of(
    snap: &ParentSnapshot,
    gt_symbols: &BTreeSet<String>,
) -> BTreeSet<String> { /* resolve each name → id → symbol.file → files[file].path */ }
```

`floor` defaults to `Confidence::Probable` (the shipped `TaskRequest` default,
`codedb_arm.rs:189`) so it matches how the frontier is served in production;
Task 5b ablates the floor. The arm returns both the frontier and the seed_files;
`blast_recall` is computed over `frontier_files(items, dir, &seed_files)` vs
`ripple_files(gt_files, &seed_files)`.

### Task 5 — ATTRIBUTION ablation (the LOCATE-B1 rematch) — depth + edge-kind

**Test first:** on the two-file fixture, `impact_frontier(depth=0)` yields an
EMPTY upstream set (no hops = seeds only, and seeds are never emitted), so
`blast_recall == 0`; `impact_frontier(depth=1)` recovers `src/a.rs` (recall
`1.0`). Assert `depth0_recall < depth1_recall`. This is the mechanical inverse of
LOCATE-B1 (there depth0 == depthN). If, on the real sweep, depth0 ties depthN,
the graph is idle even for IMPACT → **honest kill of the IMPACT claim**.

**Then** the ablation is a run-time knob, not new code: the arm already takes an
explicit `depth`. The sweep (run step) runs `depth ∈ {0,1,2,3}` and reports
`blast_recall` per depth per repo. Edge-kind ablation: add an optional
`allowed_kinds: &[EdgeKind]` filter parameter to a thin wrapper that pre-filters
`is_blast_kind` (or run three passes restricting to `Calls`-only,
`+TestsCovers`, `+ImplementsTrait`) and report which edge kind carries the
recall.

### Task 5b — DIRECTION split (upstream vs downstream)

No new code: `frontier_files(items, Some(Upstream), ..)` vs `Some(Downstream)` vs
`None`. Report `blast_recall` for each. Hypothesis: **upstream (callers) carries
the blast signal**; downstream (deps) should predict little of the *ripple*
(deps rarely change when you edit a caller). If downstream ≈ upstream, the metric
is picking up bundling, not blast — a caution flag.

### Task 6 — CONTRACTS precision (P2): does it narrow WHICH of the blast breaks?

**Test first:** reuse `contract_gate::SeededChange::two_case_fixture` +
`run_seeded_case` (`contract_gate.rs:45,192`) — already green — as the *shape*
proof that `contract_frontier` + `score_frontier` classify a signature break as
Renegotiated (caught) and a body change as Preserved (safe). For the sweep, the
model-free contract precision measure is: among the codedb upstream frontier
files, what fraction are flagged **Renegotiated** by `contract_frontier` (fed a
`ProposedChange` whose `edit_sites` = the changed symbols with `ChangeKind`
inferred from the diff: signature-line change → `SignatureModified`, body-only →
`BodyModified`, deletion → `Removed`)? Compare `blast_recall` of the
Renegotiated-only frontier vs the full frontier: if Renegotiated-only keeps most
of the ripple recall at far fewer files, contracts add precision (the actionable
subset). **Note:** the guard-test *pass/fail* oracle (`score_frontier`) needs the
child suite run — that is NOT model-free-recall; keep it as the existing seeded
gate, and for the sweep report only the **structural** Preserved/Renegotiated
split + its recall/precision (model-free), not the runtime break oracle.

### Task 7 — Wire per-task IMPACT records + a `blast_recall` aggregate

**Test first:** an aggregation test (mirror `report.rs` tests) over synthetic
per-task `blast_recall` values for two arms (`codedb-impact`, `namegrep-caller`)
asserting the mean and that empty-ripple tasks are skipped (None filtered).

**Then** either (a) extend `PerTaskRecord` with `blast_recall: Option<f32>` and
`blast_arm`-tagged rows, or (b) — lighter, avoids touching the shared v1 record —
emit a **separate** `impact_report.json` from `impact.rs` with per-task
`{task_id, arm, blast_recall, frontier_tokens, n_ripple, depth, direction}` and a
per-repo mean + bootstrap CI (reuse `metrics::bootstrap_ci`, `metrics.rs:326`).
Prefer (b): the IMPACT sweep is a distinct instrument and keeps the v1 gate JSON
untouched. Keep output byte-deterministic (BTreeMap/sorted, no timestamps), per
the `report.rs` discipline.

---

## Named kill-metric & verdict rule

**Kill-metric: `blast_recall` (upstream, depth 2, ripple-only), codedb-impact vs
namegrep-caller, per repo and pooled.**

- **WIN (IMPACT earns the graph):** pooled `blast_recall(codedb-impact) >
  blast_recall(namegrep-caller)` with the codedb 95% bootstrap-CI lower bound
  above the grep mean, on ≥ 6 of 10 repos, at ≤ grep's token cost — AND the
  attribution ablation shows `depth≥1 > depth0` (graph, not seeding, drives it).
- **WASH:** codedb ≈ grep (CIs overlap) OR `depth0 ≈ depth2` (the LOCATE-B1
  outcome repeating — graph idle). Report honestly; IMPACT does not beat grep.
- **RESOLVER-LIMITED KILL:** codedb `blast_recall` is low in absolute terms
  (e.g. < 0.3 pooled) AND the frontier is near-empty on most tasks (seeds resolve
  but `edges_in` is sparse). Then the graph *can't* beat grep because the graph
  isn't there — a limits finding, not a design refutation.

The verdict is a documented read of the JSON, mirroring the LOCATE doc's prose
verdict (no separate frozen `gate eval` config is required for a model-free
applicability sweep; if a formal gate is later wanted, pin a
`FrontierGateConfig`-style threshold as in `contract_gate.rs:238`).

---

## The exact run command (10-repo sweep, model-free)

The sweep is a **documented run step**, not part of the TDD build. After the arm
lands and `cargo xtask check` is green, run per repo (mock editor, native
seeding, zero LLM). The IMPACT arm is driven through a thin subcommand or a
`#[ignore]`-gated sweep test that iterates the depths; the shape mirrors the
LOCATE reproduce block:

```sh
# Per repo, model-free. anyhow at /path/to/anyhow; others at /tmp/bench-<name>.
# depth is the code lever (0/1/2/3) exercised by the IMPACT arm, NOT an env var.
for REPO in \
  "/path/to/anyhow:80" "/tmp/bench-bytes:60" "/tmp/bench-serde_json:60" \
  "/tmp/bench-itertools:60" "/tmp/bench-hashbrown:60" "/tmp/bench-httparse:60" \
  "/tmp/bench-syn:60" "/tmp/bench-ripgrep:40" "/tmp/bench-clap:40" "/tmp/bench-tokio:25"; do
  DIR="${REPO%%:*}"; N="${REPO##*:}"
  CODEDB_NO_GREP_SEED=1 codedb bench impact \
    --repo "$DIR" --tasks "$N" --editor mock --budget 8000 \
    --depth-sweep 0,1,2,3 --out "impact-out/$(basename "$DIR")"
done
# Aggregate: pool impact_report.json across repos → blast_recall(codedb) vs (namegrep)
# per depth + direction; emit docs/superpowers/results/2026-07-08-impact-cross-architecture.md.
```

(If a full `bench impact` subcommand is heavier than wanted for v1, the same
effect is achievable by an ignored integration test `tests/impact_sweep.rs` that
reads `CODEDB_IMPACT_REPO`/`CODEDB_IMPACT_TASKS` and writes `impact_report.json`
— strictly model-free, no CLI surface change. Editor is `mock`; the arm never
calls a model.)

---

## Pre-flight verification (required, must be 0 flagged)

```sh
python3 docs/superpowers/tools/verify_brief_api.py \
  docs/superpowers/plans/2026-07-08-impact-axis-validation.md
```

Every `use codedb_...::...` in this plan (frontier, packet, contracts,
query::query, query::result) resolves to a real module. Target: `0 flagged`.

---

# Feasibility read (adversarial)

### 1. Ground-truth honesty: "other changed files" ≠ "blast of the seed"

**The core threat.** A commit's changed-file set is a *bundle*: an API/signature
change + its caller updates (genuinely blast-driven) mixed with unrelated
same-commit work. The ripple metric attributes ALL of `other_changed` to the
blast, so a naive absolute `blast_recall` is an over-optimistic *upper* target
that no predictor can fully reach (bundled files aren't callers of anything).

**How honest is it, quantitatively?** From the LOCATE data: single-crate libs
(anyhow, bytes, serde_json, …) skew small — many commits touch one file (Small
bucket dominates), so `other_changed` is often empty and the task is skipped
(good: no noise, but also no signal). The *interesting* tasks are Medium/Large
(2+ gt files). On descriptive-commit workspaces (ripgrep/clap/tokio) multi-file
commits are more common and more likely bundled. My estimate: **of multi-file
commits, perhaps 30–50% are genuinely blast-driven** (a shared symbol change +
touch-ups) and the rest bundle independent edits. That is enough signal IF the
comparison is relative.

**Mitigation — relative cancels bundling.** Both arms are scored against the
identical `other_changed`. Bundling noise inflates the *denominator* equally for
codedb and grep, so it cancels in the **ratio** (the kill-metric is the ratio, as
in LOCATE where absolute recall was leakage-inflated but the *edge* survived, D1).
A naive absolute number is **not** interpretable; the **codedb/grep ratio and the
depth ablation are.** Optional refinement: filter to "blast-like" commits — those
whose seed set includes a `SignatureModified`/`Removed` symbol (interface change,
the only kind with a real up-chain obligation) via the same diff-kind inference
Task 6 uses. Report both the all-multi-file number and the blast-like-filtered
number; if the edge only shows in the filtered set, say so.

### 2. Seed circularity: seeding from all changed symbols

**The risk:** the frontier walked from a changed symbol reaches the changed
symbol's own file (intra-file callers), and grep-for-name always hits the
definition file — so scoring against `gt_files` would credit both trivially.
**The fix is confirmed by construction:** `ripple_files` subtracts `seed_files`
(the parent-side files of the seed symbols) from the ground truth, and
`frontier_files` also excludes `seed_files` from the prediction. Origin removed
from both sides ⇒ only the cross-file ripple is scored. This is the analogue of
"seed = origin, answer = what else changed" and it is watertight as long as
`seed_files` is derived from the *resolved* seed symbols (not the raw gt_files) —
Task 4's `seed_files_of` does exactly that.

**Seed from all vs a "primary" declaration:** seed from **all** resolvable
`gt_symbols`. Reason: a commit that changes N symbols has N potential blast
origins; picking one "primary" is arbitrary and under-counts. The frontier's
`max_items` cap (200) bounds blow-up. Deletions are fine — a deleted symbol still
existed at the *parent* snapshot (which is what's indexed), so it resolves. Pure
additions correctly contribute nothing (`gt_symbols` excludes them by the v1
oracle limitation), which is right: a brand-new symbol has no prior callers, so
it has no blast.

### 3. Does codedb's graph even HAVE the edges? (the real risk)

This is where IMPACT can quietly fail. The frontier can only surface callers the
resolver actually resolved to an in-repo `Endpoint::Symbol` at confidence
`>= Probable`. The documented limits (`codedb-resolve/LIMITATIONS.md`) cap
upstream-caller recall hard:

- **Method calls `recv.method()` → `Probable` at best, often `Textual`/External**
  (`LIMITATIONS.md` "Method dispatch ceiling"; `resolve.rs:436-446`). `Textual`
  is **below** the default `Probable` floor and gets dropped
  (`frontier.rs:122`); `Probable` passes but only when exactly one symbol in the
  snapshot has that dot-path name (rare). **Trait method dispatch is not resolved
  at all** (no impl table). For method-heavy / trait-heavy code (much of tokio,
  clap, serde), a large share of real callers never become traversable edges.
- **External/std calls → `Endpoint::External @ Textual`** — dropped. Fine
  (external callers aren't in-repo ripple anyway).
- **Macro-generated calls → `Endpoint::Opaque @ Unknown`** — dropped. syn/serde
  derive-heavy code loses those callers.
- **Direct recursion → NO `Calls` self-edge** (`resolve.rs:170`,
  `LIMITATIONS.md` (a)). Minor for cross-file ripple.
- **Free-function calls (`bar()`), qualified calls, imported calls → `Calls @
  Exact`, cross-file, traversable** (proven: `resolve_snapshot.rs` "Calls edge to
  crate::net::decode @ Exact"; `frontier.rs` "upstream_contains_caller_of_target").
  This is the happy path and it genuinely works.

**Estimate:** ~**60–70% of in-repo call edges** become traversable
`Endpoint::Symbol` edges (higher for procedural/free-function libs like anyhow,
httparse, bytes; lower for method/trait/macro-heavy libs like tokio, serde,
syn). So the frontier's *ceiling* on upstream-caller recall is roughly that
fraction — codedb can only surface callers it resolved. **This is the dominant
cap, and it varies by architecture** — exactly the axis the sweep must stratify.

### 4. Honesty ceiling for BOTH arms

Co-changed-but-not-a-caller files cap `blast_recall < 1` for *both* arms (bundled
edits are unreachable by any structural or textual caller finder). Estimate: with
30–50% of multi-file commits genuinely blast-driven, even a perfect caller finder
tops out around **0.3–0.6 pooled**. Grep is additionally capped by *false
positives inflating tokens* (a name like `new`/`read` matches everywhere) and by
*missing renamed/aliased callers*; codedb is capped by the resolver-edge fraction
above. The plan reports the ceiling estimate alongside the numbers so a modest
absolute recall isn't misread as failure.

### 5. Honest prediction: WIN, WASH, or resolver-limited?

**Split by architecture — I predict a genuine but uneven WIN:**

- **Procedural/free-function libs (anyhow, httparse, bytes, itertools, serde_json,
  hashbrown):** likely **WIN**. Calls resolve to `Exact` cross-file edges; the
  frontier's "who calls X" is real reachability that name-grep only approximates
  (grep misses aliased/re-exported callers and drowns in common-name false
  positives). This is the inverse of LOCATE-B1: for IMPACT the graph should show
  `depth1 > depth0`. Expect codedb/grep > 1.5× here on the blast-like subset.
- **Workspaces (ripgrep, clap):** **probable WIN**, larger where grep collapses
  (cross-crate name grep is noisy; the graph's edges cross crate boundaries
  cleanly when resolved). Mirrors LOCATE's clap 11× / tokio 40× pattern — the
  edge is largest where grep is worst.
- **Method/trait/macro-heavy (tokio, syn, and parts of serde_json):**
  **resolver-limited, possibly WASH.** Here the resolver drops the very
  method/trait/macro callers that constitute the ripple, so the frontier is thin
  and codedb can't beat grep — not because the design is wrong but because the
  edges aren't there. This will show as low absolute `blast_recall` + near-empty
  frontiers.

**Bottom line:** I expect IMPACT to be codedb's stronger axis than LOCATE was
(the graph should finally earn `depth1 > depth0`), a clear WIN on procedural and
workspace repos, and **resolver-limited** on method/trait/macro-heavy repos. The
sweep's job is to draw that line precisely and honestly — and if depth0 ties
depth2 everywhere (LOCATE-B1 repeating), to kill the IMPACT-graph claim without
flinching.

---

## Explicitly out of scope

- Any LLM call, edit-correctness (e CHANGE / f VERIFY), or agentic loop — this is
  model-free recall only.
- The runtime guard-test break oracle (`score_frontier`) beyond the existing
  seeded P2 gate — the sweep reports the *structural* Preserved/Renegotiated split
  only.
- Changing the v1 gate JSON or `PerTaskRecord` shape (prefer a separate
  `impact_report.json`).
- UNDERSTAND (b, `SymbolNote`) — a different, still-unbuilt axis.
