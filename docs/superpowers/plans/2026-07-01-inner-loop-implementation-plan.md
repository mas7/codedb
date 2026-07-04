# CodeDB Engineering Inner-Loop — Implementation Plan

> **Goal:** make codedb serve the exact/verifiable half of an engineering task (a LOCATE · b UNDERSTAND · c IMPACT) *fresh-or-silent* with explicit trust tiers, so an LLM does the judgment half (d PLAN · e CHANGE · f VERIFY) cheaper and safer — and every finished task writes *verified* beliefs back so the next loop is served, not re-derived.
>
> **Architecture:** one immutable content-addressed `Belief` record (`FactKind::Belief = 8`) over the existing v1 structure graph + v2 fail-closed freshness lattice + v3 why-memory; behavioural contracts anchored to tests (`TestsCovers`) so a passing test *is* transitive freshness; blast-radius served as a preserved-vs-renegotiated frontier.
>
> **Tech stack:** Rust workspace at `~/Herd/codedb` (codedb-store/extract/resolve/query/context/freshness/memory/bench); TDD per task; deterministic model-free kill-metrics feeding a pre-registered, hash-pinned gate.
>
> **How to read this:** **Part I is BINDING** — the cross-cutting type reconciliation (R-1..R-5), the test-transitive-freshness + renegotiation keystones, P4, non-goals, the P6 gate, and the Definition of Done. It is the single source of truth. **Part II is the full per-phase task-by-task breakdown** (P0,P1,P2,P3,P5,P6) with real Rust + TDD steps; **where Part II conflicts with Part I, Part I wins** (Part I already reconciled the drafts). P4's authored spec lives in Part I §4d.
>
> _Authored by a 21-agent workflow (recon → author+adversarial-verify per phase → synthesize+completeness-critique), grounded in the live codedb tree. Critic verdict: needs-fix on 5 human sign-off forks (see Open Questions in the plan handoff)._

---

## Resolved design decisions (forks 1–5 — signed off 2026-07-02)

These five forks the completeness critic flagged are now **DECIDED and binding**; read the plan with them in force.

1. **Per-phase kill-metrics stay IN-CRATE**, feeding the P6 bench capstone (no standalone bench gate per phase). [see Part I §6]
2. **IntentAnchor similarity = deterministic lexical token-set Jaccard (model-free).** Semantic/embedding matching is deferred to a later phase; IntentAnchor stays advisory-only, so a miss is harmless. [Part I §4d]
3. **A `FailureFact` is served as a WARNING until its hazard is structurally gone** (`freshness.source = AnchorLattice` over the catching test + guarded symbols), not pass/fail. [Part I §4a R-5]
4. **ONE Belief atom for everything, including failure knowledge (R-1).** The drafted parallel v3 failure carrier is **DELETED** — no `change_fact::Constraint::FailureConstraint`, no `FragKind::Failure`, no `failures_for`; P5 failure lessons flow through `Belief{kind: FailureFact}`, and the v3 change-fact rails are left untouched. **This SUPERSEDES Part II P5 Tasks 1/4/5 wherever they extend the v3 path.**
5. **The single anchored-test runner is SHARED** (built in P2/P6) and reused by codedb-memory's freshness check, so no crate-layering rule is violated. [Part I §4b]

---

# PART I — BINDING: reconciliation, P4, non-goals, P6 gate, Definition of Done

# CodeDB inner-loop implementation plan — FINALIZED (reviewable portion, punch-list applied)

> Scope of this document: the reviewable portion the completeness critic graded — the **P6 kill-metric task** (task-level Rust/TDD, preserved verbatim), **§5 Definition of Done**, **§6 Validation & gate** — plus the punch-list-mandated material that Sections 1–4 must carry but did not evidence: a binding **§4a Cross-cutting type reconciliation**, two new **§4b/§4c deliverables** (test-transitive freshness; contract renegotiation / post-edit needs-recheck), the **§4d P4 spec authored to P0/P3 standard**, and a **§4e Non-goals & honest scope**. Type names below are pinned to the real `~/Herd/codedb` code (verified this session): `FactKind` ends at `Change = 7` (`codedb-store/src/fact.rs:20`) ⇒ `Belief = 8`; `codedb_freshness::classify::Freshness` is already the fail-closed **six-state** enum `Current/Stale/Orphaned/Conflicted/Unknown/AheadOfView` (`classify.rs:49`); `change_fact::Constraint` = `Invariant{statement,guard_test:Option<Hash>}` / `CouplesWith{other,why}` / `Convention{statement}` (`change_fact.rs:135`); `advisory::FragKind` = `Invariant/Coupling/Intent` (`advisory.rs:51`); `advisory::AdvisorySource` = `CoChange` (advisory band `[-1.0,-0.5)`) / `ExactCoupling` (authority) (`advisory.rs:12`).

---

## §4a. Cross-cutting type reconciliation (BINDING — resolves the P0/P3 tension the critic flagged)

These four rules are the single source of truth; every phase (P0–P6) refers here. They close **INCONSISTENCY: two failure models**, **INCONSISTENCY: `Constraint` name collision**, **INCONSISTENCY: type-used-before-defined**, and **INCONSISTENCY: freshness arity mismatch**.

### R-1 · Exactly ONE `Belief` record; ALL kinds — including failure knowledge — flow through it
`codedb_memory::belief::Belief` is the sole belief atom. It is immutable + content-addressed (`FactKind::Belief = 8`). Field layout (final):

```rust
// codedb-memory/src/belief.rs  (P0 OWNS every type used here)
pub struct Belief {
    pub kind: BeliefKind,          // in id
    pub claim: String,             // in id (the LLM-written claim/contract NAME — see §4e caveat v)
    pub anchor: Anchor,            // in id (order-insensitive)
    pub tier: Tier,                // NOT in id  (see R-3)
    pub freshness: Freshness,      // NOT in id  (see R-4)
    pub provenance: Provenance,    // NOT in id
}
pub enum BeliefKind { Contract, Invariant, Constraint, FailureFact, Coupling, Intent }
pub struct Anchor { pub symbols: Vec<Hash>, pub edge: Option<(Hash, Hash)>, pub test: Option<Hash> }
pub struct Provenance { pub task_id: String, pub mode: Mode, pub seen_count: u32 }
```

Consequence for **P5**: failure knowledge is deposited as `Belief{ kind: BeliefKind::FailureFact, anchor.test: Some(catching_test), tier: Tier::T1, freshness.source: AnchorLattice }` into the **belief log** and served through the **plain-data belief carrier** — *not* through a parallel `change_fact::Constraint::FailureConstraint` variant, *not* served as a new `FragKind::Failure`, and *not* via a new `failures_for` query. The v3 change-fact rails (`change_fact.rs`, `freshness_bridge.rs`, `queries/registry.rs`) are **left untouched**; P5 no longer extends them. This is the concrete edit that enforces the DoD's "exactly ONE Belief record" invariant. (See OPEN QUESTION 4 — this deletes the previously-drafted parallel carrier.)

### R-2 · `Constraint` name collision — disambiguated by module, and made harmless
Two distinct types keep their names but never co-mingle:
- `codedb_memory::belief::BeliefKind::Constraint` — a *variant* of the belief atom (a general "this must hold" claim). Lives only on the belief path.
- `codedb_memory::change_fact::Constraint` — the pre-existing **v3** enum (`Invariant`/`CouplesWith`/`Convention`), reachable only from `ChangeFact::reason`. **Untouched** by this inner loop.

Because R-1 removes P5's extension of `change_fact::Constraint`, the two types no longer both appear on the failure path; the only remaining "Constraint" a belief-path reader sees is `BeliefKind::Constraint`. The DoD (§5) states this disambiguation explicitly so no future reader conflates them.

### R-3 · Exactly ONE `Tier` type — DEFINED in P0, BEHAVIOUR added in P3 (no use-before-define)
The concrete `Tier` **type** and its `AnchorStamp` companion are **P0 deliverables** (they are plain data the `Belief` record embeds). P3 adds only *behaviour* over the already-defined types — no type is canonicalised after it is used.

```rust
// codedb-memory/src/tier.rs   (TYPE defined in P0)
pub enum Tier { T1, T0 }                    // T1 = test/anchor-backed authority; T0 = structural hint
// codedb-memory/src/stamp.rs  (TYPE defined in P0, serde-default)
pub struct AnchorStamp { pub coord: VersionVector, pub source: FreshnessSource }
```

P0 gives `Tier` its data + `Ord`; **P3** adds the *method* `Tier::is_authority(&self) -> bool` and the lifecycle/fold logic (`serve_decision`, promote/demote/kill). The DoD's parenthetical "P0/P3 reconciled per Section 1" is now concrete: **P0 = types, P3 = behaviour.**

### R-4 · Freshness — stored **3-state** status vs runtime **6-state** verdict, with an EXPLICIT collapse
The record stores a coarse lifecycle tag; the authoritative verdict is *recomputed at serve* against the current view. These are different objects and the mapping is fixed:

```rust
// STORED on the record (P0):
pub struct Freshness { pub source: FreshnessSource, pub stamp: AnchorStamp, pub status: FreshnessStatus }
pub enum FreshnessSource { AnchoredTest, AnchorLattice }         // R-5
pub enum FreshnessStatus { Fresh, Stale, Killed }               // 3-state cache + terminal Killed

// COMPUTED at serve (P3) — REUSES the existing v2 six-state enum, NO new type:
//   codedb_freshness::classify::Freshness { Current, Stale, Orphaned, Conflicted, Unknown, AheadOfView }
```

`belief_freshness(...) -> codedb_freshness::Freshness` (P3) is the runtime verdict. The **collapse used by `serve_decision`**:

| stored `status` | runtime 6-state `Freshness` | serve result |
|---|---|---|
| `Killed` (terminal) | *(any)* | **Withheld** (short-circuit, never re-derived) |
| `Fresh`/`Stale` | `Current` | serve at `tier` (T1⇒Authority, T0⇒Hint) |
| `Fresh`/`Stale` | `Stale`/`Orphaned`/`Conflicted`/`Unknown`/`AheadOfView` | **Withheld** (fail-closed — *withheld, not down-weighted*) |

So "6-state → 2-outcome (serve / withhold), plus the terminal `Killed`." The stored `status` is only a cache + the terminal kill; it never overrides a fail-closed runtime verdict upward. This is the mapping the critic said was missing.

### R-5 · `freshness.source` selects the derivation — this is where test-transitive freshness lives
- `FreshnessSource::AnchoredTest` — used by **T1 Invariant/Contract** beliefs that carry `anchor.test`. Freshness = **run the anchored test on the current tree** (§4b). PASS ⇒ `Current`; FAIL ⇒ `Stale`; missing/uncompilable ⇒ `Unknown` (fail-closed).
- `FreshnessSource::AnchorLattice` — used by structural/T0 beliefs **and by `FailureFact`**. Freshness = v2 six-state `codedb_freshness::freshness(...)` over the anchor coords (a tombstoned test/symbol ⇒ `Orphaned`/`Unknown` ⇒ withheld). A `FailureFact` is a *warning that stays live until the hazard is structurally gone*, so it is anchor-presence-driven, not pass/fail-driven (see OPEN QUESTION 3).

---

## §4b. NEW deliverable (folds into P3) — TEST-TRANSITIVE FRESHNESS, the keystone

> Closes **GAP: test-transitive freshness has no executing deliverable.** The brief's central claim — "TESTS double as transitive freshness: a T1 belief is fresh IFF its anchored test PASSES on the current tree, so a DEEP dependency change that breaks the test auto-invalidates the belief with no hand hash-propagation" — now has a deliverable that *runs the test*.

**Design.** For a T1 belief with `freshness.source == AnchoredTest`, the barrier's hash/lattice path is the cheap **trigger** (it detects when the anchored test's *transitive* input hashes have moved and marks `needs-recheck`), but the **authoritative verdict is the test run itself**. This is precisely what prevents T1 staleness from "collapsing to anchor-hash staleness": the hash movement only decides *when to re-run*; the *test pass/fail* decides fresh/stale. A deep dependency edit (N edges from the test) moves the test's transitive input hash ⇒ barrier marks needs-recheck ⇒ the anchored test re-runs ⇒ FAIL ⇒ `Stale` ⇒ withheld — with **no belief record edited by hand**.

**TDD (red → green → commit).**

1. **Write the failing test** `crates/codedb-memory/tests/test_transitive_freshness.rs`:

```rust
#[test]
fn deep_dep_change_breaks_anchored_test_auto_invalidates_t1_belief() {
    // leaf() -> mid() -> root_constant(): an anchored test asserts leaf() == 42.
    // The test is TWO edges from root_constant (a DEEP dependency).
    let repo = repro_leaf_mid_root(42);
    let ix    = extract_resolve(repo.path());
    let test  = ix.symbol("crate::tests::leaf_is_42");
    let belief = Belief::invariant(
        "leaf() == 42",
        Anchor { symbols: vec![ix.symbol("crate::leaf")], edge: None, test: Some(test) },
        Tier::T1,
        FreshnessSource::AnchoredTest,        // R-5
    );
    let store = BeliefStore::open(repo.path());
    let id_before = belief.id();
    store.deposit(&belief).unwrap();

    // Unchanged tree: anchored test PASSES -> Current -> served at authority.
    assert_eq!(belief_freshness(&store, &belief, repo.path()), Freshness::Current);
    assert!(matches!(serve_decision(&store, &belief, repo.path()), Serve::Authority(_)));

    // Mutate a DEEP dependency (root_constant 42 -> 7). No belief hash touched.
    set_root_constant(repo.path(), 7);
    let _ix2 = extract_resolve(repo.path());

    // Barrier sees the test's transitive input hash move -> needs-recheck ->
    // test-transitive freshness RE-RUNS the anchored test -> it now FAILS -> Stale.
    assert_eq!(belief_freshness(&store, &belief, repo.path()), Freshness::Stale);
    assert!(matches!(serve_decision(&store, &belief, repo.path()), Serve::Withheld)); // fail-closed
    assert_eq!(store.raw_id(&belief), id_before,
        "no hand hash-propagation: the record is byte-identical; only the COMPUTED verdict flipped");
}

#[test]
fn missing_or_uncompilable_anchored_test_is_unknown_not_fresh() {
    // Delete the anchored test entirely -> fail-closed Unknown -> Withheld (never 'assume fresh').
    let repo = repro_leaf_mid_root(42);
    let ix = extract_resolve(repo.path());
    let belief = Belief::invariant("leaf() == 42",
        Anchor { symbols: vec![ix.symbol("crate::leaf")], edge: None,
                 test: Some(ix.symbol("crate::tests::leaf_is_42")) },
        Tier::T1, FreshnessSource::AnchoredTest);
    let store = BeliefStore::open(repo.path());
    store.deposit(&belief).unwrap();
    remove_anchored_test(repo.path());
    assert_eq!(belief_freshness(&store, &belief, repo.path()), Freshness::Unknown);
    assert!(matches!(serve_decision(&store, &belief, repo.path()), Serve::Withheld));
}
```

2. **Run — expected FAIL** (`run_anchored_test` unimplemented): `cargo test -p codedb-memory --test test_transitive_freshness`.
3. **Implement** `belief_freshness` in `codedb-memory/src/lifecycle.rs`: when `source == AnchoredTest`, resolve `anchor.test` to its symbol, materialise the current tree, run *only that test* (reuse the P2/P6 single-test runner; fail-closed `Unknown` on compile/resolve failure or timeout), map PASS→`Current` / FAIL→`Stale`; else delegate to `codedb_freshness::freshness(...)`. The barrier decides *whether* a re-run is needed (transitive input-hash check) and caches the result into stored `status` for the cheap path.
4. **Run to PASS**, then `cargo xtask check`.
5. **Commit:** `feat(memory): T1 test-transitive freshness — anchored test run (in)validates belief; deep-dep change auto-invalidates, no hand hash-propagation`.

**DoD checkbox (added to §5 · P3):** `deep_dep_change_breaks_anchored_test_auto_invalidates_t1_belief` + `missing_or_uncompilable_anchored_test_is_unknown_not_fresh` green.

---

## §4c. NEW deliverable (folds into P2/P3) — CONTRACT RENEGOTIATION / post-edit needs-recheck

> Closes **GAP: contract mechanics after-edit** (brief c: "rewrite the renegotiated contract, flag every dependent of the OLD contract as needs-recheck"). P2 delivered only *before-edit* Preserved/Renegotiated classification; this is the *post-edit* half.

**Design.** `renegotiate_contract(store, old_contract, edit) -> Renegotiation` does two things atomically: **(a)** mints a new content-addressed `Belief{kind: Contract}` with the rewritten claim and supersedes the old contract (old → `FreshnessStatus::Killed`); **(b)** walks the belief log for every dependent of the OLD contract (beliefs whose `anchor` references the old contract's symbol/edge) and flags each `FreshnessStatus::Stale` (= needs-recheck) ⇒ they are **Withheld until re-earned**, never silently carried onto the new signature (the silent-regression the design forbids). Deterministic: `needs_recheck_ids()` is sorted, so the same edit twice yields byte-identical output.

**TDD.**

1. **Write the failing test** `crates/codedb-memory/tests/contract_renegotiation.rs`:

```rust
#[test]
fn renegotiation_rewrites_contract_and_flags_every_dependent_needs_recheck() {
    let repo  = repo_with_target_and_three_callers(); // target::api(x: u32) + 3 callers
    let store = BeliefStore::open(repo.path());
    let old   = deposit_contract(&store, "target::api(u32)");
    let deps  = deposit_dependent_beliefs(&store, &old, 3); // each anchors target::api

    let edit  = change_signature(repo.path(), "target::api", /*to*/ "u64");
    let reneg = renegotiate_contract(&store, &old, &edit).unwrap();

    // (a) rewrite: new content-addressed contract supersedes the old.
    assert_ne!(reneg.new_contract.id(), old.id());
    assert_eq!(reneg.new_contract.claim, "target::api(u64)");
    assert_eq!(store.status(&old), FreshnessStatus::Killed);

    // (b) EVERY dependent of the OLD contract flagged needs-recheck -> Withheld until re-earned.
    for d in &deps {
        assert_eq!(store.status(d), FreshnessStatus::Stale);
        assert!(matches!(serve_decision(&store, d, repo.path()), Serve::Withheld));
    }
    // Deterministic across a re-run.
    assert_eq!(reneg.needs_recheck_ids(),
               renegotiate_contract(&store, &old, &edit).unwrap().needs_recheck_ids());
}
```

2. **Run — expected FAIL.** 3. **Implement** `renegotiate_contract` in `codedb-memory/src/lifecycle.rs` on top of the P2 `contract_frontier` classifier (reuse its dependent-enumeration) + the P0 supersede/append log. 4. **PASS** + `cargo xtask check`. 5. **Commit:** `feat(memory): post-edit contract renegotiation — rewrite contract + flag all old-contract dependents needs-recheck (fail-closed)`.

**DoD checkbox (added to §5 · P2):** `renegotiation_rewrites_contract_and_flags_every_dependent_needs_recheck` green.

---

## §4d. P4 authored to P0/P3 standard — IntentAnchor recall for step-a LOCATE

> Closes **PLACEHOLDER: P4 not authored to standard** and **PLACEHOLDER/GAP: P4 names no kill-metric test**. P4 is now a first-class, test-first phase with a **named** deterministic kill-metric.

**Design.** `IntentAnchor` is a content-addressed record (`FactKind::Belief`, `BeliefKind::Intent`) keyed by a **deterministic lexical intent key** (normalised token-set of the intent string) and anchored to the symbol(s) the task fixed. `locate_by_intent(store, intent, k)` seeds step-a LOCATE by returning the anchored sites of past intents whose token-set overlap (Jaccard) ≥ a pinned floor — emitted **strictly in the advisory band** by reusing `AdvisorySource::CoChange` (scores in `[-1.0, -0.5)`, below every structural candidate). That is the mechanism by which intent seeds **never mis-assert**: they can *surface* a site for the agent to confirm, but can never outrank structural evidence or reach authority. Similarity is deterministic + model-free (token-set Jaccard), consistent with the rest of the inner loop; a semantic embedding is a post-v1 upgrade the advisory band already makes safe (see OPEN QUESTION 2).

**TDD.**

1. **Write the failing kill-metric test** `crates/codedb-memory/tests/intent_locate.rs`:

```rust
#[test]
fn similar_intent_locates_repeat_site_advisory_only_and_cold_does_not() {
    // Task 1: intent "fix pagination off-by-one in the results list" edits results::page.
    let repo  = repo_with_pagination_bug();
    let ix    = extract_resolve(repo.path());
    let store = BeliefStore::open(repo.path());
    let site  = ix.symbol("crate::results::page");
    store.deposit(&IntentAnchor::new(
        "fix pagination off-by-one in the results list", vec![site])).unwrap();

    // Task 2: SIMILAR (repeat) intent. LOCATE seeds from intent memory.
    let seeds = locate_by_intent(&store, "off-by-one when paginating the results list", 10);

    // KILL A — locate lands WITHOUT grep: the fixed site is in top-k.
    assert!(seeds.iter().any(|c| c.symbol == site),
        "similar-intent LOCATE must surface the repeat site");

    // KILL B — NEVER mis-asserts: every intent seed is advisory-band (strictly below structural).
    for c in &seeds {
        assert_eq!(c.source, AdvisorySource::CoChange);
        assert!(c.strength_score() < 0.0, "intent seeds must never reach authority strength");
    }

    // Control: cold (no intent anchor) does NOT surface the site from intent alone.
    let cold = locate_by_intent(&BeliefStore::empty(),
        "off-by-one when paginating the results list", 10);
    assert!(!cold.iter().any(|c| c.symbol == site));

    // Scenario-3 correction: after the fix lands, re-LOCATE points at the corrected site.
    apply_fix(repo.path(), "crate::results::page");
    let ix2   = extract_resolve(repo.path());
    let seeds2 = locate_by_intent(&store, "off-by-one when paginating the results list", 10);
    assert!(seeds2.iter().any(|c| c.symbol == ix2.symbol("crate::results::page")));
}
```

2. **Run — expected FAIL.** 3. **Implement** `IntentAnchor::new` (deterministic token-set key) + `locate_by_intent` (Jaccard ≥ floor, emit `AdvisorySource::CoChange` band, sorted+deduped+capped) in `codedb-memory/src/intent.rs`. 4. **PASS** + `cargo xtask check`. 5. **Commit:** `feat(memory): P4 IntentAnchor recall — similar-intent LOCATE seeds advisory-band sites (never mis-asserts); repeat-intent lands without grep`.

**DoD checkbox (replaces the P4 placeholder in §5):** `similar_intent_locates_repeat_site_advisory_only_and_cold_does_not` green (advisory-band-only + repeat-site recall + cold control + scenario-3 correction).

---

## §4e. Non-goals & honest scope (do NOT overclaim)

> Closes **GAP: honest-scope caveats.** These are load-bearing: the gate proves a *bounded* claim.

This system does **not**:
- **(i) prevent novel first-encounter reasoning failures.** It only rescues *repeat* hazards it has already anchored; the first time a mistake is made in a cold area, nothing intercepts it.
- **(ii) help R2 one-offs.** The R1/R2 distiller mints only R1 (reproducible) failure beliefs and **discards R2** (one-off/non-reproducible); a genuinely one-shot failure is not memorialised.
- **(iii) fully rescue cross-cutting invariants — only *partially*.** A cross-cutting invariant is caught only when it is anchored to a concrete **property/invariant TEST** (then §4b's test-transitive freshness applies). An invariant with no anchoring test is outside the fail-closed guarantee.
- **(iv) warm cold areas.** Areas with no prior belief deposits get **cold treatment** — identical to the no-memory baseline (this is exactly what P6's cold arm measures, and why `serve_with_beliefs` is byte-identical to `codedb_arm` when cold).
- **(v) verify the contract's *name*.** The contract/claim string is **LLM-written**; the anchored test verifies **behaviour for covered cases only**. A wrong-but-untested claim, or an uncovered case, is not caught by the freshness machinery.

Retained caveats already present in the reviewable sections: the **P1** frontier metric is a *retrieval-shaped proxy*, not the d/e/f proof; the **safety half** (rework, silent regressions) is **model-gated** and honestly reported as **`PendingModel`** until a temp-0 real editor is wired (P6).

---

## The P6 kill-metric task — `served_vs_cold_gate.rs` (task-level Rust/TDD preserved)

1. **Write the failing test** `crates/codedb-bench/tests/served_vs_cold_gate.rs`:

```rust
fn repo_touching_one_file(commits: usize) -> tempfile::TempDir {
    let dir = tempfile::TempDir::new().unwrap();
    let repo = dir.path();
    let git = |a: &[&str]| assert!(Cmd::new("git").arg("-C").arg(repo).args(a).status().unwrap().success());
    git(&["init", "-b", "main"]);
    git(&["config", "user.email", "t@e.com"]);
    git(&["config", "user.name", "T"]);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    for i in 0..commits {
        std::fs::write(
            repo.join("src/lib.rs"),
            format!("/// f\npub fn compute() -> u32 {{ {i} }}\n"),
        ).unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", &format!("update compute constant to iteration {i}")]);
    }
    dir
}

fn cfg_for(repo: &std::path::Path, hash: Option<String>, allow: Option<BTreeSet<String>>) -> LongitudinalConfig {
    LongitudinalConfig {
        repo: repo.to_path_buf(),
        max_windows: 8,
        min_window_len: 2,
        budget: 4000,
        mem_budget: Some(600),
        seeds: 1,
        test_timeout: Duration::from_secs(30),
        gate_config_hash: hash,
        gate_window_ids: allow,
    }
}

#[test]
fn longitudinal_report_is_byte_identical_across_two_runs() {
    let dir = repo_touching_one_file(4);
    let editor = MockEditor::returning("");
    let out1 = tempfile::TempDir::new().unwrap();
    let out2 = tempfile::TempDir::new().unwrap();
    run_longitudinal(&cfg_for(dir.path(), None, None), &editor, out1.path()).unwrap();
    run_longitudinal(&cfg_for(dir.path(), None, None), &editor, out2.path()).unwrap();
    let a = std::fs::read(out1.path().join("longitudinal_report.json")).unwrap();
    let b = std::fs::read(out2.path().join("longitudinal_report.json")).unwrap();
    assert_eq!(a, b, "longitudinal_report.json must be byte-identical across runs");
}

#[test]
fn gate_voids_on_none_hash_and_split_violations() {
    let dir = repo_touching_one_file(4);
    let windows = touched_windows(dir.path(), 8, 2).unwrap();
    let gate_ids: BTreeSet<String> = windows.iter().map(|w| w.window_id.clone()).collect();
    assert!(!gate_ids.is_empty(), "need at least one window");

    let cfg = P6GateConfig {
        benchmark_repo_sha: "synthetic".into(),
        window_selection_seed: 1,
        token_budget: 4000,
        tokenizer_id: "chars/4".into(),
        editor_model: "mock".into(),
        thresholds: P6Thresholds { min_windows: 1, min_window_len: 2, ..P6Thresholds::default() },
        held_out_window_ids: BTreeSet::from(["held-out-sentinel".into()]),
        gate_window_ids: gate_ids.clone(),
    };
    assert!(assert_p6_split_honored(&cfg).is_ok());

    // A report produced WITHOUT the hash must VOID.
    let editor = MockEditor::returning("");
    let out_none = tempfile::TempDir::new().unwrap();
    let rep_none = run_longitudinal(
        &cfg_for(dir.path(), None, Some(gate_ids.clone())), &editor, out_none.path(),
    ).unwrap();
    assert!(assert_p6_preregistration_immutable(&cfg, &rep_none).is_err());

    // Non-disjoint split must VOID.
    let mut bad = cfg.clone();
    if let Some(w) = gate_ids.iter().next() {
        bad.held_out_window_ids.insert(w.clone());
    }
    assert!(assert_p6_split_honored(&bad).is_err());
}

#[test]
fn admissible_mock_run_is_pending_model_not_pass() {
    let dir = repo_touching_one_file(5);
    let windows = touched_windows(dir.path(), 8, 2).unwrap();
    let gate_ids: BTreeSet<String> = windows.iter().map(|w| w.window_id.clone()).collect();

    // Loosen ONLY divergence (the single-file window has file-set divergence 0);
    // slope bars stay at default 0.0 (flat slopes == 0.0 satisfy them). All
    // FINITE — INFINITY/NAN would panic p6_config_hash.
    let cfg = P6GateConfig {
        benchmark_repo_sha: "synthetic".into(),
        window_selection_seed: 1,
        token_budget: 4000,
        tokenizer_id: "chars/4".into(),
        editor_model: "mock".into(),
        thresholds: P6Thresholds {
            divergence_min: 0.0,
            silent_regression_max: 1.0,
            min_windows: 1,
            min_window_len: 2,
            ..P6Thresholds::default()
        },
        held_out_window_ids: BTreeSet::from(["held-out-sentinel".into()]),
        gate_window_ids: gate_ids.clone(),
    };
    let hash = p6_config_hash(&cfg).to_string();

    let editor = MockEditor::returning("");
    let out = tempfile::TempDir::new().unwrap();
    let rep = run_longitudinal(
        &cfg_for(dir.path(), Some(hash), Some(gate_ids)), &editor, out.path(),
    ).unwrap();

    assert!(assert_p6_split_honored(&cfg).is_ok());
    assert!(assert_p6_preregistration_immutable(&cfg, &rep).is_ok(),
        "hash-stamped, in-set report must be admissible");
    assert!(matches!(evaluate_p6(&cfg, &rep), P6Verdict::PendingModel(_)),
        "a mock run must never yield a false Pass");
}
```

2. **Run — expected FAIL.** `cargo test -p codedb-bench --test served_vs_cold_gate` → FAIL only if an earlier task is incomplete; otherwise this is the green kill-metric.

3. **Implement.** No new production code — the test wires together Tasks 2–9. If `touched_windows` yields fewer windows than `min_windows` on the synthetic repo, raise `repo_touching_one_file(commits)` (more commits ⇒ a longer single-file window). (VERIFIED: `MockEditor::returning("")` exists; `repo_touching_one_file(5)` yields 4 in-scope child commits → one window of 4 positions ≥ `min_window_len 2`.)

4. **Run to PASS.** `cargo test -p codedb-bench --test served_vs_cold_gate` → all three green. Then the full gate: `cargo xtask check` (fmt + clippy `-D warnings` + test + preflight) → green.

5. **Commit.** `test(bench): P6 kill-metric — deterministic byte-identity + admissibility (VOID-on-tamper, PendingModel-on-mock)`

---

### Phase exit criteria

- `cargo xtask check` green (fmt; clippy `--all-targets --all-features -- -D warnings`, which promotes BOTH `missing_docs` and `clippy::too_many_arguments` to errors — every `pub` item/field/variant is documented and every >7-arg fn carries `#[allow(clippy::too_many_arguments)]`; no `.unwrap()` in non-test code; all tests; governance preflight).
- `crates/codedb-bench/tests/served_vs_cold_gate.rs` proves the KILL-metric: byte-identical `longitudinal_report.json` (determinism) + `assert_p6_*` VOID-on-tamper + `evaluate_p6` `PendingModel`-on-mock (admissibility).
- `crates/codedb/tests/cli_longitudinal.rs` proves the CLI end-to-end: `bench longitudinal --gate-config` stamps the hash + writes the report; `gate eval-p6` returns exit 3 (PendingModel).
- v1 `report.rs`/`gate.rs` untouched ⇒ the v1 gate's byte-identity and `config_hash` tests remain green (`cargo test -p codedb-bench --lib gate:: report::`).

### Open VERIFY items (resolved during recon, retained for the implementer)
- `crates/codedb-bench/AGENTS.md` — **CONFIRMED PRESENT** (charter exists; create-first hook does not block). Task 1 keeps a one-line guard only.
- `Indexes.by_name_path` — **CONFIRMED** `HashMap<String, Vec<Hash>>`; the `symbols[id].file → files[file_id].path` chain is verbatim from `run.rs:156-161`. Task 4's inner `Vec<Hash>` loop is correct.
- CLI test harness — **CONFIRMED** `Command::new(env!("CARGO_BIN_EXE_codedb"))` (no `assert_cmd` dep needed); Task 10 uses it directly.
- Real `rework_turns`/`silent_regression` — still model-gated: they need turn-count out of `agentic::run_agentic_edit` (`EditOutcome`) + a parent/post full-suite run; `run_edit_stage` returns only `(passed, timed_out)` today, so under `MockEditor` these stay `0`/`false` and `evaluate_p6` returns `PendingModel` — Task 8.
- **§4b test-transitive re-run cost** — the anchored test run is **triggered** only by the barrier's transitive-input-hash movement (cached into stored `status`), so it is not run on every serve. VERIFY the P2/P6 single-test runner is reusable from `codedb-memory` without a layering violation (if not, the runner moves to a shared `codedb-testrun` helper crate — surfaced as OPEN QUESTION 5).
- **§4d IntentAnchor similarity** — deterministic **lexical** token-set Jaccard, model-free (see OPEN QUESTION 2). No embedding dependency is introduced by this plan.

---

## 5. Definition of Done

The engineering inner loop is DONE when all of the following hold on `main` of `~/Herd/codedb`, each proven by its named test (not asserted):

**Foundations (P0) — owns ALL belief-atom types (R-1/R-3/R-4)**
- [ ] `FactKind::Belief = 8` round-trips through `u8` (`factkind_roundtrips_through_u8`). *(Verified: `FactKind` currently ends at `Change = 7`.)*
- [ ] The immutable content-addressed `Belief` record (kind / claim / anchor{symbols|edge, test?} / tier / freshness{source, stamp, status} / provenance{task_id, mode, seen_count}) round-trips `to_raw`/`from_raw`, is stable under anchor reordering, and **excludes tier/freshness/provenance from its id** (`belief::tests`).
- [ ] **P0 also defines the `Tier` type + `AnchorStamp` + `FreshnessSource{AnchoredTest,AnchorLattice}` + stored `FreshnessStatus{Fresh,Stale,Killed}`** (plain data the record embeds; R-3/R-4/R-5). P3 adds behaviour only — **no type is used before it is defined.**
- [ ] `BeliefKind` includes `FailureFact` and `Constraint`; the doc comment on `BeliefKind::Constraint` states it is **distinct from `codedb_memory::change_fact::Constraint`** (R-2).
- [ ] Append-only, idempotent `<store>/beliefs` log (`belief_log::tests`).
- [ ] Plain-data serve carrier in `codedb-context` with NO `codedb-memory` dependency (`beliefs::tests`).
- [ ] `TaskRequest.beliefs`/`ContextPacket.beliefs` threaded serde-optional; empty ⇒ byte-identical JSON (`beliefs_empty_packet_has_no_beliefs_key`, `determinism`, `memory_none_packet_is_byte_identical_to_v1_baseline`).
- [ ] **P0 kill-metric:** a T1 belief round-trips write→anchor→serve with correct tier + re-derived `Fresh`, and a co-anchored `Killed` belief is withheld, deterministically (`belief_round_trips_write_anchor_serve_with_correct_tier_and_freshness`).
- [ ] `context --beliefs` CLI serves from the belief log fail-closed.

**Blast-radius (P1)**
- [ ] `frontier(ix, seeds, …)` returns exact `Upstream`/`Downstream` items with per-item `why`, `min_confidence` = weakest edge, floor-filtered, per-direction-deduped, capped, byte-deterministic (Tasks 2–5 tests).
- [ ] `ContextPacket.frontier` byte-identical-absent unless `want_frontier`; `used <= budget` untouched; workspace builds (`want_frontier_toggles_the_section`, `frontier_packet_json_is_deterministic`, `cargo build --workspace`).
- [ ] **P1 kill-metric:** `frontier_surfaced` deterministic → `ArmAggregate.frontier_surfacing_count` → pre-registered `frontier_surface_frac_min` gate criterion in **codedb-bench**; `evaluate_pass` preserved.

**Contracts (P2)**
- [ ] `contract_frontier` classifies Preserved vs Renegotiated with T1/T0 tiers, deterministic + floor-filtered; served on `ContextPacket.contracts` (`contracts::tests`, `frontier_served_on_packet_for_signature_change_of_target`).
- [ ] **Post-edit half (§4c):** `renegotiate_contract` rewrites the renegotiated contract and flags **every dependent of the OLD contract** needs-recheck (`renegotiation_rewrites_contract_and_flags_every_dependent_needs_recheck`).
- [ ] **P2 kill-metric:** on seeded changes, **preserved-precision = 1.0** (fail-closed) and **renegotiated-recall ≥ 0.90**, closed-loop through the frozen `evaluate_frontier_gate` in **codedb-bench** (`seeded_frontier_clears_the_frozen_gate`).

**Feedback + freshness (P3) — adds BEHAVIOUR over P0's types**
- [ ] `Tier::is_authority` (`tier::tests`); serde-default `AnchorStamp` behaviour (types themselves defined in P0).
- [ ] `belief_freshness` = fail-closed verdict **reusing the existing v2 six-state `codedb_freshness::classify::Freshness`** (`Current/Stale/Orphaned/Conflicted/Unknown/AheadOfView`); `serve_decision` folds `status × tier × six-state` → Authority/Hint/Withheld per the **R-4 collapse table**; promote/demote/kill deterministic (`lifecycle::tests`).
- [ ] **Test-transitive freshness (§4b):** for `FreshnessSource::AnchoredTest` T1 beliefs, freshness is the **anchored test RUN** on the current tree; a deep dependency change that breaks the test auto-invalidates the belief with **no hand hash-propagation** (`deep_dep_change_breaks_anchored_test_auto_invalidates_t1_belief`, `missing_or_uncompilable_anchored_test_is_unknown_not_fresh`).
- [ ] `deposit_belief` stamps anchors through the barrier path; stale beliefs **WITHHELD** (not down-weighted); fresh serve entry byte-identical to memory entry when no rich facts (`context_memory::tests`).
- [ ] **P3 kill-metric:** served-not-re-derived after an intervening change with `stale_action_rate == 0`, inputs derived from real serve decisions (`fresh_belief_served_stale_belief_silenced_then_gate_passes`, `evaluate_p3_gate`).

**IntentAnchor recall (P4) — authored to P0/P3 standard (§4d)**
- [ ] `IntentAnchor` deposit (deterministic lexical intent key) + `locate_by_intent` similar-intent LOCATE seeding, emitted **advisory-band only** (`AdvisorySource::CoChange`, strictly below structural ⇒ never mis-asserts); scenario-3 correction lands the fixed site.
- [ ] **P4 kill-metric:** `similar_intent_locates_repeat_site_advisory_only_and_cold_does_not` — repeat-intent LOCATE lands the site **without grep**, every seed is advisory-band, and the **cold** control does not surface it. *(In-crate deterministic kill-metric, enumerated in §6.)*

**Failure constraints from R1 (P5) — UNIFIED onto the Belief atom (R-1)**
- [ ] R1/R2 distiller mints **R1**, discards **R2**; R1 is deposited as `Belief{ kind: FailureFact, tier: T1, anchor.test: Some(catching_test), source: AnchorLattice }` into the **belief log** (NOT `change_fact::Constraint::FailureConstraint`), served fresh-or-silent through the **plain-data belief carrier** (NOT a new `FragKind::Failure`, NOT a new `failures_for` query); stale/orphaned withheld (`failure::tests`, `distiller::tests`, `applies_/stale_failure_belief_*`). *(v3 `change_fact.rs`/`freshness_bridge.rs`/`queries/registry.rs` left UNTOUCHED — see OPEN QUESTION 4.)*
- [ ] **P5 kill-metric:** served arm stops the repeat, cold does not, and the pre-registered `evaluate_failure_gate` returns `Stops` (`served_arm_stops_the_repeat_cold_does_not`, `gate_stops_when_prevention_meets_threshold`).

**Validation harness & gate (P6)**
- [ ] Deterministic P6 metrics (`longitudinal_slope`, `served_cold_divergence`, `rework_turns`, `silent_regression`); `BeliefStore` + `deposits_from_ground_truth`; belief-augmented `serve_with_beliefs` byte-identical to `codedb_arm` when cold; oldest-first touched-window enumeration; `run_longitudinal` served-vs-cold driver; pre-registered hash-pinned `P6GateConfig` + split/immutability asserts + `PendingModel` verdict; CLI `bench longitudinal` + `gate eval-p6`.
- [ ] **P6 kill-metric:** byte-identical `longitudinal_report.json` across runs; gate VOIDs on tampered hash / out-of-set window / non-disjoint split; `MockEditor` run yields `PendingModel`, never a false `Pass` (`served_vs_cold_gate.rs`, `cli_longitudinal.rs`).

**Cross-cutting invariants (all four reconciliations from §4a)**
- [ ] **Exactly ONE `Belief` record** — failure knowledge flows through `BeliefKind::FailureFact`, not a parallel change-fact/FragKind carrier (R-1).
- [ ] **Exactly ONE `Tier` type** in `codedb-memory` (defined P0, behaviour P3) and ONE serve mirror in `codedb-context`; **no type used before defined** (R-3).
- [ ] **`Constraint` disambiguated** — `belief::BeliefKind::Constraint` ≠ `change_fact::Constraint`; the two never co-occur on the failure path (R-2).
- [ ] **Freshness arity reconciled** — stored 3-state `FreshnessStatus` vs runtime six-state `codedb_freshness::Freshness`, joined by the **R-4 collapse table**; `freshness.source` selects test-transitive vs lattice derivation (R-5).
- [ ] `just check` / `cargo xtask check` green everywhere: `cargo fmt --all -- --check`, `cargo clippy --all-targets --all-features -- -D warnings` (no `.unwrap()` outside tests, every `pub` item/field/variant documented, `#[allow(clippy::too_many_arguments)]` on every >7-arg fn), `cargo test --all`, governance preflight.
- [ ] Every phase is red→green→commit TDD; no phase regresses another's byte-identity canary; v1 `report.rs`/`gate.rs` untouched by P6.

---

## 6. Validation & gate — the reframed served-vs-cold + longitudinal experiment

**The reframe.** The old anyhow git-replay v1 gate measured LOCATE-from-words — grep's half. The falsifiable test of *this* design is different: does serving fresh a/b/c make d/e/f **cheaper + safer** (fewer silent regressions / less rework) than cold, and does task N+1 get **easier than task N** in a touched area (longitudinal)? Each build-phase carries its OWN deterministic, admissible kill-metric.

**On "every phase wired to codedb-bench" — a DELIBERATE, documented deviation.** The brief's measurement reframe asks that each phase's kill-metric be *wired to codedb-bench*. In this plan only **P1** (`frontier_surface_frac_min`), **P2** (`evaluate_frontier_gate`), and **P6** (`served_vs_cold_gate`) land *inside* codedb-bench; **P0, P3, P4, P5** carry **in-crate** deterministic kill-metrics instead. This is intentional, not an omission: a per-phase codedb-bench wiring *before* the served-vs-cold instrument exists would be **vacuous** (P0's belief round-trip has no benchmark surface to move). The design instead makes **P6 the single bench-wired capstone that consumes every phase's belief output** (deposits + serve decisions from P0/P3/P4/P5 flow into the served arm), so each in-crate kill-metric *feeds* the bench gate rather than duplicating it. If the human wants literal per-phase bench wiring, that is a mechanical addition on top of this structure — see OPEN QUESTION 1.

**Per-phase kill-metrics (all deterministic, all admissible).**
- **P0** — in-crate belief round-trip (write→anchor→serve with correct tier + re-derived freshness; `Killed` withheld; two-serve byte-identity). Not yet in `codedb-bench` (would be vacuous); it **feeds P6**.
- **P1** — `frontier_surfaced` blast-coverage **in `codedb-bench`** (frontier exposes a GT-changed file the whole-file baseline never read), gated by pre-registered `frontier_surface_frac_min` on Medium+Large tasks. A retrieval-shaped proxy, not the d/e/f proof (§4e).
- **P2** — seeded-change **frontier correctness**: preserved-precision = 1.0 (fail-closed — a preserved-that-breaks is the silent regression the design forbids) and renegotiated-recall ≥ 0.90, scored against a per-guard-test oracle (whole child suite run once, fail-closed on compile failure), through the frozen `evaluate_frontier_gate`. **Plus the §4c post-edit half:** renegotiation rewrites the contract and flags all old-contract dependents needs-recheck.
- **P3** — in-crate served-not-re-derived after an intervening change: `stale_action_rate == 0` (fail-closed) AND `served_not_rederived − control_recall ≥ 0.20`, inputs *derived* from real serve decisions over a real extract→resolve snapshot; stale→silent→re-earned proven. **The T1 half is the §4b test-transitive verdict** — a deep-dependency change that breaks the anchored test auto-invalidates the belief (the keystone), not merely an anchor-hash move.
- **P4** — in-crate **similar-intent LOCATE recall**: on a repeat-intent task the fixed site is surfaced **without grep** and **only in the advisory band** (never mis-asserts), while the cold control does not surface it (`similar_intent_locates_repeat_site_advisory_only_and_cold_does_not`). This is the concrete wiring of the brief's P4 KILL ("locate lands without grep on repeat-intent tasks and never mis-ASSERTS"). *(Previously missing from this enumeration — now present with a named test.)*
- **P5** — memory-gate `repeat_rate_cold − repeat_rate_served ≥ 0.5`: a fresh `FailureFact` **belief** is served (repeat prevented) and a stale one withheld (fail-closed), through the frozen `evaluate_failure_gate`. Failure knowledge is the **one Belief atom** (R-1), so the served carrier here is identical to P0's.

**The P6 instrument (the reframe made real, wired to `codedb-bench`).** A new, self-contained longitudinal driver runs, per oldest-first touched-area window, a **cold** arm (no beliefs) and a **served** arm (beliefs deposited by prior positions in the same scope), sharing one parent snapshot. It records per-(position, arm): tokens, recall@10/@k, `served_cold_divergence`, and the model-gated `rework_turns`/`silent_regression`; aggregates OLS slopes per window (served token slope < 0 = N+1 cheaper; served recall slope > 0 = N+1 easier; cold slope ~flat = control). The frozen `P6GateConfig` is BLAKE3-hash-pinned with a held-out/gate window split; `assert_p6_split_honored` + `assert_p6_preregistration_immutable` **VOID** any run with a `None`/mismatched hash, an out-of-set window, or a non-disjoint/empty split. Verdict precedence: too-few-windows → `Inconclusive`; no compounding / no recall growth / beliefs-don't-bite → `Fail`; deterministic-criteria-hold under the mock editor → **`PendingModel`** (never a false `Pass`); deterministic + safety OK under a real temp-0 editor → `Pass`; safety fail → `Fail`.

**Reproducibility & honesty.** The `longitudinal_report.json` carries NO wall-clock, so it is byte-identical across runs — the precondition for a trustworthy longitudinal comparison. Only retrieval metrics (tokens/recall/divergence) are deterministic under `MockEditor`; the safety half (rework, silent regressions) is **model-gated** — it needs a temp-0 real editor and per-round turn counts out of the agentic loop, and is honestly reported as `PendingModel` until then. Combined with the §4e non-goals, the gate proves a **bounded** claim: the instrument is proven admissible + deterministic *now*; the final "served makes d/e/f cheaper+safer" verdict is one temp-0 editor run away, and the harness is built to receive it without further plumbing.



---

# PART II — Full per-phase task plans (defer to Part I on any conflict)

_Each phase below is the adversarially-verified, task-by-task plan with real Rust + TDD steps and commit messages. P4 is not repeated here — its authored spec is Part I §4d._



---

# P0 — Foundations: the Belief record, trust tier, serve/write plumbing

**Goal** Introduce the immutable, content-addressed **Belief record** (kind / claim / anchor / tier T0–T3 / freshness{source,status} / provenance) in `codedb-memory` behind a new `FactKind::Belief=8`, and thread beliefs+tier+freshness through `TaskRequest`/`ContextPacket` so the serve path carries a belief round-trip write→anchor→serve.

**Depends on** codedb-store (`FactKind`, `Hash`, `RawFact`, `commit::atomic_write`, `StoreError::Decode`), codedb-memory v3 (`store_log::MemoryError`, `append_change` pattern), codedb-context serve pipeline (`context_for_task`, `TaskRequest`, `ContextPacket`, the `advisory.rs` plain-data-copy precedent), codedb-query (`Indexes`).

**Kill-metric (falsifiable)** Deterministic integration test `belief_round_trips_write_anchor_serve_with_correct_tier_and_freshness` (`crates/codedb-memory/tests/belief_round_trip.rs`): a `Tier::TestVerified` belief anchored to a real symbol is written to the belief log, loaded, served through `context_for_task_with_beliefs`, and appears in `ContextPacket.beliefs` with **exactly** the written tier and a **re-derived** `status == Fresh`; a co-anchored `Killed` belief is **withheld** (fail-closed). The gate is falsifiable in four independent ways: (1) mutate the served tier → assertion fails; (2) drop the presence re-derivation and trust stored status → still Fresh here but the sister test `live_status_stale_when_anchor_absent` (Task 6) fails; (3) fail to withhold `Killed` → `packet.beliefs.len()==1` fails; (4) introduce non-determinism → the two-serve byte-identity assertion fails.

> **Why this is NOT yet wired into `codedb-bench` (honest scope).** `codedb-bench`'s codedb arm (`codedb_arm.rs:60`) serves via `context_for_task`, has **no** belief log and **no** `context_for_task_with_beliefs` call, and the recon confirms there is no belief/served-vs-cold path anywhere in that crate. Wiring a plumbing round-trip into the git-replay recall/token/edit gate would be premature and vacuous (an always-empty belief field). The concrete bench wiring lands in **P6** (the served-vs-cold arm at `run.rs:141-300` + a `#[serde(default)]` `PerTaskRecord` field), which is the phase whose kill-metric is *defined* to be a `codedb-bench` gate. P0's kill-gate is therefore an in-crate deterministic test — admissible because it is byte-identical/reproducible, exactly like the v1/v2 gate harnesses it will later feed.

**Files**
- Modify: `/path/to/codedb/crates/codedb-store/src/fact.rs`
- Create: `/path/to/codedb/crates/codedb-memory/src/belief.rs`
- Create: `/path/to/codedb/crates/codedb-memory/src/belief_log.rs`
- Create: `/path/to/codedb/crates/codedb-memory/src/belief_context.rs`
- Modify: `/path/to/codedb/crates/codedb-memory/src/lib.rs`
- Create: `/path/to/codedb/crates/codedb-context/src/beliefs.rs`
- Modify: `/path/to/codedb/crates/codedb-context/src/lib.rs`
- Modify: `/path/to/codedb/crates/codedb-context/src/packet.rs`
- Modify: `/path/to/codedb/crates/codedb-context/src/context.rs`
- Modify (literal fix-ups, compiler-driven): all `TaskRequest {` / `ContextPacket {` construction sites (enumerated in Task 5).
- Create: `/path/to/codedb/crates/codedb-memory/tests/belief_round_trip.rs`
- Modify (optional CLI wire): `/path/to/codedb/crates/codedb/src/main.rs`

**Scope guardrails**
- Beliefs are **metadata-only** in P0: they do NOT consume `token_budget`, do NOT enter seed/expand/rank/pack, and are NOT summed into `used_tokens`. This sidesteps the `used<=budget` invariant entirely (no pack reserve needed). Token-budgeting for beliefs is a later phase. (The serve-shaped carrier keeps an `est_tokens` field for forward use, but nothing in P0 reads it into a budget.)
- P0 freshness is **presence-based** (an `AnchorHash`-sourced belief is `Fresh` iff every anchored symbol id is still a key in the current `Indexes.symbols`, else `Stale`; `TestPass` sources trust the stored status; `Killed` is absorbing). Full v2-lattice / test-transitive freshness is P3 — do NOT wire `codedb-freshness` here. **Known coarseness (documented, deferred):** because `SymbolFact.id = hash(file, start_byte, end_byte, kind)`, a body edit that preserves the span keeps the id, so a body-changed belief still reads `Fresh` in P0 (over-trust). True content/test freshness is P3.
- Every new `ContextPacket`/`TaskRequest` field uses the `#[serde(default, skip_serializing_if=…)]` byte-identity pattern (the `memory`/`view_header` precedent, `packet.rs:171-182`).
- `context_for_task_with_beliefs` and the v3 `context_for_task_with_memory` are **separate serve channels** in P0; the CLI `--beliefs` flag is mutually exclusive with the memory path. Composing both in one packet is future work.

---

## Task 1: `FactKind::Belief = 8` (codedb-store)

**Files**
- Modify/Test: `/path/to/codedb/crates/codedb-store/src/fact.rs`

**Steps**

1. **Extend the failing test.** In `crates/codedb-store/src/fact.rs`, edit `factkind_roundtrips_through_u8` to include the new variant and pin its wire number:
```rust
    #[test]
    fn factkind_roundtrips_through_u8() {
        for k in [
            FactKind::File,
            FactKind::Symbol,
            FactKind::Range,
            FactKind::Import,
            FactKind::Edge,
            FactKind::RefOccurrence,
            FactKind::Change,
            FactKind::Belief,
        ] {
            let n = k as u8;
            assert_eq!(FactKind::from_u8(n), Some(k));
        }
        assert_eq!(FactKind::from_u8(8), Some(FactKind::Belief));
        assert_eq!(FactKind::Belief as u8, 8);
        assert_eq!(FactKind::from_u8(7), Some(FactKind::Change));
        assert_eq!(FactKind::from_u8(0), None);
        assert_eq!(FactKind::from_u8(99), None);
    }
```

2. **Run — expect FAIL.** `cargo test -p codedb-store factkind_roundtrips_through_u8` → fails to compile: `no variant named Belief found for enum FactKind`.

3. **Implement.** Add the variant (after `Change = 7`) and the `from_u8` arm:
```rust
    /// A belief: an anchored, tiered, freshness-tracked claim about the codebase
    /// (inner-loop belief memory). Payload is a `codedb_memory::belief::Belief`.
    Belief = 8,
```
and in `from_u8`, add `8 => Some(Self::Belief),` before the `_ => None` arm.

4. **Run — expect PASS.** `cargo test -p codedb-store factkind_roundtrips_through_u8`.

5. **Commit.** `feat(store): add FactKind::Belief=8 wire discriminant`

---

## Task 2: the Belief record + content-addressing (codedb-memory)

**Files**
- Create/Test: `/path/to/codedb/crates/codedb-memory/src/belief.rs`
- Modify: `/path/to/codedb/crates/codedb-memory/src/lib.rs`

**Steps**

1. **Register the module.** In `crates/codedb-memory/src/lib.rs`, add `pub mod belief;`. Place it with the other `pub mod` declarations — alphabetically `belief` sorts **before** `pub mod change_fact;` (the current first module). Rust does not care about declaration order; keep the file tidy.

2. **Write the failing tests.** Create `crates/codedb-memory/src/belief.rs` with the test module first (these compile-drive the types):
```rust
#[cfg(test)]
mod tests {
    use super::*;
    use codedb_store::{FactKind, Hash};

    fn anchor(syms: &[&[u8]]) -> BeliefAnchor {
        BeliefAnchor {
            symbols: syms.iter().map(|s| Hash::of(s)).collect(),
            edge: None,
            test: Some(Hash::of(b"guard_test")),
        }
    }

    fn make_belief(tier: Tier, status: BeliefStatus) -> Belief {
        let a = anchor(&[b"sym_a", b"sym_b"]);
        let id = Belief::compute_belief_id(&BeliefKind::SymbolNote, "record() writes one fact", &a);
        Belief {
            belief_id: id,
            kind: BeliefKind::SymbolNote,
            claim: "record() writes one fact".into(),
            anchor: a,
            tier,
            freshness: BeliefFreshness {
                source: FreshnessSource::AnchorHash,
                stamp: Hash::of(b"stamp"),
                status,
            },
            provenance: BeliefProvenance {
                task_id: "task-1".into(),
                mode: BeliefMode::OneShot,
                seen_count: 1,
            },
        }
    }

    #[test]
    fn to_raw_from_raw_roundtrips() {
        let b = make_belief(Tier::TestVerified, BeliefStatus::Fresh);
        let raw = b.to_raw().expect("to_raw");
        assert_eq!(raw.kind, FactKind::Belief);
        let back = Belief::from_raw(&raw).expect("from_raw");
        assert_eq!(back, b);
    }

    #[test]
    fn from_raw_wrong_kind_errors() {
        let b = make_belief(Tier::LlmAsserted, BeliefStatus::Fresh);
        let mut raw = b.to_raw().expect("to_raw");
        raw.kind = FactKind::Change;
        assert!(Belief::from_raw(&raw).is_err());
    }

    #[test]
    fn belief_id_stable_under_anchor_symbol_reordering() {
        let a1 = BeliefAnchor {
            symbols: vec![Hash::of(b"x"), Hash::of(b"y")],
            edge: None,
            test: None,
        };
        let a2 = BeliefAnchor {
            symbols: vec![Hash::of(b"y"), Hash::of(b"x")],
            edge: None,
            test: None,
        };
        let id1 = Belief::compute_belief_id(&BeliefKind::EdgeContract, "claim", &a1);
        let id2 = Belief::compute_belief_id(&BeliefKind::EdgeContract, "claim", &a2);
        assert_eq!(id1, id2, "belief_id must be stable under anchor reordering");
    }

    #[test]
    fn belief_id_excludes_tier_freshness_provenance() {
        // Same kind/claim/anchor but different tier+status+provenance ⇒ same id
        // (so a belief can be re-confirmed/promoted without changing identity).
        let b_t3 = make_belief(Tier::LlmAsserted, BeliefStatus::Stale);
        let b_t1 = make_belief(Tier::TestVerified, BeliefStatus::Fresh);
        assert_eq!(
            b_t3.belief_id, b_t1.belief_id,
            "belief_id must exclude tier/freshness/provenance"
        );
    }

    #[test]
    fn tier_authority_line() {
        assert!(Tier::Structure.is_authority());
        assert!(Tier::TestVerified.is_authority());
        assert!(!Tier::Corroborated.is_authority());
        assert!(!Tier::LlmAsserted.is_authority());
    }
}
```

3. **Run — expect FAIL.** `cargo test -p codedb-memory belief::tests` → fails to compile (types not defined).

4. **Implement.** Prepend the module body (above the test module) in `belief.rs`. This mirrors the verified `ChangeCore`/`compute_change_id`/`to_raw`/`from_raw` pattern in `change_fact.rs` (which uses `postcard::to_stdvec(&core).expect(...)` in the content-addresser and `StoreError::Decode(e.to_string())` in framing):
```rust
//! The Belief record: an immutable, content-addressed, anchored+tiered+freshness-
//! tracked claim about the codebase (the atom of the engineering inner loop).
//!
//! # Content addressing
//!
//! `belief_id = blake3(canonical(kind, claim, anchor))`.  `tier`, `freshness`, and
//! `provenance` are EXCLUDED so a belief can be re-confirmed, promoted, or
//! demoted without changing identity (mirrors `ChangeFact::change_id`).

use codedb_store::{FactKind, Hash, RawFact, StoreError};
use serde::{Deserialize, Serialize};

/// Content-addressed identity of a [`Belief`] (excludes tier/freshness/provenance).
pub type BeliefId = Hash;

/// The kind of claim a belief records.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeliefKind {
    /// T0 syntactic structure fact (AST) — cannot be wrong.
    Structure,
    /// Task-intent → edited-symbol-set anchor (LOCATE recall).
    IntentAnchor,
    /// What/why a symbol does (UNDERSTAND).
    SymbolNote,
    /// A caller-relies-on / callee-promises edge contract (IMPACT).
    EdgeContract,
    /// A property/invariant the code must satisfy.
    Constraint,
    /// A failure class captured from a fixed bug, anchored to the catching test.
    FailureFact,
}

/// The trust tier — the authority/advisory line made granular.
///
/// `Structure`/`TestVerified` are AUTHORITY (served as fact; the executor skips
/// re-derivation); `Corroborated`/`LlmAsserted` are ADVISORY (served as a hint;
/// the executor re-verifies).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    /// T0 STRUCTURE: syntactic (AST) — cannot be wrong.
    Structure,
    /// T1 TEST-VERIFIED: a passing test executes the claim.
    TestVerified,
    /// T2 CORROBORATED: survived N changes unviolated.
    Corroborated,
    /// T3 LLM-ASSERTED: one model's guess, unverified.
    LlmAsserted,
}

impl Tier {
    /// `true` for T0/T1 (served as fact); `false` for T2/T3 (served as hint).
    #[must_use]
    pub fn is_authority(self) -> bool {
        matches!(self, Tier::Structure | Tier::TestVerified)
    }
}

/// What binds a belief to code: symbols and/or an edge, plus an optional test.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BeliefAnchor {
    /// Symbols the belief is about (`SymbolFact::id`s).
    pub symbols: Vec<Hash>,
    /// The edge the belief is about, for `EdgeContract` (`Edge::id`); `None` otherwise.
    pub edge: Option<Hash>,
    /// The test symbol whose pass verifies the belief (a `TestsCovers` anchor); `None` if untested.
    pub test: Option<Hash>,
}

/// What a belief's freshness is keyed on.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreshnessSource {
    /// Freshness tracked by the content hash / presence of the anchored symbol(s).
    AnchorHash,
    /// Freshness tracked by a passing test (the T1 source; real re-run is P3).
    TestPass,
}

/// The current freshness status of a belief.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeliefStatus {
    /// Anchor unchanged (or test passes) — servable as truth.
    Fresh,
    /// An anchor changed / the belief was superseded — withheld from the truth slice.
    Stale,
    /// A change violated the belief and a test caught it — permanently retired.
    Killed,
}

/// The freshness of a belief: what it is keyed on, the last-confirmed stamp, and status.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BeliefFreshness {
    /// What freshness is keyed on.
    pub source: FreshnessSource,
    /// The anchor fingerprint recorded at last-confirmed-fresh.
    pub stamp: Hash,
    /// The current status.
    pub status: BeliefStatus,
}

/// How a belief was deposited.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeliefMode {
    /// Written after a single successful task (scenario 1).
    OneShot,
    /// Promoted after surviving N changes (scenario 2 corroboration).
    AfterN,
    /// A correction of a previously-wrong belief (scenario 3).
    Correction,
}

/// Provenance of a belief.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BeliefProvenance {
    /// The task that deposited (or last touched) this belief.
    pub task_id: String,
    /// How the belief was deposited.
    pub mode: BeliefMode,
    /// How many times this belief has been seen / re-confirmed.
    pub seen_count: u32,
}

/// An immutable, content-addressed belief record.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Belief {
    /// Content-addressed identity (excludes tier/freshness/provenance).
    pub belief_id: BeliefId,
    /// The kind of claim.
    pub kind: BeliefKind,
    /// The human-readable claim (LLM-written for advisory tiers).
    pub claim: String,
    /// What the belief is anchored to.
    pub anchor: BeliefAnchor,
    /// The trust tier.
    pub tier: Tier,
    /// The freshness (source + stamp + status).
    pub freshness: BeliefFreshness,
    /// The provenance.
    pub provenance: BeliefProvenance,
}

/// Canonical core for `belief_id`: kind + claim + sorted anchor. Excludes tier/freshness/provenance.
#[derive(Serialize)]
struct BeliefCore<'a> {
    kind: &'a BeliefKind,
    claim: &'a str,
    anchor_symbols: Vec<String>,
    anchor_edge: Option<String>,
    anchor_test: Option<String>,
}

impl Belief {
    /// Compute the content-addressed `belief_id` from kind + claim + anchor.
    ///
    /// Sorts `anchor.symbols` for stability under input reordering. Excludes
    /// `tier`, `freshness`, and `provenance`.
    #[must_use]
    pub fn compute_belief_id(kind: &BeliefKind, claim: &str, anchor: &BeliefAnchor) -> BeliefId {
        let mut anchor_symbols: Vec<String> = anchor.symbols.iter().map(|h| h.to_string()).collect();
        anchor_symbols.sort_unstable();
        let core = BeliefCore {
            kind,
            claim,
            anchor_symbols,
            anchor_edge: anchor.edge.map(|h| h.to_string()),
            anchor_test: anchor.test.map(|h| h.to_string()),
        };
        let bytes = postcard::to_stdvec(&core)
            .expect("BeliefCore serialization is infallible for known types");
        Hash::of(&bytes)
    }

    /// Serialize into an opaque [`RawFact`] tagged [`FactKind::Belief`].
    ///
    /// # Errors
    /// Returns [`StoreError::Decode`] if postcard serialization fails.
    pub fn to_raw(&self) -> Result<RawFact, StoreError> {
        let payload = postcard::to_stdvec(self).map_err(|e| StoreError::Decode(e.to_string()))?;
        Ok(RawFact {
            kind: FactKind::Belief,
            payload,
        })
    }

    /// Deserialize a `Belief` from an opaque [`RawFact`].
    ///
    /// # Errors
    /// Returns [`StoreError::Decode`] if the kind tag is wrong or bytes cannot be decoded.
    pub fn from_raw(raw: &RawFact) -> Result<Self, StoreError> {
        if raw.kind != FactKind::Belief {
            return Err(StoreError::Decode(format!(
                "expected FactKind::Belief, got {:?}",
                raw.kind
            )));
        }
        postcard::from_bytes(&raw.payload).map_err(|e| StoreError::Decode(e.to_string()))
    }
}
```
> VERIFIED against the live tree: `postcard` is a direct (non-dev) dependency of `codedb-memory` (`Cargo.toml:20`, already used in `change_fact.rs`); `StoreError::Decode(String)` exists (`error.rs:25`); `RawFact { kind, payload }` (`fact.rs:42`); `Hash::of`/`Display` (`hash.rs`). `change_fact.rs:294/305/318-325` is the exact `expect`/`map_err`/wrong-kind precedent. `.expect()` in non-test code is permitted (only `clippy::unwrap_used` — not `expect_used` — is denied).

5. **Run — expect PASS.** `cargo test -p codedb-memory belief::tests`.

6. **Commit.** `feat(memory): add immutable content-addressed Belief record (kind/anchor/tier/freshness/provenance)`

---

## Task 3: the belief append-only log (codedb-memory)

**Files**
- Create/Test: `/path/to/codedb/crates/codedb-memory/src/belief_log.rs`
- Modify: `/path/to/codedb/crates/codedb-memory/src/lib.rs`

Mirrors `store_log.rs` exactly (append-only, content-addressed, idempotent) but writes to `<store_root>/beliefs` and reuses `store_log::MemoryError`.

**Steps**

1. **Register the module.** In `lib.rs`, add `pub mod belief_log;` alongside `pub mod belief;` (order is irrelevant to Rust; grouping the three belief modules together before `change_fact` reads cleanly).

2. **Write the failing tests.** Create `crates/codedb-memory/src/belief_log.rs` with the test module:
```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::belief::{
        Belief, BeliefAnchor, BeliefFreshness, BeliefKind, BeliefMode, BeliefProvenance,
        BeliefStatus, FreshnessSource, Tier,
    };
    use codedb_store::{Hash, ObjectStore};

    fn mk_belief(claim: &str) -> Belief {
        let anchor = BeliefAnchor {
            symbols: vec![Hash::of(claim.as_bytes())],
            edge: None,
            test: None,
        };
        let belief_id = Belief::compute_belief_id(&BeliefKind::SymbolNote, claim, &anchor);
        Belief {
            belief_id,
            kind: BeliefKind::SymbolNote,
            claim: claim.into(),
            anchor,
            tier: Tier::TestVerified,
            freshness: BeliefFreshness {
                source: FreshnessSource::AnchorHash,
                stamp: Hash::of(b"stamp"),
                status: BeliefStatus::Fresh,
            },
            provenance: BeliefProvenance {
                task_id: "t".into(),
                mode: BeliefMode::OneShot,
                seen_count: 1,
            },
        }
    }

    fn open_store(dir: &std::path::Path) -> ObjectStore {
        // ObjectStore::open creates objects/ itself; this is belt-and-braces.
        std::fs::create_dir_all(dir.join("objects")).expect("mkdir objects");
        ObjectStore::open(dir).expect("open store")
    }

    #[test]
    fn append_and_read_back_belief() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let store = open_store(root);
        let b = mk_belief("alpha");

        let seq = append_belief(&store, root, &b)
            .expect("append")
            .expect("first append is Some");
        assert_eq!(seq, 0);

        let entries = read_belief_log(root).expect("read log");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].belief_id, b.belief_id);
    }

    #[test]
    fn append_belief_is_idempotent() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let store = open_store(root);
        let b = mk_belief("beta");

        assert!(append_belief(&store, root, &b).expect("1").is_some());
        assert!(
            append_belief(&store, root, &b).expect("2").is_none(),
            "second append of same belief_id must be None"
        );
        assert_eq!(read_belief_log(root).expect("read").len(), 1);
    }

    #[test]
    fn load_beliefs_roundtrips() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let store = open_store(root);
        let b1 = mk_belief("gamma");
        let b2 = mk_belief("delta");
        append_belief(&store, root, &b1).expect("a1");
        append_belief(&store, root, &b2).expect("a2");

        let loaded = load_beliefs(&store, root).expect("load_beliefs");
        assert_eq!(loaded.len(), 2);
        assert!(loaded.iter().any(|b| b.claim == "gamma"));
        assert!(loaded.iter().any(|b| b.claim == "delta"));
    }
}
```

3. **Run — expect FAIL.** `cargo test -p codedb-memory belief_log::tests` → fails to compile (functions/types undefined).

4. **Implement.** Prepend the module body:
```rust
//! Append-only belief log: `<store_root>/beliefs`.
//!
//! One ASCII line per belief: `<seq> <belief_id_hex> <blob_hex>\n`.  The payload
//! is the postcard-encoded [`Belief`] stored in the object store.  Idempotent by
//! `belief_id` (a re-write of the same identity is a no-op — mutable
//! freshness/provenance updates via supersession are a later phase).

use std::path::Path;

use codedb_store::{commit::atomic_write, Hash, ObjectStore, StoreError};

use crate::belief::Belief;
use crate::store_log::MemoryError;

/// One parsed entry in the belief log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BeliefLogEntry {
    /// Monotonic sequence number (0-based).
    pub seq: u64,
    /// Content-addressed identity of the [`Belief`].
    pub belief_id: Hash,
    /// Object-store blob hash of the postcard payload.
    pub blob: Hash,
}

/// Read and parse the full belief log. Returns an empty `Vec` if absent.
///
/// # Errors
/// [`MemoryError::Corrupt`] if any line is not `<seq> <belief_id_hex> <blob_hex>`.
pub fn read_belief_log(store_root: &Path) -> Result<Vec<BeliefLogEntry>, MemoryError> {
    let log_path = store_root.join("beliefs");
    let content = match std::fs::read_to_string(&log_path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => {
            return Err(MemoryError::Store(StoreError::Io {
                path: log_path,
                source: e,
            }))
        }
    };
    let mut entries = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        let lineno = idx + 1;
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() != 3 {
            return Err(MemoryError::Corrupt {
                line: lineno,
                message: format!("expected 3 fields, got {}", parts.len()),
            });
        }
        let seq: u64 = parts[0].parse().map_err(|_| MemoryError::Corrupt {
            line: lineno,
            message: format!("seq is not a number: {}", parts[0]),
        })?;
        let belief_id = Hash::from_hex(parts[1]).map_err(|e| MemoryError::Corrupt {
            line: lineno,
            message: format!("bad belief_id hex: {e}"),
        })?;
        let blob = Hash::from_hex(parts[2]).map_err(|e| MemoryError::Corrupt {
            line: lineno,
            message: format!("bad blob hex: {e}"),
        })?;
        entries.push(BeliefLogEntry {
            seq,
            belief_id,
            blob,
        });
    }
    Ok(entries)
}

/// Return the next sequence number (max existing + 1, or 0).
#[must_use]
pub fn next_belief_seq(entries: &[BeliefLogEntry]) -> u64 {
    entries.iter().map(|e| e.seq + 1).max().unwrap_or(0)
}

/// Idempotently append a [`Belief`] and store its payload.
///
/// Returns `Some(seq)` if appended, `None` if `belief_id` already present.
///
/// # Errors
/// Propagates [`MemoryError::Store`] / [`MemoryError::Corrupt`].
pub fn append_belief(
    store: &ObjectStore,
    store_root: &Path,
    belief: &Belief,
) -> Result<Option<u64>, MemoryError> {
    let entries = read_belief_log(store_root)?;
    if entries.iter().any(|e| e.belief_id == belief.belief_id) {
        return Ok(None);
    }
    let raw = belief.to_raw()?;
    let blob_hash = store.put(&raw.payload)?;
    let seq = next_belief_seq(&entries);
    let new_line = format!("{seq} {} {}\n", belief.belief_id, blob_hash);

    let log_path = store_root.join("beliefs");
    let mut content = match std::fs::read_to_string(&log_path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(MemoryError::Store(StoreError::Io {
                path: log_path,
                source: e,
            }))
        }
    };
    content.push_str(&new_line);
    atomic_write(&log_path, content.as_bytes())?;
    Ok(Some(seq))
}

/// Load and deserialize a [`Belief`] by its log entry.
///
/// # Errors
/// [`MemoryError::Store`] if the blob is missing or decode fails.
pub fn load_belief(store: &ObjectStore, entry: &BeliefLogEntry) -> Result<Belief, MemoryError> {
    let payload = store.get(entry.blob)?;
    let belief: Belief =
        postcard::from_bytes(&payload).map_err(|e| StoreError::Decode(e.to_string()))?;
    Ok(belief)
}

/// Load every belief in the log, in append order.
///
/// # Errors
/// Propagates [`MemoryError`] from reading the log or loading a blob.
pub fn load_beliefs(store: &ObjectStore, store_root: &Path) -> Result<Vec<Belief>, MemoryError> {
    let entries = read_belief_log(store_root)?;
    entries.iter().map(|e| load_belief(store, e)).collect()
}
```
> VERIFIED against `store_log.rs`: `codedb_store::commit::atomic_write` (used at `store_log.rs:195`), `ObjectStore::{put→Result<Hash>, get→Result<Vec<u8>>}` (`object.rs:35/46`), `Hash::from_hex` (`hash.rs:24`), `StoreError::{Io{path,source},Decode}` (`error.rs:9/25`), and `MemoryError::{Store(#[from] StoreError), Corrupt{line:usize,message:String}}` (`store_log.rs:41-52`). `load_belief`/`load_change` share the identical `postcard::from_bytes → StoreError::Decode → ? into MemoryError` shape (`store_log.rs:220-223`). `tempfile` is a normal dependency (`Cargo.toml:10`), so the in-file unit tests may use it.

5. **Run — expect PASS.** `cargo test -p codedb-memory belief_log::tests`.

6. **Commit.** `feat(memory): add append-only content-addressed belief log (<store>/beliefs)`

---

## Task 4: serve-shaped Belief plain-data types (codedb-context)

Plain-data copies so `codedb-context` gains **no** dependency on `codedb-memory` (the `advisory.rs`/`FreshnessTag` precedent).

**Files**
- Create/Test: `/path/to/codedb/crates/codedb-context/src/beliefs.rs`
- Modify: `/path/to/codedb/crates/codedb-context/src/lib.rs`

**Steps**

1. **Register the module.** In `crates/codedb-context/src/lib.rs`, add `pub mod beliefs;` (after `pub mod advisory;`).

2. **Write the failing test.** Create `crates/codedb-context/src/beliefs.rs`:
```rust
#[cfg(test)]
mod tests {
    use super::*;
    use codedb_store::Hash;

    #[test]
    fn belief_round_trips_serde() {
        let b = Belief {
            kind: BeliefKind::EdgeContract,
            claim: "record() is the only writer of ChangeFacts".into(),
            anchor_symbols: vec![Hash::of(b"record")],
            tier: Tier::TestVerified,
            status: BeliefStatus::Fresh,
            est_tokens: 12,
        };
        let json = serde_json::to_string(&b).expect("serialize");
        let back: Belief = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, b);
        // Tier/status serialize by variant name (matches FreshnessTag precedent).
        assert!(json.contains("TestVerified"));
        assert!(json.contains("Fresh"));
    }
}
```

3. **Run — expect FAIL.** `cargo test -p codedb-context beliefs::tests` → fails (types undefined).

4. **Implement.** Prepend the module body:
```rust
//! Plain-data belief types carried on the packet for phase-P0.
//!
//! `codedb-context` has no dependency on `codedb-memory`; these are pure serde
//! copies of `codedb_memory::belief::{Belief, BeliefKind, Tier, BeliefStatus}`
//! that `codedb-memory` builds and passes in via [`crate::packet::TaskRequest`].

use codedb_store::Hash;
use serde::{Deserialize, Serialize};

/// Serve-shaped copy of `codedb_memory::belief::BeliefKind`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeliefKind {
    /// Syntactic structure fact (T0).
    Structure,
    /// Task-intent → edited-symbol-set anchor.
    IntentAnchor,
    /// What/why a symbol does.
    SymbolNote,
    /// A caller-relies-on / callee-promises edge contract.
    EdgeContract,
    /// A property/invariant.
    Constraint,
    /// A failure class anchored to its catching test.
    FailureFact,
}

/// Serve-shaped copy of the trust tier (`T0`..`T3`).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tier {
    /// T0 STRUCTURE — served as fact.
    Structure,
    /// T1 TEST-VERIFIED — served as fact.
    TestVerified,
    /// T2 CORROBORATED — served as hint.
    Corroborated,
    /// T3 LLM-ASSERTED — served as hint.
    LlmAsserted,
}

/// Serve-shaped copy of the freshness status.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeliefStatus {
    /// Servable as truth.
    Fresh,
    /// Withheld from the truth slice.
    Stale,
    /// Permanently retired.
    Killed,
}

/// A belief carried on the [`crate::packet::ContextPacket`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Belief {
    /// The kind of claim.
    pub kind: BeliefKind,
    /// The human-readable claim.
    pub claim: String,
    /// Anchored symbol ids.
    pub anchor_symbols: Vec<Hash>,
    /// The trust tier.
    pub tier: Tier,
    /// The freshness status re-derived at serve time.
    pub status: BeliefStatus,
    /// Estimated token cost of the rendered claim (`claim.len().div_ceil(4)`); carried for later phases.
    pub est_tokens: u32,
}
```
> VERIFIED: `codedb-context` already depends on `codedb-store` (Hash) and `serde`/`serde_json` (`Cargo.toml:8,13,14`) and does NOT depend on `codedb-memory`. `Hash` derives `Serialize`+`Deserialize` (`hash.rs:5`), so the round-trip compiles (it serializes as a 32-element byte array, matching the existing `AdvisoryCandidate.symbol` round-trip). No `postcard` needed here.

5. **Run — expect PASS.** `cargo test -p codedb-context beliefs::tests`.

6. **Commit.** `feat(context): add plain-data serve-shaped Belief carrier (no codedb-memory dep)`

---

## Task 5: thread `beliefs` through `TaskRequest` → `ContextPacket` (codedb-context)

Adds the input field, the output field (serde-optional, byte-identity preserved), and the `context_for_task` pass-through. Then fixes every `TaskRequest`/`ContextPacket` literal.

> **Compiler is the source of truth.** The line numbers below are a *pre-edit* checklist captured from the live tree. Adding fields to the two struct definitions in `packet.rs` will shift the in-file test literals (`packet.rs:211`/`:283`) downward. Do NOT hand-edit by line number — run `cargo build --workspace` and fix each `E0063: missing field beliefs` the compiler reports. The list confirms *how many* sites and *which files* to expect (30 `TaskRequest` literals + 13 `ContextPacket` literals; note a raw grep for `TaskRequest {` also matches 4 `fn … -> TaskRequest {` signature lines that need no field).

**Files**
- Modify/Test: `/path/to/codedb/crates/codedb-context/src/packet.rs`
- Modify: `/path/to/codedb/crates/codedb-context/src/context.rs`
- Modify (literals): the 30 `TaskRequest {` + 13 `ContextPacket {` sites listed below.

**Steps**

1. **Write the failing byte-identity + presence tests** in `crates/codedb-context/src/packet.rs` `mod tests`:
```rust
    #[test]
    fn beliefs_empty_packet_has_no_beliefs_key() {
        // Reuse the existing minimal packet; beliefs default to empty ⇒ no JSON key.
        let json = serde_json::to_string(&minimal_packet()).expect("serialize");
        assert!(
            !json.contains("\"beliefs\""),
            "empty beliefs must produce no 'beliefs' key; got: {json}"
        );
    }

    #[test]
    fn packet_with_beliefs_gains_beliefs_key() {
        use crate::beliefs::{Belief, BeliefKind, BeliefStatus, Tier};
        let mut p = minimal_packet();
        p.beliefs = vec![Belief {
            kind: BeliefKind::SymbolNote,
            claim: "c".into(),
            anchor_symbols: vec![Hash::of(b"s")],
            tier: Tier::TestVerified,
            status: BeliefStatus::Fresh,
            est_tokens: 1,
        }];
        let json = serde_json::to_string(&p).expect("serialize");
        assert!(json.contains("\"beliefs\""), "Some(beliefs) must add the key");
        assert!(json.contains("TestVerified"));
    }
```
The two in-module `ContextPacket { … }` literals — `minimal_packet()` (`packet.rs:211`) and `p_with_none` (`packet.rs:283`) — must gain `beliefs: vec![],` so this test module compiles once the field is added in step 4 (these two are also in the step-6 checklist).

2. **Run — expect FAIL.** `cargo test -p codedb-context beliefs_empty_packet_has_no_beliefs_key` → fails to compile: `ContextPacket has no field named beliefs`.

3. **Implement the input field.** In `packet.rs`, at the end of `TaskRequest` (after `pub reclaim_mem: bool,`):
```rust
    /// Beliefs to carry on the resulting packet (built + freshness-stamped by
    /// `codedb-memory`).  Metadata-only in P0: they do not consume `token_budget`.
    pub beliefs: Vec<crate::beliefs::Belief>,
```

4. **Implement the output field.** At the end of `ContextPacket` (after `pub mem_used_tokens: u32,`):
```rust
    /// Beliefs carried with this packet, each with a re-derived tier + freshness.
    ///
    /// Empty (and absent from JSON) when no beliefs were served.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub beliefs: Vec<crate::beliefs::Belief>,
```

5. **Wire the pass-through.** In `crates/codedb-context/src/context.rs`, in the final `Ok(ContextPacket { … })` assembly (`context.rs:130`, step 7), add as the last field:
```rust
        beliefs: req.beliefs.clone(),
```

6. **Fix every literal (compiler-driven).** `cargo build -p codedb-context` then `cargo build --workspace` emits `E0063: missing field beliefs`. Add `beliefs: vec![],` to each **`TaskRequest {`** literal:
   - `crates/codedb-context/src/context.rs:221` (`base_req`), `:332` (`exact_req`)
   - `crates/codedb-context/src/pack.rs:546` (`req_with_budget`), `:900`, `:912`, `:969`, `:980`
   - `crates/codedb-context/src/rank.rs:349` (`base_req`), `:565`, `:640`
   - `crates/codedb-context/src/seed.rs:374,436,481,517,551,598,650,724,802`
   - `crates/codedb-context/tests/properties.rs:153,229,364,418`
   - `crates/codedb-memory/src/context_memory.rs:356` (`augmented_req`), `:760`, `:901`
   - `crates/codedb-memory/src/gate/longitudinal.rs:226`
   - `crates/codedb-bench/src/codedb_arm.rs:79`
   - `crates/codedb/src/main.rs:1320`, `crates/codedb/src/storyline_b.rs:614`

   and add `beliefs: vec![],` to each **`ContextPacket {`** literal (skip the assembly at `context.rs:130`, already done in step 5):
   - `crates/codedb-context/src/packet.rs:211` (`minimal_packet`), `:283` (`p_with_none`)
   - `crates/codedb-barrier/src/barrier.rs:399`, `packet_view.rs:154`, `stale.rs:213`, `stale.rs:357`, `tests/gate_properties.rs:117`
   - `crates/codedb-bench/src/metrics.rs:439`, `tests/connection_wiring.rs:171`
   - `crates/codedb-freshsim/src/sim.rs:199`
   - `crates/codedb-memory/src/record.rs:364`
   - `crates/codedb/src/main.rs:847`
> Note: `augmented_req` (`context_memory.rs:356`) is built with explicit fields; add `beliefs: base_req.beliefs.clone(),` there so the memory path preserves any inbound beliefs.

7. **Run — expect PASS.** `cargo test -p codedb-context` (the existing `determinism` and `memory_none_packet_is_byte_identical_to_v1_baseline` stay green because empty beliefs are skipped from JSON) then `cargo build --workspace`.

8. **Commit.** `feat(context): thread beliefs through TaskRequest and ContextPacket (serde-optional, byte-identical when empty)`

---

## Task 6: belief selection, presence-based freshness, and the serve bridge (codedb-memory)

**Files**
- Create/Test: `/path/to/codedb/crates/codedb-memory/src/belief_context.rs`
- Modify: `/path/to/codedb/crates/codedb-memory/src/lib.rs`

**Steps**

1. **Register the module.** In `lib.rs`, add `pub mod belief_context;` beside the other belief modules.

2. **Write the failing unit tests.** Create `crates/codedb-memory/src/belief_context.rs` with the test module (reuses the extract→resolve→index fixture shape from `context.rs`/`record.rs`):
```rust
#[cfg(test)]
mod tests {
    use super::*;
    use crate::belief::{
        Belief, BeliefAnchor, BeliefFreshness, BeliefKind, BeliefMode, BeliefProvenance,
        BeliefStatus, FreshnessSource, Tier,
    };
    use codedb_extract::extract_commit;
    use codedb_query::index::Indexes;
    use codedb_resolve::{resolve_snapshot, ResolveOpts};
    use codedb_store::{read_current, Hash, ObjectStore};
    use std::process::Command;

    fn build_ix() -> (tempfile::TempDir, Indexes) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/record.rs"), b"pub fn record() {}\n").expect("w");
        std::fs::write(repo.join("src/lib.rs"), b"pub mod record;\n").expect("w");
        let git = |a: &[&str]| {
            assert!(Command::new("git").arg("-C").arg(&repo).args(a).status().expect("git").success());
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@e.com"]);
        git(&["config", "user.name", "T"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "init"]);
        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(&store, ResolveOpts { strict: false, test_depth: 2 }).expect("resolve");
        let os = ObjectStore::open(&store).expect("open");
        let root = read_current(&store).expect("read_current");
        let ix = Indexes::build(&os, root).expect("build ix");
        (tmp, ix)
    }

    fn belief_on(sym: Hash, source: FreshnessSource, status: BeliefStatus) -> Belief {
        let anchor = BeliefAnchor { symbols: vec![sym], edge: None, test: None };
        let belief_id = Belief::compute_belief_id(&BeliefKind::SymbolNote, "claim", &anchor);
        Belief {
            belief_id,
            kind: BeliefKind::SymbolNote,
            claim: "claim".into(),
            anchor,
            tier: Tier::TestVerified,
            freshness: BeliefFreshness { source, stamp: Hash::of(b"s"), status },
            provenance: BeliefProvenance { task_id: "t".into(), mode: BeliefMode::OneShot, seen_count: 1 },
        }
    }

    #[test]
    fn live_status_fresh_when_anchor_present() {
        let (_tmp, ix) = build_ix();
        let record_sym = *ix.by_name.get("record").and_then(|v| v.first()).expect("record");
        let b = belief_on(record_sym, FreshnessSource::AnchorHash, BeliefStatus::Fresh);
        assert_eq!(belief_live_status(&b, &ix), BeliefStatus::Fresh);
    }

    #[test]
    fn live_status_stale_when_anchor_absent() {
        let (_tmp, ix) = build_ix();
        let b = belief_on(Hash::of(b"ghost"), FreshnessSource::AnchorHash, BeliefStatus::Fresh);
        assert_eq!(
            belief_live_status(&b, &ix),
            BeliefStatus::Stale,
            "an absent anchor symbol must fail-close to Stale"
        );
    }

    #[test]
    fn killed_stays_killed() {
        let (_tmp, ix) = build_ix();
        let record_sym = *ix.by_name.get("record").and_then(|v| v.first()).expect("record");
        let b = belief_on(record_sym, FreshnessSource::AnchorHash, BeliefStatus::Killed);
        assert_eq!(belief_live_status(&b, &ix), BeliefStatus::Killed);
    }

    #[test]
    fn select_filters_by_anchor_seed_intersection() {
        let (_tmp, ix) = build_ix();
        let record_sym = *ix.by_name.get("record").and_then(|v| v.first()).expect("record");
        let hit = belief_on(record_sym, FreshnessSource::AnchorHash, BeliefStatus::Fresh);
        let miss = belief_on(Hash::of(b"other"), FreshnessSource::AnchorHash, BeliefStatus::Fresh);
        let beliefs = vec![hit.clone(), miss];
        let seeds: std::collections::HashSet<Hash> = std::iter::once(record_sym).collect();
        let sel = select_beliefs_for_seeds(&beliefs, &seeds);
        assert_eq!(sel.len(), 1);
        assert_eq!(sel[0].belief_id, hit.belief_id);
    }
}
```

3. **Run — expect FAIL.** `cargo test -p codedb-memory belief_context::tests` → fails (functions undefined).

4. **Implement.** Prepend the module body. (Note the deliberate double `Indexes::build`: this bridge builds one index for seed-resolution + freshness, then `context_for_task` builds its own internally — the exact same duplication `context_for_task_with_memory` already carries. Correct-but-not-minimal; a shared-Indexes refactor is deferred.)
```rust
//! Serve bridge: select stored beliefs for a task's seeds, re-derive their
//! freshness against the live snapshot, and carry them on the packet.
//!
//! Layer-clean: builds `codedb_context::beliefs::Belief` values (plain data) and
//! injects them through `TaskRequest::beliefs`, exactly as `context_memory.rs`
//! injects `MemoryFragment`s.
//!
//! # P0 freshness (presence-based)
//!
//! For `FreshnessSource::AnchorHash`, a belief is `Fresh` iff every anchored
//! symbol id is still present in the live `Indexes` (a moved/removed symbol gets a
//! new `SymbolFact::id`, so the old anchor id disappears ⇒ `Stale`, fail-closed).
//! `FreshnessSource::TestPass` trusts the stored status (test execution is P2/P3).
//! `Killed` is absorbing.

use std::collections::HashSet;

use codedb_context::context::context_for_task;
use codedb_context::packet::{ContextPacket, TaskRequest};
use codedb_query::index::Indexes;
use codedb_store::{Hash, ObjectStore, StoreError};

use crate::belief::{Belief, BeliefKind, BeliefStatus, FreshnessSource, Tier};

/// Re-derive a belief's freshness status against the live index (P0: presence-based).
#[must_use]
pub fn belief_live_status(belief: &Belief, ix: &Indexes) -> BeliefStatus {
    if belief.freshness.status == BeliefStatus::Killed {
        return BeliefStatus::Killed;
    }
    match belief.freshness.source {
        FreshnessSource::AnchorHash => {
            let all_present = !belief.anchor.symbols.is_empty()
                && belief.anchor.symbols.iter().all(|h| ix.symbols.contains_key(h));
            if all_present {
                BeliefStatus::Fresh
            } else {
                BeliefStatus::Stale
            }
        }
        FreshnessSource::TestPass => belief.freshness.status,
    }
}

/// Select beliefs whose anchor intersects the seed-symbol set. Deterministic
/// order (sorted by `belief_id`).
#[must_use]
pub fn select_beliefs_for_seeds<'a>(
    beliefs: &'a [Belief],
    seeds: &HashSet<Hash>,
) -> Vec<&'a Belief> {
    let mut sel: Vec<&Belief> = beliefs
        .iter()
        .filter(|b| b.anchor.symbols.iter().any(|h| seeds.contains(h)))
        .collect();
    sel.sort_by(|a, b| a.belief_id.cmp(&b.belief_id));
    sel
}

fn map_kind(k: BeliefKind) -> codedb_context::beliefs::BeliefKind {
    use codedb_context::beliefs::BeliefKind as C;
    match k {
        BeliefKind::Structure => C::Structure,
        BeliefKind::IntentAnchor => C::IntentAnchor,
        BeliefKind::SymbolNote => C::SymbolNote,
        BeliefKind::EdgeContract => C::EdgeContract,
        BeliefKind::Constraint => C::Constraint,
        BeliefKind::FailureFact => C::FailureFact,
    }
}

fn map_tier(t: Tier) -> codedb_context::beliefs::Tier {
    use codedb_context::beliefs::Tier as C;
    match t {
        Tier::Structure => C::Structure,
        Tier::TestVerified => C::TestVerified,
        Tier::Corroborated => C::Corroborated,
        Tier::LlmAsserted => C::LlmAsserted,
    }
}

fn map_status(s: BeliefStatus) -> codedb_context::beliefs::BeliefStatus {
    use codedb_context::beliefs::BeliefStatus as C;
    match s {
        BeliefStatus::Fresh => C::Fresh,
        BeliefStatus::Stale => C::Stale,
        BeliefStatus::Killed => C::Killed,
    }
}

/// Project a stored belief + its live status into the serve-shaped carrier.
#[must_use]
pub fn to_context_belief(b: &Belief, status: BeliefStatus) -> codedb_context::beliefs::Belief {
    codedb_context::beliefs::Belief {
        kind: map_kind(b.kind),
        claim: b.claim.clone(),
        anchor_symbols: b.anchor.symbols.clone(),
        tier: map_tier(b.tier),
        status: map_status(status),
        est_tokens: (b.claim.len() as u32).div_ceil(4),
    }
}

/// Build a context packet that carries the beliefs anchored to the task's seeds.
///
/// Fail-closed: `Killed` beliefs are withheld entirely; every served belief's
/// status is re-derived against the live snapshot (never trusted from storage
/// for `AnchorHash` sources).
///
/// # Errors
/// Returns [`StoreError`] if the structural store cannot be read.
pub fn context_for_task_with_beliefs(
    os: &ObjectStore,
    root: Hash,
    base_req: &TaskRequest,
    beliefs: &[Belief],
) -> Result<ContextPacket, StoreError> {
    let ix = Indexes::build(os, root)?;

    // Resolve seed symbols exactly as context_for_task_with_memory does.
    let seed_symbols: HashSet<Hash> = base_req
        .explicit_symbols
        .iter()
        .flat_map(|name| {
            let by_path: &[Hash] = ix.by_name_path.get(name.as_str()).map(Vec::as_slice).unwrap_or(&[]);
            let by_name: &[Hash] = ix.by_name.get(name.as_str()).map(Vec::as_slice).unwrap_or(&[]);
            by_path.iter().chain(by_name.iter()).copied()
        })
        .collect();

    let served: Vec<codedb_context::beliefs::Belief> = select_beliefs_for_seeds(beliefs, &seed_symbols)
        .into_iter()
        .filter_map(|b| {
            let status = belief_live_status(b, &ix);
            if status == BeliefStatus::Killed {
                None
            } else {
                Some(to_context_belief(b, status))
            }
        })
        .collect();

    let augmented_req = TaskRequest {
        beliefs: served,
        ..base_req.clone()
    };
    context_for_task(os, root, &augmented_req)
}
```
> VERIFIED: `Indexes` exposes public `symbols: HashMap<Hash, SymbolFact>`, `by_name`/`by_name_path: HashMap<String, Vec<Hash>>` (`index.rs:72/74/76`) — the seed-resolution block is copied verbatim from `context_memory.rs:324-342`. `TaskRequest` is `#[derive(Clone)]` (`packet.rs:12`), so `..base_req.clone()` is valid. `codedb_context::context::context_for_task` / `packet::{ContextPacket,TaskRequest}` are public (`lib.rs:6,9`); `codedb-memory` already depends on `codedb-context`, `codedb-query`, `codedb-store` (`Cargo.toml:11-18`). `Indexes::build → Result<_, StoreError>` and `context_for_task → Result<_, StoreError>`, so `?` propagates without conversion.

5. **Run — expect PASS.** `cargo test -p codedb-memory belief_context::tests`.

6. **Commit.** `feat(memory): add belief serve bridge with presence-based freshness (fail-closed Killed/Stale)`

---

## Task 7 (KILL-METRIC): end-to-end belief round-trip (codedb-memory)

**Files**
- Create/Test: `/path/to/codedb/crates/codedb-memory/tests/belief_round_trip.rs`

**Steps**

1. **Write the kill-metric test.**
```rust
//! P0 KILL-METRIC: a belief round-trips write → anchor → serve with the correct
//! tier + freshness, and a co-anchored Killed belief is withheld (fail-closed).

use codedb_context::beliefs::{BeliefStatus as CStatus, Tier as CTier};
use codedb_context::packet::TaskRequest;
use codedb_extract::extract_commit;
use codedb_memory::belief::{
    Belief, BeliefAnchor, BeliefFreshness, BeliefKind, BeliefMode, BeliefProvenance, BeliefStatus,
    FreshnessSource, Tier,
};
use codedb_memory::belief_context::context_for_task_with_beliefs;
use codedb_memory::belief_log::{append_belief, load_beliefs};
use codedb_query::index::Indexes;
use codedb_resolve::{resolve_snapshot, Confidence, ResolveOpts};
use codedb_store::{read_current, Hash, ObjectStore};
use std::process::Command;

fn git(repo: &std::path::Path, args: &[&str]) {
    assert!(
        Command::new("git").arg("-C").arg(repo).args(args).status().expect("git").success(),
        "git {args:?} failed"
    );
}

#[test]
fn belief_round_trips_write_anchor_serve_with_correct_tier_and_freshness() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let store = tmp.path().join("store");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir");
    std::fs::write(repo.join("src/record.rs"), b"pub fn record() {}\n").expect("w");
    std::fs::write(repo.join("src/lib.rs"), b"pub mod record;\n").expect("w");
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "t@e.com"]);
    git(&repo, &["config", "user.name", "T"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    extract_commit(&repo, "HEAD", &store).expect("extract");
    resolve_snapshot(&store, ResolveOpts { strict: false, test_depth: 2 }).expect("resolve");
    let os = ObjectStore::open(&store).expect("open");
    let root = read_current(&store).expect("read_current");
    let ix = Indexes::build(&os, root).expect("build ix");

    let record_sym = *ix.by_name.get("record").and_then(|v| v.first()).expect("record symbol");

    // -- WRITE + ANCHOR: a T1 belief anchored to `record`, and a Killed belief on the same anchor.
    // NOTE: tier ⟂ freshness-source. A T1 (TestVerified) belief may legitimately carry an
    // AnchorHash freshness source in P0 (real test re-run is P3); presence re-derivation is correct.
    let anchor = BeliefAnchor { symbols: vec![record_sym], edge: None, test: Some(Hash::of(b"guard")) };
    let claim = "record() writes exactly one ChangeFact per commit";
    let fresh = Belief {
        belief_id: Belief::compute_belief_id(&BeliefKind::SymbolNote, claim, &anchor),
        kind: BeliefKind::SymbolNote,
        claim: claim.into(),
        anchor: anchor.clone(),
        tier: Tier::TestVerified,
        freshness: BeliefFreshness {
            source: FreshnessSource::AnchorHash,
            stamp: record_sym,
            status: BeliefStatus::Fresh,
        },
        provenance: BeliefProvenance { task_id: "task-1".into(), mode: BeliefMode::OneShot, seen_count: 1 },
    };
    let killed_claim = "record() panics on empty diff"; // a retired belief
    let killed_anchor = BeliefAnchor { symbols: vec![record_sym], edge: None, test: None };
    let killed = Belief {
        belief_id: Belief::compute_belief_id(&BeliefKind::FailureFact, killed_claim, &killed_anchor),
        kind: BeliefKind::FailureFact,
        claim: killed_claim.into(),
        anchor: killed_anchor,
        tier: Tier::LlmAsserted,
        freshness: BeliefFreshness {
            source: FreshnessSource::AnchorHash,
            stamp: record_sym,
            status: BeliefStatus::Killed,
        },
        provenance: BeliefProvenance { task_id: "task-0".into(), mode: BeliefMode::Correction, seen_count: 0 },
    };
    append_belief(&os, &store, &fresh).expect("append fresh").expect("first append");
    append_belief(&os, &store, &killed).expect("append killed").expect("first append");

    // -- LOAD (from the log) + SERVE.
    let beliefs = load_beliefs(&os, &store).expect("load_beliefs");
    assert_eq!(beliefs.len(), 2, "both beliefs must be in the log");

    let base_req = TaskRequest {
        text: "update record serialization".into(),
        cursor: None,
        explicit_symbols: vec!["record".into()],
        token_budget: 4000,
        confidence_floor: Confidence::Unknown,
        memory_budget: None,
        advisory_candidates: vec![],
        memory_fragments: vec![],
        reclaim_mem: false,
        beliefs: vec![],
    };

    let packet = context_for_task_with_beliefs(&os, root, &base_req, &beliefs).expect("serve");

    // -- KILL ASSERTIONS: exactly one served (Killed withheld); correct tier + freshness.
    assert_eq!(
        packet.beliefs.len(),
        1,
        "the Killed belief must be withheld; only the Fresh belief is served"
    );
    let served = &packet.beliefs[0];
    assert_eq!(served.claim, claim);
    assert_eq!(served.tier, CTier::TestVerified, "tier must round-trip as T1");
    assert_eq!(served.status, CStatus::Fresh, "freshness must be re-derived as Fresh (anchor present)");
    assert!(
        served.anchor_symbols.contains(&record_sym),
        "served belief must carry the record anchor"
    );

    // Determinism: a second serve is byte-identical.
    let p2 = context_for_task_with_beliefs(&os, root, &base_req, &beliefs).expect("serve 2");
    assert_eq!(
        serde_json::to_string(&packet).expect("serialize packet"),
        serde_json::to_string(&p2).expect("serialize packet 2"),
        "belief-carrying serve must be deterministic"
    );
}
```
> VERIFIED: every import path exists on the live tree — `codedb_resolve::{resolve_snapshot, Confidence, ResolveOpts}`, `codedb_store::{read_current, Hash, ObjectStore}`, `codedb_extract::extract_commit`, `codedb_query::index::Indexes`, `codedb_context::{packet::TaskRequest, beliefs::{...}}` (this is exactly the fixture set `context.rs` tests use). `Confidence::Unknown` is a real variant. This integration test file is a separate crate root, so it may use `serde_json` (a normal `codedb-memory` dep) and `.expect()`; it does not inherit the lib's `#![deny(clippy::unwrap_used)]`.

2. **Run — expect PASS** (all P0 machinery now in place): `cargo test -p codedb-memory --test belief_round_trip`.

3. **Verify the negative (freshness fail-closed) is exercised** — the `Killed`-withheld assertion plus the presence-based `Fresh` derivation (and the sister `live_status_stale_when_anchor_absent` unit test from Task 6) together prove "correct tier+freshness." No extra code.

4. **Commit.** `test(memory): P0 kill-metric — belief round-trips write→anchor→serve with correct tier+freshness`

---

## Task 8 (operability): CLI `--beliefs` serve flag (codedb)

Optional but recommended: surface the round-trip on the `context` subcommand so beliefs at `<store>/beliefs` are served.

**Files**
- Modify: `/path/to/codedb/crates/codedb/src/main.rs`

**Steps**

1. **Add the flag to the `Cmd::Context` command variant.** The variant is defined near `main.rs:133` (its `no_memory: bool` field is at ~`:153`) and destructured at `main.rs:1288-1299` (`store, task, symbols, cursor, budget, min_confidence, no_memory, mem_budget, cc_k, now`). Add a clap bool field to the DEFINITION mirroring `no_memory`:
```rust
        /// Serve beliefs from `<store>/beliefs` alongside the structural packet.
        #[arg(long)]
        beliefs: bool,
```
and add `beliefs,` to the destructuring at `main.rs:1288-1299`.

2. **Route through the belief bridge.** Add to the existing `use codedb_memory::{ … }` block at the top of `main.rs` (it already pulls in `context_memory::context_for_task_with_memory`):
```rust
    belief_context::context_for_task_with_beliefs,
    belief_log::load_beliefs,
```
Then branch **before** the existing `no_memory` branch (the `let packet = if no_memory { … }` at `main.rs:1332-1351`) so beliefs takes priority. Fail-closed: propagate a corrupt/unreadable belief log rather than silently swallowing it (`main` returns `anyhow::Result`, and `MemoryError` implements `std::error::Error + Send + Sync`, so `?` converts cleanly):
```rust
            let packet = if beliefs {
                let loaded = load_beliefs(&os, &store)
                    .with_context(|| format!("load beliefs from {}", store.display()))?;
                context_for_task_with_beliefs(&os, root, &base_req, &loaded)
                    .with_context(|| "context_for_task_with_beliefs failed")?
            } else if no_memory {
                context_for_task(&os, root, &base_req).with_context(|| "context_for_task failed")?
            } else {
                // ... unchanged memory branch (effective_mb + load_memory_view match) ...
            };
```
> VERIFIED: `base_req` (`main.rs:1320`) already carries `beliefs: vec![],` after Task 5; `store: PathBuf` and `os`/`root` are in scope (`main.rs:1300-1303`); the codedb binary already depends on `codedb-memory` (it imports `context_memory`/`load_memory_view`). `--beliefs` is intentionally mutually exclusive with the memory path in P0 (belief branch first). Note this is `unwrap`-free, so it is unaffected by any binary-crate `unwrap_used` deny.

3. **Run — expect PASS.** `cargo build -p codedb` then a smoke check:
```
cargo run -p codedb -- context --store <store> --task "update record serialization" --symbols record --beliefs
```
(with a store that has a `beliefs` log, the JSON now includes a `"beliefs"` array; without one, the array is empty ⇒ absent ⇒ output byte-identical to before).

4. **Commit.** ``feat(cli): add `context --beliefs` to serve beliefs from the belief log``

---

## Phase close-out

- **`just check`** (the codedb standalone equivalent of `cargo xtask check`) must be green. It runs:
  ```
  cargo fmt --all -- --check
  cargo clippy --all-targets --all-features -- -D warnings
  cargo test --all
  ```
  Watch for:
  - `deny(clippy::unwrap_used)` in the two libraries (`codedb-context/src/lib.rs:3`, `codedb-memory/src/lib.rs:16`, both `not(test)`-gated): belief code uses `.expect(...)` only in infallible postcard paths, matching the `change_fact.rs` precedent — `expect` is allowed; `unwrap` is not. All new library non-test code above is `unwrap`-free.
  - `-D warnings` promotes the workspace `missing_docs = "warn"` lint (root `Cargo.toml:38-39`) to an error, so **every** new `pub` item must be documented (all are). It also fails on any clippy nit (unused import, needless clone, …) across `--all-targets`; keep imports tight.
- **Byte-identity guard:** the pre-existing `packet.rs::memory_none_packet_is_byte_identical_to_v1_baseline` and `tests/properties.rs::determinism` must still pass — they do, because `beliefs: Vec::is_empty()` is skipped from JSON. Add nothing that changes existing key order (the new `beliefs` field is declared last on `ContextPacket`, after `mem_used_tokens`).
- **Governance:** all four edited crates (`codedb-store`, `codedb-memory`, `codedb-context`, `codedb`) already have an `AGENTS.md` charter (verified present on the live tree), so the create-first hook permits the new modules (the hook only blocks when a crate's charter is missing, not per-file).

**Deliverable of P0:** `FactKind::Belief=8` + the immutable `Belief` record (kind / claim / anchor{symbols|edge, test?} / tier T0–T3 / freshness{source, stamp, status} / provenance{task_id, mode, seen_count}) with an append-only belief log, plus `TaskRequest.beliefs`/`ContextPacket.beliefs` plumbing and a fail-closed presence-based serve bridge — proven by the kill-metric round-trip test. P1 (blast-radius) and P3 (real v2-lattice / test-transitive freshness + promotion/demotion/kill) build directly on these types; P6 wires the served-vs-cold belief path into `codedb-bench`.

Files created/modified are all under `/path/to/codedb/crates/{codedb-store,codedb-memory,codedb-context,codedb}/`.


---

# P1 — Blast-radius: exact bidirectional frontier served for step c

**Goal.** Given the edit-site seed symbol(s), serve a deterministic, exact, transitive-bounded blast-radius frontier — inbound callers UP (the blast direction) and outbound deps DOWN, each with its exact edge chain and confidence — as a new byte-compatible `ContextPacket.frontier` section, and wire a falsifiable frontier-coverage kill-metric into `codedb-bench`.

**Depends on.** P0 packet plumbing (the `#[serde(default, skip_serializing_if=…)]` byte-identity precedent already live for `memory`/`view_header` — verified at `packet.rs:171-182`); `graph-facts` substrate (`codedb-query::index::Indexes` bidirectional `edges_in`/`edges_out`, verified `HashMap<Hash, Vec<EdgeRef>>` at `index.rs:85-87`; `codedb-resolve::{EdgeKind,Confidence,Endpoint}`, verified `edge.rs:10-71`); `context-serve` (`codedb-context::{context,expand,packet,seed}`); `bench-gate` (`codedb-bench::{metrics,report,run,codedb_arm,gate}`). No new crate dependency: `codedb-context` already depends on `codedb-query`/`codedb-resolve`/`codedb-store`.

**Kill-metric (wired to codedb-bench).** Deterministic (MockEditor-admissible, hash-pinned) **frontier blast-coverage**: on a change task, `frontier_surfaced` is `true` iff the served frontier contains ≥1 symbol in a ground-truth-changed file that the whole-file grep baseline never read. Aggregated per arm into `ArmAggregate.frontier_surfacing_count`, gated on Medium+Large tasks by a new pre-registered `DecisionThresholds.frontier_surface_frac_min` (default 0.20), exactly mirroring the existing `connection_frac` criterion (verified `gate.rs:417-453`).

**Why a separate metric from `connection_surfaced`.** `connection_surfaced` (`metrics.rs:170`) reads `packet.items` — the token-budget-limited packed set. `frontier_surfaced` reads `packet.frontier` — the **un-budgeted** blast-radius section. The frontier can expose a cross-file impacted symbol that never fit into the packed items under budget pressure, so `frontier_surfaced` can be `true` where `connection_surfaced` is `false`. It measures precisely the P1 deliverable (the blast section), independent of packing budget.

**Honest scope of the P1 gate.** The model-gated "served-vs-cold reduces silent regressions/rework" pass-rate metric requires the temp-0 real editor AND a served/warm arm that does **not exist** in `codedb-bench` today (`build_parent_snapshot` always cold-rebuilds; there is no warm index; codedb-bench does not depend on codedb-freshness/view/overlay). That true d/e/f cost+safety metric is explicitly **deferred to P6's validation harness**. `frontier_surfaced` is a *retrieval-shaped proxy* — it proves the blast section exposes impact the baseline misses, not (by itself) that d/e/f get cheaper/safer. That final proof is P6's.

**Files.**
- Create: `crates/codedb-context/src/frontier.rs`
- Modify: `crates/codedb-context/src/lib.rs` (register module)
- Modify: `crates/codedb-context/src/packet.rs` (`TaskRequest.want_frontier`, `ContextPacket.frontier`, `FlagKind::FrontierTruncated`; + two test literals)
- Modify: `crates/codedb-context/src/context.rs` (compute + assemble frontier + truncation flag; + `base_req()` test literal)
- Modify: `crates/codedb-context/tests/properties.rs` (frontier determinism; + 4 `TaskRequest` literals)
- Modify: `crates/codedb-bench/src/metrics.rs` (`frontier_surfaced`; + `make_minimal_packet` literal)
- Modify: `crates/codedb-bench/src/codedb_arm.rs` (`want_frontier: true`)
- Modify: `crates/codedb-bench/src/report.rs` (`PerTaskRecord.frontier_surfaced`, `ArmAggregate.frontier_surfacing_count`, `arm_aggregate`, `make_record` helper)
- Modify: `crates/codedb-bench/src/run.rs` (per-task wiring; import)
- Modify: `crates/codedb-bench/src/gate.rs` (`DecisionThresholds.frontier_surface_frac_min` + criterion + `make_per_task`/`passing_report` helpers)
- Modify: `crates/codedb-bench/tests/run_smoke.rs` (assert new field/aggregate)

**Cross-crate mechanical literal updates (UNAVOIDABLE — Rust struct literals require every field even when serde-defaulted).** Adding a field to `TaskRequest` and `ContextPacket` breaks every full struct literal workspace-wide. These are enumerated exactly in Tasks 6 and 7 and touch: `codedb-context`, `codedb-bench`, `codedb-barrier`, `codedb-memory`, `codedb-freshsim`, and the `codedb` CLI. **Consequence: `cargo test -p codedb-context` is a FALSE-GREEN gate** — it does not compile the downstream crates, so the workspace can be broken while that command passes. Tasks 6/7 must verify with a workspace build.

---

## Task 1: Frontier data model (plain-data serde types)

**Files.** Create: `crates/codedb-context/src/frontier.rs`. Modify: `crates/codedb-context/src/lib.rs`.

### Steps

**1. Write the test.** Create `crates/codedb-context/src/frontier.rs` with the types + a round-trip test. (This is a foundation task: there is no red stage — the test passes as soon as the module compiles and is registered.)

```rust
//! Blast-radius frontier: exact bidirectional transitive dependency set of the
//! edit-site seeds, tagged by direction, served as a `ContextPacket` section.
//!
//! `Upstream` = inbound callers/referrers (who-relies-on-this — the blast
//! direction). `Downstream` = outbound dependencies (what-this-relies-on).

use serde::{Deserialize, Serialize};

use codedb_resolve::Confidence;
use codedb_store::Hash;

use crate::packet::{EdgeStep, SeedTrace};

/// Direction of a frontier item relative to the edit-site seeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrontierDirection {
    /// Inbound: a symbol that (transitively) calls/references a seed.
    ///
    /// This is the blast direction — changing a seed can break these.
    Upstream,
    /// Outbound: a symbol a seed (transitively) depends on.
    Downstream,
}

/// One symbol on the blast-radius frontier, with its exact edge chain.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FrontierItem {
    /// Content-addressed identity of the frontier symbol.
    pub symbol: Hash,
    /// Fully-qualified name path.
    pub name_path: String,
    /// Repo-relative file path of the frontier symbol (empty if unresolved).
    pub file: String,
    /// Direction of this item relative to the seeds.
    pub direction: FrontierDirection,
    /// Hops from the nearest seed (1 = direct neighbour).
    pub depth: u32,
    /// Weakest edge confidence along the path from the seed (fail-closed floor).
    pub min_confidence: Confidence,
    /// Exact edge chain from a seed that justifies this item.
    pub why: Vec<EdgeStep>,
}

/// Result of one frontier computation.
#[derive(Clone, Debug)]
pub struct Frontier {
    /// Frontier items, deterministically ordered.
    pub items: Vec<FrontierItem>,
    /// `true` when the global item cap fired and symbols were suppressed.
    pub truncated: bool,
}

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_resolve::EdgeKind;

    #[test]
    fn frontier_item_round_trips_serde() {
        let sym = Hash::of(b"caller");
        let item = FrontierItem {
            symbol: sym,
            name_path: "crate::a::caller".into(),
            file: "src/a.rs".into(),
            direction: FrontierDirection::Upstream,
            depth: 1,
            min_confidence: Confidence::Exact,
            why: vec![EdgeStep {
                from: Hash::of(b"target"),
                kind: EdgeKind::Calls,
                confidence: Confidence::Exact,
            }],
        };
        let json = serde_json::to_string(&item).expect("serialize");
        let back: FrontierItem = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.symbol, item.symbol);
        assert_eq!(back.name_path, item.name_path);
        assert_eq!(back.direction, item.direction);
        assert_eq!(back.depth, item.depth);
        assert_eq!(back.min_confidence, item.min_confidence);
        assert_eq!(back.why.len(), 1);
        assert!(json.contains("\"Upstream\""), "direction tag must serialize");
    }
}
```

> Note: `SeedTrace` is imported here (unused until Task 2). If the `#![deny(warnings)]`-style clippy in `just check` flags the unused import at this intermediate commit, either land Task 1+Task 2 together or temporarily import only `EdgeStep` in Task 1 and switch to `{EdgeStep, SeedTrace}` in Task 2. Verified: `packet.rs` exports both `EdgeStep` (`packet.rs:75`) and `SeedTrace` (`packet.rs:62`) as `pub`.

Register the module in `crates/codedb-context/src/lib.rs` (verified current contents at `lib.rs:5-13`):

```rust
pub mod advisory;
pub mod context;
pub mod expand;
pub mod frontier;
pub mod pack;
pub mod packet;
pub mod rank;
pub mod seed;

pub use seed::extract_identifiers;
```

**2. Run it.** `cargo test -p codedb-context frontier_item_round_trips_serde` → PASS. If it does not compile, the failure is the missing `pub mod frontier;` registration — add it.

**3. Implement.** Types are already written above; no further code.

**4. Verify.** `cargo test -p codedb-context frontier_item_round_trips_serde` → PASS.

**5. Commit.** `feat(context): add FrontierItem/FrontierDirection/Frontier blast-radius types`

---

## Task 2: Upstream traversal (inbound callers via `edges_in`)

**Files.** Modify: `crates/codedb-context/src/frontier.rs`.

### Steps

**1. Write the failing test.** Append to the `tests` module in `frontier.rs`. This reuses the exact fixture from `context.rs::build_two_file_fixture` (verified at `context.rs:178-218`: `src/a.rs::caller` calls `src/b.rs::target` via an `Exact` cross-file `Calls` edge):

```rust
    use codedb_extract::extract_commit;
    use codedb_query::index::Indexes;
    use codedb_resolve::{resolve_snapshot, ResolveOpts};
    use codedb_store::{read_current, ObjectStore};
    use std::process::Command;

    use crate::packet::SeedSource;

    fn git(repo: &std::path::Path, args: &[&str]) {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .status()
                .expect("git")
                .success(),
            "git {args:?} failed"
        );
    }

    /// `src/a.rs::caller` calls `src/b.rs::target` (Exact cross-file Calls edge).
    fn build_two_file_fixture() -> (tempfile::TempDir, ObjectStore, Hash) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
        std::fs::write(
            repo.join("src/a.rs"),
            b"use crate::b::target;\npub fn caller(){ target(); }\n",
        )
        .expect("write a.rs");
        std::fs::write(repo.join("src/b.rs"), b"pub fn target(){}\n").expect("write b.rs");
        std::fs::write(repo.join("src/lib.rs"), b"pub mod a;\npub mod b;\n").expect("write lib.rs");
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@e.com"]);
        git(&repo, &["config", "user.name", "T"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);
        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(&store, ResolveOpts { strict: false, test_depth: 2 }).expect("resolve");
        let root = read_current(&store).expect("read_current");
        let os = ObjectStore::open(&store).expect("open store");
        (tmp, os, root)
    }

    fn seed_for(ix: &Indexes, name: &str) -> SeedTrace {
        let id = *ix
            .by_name
            .get(name)
            .and_then(|v| v.first())
            .unwrap_or_else(|| panic!("symbol {name} not in index"));
        SeedTrace {
            symbol: id,
            name_path: ix.symbols.get(&id).map(|s| s.name_path.clone()).unwrap_or_default(),
            source: SeedSource::Explicit,
            strength: 1.0,
        }
    }

    #[test]
    fn upstream_contains_caller_of_target() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let seed = seed_for(&ix, "target");

        let front = frontier(&ix, &[seed], FRONTIER_MAX_DEPTH, FRONTIER_MAX_ITEMS, Confidence::Probable);

        let up_caller = front.items.iter().find(|fi| {
            fi.direction == FrontierDirection::Upstream && fi.name_path.contains("caller")
        });
        assert!(
            up_caller.is_some(),
            "caller must appear as an Upstream frontier item; items: {:?}",
            front.items.iter().map(|i| (&i.name_path, i.direction)).collect::<Vec<_>>()
        );
        let up_caller = up_caller.expect("checked above");
        assert_eq!(up_caller.file, "src/a.rs", "caller lives in a.rs");
        assert!(
            up_caller.why.iter().any(|s| s.kind == EdgeKind::Calls),
            "upstream justification must include a Calls edge"
        );
    }
```

> Verified fields used: `Indexes.by_name: HashMap<String, Vec<Hash>>` (`index.rs:74`), `Indexes.symbols: HashMap<Hash, SymbolFact>` (`index.rs:72`), `SymbolFact.name_path` / `.file` (per recon `facts.rs:303`), `Indexes.files: HashMap<Hash, FileFact>` and `FileFact.path` (used identically at `index.rs:128` and `run.rs:156-162`), `SeedTrace { symbol, name_path, source, strength }` (`packet.rs:62-71`), `SeedSource::Explicit` (`packet.rs:53`).

**2. Run it.** `cargo test -p codedb-context upstream_contains_caller_of_target` — expected FAIL: `frontier`, `FRONTIER_MAX_DEPTH`, `FRONTIER_MAX_ITEMS` are undefined (E0425/E0433).

**3. Implement.** In `frontier.rs`, above the `tests` module, add the imports, constants, blast-kind filter, direction ordering, single-direction `walk`, `sort_frontier`, and the public `frontier` entry point (Upstream only for now — Task 3 appends the Downstream walk):

```rust
use std::collections::{HashMap, HashSet, VecDeque};

use codedb_query::index::{EdgeRef, Indexes};
use codedb_resolve::{EdgeKind, Endpoint};

/// Maximum BFS depth from a seed (matches `expand::MAX_DEPTH`).
pub const FRONTIER_MAX_DEPTH: u32 = 2;

/// Global cap on total frontier items across both directions.
pub const FRONTIER_MAX_ITEMS: usize = 200;

/// Structural edge kinds that constitute a blast-radius dependency.
///
/// Containment/module edges (`Defines`, `ModuleContains`, `Imports`) are not
/// blast-relevant and are excluded.
fn is_blast_kind(kind: EdgeKind) -> bool {
    matches!(
        kind,
        EdgeKind::Calls | EdgeKind::References | EdgeKind::ImplementsTrait | EdgeKind::TestsCovers
    )
}

/// Stable ordering rank for a direction (Upstream — the blast direction — first).
fn dir_ord(d: FrontierDirection) -> u8 {
    match d {
        FrontierDirection::Upstream => 0,
        FrontierDirection::Downstream => 1,
    }
}

/// BFS one direction over `adjacency`, appending resolved items to `out`.
///
/// `remaining` is the shared global item budget (decremented only for newly
/// admitted symbols); when it hits zero, `truncated` is set and new symbols are
/// suppressed. Seeds are never emitted as their own frontier items.
#[allow(clippy::too_many_arguments)]
fn walk(
    ix: &Indexes,
    seed_ids: &HashSet<Hash>,
    adjacency: &HashMap<Hash, Vec<EdgeRef>>,
    direction: FrontierDirection,
    max_depth: u32,
    floor: Confidence,
    remaining: &mut usize,
    truncated: &mut bool,
    out: &mut Vec<FrontierItem>,
) {
    // best[symbol] = (depth, min_confidence, why) within THIS direction.
    let mut best: HashMap<Hash, (u32, Confidence, Vec<EdgeStep>)> = HashMap::new();
    let mut queue: VecDeque<(Hash, u32, Confidence, Vec<EdgeStep>)> = VecDeque::new();

    // Deterministic seed enqueue order (HashSet iteration is unordered).
    let mut seed_vec: Vec<Hash> = seed_ids.iter().copied().collect();
    seed_vec.sort();
    for sid in &seed_vec {
        queue.push_back((*sid, 0, Confidence::Exact, Vec::new()));
    }

    while let Some((node, depth, path_conf, why)) = queue.pop_front() {
        if depth >= max_depth {
            continue;
        }
        let empty: Vec<EdgeRef> = Vec::new();
        let edges = adjacency.get(&node).unwrap_or(&empty);
        for er in edges {
            if !is_blast_kind(er.kind) {
                continue;
            }
            // Fail-closed: below floor or Unknown edges are not traversed.
            if er.confidence == Confidence::Unknown || er.confidence < floor {
                continue;
            }
            let neighbour = match &er.other {
                Endpoint::Symbol(h) if ix.symbols.contains_key(h) => *h,
                _ => continue,
            };
            if seed_ids.contains(&neighbour) {
                continue;
            }
            let step_conf = path_conf.min(er.confidence);
            let new_depth = depth + 1;
            let mut next_why = why.clone();
            next_why.push(EdgeStep {
                from: node,
                kind: er.kind,
                confidence: er.confidence,
            });

            let improved = match best.get(&neighbour) {
                None => true,
                Some((d, c, _)) => new_depth < *d || (new_depth == *d && step_conf > *c),
            };
            if !improved {
                continue;
            }
            if !best.contains_key(&neighbour) {
                if *remaining == 0 {
                    *truncated = true;
                    continue;
                }
                *remaining -= 1;
            }
            best.insert(neighbour, (new_depth, step_conf, next_why.clone()));
            queue.push_back((neighbour, new_depth, step_conf, next_why));
        }
    }

    for (sym, (depth, min_confidence, why)) in best {
        let sym_fact = ix.symbols.get(&sym);
        let name_path = sym_fact.map(|s| s.name_path.clone()).unwrap_or_default();
        let file = sym_fact
            .and_then(|s| ix.files.get(&s.file))
            .map(|f| f.path.clone())
            .unwrap_or_default();
        out.push(FrontierItem {
            symbol: sym,
            name_path,
            file,
            direction,
            depth,
            min_confidence,
            why,
        });
    }
}

/// Deterministic total order: (direction, depth asc, confidence desc, name_path, symbol).
fn sort_frontier(items: &mut [FrontierItem]) {
    use std::cmp::Reverse;
    items.sort_by(|a, b| {
        (
            dir_ord(a.direction),
            a.depth,
            Reverse(a.min_confidence),
            a.name_path.as_str(),
            a.symbol,
        )
            .cmp(&(
                dir_ord(b.direction),
                b.depth,
                Reverse(b.min_confidence),
                b.name_path.as_str(),
                b.symbol,
            ))
    });
}

/// Compute the blast-radius frontier for `seeds`.
///
/// Walks `ix.edges_in` (Upstream — inbound callers, the blast direction) and
/// `ix.edges_out` (Downstream — outbound deps), each up to `max_depth` hops over
/// blast-relevant structural edges with confidence `>= floor`, capped globally at
/// `max_items`.
#[must_use]
pub fn frontier(
    ix: &Indexes,
    seeds: &[SeedTrace],
    max_depth: u32,
    max_items: usize,
    floor: Confidence,
) -> Frontier {
    let seed_ids: HashSet<Hash> = seeds.iter().map(|s| s.symbol).collect();
    let mut remaining = max_items;
    let mut truncated = false;
    let mut items: Vec<FrontierItem> = Vec::new();

    walk(
        ix,
        &seed_ids,
        &ix.edges_in,
        FrontierDirection::Upstream,
        max_depth,
        floor,
        &mut remaining,
        &mut truncated,
        &mut items,
    );

    sort_frontier(&mut items);
    Frontier { items, truncated }
}
```

> Verified: `Confidence` derives `Ord` and has an inherent `fn min(self, other) -> Self` (`edge.rs:10-32`), so `path_conf.min(er.confidence)`, `er.confidence < floor`, and `Reverse(min_confidence)` all typecheck. `EdgeKind` is `Copy` (`edge.rs:35`). `EdgeRef { kind, other, confidence, edge_id }` (`index.rs:33-42`). `Endpoint::Symbol(Hash)` (`edge.rs:57`). `Hash` is `Copy + Ord` (used as HashMap key + sort tiebreaker). No `unwrap`/`expect` in non-test code (crate denies `clippy::unwrap_used` outside tests — `lib.rs:3`); `walk` uses `unwrap_or`/`unwrap_or_default` only.

**4. Verify.** `cargo test -p codedb-context upstream_contains_caller_of_target` → PASS.

**5. Commit.** `feat(context): frontier Upstream BFS over edges_in with exact edge chains`

---

## Task 3: Downstream traversal (outbound deps via `edges_out`)

**Files.** Modify: `crates/codedb-context/src/frontier.rs`.

### Steps

**1. Write the failing test.** Append to the `tests` module:

```rust
    #[test]
    fn downstream_contains_target_from_caller() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let seed = seed_for(&ix, "caller");

        let front = frontier(&ix, &[seed], FRONTIER_MAX_DEPTH, FRONTIER_MAX_ITEMS, Confidence::Probable);

        let down_target = front.items.iter().find(|fi| {
            fi.direction == FrontierDirection::Downstream
                && fi.name_path.contains("target")
                && !fi.name_path.contains("caller")
        });
        assert!(
            down_target.is_some(),
            "target must appear as a Downstream frontier item; items: {:?}",
            front.items.iter().map(|i| (&i.name_path, i.direction)).collect::<Vec<_>>()
        );
        assert_eq!(down_target.expect("checked").file, "src/b.rs");
    }

    #[test]
    fn seed_is_never_its_own_frontier_item() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let seed = seed_for(&ix, "target");
        let seed_id = seed.symbol;
        let front = frontier(&ix, &[seed], FRONTIER_MAX_DEPTH, FRONTIER_MAX_ITEMS, Confidence::Probable);
        assert!(
            front.items.iter().all(|fi| fi.symbol != seed_id),
            "no frontier item may be the seed itself"
        );
    }
```

**2. Run it.** `cargo test -p codedb-context downstream_contains_target_from_caller` — expected FAIL: `frontier` only walks Upstream, so no Downstream item exists.

**3. Implement.** In `frontier()`, add the Downstream walk after the Upstream walk and before `sort_frontier`:

```rust
    walk(
        ix,
        &seed_ids,
        &ix.edges_out,
        FrontierDirection::Downstream,
        max_depth,
        floor,
        &mut remaining,
        &mut truncated,
        &mut items,
    );
```

**4. Verify.** `cargo test -p codedb-context downstream_contains_target_from_caller seed_is_never_its_own_frontier_item` → PASS.

**5. Commit.** `feat(context): frontier Downstream BFS over edges_out + seed self-exclusion`

---

## Task 4: Determinism, dedup, and cap/truncation

**Files.** Modify: `crates/codedb-context/src/frontier.rs`.

### Steps

**1. Write the test.** Append to the `tests` module:

```rust
    #[test]
    fn frontier_is_byte_deterministic_across_calls() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let seed = seed_for(&ix, "target");

        let a = frontier(&ix, std::slice::from_ref(&seed), FRONTIER_MAX_DEPTH, FRONTIER_MAX_ITEMS, Confidence::Probable);
        let b = frontier(&ix, &[seed], FRONTIER_MAX_DEPTH, FRONTIER_MAX_ITEMS, Confidence::Probable);

        let ja = serde_json::to_string(&a.items).expect("serialize a");
        let jb = serde_json::to_string(&b.items).expect("serialize b");
        assert_eq!(ja, jb, "frontier item ordering + content must be byte-identical");
    }

    #[test]
    fn each_symbol_appears_at_most_once_per_direction() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let seed = seed_for(&ix, "target");
        let front = frontier(&ix, &[seed], FRONTIER_MAX_DEPTH, FRONTIER_MAX_ITEMS, Confidence::Probable);

        let mut seen: std::collections::HashSet<(Hash, u8)> = std::collections::HashSet::new();
        for fi in &front.items {
            let key = (fi.symbol, dir_ord(fi.direction));
            assert!(seen.insert(key), "duplicate (symbol,direction) in frontier: {}", fi.name_path);
        }
    }

    #[test]
    fn cap_of_zero_yields_empty_and_truncated() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let seed = seed_for(&ix, "target");
        // Cap 0 with a fixture that has ≥1 reachable Probable+ neighbour must truncate.
        let front = frontier(&ix, &[seed], FRONTIER_MAX_DEPTH, 0, Confidence::Probable);
        assert!(front.items.is_empty(), "cap 0 admits no items");
        assert!(front.truncated, "cap 0 with reachable neighbours must set truncated");
    }
```

**2. Run it.** `cargo test -p codedb-context frontier_is_byte_deterministic_across_calls each_symbol_appears_at_most_once_per_direction cap_of_zero_yields_empty_and_truncated`. Determinism + dedup PASS (the `best`-map + `sort_frontier` total order guarantee both). `cap_of_zero` PASS because the fixture's `caller→target` Calls edge is `Exact ≥ Probable`, so a neighbour is reachable and the cap fires. If `cap_of_zero` unexpectedly FAILS with `truncated == false`, the fixture produced no `Probable`+ neighbour; VERIFY by lowering the floor to `Confidence::Textual` **in that test only**.

**3. Implement.** No new production code — these invariants are already implemented in Tasks 2–3 (`best`-map dedup, `sort_frontier` total order over `(dir, depth, Reverse(conf), name_path, symbol)`, shared `remaining` cap).

**4. Verify.** Re-run the three tests → PASS.

**5. Commit.** `test(context): pin frontier determinism, per-direction dedup, cap truncation`

---

## Task 5: Floor filtering + min-confidence propagation

**Files.** Modify: `crates/codedb-context/src/frontier.rs`.

### Steps

**1. Write the test.** Append to the `tests` module:

```rust
    #[test]
    fn every_step_meets_floor_and_min_confidence_is_the_weakest() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let seed = seed_for(&ix, "target");

        // Floor = Exact: no traversed edge may be below Exact.
        let front = frontier(&ix, &[seed], FRONTIER_MAX_DEPTH, FRONTIER_MAX_ITEMS, Confidence::Exact);
        for fi in &front.items {
            for step in &fi.why {
                assert!(
                    step.confidence >= Confidence::Exact,
                    "floor=Exact leaked a {:?} edge into {}",
                    step.confidence, fi.name_path
                );
            }
            // min_confidence must equal the weakest edge on the path.
            let weakest = fi
                .why
                .iter()
                .map(|s| s.confidence)
                .fold(Confidence::Exact, Confidence::min);
            assert_eq!(
                fi.min_confidence, weakest,
                "min_confidence for {} must be the weakest edge ({:?}), got {:?}",
                fi.name_path, weakest, fi.min_confidence
            );
        }
    }
```

> Verified: `Confidence::min` is a usable function item for `fold` (inherent `pub fn min(self, other: Self) -> Self`, `edge.rs:29`).

**2. Run it.** `cargo test -p codedb-context every_step_meets_floor_and_min_confidence_is_the_weakest` — expected PASS because Task 2's `walk` seeds `path_conf = Confidence::Exact` and threads `step_conf = path_conf.min(er.confidence)` into the child enqueue. If it FAILS on `min_confidence`, the bug is that `step_conf` (not `er.confidence`) must be carried in `queue.push_back((neighbour, new_depth, step_conf, next_why))`.

**3. Implement.** No new code expected (Task 2 already threads `step_conf`). If the test surfaces a threading bug, apply the one-line fix above.

**4. Verify.** Re-run → PASS.

**5. Commit.** `test(context): certify frontier floor filtering + min-confidence propagation`

---

## Task 6: `TaskRequest.want_frontier` opt-in flag (+ ALL TaskRequest literals)

**Files.** Modify: `crates/codedb-context/src/packet.rs` and **every** full `TaskRequest { … }` literal in the workspace.

### Steps

**1. Write the failing test.** Add to `crates/codedb-context/src/context.rs` `tests` module (exercises the not-yet-existing field through the real pipeline; `base_req()` is verified at `context.rs:220-232`, and `build_two_file_fixture` at `context.rs:179`):

```rust
    /// want_frontier=false → no frontier section; want_frontier=true → populated.
    #[test]
    fn want_frontier_toggles_the_section() {
        let (_tmp, os, root) = build_two_file_fixture();

        let off = TaskRequest { want_frontier: false, ..base_req() };
        let on = TaskRequest { want_frontier: true, ..base_req() };

        let p_off = context_for_task(&os, root, &off).expect("off");
        let p_on = context_for_task(&os, root, &on).expect("on");

        assert!(p_off.frontier.is_empty(), "want_frontier=false must leave frontier empty");
        assert!(
            !p_on.frontier.is_empty(),
            "want_frontier=true must populate the frontier for a fixture with edges"
        );
    }
```

**2. Run it.** `cargo test -p codedb-context want_frontier_toggles_the_section` — expected FAIL TO COMPILE: `TaskRequest` has no `want_frontier` and `ContextPacket` has no `frontier` (added in Task 7). **The crate will not build until both Task 6 and Task 7 land — implement them back-to-back and commit once, after Task 7 is green.**

**3. Implement.** In `packet.rs`, add the field to `TaskRequest` (after `reclaim_mem`, verified `packet.rs:35`):

```rust
    /// When `true`, `context_for_task` computes and attaches the blast-radius
    /// `frontier` section. `false` (the v1 default) leaves it empty and absent
    /// from JSON, preserving byte-identity.
    pub want_frontier: bool,
```

Then add `want_frontier` to **every FULL `TaskRequest { … }` literal**. Literals that use `..base_req()` / `..base` struct-update inherit the field and need **no** change (e.g. `context.rs:332` `let exact_req = TaskRequest { confidence_floor: …, ..base_req() }`). Grep the exhaustive set:

```
grep -rn "TaskRequest {" crates --include="*.rs"
```

Grep-confirmed FULL literals requiring `want_frontier: false` (unless noted):

- `crates/codedb-context/src/context.rs:221` — `base_req()`
- `crates/codedb-context/src/rank.rs:349` (`base_req()`), `:565`, `:640`
- `crates/codedb-context/src/pack.rs:546` (`req_with_budget`), `:900`, `:912`, `:969`, `:980`
- `crates/codedb-context/src/seed.rs:374, 436, 481, 517, 551, 598, 650, 724, 802` (9 sites)
- `crates/codedb-context/tests/properties.rs:153, 229, 364, 418` (4 sites)
- `crates/codedb-memory/src/context_memory.rs:356` — `augmented_req`: **VERIFIED a full literal (not `..base_req`)** → add `want_frontier: base_req.want_frontier,` (threads the opt-in through the memory bridge)
- `crates/codedb-memory/src/context_memory.rs:760, :901` (test literals) → `false`
- `crates/codedb-memory/src/gate/longitudinal.rs:226` → `false`
- `crates/codedb/src/main.rs:1320` — the `context` command's `base_req` → `false` (a serve-time `--frontier` CLI flag is deferred to a later task/phase; default off preserves current behaviour)
- `crates/codedb/src/storyline_b.rs:614` → `false`
- `crates/codedb-bench/src/codedb_arm.rs:79` → add `want_frontier: false` now; **Task 9 flips it to `true`**

**4. Verify.** Deferred to Task 7 (both fields required to compile).

**5. Commit.** Deferred to Task 7 (single green commit).

---

## Task 7: `ContextPacket.frontier` section + assembly + truncation flag (+ ALL ContextPacket literals)

**Files.** Modify: `crates/codedb-context/src/packet.rs`, `crates/codedb-context/src/context.rs`, `crates/codedb-context/tests/properties.rs`, and **every** `ContextPacket { … }` literal in the workspace.

### Steps

**1. Write the tests.** Add a byte-identity guard to `packet.rs` `tests` (mirrors `memory_none_packet_is_byte_identical_to_v1_baseline` at `packet.rs:280`; `minimal_packet()` is at `packet.rs:209`):

```rust
    #[test]
    fn empty_frontier_produces_no_frontier_key() {
        let mut p = minimal_packet();
        p.frontier = vec![];
        let json = serde_json::to_string_pretty(&p).expect("serialize");
        assert!(
            !json.contains("\"frontier\""),
            "empty frontier must produce no 'frontier' key; got: {json}"
        );
    }
```

And a determinism guard in `crates/codedb-context/tests/properties.rs`. **VERIFIED names:** the fixture builder is `build_two_file_fixture()` (`properties.rs:49`) and there is **no** shared request builder — each test writes a full `TaskRequest` literal (model on the existing `determinism` test at `properties.rs:226-251`). Write a full inline literal with `want_frontier: true`:

```rust
    #[test]
    fn frontier_packet_json_is_deterministic() {
        let (_tmp, os, root) = build_two_file_fixture();
        let req = TaskRequest {
            text: "fix the target connection".to_owned(),
            cursor: None,
            explicit_symbols: vec!["target".to_owned()],
            token_budget: 4000,
            confidence_floor: Confidence::Textual,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: true,
        };
        let a = context_for_task(&os, root, &req).expect("a");
        let b = context_for_task(&os, root, &req).expect("b");
        assert_eq!(
            serde_json::to_string(&a).expect("ja"),
            serde_json::to_string(&b).expect("jb"),
            "frontier-enabled packet JSON must be byte-identical across calls"
        );
    }
```

**2. Run it.** `cargo test -p codedb-context` — expected FAIL TO COMPILE: `ContextPacket` has no `frontier`; `FlagKind::FrontierTruncated` undefined.

**3. Implement.** In `packet.rs`:

Add the field to `ContextPacket` (after `mem_used_tokens`, verified `packet.rs:182` — keep the trailing-optional pattern):

```rust
    /// Blast-radius frontier: transitive inbound callers (Upstream) and outbound
    /// dependencies (Downstream) of the edit-site seeds, with exact edges.
    ///
    /// Empty (and absent from JSON) unless [`TaskRequest::want_frontier`] was set.
    /// Frontier items are structural metadata and do NOT count toward
    /// `used_tokens` (like `seeds`/`flags`), so the `used <= budget` invariant is
    /// unaffected.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frontier: Vec<crate::frontier::FrontierItem>,
```

Add the flag variant to `FlagKind` (verified enum at `packet.rs:120-129`, derives `Hash` — a new variant is used in a `HashSet<(FlagKind, Hash)>` at `context.rs:71`, which is fine):

```rust
    /// The blast-radius frontier hit its global item cap; some symbols suppressed.
    FrontierTruncated,
```

Add `frontier: vec![]` to **every** `ContextPacket { … }` literal. Grep the exhaustive set:

```
grep -rn "ContextPacket {" crates --include="*.rs"
```

Grep-confirmed construction sites (the draft's claim that "barrier/bench build none directly" is **false** — there are 13 sites across 6 crates):

- `crates/codedb-context/src/context.rs:130` — the assembly → `frontier: front.items,` (see below)
- `crates/codedb-context/src/packet.rs:211` (`minimal_packet`), `:283` (`memory_none…`) → `frontier: vec![],`
- `crates/codedb-freshsim/src/sim.rs:199` → `frontier: vec![],`
- `crates/codedb-barrier/tests/gate_properties.rs:117` → `frontier: vec![],`
- `crates/codedb-barrier/src/barrier.rs:399` → `frontier: vec![],`
- `crates/codedb-barrier/src/packet_view.rs:154` → `frontier: vec![],`
- `crates/codedb-barrier/src/stale.rs:213`, `:357` → `frontier: vec![],`
- `crates/codedb-memory/src/record.rs:364` → `frontier: vec![],`
- `crates/codedb-bench/tests/connection_wiring.rs:171` → `frontier: vec![],`
- `crates/codedb-bench/src/metrics.rs:439` (`make_minimal_packet`) → `frontier: vec![],`
- `crates/codedb/src/main.rs:847` → `frontier: vec![],`

In `context.rs`, import and compute the frontier, then assemble it.

Update the imports (add to the existing `use crate::…` block near `context.rs:12-16`):

```rust
use crate::frontier::{frontier, Frontier, FRONTIER_MAX_DEPTH, FRONTIER_MAX_ITEMS};
```

After the `pack` step (after `context.rs:63`, before the flags block at `context.rs:68`), compute:

```rust
    // ------------------------------------------------------------------
    // 5b. Blast-radius frontier (opt-in, metadata-only — no token cost).
    // ------------------------------------------------------------------
    let front = if req.want_frontier {
        frontier(&ix, &seeds, FRONTIER_MAX_DEPTH, FRONTIER_MAX_ITEMS, req.confidence_floor)
    } else {
        Frontier { items: Vec::new(), truncated: false }
    };
```

> Borrow/move order verified against `context.rs`: `seeds` (bound at `:48`) and `ix` (bound at `:43`) are both live here; `seeds` is moved into the packet at `:138`, which is AFTER this read. `front.truncated` (a `Copy` bool) is read in the flags block; `front.items` is moved in the final assembly — a legal partial move since `front` is not used afterward.

In the flags block, after the existing budget/truncation flag (after `context.rs:102`), add:

```rust
    if front.truncated {
        flags.push(ContextFlag {
            kind: FlagKind::FrontierTruncated,
            detail: format!("frontier truncated at {FRONTIER_MAX_ITEMS} items"),
            related: None,
        });
    }
```

> Verified `ContextFlag { kind, detail, related }` (`packet.rs:132-140`).

In the final `Ok(ContextPacket { … })` assembly (`context.rs:130-145`), add the field (after `mem_used_tokens: packed.mem_used,`):

```rust
        frontier: front.items,
```

**4. Verify (BOTH commands — the first alone is a FALSE-GREEN gate).**
- `cargo test -p codedb-context` → all PASS (Task 6's `want_frontier_toggles_the_section`, the byte-identity guard, the frontier determinism guard, and the pre-existing `determinism` / `advisory_seeds_empty` / `memory_none_packet_is_byte_identical_to_v1_baseline`, which stay green because the default request leaves `frontier` empty ⇒ no JSON key).
- `cargo build --workspace --all-targets` → compiles. This is REQUIRED to prove every downstream literal (barrier, memory, freshsim, bench, cli) was updated; `-p codedb-context` does **not** build those crates.

**5. Commit (covers Task 6 + Task 7 + all workspace literal updates).** `feat(context): serve opt-in blast-radius frontier section on ContextPacket`

---

## Task 8: `frontier_surfaced` deterministic bench metric

**Files.** Modify: `crates/codedb-bench/src/metrics.rs`.

### Steps

**1. Write the failing test.** Add to the `metrics.rs` `#[cfg(test)] mod tests`. **VERIFIED helper name:** the packet builder used by the `connection_surfaced_*` tests is `make_minimal_packet(item_file, why_steps)` (`metrics.rs:437`), which now carries `frontier: vec![]` (fixed in Task 7). Build on it and override `.frontier`:

```rust
    #[test]
    fn frontier_surfaced_true_when_gt_file_not_read_by_baseline() {
        use codedb_context::frontier::{FrontierDirection, FrontierItem};

        let mut packet = make_minimal_packet("src/z.rs", vec![]);
        packet.frontier = vec![FrontierItem {
            symbol: Hash::of(b"caller"),
            name_path: "crate::a::caller".into(),
            file: "src/a.rs".into(),
            direction: FrontierDirection::Upstream,
            depth: 1,
            min_confidence: Confidence::Exact,
            why: vec![EdgeStep {
                from: Hash::of(b"target"),
                kind: EdgeKind::Calls,
                confidence: Confidence::Exact,
            }],
        }];

        let gt: BTreeSet<String> = ["src/a.rs".to_owned()].into_iter().collect();
        let baseline_read: BTreeSet<String> = ["src/b.rs".to_owned()].into_iter().collect();

        assert!(frontier_surfaced(&packet, &gt, &baseline_read));
    }

    #[test]
    fn frontier_surfaced_false_when_baseline_already_read_the_file() {
        use codedb_context::frontier::{FrontierDirection, FrontierItem};

        let mut packet = make_minimal_packet("src/z.rs", vec![]);
        packet.frontier = vec![FrontierItem {
            symbol: Hash::of(b"caller"),
            name_path: "crate::a::caller".into(),
            file: "src/a.rs".into(),
            direction: FrontierDirection::Upstream,
            depth: 1,
            min_confidence: Confidence::Exact,
            why: vec![],
        }];
        let gt: BTreeSet<String> = ["src/a.rs".to_owned()].into_iter().collect();
        // Baseline DID read a.rs → not a "missed" file → false.
        let baseline_read: BTreeSet<String> = ["src/a.rs".to_owned()].into_iter().collect();
        assert!(!frontier_surfaced(&packet, &gt, &baseline_read));
    }
```

> `EdgeStep`, `EdgeKind`, `Confidence`, `Hash`, `BTreeSet` are already imported in the `metrics.rs` test module (`metrics.rs:270-272` + top-of-file `use`s).

**2. Run it.** `cargo test -p codedb-bench frontier_surfaced` — expected FAIL: `frontier_surfaced` undefined.

**3. Implement.** In `metrics.rs`, below `connection_surfaced` (after `metrics.rs:197`), add:

```rust
/// Return `true` when the served blast-radius frontier surfaces at least one
/// ground-truth-changed file that the whole-file baseline never read.
///
/// Deterministic (no editor): reads `packet.frontier`, `gt_files`, and the
/// baseline's read set. This is the P1 kill-metric proxy — it measures whether
/// serving the (un-budgeted) frontier exposes blast radius the cold baseline
/// misses.
#[must_use]
pub fn frontier_surfaced(
    packet: &ContextPacket,
    gt_files: &BTreeSet<String>,
    baseline_read_files: &BTreeSet<String>,
) -> bool {
    packet
        .frontier
        .iter()
        .any(|fi| gt_files.contains(&fi.file) && !baseline_read_files.contains(&fi.file))
}
```

> `ContextPacket` and `BTreeSet` are already imported (`metrics.rs:7,9`). Unlike `connection_surfaced`, no `file_of_symbol` closure is needed: `FrontierItem` carries its own `file`.

**4. Verify.** `cargo test -p codedb-bench frontier_surfaced` → PASS.

**5. Commit.** `feat(bench): add deterministic frontier_surfaced blast-coverage metric`

---

## Task 9: Wire the metric through the run + report

**Files.** Modify: `crates/codedb-bench/src/codedb_arm.rs`, `crates/codedb-bench/src/report.rs`, `crates/codedb-bench/src/gate.rs` (test helper only), `crates/codedb-bench/src/run.rs`, `crates/codedb-bench/tests/run_smoke.rs`.

### Steps

**1. Write the failing test.** Extend `crates/codedb-bench/tests/run_smoke.rs` — append inside the existing `smoke_report_files_written_and_three_arms` (verified helpers at `run_smoke.rs:164-225`; `Report.per_task`/`overall` are `pub`):

```rust
    // P1: the codedb arm records the frontier_surfaced field (deterministic).
    for rec in report.per_task.iter().filter(|r| r.arm == "codedb") {
        // Field exists and is a plain bool; presence is the compile-time guarantee.
        let _ = rec.frontier_surfaced;
    }
    // Aggregate exposes the frontier surfacing count for the codedb arm.
    let codedb_agg = report.overall.get("codedb").expect("codedb overall");
    assert!(codedb_agg.frontier_surfacing_count <= codedb_agg.n_tasks as u32);
```

**2. Run it.** `cargo test -p codedb-bench --test run_smoke` — expected FAIL TO COMPILE: `PerTaskRecord.frontier_surfaced` and `ArmAggregate.frontier_surfacing_count` do not exist.

**3. Implement.**

In `codedb_arm.rs`, flip the request flag so the packet carries the frontier (verified full literal at `codedb_arm.rs:79-89`):

```rust
    let req = TaskRequest {
        text: task.task_text.clone(),
        cursor: None,
        explicit_symbols,
        token_budget: budget,
        confidence_floor: Confidence::Probable,
        memory_budget: None,
        advisory_candidates: vec![],
        memory_fragments: vec![],
        reclaim_mem: false,
        want_frontier: true,
    };
```

In `report.rs`, add to `PerTaskRecord` (after `connection_surfaced`, verified `report.rs:50`; back-compat):

```rust
    /// Whether the served blast-radius frontier surfaced a ground-truth file the
    /// baseline never read (P1 kill-metric; `false` for baseline arms).
    #[serde(default)]
    pub frontier_surfaced: bool,
```

Add to `ArmAggregate` (after `connection_surfacing_count`, verified `report.rs:77`):

```rust
    /// Number of tasks where the served frontier surfaced blast-radius the
    /// baseline missed.
    pub frontier_surfacing_count: u32,
```

In `arm_aggregate` (verified `report.rs:126`, signature `fn arm_aggregate(arm: &str, records: &[&PerTaskRecord], ci_seed: u64)`), beside the `connection_surfacing_count` computation (`report.rs:163-164`), add:

```rust
    let frontier_surfacing_count =
        records.iter().filter(|r| r.frontier_surfaced).count() as u32;
```

and add `frontier_surfacing_count,` to the returned `ArmAggregate { … }` (the single literal at `report.rs:166`).

Update the two `PerTaskRecord` construction helpers that adding the field breaks (grep `PerTaskRecord {` in codedb-bench → `run.rs:209/245/285`, `report.rs:391`, `gate.rs:566`):
- `report.rs:391` `make_record` (test helper): add `frontier_surfaced: false,` to the literal (its tests don't exercise frontier).
- `gate.rs:566` `make_per_task` (test helper): add a `frontier: bool` **parameter** and set `frontier_surfaced: frontier`, threading `false` at ALL existing call sites in `gate.rs` (`passing_report` at `:652-661` and the three immutability tests at `:933,:957`). This keeps every gate test green (no criterion reads the field yet) and hands Task 10 a helper it can flip values on.

In `run.rs`, import the metric — extend the existing `use crate::metrics::{connection_surfaced, ordered_files, recall_at_k};` (verified `run.rs:23`) to include `frontier_surfaced`:

```rust
use crate::metrics::{connection_surfaced, frontier_surfaced, ordered_files, recall_at_k};
```

In the per-task loop, after `bl` is computed and `conn_surfaced` is set (verified `run.rs:193-201`), add:

```rust
        // P1 blast-coverage: does the served (un-budgeted) frontier expose gt
        // files the whole-file baseline missed?
        let front_surfaced =
            frontier_surfaced(&codedb.packet, &gt.files, &bl.surfaced_files);
```

Set the field on the three `PerTaskRecord` pushes (verified `run.rs:209/245/285`):
- codedb record (`run.rs:222`, after `connection_surfaced: conn_surfaced,`): `frontier_surfaced: front_surfaced,`
- baseline record (`run.rs:258`): `frontier_surfaced: false,`
- baseline-fn record (`run.rs:298`): `frontier_surfaced: false,`

**4. Verify.** `cargo test -p codedb-bench` → all PASS, including `reproducibility_byte_identical_report_json` (`run_smoke.rs:231`), which stays green because `frontier_surfaced` is a deterministic function of the deterministic packet + gt + baseline sets. (For the single-file synthetic smoke repo, the only gt file is read by the baseline, so `frontier_surfaced` is deterministically `false`.)

**5. Commit.** `feat(bench): thread frontier_surfaced through codedb arm, report, and run loop`

---

## Task 10: Pre-registered gate criterion

**Files.** Modify: `crates/codedb-bench/src/gate.rs`.

### Steps

**1. Write the failing tests.** Add to `gate.rs` `#[cfg(test)] mod tests`. **VERIFIED helpers:** `base_config()` (`gate.rs:583`), `passing_report(n)` (`gate.rs:606`), `config_hash` (`gate.rs:144`), `evaluate` (`gate.rs:303`), `Outcome` (`gate.rs:157`). Model the hash test on the existing `config_hash_changes_on_threshold_change` (`gate.rs:1115`):

```rust
    #[test]
    fn config_hash_changes_on_frontier_threshold_change() {
        let config = base_config();
        let h_before = config_hash(&config).to_string();

        let mut modified = config;
        modified.thresholds.frontier_surface_frac_min = 0.50; // was 0.20

        let h_after = config_hash(&modified).to_string();
        assert_ne!(
            h_before, h_after,
            "changing the frontier threshold must change the config hash"
        );
    }

    #[test]
    fn frontier_frac_below_threshold_is_not_pass() {
        // Start from the all-criteria-pass fixture, then zero out every frontier
        // surfacing → frontier_frac = 0 < 0.20 → must NOT Pass.
        let config = base_config();
        let mut report = passing_report(10);
        for rec in &mut report.per_task {
            rec.frontier_surfaced = false;
        }
        let decision = evaluate(&config, &report);
        assert_ne!(
            decision.outcome,
            Outcome::Pass,
            "zero frontier coverage cannot Pass; reasons: {:?}",
            decision.reasons
        );
    }
```

> Note the type-correct comparison `decision.outcome != Outcome::Pass` — `evaluate` returns a `GateDecision { outcome, reasons }` struct (`gate.rs:170`); `Pass` is a variant of the `Outcome` enum, and only `Outcome` derives `PartialEq/Eq` (`gate.rs:157`).

**2. Run it.** `cargo test -p codedb-bench config_hash_changes_on_frontier_threshold_change frontier_frac_below_threshold_is_not_pass` — expected FAIL TO COMPILE: `DecisionThresholds.frontier_surface_frac_min` does not exist.

**3. Implement.**

In `gate.rs`, add the threshold field to `DecisionThresholds` (verified struct `gate.rs:41-51`):

```rust
    /// Minimum fraction of Medium+Large codedb tasks whose served frontier must
    /// surface blast-radius the baseline missed (P1 kill-metric floor).
    pub frontier_surface_frac_min: f32,
```

Update the `Default for DecisionThresholds` impl (verified `gate.rs:53-61`) to add:

```rust
            frontier_surface_frac_min: 0.20,
```

> There are NO `DecisionThresholds { … }` struct literals anywhere — every construction goes through `DecisionThresholds::default()` (e.g. `base_config` at `gate.rs:593`). So updating the `Default` impl is the only literal change needed. `config_hash` serializes the whole `GateConfig` (`gate.rs:144-150`), so the new field is automatically covered by the hash — the two hash tests confirm it.

In `evaluate` (`gate.rs:303`), add a criterion block **before** the "Decision precedence" block (`gate.rs:490`), structurally identical to the connection-surfacing block. **VERIFIED denominator** (copy the `distinct_ml_task_ids` construction from `gate.rs:432-438`):

```rust
    // -----------------------------------------------------------------------
    // 4b. Frontier blast-coverage (Medium + Large codedb tasks only)
    // -----------------------------------------------------------------------
    let frontier_surfaced_count = r
        .per_task
        .iter()
        .filter(|rec| {
            rec.arm == "codedb"
                && (rec.bucket == SizeBucket::Medium || rec.bucket == SizeBucket::Large)
                && rec.frontier_surfaced
        })
        .count();
    // Same denominator as connection_frac: distinct M+L task_ids across ANY arm.
    let frontier_ml_task_ids: BTreeSet<&str> = r
        .per_task
        .iter()
        .filter(|rec| rec.bucket == SizeBucket::Medium || rec.bucket == SizeBucket::Large)
        .map(|rec| rec.task_id.as_str())
        .collect();
    let frontier_ml_count = frontier_ml_task_ids.len();
    let frontier_frac = if frontier_ml_count == 0 {
        0.0_f32
    } else {
        frontier_surfaced_count as f32 / frontier_ml_count as f32
    };
    let frontier_pass = frontier_frac >= c.thresholds.frontier_surface_frac_min;

    reasons.push(format!(
        "{}: frontier_frac={:.4} ({frontier_surfaced_count}/{frontier_ml_count} \
         distinct M+L tasks), min={:.2}",
        if frontier_pass { "PASS" } else { "FAIL" },
        frontier_frac,
        c.thresholds.frontier_surface_frac_min,
    ));
```

Fold `frontier_pass` into the "all criteria pass ⇒ Pass" conjunction **only** — `connection_pass` is a soft criterion (it is in the Pass conjunction at `gate.rs:494` but NOT in the hard-fail disjunction at `gate.rs:496`), so match that classification exactly to avoid changing the precedence semantics of the other five criteria:

```rust
    let outcome =
        if recall_pass && token_pass && connection_pass && frontier_pass && correctness_pass && medium_large_hold {
            Outcome::Pass
        } else if recall_fail_hard || token_fail_hard || cheap_wrong {
            Outcome::Fail
        } else {
            Outcome::Inconclusive
        };
```

**Keep `evaluate_pass` green (REQUIRED).** Adding `frontier_pass` to the Pass conjunction means the shared `passing_report` fixture must now surface frontier on enough M+L codedb tasks, or `evaluate_pass` (`gate.rs:677`) regresses to `Inconclusive`. Update `passing_report` (`gate.rs:651-662`) so its codedb M+L calls pass `frontier = true` exactly where `connection = true` — i.e. `make_per_task("m1", "codedb", SizeBucket::Medium, true, true)` and `make_per_task("l1", "codedb", SizeBucket::Large, true, true)`; all other calls pass `frontier = false`. That yields `frontier_frac = 2/4 = 0.5 ≥ 0.20 ⇒ frontier_pass`, keeping `evaluate_pass` a Pass. (`make_per_task` already gained its `frontier: bool` param in Task 9.)

Regenerate any pre-registered `gate-config*.json` fixtures under the repo: their hash now changes by design, and `assert_preregistration_immutable` (`gate.rs:216`) compares `config_hash(c)` against the report's stamp, so the config JSON and any recorded expected-hash must be regenerated together. Grep for them:

```
grep -rln "connection_frac_min" crates docs --include="*.json"
```

Add `"frontier_surface_frac_min": 0.20` to each and re-derive its hash.

**4. Verify.** `cargo test -p codedb-bench` (gate module) → PASS, including the pre-existing `evaluate_pass`, `evaluate_recall_hard_fail`, `evaluate_low_n_inconclusive`, `config_hash_*`, `immutability_*`, `split_*`.

**5. Commit.** `feat(gate): pre-register frontier_surface_frac_min blast-coverage criterion`

---

## Task 11: Governance green + full-suite gate

**Files.** none (verification only).

### Steps

**1. Run the codedb local gate.** `just check` — verified recipe: `cargo fmt --all -- --check` + `cargo clippy --all-targets --all-features -- -D warnings` + `cargo test --all`. (codedb has **no** `xtask`; the lini `cargo xtask check` command does not exist here.)

**2. Fix lint fallout.** `-D warnings` promotes the workspace `missing_docs = "warn"` lint (verified `Cargo.toml:38-39`) to a hard error, so **every new `pub` item must carry a `///` doc comment**: `FrontierDirection` + its two variants, `FrontierItem` + all fields, `Frontier` + both fields, `frontier`, `FRONTIER_MAX_DEPTH`, `FRONTIER_MAX_ITEMS`, `frontier_surfaced`, `PerTaskRecord.frontier_surfaced`, `ArmAggregate.frontier_surfacing_count`, `DecisionThresholds.frontier_surface_frac_min`, `TaskRequest.want_frontier`, `ContextPacket.frontier`, `FlagKind::FrontierTruncated` — all are documented in the snippets above; confirm none slipped. Also expect `clippy::too_many_arguments` on `walk` (already `#[allow]`ed). No `unwrap`/`expect` in non-test code (the crate denies `clippy::unwrap_used` outside tests; the traversal uses `unwrap_or`/`unwrap_or_default`).

**3. Targeted byte-identity re-run.** Confirm the canaries stay green: `codedb-context` `determinism`, `memory_none_packet_is_byte_identical_to_v1_baseline`, `advisory_seeds_empty`; `codedb-bench` `reproducibility_byte_identical_report_json`.

**4. Commit (only if step 2 changed files).** `chore: satisfy fmt/clippy/docs for P1 frontier`

---

### P1 exit criteria (all falsifiable, all wired)

- `frontier(ix, seeds, …)` returns exact `Upstream` (edges_in) + `Downstream` (edges_out) items with per-item `why: Vec<EdgeStep>`, `min_confidence` = weakest edge, floor-filtered, deduped per-direction, capped, deterministic JSON (Tasks 2–5).
- `ContextPacket.frontier` is byte-identical-absent unless `TaskRequest.want_frontier` (Tasks 6–7); `used <= budget` untouched (metadata-only, no reserve). All 13 workspace `ContextPacket` literals and ~30 `TaskRequest` literals updated; `cargo build --workspace` green.
- `codedb-bench` emits deterministic `frontier_surfaced` per task → `ArmAggregate.frontier_surfacing_count` → pre-registered `frontier_surface_frac_min` gate criterion, MockEditor-admissible and hash-pinned; `evaluate_pass` preserved (Tasks 8–10).
- The model-gated served-vs-cold rework/pass-rate metric is **out of P1 scope**, deferred to P6 (the served/warm arm and cross-commit longitudinal machinery do not exist in `codedb-bench` and are P6's substantial new work). `frontier_surfaced` is a retrieval-shaped proxy, not the d/e/f cost/safety proof.

Key files for the implementer: `/path/to/codedb/crates/codedb-context/src/frontier.rs` (new), `/path/to/codedb/crates/codedb-context/src/packet.rs`, `/path/to/codedb/crates/codedb-context/src/context.rs`, `/path/to/codedb/crates/codedb-bench/src/metrics.rs`, `/path/to/codedb/crates/codedb-bench/src/run.rs`, `/path/to/codedb/crates/codedb-bench/src/report.rs`, `/path/to/codedb/crates/codedb-bench/src/gate.rs`. Cross-crate literal touch-points (must not be missed): `/path/to/codedb/crates/codedb-barrier/src/{barrier.rs,packet_view.rs,stale.rs}`, `/path/to/codedb/crates/codedb-barrier/tests/gate_properties.rs`, `/path/to/codedb/crates/codedb-memory/src/{record.rs,context_memory.rs,gate/longitudinal.rs}`, `/path/to/codedb/crates/codedb-freshsim/src/sim.rs`, `/path/to/codedb/crates/codedb/src/{main.rs,storyline_b.rs}`, `/path/to/codedb/crates/codedb-bench/tests/connection_wiring.rs`.


---

# P2 — Contracts: Test-Anchored EdgeContracts + Preserved/Renegotiated Frontier

**Goal.** Serve, before an edit, the exact bidirectional contract frontier for a proposed change — each `Calls` edge incident to an edit site classified **Preserved** (firewall, safe to skip its sub-chain) vs **Renegotiated** (the real blast radius), tier-stamped **T1** when a covering `TestsCovers` test guards the *relier* and **T0** otherwise.

**Depends on.** P0 (belief record + tier field + serve/write plumbing) and P1 (bidirectional blast-radius frontier query). Crates read: `codedb-query` (`Indexes.edges_in`/`edges_out`, `EdgeRef`, `Endpoint`), `codedb-resolve` (`EdgeKind::{Calls,TestsCovers}`, `Confidence`), `codedb-store` (`Hash`), `codedb-context` (packet + pipeline), `codedb-bench` (gate harness). No new *crate* dependencies: the frontier is synthesized directly from the already-materialized bidirectional graph, and all served types are plain-data serde copies (the `advisory.rs` precedent).

**Kill-metric (falsifiable, wired to codedb-bench).** On **seeded changes** (synthetic cargo crates whose edit-kind is known by construction), serving the frontier at the parent and running each contract's guard test at the child must satisfy:
- **Preserved-precision = 1.0** (fail-closed): every upstream **T1** contract served as `Preserved` at parent has a guard test that still **passes** at child. A single preserved-that-breaks fails the gate — the silent regression the design forbids.
- **Renegotiated-recall ≥ 0.90**: among upstream **T1** contracts whose guard test **actually breaks** at child, ≥ 90% were served as `Renegotiated`.

Wired as a deterministic gate `evaluate_frontier_gate` (modeled on `crates/codedb-freshsim/src/gate.rs::evaluate_gate`) plus a closed-loop integration test `crates/codedb-bench/tests/contract_frontier_gate.rs`. Determinism: `contract_frontier` is byte-deterministic; the oracle (`cargo test` pass/fail on a synthetic dependency-free crate) is non-flaky and non-LLM, so the whole gate is reproducible.

**Scope of what P2 measures.** Frontier **correctness** (preserved-really-safe / renegotiated-really-break) on seeded changes — the P2 KILL from the brief. It does **not** measure the served-vs-cold d/e/f cost/safety win (that is P6's instrument) and it does **not** derive `ChangeKind` from a real diff (that is `codedb-memory::compute_mechanical`; P2 consumes `ChangeKind` as a known-by-construction input).

**Files — create.**
- `crates/codedb-context/src/contracts.rs`
- `crates/codedb-bench/src/contract_gate.rs`
- `crates/codedb-bench/tests/contract_frontier_gate.rs`

**Files — modify (field additions + literal sweep; every crate below has a verified `AGENTS.md` charter, so no create-first block).**
- `crates/codedb-context/src/lib.rs` (register `contracts` module)
- `crates/codedb-context/src/packet.rs` (add `TaskRequest.proposed_change`, `ContextPacket.contracts`; patch 2 packet literals)
- `crates/codedb-context/src/context.rs` (assemble frontier; patch `base_req`)
- `crates/codedb-context/src/{seed.rs,rank.rs,pack.rs}` + `tests/properties.rs` (patch `TaskRequest` test literals)
- `crates/codedb-bench/src/metrics.rs` (add `FrontierScore`/`score_frontier`; patch 1 `ContextPacket` test literal)
- `crates/codedb-bench/src/lib.rs` (register `contract_gate`)
- `crates/codedb-bench/tests/connection_wiring.rs` (patch 1 `ContextPacket` literal)
- `crates/codedb/src/main.rs` (patch `ContextPacket` + `base_req` literals; optional `--edit-site` flag)
- `crates/codedb/src/storyline_b.rs` (patch `TaskRequest` literal)
- `crates/codedb-memory/src/context_memory.rs` (propagate `proposed_change` into `augmented_req`; patch test literals)
- `crates/codedb-memory/src/gate/longitudinal.rs` (patch `TaskRequest` literal)
- `crates/codedb-memory/src/record.rs` (patch `ContextPacket` literal)
- `crates/codedb-barrier/src/{stale.rs,barrier.rs,packet_view.rs}` + `tests/gate_properties.rs` (patch `ContextPacket` literals)
- `crates/codedb-freshsim/src/sim.rs` (patch `ContextPacket` literal)

> The literal sweep is unavoidable: no `ContextPacket {`/`TaskRequest {` literal in the workspace uses `..spread`, so a new struct field is required in every literal (E0063) even though `skip_serializing_if` keeps it absent from JSON. This is the same churn the earlier `memory`/`view_header` additions paid. The exact site list (with line numbers) is in Task 2 (codedb-context-internal) and Task 5 (cross-crate).

---

## Task 1: Contract data model (plain-data serde types)

**Files.** Create `crates/codedb-context/src/contracts.rs`; Modify `crates/codedb-context/src/lib.rs`; Test in-file `contracts.rs`.

**Steps.**

1. Write the failing round-trip + status-map tests. Append to a new `crates/codedb-context/src/contracts.rs` (types not yet defined ⇒ compile error):

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use codedb_resolve::Confidence;
    use codedb_store::Hash;

    #[test]
    fn edge_contract_round_trips_serde() {
        let c = EdgeContract {
            relier: Hash::of(b"caller"),
            relier_name_path: "crate::a::caller".into(),
            relied_on: Hash::of(b"callee"),
            relied_on_name_path: "crate::b::target".into(),
            edge_confidence: Confidence::Exact,
            hops: 1,
            direction: FrontierDir::Upstream,
            status: ContractStatus::Renegotiated,
            tier: Tier::T1,
            guard_test: Some(Hash::of(b"test")),
            guard_test_name_path: Some("crate::b::tests::t".into()),
        };
        let json = serde_json::to_string(&c).expect("serialize");
        let back: EdgeContract = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, c);
    }

    #[test]
    fn unguarded_contract_omits_guard_keys() {
        let c = EdgeContract {
            relier: Hash::of(b"c"),
            relier_name_path: "c".into(),
            relied_on: Hash::of(b"d"),
            relied_on_name_path: "d".into(),
            edge_confidence: Confidence::Probable,
            hops: 1,
            direction: FrontierDir::Downstream,
            status: ContractStatus::Preserved,
            tier: Tier::T0,
            guard_test: None,
            guard_test_name_path: None,
        };
        let json = serde_json::to_string(&c).expect("serialize");
        assert!(!json.contains("guard_test"), "guard_test=None must be absent; got {json}");
    }

    #[test]
    fn upstream_status_maps_change_kind() {
        assert_eq!(upstream_status(ChangeKind::BodyModified), ContractStatus::Preserved);
        assert_eq!(upstream_status(ChangeKind::Added), ContractStatus::Preserved);
        assert_eq!(upstream_status(ChangeKind::SignatureModified), ContractStatus::Renegotiated);
        assert_eq!(upstream_status(ChangeKind::Removed), ContractStatus::Renegotiated);
        assert_eq!(upstream_status(ChangeKind::Moved), ContractStatus::Renegotiated);
    }
}
```

2. Run — expect FAIL (unresolved names): `cargo test -p codedb-context contracts::tests` → `error[E0433]/E0425`.

3. Implement. Prepend to `crates/codedb-context/src/contracts.rs`:

```rust
//! Test-anchored edge contracts and the preserved/renegotiated change frontier.
//!
//! An [`EdgeContract`] is one `Calls` edge incident to an edit site, classified as
//! a firewall ([`ContractStatus::Preserved`]) or the real blast radius
//! ([`ContractStatus::Renegotiated`]) and tier-stamped by whether a covering test
//! guards its relier. All types are plain-data serde copies so `codedb-context`
//! gains no new crate dependency (the `advisory.rs` precedent).

use serde::{Deserialize, Serialize};

use codedb_resolve::Confidence;
use codedb_store::Hash;

/// Trust tier of a served contract (P2 uses only the structural/test-verified rung).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tier {
    /// Structural (AST) fact: the `Calls` edge exists; behaviour is unverified.
    T0,
    /// Test-verified: a `TestsCovers` test guards the relier of this contract.
    T1,
}

/// How a symbol changes at an edit site (plain copy of
/// `codedb_memory::SymbolChangeKind`, kept here to avoid a `codedb-memory` dependency).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChangeKind {
    /// Only the body changed; the callable interface is byte-identical.
    BodyModified,
    /// The signature (interface) changed.
    SignatureModified,
    /// The symbol was removed.
    Removed,
    /// The symbol was added (no prior callers exist at the parent snapshot).
    Added,
    /// The symbol moved file/span without a signature change.
    Moved,
}

/// Preserved (firewall) vs Renegotiated (real blast) classification of a contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContractStatus {
    /// The relier's reliance still holds after the change — its sub-chain is safe to skip.
    Preserved,
    /// The change alters the interface the relier depends on — the real blast radius.
    Renegotiated,
}

/// Direction of a contract relative to the edited symbol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrontierDir {
    /// A caller UP-chain relies on the edited symbol (blast direction).
    Upstream,
    /// The edited symbol relies on a callee DOWN-chain (firewall).
    Downstream,
}

/// One edit site: the symbol being changed and how.
#[derive(Clone, Debug)]
pub struct EditSite {
    /// Content-addressed id of the symbol being edited.
    pub symbol: Hash,
    /// How the symbol changes.
    pub kind: ChangeKind,
}

/// The proposed change attached to a [`crate::packet::TaskRequest`].
#[derive(Clone, Debug, Default)]
pub struct ProposedChange {
    /// The symbols being edited and their change kinds.
    pub edit_sites: Vec<EditSite>,
}

/// A single test-anchored edge contract on the preserved/renegotiated frontier.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EdgeContract {
    /// The party that RELIES-ON the other (source of the `Calls` edge).
    pub relier: Hash,
    /// Name path of the relier (empty if absent from the index).
    pub relier_name_path: String,
    /// The party RELIED-ON (destination of the `Calls` edge).
    pub relied_on: Hash,
    /// Name path of the relied-on symbol.
    pub relied_on_name_path: String,
    /// Confidence of the underlying `Calls` edge.
    pub edge_confidence: Confidence,
    /// Hops from the nearest edit site (1 = direct).
    pub hops: u32,
    /// Direction relative to the edited symbol.
    pub direction: FrontierDir,
    /// Preserved (firewall) vs Renegotiated (real blast).
    pub status: ContractStatus,
    /// Trust tier: `T1` when a test covers the relier, else `T0`.
    pub tier: Tier,
    /// The `TestsCovers` test symbol guarding this contract, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_test: Option<Hash>,
    /// Name path of the guarding test symbol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_test_name_path: Option<String>,
}

/// Map an edit-site change kind to its up-chain contract status.
///
/// A signature/removal/move renegotiates every caller's reliance; a body-only
/// change (or an addition, which has no prior callers) preserves it.
#[must_use]
pub fn upstream_status(kind: ChangeKind) -> ContractStatus {
    match kind {
        ChangeKind::SignatureModified | ChangeKind::Removed | ChangeKind::Moved => {
            ContractStatus::Renegotiated
        }
        ChangeKind::BodyModified | ChangeKind::Added => ContractStatus::Preserved,
    }
}
```

Add the module to `crates/codedb-context/src/lib.rs` (after `pub mod context;`):

```rust
pub mod contracts;
```

4. Run to PASS: `cargo test -p codedb-context contracts::tests` → 3 passed.

5. Commit: `feat(context): add EdgeContract/Tier/ProposedChange data model for P2 contract frontier`.

---

## Task 2: Serve-plumbing — struct fields + codedb-context-internal literal sweep

**Files.** Modify `crates/codedb-context/src/packet.rs` (definitions + 2 literals), `crates/codedb-context/src/context.rs` (`base_req` + placeholder assembly), `crates/codedb-context/src/{seed.rs,rank.rs,pack.rs}` + `tests/properties.rs` (test literals). Test in-file `packet.rs`.

This task keeps `cargo test -p codedb-context` green after the field additions. Cross-crate literals are swept in Task 5 (those crates are not compiled by `-p codedb-context`).

**Steps.**

1. Write the failing byte-identity tests. Add to `mod tests` in `crates/codedb-context/src/packet.rs`:

```rust
#[test]
fn no_contracts_packet_is_byte_identical_to_v1_baseline() {
    let mut p = minimal_packet();
    p.contracts = vec![];
    let json = serde_json::to_string_pretty(&p).expect("serialize");
    assert!(
        !json.contains("\"contracts\""),
        "contracts=[] must produce no 'contracts' key; got: {json}"
    );
}

#[test]
fn some_contracts_gain_contracts_key() {
    use crate::contracts::{ContractStatus, EdgeContract, FrontierDir, Tier};
    let mut p = minimal_packet();
    p.contracts = vec![EdgeContract {
        relier: Hash::of(b"c"),
        relier_name_path: "crate::a::caller".into(),
        relied_on: Hash::of(b"t"),
        relied_on_name_path: "crate::b::target".into(),
        edge_confidence: Confidence::Exact,
        hops: 1,
        direction: FrontierDir::Upstream,
        status: ContractStatus::Renegotiated,
        tier: Tier::T1,
        guard_test: None,
        guard_test_name_path: None,
    }];
    let json = serde_json::to_string(&p).expect("serialize");
    assert!(json.contains("\"contracts\""), "contracts=[..] must produce key; got {json}");
    assert!(json.contains("Renegotiated"));
}
```

(`Confidence` and `Hash` are already imported at packet.rs top-level and re-exported into `mod tests` via `use super::*;`.)

2. Run — expect FAIL (`no field 'contracts'`, `minimal_packet` literal missing the field): `cargo test -p codedb-context packet::tests::no_contracts_packet_is_byte_identical_to_v1_baseline` → `error[E0560]/E0609`.

3. Implement.

   a. `packet.rs` — add the trailing field to `struct ContextPacket` (after `mem_used_tokens`, line 182), copying the `skip_serializing_if` precedent:

```rust
    /// Preserved/renegotiated contract frontier for a proposed change.
    ///
    /// Empty (and absent from JSON) when `TaskRequest::proposed_change` was `None`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contracts: Vec<crate::contracts::EdgeContract>,
```

   b. `packet.rs` — add the input field to `struct TaskRequest` (after `reclaim_mem`, line 35). `TaskRequest` is not `Serialize`, so no serde attrs:

```rust
    /// Optional proposed change; when `Some`, the pipeline computes and serves the
    /// preserved/renegotiated contract frontier for its edit sites.
    pub proposed_change: Option<crate::contracts::ProposedChange>,
```

   c. `packet.rs` — patch the two `ContextPacket { .. }` test literals to add `contracts: vec![],` before the closing brace: `minimal_packet()` (line 211) and `p_with_none` in `memory_none_packet_is_byte_identical_to_v1_baseline` (line 283).

   d. `context.rs` — patch `base_req()` (line 221) to add `proposed_change: None,`; and add a **placeholder** `contracts: Vec::new(),` to the `Ok(ContextPacket { .. })` assembly (line 130, after `mem_used_tokens: packed.mem_used,`). Task 5 replaces the placeholder with the computed frontier.

   e. Patch the remaining codedb-context `TaskRequest` test literals with `proposed_change: None,` (each is a full literal; those already using `..base_req()`/`..req_reclaim.clone()` need no change):
   - `src/seed.rs`: lines 374, 436, 481, 517, 551, 598, 650, 724, 802
   - `src/rank.rs`: lines 349, 565, 640
   - `src/pack.rs`: lines 546, 900, 912, 969 (line 980 uses `..req_reclaim.clone()` — skip)
   - `tests/properties.rs`: lines 153, 229, 364, 418

4. Run to PASS: `cargo test -p codedb-context` (whole crate, to catch every touched literal) → all green (existing `memory_none…`, `with_view_header…` byte-identity tests still pass — `contracts` skips when empty).

5. Commit: `feat(context): thread proposed_change input and contracts section through packet types`.

---

## Task 3: `guard_test_for` — anchor a contract's tier to a `TestsCovers` edge

**Files.** Modify `crates/codedb-context/src/contracts.rs`; Test in-file.

The fixture below is restructured vs the recon's `connect`/`disconnect` fixture: a test covers the **non-test intermediate** `disconnect` (which relies on the leaf `connect`), plus an uncalled `orphan`. This is what makes a T1 upstream contract arise in Task 4 — the direct caller of an edited leaf is otherwise the test itself, and `guard_test_for(test)` is always `None` (nothing covers a test).

**Steps.**

1. Write the failing fixture test. Add to `contracts.rs` `mod tests`:

```rust
use codedb_query::index::Indexes;

/// Fixture: `connect` (leaf), `disconnect` (relies on connect), `orphan` (uncalled),
/// and `#[test] fn t()` that covers `disconnect` (⇒ TestsCovers t→disconnect, and
/// transitively t→connect at depth 2). Mirrors the proven `expand.rs`/`derived_edges`
/// pattern (bare free-function calls yield `Calls` edges).
fn build_fixture() -> (tempfile::TempDir, codedb_store::ObjectStore, Hash) {
    use codedb_extract::extract_commit;
    use codedb_resolve::{resolve_snapshot, ResolveOpts};
    use codedb_store::{read_current, ObjectStore};
    use std::process::Command;
    let git = |repo: &std::path::Path, args: &[&str]| {
        assert!(Command::new("git").arg("-C").arg(repo).args(args).status().expect("git").success());
    };
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let store = tmp.path().join("store");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir");
    std::fs::write(
        repo.join("src/lib.rs"),
        b"pub fn connect() {}\n\
          pub fn disconnect() { connect(); }\n\
          pub fn orphan() {}\n\
          #[cfg(test)]\nmod tests {\n use super::*;\n #[test]\n fn t() { disconnect(); }\n}\n",
    ).expect("write");
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "t@e.com"]);
    git(&repo, &["config", "user.name", "T"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);
    extract_commit(&repo, "HEAD", &store).expect("extract");
    resolve_snapshot(&store, ResolveOpts { strict: false, test_depth: 2 }).expect("resolve");
    let root = read_current(&store).expect("read_current");
    let os = ObjectStore::open(&store).expect("open");
    (tmp, os, root)
}

#[test]
fn guard_test_for_finds_covering_test_of_disconnect() {
    let (_tmp, os, root) = build_fixture();
    let ix = Indexes::build(&os, root).expect("build");
    let disconnect = *ix.by_name.get("disconnect").and_then(|v| v.first()).expect("disconnect id");
    let guard = guard_test_for(&ix, disconnect);
    assert!(guard.is_some(), "disconnect must be guarded by test `t` via TestsCovers");
    let (_test_id, name) = guard.unwrap();
    assert!(name.contains("::t") || name.ends_with('t'), "guard name_path was {name}");
}

#[test]
fn guard_test_for_unguarded_symbol_is_none() {
    let (_tmp, os, root) = build_fixture();
    let ix = Indexes::build(&os, root).expect("build");
    // `orphan` is called by nothing and covered by no test → no TestsCovers into it.
    let orphan = *ix.by_name.get("orphan").and_then(|v| v.first()).expect("orphan id");
    assert!(guard_test_for(&ix, orphan).is_none(), "orphan should be unguarded");
}
```

2. Run — expect FAIL (`cannot find function 'guard_test_for'`): `cargo test -p codedb-context contracts::tests::guard_test_for_finds_covering_test_of_disconnect` → `error[E0425]`.

3. Implement. Add to `contracts.rs` (before `#[cfg(test)]`). Scans `edges_in[sym]` for a `TestsCovers` edge whose `other` (source in `edges_in`) is the covering test — grounded in `EdgeRef{kind, other, confidence, edge_id}` (index.rs:33) and the `tests_for` pattern (query.rs:498). Adjacency is pre-sorted `(kind, Reverse(confidence), edge_id)`, so "first" is the highest-confidence deterministic guard:

```rust
use codedb_query::index::Indexes;
use codedb_resolve::{EdgeKind, Endpoint};

/// Return the first `TestsCovers` test symbol covering `sym`, with its name path.
#[must_use]
pub fn guard_test_for(ix: &Indexes, sym: Hash) -> Option<(Hash, String)> {
    let in_edges = ix.edges_in.get(&sym)?;
    for er in in_edges {
        if er.kind != EdgeKind::TestsCovers {
            continue;
        }
        if let Endpoint::Symbol(test) = er.other {
            let name = ix.symbols.get(&test).map(|s| s.name_path.clone()).unwrap_or_default();
            return Some((test, name));
        }
    }
    None
}

/// Fully-qualified name of a symbol id, or empty string if absent.
fn name_of(ix: &Indexes, id: Hash) -> String {
    ix.symbols.get(&id).map(|s| s.name_path.clone()).unwrap_or_default()
}
```

(Dependencies already present: `codedb-context/Cargo.toml` lists `codedb-query`/`codedb-extract`/`codedb-resolve`/`codedb-store` under `[dependencies]` and `tempfile` under `[dev-dependencies]` — verified.)

4. Run to PASS: `cargo test -p codedb-context contracts::tests::guard_test_for` → 2 passed.

5. Commit: `feat(context): guard_test_for anchors a contract tier to its TestsCovers edge`.

---

## Task 4: `contract_frontier` — bounded bidirectional classification

**Files.** Modify `crates/codedb-context/src/contracts.rs`; Test in-file.

**Steps.**

1. Write the failing frontier tests. Add to `contracts.rs` `mod tests`:

```rust
#[test]
fn signature_change_renegotiates_direct_caller_and_tiers_it() {
    // Seed on the leaf `connect`; `disconnect` relies on it and is covered by `t`.
    let (_tmp, os, root) = build_fixture();
    let ix = Indexes::build(&os, root).expect("build");
    let connect = *ix.by_name.get("connect").and_then(|v| v.first()).expect("connect id");

    let change = ProposedChange {
        edit_sites: vec![EditSite { symbol: connect, kind: ChangeKind::SignatureModified }],
    };
    let frontier = contract_frontier(&ix, &change, MAX_CONTRACT_DEPTH, Confidence::Textual);

    let up: Vec<&EdgeContract> =
        frontier.iter().filter(|c| c.direction == FrontierDir::Upstream).collect();
    assert!(!up.is_empty(), "at least one upstream caller of connect expected");
    assert!(up.iter().all(|c| c.status == ContractStatus::Renegotiated),
        "signature change must renegotiate every upstream contract");
    // `disconnect` is a non-test caller of connect, covered by test `t` ⇒ its contract is T1.
    assert!(up.iter().any(|c| c.tier == Tier::T1),
        "a test-guarded upstream contract must be T1; got {:?}",
        up.iter().map(|c| (c.tier, &c.relier_name_path)).collect::<Vec<_>>());
}

#[test]
fn body_change_preserves_upstream_contracts() {
    let (_tmp, os, root) = build_fixture();
    let ix = Indexes::build(&os, root).expect("build");
    let connect = *ix.by_name.get("connect").and_then(|v| v.first()).expect("connect id");
    let change = ProposedChange {
        edit_sites: vec![EditSite { symbol: connect, kind: ChangeKind::BodyModified }],
    };
    let frontier = contract_frontier(&ix, &change, MAX_CONTRACT_DEPTH, Confidence::Textual);
    assert!(
        frontier.iter().filter(|c| c.direction == FrontierDir::Upstream)
            .all(|c| c.status == ContractStatus::Preserved),
        "body-only change must preserve all upstream contracts"
    );
}

#[test]
fn frontier_is_deterministic() {
    let (_tmp, os, root) = build_fixture();
    let ix = Indexes::build(&os, root).expect("build");
    let connect = *ix.by_name.get("connect").and_then(|v| v.first()).expect("connect id");
    let change = ProposedChange {
        edit_sites: vec![EditSite { symbol: connect, kind: ChangeKind::SignatureModified }],
    };
    let a = contract_frontier(&ix, &change, MAX_CONTRACT_DEPTH, Confidence::Textual);
    let b = contract_frontier(&ix, &change, MAX_CONTRACT_DEPTH, Confidence::Textual);
    assert_eq!(a, b, "contract_frontier must be byte-deterministic across calls");
}

#[test]
fn confidence_floor_excludes_weak_edges() {
    let (_tmp, os, root) = build_fixture();
    let ix = Indexes::build(&os, root).expect("build");
    let connect = *ix.by_name.get("connect").and_then(|v| v.first()).expect("connect id");
    let change = ProposedChange {
        edit_sites: vec![EditSite { symbol: connect, kind: ChangeKind::SignatureModified }],
    };
    let exact = contract_frontier(&ix, &change, MAX_CONTRACT_DEPTH, Confidence::Exact);
    let textual = contract_frontier(&ix, &change, MAX_CONTRACT_DEPTH, Confidence::Textual);
    assert!(exact.len() <= textual.len(),
        "Exact floor ({}) must yield <= contracts than Textual floor ({})",
        exact.len(), textual.len());
    assert!(exact.iter().all(|c| c.edge_confidence >= Confidence::Exact));
}
```

2. Run — expect FAIL (`cannot find function 'contract_frontier'` / const `MAX_CONTRACT_DEPTH`): `cargo test -p codedb-context contracts::tests::signature_change_renegotiates_direct_caller_and_tiers_it` → `error[E0425]/E0433`.

3. Implement. Add to `contracts.rs` (before `#[cfg(test)]`). The up-chain BFS reuses the inbound-adjacency + confidence-floor pattern from `expand.rs` (`ix.edges_in`, `EdgeRef.confidence < floor` skip, symbol-endpoint-only traversal):

```rust
use std::collections::{HashSet, VecDeque};

/// Maximum inbound BFS depth for transitive reliers (up-chain blast bound).
/// Matches `crate::expand::MAX_DEPTH`.
pub const MAX_CONTRACT_DEPTH: u32 = 2;

/// Compute the preserved/renegotiated contract frontier for a proposed change.
///
/// For each edit site `X`:
/// - **Up-chain (blast).** A bounded inbound BFS over `Calls` edges (`edges_in`,
///   confidence `>= floor`) collects every symbol that transitively relies on `X`.
///   Each relier yields an [`EdgeContract`] whose [`ContractStatus`] is
///   [`upstream_status`] of `X`'s change kind and whose [`Tier`] is `T1` iff a
///   `TestsCovers` test guards the *relier*.
/// - **Down-chain (firewall).** Direct outbound `Calls` edges (`X` relies-on `D`)
///   are emitted as [`FrontierDir::Downstream`] [`ContractStatus::Preserved`]
///   contracts (editing `X` cannot change what `D` promises).
///
/// Output is deduped by `(direction, relier, relied_on)` and sorted deterministically.
#[must_use]
pub fn contract_frontier(
    ix: &Indexes,
    change: &ProposedChange,
    max_depth: u32,
    floor: Confidence,
) -> Vec<EdgeContract> {
    let mut out: Vec<EdgeContract> = Vec::new();
    let edit_set: HashSet<Hash> = change.edit_sites.iter().map(|e| e.symbol).collect();

    for site in &change.edit_sites {
        let status = upstream_status(site.kind);

        // ---- Up-chain: bounded inbound BFS over Calls edges. ----
        let mut visited: HashSet<Hash> = HashSet::new();
        visited.insert(site.symbol);
        let mut queue: VecDeque<(Hash, u32)> = VecDeque::new();
        queue.push_back((site.symbol, 0));

        while let Some((node, depth)) = queue.pop_front() {
            if depth >= max_depth {
                continue;
            }
            let in_edges = match ix.edges_in.get(&node) {
                Some(v) => v,
                None => continue,
            };
            for er in in_edges {
                if er.kind != EdgeKind::Calls || er.confidence < floor {
                    continue;
                }
                let caller = match er.other {
                    Endpoint::Symbol(h) => h,
                    _ => continue, // File / RefOccurrence / External / Opaque are not reliers
                };
                if !ix.symbols.contains_key(&caller) || !visited.insert(caller) {
                    continue;
                }
                let hops = depth + 1;
                let (guard_test, guard_name) = match guard_test_for(ix, caller) {
                    Some((t, n)) => (Some(t), Some(n)),
                    None => (None, None),
                };
                let tier = if guard_test.is_some() { Tier::T1 } else { Tier::T0 };
                out.push(EdgeContract {
                    relier: caller,
                    relier_name_path: name_of(ix, caller),
                    relied_on: node,
                    relied_on_name_path: name_of(ix, node),
                    edge_confidence: er.confidence,
                    hops,
                    direction: FrontierDir::Upstream,
                    status,
                    tier,
                    guard_test,
                    guard_test_name_path: guard_name,
                });
                queue.push_back((caller, hops));
            }
        }

        // ---- Down-chain: direct firewalls (X relies-on D). ----
        if let Some(out_edges) = ix.edges_out.get(&site.symbol) {
            let mut seen_down: HashSet<Hash> = HashSet::new();
            for er in out_edges {
                if er.kind != EdgeKind::Calls || er.confidence < floor {
                    continue;
                }
                let callee = match er.other {
                    Endpoint::Symbol(h) => h,
                    _ => continue,
                };
                if edit_set.contains(&callee)
                    || !ix.symbols.contains_key(&callee)
                    || !seen_down.insert(callee)
                {
                    continue;
                }
                let (guard_test, guard_name) = match guard_test_for(ix, callee) {
                    Some((t, n)) => (Some(t), Some(n)),
                    None => (None, None),
                };
                let tier = if guard_test.is_some() { Tier::T1 } else { Tier::T0 };
                out.push(EdgeContract {
                    relier: site.symbol,
                    relier_name_path: name_of(ix, site.symbol),
                    relied_on: callee,
                    relied_on_name_path: name_of(ix, callee),
                    edge_confidence: er.confidence,
                    hops: 1,
                    direction: FrontierDir::Downstream,
                    status: ContractStatus::Preserved,
                    tier,
                    guard_test,
                    guard_test_name_path: guard_name,
                });
            }
        }
    }

    out.sort_by(|a, b| {
        dir_ord(a.direction)
            .cmp(&dir_ord(b.direction))
            .then_with(|| status_ord(a.status).cmp(&status_ord(b.status)))
            .then_with(|| a.relier_name_path.cmp(&b.relier_name_path))
            .then_with(|| a.relier.cmp(&b.relier))
            .then_with(|| a.relied_on.cmp(&b.relied_on))
    });
    out.dedup_by(|a, b| {
        a.direction == b.direction && a.relier == b.relier && a.relied_on == b.relied_on
    });
    out
}

/// Stable sort rank for a direction (Upstream first — the blast frontier).
fn dir_ord(d: FrontierDir) -> u8 {
    match d {
        FrontierDir::Upstream => 0,
        FrontierDir::Downstream => 1,
    }
}

/// Stable sort rank for a status (Renegotiated first — the actionable set).
fn status_ord(s: ContractStatus) -> u8 {
    match s {
        ContractStatus::Renegotiated => 0,
        ContractStatus::Preserved => 1,
    }
}
```

> Semantic note (by design): all upstream hops of an edit site inherit the site's `status` (a signature change to `X` flags every transitive relier as needs-recheck, per the design's "flag every dependent of the OLD contract"). This is deliberately conservative; hop-2 reliers are usually T0 and excluded from scoring, so it does not affect the kill-metric.

4. Run to PASS: `cargo test -p codedb-context contracts::tests` → all green.

5. Commit: `feat(context): contract_frontier classifies preserved/renegotiated blast with tiers`.

---

## Task 5: Assemble the frontier + full cross-crate literal sweep

**Files.** Modify `crates/codedb-context/src/context.rs` (real assembly); cross-crate literal patches (see list); Test in-file `context.rs`.

**Steps.**

1. Write the failing integration test. Add to `crates/codedb-context/src/context.rs` `mod tests` (uses the existing `build_two_file_fixture` where `caller` in `a.rs` calls `target` in `b.rs` via an `Exact` cross-file `Calls` edge):

```rust
#[test]
fn frontier_served_on_packet_for_signature_change_of_target() {
    use crate::contracts::{ChangeKind, ContractStatus, EditSite, FrontierDir, ProposedChange};
    let (_tmp, os, root) = build_two_file_fixture();
    let ix = Indexes::build(&os, root).expect("build");
    let target = *ix.by_name.get("target").and_then(|v| v.first()).expect("target id");

    let req = TaskRequest {
        proposed_change: Some(ProposedChange {
            edit_sites: vec![EditSite { symbol: target, kind: ChangeKind::SignatureModified }],
        }),
        ..base_req()
    };
    let packet = context_for_task(&os, root, &req).expect("context_for_task");

    // The cross-file caller (src/a.rs::caller) must appear as a Renegotiated upstream contract.
    let up = packet.contracts.iter().find(|c|
        c.direction == FrontierDir::Upstream && c.relier_name_path.contains("caller"));
    assert!(up.is_some(), "cross-file caller must be an upstream contract; contracts={:?}",
        packet.contracts.iter().map(|c| (&c.relier_name_path, c.status)).collect::<Vec<_>>());
    assert_eq!(up.unwrap().status, ContractStatus::Renegotiated);
}

#[test]
fn no_proposed_change_yields_empty_contracts() {
    let (_tmp, os, root) = build_two_file_fixture();
    let packet = context_for_task(&os, root, &base_req()).expect("context_for_task");
    assert!(packet.contracts.is_empty(), "no proposed_change => no contracts served");
}
```

(This fixture has no tests, so `caller`→`target` is a T0 contract — the assertions check presence + status only, not tier; T0 is expected here.)

2. Run — expect FAIL (`frontier_served…` gets empty `packet.contracts` because Task 2 left a `Vec::new()` placeholder): assertion failure.

3. Implement.

   a. `context.rs` — compute the frontier before the assembly (reuse the already-built `ix` and `req.confidence_floor`); insert immediately before `Ok(ContextPacket { .. })` at line 130:

```rust
    // ------------------------------------------------------------------
    // Contract frontier (only when a proposed change is supplied).
    // ------------------------------------------------------------------
    let contracts = match &req.proposed_change {
        Some(change) => crate::contracts::contract_frontier(
            &ix,
            change,
            crate::contracts::MAX_CONTRACT_DEPTH,
            req.confidence_floor,
        ),
        None => Vec::new(),
    };
```

   b. `context.rs` — replace the Task 2 placeholder `contracts: Vec::new(),` in the `Ok(ContextPacket { .. })` literal with `contracts,`.

   c. **Cross-crate `ContextPacket` literal sweep** — add `contracts: vec![],` to each (all full literals, no `..spread`):
   - `crates/codedb/src/main.rs:847`
   - `crates/codedb-memory/src/record.rs:364`
   - `crates/codedb-freshsim/src/sim.rs:199`
   - `crates/codedb-barrier/src/stale.rs:213` and `:357`
   - `crates/codedb-barrier/src/barrier.rs:399`
   - `crates/codedb-barrier/src/packet_view.rs:154`
   - `crates/codedb-barrier/tests/gate_properties.rs:117`
   - `crates/codedb-bench/src/metrics.rs:439` (test helper `make_minimal_packet`)
   - `crates/codedb-bench/tests/connection_wiring.rs:171`

   d. **Cross-crate `TaskRequest` literal sweep** — add `proposed_change: None,` to each production/test literal:
   - `crates/codedb/src/main.rs:1320` (`base_req`)
   - `crates/codedb/src/storyline_b.rs:614`
   - `crates/codedb-bench/src/codedb_arm.rs:79`
   - `crates/codedb-memory/src/gate/longitudinal.rs:226` (`base_req`)
   - `crates/codedb-memory/src/context_memory.rs:760`, `:901` (test literals)

   e. `crates/codedb-memory/src/context_memory.rs:356` — `augmented_req` is a **full literal** (not a clone). Propagate the field so the memory-augmented serve path does not silently drop the frontier:

```rust
        proposed_change: base_req.proposed_change.clone(),
```

4. Run to PASS:
- `cargo test -p codedb-context` → green (both new tests).
- `cargo build --workspace` → green (every literal patched; verify with `rg -n "ContextPacket \{|TaskRequest \{" --glob '**/*.rs'` if any E0063 remains).

5. Commit: `feat(context): assemble contract frontier into ContextPacket; sweep all packet literals`.

---

## Task 6: `FrontierScore` — the deterministic pure scorer (kill-metric math)

**Files.** Modify `crates/codedb-bench/src/metrics.rs`; Test in-file.

**Steps.**

1. Write the failing scorer tests. Add to `crates/codedb-bench/src/metrics.rs` `#[cfg(test)] mod tests`:

```rust
#[test]
fn score_frontier_preserved_precision_and_recall() {
    use codedb_context::contracts::{ContractStatus, EdgeContract, FrontierDir, Tier};
    use codedb_store::Hash;
    let mk = |relier: &[u8], status, guard: Option<&[u8]>| EdgeContract {
        relier: Hash::of(relier),
        relier_name_path: String::from_utf8_lossy(relier).into_owned(),
        relied_on: Hash::of(b"X"),
        relied_on_name_path: "X".into(),
        edge_confidence: codedb_resolve::Confidence::Exact,
        hops: 1,
        direction: FrontierDir::Upstream,
        status,
        tier: if guard.is_some() { Tier::T1 } else { Tier::T0 },
        guard_test: guard.map(Hash::of),
        guard_test_name_path: guard.map(|g| String::from_utf8_lossy(g).into_owned()),
    };
    let contracts = vec![
        mk(b"a", ContractStatus::Renegotiated, Some(b"ta")), // guard fails ⇒ correct catch
        mk(b"b", ContractStatus::Preserved,    Some(b"tb")), // guard passes ⇒ safe firewall
        mk(b"c", ContractStatus::Preserved,    Some(b"tc")), // guard FAILS ⇒ preserved violation!
        mk(b"d", ContractStatus::Renegotiated, None),        // T0 ⇒ excluded from scoring
    ];
    let oracle = |t: &Hash| -> Option<bool> {
        if *t == Hash::of(b"ta") { Some(false) }
        else if *t == Hash::of(b"tb") { Some(true) }
        else if *t == Hash::of(b"tc") { Some(false) }
        else { None }
    };
    let s = score_frontier(&contracts, &oracle);
    assert_eq!(s.preserved_safe, 1);        // b
    assert_eq!(s.preserved_violations, 1);  // c
    assert_eq!(s.renegotiated_caught, 1);   // a
    assert_eq!(s.actual_breaks, 2);         // a, c both broke
    assert!((s.preserved_precision() - 0.5).abs() < 1e-6);   // 1/(1+1)
    assert!((s.renegotiated_recall() - 0.5).abs() < 1e-6);   // 1/2
}

#[test]
fn score_frontier_empty_is_perfect_and_vacuous() {
    let s = score_frontier(&[], &|_: &codedb_store::Hash| None);
    assert_eq!(s.preserved_precision(), 1.0, "no preserved ⇒ precision vacuously 1.0");
    assert_eq!(s.renegotiated_recall(), 1.0, "no breaks ⇒ recall vacuously 1.0");
}
```

2. Run — expect FAIL (`cannot find function 'score_frontier'` / type `FrontierScore`): `cargo test -p codedb-bench metrics::tests::score_frontier_preserved_precision_and_recall` → `error[E0425]`.

3. Implement. Add to `crates/codedb-bench/src/metrics.rs`. **Do not** re-import `Hash` — metrics.rs already imports `codedb_store::Hash` (line 11); add only the contracts import:

```rust
use codedb_context::contracts::{ContractStatus, EdgeContract, FrontierDir, Tier};

/// Frontier-correctness tally scored against a per-guard-test pass/fail oracle.
///
/// Only **upstream, T1** contracts are scored: their guard test (covering the
/// relier) is the machine-checkable oracle of whether the reliance held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrontierScore {
    /// Preserved contracts whose guard test PASSED at child (correct firewalls).
    pub preserved_safe: u32,
    /// Preserved contracts whose guard test FAILED at child (silent-regression errors).
    pub preserved_violations: u32,
    /// Renegotiated contracts whose guard test FAILED at child (correct catches).
    pub renegotiated_caught: u32,
    /// Total upstream-T1 contracts whose guard test actually FAILED at child.
    pub actual_breaks: u32,
}

impl FrontierScore {
    /// Fraction of scored Preserved contracts that were actually safe.
    ///
    /// `1.0` when there are no Preserved contracts (vacuous). Below `1.0` means a
    /// served firewall actually broke — the fail-closed gate failure.
    #[must_use]
    pub fn preserved_precision(&self) -> f32 {
        let denom = self.preserved_safe + self.preserved_violations;
        if denom == 0 { 1.0 } else { self.preserved_safe as f32 / denom as f32 }
    }

    /// Fraction of actual breaks that were served as Renegotiated.
    ///
    /// `1.0` when nothing actually broke (vacuous).
    #[must_use]
    pub fn renegotiated_recall(&self) -> f32 {
        if self.actual_breaks == 0 { 1.0 } else {
            self.renegotiated_caught as f32 / self.actual_breaks as f32
        }
    }
}

/// Score a served frontier against a guard-test oracle `passed(test_hash) -> Option<bool>`.
///
/// `Some(true)` = the guard test passed at child, `Some(false)` = failed, `None` =
/// no result (guard could not be run) — such contracts are skipped. Only
/// `Upstream` + `Tier::T1` contracts with a runnable guard are counted.
#[must_use]
pub fn score_frontier(
    contracts: &[EdgeContract],
    passed: &dyn Fn(&Hash) -> Option<bool>,
) -> FrontierScore {
    let mut s = FrontierScore {
        preserved_safe: 0, preserved_violations: 0, renegotiated_caught: 0, actual_breaks: 0,
    };
    for c in contracts {
        if c.direction != FrontierDir::Upstream || c.tier != Tier::T1 {
            continue;
        }
        let guard = match &c.guard_test {
            Some(g) => g,
            None => continue,
        };
        let test_passed = match passed(guard) {
            Some(p) => p,
            None => continue,
        };
        let broke = !test_passed;
        if broke {
            s.actual_breaks += 1;
        }
        match c.status {
            ContractStatus::Preserved => {
                if broke { s.preserved_violations += 1; } else { s.preserved_safe += 1; }
            }
            ContractStatus::Renegotiated => {
                if broke { s.renegotiated_caught += 1; }
            }
        }
    }
    s
}
```

(`codedb-bench/Cargo.toml` already depends on `codedb-context` + `codedb-store` — verified via `codedb_arm.rs`/`snapshot.rs`.)

4. Run to PASS: `cargo test -p codedb-bench metrics::tests::score_frontier` → 2 passed.

5. Commit: `feat(bench): FrontierScore + score_frontier — preserved-precision/renegotiated-recall math`.

---

## Task 7: Seeded harness + full-suite guard-test oracle

**Files.** Create `crates/codedb-bench/src/contract_gate.rs`; Modify `crates/codedb-bench/src/lib.rs`; Test in-file `contract_gate.rs`.

The oracle runs the **whole** child test suite once and parses per-test `test <path> ... ok|FAILED` lines. This is deliberate: running individual filters (`cargo test <filter> -- --exact`) fails **open** — a mismatched filter runs 0 tests and exits `0` ("passed"), silently masking real breaks. A compile failure at child produces no `test … ok` lines, so all guards resolve to `None` and the run fails **closed** to `Inconclusive`. The fixture uses **behaviour** changes (not arity changes) so the child always compiles and each guard test's pass/fail is independent (an arity break would fail the whole test binary's compilation and poison every sibling test's oracle).

**Steps.**

1. Write the failing seeded-harness test. Create `crates/codedb-bench/src/contract_gate.rs` with tests first:

```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_signature_break_is_caught_body_change_is_safe() {
        let scenario = SeededChange::two_case_fixture();
        let outcome = run_seeded_case(&scenario).expect("run seeded case");
        // Fail-closed: no preserved firewall may actually break.
        assert_eq!(outcome.score.preserved_violations, 0,
            "a Preserved firewall broke: {:?}", outcome.score);
        assert!(outcome.score.preserved_precision() >= 1.0);
        // The renegotiated break must be caught.
        assert!(outcome.score.renegotiated_caught >= 1,
            "the signature break must be served as Renegotiated: {:?}", outcome.score);
        assert!(outcome.score.renegotiated_recall() >= 0.90);
    }
}
```

2. Run — expect FAIL (`SeededChange`, `run_seeded_case` undefined): `cargo test -p codedb-bench contract_gate::tests::seeded_signature_break_is_caught_body_change_is_safe` → `error[E0433]`.

3. Implement `contract_gate.rs`:

```rust
//! Seeded contract-frontier gate: the P2 kill-metric harness.
//!
//! Builds a synthetic cargo crate whose edit-kinds are known by construction,
//! serves the preserved/renegotiated frontier at the parent, then runs the child
//! test suite once and grades frontier correctness with
//! [`crate::metrics::score_frontier`].

use std::collections::{BTreeMap, HashMap};
use std::path::Path;
use std::process::Command;

use codedb_context::context::context_for_task;
use codedb_context::contracts::{ChangeKind, EditSite, ProposedChange};
use codedb_context::packet::TaskRequest;
use codedb_resolve::Confidence;
use codedb_store::Hash;

use crate::metrics::{score_frontier, FrontierScore};
use crate::replay::BenchError;
use crate::snapshot::build_parent_snapshot;

/// A seeded change: parent files, the edited child files, and the edit sites.
pub struct SeededChange {
    /// `(repo-relative path, content)` at the parent commit.
    pub parent_files: Vec<(String, String)>,
    /// `(repo-relative path, content)` at the child commit (the applied edit).
    pub child_files: Vec<(String, String)>,
    /// `(short symbol name, change kind)` describing the seeded edit sites.
    pub edit_sites: Vec<(String, ChangeKind)>,
}

/// Result of grading one seeded change.
pub struct SeededOutcome {
    /// The frontier-correctness tally.
    pub score: FrontierScore,
}

impl SeededChange {
    /// One renegotiated (signature) break + one preserved (body) safe case, in a
    /// single crate. Each guard test covers a *non-test intermediate* that relies on
    /// an edited leaf; both changes are behaviour-only so the child always compiles.
    #[must_use]
    pub fn two_case_fixture() -> Self {
        let parent_lib = "\
pub fn x_sig() -> u32 { 1 }
pub fn mid_sig() -> u32 { let a = x_sig(); a + 10 }
pub fn y_body() -> u32 { 2 }
pub fn mid_body() -> u32 { let a = y_body(); a + 20 }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t_sig() { let v = mid_sig(); assert_eq!(v, 11); }
    #[test]
    fn t_body() { let v = mid_body(); assert_eq!(v, 22); }
}
";
        // Child: x_sig behaviour changes ⇒ t_sig (covers mid_sig→x_sig) fails at runtime.
        //        y_body body changes but keeps its value ⇒ t_body passes.
        let child_lib = "\
pub fn x_sig() -> u32 { 5 }
pub fn mid_sig() -> u32 { let a = x_sig(); a + 10 }
pub fn y_body() -> u32 { 1 + 1 }
pub fn mid_body() -> u32 { let a = y_body(); a + 20 }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t_sig() { let v = mid_sig(); assert_eq!(v, 11); }
    #[test]
    fn t_body() { let v = mid_body(); assert_eq!(v, 22); }
}
";
        let cargo = "[package]\nname = \"seed\"\nversion = \"0.0.0\"\nedition = \"2021\"\n";
        SeededChange {
            parent_files: vec![
                ("Cargo.toml".into(), cargo.into()),
                ("src/lib.rs".into(), parent_lib.into()),
            ],
            child_files: vec![("src/lib.rs".into(), child_lib.into())],
            edit_sites: vec![
                ("x_sig".into(), ChangeKind::SignatureModified),
                ("y_body".into(), ChangeKind::BodyModified),
            ],
        }
    }
}

/// Build a two-commit git repo for `scenario`, returning `(tempdir, repo, parent_sha)`.
fn build_seeded_repo(
    scenario: &SeededChange,
) -> Result<(tempfile::TempDir, std::path::PathBuf, String), BenchError> {
    let tmp = tempfile::tempdir().map_err(BenchError::Io)?;
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).map_err(BenchError::Io)?;
    let git = |args: &[&str]| -> Result<(), BenchError> {
        let ok = Command::new("git").arg("-C").arg(&repo).args(args).status()
            .map_err(BenchError::Io)?.success();
        if ok { Ok(()) } else { Err(BenchError::Git(format!("git {args:?} failed"))) }
    };
    let write = |files: &[(String, String)]| -> Result<(), BenchError> {
        for (p, c) in files {
            let full = repo.join(p);
            if let Some(dir) = full.parent() { std::fs::create_dir_all(dir).map_err(BenchError::Io)?; }
            std::fs::write(full, c).map_err(BenchError::Io)?;
        }
        Ok(())
    };
    git(&["init", "-q", "-b", "main"])?;
    git(&["config", "user.email", "t@e.com"])?;
    git(&["config", "user.name", "T"])?;
    write(&scenario.parent_files)?;
    git(&["add", "-A"])?;
    git(&["commit", "-q", "-m", "parent"])?;
    let parent_sha = {
        let out = Command::new("git").arg("-C").arg(&repo).args(["rev-parse", "HEAD"])
            .output().map_err(BenchError::Io)?;
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    };
    write(&scenario.child_files)?;
    git(&["add", "-A"])?;
    git(&["commit", "-q", "-m", "child"])?;
    Ok((tmp, repo, parent_sha))
}

/// Last `::`-separated segment of a name path (e.g. `seed::tests::t_sig` -> `t_sig`).
fn short_seg(name: &str) -> &str {
    name.rsplit("::").next().unwrap_or(name)
}

/// Parse libtest human output into `test path -> passed`.
fn parse_test_results(out: &str) -> BTreeMap<String, bool> {
    let mut m = BTreeMap::new();
    for line in out.lines() {
        let line = line.trim();
        if let Some(rest) = line.strip_prefix("test ") {
            if let Some((name, verdict)) = rest.rsplit_once(" ... ") {
                let passed = match verdict.trim() {
                    "ok" => true,
                    "FAILED" => false,
                    _ => continue, // ignored / measured / summary lines
                };
                m.insert(name.trim().to_owned(), passed);
            }
        }
    }
    m
}

/// Run the whole child test suite once and return per-test pass/fail.
///
/// A compile failure yields no `test … ok` lines ⇒ empty map ⇒ every guard resolves
/// to `None` (fail-closed). Exit code is intentionally ignored (a failing test makes
/// `cargo test` exit non-zero but still emits the per-test lines we parse).
fn run_suite_at_child(repo: &Path) -> Result<BTreeMap<String, bool>, BenchError> {
    let out = Command::new("cargo")
        .arg("test")
        .current_dir(repo)
        .env("CARGO_NET_OFFLINE", "true")
        .output()
        .map_err(BenchError::Io)?;
    let mut buf = String::new();
    buf.push_str(&String::from_utf8_lossy(&out.stdout));
    buf.push_str(&String::from_utf8_lossy(&out.stderr));
    Ok(parse_test_results(&buf))
}

/// Grade one seeded change: serve the frontier at parent, run guard tests at child, score.
///
/// # Errors
/// Returns [`BenchError`] on git/store/test-runner failure. (Store errors convert via
/// the existing `impl From<StoreError> for BenchError` in `snapshot.rs`.)
pub fn run_seeded_case(scenario: &SeededChange) -> Result<SeededOutcome, BenchError> {
    let (_tmp, repo, parent_sha) = build_seeded_repo(scenario)?;

    // --- Serve the frontier at the PARENT snapshot. ---
    let snap = build_parent_snapshot(&repo, &parent_sha)?;
    let ix = &snap.ix;
    let mut edit_sites: Vec<EditSite> = Vec::new();
    for (name, kind) in &scenario.edit_sites {
        if let Some(id) = ix.by_name.get(name).and_then(|v| v.first()).copied() {
            edit_sites.push(EditSite { symbol: id, kind: *kind });
        }
    }
    let req = TaskRequest {
        text: String::new(),
        cursor: None,
        explicit_symbols: vec![],
        token_budget: 8192,
        confidence_floor: Confidence::Textual,
        memory_budget: None,
        advisory_candidates: vec![],
        memory_fragments: vec![],
        reclaim_mem: false,
        proposed_change: Some(ProposedChange { edit_sites }),
    };
    let packet = context_for_task(&snap.os, snap.root, &req)?;

    // --- Run the child suite once; build an oracle keyed by guard-test Hash. ---
    let results = run_suite_at_child(&repo)?;
    let mut oracle: HashMap<Hash, bool> = HashMap::new();
    for c in &packet.contracts {
        if let (Some(g), Some(name)) = (c.guard_test, c.guard_test_name_path.as_ref()) {
            let key = short_seg(name);
            if let Some((_, passed)) = results.iter().find(|(path, _)| short_seg(path) == key) {
                oracle.insert(g, *passed);
            }
        }
    }
    let score = score_frontier(&packet.contracts, &|g: &Hash| oracle.get(g).copied());
    Ok(SeededOutcome { score })
}
```

Register the module in `crates/codedb-bench/src/lib.rs`:

```rust
pub mod contract_gate;
```

4. Run to PASS (compile-heavy — allow 300s): `cargo test -p codedb-bench contract_gate::tests::seeded_signature_break_is_caught_body_change_is_safe -- --nocapture` → `preserved_violations == 0`, `renegotiated_caught >= 1`.

5. Commit: `feat(bench): seeded contract-frontier harness runs the child suite and scores`.

> VERIFY during Task 7: intra-file `Calls` edge confidence. `derived_edges::test_fn_covers_called_target` proves the `Calls(mid→leaf)`/`Calls(test→mid)` edges exist, but not their tier. If any resolves below `Textual`, lower the harness floor to `Confidence::Unknown` (nothing is `< Unknown`) so no `Calls` edge is dropped. Also VERIFY the nested-`cargo test` runs under `cargo xtask check`: the pattern is proven by `edit_stage::apply_and_test_passing_patch_succeeds` (nested `cargo test` in a worktree), but if outer `CARGO_TARGET_DIR`/`RUSTFLAGS` leak, add `.env_remove("CARGO_TARGET_DIR").env_remove("RUSTFLAGS")` to `run_suite_at_child`.

---

## Task 8: Frozen frontier gate decision rule

**Files.** Modify `crates/codedb-bench/src/contract_gate.rs`; Test in-file.

**Steps.**

1. Write the failing gate-evaluator tests. Add to `contract_gate.rs` `mod tests`:

```rust
#[test]
fn gate_passes_on_perfect_precision_and_full_recall() {
    let m = FrontierScore { preserved_safe: 3, preserved_violations: 0, renegotiated_caught: 2, actual_breaks: 2 };
    let (v, _r) = evaluate_frontier_gate(&m, &FrontierGateConfig::default());
    assert_eq!(v, FrontierVerdict::Continue);
}

#[test]
fn gate_fails_closed_on_any_preserved_violation() {
    let m = FrontierScore { preserved_safe: 9, preserved_violations: 1, renegotiated_caught: 5, actual_breaks: 6 };
    let (v, r) = evaluate_frontier_gate(&m, &FrontierGateConfig::default());
    assert_eq!(v, FrontierVerdict::OfflineOnly);
    assert!(r.iter().any(|s| s.contains("preserved_precision")));
}

#[test]
fn gate_fails_on_low_recall() {
    let m = FrontierScore { preserved_safe: 4, preserved_violations: 0, renegotiated_caught: 1, actual_breaks: 4 };
    let (v, _r) = evaluate_frontier_gate(&m, &FrontierGateConfig::default());
    assert_eq!(v, FrontierVerdict::OfflineOnly); // recall 0.25 < 0.90
}

#[test]
fn gate_inconclusive_when_no_breaks() {
    let m = FrontierScore { preserved_safe: 2, preserved_violations: 0, renegotiated_caught: 0, actual_breaks: 0 };
    let (v, _r) = evaluate_frontier_gate(&m, &FrontierGateConfig::default());
    assert_eq!(v, FrontierVerdict::Inconclusive);
}
```

2. Run — expect FAIL (`FrontierGateConfig`/`evaluate_frontier_gate`/`FrontierVerdict` undefined): `cargo test -p codedb-bench contract_gate::tests::gate_passes_on_perfect_precision_and_full_recall` → `error[E0433]`.

3. Implement. Add to `contract_gate.rs` (modeled on `codedb-freshsim/src/gate.rs::evaluate_gate`):

```rust
use serde::{Deserialize, Serialize};

/// Pre-registered thresholds for the P2 frontier gate.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FrontierGateConfig {
    /// Minimum preserved-precision. Fail-closed: default `1.0` (no firewall may break).
    pub preserved_precision_min: f32,
    /// Minimum renegotiated-recall. Default `0.90`.
    pub renegotiated_recall_min: f32,
    /// Minimum scored actual breaks required for an admissible (non-vacuous) run.
    pub min_actual_breaks: u32,
}

impl Default for FrontierGateConfig {
    fn default() -> Self {
        Self { preserved_precision_min: 1.0, renegotiated_recall_min: 0.90, min_actual_breaks: 1 }
    }
}

/// The frontier-gate verdict (mirrors the `codedb_freshsim` verdict shape).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrontierVerdict {
    /// Preserved-precision and renegotiated-recall both clear their thresholds.
    Continue,
    /// A threshold failed — the frontier is not trustworthy for online serving.
    OfflineOnly,
    /// Too few scored breaks to decide (vacuous / underpowered).
    Inconclusive,
}

/// Apply the frozen decision rule to a [`FrontierScore`].
///
/// Fail-closed precedence: any preserved violation (precision below `min`) is a hard
/// `OfflineOnly`; then insufficient breaks ⇒ `Inconclusive`; then recall below `min`
/// ⇒ `OfflineOnly`; else `Continue`.
#[must_use]
pub fn evaluate_frontier_gate(
    m: &FrontierScore,
    cfg: &FrontierGateConfig,
) -> (FrontierVerdict, Vec<String>) {
    let mut reasons = Vec::new();
    let precision = m.preserved_precision();
    let recall = m.renegotiated_recall();

    let precision_ok = precision + 1e-6 >= cfg.preserved_precision_min;
    reasons.push(format!(
        "{}: preserved_precision={:.4} (safe={}, violations={}) min={:.2}",
        if precision_ok { "PASS" } else { "FAIL" },
        precision, m.preserved_safe, m.preserved_violations, cfg.preserved_precision_min,
    ));
    if !precision_ok {
        return (FrontierVerdict::OfflineOnly, reasons);
    }

    if m.actual_breaks < cfg.min_actual_breaks {
        reasons.push(format!(
            "INCONCLUSIVE: actual_breaks={} < min_actual_breaks={}",
            m.actual_breaks, cfg.min_actual_breaks,
        ));
        return (FrontierVerdict::Inconclusive, reasons);
    }

    let recall_ok = recall + 1e-6 >= cfg.renegotiated_recall_min;
    reasons.push(format!(
        "{}: renegotiated_recall={:.4} (caught={}/{}) min={:.2}",
        if recall_ok { "PASS" } else { "FAIL" },
        recall, m.renegotiated_caught, m.actual_breaks, cfg.renegotiated_recall_min,
    ));
    if !recall_ok {
        return (FrontierVerdict::OfflineOnly, reasons);
    }
    (FrontierVerdict::Continue, reasons)
}
```

4. Run to PASS: `cargo test -p codedb-bench contract_gate::tests::gate_` → 4 passed.

5. Commit: `feat(bench): frozen frontier gate — fail-closed on preserved violations, recall floor 0.90`.

---

## Task 9: Closed-loop integration gate + `cargo xtask check`

**Files.** Create `crates/codedb-bench/tests/contract_frontier_gate.rs`; final governance sweep.

**Steps.**

1. Write the end-to-end gate test. Create `crates/codedb-bench/tests/contract_frontier_gate.rs`:

```rust
//! P2 kill-metric: seeded contract-frontier correctness → frozen gate verdict.

use codedb_bench::contract_gate::{
    evaluate_frontier_gate, run_seeded_case, FrontierGateConfig, FrontierVerdict, SeededChange,
};

#[test]
fn seeded_frontier_clears_the_frozen_gate() {
    let scenario = SeededChange::two_case_fixture();
    let outcome = run_seeded_case(&scenario).expect("run seeded case");

    // Fail-closed invariant: a served firewall must never actually break.
    assert_eq!(
        outcome.score.preserved_violations, 0,
        "preserved-that-broke = silent regression: {:?}", outcome.score
    );

    let (verdict, reasons) = evaluate_frontier_gate(&outcome.score, &FrontierGateConfig::default());
    assert_eq!(
        verdict, FrontierVerdict::Continue,
        "frontier gate must Continue on the seeded corpus; reasons:\n{}",
        reasons.join("\n")
    );
}
```

2. Run — expect the loop to drive end-to-end; failures here surface any wiring gap from Tasks 5–8: `cargo test -p codedb-bench --test contract_frontier_gate -- --nocapture` (allow 300s).

3. Fix any wiring surfaced (no new types — this task closes the loop).

4. Run to PASS + full governance:
- `cargo test -p codedb-bench --test contract_frontier_gate` → `Continue`.
- `cargo test -p codedb-context -p codedb-bench` → all green.
- `cargo build --workspace` → green (literal sweep complete).
- `cargo xtask check` (fmt + clippy `deny(unwrap_used)`/`missing_docs` + test + preflight). Confirm: every new `pub` item carries a `///` doc; no `.unwrap()`/`.expect()` outside `#[cfg(test)]` (`guard_test_for`/`contract_frontier`/`score_frontier`/`run_seeded_case` use `?`, `match`, and `.unwrap_or_default()`/`.unwrap_or(...)` — none are `unwrap_used`); `short_seg` uses `.next().unwrap_or(name)` (allowed, not `.unwrap()`).

5. Commit: `test(bench): closed-loop seeded frontier gate asserts Continue verdict (P2 kill-metric)`.

---

### Honest-scope notes carried into P2 (do not overclaim)

- **T1 scoring only.** The gate scores exactly the *upstream, test-guarded* contracts; T0 (unguarded) contracts are served for context but are advisory and excluded from precision/recall — the test verifies behaviour only for covered cases (the design's honest-scope clause).
- **Downstream firewalls are served, not scored.** An edited symbol's own test may break for reasons unrelated to a downstream callee, so downstream `Preserved` firewalls carry no clean oracle and are informational.
- **Change-kind is an input, not derived here.** P2 consumes `ChangeKind` per edit site (known-by-construction in the seeded gate). Deriving it from a real diff is `codedb-memory::compute_mechanical`'s `SymbolChange` job and is out of P2 scope; the plain-data `ChangeKind` copy avoids a `codedb-context → codedb-memory` dependency.
- **The seeded "signature change" is simulated by a behaviour change.** A true arity-breaking change collapses the per-test oracle (compile error fails the whole test binary), so the synthetic gate exercises the classify→score→gate pipeline, not compile-level signature breaks. On a real repo the oracle is compile-or-runtime failure per test — cleaner because each real test crate compiles independently.
- **Call-graph coverage gaps propagate.** Receiver-qualified calls that resolve `External`/`Opaque` are not `Symbol` endpoints, so they neither seed the up-chain BFS nor appear as contracts — expect false negatives, which the recall floor (0.90, not 1.0) tolerates while the precision floor (1.0) stays fail-closed.
- **P2 measures frontier correctness, not the served-vs-cold d/e/f win.** That reframed measurement is P6's instrument; P2's gate is a phase-local correctness gate.

Relevant files: `crates/codedb-context/src/contracts.rs` (new), `crates/codedb-context/src/{packet.rs,context.rs,lib.rs}`, `crates/codedb-context/src/{seed.rs,rank.rs,pack.rs}` + `tests/properties.rs`, `crates/codedb-bench/src/{contract_gate.rs (new),metrics.rs,lib.rs}`, `crates/codedb-bench/tests/{contract_frontier_gate.rs (new),connection_wiring.rs}`, `crates/codedb/src/{main.rs,storyline_b.rs}`, `crates/codedb-memory/src/{context_memory.rs,record.rs,gate/longitudinal.rs}`, `crates/codedb-barrier/src/{stale.rs,barrier.rs,packet_view.rs}` + `tests/gate_properties.rs`, `crates/codedb-freshsim/src/sim.rs`.


---

# P3 — Feedback + Freshness Lifecycle

**Goal.** Deposit verified beliefs from a finished task and serve them *fresh-or-silent* — fail-closed per-anchor freshness (T1 test-transitive, T2/T3 anchor-hash), stale WITHHELD (not down-weighted), with promote/demote/kill — so that task *N+1* in a touched area is SERVED-not-re-derived after an intervening change.

**Sequenced after** P0 (belief record + tier plumbing), P1 (blast-radius), P2 (test-anchored `EdgeContract`). **This plan is CODE-self-contained**: it introduces the `Tier` type and builds only on substrate that already exists and is merged — the v3 `codedb-memory` write path + change graph and the v2 `codedb-freshness`/`codedb-view` fail-closed lattice. It does **not** consume P1's blast-radius query or P2's `EdgeContract` artifacts (those are logically prior but not exercised by any task here). Crates touched: `codedb-memory`, `codedb-context`. Both `codedb-freshness` and `codedb-view` are already normal `[dependencies]` of `codedb-memory` (verified `Cargo.toml:15-16`); `codedb-overlay` is only a `[dev-dependency]` (verified `Cargo.toml:27`).

**Kill-metric (falsifiable).** In a real extract→resolve snapshot of a touched area, after an intervening code change: a belief whose anchor is UNCHANGED is SERVED (as Authority/Hint, not re-derived by grep) and a belief whose anchor CHANGED is WITHHELD (stale→silent), then re-earned by re-stamping. The gate primitives (`stale_action_rate`, `evaluate_p3_gate`) are added **alongside** the existing v3 gate machinery in `crates/codedb-memory/src/gate/metrics_v3.rs` + `evaluate.rs` (NOT in `longitudinal.rs`). Frozen thresholds (`P3GateConfig::default`): `stale_action_rate == 0.0` (fail-closed) AND `served_not_rederived − control_recall ≥ 0.20`. Task 11 **derives** these inputs from the actual serve decisions over the snapshot (not hand-fed literals). Deterministic (content-hash freshness, no wall-clock).

> **Scope honesty.** P3 proves the freshness verdict + serve decision + gate *logic* end-to-end on a real snapshot with a micro-scenario. The FULL longitudinal instrument — a served-vs-cold arm and the N+1<N-across-a-task-sequence measurement wired into `codedb-bench` — does **not** exist in `codedb-bench` today (grep-confirmed: `build_parent_snapshot` is always cold; no warm/served arm) and is **P6 work**. P3's kill-metric rides the in-crate v3 gate, which is the honest home for it until P6 builds the bench instrument.

**Files.**
- Create: `crates/codedb-memory/src/tier.rs`, `crates/codedb-memory/src/lifecycle.rs`, `crates/codedb-memory/src/deposit.rs`, `crates/codedb-memory/tests/p3_lifecycle.rs`
- Modify: `crates/codedb-memory/src/lib.rs` (module list, `lib.rs:18-32`), `crates/codedb-memory/src/change_fact.rs` (`Verification`, `change_fact.rs:172-178`), `crates/codedb-memory/src/context_memory.rs` (belief selection + suppression), `crates/codedb-memory/src/gate/metrics_v3.rs`, `crates/codedb-memory/src/gate/evaluate.rs`
- Modify: `crates/codedb-context/src/advisory.rs` (`BeliefTier` + `MemoryFragment.tier`, `advisory.rs:64-77`)

> **Governance.** Both edited crates have a charter (verified: `crates/codedb-memory/AGENTS.md` and `crates/codedb-context/AGENTS.md` exist), so adding modules / fields is allowed. **CRITICAL working rule:** the create-first hook resolves `AGENTS.md` relative to the hook's cwd and **fires on any `bash` command that references a relative `crates/…` path** (confirmed live), falsely reporting the charter "missing". Read/grep source with the **Read tool or absolute `/path/to/codedb/…` bash paths only** — never relative `crates/…`. `#![forbid(unsafe_code)]` + `deny(clippy::unwrap_used)` outside tests apply (`lib.rs:15-16`); workspace `missing_docs = "warn"` is escalated by clippy `-D warnings` in CI, so every new `pub` item needs a `///` doc.

---

## Task 1: The `Tier` trust ladder + wire it onto the served fragment

**Files.** Create `crates/codedb-memory/src/tier.rs`; Modify `crates/codedb-memory/src/lib.rs`, `crates/codedb-context/src/advisory.rs`. Test: in-file `#[cfg(test)]` in both.

**Steps.**

1. **Failing test** — create `crates/codedb-memory/src/tier.rs`:
```rust
//! The trust ladder for a served belief: T0 (structure) … T3 (LLM-asserted).
//!
//! The T1/T2 boundary IS the authority/advisory line: T0/T1 are served as
//! FACT (executor may skip re-derivation); T2/T3 are served as HINT.

use serde::{Deserialize, Serialize};

/// Trust tier of a belief, ordered most-trusted-first (`T0 < T1 < T2 < T3`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Tier {
    /// Syntactic structure re-extracted from the AST — cannot be wrong.
    T0,
    /// A passing test executes the claim (test-verified).
    T1,
    /// Survived N intervening changes unviolated (corroborated).
    T2,
    /// One model's unverified assertion.
    T3,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn t0_t1_are_authority_t2_t3_are_advisory() {
        assert!(Tier::T0.is_authority());
        assert!(Tier::T1.is_authority());
        assert!(!Tier::T2.is_authority());
        assert!(!Tier::T3.is_authority());
    }

    #[test]
    fn ord_is_most_trusted_first() {
        assert!(Tier::T0 < Tier::T1 && Tier::T1 < Tier::T2 && Tier::T2 < Tier::T3);
    }
}
```
Add `pub mod tier;` to `crates/codedb-memory/src/lib.rs` (after `pub mod supersede;`, `lib.rs:31`).

2. **Run:** `cargo test -p codedb-memory tier::` → FAILS to compile: `no method is_authority`.

3. **Implement** — add above the `#[cfg(test)]` block in `tier.rs`:
```rust
impl Tier {
    /// `true` for T0/T1 — served as authority (executor may skip re-derivation).
    #[must_use]
    pub fn is_authority(self) -> bool {
        matches!(self, Tier::T0 | Tier::T1)
    }
}
```

4. **Run:** `cargo test -p codedb-memory tier::` → PASS.

5. **Wire the plain-data copy into the serve wire.** `crates/codedb-context/src/advisory.rs` already `use serde::{Deserialize, Serialize};` (verified `advisory.rs:8`). Add after `FragKind` (`advisory.rs:60`):
```rust
/// Trust tier of a served belief (plain copy of `codedb_memory::belief::Tier`).
///
/// Defined here so `codedb-context` stays free of any `codedb-memory` dependency.
/// T0/T1 = authority (served as fact); T2/T3 = advisory (served as hint).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum BeliefTier {
    /// Structure (AST) — cannot be wrong.
    T0,
    /// Test-verified.
    T1,
    /// Corroborated across changes.
    T2,
    /// LLM-asserted, unverified.
    T3,
}
```
Add a trailing field to `MemoryFragment` (verified fields at `advisory.rs:64-77`) — `skip_serializing_if` so absent-by-default preserves byte-identity with existing fragments:
```rust
    /// Trust tier when this fragment is a served belief; `None` for legacy
    /// co-change / reason fragments.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<BeliefTier>,
```

6. **Fix construction sites** (adding a field breaks literals). Two known sites: the `emit` closure literal in `select_memory_fragments` (verified `context_memory.rs:216-223`, add `tier: None,`) and the round-trip test literal `memory_fragment_round_trips_serde` (verified `packet.rs:317`, add `tier: None,`). Find any others: `grep -rn "MemoryFragment {" /path/to/codedb/crates` (use the **absolute** path — a relative `crates/…` grep trips the hook).

7. **Run:** `cargo test -p codedb-context advisory && cargo test -p codedb-context packet && cargo test -p codedb-memory` → PASS. The byte-identity tests (`memory_none_packet_is_byte_identical_to_v1_baseline`) stay green: `tier` is `skip_serializing_if=Option::is_none`, so a `None`/absent tier emits no JSON key.

8. **Commit:** `feat(memory,context): Tier trust ladder + BeliefTier serve-wire field (P3.1)`

---

## Task 2: Persist the freshness stamp (anchor content-hashes at verification)

**Why.** A belief must record the content-hash of each anchor file *at the moment it was verified* so a later check can detect change. `ChangeFact` stores only `input_version` (the **pre**-change root, `change_fact.rs:237`) and `FileChange.file` = the **pre**-change logical id (`change_fact.rs:73`) — neither is the post-change/verification hash. So we add an explicit stamp.

**Files.** Modify `crates/codedb-memory/src/change_fact.rs`. Test: in-file `#[cfg(test)]`.

**Steps.**

1. **Failing test** — add to the `#[cfg(test)] mod tests` in `change_fact.rs` (sibling test modules already `use codedb_store::Hash;`; `serde_json` is a normal dep):
```rust
#[test]
fn verification_round_trips_with_anchor_stamp() {
    let v = Verification {
        tests_passed: vec![Hash::of(b"t")],
        suite_status: SuiteStatus::AllGreen,
        anchors_at_verify: vec![AnchorStamp {
            path: "src/lib.rs".into(),
            content_hash: Hash::of(b"blob-at-verify"),
        }],
    };
    let bytes = postcard::to_stdvec(&v).expect("encode");
    let back: Verification = postcard::from_bytes(&bytes).expect("decode");
    assert_eq!(v, back);
}

#[test]
fn verification_json_without_stamp_deserializes_with_empty_stamp() {
    // A JSON Verification with no anchors_at_verify key must still decode
    // (serde default). NOTE: this covers the self-describing JSON path only.
    let legacy = r#"{"tests_passed":[],"suite_status":"NotRun"}"#;
    let v: Verification = serde_json::from_str(legacy).expect("json decode");
    assert!(v.anchors_at_verify.is_empty());
}
```

2. **Run:** `cargo test -p codedb-memory change_fact::tests::verification` → FAILS: `no field anchors_at_verify` / `cannot find type AnchorStamp`.

3. **Implement** — add the struct above `Verification` (`change_fact.rs:171`):
```rust
/// A single anchor file's observed content hash when a belief was verified.
///
/// Recorded on [`Verification`] so a later freshness check can detect whether
/// the anchor changed since the belief last held. Because it lives inside
/// `reason` (excluded from `change_id`), it never affects idempotent
/// re-ingestion.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AnchorStamp {
    /// Repo-relative path of the anchor file.
    pub path: String,
    /// BLAKE3 content hash of the anchor file at verification time.
    pub content_hash: Hash,
}
```
Extend `Verification` (`change_fact.rs:172-178`) with a `serde(default)` field:
```rust
pub struct Verification {
    /// Hashes of test symbols that were confirmed to pass.
    pub tests_passed: Vec<Hash>,
    /// Overall test-suite status at the time of the change.
    pub suite_status: SuiteStatus,
    /// Content hashes of the belief's anchor files at verification time.
    /// Empty for observed / non-belief changes. `serde(default)` keeps the
    /// JSON/serde path forward-compatible.
    #[serde(default)]
    pub anchors_at_verify: Vec<AnchorStamp>,
}
```

4. **Sweep the literals.** `grep -rn "suite_status:" /path/to/codedb/crates/codedb-memory /path/to/codedb/crates/codedb-context` (absolute paths) and add `anchors_at_verify: vec![],` to every `Verification { … }` literal. Expect sites in `freshness_bridge.rs`, `context_memory.rs`, `metrics_v3.rs`, `gate/longitudinal.rs`, plus `record.rs`/`reason_guard.rs`/`change_fact.rs`/test fixtures — line numbers are indicative; let the grep enumerate them. **VERIFY:** none are exhaustive `match` consumers (`Verification` is only constructed/serialized), so no match arms change.

5. **Run:** `cargo test -p codedb-memory && cargo test -p codedb-context` → PASS.

6. **Commit:** `feat(memory): AnchorStamp freshness stamp on Verification (serde-default, P3.2)`

---

## Task 3: Bridge a structural snapshot into a v2 `EffectiveView`

**Why.** `belief_freshness` (Task 5) needs the live `EffectiveView`. The serve path only has a `codedb_query::Indexes`; this adapter maps `Indexes → EffectiveView` keyed by `FileFact.blob` (the raw content hash, verified `facts.rs:151`).

**Files.** Create `crates/codedb-memory/src/lifecycle.rs`; Modify `crates/codedb-memory/src/lib.rs`. Test: in-file.

**Steps.**

1. **Failing test** — start `crates/codedb-memory/src/lifecycle.rs`:
```rust
//! P3 belief freshness lifecycle: fail-closed per-anchor freshness over the v2
//! lattice, tier-aware serve decisions, and promote/demote/kill transitions.

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_extract::extract_commit;
    use codedb_query::index::Indexes;
    use codedb_resolve::{resolve_snapshot, ResolveOpts};
    use codedb_store::{read_current, ObjectStore};
    use codedb_view::version::{FileState, RepoPath};

    /// Extract+resolve a 1-file repo and return its Indexes.
    fn tiny_indexes() -> (tempfile::TempDir, Indexes) {
        let tmp = tempfile::tempdir().expect("tmp");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/lib.rs"), b"pub fn a() {}\n").expect("write");
        for args in [
            &["init", "-q"][..], &["config", "user.email", "t@e.com"],
            &["config", "user.name", "t"], &["add", "-A"], &["commit", "-q", "-m", "i"],
        ] {
            assert!(std::process::Command::new("git").arg("-C").arg(&repo)
                .args(args).status().expect("git").success());
        }
        let store = tmp.path().join("store");
        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(&store, ResolveOpts { strict: false, test_depth: 2 }).expect("resolve");
        let os = ObjectStore::open(&store).expect("open");
        let root = read_current(&store).expect("root");
        let ix = Indexes::build(&os, root).expect("ix");
        (tmp, ix)
    }

    #[test]
    fn view_from_indexes_presents_each_file_with_blob_hash() {
        let (_tmp, ix) = tiny_indexes();
        let view = view_from_indexes(&ix);
        for ff in ix.files.values() {
            let p = RepoPath::new(ff.path.clone());
            let fv = view.resolved.get(&p).expect("file present in view");
            assert_eq!(fv.content_hash, ff.blob, "view content_hash must equal FileFact.blob");
            assert_eq!(fv.state, FileState::Present);
        }
    }
}
```
Add `pub mod lifecycle;` to `lib.rs`.

2. **Run:** `cargo test -p codedb-memory lifecycle::tests::view_from_indexes` → FAILS: `cannot find function view_from_indexes`.

3. **Implement** — top of `lifecycle.rs`:
```rust
use codedb_query::index::Indexes;
use codedb_store::Hash;
use codedb_view::effective::{resolve, EffectiveView};
use codedb_view::layer::{DurableSnapshot, EditorOverlay, WorktreeOverlay};
use codedb_view::version::RepoPath;

/// Build a durable-only [`EffectiveView`] from a structural snapshot's file set,
/// keying each file's content hash to its `FileFact::blob`.
#[must_use]
pub fn view_from_indexes(ix: &Indexes) -> EffectiveView {
    let files: Vec<(RepoPath, Hash)> = ix
        .files
        .values()
        .map(|ff| (RepoPath::new(ff.path.clone()), ff.blob))
        .collect();
    let durable = DurableSnapshot::from_files(ix.root, files);
    resolve(&durable, &WorktreeOverlay::default(), &EditorOverlay::default())
}
```
All signatures **VERIFIED** against source: `DurableSnapshot::from_files(base: SnapshotId, files: impl IntoIterator<Item=(RepoPath, Hash)>)` with `SnapshotId = Hash` (`layer.rs:11,85`); `ix.root: Hash` (`index.rs:64`); `WorktreeOverlay`/`EditorOverlay` derive `Default` (`layer.rs:135,168`); `resolve(&DurableSnapshot, &WorktreeOverlay, &EditorOverlay) -> EffectiveView` (`effective.rs:65`); `codedb_view::{layer, effective}` are `pub` (`lib.rs:9,12`); `EffectiveView.resolved: BTreeMap<RepoPath, FileVersion>` with `content_hash`/`state` fields (`effective.rs:30`, `version.rs:96`).

4. **Run:** `cargo test -p codedb-memory lifecycle::tests::view_from_indexes` → PASS.

5. **Commit:** `feat(memory): view_from_indexes bridges a structural snapshot to a v2 EffectiveView (P3.3)`

---

## Task 4: Build the belief's stored `VersionVector` from its stamp

**Files.** Modify `crates/codedb-memory/src/lifecycle.rs`. Test: in-file.

**Steps.**

1. **Failing test** — add to `lifecycle::tests`:
```rust
#[test]
fn belief_vector_keys_every_anchor_file() {
    use codedb_freshness::vector::{InputId, VersionCoord};
    let anchors = vec![
        crate::change_fact::AnchorStamp { path: "src/a.rs".into(), content_hash: Hash::of(b"ah") },
        crate::change_fact::AnchorStamp { path: "src/b.rs".into(), content_hash: Hash::of(b"bh") },
    ];
    let tool = VersionCoord::Tool { semver: "1.0.0".into(), commit: "c".into() };
    let vv = belief_vector(&anchors, tool.clone(), tool.clone());
    assert_eq!(
        vv.entries.get(&InputId::File(RepoPath::new("src/a.rs"))),
        Some(&VersionCoord::Content(Hash::of(b"ah")))
    );
    assert_eq!(
        vv.entries.get(&InputId::File(RepoPath::new("src/b.rs"))),
        Some(&VersionCoord::Content(Hash::of(b"bh")))
    );
    // fact_vector_of_edge always adds Extractor + Resolver (view_vector.rs:106-108).
    assert!(vv.entries.contains_key(&InputId::Extractor));
    assert!(vv.entries.contains_key(&InputId::Resolver));
}
```
(`Hash` and `RepoPath` are in scope via `use super::*` from the Task 3 module imports.)

2. **Run:** `cargo test -p codedb-memory lifecycle::tests::belief_vector` → FAILS: `cannot find function belief_vector`.

3. **Implement** — add to `lifecycle.rs`:
```rust
use codedb_freshness::vector::{VersionCoord, VersionVector};
use codedb_freshness::view_vector::fact_vector_of_edge;
use codedb_view::version::{FileState, FileVersion, LayerKind};

use crate::change_fact::AnchorStamp;

/// Reconstruct [`FileVersion`]s from a belief's verification stamp.
fn stamp_file_versions(anchors: &[AnchorStamp]) -> Vec<FileVersion> {
    anchors
        .iter()
        .map(|a| FileVersion {
            path: RepoPath::new(a.path.clone()),
            content_hash: a.content_hash,
            layer: LayerKind::Durable,
            layer_seq: 0,
            state: FileState::Present,
        })
        .collect()
}

/// The belief's stored version vector: every anchor file keyed as
/// `File(path) → Content(hash)` so editing ANY anchor invalidates it.
#[must_use]
pub fn belief_vector(
    anchors: &[AnchorStamp],
    ext: VersionCoord,
    res: VersionCoord,
) -> VersionVector {
    // Cross-file semantics on purpose (fact_vector_of_edge keys every file).
    fact_vector_of_edge(&stamp_file_versions(anchors), &[], ext, res)
}
```
**VERIFIED:** `fact_vector_of_edge(files: &[FileVersion], upstream_facts: &[Hash], extractor, resolver) -> VersionVector` (`view_vector.rs:100`); `VersionVector.entries: BTreeMap<InputId, VersionCoord>` pub (`vector.rs:73`); `FileVersion` fields + `LayerKind::Durable`/`FileState::Present` (`version.rs:78,89,96`).

4. **Run:** `cargo test -p codedb-memory lifecycle::tests::belief_vector` → PASS.

5. **Commit:** `feat(memory): belief_vector builds a cross-file VersionVector from the stamp (P3.4)`

---

## Task 5: `belief_freshness` — the fail-closed six-state verdict

**Files.** Modify `crates/codedb-memory/src/lifecycle.rs`. Test: in-file.

**Steps.**

1. **Failing test** — add to `lifecycle::tests`:
```rust
use codedb_freshness::classify::Freshness;
use codedb_freshness::vector::VersionCoord;
use codedb_view::effective::resolve;
use codedb_view::layer::{DurableSnapshot, EditorOverlay, WorktreeOverlay};

fn tool() -> VersionCoord { VersionCoord::Tool { semver: "1.0.0".into(), commit: "c".into() } }

fn view_of(files: &[(&str, &[u8])]) -> codedb_view::effective::EffectiveView {
    let list: Vec<_> = files.iter()
        .map(|(p, c)| (RepoPath::new(*p), Hash::of(c))).collect();
    resolve(&DurableSnapshot::from_files(Hash::of(b"snap"), list),
            &WorktreeOverlay::default(), &EditorOverlay::default())
}

fn verif(anchors: &[(&str, &[u8])]) -> crate::change_fact::Verification {
    crate::change_fact::Verification {
        tests_passed: vec![],
        suite_status: crate::change_fact::SuiteStatus::AllGreen,
        anchors_at_verify: anchors.iter()
            .map(|(p, c)| crate::change_fact::AnchorStamp {
                path: (*p).into(), content_hash: Hash::of(c) })
            .collect(),
    }
}

#[test]
fn fresh_when_anchor_unchanged() {
    let v = verif(&[("src/a.rs", b"v1")]);
    let view = view_of(&[("src/a.rs", b"v1")]);
    assert_eq!(belief_freshness(&v, &view, tool(), tool()), Freshness::Current);
}

#[test]
fn not_current_when_anchor_content_changed() {
    let v = verif(&[("src/a.rs", b"v1")]);
    let view = view_of(&[("src/a.rs", b"v2")]); // edited
    assert_ne!(belief_freshness(&v, &view, tool(), tool()), Freshness::Current);
}

#[test]
fn orphaned_when_anchor_deleted() {
    let v = verif(&[("src/a.rs", b"v1")]);
    let view = view_of(&[]); // file absent → tombstoned
    assert_eq!(belief_freshness(&v, &view, tool(), tool()), Freshness::Orphaned);
}

#[test]
fn unknown_when_no_stamp() {
    let v = verif(&[]); // fail-closed: no evidence
    let view = view_of(&[("src/a.rs", b"v1")]);
    assert_eq!(belief_freshness(&v, &view, tool(), tool()), Freshness::Unknown);
}
```

2. **Run:** `cargo test -p codedb-memory lifecycle::tests::fresh_when` → FAILS: `cannot find function belief_freshness`.

3. **Implement** — add to `lifecycle.rs`:
```rust
use codedb_freshness::classify::{freshness, Freshness};
use codedb_freshness::lineage::Lineage;
use codedb_freshness::view_vector::{file_inputs_of, view_vector_for};

use crate::change_fact::Verification;

/// Fail-closed freshness of a belief against the live view.
///
/// Returns [`Freshness::Current`] **iff** every anchor file still presents the
/// exact content hash captured at verification. Any content change → non-`Current`
/// (`Unknown` with a bare lineage, see the phase note), a deletion → `Orphaned`,
/// no stamp → `Unknown`. All non-`Current` states are WITHHELD by the serve
/// path (Task 6/9).
#[must_use]
pub fn belief_freshness(
    verification: &Verification,
    view: &codedb_view::effective::EffectiveView,
    ext: VersionCoord,
    res: VersionCoord,
) -> Freshness {
    if verification.anchors_at_verify.is_empty() {
        return Freshness::Unknown; // no evidence → fail closed
    }
    let fact_v = belief_vector(&verification.anchors_at_verify, ext.clone(), res.clone());
    let inputs = file_inputs_of(&[&fact_v]);
    let view_v = view_vector_for(view, &inputs, ext, res);
    let mut lin = Lineage::empty();
    freshness(&fact_v, &view_v, &mut lin)
}
```
**VERIFIED:** `freshness(&VersionVector, &ViewVector, &mut Lineage) -> Freshness` (`classify.rs:104`); tombstoned/absent branches at `classify.rs:108-109`; `NotComparable → Unknown` at `classify.rs:115`; `Lineage::empty()` exists (`lineage.rs:69`) and `compare` short-circuits to `Cmp::Equal` for identical coords *before* the known-check (`lineage.rs:135`), so the unchanged case is `Current` with an empty lineage. `file_inputs_of`/`view_vector_for` signatures (`view_vector.rs:159,187`).

4. **Run:** `cargo test -p codedb-memory lifecycle::tests` → PASS (all four).

5. **Commit:** `feat(memory): belief_freshness — fail-closed six-state verdict over the v2 lattice (P3.5)`

---

## Task 6: `serve_decision` — tier × freshness → Authority / Hint / Withheld

**Files.** Modify `crates/codedb-memory/src/lifecycle.rs`. Test: in-file.

**Steps.**

1. **Failing test** — add to `lifecycle::tests`:
```rust
use crate::tier::Tier;

#[test]
fn serve_decision_maps_tier_and_freshness() {
    use codedb_freshness::classify::Freshness::*;
    assert_eq!(serve_decision(Tier::T1, Current), ServeDecision::Authority);
    assert_eq!(serve_decision(Tier::T0, Current), ServeDecision::Authority);
    assert_eq!(serve_decision(Tier::T2, Current), ServeDecision::Hint);
    assert_eq!(serve_decision(Tier::T3, Current), ServeDecision::Hint);
    // Fail-closed: any non-Current freshness is WITHHELD regardless of tier.
    for f in [Stale, Unknown, Orphaned, Conflicted, AheadOfView] {
        assert_eq!(serve_decision(Tier::T1, f), ServeDecision::Withheld);
        assert_eq!(serve_decision(Tier::T3, f), ServeDecision::Withheld);
    }
}
```
(All six `Freshness` variants verified at `classify.rs:49`.)

2. **Run:** `cargo test -p codedb-memory lifecycle::tests::serve_decision` → FAILS: `cannot find … ServeDecision`.

3. **Implement** — add to `lifecycle.rs`:
```rust
use crate::tier::Tier;

/// What the serve path should do with a belief.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServeDecision {
    /// Serve as FACT (T0/T1 fresh): executor may skip re-derivation.
    Authority,
    /// Serve as HINT (T2/T3 fresh): executor re-verifies.
    Hint,
    /// Withhold — not fresh (fail-closed): re-derive once, then re-stamp.
    Withheld,
}

/// Map `(tier, freshness)` → serve decision. Non-`Current` → `Withheld`.
#[must_use]
pub fn serve_decision(tier: Tier, fresh: Freshness) -> ServeDecision {
    if fresh != Freshness::Current {
        ServeDecision::Withheld
    } else if tier.is_authority() {
        ServeDecision::Authority
    } else {
        ServeDecision::Hint
    }
}
```

4. **Run:** `cargo test -p codedb-memory lifecycle::tests::serve_decision` → PASS.

5. **Commit:** `feat(memory): serve_decision folds tier × freshness into Authority/Hint/Withheld (P3.6)`

---

## Task 7: Promote / demote / kill transitions

**Files.** Modify `crates/codedb-memory/src/lifecycle.rs`. Test: in-file.

**Steps.**

1. **Failing test** — add to `lifecycle::tests`:
```rust
use crate::change_fact::{
    ChangeFact, Constraint, FileChange, FileOp, Provenance, Reason, SuiteStatus,
    SymbolChange, SymbolChangeKind, Verification,
};
use crate::change_graph::build_from_facts;
use crate::view::MemoryView;
use codedb_resolve::Confidence;
use std::collections::BTreeMap;

fn view_of_facts(facts: &[ChangeFact]) -> MemoryView {
    let graph = build_from_facts(facts).expect("graph");
    let mut map = BTreeMap::new();
    let mut by_seq = Vec::new();
    for f in facts { map.insert(f.change_id, f.clone()); by_seq.push((f.seq, f.change_id)); }
    by_seq.sort_by_key(|(s, _)| *s);
    MemoryView { graph, facts: map, by_seq: by_seq.into_iter().map(|(_, i)| i).collect() }
}

fn sym_fact(sym: Hash, seq: u64, kind: SymbolChangeKind, reason: Option<Reason>) -> ChangeFact {
    let files = vec![FileChange { file: Hash::of(b"f"), path: "src/lib.rs".into(),
        op: FileOp::Modified, hunks: vec![], churn: 0 }];
    let symbols = vec![SymbolChange { symbol: sym, name_path: "crate::foo".into(),
        kind, confidence: Confidence::Exact }];
    let id = ChangeFact::compute_change_id(&[], &Some(format!("c{seq}")),
        &Hash::of(b"v"), &files, &symbols, &Hash::of(format!("d{seq}").as_bytes()));
    ChangeFact { change_id: id, parents: vec![], commit: Some(format!("c{seq}")),
        at: seq as i64, seq, files, symbols, diff_blob: Hash::of(format!("d{seq}").as_bytes()),
        input_version: Hash::of(b"v"), reason, provenance: Provenance::Observed }
}

#[test]
fn effective_tier_promotes_t3_to_t2_after_promote_n_survivals() {
    assert_eq!(effective_tier(Tier::T3, PROMOTE_N - 1, false), Tier::T3);
    assert_eq!(effective_tier(Tier::T3, PROMOTE_N, false), Tier::T2);
    // A passing guard test always wins → T1.
    assert_eq!(effective_tier(Tier::T3, 0, true), Tier::T1);
}

#[test]
fn survived_changes_counts_later_non_anchor_changes() {
    let sym = Hash::of(b"S");
    let owner = sym_fact(sym, 0, SymbolChangeKind::Added, None);
    let other = sym_fact(Hash::of(b"OTHER"), 1, SymbolChangeKind::BodyModified, None); // different symbol
    let touches_anchor = sym_fact(sym, 2, SymbolChangeKind::BodyModified, None);       // same symbol
    let view = view_of_facts(&[owner.clone(), other, touches_anchor]);
    assert_eq!(survived_changes(&view, &owner), 1, "only the non-anchor change counts");
}

#[test]
fn is_killed_when_later_change_reports_guard_test_failed() {
    let sym = Hash::of(b"S");
    let guard = Hash::of(b"guard-test");
    let owner = sym_fact(sym, 0, SymbolChangeKind::Added, Some(Reason {
        intent: "keep invariant".into(),
        constraints: vec![Constraint::Invariant { statement: "x".into(), guard_test: Some(guard) }],
        verification: Verification { tests_passed: vec![guard],
            suite_status: SuiteStatus::AllGreen, anchors_at_verify: vec![] },
    }));
    let breaker = sym_fact(sym, 1, SymbolChangeKind::BodyModified, Some(Reason {
        intent: "break it".into(), constraints: vec![],
        verification: Verification { tests_passed: vec![],
            suite_status: SuiteStatus::PartialGreen { failed: vec![guard] },
            anchors_at_verify: vec![] },
    }));
    let view = view_of_facts(&[owner.clone(), breaker]);
    assert!(is_killed(&view, &owner));
    // No red guard → not killed.
    let clean = view_of_facts(&[owner.clone()]);
    assert!(!is_killed(&clean, &owner));
}
```
(`sym_fact` gives each seq a distinct `commit` + `diff_blob` so `compute_change_id` — which excludes reason/seq/at — yields distinct ids and no fact dedups.)

2. **Run:** `cargo test -p codedb-memory lifecycle::tests::effective_tier` → FAILS: unresolved `effective_tier`/`PROMOTE_N`/`survived_changes`/`is_killed`.

3. **Implement** — add to `lifecycle.rs`:
```rust
use std::collections::HashSet;

use crate::change_fact::{ChangeFact, Constraint, SuiteStatus};
use crate::view::MemoryView;

/// T3 promotes to T2 after surviving this many intervening changes unviolated.
pub const PROMOTE_N: u32 = 3;

/// Derive the effective tier from the base tier and lifecycle evidence.
///
/// - `has_passing_test` (a green guard test covers the anchor) → [`Tier::T1`].
/// - else T3 → T2 after `survived_changes >= PROMOTE_N`.
#[must_use]
pub fn effective_tier(base: Tier, survived_changes: u32, has_passing_test: bool) -> Tier {
    if has_passing_test {
        return Tier::T1;
    }
    match base {
        Tier::T3 if survived_changes >= PROMOTE_N => Tier::T2,
        t => t,
    }
}

/// Count recorded changes after `owner` that did NOT touch any of the belief's
/// anchor symbols (co-neighbourhood churn the belief survived unviolated).
#[must_use]
pub fn survived_changes(view: &MemoryView, owner: &ChangeFact) -> u32 {
    let anchors: HashSet<Hash> = owner.symbols.iter().map(|s| s.symbol).collect();
    view.facts
        .values()
        .filter(|f| f.seq > owner.seq)
        .filter(|f| !f.symbols.iter().any(|s| anchors.contains(&s.symbol)))
        .count() as u32
}

/// Guard-test hashes a belief is anchored to (from `tests_passed` +
/// `Invariant.guard_test`).
fn guard_tests(owner: &ChangeFact) -> Vec<Hash> {
    let mut out = Vec::new();
    if let Some(r) = &owner.reason {
        out.extend(r.verification.tests_passed.iter().copied());
        for c in &r.constraints {
            if let Constraint::Invariant { guard_test: Some(h), .. } = c {
                out.push(*h);
            }
        }
    }
    out
}

/// `true` iff a later recorded change reports one of the belief's guard tests
/// as FAILED — the machine-checked KILL signal (evidence-driven, fail-closed).
#[must_use]
pub fn is_killed(view: &MemoryView, owner: &ChangeFact) -> bool {
    let guards = guard_tests(owner);
    if guards.is_empty() {
        return false;
    }
    view.facts.values().any(|f| {
        f.seq > owner.seq
            && matches!(&f.reason, Some(r)
                if matches!(&r.verification.suite_status,
                    SuiteStatus::PartialGreen { failed }
                        if failed.iter().any(|h| guards.contains(h))))
    })
}
```
**VERIFIED:** `MemoryView { graph, facts: BTreeMap<ChangeId,ChangeFact>, by_seq }` all pub (`view.rs:29`); `build_from_facts(&[ChangeFact]) -> Result<ChangeGraph, MemoryError>` pub (`change_graph.rs:115`); `ChangeFact`/`SymbolChange`/`SuiteStatus::PartialGreen{failed}`/`Constraint::Invariant{guard_test}` shapes (`change_fact.rs`).

4. **Run:** `cargo test -p codedb-memory lifecycle::tests` → PASS.

5. **Commit:** `feat(memory): promote/demote/kill — effective_tier, survived_changes, is_killed (P3.7)`

---

## Task 8: Deposit path — record a belief with its anchor stamp

**Files.** Create `crates/codedb-memory/src/deposit.rs`; Modify `crates/codedb-memory/src/lib.rs`. Test: in-file unit (`stamp_anchors`) + integration `#[test]` reusing the record fixture.

**Steps.**

1. **Failing test** — start `crates/codedb-memory/src/deposit.rs`:
```rust
//! Deposit a verified belief from a finished task: stamp its anchors and write
//! it through the barrier-guarded [`record_change_rich`] path.

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_extract::extract_commit;
    use codedb_query::index::Indexes;
    use codedb_resolve::{resolve_snapshot, Confidence, ResolveOpts};
    use codedb_store::{read_current, ObjectStore};

    use crate::change_fact::{FileChange, FileOp};

    fn one_file_ix() -> (tempfile::TempDir, Indexes) {
        let tmp = tempfile::tempdir().expect("tmp");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/lib.rs"), b"pub fn a() {}\n").expect("w");
        for a in [&["init","-q"][..], &["config","user.email","t@e.com"],
                  &["config","user.name","t"], &["add","-A"], &["commit","-q","-m","i"]] {
            assert!(std::process::Command::new("git").arg("-C").arg(&repo).args(a)
                .status().expect("git").success());
        }
        let store = tmp.path().join("store");
        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(&store, ResolveOpts { strict: false, test_depth: 2 }).expect("resolve");
        let os = ObjectStore::open(&store).expect("open");
        let root = read_current(&store).expect("root");
        (tmp, Indexes::build(&os, root).expect("ix"))
    }

    #[test]
    fn stamp_anchors_records_current_blob_for_each_changed_file() {
        let (_tmp, ix) = one_file_ix();
        let path = "src/lib.rs";
        let file_id = *ix.path_to_file.get(path).expect("file id");
        let expected_blob = ix.files.get(&file_id).expect("filefact").blob;
        let changes = vec![FileChange { file: file_id, path: path.into(),
            op: FileOp::Modified, hunks: vec![], churn: 1 }];
        let stamp = stamp_anchors(&ix, &changes);
        assert_eq!(stamp.len(), 1);
        assert_eq!(stamp[0].path, path);
        assert_eq!(stamp[0].content_hash, expected_blob,
            "stamp must capture the CURRENT (post-change) blob, not the pre-change FileChange.file id");
    }

    #[test]
    fn tier_hint_is_t1_with_passing_test_else_t3() {
        assert_eq!(deposit_tier_hint(true), crate::tier::Tier::T1);
        assert_eq!(deposit_tier_hint(false), crate::tier::Tier::T3);
        let _ = Confidence::Exact; // keep import used across cfgs
    }
}
```
Add `pub mod deposit;` to `lib.rs`.

2. **Run:** `cargo test -p codedb-memory deposit::tests::stamp_anchors` → FAILS: `cannot find function stamp_anchors`.

3. **Implement** — top of `deposit.rs`:
```rust
use std::path::Path;

use codedb_barrier::barrier::WriteIntent;
use codedb_context::packet::ContextPacket;
use codedb_freshness::{lineage::Lineage, vector::VersionCoord};
use codedb_query::index::Indexes;
use codedb_store::ObjectStore;
use codedb_view::effective::EffectiveView;

use crate::change_fact::{AnchorStamp, ChangeFact, ChangeId, FileChange, Reason};
use crate::mechanical::Mechanical;
use crate::record::record_change_rich;
use crate::store_log::MemoryError;
use crate::tier::Tier;

/// Capture the CURRENT (verification-time) content hash of each changed file as
/// a freshness stamp. Falls back to `FileChange.file` when a path is unknown to
/// the snapshot (e.g. a just-added file not yet indexed).
#[must_use]
pub fn stamp_anchors(ix: &Indexes, files: &[FileChange]) -> Vec<AnchorStamp> {
    files
        .iter()
        .map(|fc| {
            let content_hash = ix
                .path_to_file
                .get(fc.path.as_str())
                .and_then(|id| ix.files.get(id))
                .map(|ff| ff.blob)
                .unwrap_or(fc.file);
            AnchorStamp { path: fc.path.clone(), content_hash }
        })
        .collect()
}

/// The tier a freshly-deposited belief is HINTED at: T1 when a passing test
/// covers the anchor, else T3 (LLM-asserted). Promotion to T2 is earned later
/// by [`crate::lifecycle::effective_tier`]; the tier is never stored, only derived.
#[must_use]
pub fn deposit_tier_hint(has_passing_test: bool) -> Tier {
    if has_passing_test { Tier::T1 } else { Tier::T3 }
}
```
**VERIFIED:** `FileFact.blob` (`facts.rs:151`); `Indexes.path_to_file: HashMap<String,Hash>` + `files: HashMap<Hash,FileFact>` (`index.rs:68,70`); `WriteIntent` is a `pub struct` in module `codedb_barrier::barrier` (`barrier.rs:28`, `lib.rs` exposes `pub mod barrier`).

4. **Run:** `cargo test -p codedb-memory deposit::tests` → PASS.

5. **Add the deposit wrapper + integration test.** Append to `deposit.rs`:
```rust
/// Deposit a verified belief from a finished task.
///
/// Stamps `mech.files` against the post-change snapshot `ix`, attaches the stamp
/// to `reason.verification.anchors_at_verify`, and writes through the
/// barrier-guarded [`record_change_rich`] path (Scenario-1 one-shot success).
///
/// # Errors
/// Propagates [`MemoryError`] from the barrier / store.
#[allow(clippy::too_many_arguments)]
pub fn deposit_belief(
    ix: &Indexes,
    agent_packet: &ContextPacket,
    intent: WriteIntent,
    mut reason: Reason,
    mech: Mechanical,
    parents: Vec<ChangeId>,
    commit: Option<String>,
    at: i64,
    input_version: codedb_store::Hash,
    current_view: &EffectiveView,
    lin: &mut Lineage,
    ext: VersionCoord,
    res: VersionCoord,
    store: &ObjectStore,
    store_root: &Path,
    agent: String,
    session: String,
) -> Result<ChangeFact, MemoryError> {
    reason.verification.anchors_at_verify = stamp_anchors(ix, &mech.files);
    record_change_rich(
        agent_packet, intent, reason, mech, parents, commit, at, input_version,
        current_view, lin, ext, res, store, store_root, agent, session,
    )
}
```
Argument order **VERIFIED** identical to `record_change_rich` (`record.rs:91-108`).

Integration test — add to `deposit::tests`, modelled on `record.rs::record_rich_happy_path` (`record.rs:534`), which builds a `ContextPacket` carrying a `view_header` (`record.rs:395`) as the barrier requires:
```rust
#[test]
fn deposit_belief_writes_a_fact_carrying_the_anchor_stamp() {
    // Reuse the record.rs happy-path harness to build:
    //   - agent_packet (ContextPacket WITH a view_header — the barrier requires it),
    //   - current_view (EffectiveView), lin (Lineage), WriteIntent, ext/res coords,
    //   - a Mechanical whose .files reference src/lib.rs.
    // Then:
    //   let written = deposit_belief(&ix, &agent_packet, intent, reason, mech, vec![], None,
    //                                0, input_version, &current_view, &mut lin, ext, res,
    //                                &store, store_root, "agent".into(), "session".into())
    //       .expect("deposit");
    //   assert_eq!(written.reason.expect("reason kept").verification.anchors_at_verify,
    //              stamp_anchors(&ix, &mech_files_clone));
    //   assert!(!written.reason ... anchors_at_verify.is_empty());
}
```
**VERIFY when implementing:** read `crates/codedb-barrier/src/barrier.rs` for the `WriteIntent { … }` field literal (a plain struct; the three `WriteIntent {` literals at `record.rs:562/638/725` are the template) and `record.rs::record_rich_happy_path` for the exact packet/view/coords fixture. `record_change_rich` DOWNGRADES a bad reason to `None` (`record.rs:123-126`), so the test's reason MUST pass `guard_reason` (non-empty intent; a grounded invariant) or the stamp is dropped with the reason. Replace the comment skeleton with the concrete fixture — do not commit the skeleton.

6. **Run:** `cargo test -p codedb-memory deposit::` → PASS.

7. **Commit:** `feat(memory): deposit_belief stamps anchors and writes via the barrier path (P3.8)`

---

## Task 9: Serve fresh-or-silent — WITHHOLD stale beliefs (no more down-weighting)

**Why.** Today `select_memory_fragments` renders stale reasons as `"(historical, may be outdated)"` at weight `0.3` and still packs them (`context_memory.rs:227-277`). P3 adds a **belief** selector with fail-closed **suppression**: a non-`Current` belief is DROPPED from the live slice; a fresh one is packed carrying its derived `tier`.

**Retrieval seam (corrected).** Beliefs MUST be retrieved via `view.changes_for_target(&Target::Symbol(sym))` (`view.rs:56`), **not** `lineage()`. `lineage()` walks only `SupersededBy` edges, which are empty for a one-shot `Added`/`BodyModified` deposit (`BodyModified` never supersedes; a first `Added` has no prior) — so a freshly-deposited belief would be invisible and the deposit→serve round trip would silently fail. `changes_for_target` is backed by `ChangedBy` edges, which `derive_changed_by` emits **per symbol** (`edges.rs:178-187`) and per file — so every belief anchored to a touched symbol is reachable. (Its index is populated by `build_from_facts`/`build_change_graph`; `append_and_reload` rebuilds it after each append.)

**Files.** Modify `crates/codedb-memory/src/context_memory.rs`. Test: in-file `#[cfg(test)]`.

**Steps.**

1. **Failing test** — add to `context_memory::tests` (reuses `build_fixture` at `context_memory.rs:446` and `append_and_reload` at `context_memory.rs:436`; `build_fixture` already writes a `pub fn record()` in `src/record.rs`):
```rust
#[test]
fn fresh_belief_is_served_stale_belief_is_withheld() {
    let (_tmp, os, root, mem_os, mem_store_path, _base) = build_fixture();
    let ix = Indexes::build(&os, root).expect("ix");
    let record_sym = *ix.by_name.get("record").and_then(|v| v.first()).expect("record sym");
    let record_file = ix.symbols.get(&record_sym).expect("sf").file;
    let fresh_blob = ix.files.get(&record_file).expect("ff").blob;

    // FRESH belief: stamp == current blob of src/record.rs.
    let fresh = belief_fact(record_sym, "keep record stable", "src/record.rs", fresh_blob, "c-fresh");
    // STALE belief: same anchor path but a mismatching stamp → belief_freshness != Current.
    let stale = belief_fact(record_sym, "old record shape", "src/record.rs", Hash::of(b"OLD"), "c-stale");

    // Two DISTINCT facts (distinct commit strings ⇒ distinct change_ids, since
    // change_id excludes reason). append_and_reload rebuilds the change graph so
    // changes_for_target(Symbol(record_sym)) reaches BOTH.
    append_and_reload(&mem_store_path, &mem_os, &fresh);
    let view = append_and_reload(&mem_store_path, &mem_os, &stale);

    let frags = select_belief_fragments(
        &view, &ix, &[record_sym], "update record serialization",
        tool_coord(), tool_coord(), 4000, 3000);

    assert!(frags.iter().any(|f| f.text.contains("keep record stable") && f.tier.is_some()),
        "fresh belief must be served with a tier; got {:?}",
        frags.iter().map(|f| f.text.as_str()).collect::<Vec<_>>());
    assert!(!frags.iter().any(|f| f.text.contains("old record shape")),
        "STALE belief must be WITHHELD (not rendered as historical)");
}
```
**VERIFY when implementing:** add local test helpers in this module:
- `belief_fact(sym: Hash, intent: &str, anchor_path: &str, stamp: Hash, commit: &str) -> ChangeFact` — builds a `ChangeFact` whose `.symbols` contains `SymbolChange { symbol: sym, name_path: "crate::record".into(), kind: SymbolChangeKind::SignatureModified, confidence: Confidence::Exact }`, whose `.files` reference `src/record.rs`, whose `commit`/`diff_blob` derive from `commit` (so ids differ), and whose `reason.verification.anchors_at_verify = vec![AnchorStamp { path: anchor_path.into(), content_hash: stamp }]`. The symbol membership is what makes `changes_for_target(Symbol(sym))` return it.
- `tool_coord() -> VersionCoord` (`VersionCoord::Tool { semver: "1.0.0".into(), commit: "c".into() }`).

2. **Run:** `cargo test -p codedb-memory context_memory::tests::fresh_belief_is_served` → FAILS: `cannot find function select_belief_fragments`.

3. **Implement** — add to `context_memory.rs`. The module already imports `HashSet`, `MemoryFragment`, `FragKind`, `FreshnessTag`, `Hash`, `Indexes`, `MemoryView` (`context_memory.rs:13-27`); add the rest:
```rust
use codedb_context::advisory::BeliefTier;
use codedb_freshness::classify::Freshness;
use codedb_freshness::vector::VersionCoord;

use crate::edges::Target;
use crate::lifecycle::{
    belief_freshness, effective_tier, is_killed, serve_decision, survived_changes,
    view_from_indexes, ServeDecision,
};
use crate::tier::Tier;

fn to_belief_tier(t: Tier) -> BeliefTier {
    match t {
        Tier::T0 => BeliefTier::T0,
        Tier::T1 => BeliefTier::T1,
        Tier::T2 => BeliefTier::T2,
        Tier::T3 => BeliefTier::T3,
    }
}

/// Select belief fragments FRESH-OR-SILENT: for each rich change touching a seed
/// symbol (via `changed_by`, not the supersession-only lineage), compute
/// freshness against the live view; WITHHOLD anything not `Current` (fail-closed)
/// and anything killed; serve the rest carrying the derived [`BeliefTier`].
/// Greedy fill into `mem_budget`.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn select_belief_fragments(
    view: &MemoryView,
    ix: &Indexes,
    seed_symbols: &[Hash],
    task_text: &str,
    ext: VersionCoord,
    res: VersionCoord,
    mem_budget: u32,
    _now: i64,
) -> Vec<MemoryFragment> {
    let live = view_from_indexes(ix);
    let task_tokens: HashSet<String> = tokenize_lower(task_text).into_iter().collect();
    let mut scored: Vec<(f32, MemoryFragment)> = Vec::new();

    for &sym in seed_symbols {
        for owner in view.changes_for_target(&Target::Symbol(sym)) {
            let reason = match &owner.reason {
                Some(r) => r,
                None => continue,
            };
            // Fail-closed gates.
            if is_killed(view, owner) {
                continue;
            }
            let fresh = belief_freshness(&reason.verification, &live, ext.clone(), res.clone());
            let has_test = matches!(reason.verification.suite_status,
                crate::change_fact::SuiteStatus::AllGreen)
                && !reason.verification.tests_passed.is_empty();
            let tier = effective_tier(
                if has_test { Tier::T1 } else { Tier::T3 },
                survived_changes(view, owner),
                has_test,
            );
            if serve_decision(tier, fresh) == ServeDecision::Withheld {
                continue; // WITHHELD — never served as truth
            }
            debug_assert_eq!(fresh, Freshness::Current);

            let text = format!("BELIEF ({tier:?}): {}", reason.intent);
            let frag_tokens: HashSet<String> = tokenize_lower(&text).into_iter().collect();
            let est = (text.len() as u32).div_ceil(4);
            scored.push((jaccard(&task_tokens, &frag_tokens), MemoryFragment {
                text,
                source_change: owner.change_id.to_string(),
                freshness: FreshnessTag::Applies, // only Current beliefs reach here
                kind: FragKind::Intent,
                confidence: codedb_resolve::Confidence::Exact,
                est_tokens: est,
                tier: Some(to_belief_tier(tier)),
            }));
        }
    }

    scored.sort_by(|(a, _), (b, _)| b.partial_cmp(a).unwrap_or(std::cmp::Ordering::Equal));
    let mut used = 0u32;
    let mut out = Vec::new();
    for (_, f) in scored {
        if used + f.est_tokens <= mem_budget {
            used += f.est_tokens;
            out.push(f);
        }
    }
    out
}
```
**VERIFIED:** `changes_for_target(&Target) -> Vec<&ChangeFact>` returns owning facts, ascending by seq (`view.rs:56`); `Target::Symbol(Hash)` (`edges.rs`); `tokenize_lower`/`jaccard` are module-private helpers (`context_memory.rs:376,383`); `Tier` derives `Debug` (Task 1) so `format!("{tier:?}")` yields `T1`/`T3`. No `.unwrap()` in this non-test code (`unwrap_or`/`div_ceil` only).

4. **Wire an opt-in serve entry** so the control arm stays byte-identical. Refactor the seed-resolution block (`context_memory.rs:324-350`) into a private helper and reuse it in both entry points:
```rust
/// Resolve `explicit_symbols` → (seed symbol hashes, seed file hashes).
/// Behaviour-identical to the inline block in `context_for_task_with_memory`.
fn resolve_seeds(ix: &Indexes, req: &TaskRequest) -> (Vec<Hash>, Vec<Hash>) {
    let seed_symbols: Vec<Hash> = req
        .explicit_symbols
        .iter()
        .flat_map(|name| {
            let by_path: &[Hash] = ix.by_name_path.get(name.as_str()).map(Vec::as_slice).unwrap_or(&[]);
            let by_name: &[Hash] = ix.by_name.get(name.as_str()).map(Vec::as_slice).unwrap_or(&[]);
            by_path.iter().chain(by_name.iter()).copied()
        })
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let seed_files: Vec<Hash> = seed_symbols
        .iter()
        .filter_map(|sym| ix.symbols.get(sym).map(|s| s.file))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    (seed_symbols, seed_files)
}
```
Rewrite `context_for_task_with_memory` (`context_memory.rs:312-369`) to call `resolve_seeds` (no behaviour change), then add beside it:
```rust
/// Like [`context_for_task_with_memory`] but ALSO injects fresh-or-silent
/// belief fragments (Task 9). Legacy co-change/reason fragments are unchanged;
/// belief fragments are appended and WITHHELD when stale.
///
/// # Errors
/// Returns [`StoreError`] if the structural store cannot be read.
#[allow(clippy::too_many_arguments)]
pub fn context_for_task_with_beliefs(
    os: &ObjectStore,
    root: Hash,
    base_req: &TaskRequest,
    view: &MemoryView,
    mem_budget: u32,
    k_cc: usize,
    ext: VersionCoord,
    res: VersionCoord,
    now: i64,
) -> Result<ContextPacket, StoreError> {
    let ix = Indexes::build(os, root)?;
    let (seed_symbols, seed_files) = resolve_seeds(&ix, base_req);
    let advisory = build_advisory_candidates(view, &ix, &seed_files, &seed_symbols, k_cc, now);
    let mut fragments = select_memory_fragments(view, &seed_symbols, &base_req.text, mem_budget, now);
    fragments.extend(select_belief_fragments(
        view, &ix, &seed_symbols, &base_req.text, ext, res, mem_budget, now));

    let augmented_req = TaskRequest {
        memory_budget: Some(mem_budget),
        advisory_candidates: advisory,
        memory_fragments: fragments,
        ..base_req.clone()
    };
    context_for_task(os, root, &augmented_req)
}
```
**VERIFIED:** `TaskRequest` derives `Clone` so `..base_req.clone()` compiles (`packet.rs:13`); the existing `augmented_req` sets exactly these overridden fields (`context_memory.rs:356-366`).

**Byte-identity control test** for the new entry point — add to `context_memory::tests`:
```rust
#[test]
fn beliefs_entry_is_byte_identical_to_memory_entry_when_no_rich_facts() {
    // build_fixture's MemoryView carries only observed co-change facts (reason = None),
    // so select_belief_fragments yields nothing → the two entry points must agree.
    let (_tmp, os, root, _mem_os, _mem_store_path, base_view) = build_fixture();
    let req = TaskRequest {
        text: "record".into(), cursor: None, explicit_symbols: vec!["record".into()],
        token_budget: 4000, confidence_floor: codedb_resolve::Confidence::Textual,
        memory_budget: None, advisory_candidates: vec![], memory_fragments: vec![],
        reclaim_mem: false,
    };
    let a = context_for_task_with_memory(&os, root, &req, &base_view, 600, 8, 0).expect("mem");
    let b = context_for_task_with_beliefs(&os, root, &req, &base_view, 600, 8,
        tool_coord(), tool_coord(), 0).expect("beliefs");
    assert_eq!(serde_json::to_string(&a).expect("a"), serde_json::to_string(&b).expect("b"),
        "with no rich belief facts, the beliefs entry must be byte-identical to the memory entry");
}
```
**VERIFY:** confirm the `TaskRequest` field list against `packet.rs:13` (adjust if a field was added upstream); `confidence_floor` takes a `codedb_resolve::Confidence`.

5. **Run:** `cargo test -p codedb-memory context_memory::` → PASS (existing `stale_freshness_renders_as_historical`, `applies_invariant_perf_cap_reaches_packet_memory`, etc. stay green — the legacy path is untouched).

6. **Commit:** `feat(memory): fresh-or-silent belief serving — WITHHOLD stale, tag tier (P3.9)`

---

## Task 10: Kill-metric primitives — stale-action rate + P3 gate verdict

**Files.** Modify `crates/codedb-memory/src/gate/metrics_v3.rs`, `crates/codedb-memory/src/gate/evaluate.rs`. Tests: in-file `#[cfg(test)]`.

**Steps.**

1. **Failing test (metric)** — add to `metrics_v3::tests`:
```rust
#[test]
fn stale_action_rate_is_zero_when_only_current_served() {
    use codedb_freshness::classify::Freshness::*;
    assert_eq!(stale_action_rate(&[Current, Current]), 0.0);
    assert_eq!(stale_action_rate(&[]), 0.0);
    assert!((stale_action_rate(&[Current, Stale]) - 0.5).abs() < 1e-9);
    assert!((stale_action_rate(&[Unknown]) - 1.0).abs() < 1e-9);
}
```

2. **Run:** `cargo test -p codedb-memory gate::metrics_v3::tests::stale_action_rate` → FAILS: unresolved `stale_action_rate`.

3. **Implement** — add to `metrics_v3.rs` (`codedb-freshness` is a normal dep):
```rust
use codedb_freshness::classify::Freshness;

/// Fraction of served beliefs whose freshness was NOT `Current` — a stale action.
///
/// Fail-closed serving (Task 9) must keep this at `0.0`: a stale belief is
/// WITHHELD, never served as truth. Empty input → `0.0`.
#[must_use]
pub fn stale_action_rate(served: &[Freshness]) -> f64 {
    if served.is_empty() {
        return 0.0;
    }
    let bad = served.iter().filter(|f| **f != Freshness::Current).count();
    bad as f64 / served.len() as f64
}
```

4. **Failing test (gate)** — add to `evaluate::tests`:
```rust
#[test]
fn p3_gate_fails_on_any_stale_action() {
    let (v, _) = evaluate_p3_gate(
        &P3GateInputs { served_not_rederived: 0.9, control_recall: 0.1, stale_action_rate: 0.01 },
        &P3GateConfig::default());
    assert!(matches!(v, P3Verdict::Fail { .. }), "any stale action must fail the gate");
}

#[test]
fn p3_gate_fails_without_served_lift() {
    let (v, _) = evaluate_p3_gate(
        &P3GateInputs { served_not_rederived: 0.25, control_recall: 0.20, stale_action_rate: 0.0 },
        &P3GateConfig::default()); // lift 0.05 < 0.20
    assert!(matches!(v, P3Verdict::Fail { .. }));
}

#[test]
fn p3_gate_passes_when_served_and_never_stale() {
    let (v, _) = evaluate_p3_gate(
        &P3GateInputs { served_not_rederived: 0.9, control_recall: 0.1, stale_action_rate: 0.0 },
        &P3GateConfig::default());
    assert_eq!(v, P3Verdict::Pass);
}
```

5. **Run:** `cargo test -p codedb-memory gate::evaluate::tests::p3_gate` → FAILS: unresolved `P3GateInputs`/`evaluate_p3_gate`.

6. **Implement** — add to `evaluate.rs` (SEPARATE structs; existing `GateInputs`/`GateConfig`/`evaluate_v3_gate` untouched — verified no name collision at `evaluate.rs:1-40`):
```rust
/// Measurements for the P3 feedback+freshness gate.
#[derive(Debug, Clone)]
pub struct P3GateInputs {
    /// Recall of b/c items on task N+1 SERVED from fresh beliefs (not grep),
    /// after an intervening change in the touched area.
    pub served_not_rederived: f64,
    /// Without-belief control recall on the same task (baseline).
    pub control_recall: f64,
    /// Fraction of served beliefs that were stale (must be 0 — fail-closed).
    pub stale_action_rate: f64,
}

/// Pre-registered P3 thresholds.
#[derive(Debug, Clone)]
pub struct P3GateConfig {
    /// Minimum `served_not_rederived − control_recall`. Default 0.20.
    pub served_lift_min: f64,
    /// Maximum tolerated `stale_action_rate`. Default 0.0 (fail-closed).
    pub stale_action_max: f64,
}

impl Default for P3GateConfig {
    fn default() -> Self {
        Self { served_lift_min: 0.20, stale_action_max: 0.0 }
    }
}

/// The P3 gate verdict.
#[derive(Debug, Clone, PartialEq)]
pub enum P3Verdict {
    /// Served-not-re-derived lift met AND zero stale actions.
    Pass,
    /// Gate fails.
    Fail {
        /// Human-readable reason.
        reason: String,
    },
}

/// Evaluate the P3 gate: fail-closed on ANY stale action, then require the
/// served-not-re-derived lift over the control arm.
#[must_use]
pub fn evaluate_p3_gate(m: &P3GateInputs, cfg: &P3GateConfig) -> (P3Verdict, Vec<String>) {
    let mut reasons = Vec::new();
    if m.stale_action_rate > cfg.stale_action_max {
        reasons.push(format!(
            "stale_action_rate {:.3} > max {:.3}", m.stale_action_rate, cfg.stale_action_max));
        return (P3Verdict::Fail { reason: "stale action leaked (fail-closed)".into() }, reasons);
    }
    let lift = m.served_not_rederived - m.control_recall;
    reasons.push(format!("served lift {lift:.3} vs min {:.3}", cfg.served_lift_min));
    if lift < cfg.served_lift_min {
        return (P3Verdict::Fail { reason: "no served-not-rederived lift".into() }, reasons);
    }
    (P3Verdict::Pass, reasons)
}
```

7. **Run:** `cargo test -p codedb-memory gate::` → PASS.

8. **Commit:** `feat(memory): P3 gate — stale_action_rate metric + evaluate_p3_gate verdict (P3.10)`

---

## Task 11: End-to-end kill-metric — served-not-re-derived after an intervening change

> CORRECTION (2026-07-04): the built ladder is `codedb_memory::belief::Tier` with variants `Structure/TestVerified/Corroborated/LlmAsserted` (§4a R-3), NOT `::tier::Tier::{T1,T3}`. The code below uses the real names; committed as `556a09e`.

**Why.** The falsifiable proof that stale→silent→re-earned holds through a real extract/resolve snapshot. The gate inputs are **derived from the actual serve decisions** over the snapshot (`served_not_rederived` = fraction of the touched-area's fresh beliefs that `serve_decision` actually serves; `control_recall` = 0 because the cold arm has no belief store), NOT hand-fed literals.

**Files.** Create `crates/codedb-memory/tests/p3_lifecycle.rs`.

**Steps.**

1. **Failing test** — create `crates/codedb-memory/tests/p3_lifecycle.rs`:
```rust
//! P3 kill-metric: after an intervening code change, a belief on an UNCHANGED
//! anchor is SERVED (served-not-re-derived) and a belief on a CHANGED anchor is
//! WITHHELD (stale→silent), then re-earned. Deterministic (content-hash freshness).

use codedb_freshness::classify::Freshness;
use codedb_freshness::vector::VersionCoord;
use codedb_memory::change_fact::{AnchorStamp, SuiteStatus, Verification};
use codedb_memory::gate::evaluate::{evaluate_p3_gate, P3GateConfig, P3GateInputs, P3Verdict};
use codedb_memory::gate::metrics_v3::stale_action_rate;
use codedb_memory::lifecycle::{belief_freshness, serve_decision, view_from_indexes, ServeDecision};
use codedb_memory::belief::Tier;
use codedb_query::index::Indexes;
use codedb_resolve::{resolve_snapshot, ResolveOpts};
use codedb_store::{read_current, Hash, ObjectStore};
use codedb_extract::extract_commit;

fn tool() -> VersionCoord { VersionCoord::Tool { semver: "1.0.0".into(), commit: "c".into() } }

/// Extract+resolve a 2-file repo at its FINAL (post-intervening-change) state.
fn final_indexes() -> (tempfile::TempDir, Indexes) {
    let tmp = tempfile::tempdir().expect("tmp");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir");
    // record.rs is the UNCHANGED anchor; sql_keys.rs is the intervening change.
    std::fs::write(repo.join("src/lib.rs"), b"pub mod record;\npub mod sql_keys;\n").expect("w1");
    std::fs::write(repo.join("src/record.rs"), b"pub fn record() {}\n").expect("w2");
    std::fs::write(repo.join("src/sql_keys.rs"),
        b"pub fn sql_keys() -> Vec<String> { vec![\"CHANGED\".into()] }\n").expect("w3");
    for a in [&["init","-q"][..], &["config","user.email","t@e.com"],
              &["config","user.name","t"], &["add","-A"], &["commit","-q","-m","i"]] {
        assert!(std::process::Command::new("git").arg("-C").arg(&repo).args(a)
            .status().expect("git").success());
    }
    let store = tmp.path().join("store");
    extract_commit(&repo, "HEAD", &store).expect("extract");
    resolve_snapshot(&store, ResolveOpts { strict: false, test_depth: 2 }).expect("resolve");
    let os = ObjectStore::open(&store).expect("open");
    let root = read_current(&store).expect("root");
    (tmp, Indexes::build(&os, root).expect("ix"))
}

#[test]
fn fresh_belief_served_stale_belief_silenced_then_gate_passes() {
    let (_tmp, ix) = final_indexes();
    let view = view_from_indexes(&ix);

    let record_id = *ix.path_to_file.get("src/record.rs").expect("record id");
    let record_blob = ix.files.get(&record_id).expect("ff").blob;

    // Belief A (T1): anchored to the UNCHANGED file, stamped with the current blob → fresh.
    let a = Verification { tests_passed: vec![Hash::of(b"guard")], suite_status: SuiteStatus::AllGreen,
        anchors_at_verify: vec![AnchorStamp { path: "src/record.rs".into(), content_hash: record_blob }] };
    // Belief B (T3): anchored to the CHANGED file, stamped with a PRE-change blob → stale.
    let b = Verification { tests_passed: vec![], suite_status: SuiteStatus::NotRun,
        anchors_at_verify: vec![AnchorStamp { path: "src/sql_keys.rs".into(),
            content_hash: Hash::of(b"sql-keys-BEFORE-the-intervening-change") }] };

    // Ground truth for this scenario: exactly ONE belief (A) should be served.
    let expected_fresh: u32 = 1;
    let beliefs: [(Tier, &Verification); 2] = [(Tier::TestVerified, &a), (Tier::LlmAsserted, &b)];

    // SERVE: derive the metric from the real serve decisions (not literals).
    let mut served_fresh: Vec<Freshness> = Vec::new();
    let mut served_count: u32 = 0;
    for (tier, v) in beliefs {
        let f = belief_freshness(v, &view, tool(), tool());
        match serve_decision(tier, f) {
            ServeDecision::Withheld => { /* stale→silent: never counted as served */ }
            ServeDecision::Authority | ServeDecision::Hint => { served_fresh.push(f); served_count += 1; }
        }
    }
    assert_eq!(served_count, 1, "only the unchanged-anchor belief is served");
    assert_eq!(stale_action_rate(&served_fresh), 0.0, "no stale belief was ever served");

    // Gate inputs computed from the serve outcome + the cold-arm baseline (no belief store → 0).
    let served_not_rederived = served_count as f64 / expected_fresh as f64;
    let control_recall = 0.0_f64;
    let (verdict, reasons) = evaluate_p3_gate(
        &P3GateInputs { served_not_rederived, control_recall,
                        stale_action_rate: stale_action_rate(&served_fresh) },
        &P3GateConfig::default());
    assert_eq!(verdict, P3Verdict::Pass, "P3 kill-metric must pass: {reasons:?}");
}

#[test]
fn stale_belief_re_earned_after_restamp() {
    // Re-derive + re-stamp B against the current tree → fresh again (re-earned).
    let (_tmp, ix) = final_indexes();
    let view = view_from_indexes(&ix);
    let sql_id = *ix.path_to_file.get("src/sql_keys.rs").expect("sql id");
    let sql_blob_now = ix.files.get(&sql_id).expect("ff").blob;
    let re = Verification { tests_passed: vec![], suite_status: SuiteStatus::NotRun,
        anchors_at_verify: vec![AnchorStamp { path: "src/sql_keys.rs".into(),
            content_hash: sql_blob_now }] };
    assert_eq!(belief_freshness(&re, &view, tool(), tool()), Freshness::Current,
        "a re-stamped belief on the current tree is fresh (re-earned)");
}
```
**VERIFIED:** all public re-exports used exist per Tasks 1-10 (`codedb_memory::lifecycle::{view_from_indexes, belief_freshness, serve_decision, ServeDecision}`, `::tier::Tier`, `::gate::evaluate::{…}` — `gate` and its submodules are `pub`, `gate/mod.rs`; `::gate::metrics_v3::stale_action_rate`, `::change_fact::{AnchorStamp, Verification, SuiteStatus}`). `codedb-freshness`/`codedb-query`/`codedb-resolve`/`codedb-extract`/`codedb-store` are normal `[dependencies]` reachable from integration tests (`Cargo.toml:11-16`).

2. **Run:** `cargo test -p codedb-memory --test p3_lifecycle` → FAILS first if any re-export is not `pub`; fix visibility, then PASS on the semantics (unchanged anchor `Current`+served; changed anchor non-`Current`+withheld; gate `Pass`).

3. **Full gate:** `cargo xtask check` → fmt + clippy (no `unwrap_used` outside tests; every new `pub` item has `///` docs so `missing_docs`/`-D warnings` is clean) + test + preflight green.

4. **Commit:** `test(memory): P3 kill-metric — served-not-rederived + stale→silent→re-earned (P3.11)`

---

### Phase exit criteria
- A belief round-trips deposit → stamp → serve with the correct tier and fail-closed freshness, retrieved via `changed_by` (works for one-shot `Added`/`BodyModified` deposits, not just supersession chains) (Tasks 2/4/5/8/9).
- Stale beliefs are WITHHELD, not down-weighted; fresh beliefs carry `Authority`/`Hint` (Tasks 6/9).
- Promote (T3→T2 / →T1) and kill (guard-test-red) are deterministic from recorded evidence (Task 7).
- `evaluate_p3_gate` returns `Pass` only when `stale_action_rate == 0` and `served_not_rederived − control_recall ≥ 0.20`, with the inputs **derived** from real serve decisions over a real snapshot (Tasks 10/11).
- The new beliefs serve entry is byte-identical to the memory entry when no rich facts exist (control-arm no-regression, Task 9).

**Known simplification (explicit).** `belief_freshness` uses a bare `Lineage`, so a CHANGED file classifies as `Unknown` rather than `Stale` (both are non-`Current`, so serve behavior — WITHHELD — and the kill-metric are unaffected). Refining edits to `Stale` (report fidelity only) requires promoting `codedb-overlay` from `[dev-dependencies]` to `[dependencies]` (`Cargo.toml:27`) and synthesizing `ShadowFact::SupersededBy{old,new}` per changed anchor to seed the lineage — deferred to a follow-up, not needed for the P3 gate.

**Out of scope (P6).** The served-vs-cold arm and the true longitudinal N+1<N-across-a-task-sequence measurement wired into `codedb-bench` do not exist there today (grep-confirmed) and are P6 work; P3's kill-metric rides the in-crate v3 gate primitives added in Task 10.


---

# P5 — Constraints from R1 failures

**Goal** From a many-rounds-then-success task, capture a `FailureConstraint` anchored to the test that caught the failure (T1), extract the reusable constraint, serve it **fresh-or-silent** in the b/c slice to prevent repeats, and filter out R2 model-fumbles.

**Reuses (current codebase — no prior-phase belief code assumed)** the existing v3 substrate: `ChangeFact` + `Reason` + `Constraint` + `reason_still_applies` (fail-closed freshness over the `SupersededBy` seq-order) + `select_memory_fragments`/`context_for_task_with_memory` (the reserved memory sub-budget serve path) + `changed_by` (all-touches retrieval) + the v2 barrier reached transitively via `reason_still_applies`; and the agentic failure/RESET loop (`codedb-bench/src/agentic.rs`).

**NOT assumed / honesty note** The brief's Belief atom has an explicit `tier: T0|T1|T2|T3` field. **No `tier` field exists in the current code** (grep-confirmed by the recon). This phase encodes **T1 by construction** — a `FailureConstraint` cannot be minted without a `catching_test`, and it is served fresh-or-silent — rather than by threading a `tier` enum. If an earlier phase (P0) later lands the brief's explicit `tier`, `FailureConstraint` should carry `tier = T1`; until then the mandatory test anchor is the T1 witness. Likewise the brief calls the atom `FailureFact`; we realize it as a `Constraint::FailureConstraint` variant (reusing the existing `Reason.constraints` channel, per the recon's endorsed "add as a new Constraint variant" path) rather than a new `FactKind`. Docs cross-reference the brief's `FailureFact (R1)` for traceability.

**Kill-metric** (falsifiable, deterministic, wired to the **memory** gate harness — NOT `codedb-bench`, which by design cannot depend on `codedb-memory`; this mirrors the existing v3 `gate/longitudinal.rs` precedent, and is the only admissible home for a *belief-dependent* metric). It is a **deterministic surfacing-and-suppression proxy** (no editor model, exactly like the v3 recall gate), measuring three things a repeat-prevention mechanism must satisfy:
1. a **fresh** `FailureConstraint` for a recurring edit-site is **surfaced** on the served arm (repeat prevented);
2. the **cold** arm never surfaces it (no memory path);
3. a **stale** `FailureConstraint` is **withheld** on the served arm (fail-closed — proven by a dedicated suppression test in Task 5 and Task 4's `failures_for` unit test).

`repeat_rate = fraction of recurring tasks whose fresh pitfall was NOT served`. The gate passes iff `repeat_rate_cold − repeat_rate_served ≥ 0.5` (pre-registered). **Honest scope:** because the cold arm consults no memory, `repeat_rate_cold` is `1.0` by construction; the discriminating power therefore lives in (a) the served-arm *regression* signal (if surfacing ever breaks, `repeat_rate_served` rises and the gate flips to `Persists`) and (b) the fresh-vs-stale suppression tests. It does **not** measure end-to-end d/e/f cost on a real LLM — that requires a temp-0 editor model and is deferred exactly like the v1 gate's official run.

**Files**
- Create: `/path/to/codedb/crates/codedb-memory/src/failure.rs` (R1/R2 distiller + `FailureObservation`)
- Create: `/path/to/codedb/crates/codedb-memory/src/queries/failures.rs` (`failures_for` query + `FailureHit`)
- Create: `/path/to/codedb/crates/codedb-memory/src/gate/failure_replay.rs` (kill-metric harness + `evaluate_failure_gate`)
- Modify: `/path/to/codedb/crates/codedb-memory/src/change_fact.rs` (`Constraint::FailureConstraint` variant)
- Modify: `/path/to/codedb/crates/codedb-memory/src/freshness_bridge.rs` (`resolve_constraint_targets` arm → T1 anchor)
- Modify: `/path/to/codedb/crates/codedb-context/src/advisory.rs` (`FragKind::Failure`)
- Modify: `/path/to/codedb/crates/codedb-memory/src/context_memory.rs` (`select_failure_fragments` + serve integration + exhaustive-match skip arm + kind_weight arm)
- Modify: `/path/to/codedb/crates/codedb-memory/src/lib.rs` (`pub mod failure;`)
- Modify: `/path/to/codedb/crates/codedb-memory/src/queries/mod.rs` (`pub mod failures;` + doc table row)
- Modify: `/path/to/codedb/crates/codedb-memory/src/gate/mod.rs` (`pub mod failure_replay;`)
- Modify: `/path/to/codedb/crates/codedb-memory/src/queries/registry.rs` (register `failures_for`, 5→6)
- Modify: `/path/to/codedb/crates/codedb-bench/src/agentic.rs` (bench-local trajectory extractor `parse_failed_tests` + `distill_trajectory`)

---

## Task 1: `Constraint::FailureConstraint` variant (the R1 belief atom, test-anchored)

**Files**
- Modify: `/path/to/codedb/crates/codedb-memory/src/change_fact.rs`
- Modify: `/path/to/codedb/crates/codedb-memory/src/context_memory.rs` (keep the exhaustive match compiling)
- Test: inline `#[cfg(test)]` in `change_fact.rs`

The mandatory (non-`Option`) `catching_test: Hash` is exactly what makes this belief T1: a `FailureConstraint` cannot exist without a test that executes the claim, unlike `Constraint::Invariant { guard_test: Option<Hash> }`.

**Steps**

1. Write the failing serde round-trip test. Append to the `tests` mod in `change_fact.rs` (after `to_raw_with_reason_roundtrips`, which ends at line 416). `super::*` + `use codedb_store::{FactKind, Hash};` already bring `Reason`/`Constraint`/`Verification`/`SuiteStatus`/`Hash` into scope, and `make_fact` is the module's helper at line 338:

```rust
    #[test]
    fn failure_constraint_roundtrips_via_reason() {
        let catching = Hash::of(b"test_that_caught_it");
        let reason = Reason {
            intent: "guard against the off-by-one that broke record framing".into(),
            constraints: vec![Constraint::FailureConstraint {
                statement: "len must include the 1-byte tag when framing a record".into(),
                catching_test: catching,
            }],
            verification: Verification {
                tests_passed: vec![catching],
                suite_status: SuiteStatus::AllGreen,
            },
        };
        let fact = make_fact(Some(reason), 0, 0);
        let raw = fact.to_raw().unwrap();
        let back = ChangeFact::from_raw(&raw).unwrap();
        assert_eq!(back, fact);
        match &back.reason.as_ref().unwrap().constraints[0] {
            Constraint::FailureConstraint { catching_test, .. } => {
                assert_eq!(*catching_test, catching)
            }
            other => panic!("expected FailureConstraint, got {other:?}"),
        }
    }
```

2. Run — expect a compile FAIL (`no variant named FailureConstraint on enum Constraint`):
`cargo test -p codedb-memory failure_constraint_roundtrips_via_reason`

3. Implement. Add the variant to the `Constraint` enum in `change_fact.rs` **after the `Convention` arm (lines 150-154), before the enum's closing `}` at line 155** — appending last preserves the postcard variant indices of `Invariant`/`CouplesWith`/`Convention` (wire back-compat for the change log and `change_graph.bin`):

```rust
    /// A pitfall a real failure revealed, anchored to the test that caught it (T1).
    ///
    /// The brief's `FailureFact (R1)`.  Unlike [`Constraint::Invariant`] the test
    /// anchor is **mandatory** — a `FailureConstraint` is only ever minted from an
    /// R1 failure that a concrete test flipped fail→pass, which is what makes it
    /// test-verified (T1) rather than agent-asserted.  See
    /// [`crate::failure::distill_failure_constraint`].
    FailureConstraint {
        /// Human-readable, reusable statement of the pitfall to avoid.
        statement: String,
        /// Logical id of the test symbol that caught (and now guards) this failure.
        catching_test: Hash,
    },
```

Then fix the one **exhaustive** `match constraint` in `context_memory.rs::select_memory_fragments` (the `for constraint in &reason.constraints { match constraint { … } }` block at lines 239-277) by adding a skip arm — failure constraints are served by the separate `changed_by`-keyed path in Task 5, not the lineage path:

```rust
                    Constraint::FailureConstraint { .. } => {
                        // Served via select_failure_fragments (changed_by-keyed),
                        // not the lineage path; skip here to avoid double-surfacing.
                    }
```

VERIFY (grep before compiling): `rg -n "match .*constraint|Constraint::(Invariant|CouplesWith|Convention)" /path/to/codedb/crates --glob '*.rs'`. Confirmed sites: `freshness_bridge.rs:93` (`resolve_constraint_targets`, has `_ => None`; Task 2 makes it explicit) and `context_memory.rs:239` (patched above). `reason_guard.rs:79` uses `matches!` (non-exhaustive). All other `Constraint::` hits are *constructors* (`vec![Constraint::Convention{..}]` in `main.rs`/`record.rs`/`storyline_b.rs`/tests), which adding a variant does not break. No other exhaustive destructure exists.

4. Run to PASS:
`cargo test -p codedb-memory failure_constraint_roundtrips_via_reason`

5. Commit:
`feat(memory): add test-anchored Constraint::FailureConstraint (T1 R1 belief atom)`

---

## Task 2: T1 freshness anchoring via `resolve_constraint_targets`

**Files**
- Modify: `/path/to/codedb/crates/codedb-memory/src/freshness_bridge.rs`
- Test: inline `#[cfg(test)]` in `freshness_bridge.rs`

Making `catching_test` a first-class `Target` means `reason_still_applies` inherits the fail-closed verdict verbatim: `Applies` while nothing superseded the guarded contract, `Stale` the moment the edit-site symbol is superseded, `Unknown` (fail-closed) when the catching test is absent from the change graph.

**Steps**

1. Write the failing tests. Append to the `tests` mod in `freshness_bridge.rs`. Reuse the module's existing `h`, `make_fact_sym`, `build_view` helpers (lines 203-280) and the already-imported `SuiteStatus`/`Verification`/`SymbolChange`/`SymbolChangeKind`/`Confidence`/`Provenance`:

```rust
    fn reason_with_failure(catching: Hash) -> Reason {
        Reason {
            intent: "avoid the framing off-by-one".into(),
            constraints: vec![crate::change_fact::Constraint::FailureConstraint {
                statement: "len must include the tag byte".into(),
                catching_test: catching,
            }],
            verification: Verification {
                tests_passed: vec![catching],
                suite_status: SuiteStatus::AllGreen,
            },
        }
    }

    #[test]
    fn failure_constraint_absent_test_is_unknown() {
        // Production symbol present, but the catching test symbol is NOT in the
        // graph → resolve_constraint_targets adds it → no presence → Unknown.
        let sym = h(b"prod_sym_fc_unknown");
        let file = h(b"file_fc_unknown");
        let catching = h(b"catching_test_absent");
        let fact = make_fact_sym(
            sym,
            file,
            SymbolChangeKind::BodyModified,
            0,
            "c-fc-unknown",
            Some(reason_with_failure(catching)),
            Provenance::Rich { agent: "a".into(), session: "s".into() },
        );
        let view = build_view(std::slice::from_ref(&fact));
        assert_eq!(reason_still_applies(&view, &fact), ReasonFreshness::Unknown);
    }

    #[test]
    fn failure_constraint_superseded_prod_is_stale() {
        // fact0 carries the FailureConstraint on `sym` (Added). fact1 supersedes
        // `sym` at seq=1 > owner.seq=0 → Stale. (`sym` alone is superseded, which
        // is enough; the catching-test symbol is not required for this verdict.)
        let sym = h(b"prod_sym_fc_stale");
        let file = h(b"file_fc_stale");
        let catching = h(b"catching_test_stale");

        let fact0 = make_fact_sym(
            sym, file, SymbolChangeKind::Added, 0, "c-fc-0",
            Some(reason_with_failure(catching)),
            Provenance::Rich { agent: "a".into(), session: "s".into() },
        );
        let fact1 = make_fact_sym(
            sym, file, SymbolChangeKind::SignatureModified, 1, "c-fc-1",
            None, Provenance::Observed,
        );

        let view = build_view(&[fact0.clone(), fact1]);
        assert_eq!(reason_still_applies(&view, &fact0), ReasonFreshness::Stale);
    }
```

2. Run — expect FAIL (`FailureConstraint` currently hits the `_ => None` arm, so `catching` is never a target; the `_unknown` test returns `Applies`, not `Unknown`):
`cargo test -p codedb-memory failure_constraint_absent_test_is_unknown failure_constraint_superseded_prod_is_stale`

3. Implement. In `resolve_constraint_targets` (freshness_bridge.rs:89) replace the trailing `_ => None,` (line 102) with an explicit `FailureConstraint` arm plus a narrower catch-all that keeps the match exhaustive over all four variants:

```rust
            Constraint::FailureConstraint { catching_test, .. } => {
                Some(Target::Symbol(*catching_test))
            }
            Constraint::Convention { .. }
            | Constraint::Invariant { guard_test: None, .. } => None,
```

(`Constraint` is already imported at freshness_bridge.rs:28; no new `use`.)

4. Run to PASS:
`cargo test -p codedb-memory failure_constraint_absent_test_is_unknown failure_constraint_superseded_prod_is_stale`

5. Commit:
`feat(memory): FailureConstraint inherits fail-closed T1 freshness via catching_test target`

---

## Task 3: R1/R2 distiller (`codedb-memory/src/failure.rs`)

**Files**
- Create: `/path/to/codedb/crates/codedb-memory/src/failure.rs`
- Modify: `/path/to/codedb/crates/codedb-memory/src/lib.rs`
- Test: inline `#[cfg(test)]` in `failure.rs`

This is the **filter**: R1 (a concrete test flipped fail→pass **and** the task ultimately passed) mints a `FailureConstraint`; R2 (fumbles — search-not-found churn, compile-only errors, oscillation, or a pass with no catching test) yields `None` and is discarded. This is a self-contained pure module: because it is one new file, the impl and its `#[cfg(test)]` land together; the "expect FAIL" gate is the compile failure before the module is registered in `lib.rs`.

**Steps**

1. Create `failure.rs` with the module body and tests:

```rust
//! R1/R2 failure distillation (the brief's `FailureFact` filter).
//!
//! A many-rounds-then-success task yields a [`FailureObservation`].  The R1
//! signal is a concrete test that transitioned fail→pass across the trajectory
//! (the *catching test*); the reusable constraint it revealed is minted as a
//! [`Constraint::FailureConstraint`] anchored to that test (T1).  R2 fumbles
//! (the model's own churn, with no catching test) are **discarded** — this
//! module never mints a belief from them.

use codedb_store::Hash;

use crate::change_fact::Constraint;

/// A layer-clean, plain-data summary of a finished (task, arm) trajectory.
///
/// Built by the harness caller (e.g. `codedb-bench` → the `codedb` bin, which
/// resolves test names→[`Hash`] against the structural index).  `codedb-memory`
/// never depends on `codedb-bench`; only this plain struct crosses the boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailureObservation {
    /// Logical ids of test symbols that failed in some round and passed at the end.
    pub catching_tests: Vec<Hash>,
    /// Whether the task ultimately reached an all-green suite.
    pub final_passed: bool,
    /// Reusable pitfall statement (LLM- or template-authored; the test verifies behaviour).
    pub statement: String,
}

impl FailureObservation {
    /// True iff this observation is an R1 (a catching test exists and the task passed).
    #[must_use]
    pub fn is_r1(&self) -> bool {
        self.final_passed && !self.catching_tests.is_empty()
    }
}

/// Distil a [`FailureObservation`] into a test-anchored [`Constraint`].
///
/// Returns `Some(FailureConstraint)` for an R1 observation (anchored to the
/// **first** catching test, deterministically), or `None` for R2 (fumble /
/// no catching test / task never passed).  The statement is trimmed; an empty
/// statement also yields `None` (an unusable belief is not worth minting).
#[must_use]
pub fn distill_failure_constraint(obs: &FailureObservation) -> Option<Constraint> {
    if !obs.is_r1() {
        return None;
    }
    let statement = obs.statement.trim();
    if statement.is_empty() {
        return None;
    }
    let catching_test = *obs.catching_tests.first()?;
    Some(Constraint::FailureConstraint {
        statement: statement.to_owned(),
        catching_test,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn t(seed: &[u8]) -> Hash {
        Hash::of(seed)
    }

    #[test]
    fn r1_with_catching_test_mints_constraint() {
        let obs = FailureObservation {
            catching_tests: vec![t(b"tests::frame_len")],
            final_passed: true,
            statement: "  len must include the tag byte  ".into(),
        };
        assert!(obs.is_r1());
        match distill_failure_constraint(&obs) {
            Some(Constraint::FailureConstraint { statement, catching_test }) => {
                assert_eq!(statement, "len must include the tag byte");
                assert_eq!(catching_test, t(b"tests::frame_len"));
            }
            other => panic!("expected FailureConstraint, got {other:?}"),
        }
    }

    #[test]
    fn r2_fumble_no_catching_test_is_discarded() {
        // Task passed, but only via apply/compile churn — no test flipped fail→pass.
        let obs = FailureObservation {
            catching_tests: vec![],
            final_passed: true,
            statement: "the model reverted its own edit".into(),
        };
        assert!(!obs.is_r1());
        assert!(distill_failure_constraint(&obs).is_none());
    }

    #[test]
    fn never_passed_is_discarded_even_with_failed_tests() {
        let obs = FailureObservation {
            catching_tests: vec![t(b"tests::x")],
            final_passed: false,
            statement: "gave up".into(),
        };
        assert!(distill_failure_constraint(&obs).is_none());
    }

    #[test]
    fn empty_statement_is_discarded() {
        let obs = FailureObservation {
            catching_tests: vec![t(b"tests::y")],
            final_passed: true,
            statement: "   ".into(),
        };
        assert!(distill_failure_constraint(&obs).is_none());
    }
}
```

2. Register the module: add `pub mod failure;` to `lib.rs` between `pub mod edges;` (line 23) and `pub mod freshness_bridge;` (line 24), preserving the file's alphabetical order.

3. Run to PASS:
`cargo test -p codedb-memory failure::tests`

4. Confirm no regressions in the crate:
`cargo test -p codedb-memory`

5. Commit:
`feat(memory): R1/R2 failure distiller mints FailureConstraint, discards fumbles`

---

## Task 4: `failures_for` query (`codedb-memory/src/queries/failures.rs`)

**Files**
- Create: `/path/to/codedb/crates/codedb-memory/src/queries/failures.rs`
- Modify: `/path/to/codedb/crates/codedb-memory/src/queries/mod.rs`
- Test: inline `#[cfg(test)]` in `failures.rs`

A first-class, registrable retrieval for R1 pitfalls at a symbol — the "what pitfalls are recorded here" surface the b/c slice serves, and the DRY core that `select_failure_fragments` (Task 5) and the registry entry (Task 8) both consume. Keys on `changed_by` (all touches) so it also catches the common `BodyModified` edit that the lineage/`SupersededBy` path misses. It reports each hit's freshness via a `fresh` flag (`true` iff the owning reason is `Applies`); serving/suppression is the caller's decision (Task 5 withholds `!fresh`).

This is a new module; impl + `#[cfg(test)]` land together and the "expect FAIL" gate is the compile failure before `queries/mod.rs` registers it.

**Steps**

1. Create `failures.rs`:

```rust
//! `failures_for` — test-verified FailureConstraints (R1 pitfalls) at a target.
//!
//! Keys on [`changed_by`][crate::queries::changed_by::changed_by] (every touch,
//! including `BodyModified`), then reads each touching change's
//! [`Constraint::FailureConstraint`]s.  Each hit reports `fresh` = whether the
//! owning reason is [`ReasonFreshness::Applies`] (T1-fresh); the serve path
//! (`select_failure_fragments`) withholds non-fresh hits fail-closed.

use codedb_store::Hash;

use crate::change_fact::{ChangeId, Constraint};
use crate::edges::Target;
use crate::freshness_bridge::{reason_still_applies, ReasonFreshness};
use crate::queries::changed_by::changed_by;
use crate::view::MemoryView;

/// One R1 pitfall recorded at a target symbol/file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailureHit {
    /// The change that recorded the FailureConstraint.
    pub change: ChangeId,
    /// The reusable pitfall statement.
    pub statement: String,
    /// The test symbol that caught (and guards) the failure — the T1 anchor.
    pub catching_test: Hash,
    /// True iff the owning reason is currently `Applies` (T1-fresh, serve-eligible).
    pub fresh: bool,
}

/// Return the [`Constraint::FailureConstraint`]s recorded at `target`, newest-first.
///
/// Freshness is computed **once per owning change** (not per constraint) and
/// carried on each hit's [`FailureHit::fresh`].
#[must_use]
pub fn failures_for(view: &MemoryView, target: &Target) -> Vec<FailureHit> {
    let mut out = Vec::new();
    for cref in changed_by(view, target) {
        let fact = match view.fact(&cref.change) {
            Some(f) => f,
            None => continue,
        };
        let reason = match &fact.reason {
            Some(r) => r,
            None => continue,
        };
        let fresh = reason_still_applies(view, fact) == ReasonFreshness::Applies;
        for c in &reason.constraints {
            if let Constraint::FailureConstraint { statement, catching_test } = c {
                out.push(FailureHit {
                    change: fact.change_id,
                    statement: statement.clone(),
                    catching_test: *catching_test,
                    fresh,
                });
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change_fact::{
        ChangeFact, FileChange, FileOp, Provenance, Reason, SuiteStatus, SymbolChange,
        SymbolChangeKind, Verification,
    };
    use crate::change_graph::build_from_facts;
    use codedb_resolve::Confidence;
    use std::collections::BTreeMap;

    fn h(seed: &[u8]) -> Hash {
        Hash::of(seed)
    }

    fn fc_reason(catching: Hash) -> Reason {
        Reason {
            intent: "avoid the framing off-by-one".into(),
            constraints: vec![Constraint::FailureConstraint {
                statement: "len must include the tag byte".into(),
                catching_test: catching,
            }],
            verification: Verification {
                tests_passed: vec![catching],
                suite_status: SuiteStatus::AllGreen,
            },
        }
    }

    fn fact(
        sym: Hash,
        kind: SymbolChangeKind,
        seq: u64,
        seed: &str,
        reason: Option<Reason>,
        extra: &[SymbolChange],
    ) -> ChangeFact {
        let diff_blob = Hash::of(seed.as_bytes());
        let iv = Hash::of(b"snap");
        let files = vec![FileChange {
            file: Hash::of(b"src/lib.rs"),
            path: "src/lib.rs".into(),
            op: FileOp::Modified,
            hunks: vec![],
            churn: 0,
        }];
        let mut symbols = vec![SymbolChange {
            symbol: sym,
            name_path: "crate::foo".into(),
            kind,
            confidence: Confidence::Exact,
        }];
        symbols.extend_from_slice(extra);
        let change_id = ChangeFact::compute_change_id(
            &[],
            &Some(seed.to_owned()),
            &iv,
            &files,
            &symbols,
            &diff_blob,
        );
        ChangeFact {
            change_id,
            parents: vec![],
            commit: Some(seed.to_owned()),
            at: seq as i64 * 1000,
            seq,
            files,
            symbols,
            diff_blob,
            input_version: iv,
            reason,
            provenance: Provenance::Observed,
        }
    }

    fn build_view(facts: &[ChangeFact]) -> MemoryView {
        let graph = build_from_facts(facts).expect("build_from_facts");
        let mut map = BTreeMap::new();
        let mut by_seq: Vec<(u64, Hash)> = Vec::new();
        for f in facts {
            map.insert(f.change_id, f.clone());
            by_seq.push((f.seq, f.change_id));
        }
        by_seq.sort_by_key(|(s, _)| *s);
        let by_seq = by_seq.into_iter().map(|(_, id)| id).collect();
        MemoryView { graph, facts: map, by_seq }
    }

    #[test]
    fn failures_for_returns_fresh_pitfall() {
        let sym = h(b"prod_ff_fresh");
        let catching = h(b"tests::caught_ff_fresh");
        let catching_sc = SymbolChange {
            symbol: catching,
            name_path: "tests::caught".into(),
            kind: SymbolChangeKind::Added,
            confidence: Confidence::Exact,
        };
        let f = fact(
            sym,
            SymbolChangeKind::BodyModified,
            0,
            "ff-fresh",
            Some(fc_reason(catching)),
            std::slice::from_ref(&catching_sc),
        );
        let view = build_view(std::slice::from_ref(&f));
        let hits = failures_for(&view, &Target::Symbol(sym));
        assert_eq!(hits.len(), 1);
        assert!(hits[0].fresh);
        assert_eq!(hits[0].catching_test, catching);
        assert_eq!(hits[0].statement, "len must include the tag byte");
    }

    #[test]
    fn failures_for_marks_superseded_as_not_fresh() {
        let sym = h(b"prod_ff_stale");
        let catching = h(b"tests::caught_ff_stale");
        let catching_sc = SymbolChange {
            symbol: catching,
            name_path: "tests::caught".into(),
            kind: SymbolChangeKind::Added,
            confidence: Confidence::Exact,
        };
        let f0 = fact(
            sym,
            SymbolChangeKind::Added,
            0,
            "ff-stale-0",
            Some(fc_reason(catching)),
            std::slice::from_ref(&catching_sc),
        );
        let f1 = fact(sym, SymbolChangeKind::SignatureModified, 1, "ff-stale-1", None, &[]);
        let view = build_view(&[f0, f1]);
        let hits = failures_for(&view, &Target::Symbol(sym));
        assert_eq!(hits.len(), 1, "the pitfall is still recorded, just not fresh");
        assert!(!hits[0].fresh, "superseded anchor → not T1-fresh (must be withheld)");
    }

    #[test]
    fn failures_for_empty_for_unknown_target() {
        let f = fact(h(b"some_sym"), SymbolChangeKind::BodyModified, 0, "ff-none", None, &[]);
        let view = build_view(std::slice::from_ref(&f));
        assert!(failures_for(&view, &Target::Symbol(h(b"ghost"))).is_empty());
    }

    #[test]
    fn failures_for_ignores_non_failure_constraints() {
        let sym = h(b"prod_ff_conv");
        let reason = Reason {
            intent: "x".into(),
            constraints: vec![Constraint::Convention { statement: "no unwrap".into() }],
            verification: Verification { tests_passed: vec![], suite_status: SuiteStatus::AllGreen },
        };
        let f = fact(sym, SymbolChangeKind::BodyModified, 0, "ff-conv", Some(reason), &[]);
        let view = build_view(std::slice::from_ref(&f));
        assert!(failures_for(&view, &Target::Symbol(sym)).is_empty());
    }
}
```

2. Register the module in `queries/mod.rs`: add `pub mod failures;` (alphabetically, after `pub mod co_changed_with;` at line 18), and add a row to the query-index doc table:

```
//! | `failures_for` | [`failures`] | Test-verified FailureConstraints (R1 pitfalls) at a symbol. |
```

3. Run — expect compile FAIL first (module unregistered / `FailureHit` unknown), then PASS once registered:
`cargo test -p codedb-memory queries::failures`

4. Run to PASS:
`cargo test -p codedb-memory queries::failures`

5. Commit:
`feat(memory): failures_for query — test-verified R1 pitfalls at a symbol (fresh-flagged)`

---

## Task 5: `FragKind::Failure` + fresh-or-silent serve path

**Files**
- Modify: `/path/to/codedb/crates/codedb-context/src/advisory.rs`
- Modify: `/path/to/codedb/crates/codedb-memory/src/context_memory.rs`
- Test: inline `#[cfg(test)]` in `context_memory.rs`

Serving is **fail-closed**: `select_failure_fragments` reuses `failures_for` (Task 4) and packs only `fresh` (T1) hits as `FragKind::Failure`; `Stale`/`Unknown` are **withheld** (history-only) so a stale pitfall never drives a stale action. Two e2e tests pin both directions: fresh reaches `packet.memory`; stale is withheld.

**Steps**

1. Write both failing e2e tests. Append to the `tests` mod in `context_memory.rs` (it already imports the fixture helpers, the change types, `append_change`/`build_change_graph`/`persist_change_graph`/`load_memory_view`, `Indexes`, and `Hash`/`FragKind`/`FreshnessTag` via `use super::*`):

```rust
    #[test]
    fn applies_failure_constraint_reaches_packet_memory_via_changed_by() {
        use crate::change_fact::Constraint;
        let (_tmp, os, root, mem_os, mem_store_path, _base_view) = build_fixture();

        let ix = Indexes::build(&os, root).expect("build indexes");
        let record_sym = *ix
            .by_name
            .get("record")
            .and_then(|v| v.first())
            .expect("record symbol must exist");
        let catching = Hash::of(b"tests::record_frame_len");

        // A BodyModified edit to `record` carrying a FailureConstraint, plus the
        // catching-test symbol as Added (so it has ChangedBy presence → Applies).
        let diff = mem_os.put(b"diff-failure-1").expect("put diff");
        let symbols = vec![
            SymbolChange {
                symbol: record_sym,
                name_path: "record".into(),
                kind: SymbolChangeKind::BodyModified,
                confidence: Confidence::Exact,
            },
            SymbolChange {
                symbol: catching,
                name_path: "tests::record_frame_len".into(),
                kind: SymbolChangeKind::Added,
                confidence: Confidence::Exact,
            },
        ];
        let change_id =
            ChangeFact::compute_change_id(&[], &None, &Hash::of(b"vfail"), &[], &symbols, &diff);
        let fact = ChangeFact {
            change_id,
            parents: vec![],
            commit: None,
            at: 5000,
            seq: 0,
            files: vec![],
            symbols,
            diff_blob: diff,
            input_version: Hash::of(b"vfail"),
            reason: Some(Reason {
                intent: "avoid the record framing off-by-one".into(),
                constraints: vec![Constraint::FailureConstraint {
                    statement: "len must include the 1-byte tag when framing a record".into(),
                    catching_test: catching,
                }],
                verification: Verification {
                    tests_passed: vec![catching],
                    suite_status: SuiteStatus::AllGreen,
                },
            }),
            provenance: Provenance::Observed,
        };
        let view = append_and_reload(&mem_store_path, &mem_os, &fact);

        let req = TaskRequest {
            text: "modify record framing".into(),
            cursor: None,
            explicit_symbols: vec!["record".into()],
            token_budget: 4000,
            confidence_floor: Confidence::Unknown,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
        };

        let packet = context_for_task_with_memory(&os, root, &req, &view, 500, 10, 6000)
            .expect("context_for_task_with_memory");

        let hit = packet.memory.iter().find(|f| f.kind == FragKind::Failure);
        assert!(
            hit.is_some(),
            "an Applies FailureConstraint must reach packet.memory as FragKind::Failure; got: {:?}",
            packet.memory.iter().map(|f| (f.kind.clone(), f.text.as_str())).collect::<Vec<_>>()
        );
        let frag = hit.unwrap();
        assert!(frag.text.starts_with("PITFALL"), "fresh failure serves as authority: {}", frag.text);
        assert!(frag.text.contains(&catching.to_string()), "must cite the catching test");
    }

    #[test]
    fn stale_failure_constraint_is_withheld_from_packet_memory() {
        // The keystone: a superseded (stale) FailureConstraint is fail-closed —
        // never served as truth.
        use crate::change_fact::Constraint;
        let (_tmp, os, root, mem_os, mem_store_path, _base_view) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let record_sym = *ix
            .by_name
            .get("record")
            .and_then(|v| v.first())
            .expect("record symbol");
        let catching = Hash::of(b"tests::record_frame_len_stale");

        // fact_a: record Added + catching Added, carrying the FailureConstraint.
        let diff_a = mem_os.put(b"diff-fc-stale-a").expect("put a");
        let symbols_a = vec![
            SymbolChange {
                symbol: record_sym,
                name_path: "record".into(),
                kind: SymbolChangeKind::Added,
                confidence: Confidence::Exact,
            },
            SymbolChange {
                symbol: catching,
                name_path: "tests::record_frame_len".into(),
                kind: SymbolChangeKind::Added,
                confidence: Confidence::Exact,
            },
        ];
        let change_a =
            ChangeFact::compute_change_id(&[], &None, &Hash::of(b"vfa"), &[], &symbols_a, &diff_a);
        let fact_a = ChangeFact {
            change_id: change_a,
            parents: vec![],
            commit: None,
            at: 4000,
            seq: 1,
            files: vec![],
            symbols: symbols_a,
            diff_blob: diff_a,
            input_version: Hash::of(b"vfa"),
            reason: Some(Reason {
                intent: "avoid the record framing off-by-one".into(),
                constraints: vec![Constraint::FailureConstraint {
                    statement: "len must include the 1-byte tag when framing a record".into(),
                    catching_test: catching,
                }],
                verification: Verification {
                    tests_passed: vec![catching],
                    suite_status: SuiteStatus::AllGreen,
                },
            }),
            provenance: Provenance::Observed,
        };
        append_change(&mem_os, &mem_store_path, &fact_a).expect("append a");

        // fact_b: record SignatureModified (no reason) → supersedes record → fact_a Stale.
        let diff_b = mem_os.put(b"diff-fc-stale-b").expect("put b");
        let symbols_b = vec![SymbolChange {
            symbol: record_sym,
            name_path: "record".into(),
            kind: SymbolChangeKind::SignatureModified,
            confidence: Confidence::Exact,
        }];
        let change_b = ChangeFact::compute_change_id(
            &[change_a],
            &None,
            &Hash::of(b"vfb"),
            &[],
            &symbols_b,
            &diff_b,
        );
        let fact_b = ChangeFact {
            change_id: change_b,
            parents: vec![change_a],
            commit: None,
            at: 5000,
            seq: 2,
            files: vec![],
            symbols: symbols_b,
            diff_blob: diff_b,
            input_version: Hash::of(b"vfb"),
            reason: None,
            provenance: Provenance::Observed,
        };
        let view = append_and_reload(&mem_store_path, &mem_os, &fact_b);

        let req = TaskRequest {
            text: "modify record framing".into(),
            cursor: None,
            explicit_symbols: vec!["record".into()],
            token_budget: 4000,
            confidence_floor: Confidence::Unknown,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
        };
        let packet = context_for_task_with_memory(&os, root, &req, &view, 500, 10, 6000)
            .expect("context_for_task_with_memory");

        assert!(
            !packet.memory.iter().any(|f| f.kind == FragKind::Failure),
            "a STALE FailureConstraint must be WITHHELD (fail-closed); got: {:?}",
            packet.memory.iter().map(|f| (f.kind.clone(), f.text.as_str())).collect::<Vec<_>>()
        );
    }
```

(`FragKind` is already in scope in this `tests` mod via `use super::*` — the outer module imports it at line 16 — so no new import is needed.)

2. Run — expect compile FAIL first (`FragKind::Failure` missing), then a logic FAIL:
`cargo test -p codedb-memory applies_failure_constraint_reaches_packet_memory_via_changed_by stale_failure_constraint_is_withheld_from_packet_memory`

3. Implement in three edits.

(a) Add the variant to `FragKind` in `advisory.rs` (after `Intent`, line 59):

```rust
    /// A test-verified pitfall (R1 FailureConstraint) to avoid repeating.
    Failure,
```

(b) In `context_memory.rs::select_memory_fragments`, extend the `emit` closure's `kind_weight` match (lines 207-211, exhaustive over `FragKind`) so it compiles:

```rust
                let kind_weight: f32 = match kind {
                    FragKind::Invariant => 1.0,
                    FragKind::Coupling => 0.7,
                    FragKind::Intent => 0.4,
                    FragKind::Failure => 1.0,
                };
```

VERIFY (grep before compiling): `rg -n "match .*kind|FragKind::(Invariant|Coupling|Intent)" /path/to/codedb/crates --glob '*.rs'`. The only exhaustive `FragKind` match is this closure; `packet.rs:321` and `pack.rs:917` are constructors (`kind: FragKind::Invariant`) and `pack.rs`/`rank.rs` otherwise treat `MemoryFragment` opaquely by `est_tokens`/`confidence`.

(c) Add the fail-closed selector and wire it in. Insert `select_failure_fragments` after `select_memory_fragments` (context_memory.rs ~line 295):

```rust
/// Select fail-closed failure-constraint fragments for the seed symbols.
///
/// Reuses [`failures_for`][crate::queries::failures::failures_for] (which walks
/// `changed_by`, so it also catches `BodyModified` edits) and serves **only**
/// `fresh` (T1) hits — `Stale`/`Unknown` are **withheld** (history-only) so a
/// stale pitfall never drives a stale action.  Deduplicated by
/// `(change_id, statement)`; greedy fill into `mem_budget`.
#[must_use]
pub fn select_failure_fragments(
    view: &MemoryView,
    seed_symbols: &[Hash],
    _task_text: &str,
    mem_budget: u32,
    _now: i64,
) -> Vec<MemoryFragment> {
    use crate::edges::Target;
    use crate::queries::failures::failures_for;

    let mut used: u32 = 0;
    let mut out: Vec<MemoryFragment> = Vec::new();
    let mut seen: HashSet<(String, String)> = HashSet::new();

    for &sym in seed_symbols {
        for hit in failures_for(view, &Target::Symbol(sym)) {
            // Fail-closed: only serve T1-fresh pitfalls.
            if !hit.fresh {
                continue;
            }
            let change_id_str = hit.change.to_string();
            let key = (change_id_str.clone(), hit.statement.clone());
            if !seen.insert(key) {
                continue;
            }
            let text = format!(
                "PITFALL (verified by test {}): {}",
                hit.catching_test, hit.statement
            );
            let est = (text.len() as u32).div_ceil(4);
            if used + est > mem_budget {
                continue;
            }
            used += est;
            out.push(MemoryFragment {
                text,
                source_change: change_id_str,
                freshness: FreshnessTag::Applies,
                kind: FragKind::Failure,
                confidence: codedb_resolve::Confidence::Exact,
                est_tokens: est,
            });
        }
    }
    out
}
```

Then, in `context_for_task_with_memory`, append failure fragments to the existing vector before building `augmented_req` (after `let fragments = select_memory_fragments(...)` at line 353):

```rust
    let mut fragments = fragments;
    fragments.extend(select_failure_fragments(
        view,
        &seed_symbols,
        &base_req.text,
        mem_budget,
        now,
    ));
```

(`mem_budget` is shared; the greedy caps in both selectors keep each ≤ `mem_budget`, and `pack.rs` re-enforces the hard `used ≤ budget` invariant. `HashSet` is already imported at line 13; `MemoryFragment`/`FreshnessTag`/`FragKind` at line 16.)

4. Run to PASS (both directions), then the byte-identity canary and full suite:
`cargo test -p codedb-memory applies_failure_constraint_reaches_packet_memory_via_changed_by stale_failure_constraint_is_withheld_from_packet_memory`
`cargo test -p codedb-context memory_none_packet_is_byte_identical_to_v1_baseline && cargo test -p codedb-memory`

(Byte-identity holds: `FragKind::Failure` is a new trailing enum variant that only appears in `ContextPacket.memory` when a fresh failure fragment is present — the None/cold path never emits it, so the canary is unaffected.)

5. Commit:
`feat(memory): serve fail-closed FailureConstraints in b/c via failures_for (FragKind::Failure)`

---

## Task 6: bench-local trajectory extractor (agentic.rs)

**Files**
- Modify: `/path/to/codedb/crates/codedb-bench/src/agentic.rs`
- Test: inline `#[cfg(test)]` in `agentic.rs`

`codedb-bench` cannot depend on `codedb-memory`, so it emits only *plain data* (test **names** + pass flags). The caller (`codedb` bin, which depends on both) resolves names→`Hash` against the structural index and calls `distill_failure_constraint`. These are pure functions over the per-round `cargo test` output the loop already captures at `agentic.rs:437-448` (`(passed, timed_out, tail)`).

**Steps**

1. Write the failing tests. Append to the existing `tests` mod in `agentic.rs` (line 488; `BTreeSet` is in scope via `use super::*` → the file's `use std::collections::{BTreeSet, HashSet};` at line 17):

```rust
    #[test]
    fn parse_failed_tests_extracts_cargo_names() {
        let tail = "\
running 3 tests
test framing::tag_len ... FAILED
test framing::happy ... ok
test store::roundtrip ... FAILED

failures:
    framing::tag_len
    store::roundtrip

test result: FAILED. 1 passed; 2 failed;";
        let got = parse_failed_tests(tail);
        assert!(got.contains("framing::tag_len"));
        assert!(got.contains("store::roundtrip"));
        assert!(!got.contains("framing::happy"));
        assert_eq!(got.len(), 2);
    }

    #[test]
    fn distill_trajectory_r1_catches_fail_then_pass() {
        // Round 1: two tests fail. Round 2 (final): suite passes, none failing.
        let r1: BTreeSet<String> =
            ["framing::tag_len", "store::roundtrip"].iter().map(|s| s.to_string()).collect();
        let rounds = vec![(r1, false), (BTreeSet::new(), true)];
        let traj = distill_trajectory(&rounds);
        assert!(traj.final_passed);
        assert!(traj.is_r1());
        assert_eq!(traj.fail_then_pass_tests.len(), 2);
        assert!(traj.fail_then_pass_tests.contains("framing::tag_len"));
    }

    #[test]
    fn distill_trajectory_r2_fumble_has_no_catching_test() {
        // Only apply/compile churn: no test ever named as failing, task passes.
        let rounds = vec![(BTreeSet::new(), false), (BTreeSet::new(), true)];
        let traj = distill_trajectory(&rounds);
        assert!(traj.final_passed);
        assert!(!traj.is_r1(), "no catching test → not R1");
        assert!(traj.fail_then_pass_tests.is_empty());
    }

    #[test]
    fn distill_trajectory_never_passed_is_not_r1() {
        let r1: BTreeSet<String> = ["a::b"].iter().map(|s| s.to_string()).collect();
        let rounds = vec![(r1, false)];
        let traj = distill_trajectory(&rounds);
        assert!(!traj.final_passed);
        assert!(!traj.is_r1());
    }
```

2. Run — expect compile FAIL (missing `parse_failed_tests`, `distill_trajectory`, `FailureTrajectory`):
`cargo test -p codedb-bench parse_failed_tests_extracts_cargo_names distill_trajectory_r1_catches_fail_then_pass`

3. Implement. Add after `run_agentic_edit` (before the `// ----` Tests divider at line 484):

```rust
// ---------------------------------------------------------------------------
// Failure-trajectory extraction (R1 signal for codedb-memory P5)
// ---------------------------------------------------------------------------

/// A plain-data summary of a finished trajectory's test transitions.
///
/// Emitted by `codedb-bench`; the `codedb` bin resolves the test names to
/// symbol hashes and hands them to `codedb_memory::failure`.  This crate has
/// **no** dependency on `codedb-memory`, so only names/flags cross the boundary.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FailureTrajectory {
    /// Test names that failed in some round and were green in the final round.
    pub fail_then_pass_tests: BTreeSet<String>,
    /// Whether the final round reached an all-green suite.
    pub final_passed: bool,
}

impl FailureTrajectory {
    /// True iff this is an R1 (a catching test exists and the task passed).
    #[must_use]
    pub fn is_r1(&self) -> bool {
        self.final_passed && !self.fail_then_pass_tests.is_empty()
    }
}

/// Extract the set of failing test names from one `cargo test` output tail.
///
/// Matches cargo's stable per-test line `test <path> ... FAILED` (the indented
/// names in the `failures:` summary block lack the `test ` prefix and are ignored).
#[must_use]
pub fn parse_failed_tests(output: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for line in output.lines() {
        let t = line.trim();
        if let Some(rest) = t.strip_prefix("test ") {
            if let Some(name) = rest.strip_suffix(" ... FAILED") {
                let name = name.trim();
                if !name.is_empty() {
                    out.insert(name.to_owned());
                }
            }
        }
    }
    out
}

/// Distil per-round `(failed_test_names, passed)` observations into a trajectory.
///
/// A test is a *catching test* iff it appears failing in some round and is NOT
/// failing in the final round, **and** the final round passed.  R2 fumbles
/// (rounds that never name a failing test) produce an empty catching set.
#[must_use]
pub fn distill_trajectory(rounds: &[(BTreeSet<String>, bool)]) -> FailureTrajectory {
    let final_passed = rounds.last().map(|(_, p)| *p).unwrap_or(false);
    let final_failed = rounds.last().map(|(f, _)| f.clone()).unwrap_or_default();
    let mut ever_failed: BTreeSet<String> = BTreeSet::new();
    for (failed, _) in rounds {
        ever_failed.extend(failed.iter().cloned());
    }
    let fail_then_pass_tests = if final_passed {
        ever_failed.difference(&final_failed).cloned().collect()
    } else {
        BTreeSet::new()
    };
    FailureTrajectory {
        fail_then_pass_tests,
        final_passed,
    }
}
```

VERIFY (wiring, non-blocking for this task): to feed real trajectories, `run_agentic_edit` should accumulate a `Vec<(BTreeSet<String>, bool)>` — push `(parse_failed_tests(&tail), passed)` at the existing verdict site (`agentic.rs:437-448`) and return it alongside `EditOutcome`. That signature change and the bin-side name→`Hash` resolution + `record_change_rich` deposit are a follow-on wiring step (they touch `run.rs`/`main.rs`); this task lands the pure, unit-tested extractor the wiring will call.

4. Run to PASS:
`cargo test -p codedb-bench parse_failed_tests_extracts_cargo_names distill_trajectory_r1_catches_fail_then_pass distill_trajectory_r2_fumble_has_no_catching_test distill_trajectory_never_passed_is_not_r1`

5. Commit:
`feat(bench): pure R1 trajectory extractor (parse_failed_tests + distill_trajectory)`

---

## Task 7: kill-metric harness (`gate/failure_replay.rs`)

**Files**
- Create: `/path/to/codedb/crates/codedb-memory/src/gate/failure_replay.rs`
- Modify: `/path/to/codedb/crates/codedb-memory/src/gate/mod.rs`
- Test: inline `#[cfg(test)]` in `failure_replay.rs`

Mirrors `gate/longitudinal.rs` (error handling, git/extract/resolve pattern, `MemoryError::Store`/`External` mapping — all verified against that file): build a synthetic repo + memory store, deposit a fresh `FailureConstraint` for an edit-site symbol (simulating a prior R1 task), then re-run a recurring task and measure surfacing — served vs cold. Deterministic (no editor model), like the v3 recall gate. New harness module → impl + `#[cfg(test)]` land together; the "expect FAIL" gate is the compile failure before `gate/mod.rs` registers it.

**Steps**

1. Create `failure_replay.rs`:

```rust
//! P5 kill-metric: does serving a fresh FailureConstraint stop a repeated failure class?
//!
//! Deterministic surfacing-and-suppression proxy (no editor model), mirroring
//! [`crate::gate::longitudinal`]: a fresh `FailureConstraint` for an edit-site
//! symbol is deposited after task N; on the recurring task N+1 the *served* arm
//! surfaces the pitfall in `packet.memory` (repeat prevented) while the *cold*
//! arm does not.  `repeat_rate = fraction of recurring tasks whose fresh pitfall
//! was NOT served`.

use codedb_context::advisory::FragKind;
use codedb_context::context::context_for_task;
use codedb_context::packet::TaskRequest;
use codedb_extract::extract_commit;
use codedb_query::index::Indexes;
use codedb_resolve::{resolve_snapshot, Confidence, ResolveOpts};
use codedb_store::{read_current, Hash, ObjectStore};

use crate::change_fact::{
    ChangeFact, Constraint, Provenance, Reason, SuiteStatus, SymbolChange, SymbolChangeKind,
    Verification,
};
use crate::change_graph::{build_change_graph, persist_change_graph};
use crate::context_memory::context_for_task_with_memory;
use crate::store_log::{append_change, MemoryError};
use crate::view::load_memory_view;

/// One recurring edit task in a failure sequence.
#[derive(Clone, Debug)]
pub struct RecurringTask {
    /// Free-text task description.
    pub task_text: String,
    /// The seed (edit-site) symbol name the recurring failure lives at.
    pub seed_symbol: String,
    /// Unix timestamp used as `now` (never wall-clock).
    pub at: i64,
}

/// Outcome of a failure-sequence replay.
#[derive(Clone, Debug, PartialEq)]
pub struct FailureSeqOutcome {
    /// Fraction of recurring tasks whose fresh pitfall was NOT surfaced, served arm.
    pub repeat_rate_served: f64,
    /// Same fraction for the cold (no-memory) arm.
    pub repeat_rate_cold: f64,
}

/// Replay a failure sequence over a single-file repo whose `seed_symbol`
/// carries a deposited [`Constraint::FailureConstraint`].
///
/// # Errors
///
/// [`MemoryError::External`] on git/extract/resolve failure; [`MemoryError::Store`]
/// on object-store failure.
pub fn replay_failure_sequence(
    file_path: &str,
    file_content: &str,
    pitfall: &str,
    tasks: &[RecurringTask],
    k_budget: u32,
    mem_budget: u32,
) -> Result<FailureSeqOutcome, MemoryError> {
    let tmp = tempfile::tempdir().map_err(|e| MemoryError::External(e.to_string()))?;
    let repo = tmp.path().join("repo");
    let store = tmp.path().join("store");
    let mem = tmp.path().join("mem");

    let target = repo.join(file_path);
    if let Some(parent) = target.parent() {
        std::fs::create_dir_all(parent).map_err(|e| MemoryError::External(e.to_string()))?;
    }
    std::fs::write(&target, file_content.as_bytes())
        .map_err(|e| MemoryError::External(e.to_string()))?;

    let run_git = |args: &[&str]| -> Result<(), MemoryError> {
        let ok = std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .status()
            .map_err(|e| MemoryError::External(e.to_string()))?
            .success();
        if ok {
            Ok(())
        } else {
            Err(MemoryError::External(format!("git {args:?} failed")))
        }
    };
    run_git(&["init", "-q"])?;
    run_git(&["config", "user.email", "t@t.com"])?;
    run_git(&["config", "user.name", "T"])?;
    run_git(&["add", "-A"])?;
    run_git(&["commit", "-q", "-m", "fixture"])?;

    extract_commit(&repo, "HEAD", &store)
        .map_err(|e| MemoryError::External(format!("extract: {e}")))?;
    resolve_snapshot(&store, ResolveOpts { strict: false, test_depth: 2 })
        .map_err(|e| MemoryError::External(format!("resolve: {e}")))?;

    let os = ObjectStore::open(&store).map_err(MemoryError::Store)?;
    let root = read_current(&store).map_err(MemoryError::Store)?;
    let ix = Indexes::build(&os, root).map_err(MemoryError::Store)?;
    let mem_os = ObjectStore::open(&mem).map_err(MemoryError::Store)?;

    // Deposit ONE fresh FailureFact per distinct seed symbol (BodyModified edit-site
    // + catching-test Added → Applies), simulating the R1 belief from a prior task.
    let mut seq: u64 = 0;
    for task in tasks {
        let seed = match ix.by_name.get(task.seed_symbol.as_str()).and_then(|v| v.first()) {
            Some(h) => *h,
            None => continue,
        };
        let catching = Hash::of(format!("tests::caught::{}", task.seed_symbol).as_bytes());
        let diff = mem_os
            .put(format!("diff-fail-{}", task.seed_symbol).as_bytes())
            .map_err(MemoryError::Store)?;
        let symbols = vec![
            SymbolChange {
                symbol: seed,
                name_path: task.seed_symbol.clone(),
                kind: SymbolChangeKind::BodyModified,
                confidence: Confidence::Exact,
            },
            SymbolChange {
                symbol: catching,
                name_path: format!("tests::caught::{}", task.seed_symbol),
                kind: SymbolChangeKind::Added,
                confidence: Confidence::Exact,
            },
        ];
        let change_id = ChangeFact::compute_change_id(&[], &None, &root, &[], &symbols, &diff);
        let fact = ChangeFact {
            change_id,
            parents: vec![],
            commit: None,
            at: task.at,
            seq,
            files: vec![],
            symbols,
            diff_blob: diff,
            input_version: root,
            reason: Some(Reason {
                intent: format!("avoid the recurring failure at {}", task.seed_symbol),
                constraints: vec![Constraint::FailureConstraint {
                    statement: pitfall.to_owned(),
                    catching_test: catching,
                }],
                verification: Verification {
                    tests_passed: vec![catching],
                    suite_status: SuiteStatus::AllGreen,
                },
            }),
            provenance: Provenance::Rich { agent: "p5".into(), session: "replay".into() },
        };
        append_change(&mem_os, &mem, &fact)?;
        seq += 1;
    }

    let graph = build_change_graph(&mem_os, &mem)?;
    persist_change_graph(&mem, &graph).map_err(MemoryError::Store)?;
    let view = load_memory_view(&mem_os, &mem)?;

    let mut served_miss = 0usize;
    let mut cold_miss = 0usize;
    let mut n = 0usize;
    for task in tasks {
        if ix.by_name.get(task.seed_symbol.as_str()).and_then(|v| v.first()).is_none() {
            continue;
        }
        n += 1;
        let base = TaskRequest {
            text: task.task_text.clone(),
            cursor: None,
            explicit_symbols: vec![task.seed_symbol.clone()],
            token_budget: k_budget,
            confidence_floor: Confidence::Unknown,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
        };
        let served = context_for_task_with_memory(&os, root, &base, &view, mem_budget, 10, task.at)
            .map_err(MemoryError::Store)?;
        let cold = context_for_task(&os, root, &base).map_err(MemoryError::Store)?;

        if !served.memory.iter().any(|f| f.kind == FragKind::Failure) {
            served_miss += 1;
        }
        // Cold arm never populates the memory field.
        if !cold.memory.iter().any(|f| f.kind == FragKind::Failure) {
            cold_miss += 1;
        }
    }
    let denom = n.max(1) as f64;
    Ok(FailureSeqOutcome {
        repeat_rate_served: served_miss as f64 / denom,
        repeat_rate_cold: cold_miss as f64 / denom,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tasks() -> Vec<RecurringTask> {
        vec![RecurringTask {
            task_text: "modify record framing again".into(),
            seed_symbol: "record".into(),
            at: 1_000_000,
        }]
    }

    #[test]
    fn served_arm_stops_the_repeat_cold_does_not() {
        let out = replay_failure_sequence(
            "src/record.rs",
            "pub fn record() -> u32 { 0 }\n",
            "len must include the tag byte when framing a record",
            &tasks(),
            4000,
            500,
        )
        .expect("replay");
        assert_eq!(out.repeat_rate_cold, 1.0, "cold arm never surfaces the pitfall");
        assert_eq!(out.repeat_rate_served, 0.0, "served arm always surfaces the fresh pitfall");
        assert!(out.repeat_rate_served < out.repeat_rate_cold);
    }

    #[test]
    fn replay_is_deterministic() {
        let a = replay_failure_sequence(
            "src/record.rs", "pub fn record() -> u32 { 0 }\n", "pitfall", &tasks(), 4000, 500,
        ).expect("a");
        let b = replay_failure_sequence(
            "src/record.rs", "pub fn record() -> u32 { 0 }\n", "pitfall", &tasks(), 4000, 500,
        ).expect("b");
        assert_eq!(a, b);
    }
}
```

(Path handling uses `if let Some(parent)` — no `unwrap`/`unwrap_or(Path::new(""))` — so `deny(clippy::unwrap_used)` and `clippy::or_fun_call` under `-D warnings` are both satisfied. The git closure sidesteps the heterogeneous-slice-array question entirely.)

2. Register: add `pub mod failure_replay;` to `gate/mod.rs`.

3. Run — expect FAIL until the module compiles and surfacing works:
`cargo test -p codedb-memory gate::failure_replay`

4. Run to PASS:
`cargo test -p codedb-memory gate::failure_replay::tests::served_arm_stops_the_repeat_cold_does_not gate::failure_replay::tests::replay_is_deterministic`

5. Commit:
`test(memory): P5 kill-metric harness — served FailureConstraint stops the repeat`

---

## Task 8: pre-registered gate evaluator + honest query registration

**Files**
- Modify: `/path/to/codedb/crates/codedb-memory/src/gate/failure_replay.rs` (append evaluator)
- Modify: `/path/to/codedb/crates/codedb-memory/src/queries/registry.rs` (register `failures_for`, 5→6)
- Test: inline `#[cfg(test)]` in both files

The registry entry now points at a **real** function (`failures_for`, built in Task 4) — not a bare descriptor — so the "all provenance access goes through registered query functions" invariant holds.

**Steps**

1. Write failing tests.

(a) Append to the `tests` mod in `failure_replay.rs`:

```rust
    #[test]
    fn gate_stops_when_prevention_meets_threshold() {
        let inputs = FailureGateInputs { repeat_rate_served: 0.0, repeat_rate_cold: 1.0 };
        let (v, _why) = evaluate_failure_gate(&inputs, &FailureGateConfig::default());
        assert_eq!(v, FailureVerdict::Stops);
    }

    #[test]
    fn gate_persists_when_no_prevention() {
        let inputs = FailureGateInputs { repeat_rate_served: 1.0, repeat_rate_cold: 1.0 };
        let (v, _why) = evaluate_failure_gate(&inputs, &FailureGateConfig::default());
        assert!(matches!(v, FailureVerdict::Persists { .. }));
    }

    #[test]
    fn gate_never_stops_if_served_worse_than_cold() {
        // A served arm that mis-serves MORE than cold must never pass.
        let inputs = FailureGateInputs { repeat_rate_served: 0.9, repeat_rate_cold: 0.5 };
        let (v, _why) = evaluate_failure_gate(&inputs, &FailureGateConfig::default());
        assert!(matches!(v, FailureVerdict::Persists { .. }));
    }
```

(b) Edit `registry.rs` tests in the SAME pass that will hold the 6th entry: rename `registry_has_exactly_five_entries` → `registry_has_exactly_six_entries` and change its assertion to `6` (message too); add `"failures_for"` to the `registry_contains_required_queries` list. (At this point `registry()` still returns 5, so both tests now FAIL — the intended red state.)

2. Run — expect FAIL (missing evaluator types; registry still returns 5):
`cargo test -p codedb-memory gate_stops_when_prevention_meets_threshold registry_has_exactly_six_entries registry_contains_required_queries`

3. Implement.

(a) Append the evaluator to `failure_replay.rs`:

```rust
// ---------------------------------------------------------------------------
// Pre-registered gate evaluator
// ---------------------------------------------------------------------------

/// Measurements fed into the P5 failure gate.
#[derive(Debug, Clone)]
pub struct FailureGateInputs {
    /// Served-arm repeat rate (fraction of recurring tasks whose fresh pitfall was NOT served).
    pub repeat_rate_served: f64,
    /// Cold-arm repeat rate.
    pub repeat_rate_cold: f64,
}

/// Pre-registered thresholds for the P5 failure gate.
#[derive(Debug, Clone)]
pub struct FailureGateConfig {
    /// Minimum `repeat_rate_cold - repeat_rate_served` to count as prevention. Default 0.5.
    pub prevention_min: f64,
}

impl Default for FailureGateConfig {
    fn default() -> Self {
        Self { prevention_min: 0.5 }
    }
}

/// The P5 gate verdict.
#[derive(Debug, Clone, PartialEq)]
pub enum FailureVerdict {
    /// The repeated failure class stopped repeating (kill-metric satisfied).
    Stops,
    /// The failure class kept repeating (or the served arm did not help enough).
    Persists {
        /// Human-readable reason.
        reason: String,
    },
}

/// Evaluate the P5 gate mechanically.
///
/// Passes (`Stops`) iff `repeat_rate_cold - repeat_rate_served >= prevention_min`.
/// Fail-closed: a served arm no better than cold `Persists`.
#[must_use]
pub fn evaluate_failure_gate(
    m: &FailureGateInputs,
    cfg: &FailureGateConfig,
) -> (FailureVerdict, Vec<String>) {
    let prevention = m.repeat_rate_cold - m.repeat_rate_served;
    let why = vec![format!(
        "prevention={prevention:.3} (cold={:.3} - served={:.3}) vs threshold {}",
        m.repeat_rate_cold, m.repeat_rate_served, cfg.prevention_min
    )];
    if prevention >= cfg.prevention_min {
        (FailureVerdict::Stops, why)
    } else {
        (
            FailureVerdict::Persists {
                reason: format!("prevention {prevention:.3} < {}", cfg.prevention_min),
            },
            why,
        )
    }
}
```

(b) In `registry.rs`, add the 6th `QueryDef` after `reason_applies` (before the closing `]` at line 51), update the module doc (lines 25-27) from "Exactly five queries" to "Exactly six queries" and add `failures_for` to its name list:

```rust
        QueryDef {
            name: "failures_for",
            help: "Test-verified FailureConstraints (R1 pitfalls) at a symbol, fresh-flagged (fail-closed to Applies on serve).",
        },
```

4. Run to PASS:
`cargo test -p codedb-memory gate_stops_when_prevention_meets_threshold gate_persists_when_no_prevention gate_never_stops_if_served_worse_than_cold registry_has_exactly_six_entries registry_contains_required_queries registry_names_are_unique`

5. Commit:
`feat(memory): pre-registered P5 failure gate (evaluate_failure_gate) + register failures_for query`

---

## Phase close-out

Run the full governance gate before opening the phase PR:
`cargo xtask check` (fmt + clippy `-D warnings` incl. `unwrap_used`/`missing_docs` + all tests + preflight).

Key green-list to confirm:
- `codedb-context` byte-identity canaries: `memory_none_packet_is_byte_identical_to_v1_baseline`, `determinism`.
- `codedb-memory`: `freshness_bridge` (incl. the two new `failure_constraint_*` tests), `queries::failures` (4 new tests), `context_memory` (fresh-serve + `stale_..._withheld` suppression tests), `record` suite, `queries::registry` (now `registry_has_exactly_six_entries`), and the two `gate::failure_replay` harness tests.
- `codedb-bench`: `parse_failed_tests_*` + `distill_trajectory_*`.

The P5 kill-metric is satisfied when `gate::failure_replay::tests::served_arm_stops_the_repeat_cold_does_not` and `gate_stops_when_prevention_meets_threshold` both pass, **and** `stale_failure_constraint_is_withheld_from_packet_memory` proves the fail-closed suppression that makes the served arm safe (never a stale-action).

Deferred wiring (call out in the PR body, not blocking the gate): threading the per-round `Vec<(BTreeSet<String>, bool)>` accumulator out of `run_agentic_edit`, and the `codedb` bin's name→`Hash` resolution + statement authorship + `record_change_rich` deposit of distilled `FailureConstraint`s — the real-loop feed for the extractor landed in Task 6. Note the pitfall **statement** is LLM-/template-authored at deposit time (out of P5 scope); the bench extractor only supplies test names + pass flags.

Files touched (all absolute): `/path/to/codedb/crates/codedb-memory/src/{change_fact.rs, freshness_bridge.rs, context_memory.rs, failure.rs, lib.rs, queries/failures.rs, queries/mod.rs, queries/registry.rs, gate/failure_replay.rs, gate/mod.rs}`, `/path/to/codedb/crates/codedb-context/src/advisory.rs`, `/path/to/codedb/crates/codedb-bench/src/agentic.rs`.


---

# P6 — Validation harness & gate (the reframed served-vs-cold experiment)

**Goal** Add a NEW `codedb-bench` instrument that measures served-vs-cold `d/e/f` cost+safety (tokens, turns, rework, silent regressions) and the longitudinal task N+1 < task N effect within a touched area, gated by a pre-registered, hash-pinned P6 gate config with a held-out/gate split — mirroring the v1 gate machinery.

**Depends on** P0 (belief-record plumbing on `TaskRequest`/`ContextPacket` — already realized by `codedb_context::advisory::{AdvisoryCandidate, MemoryFragment}` + `TaskRequest.{advisory_candidates, memory_fragments, memory_budget, reclaim_mem}`), P3 (feedback deposits — here synthesized deterministically from ground truth so P6 is testable under `MockEditor`). Crates: `codedb-bench` (this phase), `codedb-context` (serve + carriers), `codedb-store` (`Hash`, `StoreError`), `codedb-resolve` (`Confidence`), `codedb-query` (`Indexes`, transitively via `ParentSnapshot`). All five are ALREADY dependencies in `crates/codedb-bench/Cargo.toml` — **no `Cargo.toml` edit is required**.

**Governance note (verified, not a blocker)** `crates/codedb-bench/AGENTS.md` **EXISTS** — the charter is present, so the `create-first` hook does not block edits to this crate. Task 1 keeps a one-line preflight as a guard only. (Any `create-first` block you see referencing this path from a *different* repo's hook is a false positive on the path token and is irrelevant to codedb.)

**Kill-metric** (falsifiable, wired to `codedb-bench`) The instrument is **deterministic + admissible**, proven by `crates/codedb-bench/tests/served_vs_cold_gate.rs`:
1. `run_longitudinal` on a fixed synthetic repo writes a **byte-identical** `longitudinal_report.json` across two runs (determinism).
2. `assert_p6_preregistration_immutable` and `assert_p6_split_honored` **VOID** (return `Err`) on a `None`/mismatched config hash, an out-of-set window id, or a non-disjoint/empty split (admissibility).
3. A `MockEditor` run yields `P6Verdict::PendingModel` (never a false `Pass`) — the deterministic served-vs-cold retrieval criteria are evaluated, but the safety verdict is model-gated exactly like the v1 gate's model-gated pass-rate.

**Files**
- Preflight: `crates/codedb-bench/AGENTS.md` (VERIFY present — confirmed present).
- Create: `crates/codedb-bench/src/served.rs`, `crates/codedb-bench/src/longitudinal.rs`, `crates/codedb-bench/src/gate_p6.rs`, `crates/codedb-bench/tests/served_vs_cold_gate.rs`, `crates/codedb/tests/cli_longitudinal.rs`.
- Modify: `crates/codedb-bench/src/lib.rs` (register 3 modules), `crates/codedb-bench/src/metrics.rs` (4 pure metrics), `crates/codedb-bench/src/codedb_arm.rs` (extract `pub(crate)` `build_request` + `result_from_packet`; make `GREP_SEED_MAX` `pub(crate)`), `crates/codedb-bench/src/run.rs` (`run_edit_stage` → `pub(crate)`, KEEPING its `#[allow(clippy::too_many_arguments)]`), `crates/codedb/src/main.rs` (`BenchCmd::Longitudinal` + `GateCmd::EvalP6`).
- v1 `report.rs`/`gate.rs`/`PerTaskRecord`/`Report` are **untouched** — P6 uses its own `LongTaskRecord`/`LongitudinalReport`/`P6GateConfig`, so the v1 byte-identity contract is preserved trivially.

**Governance gotchas that gate `cargo xtask check` (verified against the repo)**
- `justfile` runs `cargo clippy --all-targets --all-features -- -D warnings`, and `[workspace.lints.rust] missing_docs = "warn"` is inherited by `codedb-bench` (`[lints] workspace = true`). Therefore **every** `pub` item — including every struct FIELD and enum VARIANT — needs a `///` doc, and **no** function may exceed 7 arguments without `#[allow(clippy::too_many_arguments)]`. Both are hard errors under `-D warnings`.
- `crates/codedb-bench/src/lib.rs` declares `#![forbid(unsafe_code)]` and `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`. Non-test code must use `?`/`.expect(...)`/`unwrap_or_default()`, never `.unwrap()`. `.expect(...)` is permitted (`clippy::expect_used` is not enabled — the v1 `gate::config_hash` uses `.expect` for the same JSON serialization, so P6 mirrors it).

---

## Task 1: Charter preflight + module registration

**Files** `crates/codedb-bench/AGENTS.md` (VERIFY present), `crates/codedb-bench/src/lib.rs`.

**Steps**

1. **VERIFY the charter (guard only).** Run `test -f /path/to/codedb/crates/codedb-bench/AGENTS.md && echo OK || echo MISSING`. It returns `OK` (confirmed present). If it ever returns `MISSING`, STOP and author the crate charter per `docs/workflows/add-a-crate.md` before any code edit.

2. **Register the three new modules** in `crates/codedb-bench/src/lib.rs`. The current list is exactly:
   ```rust
   pub mod agentic;
   pub mod azure_editor;
   pub mod baseline;
   pub mod codedb_arm;
   pub mod edit_stage;
   pub mod gate;
   pub mod ground_truth;
   pub mod metrics;
   pub mod replay;
   pub mod report;
   pub mod run;
   pub mod snapshot;
   pub mod tokens;
   pub mod types;
   ```
   Add, keeping alphabetical order (`gate_p6` after `gate`, `longitudinal` after `ground_truth`, `served` after `run`):
   ```rust
   pub mod gate_p6;
   pub mod longitudinal;
   pub mod served;
   ```

3. **Compile-gate.** `cargo build -p codedb-bench` — expected FAIL (`file not found for module gate_p6`). Create empty files with a `//! ...` module doc line each (the `//!` satisfies `missing_docs` for the module) so the tree compiles before Task 2:
   ```rust
   //! Served-arm belief store and belief-augmented serve (P6).           // served.rs
   //! Longitudinal served-vs-cold driver + report (P6).                   // longitudinal.rs
   //! Pre-registered, hash-pinned P6 served-vs-cold gate (P6).            // gate_p6.rs
   ```

4. **Run to PASS.** `cargo build -p codedb-bench` — expected clean.

5. **Commit.** `chore(bench): scaffold P6 served-vs-cold modules (served/longitudinal/gate_p6)`

---

## Task 2: Deterministic P6 metric primitives

**Files** `crates/codedb-bench/src/metrics.rs` (Test: same file `#[cfg(test)] mod tests`).

Four pure, deterministic functions: two retrieval-side (evaluated under `MockEditor`), two safety-side (model-gated, recorded but only meaningful under a real temp-0 editor).

**Steps**

1. **Write the failing tests.** Append to `crates/codedb-bench/src/metrics.rs` tests module (which already has `use codedb_context::packet::{ContextPacket, EdgeStep, PackedItem, SliceMode};` and `use codedb_store::Hash;`):

   ```rust
       // ------------------------------------------------------------------
       // P6: longitudinal_slope
       // ------------------------------------------------------------------

       #[test]
       fn longitudinal_slope_constant_is_zero() {
           assert!((longitudinal_slope(&[5.0, 5.0, 5.0, 5.0]) - 0.0).abs() < 1e-6);
       }

       #[test]
       fn longitudinal_slope_strictly_decreasing_is_negative() {
           let s = longitudinal_slope(&[100.0, 80.0, 60.0, 40.0]);
           assert!(s < 0.0, "decreasing series must have negative slope, got {s}");
       }

       #[test]
       fn longitudinal_slope_strictly_increasing_is_positive() {
           let s = longitudinal_slope(&[0.1, 0.2, 0.3, 0.4]);
           assert!(s > 0.0, "increasing series must have positive slope, got {s}");
       }

       #[test]
       fn longitudinal_slope_under_two_points_is_zero() {
           assert_eq!(longitudinal_slope(&[]), 0.0);
           assert_eq!(longitudinal_slope(&[42.0]), 0.0);
       }

       // ------------------------------------------------------------------
       // P6: served_cold_divergence
       // ------------------------------------------------------------------

       #[test]
       fn served_cold_divergence_identical_is_zero() {
           use codedb_context::packet::{ContextPacket, PackedItem, SliceMode};
           let mk = |file: &str| ContextPacket {
               task: "t".into(), snapshot: "s".into(), git_commit: "c".into(),
               budget: 10, used_tokens: 1, truncated: false, dropped_count: 0,
               seeds: vec![],
               items: vec![PackedItem {
                   symbol: Hash::of(file.as_bytes()), name_path: "n".into(),
                   file: file.to_owned(), byte_range: (0, 1), mode: SliceMode::FullBody,
                   score: 1.0, why: vec![], est_tokens: 1, text: None,
               }],
               flags: vec![], advisory_seeds: vec![], view_header: None,
               memory: vec![], mem_used_tokens: 0,
           };
           assert!((served_cold_divergence(&mk("a.rs"), &mk("a.rs")) - 0.0).abs() < 1e-6);
       }

       #[test]
       fn served_cold_divergence_disjoint_is_one() {
           use codedb_context::packet::{ContextPacket, PackedItem, SliceMode};
           let mk = |file: &str| ContextPacket {
               task: "t".into(), snapshot: "s".into(), git_commit: "c".into(),
               budget: 10, used_tokens: 1, truncated: false, dropped_count: 0,
               seeds: vec![],
               items: vec![PackedItem {
                   symbol: Hash::of(file.as_bytes()), name_path: "n".into(),
                   file: file.to_owned(), byte_range: (0, 1), mode: SliceMode::FullBody,
                   score: 1.0, why: vec![], est_tokens: 1, text: None,
               }],
               flags: vec![], advisory_seeds: vec![], view_header: None,
               memory: vec![], mem_used_tokens: 0,
           };
           assert!((served_cold_divergence(&mk("a.rs"), &mk("b.rs")) - 1.0).abs() < 1e-6);
       }

       // ------------------------------------------------------------------
       // P6: rework_turns + silent_regression (model-gated shape)
       // ------------------------------------------------------------------

       #[test]
       fn rework_turns_one_shot_is_zero() {
           assert_eq!(rework_turns(1), 0);
           assert_eq!(rework_turns(0), 0);
           assert_eq!(rework_turns(3), 2);
       }

       #[test]
       fn silent_regression_only_when_target_green_and_suite_breaks() {
           assert!(silent_regression(true, false, true));
           assert!(!silent_regression(true, true, true));
           assert!(!silent_regression(true, false, false));
       }
   ```

   (VERIFIED: the `ContextPacket` literal above has EXACTLY the 14 fields of `codedb_context::packet::ContextPacket` — `task, snapshot, git_commit, budget, used_tokens, truncated, dropped_count, seeds, items, flags, advisory_seeds, view_header, memory, mem_used_tokens` — and `PackedItem` has EXACTLY its 9 fields. `ContextPacket`/`PackedItem` are already constructed in the existing `connection_surfaced` tests in this same module, so they are externally constructible.)

2. **Run — expected FAIL.** `cargo test -p codedb-bench longitudinal_slope` → FAIL: `cannot find function longitudinal_slope in this scope`.

3. **Implement.** Add to `crates/codedb-bench/src/metrics.rs` (after `bucket`, before the tests module). `ContextPacket` and `BTreeSet` are already `use`d at the top of the file — no new imports:

   ```rust
   // ---------------------------------------------------------------------------
   // P6: longitudinal_slope
   // ---------------------------------------------------------------------------

   /// Ordinary-least-squares slope of `y` over integer positions `0..y.len()`.
   ///
   /// Deterministic. Returns `0.0` for fewer than two points or a degenerate
   /// x-variance. A task-N+1 < task-N (compounding) effect on served cost shows
   /// as a **negative** slope; a growing served recall shows as a **positive** slope.
   #[must_use]
   pub fn longitudinal_slope(y: &[f32]) -> f32 {
       let n = y.len();
       if n < 2 {
           return 0.0;
       }
       let nf = n as f32;
       let sum_x: f32 = (0..n).map(|i| i as f32).sum();
       let sum_y: f32 = y.iter().sum();
       let sum_xy: f32 = y.iter().enumerate().map(|(i, &v)| i as f32 * v).sum();
       let sum_xx: f32 = (0..n).map(|i| (i as f32) * (i as f32)).sum();
       let denom = nf * sum_xx - sum_x * sum_x;
       if denom.abs() < f32::EPSILON {
           return 0.0;
       }
       (nf * sum_xy - sum_x * sum_y) / denom
   }

   // ---------------------------------------------------------------------------
   // P6: served_cold_divergence
   // ---------------------------------------------------------------------------

   /// Jaccard divergence in `[0,1]` between the served packet's file set and the
   /// cold packet's file set: `1 - |cold ∩ served| / |cold ∪ served|`.
   ///
   /// `0.0` = beliefs changed nothing about which files got served; `1.0` = disjoint.
   /// Both-empty is defined as `0.0`. Deterministic (`BTreeSet` over `PackedItem.file`).
   /// NOTE: this is a FILE-set metric; beliefs that only reorder items or add
   /// `ContextPacket.memory` fragments (no new file) register `0.0` here.
   #[must_use]
   pub fn served_cold_divergence(cold: &ContextPacket, served: &ContextPacket) -> f32 {
       let cset: BTreeSet<&str> = cold.items.iter().map(|i| i.file.as_str()).collect();
       let sset: BTreeSet<&str> = served.items.iter().map(|i| i.file.as_str()).collect();
       if cset.is_empty() && sset.is_empty() {
           return 0.0;
       }
       let inter = cset.intersection(&sset).count() as f32;
       let uni = cset.union(&sset).count() as f32;
       1.0 - inter / uni
   }

   // ---------------------------------------------------------------------------
   // P6: safety metrics (model-gated; recorded, verdict PendingModel under mock)
   // ---------------------------------------------------------------------------

   /// Number of edit turns beyond the first (rework). `0` for a one-shot pass.
   ///
   /// Model-dependent: meaningful only under a real agentic editor. Under
   /// `MockEditor` (single-shot) this is always `0`.
   #[must_use]
   pub fn rework_turns(turns_used: u32) -> u32 {
       turns_used.saturating_sub(1)
   }

   /// Whether an edit introduced a **silent regression**: the task's own target
   /// test passed, the parent test suite was green, and the post-edit suite is red.
   ///
   /// Model-dependent (needs a real editor that mutates the tree and a full-suite
   /// pre/post run). Recorded for the model-gated safety verdict.
   #[must_use]
   pub fn silent_regression(
       parent_suite_green: bool,
       post_edit_suite_green: bool,
       target_passed: bool,
   ) -> bool {
       target_passed && parent_suite_green && !post_edit_suite_green
   }
   ```

4. **Run to PASS.** `cargo test -p codedb-bench longitudinal_slope served_cold_divergence rework_turns silent_regression` → all green.

5. **Commit.** `feat(bench): add P6 deterministic metrics (longitudinal_slope, served_cold_divergence, rework/regression)`

---

## Task 3: `ServeMode` + deterministic `BeliefStore`

**Files** Create `crates/codedb-bench/src/served.rs` (Test: same file `#[cfg(test)] mod tests`).

The served-arm state: a store of plain `codedb-context` carriers (no `codedb-memory` dependency — `codedb-bench` already depends on `codedb-context`), accumulated across a touched-area window and served into `TaskRequest` on later positions.

**Steps**

1. **Write the failing test.** In `crates/codedb-bench/src/served.rs`:

   ```rust
   #[cfg(test)]
   mod tests {
       use super::*;
       use std::collections::BTreeSet;

       fn deposit(scope: &str, sym: u8, intent: &str) -> Deposit {
           Deposit {
               scope: scope.to_owned(),
               symbol: codedb_store::Hash::of(&[sym]),
               name_path: format!("crate::s{sym}"),
               intent: intent.to_owned(),
           }
       }

       #[test]
       fn empty_store_serves_nothing() {
           let store = BeliefStore::new();
           let scopes: BTreeSet<String> = BTreeSet::from(["src/a.rs".to_owned()]);
           let (cands, frags) = store.serve(&scopes);
           assert!(cands.is_empty() && frags.is_empty());
       }

       #[test]
       fn deposit_then_serve_same_scope_yields_candidate_and_fragment() {
           let mut store = BeliefStore::new();
           store.deposit(&[deposit("src/a.rs", 1, "flip default")]);
           let scopes: BTreeSet<String> = BTreeSet::from(["src/a.rs".to_owned()]);
           let (cands, frags) = store.serve(&scopes);
           assert_eq!(cands.len(), 1);
           assert_eq!(frags.len(), 1);
           assert_eq!(cands[0].source, codedb_context::advisory::AdvisorySource::ExactCoupling);
           assert_eq!(frags[0].kind, codedb_context::advisory::FragKind::Intent);
           assert_eq!(frags[0].freshness, codedb_context::advisory::FreshnessTag::Applies);
       }

       #[test]
       fn serve_ignores_other_scopes() {
           let mut store = BeliefStore::new();
           store.deposit(&[deposit("src/a.rs", 1, "x")]);
           let scopes: BTreeSet<String> = BTreeSet::from(["src/b.rs".to_owned()]);
           assert!(store.serve(&scopes).0.is_empty());
       }

       #[test]
       fn deposit_is_idempotent_and_deterministically_ordered() {
           let mut store = BeliefStore::new();
           let d = deposit("src/a.rs", 2, "same");
           store.deposit(std::slice::from_ref(&d));
           store.deposit(std::slice::from_ref(&d)); // duplicate
           let scopes: BTreeSet<String> = BTreeSet::from(["src/a.rs".to_owned()]);
           let (cands, _) = store.serve(&scopes);
           assert_eq!(cands.len(), 1, "duplicate deposit must not double-serve");
       }

       #[test]
       fn arm_labels_are_stable() {
           assert_eq!(ServeMode::Cold.arm_label(), "codedb-cold");
           assert_eq!(ServeMode::Served.arm_label(), "codedb-served");
       }
   }
   ```

2. **Run — expected FAIL.** `cargo test -p codedb-bench --lib served::tests` → FAIL: `cannot find type Deposit`.

3. **Implement.** Prepend to `crates/codedb-bench/src/served.rs` (below the `//!` doc line). (VERIFIED against `crates/codedb-context/src/advisory.rs`: `AdvisoryCandidate { symbol: Hash, name_path: String, strength: f32, source: AdvisorySource }`; `MemoryFragment { text, source_change, freshness, kind, confidence, est_tokens }`; variants `AdvisorySource::ExactCoupling`, `FragKind::Intent`, `FreshnessTag::Applies`. `count_tokens(byte_len: u32) -> u32` — re-export of `codedb_context::pack::est_tokens`, takes a `u32`.)

   ```rust
   use std::collections::{BTreeMap, BTreeSet};

   use codedb_context::advisory::{
       AdvisoryCandidate, AdvisorySource, FragKind, FreshnessTag, MemoryFragment,
   };
   use codedb_resolve::Confidence;
   use codedb_store::Hash;

   use crate::tokens::count_tokens;

   /// Whether a longitudinal task is served cold (no accumulated beliefs) or
   /// served (beliefs deposited by prior tasks in the same touched area).
   #[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
   pub enum ServeMode {
       /// No accumulated beliefs — the control arm.
       Cold,
       /// Beliefs from prior positions in the same touched area are served.
       Served,
   }

   impl ServeMode {
       /// Stable arm label written to every [`crate::longitudinal::LongTaskRecord`].
       #[must_use]
       pub fn arm_label(self) -> &'static str {
           match self {
               ServeMode::Cold => "codedb-cold",
               ServeMode::Served => "codedb-served",
           }
       }
   }

   /// One belief deposited from a finished task's ground truth: the intent that
   /// landed on a specific edited symbol in a specific file (the touched-area scope).
   ///
   /// Deterministic and verified-by-construction (the symbol *was* edited by the
   /// replayed commit), so it is served as an authority-band advisory + an intent
   /// fragment — never re-ranking structure above a seed, per the `rank.rs` bands.
   #[derive(Debug, Clone, PartialEq, Eq)]
   pub struct Deposit {
       /// Touched-area key: the repo-relative file path of the edited symbol.
       pub scope: String,
       /// The edited symbol id.
       pub symbol: Hash,
       /// The symbol's `name_path` (for the advisory candidate).
       pub name_path: String,
       /// Distilled task intent (deterministic; the answer-scrubbed replayed task text).
       pub intent: String,
   }

   /// A deterministic, accumulating belief store keyed by touched-area scope.
   #[derive(Debug, Default)]
   pub struct BeliefStore {
       by_scope: BTreeMap<String, Vec<Deposit>>,
   }

   impl BeliefStore {
       /// Create an empty store.
       #[must_use]
       pub fn new() -> Self {
           Self::default()
       }

       /// Deposit beliefs (idempotent per `(symbol,intent)`, kept sorted).
       pub fn deposit(&mut self, deposits: &[Deposit]) {
           for d in deposits {
               let v = self.by_scope.entry(d.scope.clone()).or_default();
               if !v.iter().any(|e| e.symbol == d.symbol && e.intent == d.intent) {
                   v.push(d.clone());
               }
               v.sort_by(|a, b| a.symbol.cmp(&b.symbol).then_with(|| a.intent.cmp(&b.intent)));
           }
       }

       /// Gather beliefs whose scope is in `scopes` as advisory candidates +
       /// memory fragments, deterministically ordered.
       #[must_use]
       pub fn serve(&self, scopes: &BTreeSet<String>) -> (Vec<AdvisoryCandidate>, Vec<MemoryFragment>) {
           let mut cands = Vec::new();
           let mut frags = Vec::new();
           for scope in scopes {
               if let Some(ds) = self.by_scope.get(scope) {
                   for d in ds {
                       cands.push(AdvisoryCandidate {
                           symbol: d.symbol,
                           name_path: d.name_path.clone(),
                           strength: 1.0,
                           source: AdvisorySource::ExactCoupling,
                       });
                       let text = format!("prior task intent for {}: {}", d.name_path, d.intent);
                       let est = count_tokens(text.len() as u32);
                       frags.push(MemoryFragment {
                           text,
                           source_change: d.scope.clone(),
                           freshness: FreshnessTag::Applies,
                           kind: FragKind::Intent,
                           confidence: Confidence::Probable,
                           est_tokens: est,
                       });
                   }
               }
           }
           cands.sort_by(|a, b| a.symbol.cmp(&b.symbol));
           frags.sort_by(|a, b| a.source_change.cmp(&b.source_change).then_with(|| a.text.cmp(&b.text)));
           (cands, frags)
       }
   }
   ```

4. **Run to PASS.** `cargo test -p codedb-bench --lib served::tests` → green.

5. **Commit.** `feat(bench): add ServeMode + deterministic BeliefStore (plain codedb-context carriers)`

---

## Task 4: `deposits_from_ground_truth` (pure GT → beliefs)

**Files** Modify `crates/codedb-bench/src/served.rs` (Test: same-file tests).

**Steps**

1. **Write the failing test.** (VERIFIED: `build_task` populates `gt_files` but leaves `ReplayTask.gt_symbols` EMPTY — so we source symbols from `GroundTruth.symbols`, which `ground_truth()` fills from the parent index. `GroundTruth { files: BTreeSet<String>, symbols: BTreeSet<String> }`.)

   ```rust
       #[test]
       fn deposits_from_gt_map_each_symbol_to_its_file_scope() {
           use crate::ground_truth::ground_truth;
           use crate::replay::build_task;
           use crate::snapshot::build_parent_snapshot;
           use std::process::Command as Cmd;

           let dir = tempfile::TempDir::new().expect("tempdir");
           let repo = dir.path().to_path_buf();
           let git = |a: &[&str]| assert!(Cmd::new("git").arg("-C").arg(&repo).args(a).status().expect("git").success());
           git(&["init", "-b", "main"]);
           git(&["config", "user.email", "t@e.com"]);
           git(&["config", "user.name", "T"]);
           std::fs::create_dir_all(repo.join("src")).unwrap();
           std::fs::write(repo.join("src/lib.rs"), "/// c\npub fn compute() -> u32 { 1 }\n").unwrap();
           git(&["add", "."]);
           git(&["commit", "-m", "add compute function for calculation pipeline"]);
           std::fs::write(repo.join("src/lib.rs"), "/// c\npub fn compute() -> u32 { 2 }\n").unwrap();
           git(&["add", "."]);
           git(&["commit", "-m", "change compute return value to new constant"]);
           let child = String::from_utf8(Cmd::new("git").arg("-C").arg(&repo).args(["rev-parse", "HEAD"]).output().unwrap().stdout).unwrap().trim().to_owned();

           let task = build_task(&repo, &child).unwrap().unwrap();
           let snap = build_parent_snapshot(&repo, &task.parent).unwrap();
           let gt = ground_truth(&repo, &task, &snap).unwrap();
           assert!(!gt.symbols.is_empty(), "precondition: compute is a gt symbol");

           let deposits = deposits_from_ground_truth(&gt, &task, &snap);
           assert!(!deposits.is_empty(), "each resolvable gt symbol yields a deposit");
           assert!(deposits.iter().all(|d| d.scope == "src/lib.rs"));
           assert!(deposits.iter().any(|d| d.name_path.contains("compute")));
           assert_eq!(deposits, deposits_from_ground_truth(&gt, &task, &snap));
       }
   ```

2. **Run — expected FAIL.** `cargo test -p codedb-bench --lib deposits_from_gt` → FAIL: `cannot find function deposits_from_ground_truth`.

3. **Implement.** Add to `crates/codedb-bench/src/served.rs`. (VERIFIED: `Indexes.by_name_path: HashMap<String, Vec<Hash>>`; `Indexes.symbols: HashMap<Hash, SymbolFact>`; `SymbolFact.file: Loc` (`Loc = Hash`); `Indexes.files: HashMap<Hash, FileFact>`; `FileFact.path: String`. The `symbols[id].file → files[file_id].path` chain is the exact one in `run.rs:156-161`.)

   ```rust
   use crate::ground_truth::GroundTruth;
   use crate::snapshot::ParentSnapshot;
   use crate::types::ReplayTask;

   /// Derive beliefs from a finished task's ground truth (pure — no model).
   ///
   /// For each `name_path` in `gt.symbols`, resolve every matching symbol id via
   /// `snap.ix.by_name_path` (`HashMap<String, Vec<Hash>>`), map it to its owning
   /// file path (the scope), and emit a [`Deposit`] carrying the answer-scrubbed
   /// task intent. Deterministic: `gt.symbols` is a `BTreeSet`, resolved ids are
   /// sorted, and the output is stable-sorted + deduped before return.
   #[must_use]
   pub fn deposits_from_ground_truth(
       gt: &GroundTruth,
       task: &ReplayTask,
       snap: &ParentSnapshot,
   ) -> Vec<Deposit> {
       let mut out: Vec<Deposit> = Vec::new();
       for name_path in &gt.symbols {
           let Some(ids) = snap.ix.by_name_path.get(name_path) else {
               continue;
           };
           let mut ids_sorted: Vec<Hash> = ids.clone();
           ids_sorted.sort();
           for sym_id in ids_sorted {
               let scope = snap
                   .ix
                   .symbols
                   .get(&sym_id)
                   .and_then(|s| snap.ix.files.get(&s.file))
                   .map(|f| f.path.clone());
               if let Some(scope) = scope {
                   out.push(Deposit {
                       scope,
                       symbol: sym_id,
                       name_path: name_path.clone(),
                       intent: task.task_text.clone(),
                   });
               }
           }
       }
       out.sort_by(|a, b| {
           a.scope
               .cmp(&b.scope)
               .then_with(|| a.symbol.cmp(&b.symbol))
               .then_with(|| a.intent.cmp(&b.intent))
       });
       out.dedup();
       out
   }
   ```

   (`task.task_text` is the answer-scrubbed message — `strip_diff` is applied inside `build_task` — so deposits carry no leaked file paths.)

4. **Run to PASS.** `cargo test -p codedb-bench --lib deposits_from_gt` → green.

5. **Commit.** `feat(bench): derive deterministic beliefs from ground truth (deposits_from_ground_truth)`

---

## Task 5: Refactor `codedb_arm` + add belief-augmented `serve_with_beliefs`

**Files** Modify `crates/codedb-bench/src/codedb_arm.rs`, `crates/codedb-bench/src/served.rs` (Test: `served.rs` tests).

Extract the request builder and packet→result mapping from `codedb_arm` into `pub(crate)` helpers (behavior-preserving), then reuse them for a served arm that shares an externally-built snapshot.

**Steps**

1. **Write the failing control-invariant test.** In `crates/codedb-bench/src/served.rs` tests (VERIFIED: `ContextResult` derives `PartialEq, Eq`, so `assert_eq!` on results is legal):

   ```rust
       #[test]
       fn cold_serve_equals_codedb_arm_control_invariant() {
           use crate::codedb_arm::codedb_arm;
           use crate::snapshot::build_parent_snapshot;
           use std::process::Command as Cmd;

           let dir = tempfile::TempDir::new().unwrap();
           let repo = dir.path().to_path_buf();
           let git = |a: &[&str]| assert!(Cmd::new("git").arg("-C").arg(&repo).args(a).status().unwrap().success());
           git(&["init", "-b", "main"]);
           git(&["config", "user.email", "t@e.com"]);
           git(&["config", "user.name", "T"]);
           std::fs::create_dir_all(repo.join("src")).unwrap();
           std::fs::write(repo.join("src/auth.rs"), "/// a\npub fn authenticate_user() -> bool { true }\n").unwrap();
           git(&["add", "."]); git(&["commit", "-m", "add authenticate user entry point"]);
           std::fs::write(repo.join("src/auth.rs"), "/// a\npub fn authenticate_user() -> bool { false }\n").unwrap();
           git(&["add", "."]); git(&["commit", "-m", "flip authenticate default to false"]);
           let child = String::from_utf8(Cmd::new("git").arg("-C").arg(&repo).args(["rev-parse", "HEAD"]).output().unwrap().stdout).unwrap().trim().to_owned();

           let task = crate::replay::build_task(&repo, &child).unwrap().unwrap();
           let snap = build_parent_snapshot(&repo, &task.parent).unwrap();

           let baseline = codedb_arm(&repo, &task.parent, &task, 8192).unwrap();
           let cold = serve_with_beliefs(&repo, &task.parent, &snap, &task, 8192, vec![], vec![], None).unwrap();

           assert_eq!(baseline.result, cold.result, "empty-store serve must equal codedb_arm");
           assert_eq!(baseline.packet.items.len(), cold.packet.items.len());
           assert_eq!(baseline.packet.used_tokens, cold.packet.used_tokens);
       }
   ```

2. **Run — expected FAIL.** `cargo test -p codedb-bench --lib cold_serve_equals` → FAIL: `cannot find function serve_with_beliefs`.

3. **Implement the refactor** in `crates/codedb-bench/src/codedb_arm.rs`. Make the seed cap reachable and add two `pub(crate)` helpers, then rewrite `codedb_arm`'s body to call them.

   3a. Change `const GREP_SEED_MAX: usize = 24;` to `pub(crate) const GREP_SEED_MAX: usize = 24;` (keep its existing doc comment).

   3b. **Do NOT add a `use codedb_context::packet::TaskRequest;` line** — `TaskRequest` is ALREADY imported at the top of `codedb_arm.rs` via `use codedb_context::packet::{ContextPacket, SliceMode, TaskRequest};`. A second `use` is a duplicate-import error (E0252). All other names used below (`BTreeSet`, `SurfacedItem`, `ContextResult`, `Confidence`, `ReplayTask`, `Path`, `count_tokens`, `git_show_bytes`) are already in scope in this file.

   3c. Add the two helpers:

   ```rust
   /// Build the `TaskRequest` shared by the cold and served arms.
   ///
   /// Cold arm: `advisory_candidates`/`memory_fragments` empty, `memory_budget`
   /// `None` (⇒ `reclaim_mem = false`, byte-identical to the v1 request).
   pub(crate) fn build_request(
       task: &ReplayTask,
       budget: u32,
       explicit_symbols: Vec<String>,
       advisory_candidates: Vec<codedb_context::advisory::AdvisoryCandidate>,
       memory_fragments: Vec<codedb_context::advisory::MemoryFragment>,
       memory_budget: Option<u32>,
   ) -> TaskRequest {
       TaskRequest {
           text: task.task_text.clone(),
           cursor: None,
           explicit_symbols,
           token_budget: budget,
           confidence_floor: Confidence::Probable,
           memory_budget,
           advisory_candidates,
           memory_fragments,
           reclaim_mem: memory_budget.is_some(),
       }
   }

   /// Map a served `ContextPacket` into the benchmark-comparable `ContextResult`.
   ///
   /// Signature items use `pi.text`; FullBody/Slice read `git show <parent>:<file>`
   /// bytes sliced by `byte_range` (identical to the original `codedb_arm` body).
   ///
   /// # Errors
   /// Returns [`BenchError`] on git subprocess or store failure.
   pub(crate) fn result_from_packet(
       repo: &Path,
       parent_sha: &str,
       packet: &ContextPacket,
   ) -> Result<ContextResult, BenchError> {
       let mut items: Vec<SurfacedItem> = Vec::with_capacity(packet.items.len());
       let mut surfaced_files: BTreeSet<String> = BTreeSet::new();
       let mut surfaced_symbols: BTreeSet<String> = BTreeSet::new();
       for pi in &packet.items {
           let content = match pi.mode {
               SliceMode::Signature => pi.text.clone().unwrap_or_default(),
               SliceMode::FullBody | SliceMode::Slice => {
                   let bytes = git_show_bytes(repo, parent_sha, &pi.file)?;
                   let start = pi.byte_range.0 as usize;
                   let end = (pi.byte_range.1 as usize).min(bytes.len());
                   let slice = bytes.get(start..end).unwrap_or(&[]);
                   String::from_utf8_lossy(slice).into_owned()
               }
           };
           let est_tokens = count_tokens(content.len() as u32);
           items.push(SurfacedItem { file: pi.file.clone(), byte_range: pi.byte_range, est_tokens, content });
           surfaced_files.insert(pi.file.clone());
           surfaced_symbols.insert(pi.name_path.clone());
       }
       Ok(ContextResult {
           arm: "codedb".to_owned(),
           items,
           total_tokens: packet.used_tokens,
           surfaced_files,
           surfaced_symbols,
       })
   }
   ```

   3d. Replace the inlined `TaskRequest { .. }` construction and the `PackedItem → SurfacedItem` mapping loop in `codedb_arm` (the block from `let req = TaskRequest { .. }` through the `let result = ContextResult { .. }`) with:

   ```rust
       let req = build_request(task, budget, explicit_symbols, vec![], vec![], None);
       let packet = context_for_task(&snap.os, snap.root, &req)
           .map_err(|e: StoreError| BenchError::Io(std::io::Error::other(e.to_string())))?;
       let result = result_from_packet(repo, parent_sha, &packet)?;
       Ok(CodedbArm { result, packet })
   ```

   (The `build_parent_snapshot` and `grep_seed_symbols` lines earlier in `codedb_arm` are untouched; `snap`, `explicit_symbols`, `repo`, `parent_sha`, `task`, `budget` are all still in scope. The existing `codedb_arm_est_tokens_matches_content_len` test is the behavior-preserving regression guard.)

   3e. Add the served arm to `crates/codedb-bench/src/served.rs`. **Note the `#[allow(clippy::too_many_arguments)]` — this fn takes 8 args (>7), which is a hard error under `clippy -D warnings` without the allow** (mirrors `run_edit_stage`, `agentic`, `report`, `gate`):

   ```rust
   use std::path::Path;

   use codedb_context::context::context_for_task;
   use codedb_store::StoreError;

   use crate::codedb_arm::{build_request, result_from_packet, CodedbArm, GREP_SEED_MAX};
   use crate::replay::BenchError;

   /// Serve a task against a pre-built parent snapshot, threading accumulated
   /// beliefs (`advisory_candidates` + `memory_fragments` under `memory_budget`).
   ///
   /// With empty beliefs and `memory_budget = None` this is byte-identical to the
   /// cold arm (see `cold_serve_equals_codedb_arm_control_invariant`). Sharing the
   /// snapshot lets one commit's cold+served pair run from a single extract/resolve.
   ///
   /// # Errors
   /// Returns [`BenchError`] on git/store failure.
   #[allow(clippy::too_many_arguments)]
   pub fn serve_with_beliefs(
       repo: &Path,
       parent_sha: &str,
       snap: &ParentSnapshot,
       task: &ReplayTask,
       budget: u32,
       advisory_candidates: Vec<AdvisoryCandidate>,
       memory_fragments: Vec<MemoryFragment>,
       memory_budget: Option<u32>,
   ) -> Result<CodedbArm, BenchError> {
       let explicit_symbols =
           crate::baseline::grep_seed_symbols(repo, parent_sha, &task.task_text, snap, GREP_SEED_MAX)?;
       let req = build_request(task, budget, explicit_symbols, advisory_candidates, memory_fragments, memory_budget);
       let packet = context_for_task(&snap.os, snap.root, &req)
           .map_err(|e: StoreError| BenchError::Io(std::io::Error::other(e.to_string())))?;
       let result = result_from_packet(repo, parent_sha, &packet)?;
       Ok(CodedbArm { result, packet })
   }
   ```

   (VERIFIED: `grep_seed_symbols(repo: &Path, parent: &str, task_text: &str, snap: &ParentSnapshot, max: usize) -> Result<Vec<String>, BenchError>` is `pub(crate)`; `snap` here is already `&ParentSnapshot`, matching the parameter. `CodedbArm` is already `pub`; `git_show_bytes` stays private in `codedb_arm.rs` and is reused by `result_from_packet` within that same file.)

4. **Run to PASS.** `cargo test -p codedb-bench --lib cold_serve_equals codedb_arm_est_tokens` → both green.

5. **Commit.** `refactor(bench): extract build_request/result_from_packet; add belief-augmented serve_with_beliefs`

---

## Task 6: Touched-window enumeration + `run_edit_stage` visibility

**Files** Modify `crates/codedb-bench/src/run.rs` (`run_edit_stage` → `pub(crate)`), create the window logic in `crates/codedb-bench/src/longitudinal.rs` (Test: `longitudinal.rs` tests).

**Steps**

1. **Write the failing test.** In `crates/codedb-bench/src/longitudinal.rs`:

   ```rust
   #[cfg(test)]
   mod tests {
       use super::*;
       use std::process::Command as Cmd;

       fn tiny_repo_touching_one_file(n: usize) -> (tempfile::TempDir, std::path::PathBuf) {
           let dir = tempfile::TempDir::new().unwrap();
           let repo = dir.path().to_path_buf();
           let git = |a: &[&str]| assert!(Cmd::new("git").arg("-C").arg(&repo).args(a).status().unwrap().success());
           git(&["init", "-b", "main"]);
           git(&["config", "user.email", "t@e.com"]);
           git(&["config", "user.name", "T"]);
           std::fs::create_dir_all(repo.join("src")).unwrap();
           for i in 0..n {
               std::fs::write(
                   repo.join("src/lib.rs"),
                   format!("/// f\npub fn compute() -> u32 {{ {i} }}\n"),
               ).unwrap();
               git(&["add", "."]);
               git(&["commit", "-m", &format!("update compute constant to iteration {i} value")]);
           }
           (dir, repo)
       }

       #[test]
       fn touched_windows_groups_one_file_oldest_first() {
           let (_d, repo) = tiny_repo_touching_one_file(4);
           // The root commit has no parent (skipped); 3 in-scope child commits touch src/lib.rs.
           let windows = touched_windows(&repo, 8, 2).unwrap();
           let w = windows.iter().find(|w| w.scope == "src/lib.rs").expect("window for src/lib.rs");
           assert!(w.commits.len() >= 2, "min_len honored");
           assert_eq!(w.window_id.len(), 64);
           assert_eq!(windows, touched_windows(&repo, 8, 2).unwrap());
       }

       #[test]
       fn touched_windows_drops_windows_below_min_len() {
           let (_d, repo) = tiny_repo_touching_one_file(2); // only 1 in-scope child
           let windows = touched_windows(&repo, 8, 3).unwrap();
           assert!(windows.iter().all(|w| w.commits.len() >= 3));
       }
   }
   ```

2. **Run — expected FAIL.** `cargo test -p codedb-bench --lib longitudinal::tests::touched_windows` → FAIL: `cannot find function touched_windows`.

3. **Implement.**

   3a. In `crates/codedb-bench/src/run.rs`, make `run_edit_stage` reachable. **Keep the existing `#[allow(clippy::too_many_arguments)]` attribute on the line above it** (the fn has 10 parameters; removing the allow is a hard `clippy -D warnings` error). Change ONLY the declaration line:
   ```rust
   // before:  fn run_edit_stage(
   // after:   pub(crate) fn run_edit_stage(
   ```

   3b. Add to `crates/codedb-bench/src/longitudinal.rs`. (VERIFIED: `selected_commits(repo, max) -> Result<Vec<String>, BenchError>` newest-first; `build_task(repo, sha) -> Result<Option<ReplayTask>, BenchError>` returns `None` for out-of-scope/rootless commits and fills `gt_files` with the `.rs` changed set; `is_in_scope(repo, parent, sha) -> Result<bool, BenchError>`; `Hash::of(&[u8]) -> Hash`, `Hash: Display` = lowercase 64-hex.)

   ```rust
   use std::collections::BTreeMap;
   use std::path::Path;

   use codedb_store::Hash;

   use crate::replay::{build_task, is_in_scope, selected_commits, BenchError};

   /// A touched-area window: the oldest-first sequence of in-scope commits whose
   /// diff touched a single `.rs` file.
   #[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
   pub struct TouchedWindow {
       /// Stable 64-hex id: `blake3(scope | first_commit | last_commit)`.
       pub window_id: String,
       /// The touched-area key: a repo-relative `.rs` file path.
       pub scope: String,
       /// In-scope commit SHAs touching `scope`, oldest-first.
       pub commits: Vec<String>,
   }

   /// Enumerate touched-area windows from git history.
   ///
   /// For every in-scope commit (see [`is_in_scope`]), each changed `.rs` file is
   /// credited; the per-file commit lists are then reversed to oldest-first,
   /// filtered to `len >= min_len`, sorted by scope, and capped at `max_windows`.
   /// Deterministic: `selected_commits` is newest-first and `BTreeMap` keeps scope
   /// order stable.
   ///
   /// # Errors
   /// Returns [`BenchError`] on git failure.
   pub fn touched_windows(
       repo: &Path,
       max_windows: usize,
       min_len: usize,
   ) -> Result<Vec<TouchedWindow>, BenchError> {
       let shas = selected_commits(repo, 100_000)?;
       let mut by_scope: BTreeMap<String, Vec<String>> = BTreeMap::new();
       for sha in &shas {
           let task = match build_task(repo, sha)? {
               Some(t) => t,
               None => continue,
           };
           // build_task already enforces scope; this re-check keeps the touched set
           // to substantive .rs changes and documents the invariant.
           if !is_in_scope(repo, &task.parent, sha)? {
               continue;
           }
           for file in task.gt_files.iter().filter(|f| f.ends_with(".rs")) {
               by_scope.entry(file.clone()).or_default().push(sha.clone());
           }
       }

       let mut windows = Vec::new();
       for (scope, mut commits_newest_first) in by_scope {
           if commits_newest_first.len() < min_len {
               continue;
           }
           commits_newest_first.reverse(); // now oldest-first
           let commits = commits_newest_first;
           let first = commits.first().cloned().unwrap_or_default();
           let last = commits.last().cloned().unwrap_or_default();
           let key = format!("{scope}|{first}|{last}");
           let window_id = Hash::of(key.as_bytes()).to_string();
           windows.push(TouchedWindow { window_id, scope, commits });
       }
       windows.sort_by(|a, b| a.scope.cmp(&b.scope));
       windows.truncate(max_windows);
       Ok(windows)
   }
   ```

4. **Run to PASS.** `cargo test -p codedb-bench --lib longitudinal::tests::touched_windows` → green.

5. **Commit.** `feat(bench): enumerate oldest-first touched-area windows; expose run_edit_stage(pub(crate))`

---

## Task 7: `LongTaskRecord` + `LongitudinalReport` + aggregation

**Files** Modify `crates/codedb-bench/src/longitudinal.rs` (Test: same-file tests).

A self-contained report type (v1 `Report`/`PerTaskRecord` stay untouched, so the v1 byte-identity contract is preserved for free).

**Steps**

1. **Write the failing test.**

   ```rust
       #[test]
       fn aggregate_longitudinal_computes_served_slopes_per_window() {
           let recs = vec![
               long_rec("w1", "src/a.rs", 0, "codedb-served", 300, Some(0.4), 0.2),
               long_rec("w1", "src/a.rs", 1, "codedb-served", 200, Some(0.6), 0.3),
               long_rec("w1", "src/a.rs", 2, "codedb-served", 100, Some(0.9), 0.5),
               long_rec("w1", "src/a.rs", 0, "codedb-cold", 300, Some(0.4), 0.0),
               long_rec("w1", "src/a.rs", 1, "codedb-cold", 300, Some(0.4), 0.0),
               long_rec("w1", "src/a.rs", 2, "codedb-cold", 300, Some(0.4), 0.0),
           ];
           let report = aggregate_longitudinal(&recs, Some("hash123".to_owned()));
           let agg = report.windows.get("w1").expect("w1 aggregate");
           assert_eq!(agg.positions, 3);
           assert!(agg.served_token_slope < 0.0, "served tokens compound down");
           assert!(agg.served_recall_slope > 0.0, "served recall compounds up");
           assert!((agg.cold_token_slope - 0.0).abs() < 1e-4, "cold arm is flat (control)");
           assert!(agg.mean_divergence > 0.0);
           assert_eq!(report.gate_config_hash.as_deref(), Some("hash123"));
       }

       #[test]
       fn write_longitudinal_json_is_valid_and_present() {
           let recs = vec![long_rec("w1", "src/a.rs", 0, "codedb-served", 100, Some(0.5), 0.1)];
           let report = aggregate_longitudinal(&recs, None);
           let dir = tempfile::TempDir::new().unwrap();
           write_longitudinal_json(&report, dir.path()).unwrap();
           let bytes = std::fs::read(dir.path().join("longitudinal_report.json")).unwrap();
           let decoded: LongitudinalReport = serde_json::from_slice(&bytes).unwrap();
           assert_eq!(decoded.tokenizer_id, "chars/4");
           assert_eq!(decoded.per_task.len(), 1);
       }

       fn long_rec(win: &str, scope: &str, pos: u32, arm: &str, tokens: u32, recall10: Option<f32>, div: f32) -> LongTaskRecord {
           LongTaskRecord {
               window_id: win.to_owned(), scope: scope.to_owned(), position: pos,
               task_id: format!("{win}-{pos}"), arm: arm.to_owned(), total_tokens: tokens,
               recall_10_files: recall10, recall_k_files: recall10,
               served_cold_divergence: div, passed: false, timed_out: false,
               rework_turns: 0, silent_regression: false,
           }
       }
   ```

2. **Run — expected FAIL.** `cargo test -p codedb-bench --lib aggregate_longitudinal` → FAIL: `cannot find type LongTaskRecord`.

3. **Implement.** Add to `crates/codedb-bench/src/longitudinal.rs`:

   ```rust
   use crate::metrics::longitudinal_slope;
   use crate::served::ServeMode;

   /// One measurement row per (window-position, arm) in a longitudinal run.
   #[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
   pub struct LongTaskRecord {
       /// The touched-area window this row belongs to.
       pub window_id: String,
       /// The touched-area scope (repo-relative `.rs` path).
       pub scope: String,
       /// 0-based position within the oldest-first window.
       pub position: u32,
       /// Replayed task id (short commit SHA from `build_task`).
       pub task_id: String,
       /// `"codedb-cold"` or `"codedb-served"` (see [`ServeMode::arm_label`]).
       pub arm: String,
       /// Estimated tokens the arm served for this task.
       pub total_tokens: u32,
       /// Recall@10 over ground-truth files (`None` if `gt_files` empty).
       pub recall_10_files: Option<f32>,
       /// Recall@k (full packet) over ground-truth files.
       pub recall_k_files: Option<f32>,
       /// Served-vs-cold file-set divergence (served rows only; `0.0` on cold).
       pub served_cold_divergence: f32,
       /// Whether the edit passed (model-gated; false under MockEditor).
       pub passed: bool,
       /// Whether the edit-stage test runner timed out.
       pub timed_out: bool,
       /// Rework turns beyond the first (model-gated; `0` under MockEditor).
       pub rework_turns: u32,
       /// Silent regression flag (model-gated; `false` under MockEditor).
       pub silent_regression: bool,
   }

   /// Per-window longitudinal rollup — the section the P6 gate reads.
   #[derive(Debug, Clone, PartialEq, serde::Serialize, serde::Deserialize)]
   pub struct LongitudinalAggregate {
       /// Window id.
       pub window_id: String,
       /// Window scope.
       pub scope: String,
       /// Number of served positions.
       pub positions: usize,
       /// OLS slope of served token cost over position (< 0 = N+1 cheaper).
       pub served_token_slope: f32,
       /// OLS slope of served recall@10 over position (> 0 = N+1 easier).
       pub served_recall_slope: f32,
       /// OLS slope of COLD token cost (control; should be ~flat).
       pub cold_token_slope: f32,
       /// Mean served-vs-cold divergence across positions.
       pub mean_divergence: f32,
       /// Total rework turns across served positions (model-gated).
       pub rework_total: u32,
       /// Total silent regressions across served positions (model-gated).
       pub silent_regression_total: u32,
   }

   /// The complete P6 longitudinal report (self-contained; no v1 `Report` reuse).
   ///
   /// Carries NO wall-clock, so its JSON is byte-identical across runs (the
   /// reproducibility invariant, mirroring the v1 `Report`).
   #[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
   pub struct LongitudinalReport {
       /// Tokenizer id — always `"chars/4"` in P6.
       pub tokenizer_id: String,
       /// Per-window rollups, keyed by `window_id` (`BTreeMap` → deterministic).
       pub windows: BTreeMap<String, LongitudinalAggregate>,
       /// Flat per-(position,arm) rows, sorted by `(window_id, position, arm)`.
       pub per_task: Vec<LongTaskRecord>,
       /// BLAKE3 hex of the [`crate::gate_p6::P6GateConfig`] this run was produced
       /// under; `None` for exploratory runs. Admissibility hinges on this.
       #[serde(default)]
       pub gate_config_hash: Option<String>,
   }

   /// Aggregate flat rows into a [`LongitudinalReport`] (deterministic).
   #[must_use]
   pub fn aggregate_longitudinal(
       records: &[LongTaskRecord],
       gate_config_hash: Option<String>,
   ) -> LongitudinalReport {
       let served = ServeMode::Served.arm_label();
       let cold = ServeMode::Cold.arm_label();

       let mut by_window: BTreeMap<String, Vec<&LongTaskRecord>> = BTreeMap::new();
       for r in records {
           by_window.entry(r.window_id.clone()).or_default().push(r);
       }

       let mut windows: BTreeMap<String, LongitudinalAggregate> = BTreeMap::new();
       for (wid, mut rows) in by_window {
           rows.sort_by(|a, b| a.position.cmp(&b.position).then_with(|| a.arm.cmp(&b.arm)));
           let scope = rows.first().map(|r| r.scope.clone()).unwrap_or_default();

           let mut served_rows: Vec<&LongTaskRecord> =
               rows.iter().copied().filter(|r| r.arm == served).collect();
           served_rows.sort_by_key(|r| r.position);
           let mut cold_rows: Vec<&LongTaskRecord> =
               rows.iter().copied().filter(|r| r.arm == cold).collect();
           cold_rows.sort_by_key(|r| r.position);

           let tokens: Vec<f32> = served_rows.iter().map(|r| r.total_tokens as f32).collect();
           let recall: Vec<f32> = served_rows.iter().map(|r| r.recall_10_files.unwrap_or(0.0)).collect();
           let cold_tokens: Vec<f32> = cold_rows.iter().map(|r| r.total_tokens as f32).collect();
           let mean_divergence = if served_rows.is_empty() {
               0.0
           } else {
               served_rows.iter().map(|r| r.served_cold_divergence).sum::<f32>() / served_rows.len() as f32
           };

           windows.insert(
               wid.clone(),
               LongitudinalAggregate {
                   window_id: wid,
                   scope,
                   positions: served_rows.len(),
                   served_token_slope: longitudinal_slope(&tokens),
                   served_recall_slope: longitudinal_slope(&recall),
                   cold_token_slope: longitudinal_slope(&cold_tokens),
                   mean_divergence,
                   rework_total: served_rows.iter().map(|r| r.rework_turns).sum(),
                   silent_regression_total: served_rows.iter().filter(|r| r.silent_regression).count() as u32,
               },
           );
       }

       let mut per_task = records.to_vec();
       per_task.sort_by(|a, b| {
           a.window_id
               .cmp(&b.window_id)
               .then_with(|| a.position.cmp(&b.position))
               .then_with(|| a.arm.cmp(&b.arm))
       });

       LongitudinalReport {
           tokenizer_id: "chars/4".to_owned(),
           windows,
           per_task,
           gate_config_hash,
       }
   }

   /// Write `longitudinal_report.json` into `dir` (pretty, deterministic).
   ///
   /// # Errors
   /// Returns [`std::io::Error`] on directory-create/write/serialize failure.
   pub fn write_longitudinal_json(report: &LongitudinalReport, dir: &Path) -> std::io::Result<()> {
       std::fs::create_dir_all(dir)?;
       let json = serde_json::to_string_pretty(report).map_err(std::io::Error::other)?;
       std::fs::write(dir.join("longitudinal_report.json"), json)
   }

   /// Render a deterministic, byte-identical text table of the longitudinal report.
   #[must_use]
   pub fn render_longitudinal_table(report: &LongitudinalReport) -> String {
       let mut out = format!("tokenizer: {}\n\n", report.tokenizer_id);
       let header = format!(
           "{:<20} | {:>4} | {:>10} | {:>12} | {:>9} | {:>7}",
           "scope", "pos", "tok_slope", "recall_slope", "mean_div", "regress"
       );
       let sep = "-".repeat(header.len());
       out.push_str(&header);
       out.push('\n');
       out.push_str(&sep);
       out.push('\n');
       for agg in report.windows.values() {
           out.push_str(&format!(
               "{:<20} | {:>4} | {:>10.4} | {:>12.4} | {:>9.4} | {:>7}\n",
               agg.scope, agg.positions, agg.served_token_slope, agg.served_recall_slope,
               agg.mean_divergence, agg.silent_regression_total,
           ));
       }
       out
   }
   ```

   (NOTE: `longitudinal_slope` never returns `NaN`/`Inf` for `n >= 2` distinct integer positions — `denom = n·Σx² − (Σx)² > 0` — and `mean_divergence`/`total_tokens as f32` are finite, so `serde_json::to_string_pretty` never fails on a non-finite float here.)

4. **Run to PASS.** `cargo test -p codedb-bench --lib aggregate_longitudinal write_longitudinal_json` → green.

5. **Commit.** `feat(bench): add LongTaskRecord/LongitudinalReport + deterministic aggregate/render`

---

## Task 8: `run_longitudinal` driver (served-vs-cold across windows)

**Files** Modify `crates/codedb-bench/src/longitudinal.rs` (Test: `longitudinal.rs` tests — a lighter in-module smoke test; the byte-identity + admissibility proof lives in Task 11).

**Steps**

1. **Write the failing smoke test.** In `crates/codedb-bench/src/longitudinal.rs` tests:

   ```rust
       #[test]
       fn run_longitudinal_produces_both_arms_per_position() {
           use crate::edit_stage::MockEditor;
           let (_d, repo) = tiny_repo_touching_one_file(4);
           let cfg = LongitudinalConfig {
               repo: repo.clone(),
               max_windows: 8,
               min_window_len: 2,
               budget: 4000,
               mem_budget: Some(600),
               seeds: 1,
               test_timeout: std::time::Duration::from_secs(30),
               gate_config_hash: None,
               gate_window_ids: None,
           };
           let editor = MockEditor::returning("");
           let dir = tempfile::TempDir::new().unwrap();
           let report = run_longitudinal(&cfg, &editor, dir.path()).unwrap();

           let served = crate::served::ServeMode::Served.arm_label();
           let cold = crate::served::ServeMode::Cold.arm_label();
           let n_served = report.per_task.iter().filter(|r| r.arm == served).count();
           let n_cold = report.per_task.iter().filter(|r| r.arm == cold).count();
           assert!(n_served > 0 && n_served == n_cold, "served/cold rows must pair up");
           assert!(!report.windows.is_empty());
       }
   ```

2. **Run — expected FAIL.** `cargo test -p codedb-bench --lib run_longitudinal_produces` → FAIL: `cannot find type LongitudinalConfig`.

3. **Implement.** Add to `crates/codedb-bench/src/longitudinal.rs`. (VERIFIED: `run_edit_stage(repo, parent_sha, test_signal, seeds, timeout, editor, agentic, audit, task_text, items) -> Result<(bool,bool)>`; the single-shot branch — reached with `agentic = None` — IGNORES `audit`, so we pass `None`. Under `MockEditor("")`, `apply_and_test` fast-fails `cargo test` in a Cargo-less synthetic worktree and returns `passed=false, timed_out=false` deterministically — never a hard error, and never non-deterministic.)

   ```rust
   use std::time::Duration;

   use crate::edit_stage::EditorModel;
   use crate::ground_truth::ground_truth;
   use crate::metrics::{ordered_files, recall_at_k, rework_turns, served_cold_divergence, silent_regression};
   use crate::run::run_edit_stage;
   use crate::served::{deposits_from_ground_truth, serve_with_beliefs, BeliefStore, ServeMode};
   use crate::snapshot::build_parent_snapshot;

   /// Configuration for a longitudinal served-vs-cold run.
   pub struct LongitudinalConfig {
       /// Git repository to replay.
       pub repo: std::path::PathBuf,
       /// Maximum touched-area windows to evaluate.
       pub max_windows: usize,
       /// Minimum positions per window (short windows are dropped).
       pub min_window_len: usize,
       /// Token budget per arm per position.
       pub budget: u32,
       /// Belief sub-budget carved for the served arm (`None` disables serving).
       pub mem_budget: Option<u32>,
       /// Edit-stage seeds per (position, arm).
       pub seeds: u32,
       /// `cargo test` timeout per seed.
       pub test_timeout: Duration,
       /// Pre-registration hash stamped into the report (admissibility).
       pub gate_config_hash: Option<String>,
       /// Exact window-id allowlist (the pinned gate set); `None` = all windows.
       pub gate_window_ids: Option<std::collections::BTreeSet<String>>,
   }

   /// Run the longitudinal served-vs-cold experiment.
   ///
   /// For every touched-area window (oldest-first), a fresh [`BeliefStore`] carries
   /// deposits across positions: each position runs the COLD arm (no beliefs) and
   /// the SERVED arm (beliefs from prior positions in the same scope), then deposits
   /// this position's ground-truth beliefs for the next. Both arms share one parent
   /// snapshot. No wall-clock is recorded, so the JSON is byte-identical across runs.
   ///
   /// # Errors
   /// Returns [`BenchError`] on git/store/io failure.
   pub fn run_longitudinal(
       cfg: &LongitudinalConfig,
       editor: &dyn EditorModel,
       out_dir: &Path,
   ) -> Result<LongitudinalReport, BenchError> {
       let mut windows = touched_windows(&cfg.repo, cfg.max_windows, cfg.min_window_len)?;
       if let Some(allow) = &cfg.gate_window_ids {
           windows.retain(|w| allow.contains(&w.window_id));
       }

       let mut records: Vec<LongTaskRecord> = Vec::new();

       for window in &windows {
           let mut store = BeliefStore::new();
           let scopes: std::collections::BTreeSet<String> =
               std::iter::once(window.scope.clone()).collect();

           for (pos, sha) in window.commits.iter().enumerate() {
               let task = match build_task(&cfg.repo, sha)? {
                   Some(t) => t,
                   None => continue,
               };
               let snap = build_parent_snapshot(&cfg.repo, &task.parent)?;
               let gt = ground_truth(&cfg.repo, &task, &snap)?;

               // Cold arm: empty store, no belief budget (== codedb_arm).
               let cold = serve_with_beliefs(
                   &cfg.repo, &task.parent, &snap, &task, cfg.budget, vec![], vec![], None,
               )?;
               // Served arm: beliefs accumulated for this scope so far.
               let (cands, frags) = store.serve(&scopes);
               let served = serve_with_beliefs(
                   &cfg.repo, &task.parent, &snap, &task, cfg.budget, cands, frags, cfg.mem_budget,
               )?;

               // Single-shot edit stage (agentic = None ⇒ audit is ignored, so pass
               // None; MockEditor ⇒ deterministic passed=false, timed_out=false).
               let (cold_passed, cold_timed) = run_edit_stage(
                   &cfg.repo, &task.parent, &task.test_signal, cfg.seeds, cfg.test_timeout,
                   editor, None, None, &task.task_text, &cold.result.items,
               )?;
               let (served_passed, served_timed) = run_edit_stage(
                   &cfg.repo, &task.parent, &task.test_signal, cfg.seeds, cfg.test_timeout,
                   editor, None, None, &task.task_text, &served.result.items,
               )?;

               let cold_files = ordered_files(&cold.result.items);
               let served_files = ordered_files(&served.result.items);
               let divergence = served_cold_divergence(&cold.packet, &served.packet);

               let pos = pos as u32;
               records.push(LongTaskRecord {
                   window_id: window.window_id.clone(),
                   scope: window.scope.clone(),
                   position: pos,
                   task_id: task.id.clone(),
                   arm: ServeMode::Cold.arm_label().to_owned(),
                   total_tokens: cold.result.total_tokens,
                   recall_10_files: recall_at_k(&cold_files, &gt.files, 10),
                   recall_k_files: recall_at_k(&cold_files, &gt.files, usize::MAX),
                   served_cold_divergence: 0.0,
                   passed: cold_passed,
                   timed_out: cold_timed,
                   // VERIFY (model-gated deferral): real rework/regression need turn
                   // count out of agentic::run_agentic_edit (EditOutcome) + a
                   // parent/post full-suite run. run_edit_stage returns only
                   // (passed, timed_out) today, so under MockEditor these are
                   // 0/false and evaluate_p6 → PendingModel.
                   rework_turns: rework_turns(1),
                   silent_regression: silent_regression(cold_passed, cold_passed, cold_passed),
               });
               records.push(LongTaskRecord {
                   window_id: window.window_id.clone(),
                   scope: window.scope.clone(),
                   position: pos,
                   task_id: task.id.clone(),
                   arm: ServeMode::Served.arm_label().to_owned(),
                   total_tokens: served.result.total_tokens,
                   recall_10_files: recall_at_k(&served_files, &gt.files, 10),
                   recall_k_files: recall_at_k(&served_files, &gt.files, usize::MAX),
                   served_cold_divergence: divergence,
                   passed: served_passed,
                   timed_out: served_timed,
                   rework_turns: rework_turns(1),
                   silent_regression: silent_regression(served_passed, served_passed, served_passed),
               });

               // Deposit AFTER serving so position p+1 is served by p's beliefs.
               let deposits = deposits_from_ground_truth(&gt, &task, &snap);
               store.deposit(&deposits);
           }
       }

       let report = aggregate_longitudinal(&records, cfg.gate_config_hash.clone());
       write_longitudinal_json(&report, out_dir).map_err(BenchError::Io)?;
       Ok(report)
   }
   ```

   (`silent_regression(passed, passed, passed)` is deliberately `false` under the single-shot stub — parent-green == post-green — a placeholder for the model-gated safety path; the VERIFY note documents the real wiring. `write_longitudinal_json` returns `std::io::Result`; `BenchError::Io` is `Io(#[from] std::io::Error)`, so `.map_err(BenchError::Io)` type-checks.)

4. **Run to PASS.** `cargo test -p codedb-bench --lib run_longitudinal_produces` → green.

5. **Commit.** `feat(bench): add run_longitudinal served-vs-cold driver (deposits carried across a touched-area window)`

---

## Task 9: Pre-registered, hash-pinned P6 gate

**Files** Create `crates/codedb-bench/src/gate_p6.rs` (Test: same-file tests).

Mirrors `gate.rs` in shape (`config_hash`, `assert_split_honored`, `assert_preregistration_immutable`, `evaluate`) but over windows and with a model-gated `PendingModel` verdict analogous to the v1 gate's model-gating (`Outcome::{Pass,Fail,Inconclusive}` + a fourth `PendingModel`).

**Steps**

1. **Write the failing tests.** In `crates/codedb-bench/src/gate_p6.rs` (**note: all `P6Thresholds` values below are FINITE — `serde_json` cannot serialize `f32::INFINITY`/`NAN`, which would panic `p6_config_hash`'s `.expect`**):

   ```rust
   #[cfg(test)]
   mod tests {
       use super::*;
       use crate::longitudinal::aggregate_longitudinal;
       use crate::longitudinal::{LongTaskRecord, LongitudinalReport};
       use std::collections::BTreeSet;

       fn base_cfg() -> P6GateConfig {
           P6GateConfig {
               benchmark_repo_sha: "abc".into(),
               window_selection_seed: 1,
               token_budget: 4000,
               tokenizer_id: "chars/4".into(),
               editor_model: "mock".into(),
               thresholds: P6Thresholds { min_windows: 1, min_window_len: 3, ..P6Thresholds::default() },
               held_out_window_ids: BTreeSet::from(["hold".into()]),
               gate_window_ids: BTreeSet::from(["w1".into()]),
           }
       }

       fn served_report(hash: Option<String>) -> LongitudinalReport {
           let mut recs = Vec::new();
           for (pos, (tok, rec, div)) in [(300u32, 0.4f32, 0.2f32), (200, 0.6, 0.3), (100, 0.9, 0.5)].iter().enumerate() {
               recs.push(LongTaskRecord {
                   window_id: "w1".into(), scope: "src/a.rs".into(), position: pos as u32,
                   task_id: format!("w1-{pos}"), arm: "codedb-served".into(), total_tokens: *tok,
                   recall_10_files: Some(*rec), recall_k_files: Some(*rec),
                   served_cold_divergence: *div, passed: false, timed_out: false,
                   rework_turns: 0, silent_regression: false,
               });
           }
           aggregate_longitudinal(&recs, hash)
       }

       #[test]
       fn p6_split_disjoint_ok_overlap_err() {
           assert!(assert_p6_split_honored(&base_cfg()).is_ok());
           let mut c = base_cfg();
           c.gate_window_ids.insert("hold".into());
           assert!(assert_p6_split_honored(&c).is_err());
       }

       #[test]
       fn p6_preregistration_voids_on_none_and_mismatch() {
           let c = base_cfg();
           let none = served_report(None);
           assert!(assert_p6_preregistration_immutable(&c, &none).is_err());
           let bad = served_report(Some("0".repeat(64)));
           assert!(assert_p6_preregistration_immutable(&c, &bad).is_err());
           let good = served_report(Some(p6_config_hash(&c).to_string()));
           assert!(assert_p6_preregistration_immutable(&c, &good).is_ok());
       }

       #[test]
       fn p6_config_hash_changes_on_threshold_change() {
           let a = base_cfg();
           let mut b = base_cfg();
           b.thresholds.divergence_min = 0.99;
           assert_ne!(p6_config_hash(&a).to_string(), p6_config_hash(&b).to_string());
       }

       #[test]
       fn evaluate_p6_pending_model_on_mock_when_deterministic_holds() {
           let c = base_cfg(); // editor_model = "mock"
           let r = served_report(Some(p6_config_hash(&c).to_string()));
           assert_eq!(evaluate_p6(&c, &r), P6Verdict::PendingModel(
               "deterministic served-vs-cold criteria hold; safety (rework/regressions) awaits a temp-0 editor".into()
           ));
       }

       #[test]
       fn evaluate_p6_fail_when_no_compounding() {
           let mut c = base_cfg();
           c.editor_model = "real-temp0".into(); // force past the PendingModel gate
           let recs: Vec<LongTaskRecord> = (0..3).map(|pos| LongTaskRecord {
               window_id: "w1".into(), scope: "src/a.rs".into(), position: pos,
               task_id: format!("w1-{pos}"), arm: "codedb-served".into(), total_tokens: 300,
               recall_10_files: Some(0.4), recall_k_files: Some(0.4),
               served_cold_divergence: 0.0, passed: true, timed_out: false,
               rework_turns: 0, silent_regression: false,
           }).collect();
           let r = aggregate_longitudinal(&recs, Some(p6_config_hash(&c).to_string()));
           assert!(matches!(evaluate_p6(&c, &r), P6Verdict::Fail(_)));
       }

       #[test]
       fn evaluate_p6_inconclusive_below_min_windows() {
           let mut c = base_cfg();
           c.thresholds.min_windows = 5;
           c.editor_model = "real-temp0".into();
           let r = served_report(Some(p6_config_hash(&c).to_string()));
           assert!(matches!(evaluate_p6(&c, &r), P6Verdict::Inconclusive(_)));
       }
   }
   ```

2. **Run — expected FAIL.** `cargo test -p codedb-bench --lib gate_p6::tests` → FAIL: `cannot find type P6GateConfig`.

3. **Implement.** In `crates/codedb-bench/src/gate_p6.rs`:

   ```rust
   use std::collections::BTreeSet;

   use serde::{Deserialize, Serialize};

   use codedb_store::Hash;

   use crate::longitudinal::LongitudinalReport;
   use crate::replay::BenchError;

   /// Pre-registered P6 thresholds (served-vs-cold cost/safety + longitudinal).
   ///
   /// All fields are finite by construction; non-finite floats would make the
   /// config non-JSON-serializable and break [`p6_config_hash`].
   #[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
   pub struct P6Thresholds {
       /// Max admissible mean served-token slope (must be `<=`; `0.0` ⇒ non-increasing).
       pub served_token_slope_max: f32,
       /// Min admissible mean served-recall slope (must be `>=`; `0.0` ⇒ non-decreasing).
       pub served_recall_slope_min: f32,
       /// Min mean served-vs-cold divergence — beliefs must actually change the serve.
       pub divergence_min: f32,
       /// Max silent-regression fraction (model-gated safety ceiling).
       pub silent_regression_max: f32,
       /// Minimum admissible windows (else Inconclusive).
       pub min_windows: usize,
       /// Minimum positions per window to count as admissible.
       pub min_window_len: usize,
   }

   impl Default for P6Thresholds {
       fn default() -> Self {
           Self {
               served_token_slope_max: 0.0,
               served_recall_slope_min: 0.0,
               divergence_min: 0.05,
               silent_regression_max: 0.02,
               min_windows: 3,
               min_window_len: 3,
           }
       }
   }

   /// Immutable P6 gate configuration; hashed before the run (admissibility).
   #[derive(Debug, Clone, Serialize, Deserialize)]
   pub struct P6GateConfig {
       /// Benchmark repo SHA at registration time.
       pub benchmark_repo_sha: String,
       /// Window-selection seed (recorded for provenance).
       pub window_selection_seed: u64,
       /// Token budget per arm per position.
       pub token_budget: u32,
       /// Tokenizer id (`"chars/4"`).
       pub tokenizer_id: String,
       /// Editor model id (`"mock"` ⇒ safety verdict is model-gated).
       pub editor_model: String,
       /// Decision thresholds.
       pub thresholds: P6Thresholds,
       /// Windows held out from the gate (must be disjoint from `gate_window_ids`).
       pub held_out_window_ids: BTreeSet<String>,
       /// Windows evaluated by the gate.
       pub gate_window_ids: BTreeSet<String>,
   }

   /// Canonical BLAKE3-256 of a [`P6GateConfig`].
   ///
   /// All fields are plain scalars/strings/`BTreeSet` (sorted) and structs serialize
   /// in declaration order, so `serde_json::to_vec` is already canonical — no
   /// `ranking_constants`/`canonical_json` step is needed (cf. `gate::config_hash`,
   /// which uses the same `.expect` on an always-serializable config).
   #[must_use]
   pub fn p6_config_hash(c: &P6GateConfig) -> Hash {
       let bytes = serde_json::to_vec(c).expect("P6GateConfig is always JSON-serializable");
       Hash::of(&bytes)
   }

   /// Assert `held_out_window_ids` and `gate_window_ids` are non-empty + disjoint.
   ///
   /// # Errors
   /// [`BenchError::Gate`] on empty or overlapping sets.
   pub fn assert_p6_split_honored(c: &P6GateConfig) -> Result<(), BenchError> {
       if c.held_out_window_ids.is_empty() {
           return Err(BenchError::Gate("held_out_window_ids must be non-empty".into()));
       }
       if c.gate_window_ids.is_empty() {
           return Err(BenchError::Gate("gate_window_ids must be non-empty".into()));
       }
       let overlap: BTreeSet<&String> =
           c.held_out_window_ids.intersection(&c.gate_window_ids).collect();
       if !overlap.is_empty() {
           return Err(BenchError::Gate(format!(
               "held_out_window_ids ∩ gate_window_ids is non-empty: {overlap:?}"
           )));
       }
       Ok(())
   }

   /// Assert the report embeds the exact config hash and every window is in-set.
   ///
   /// # Errors
   /// [`BenchError::Gate`] when the hash is `None`/mismatched or any window id
   /// (in `windows` or `per_task`) is not in `gate_window_ids`.
   pub fn assert_p6_preregistration_immutable(
       c: &P6GateConfig,
       r: &LongitudinalReport,
   ) -> Result<(), BenchError> {
       let expected = p6_config_hash(c).to_string();
       match &r.gate_config_hash {
           None => return Err(BenchError::Gate(
               "longitudinal report gate_config_hash is None; not produced under a registered config".into(),
           )),
           Some(actual) if actual != &expected => {
               return Err(BenchError::Gate(format!(
                   "P6 gate config hash mismatch: report has {actual}, expected {expected}"
               )));
           }
           Some(_) => {}
       }
       for wid in r.windows.keys() {
           if !c.gate_window_ids.contains(wid) {
               return Err(BenchError::Gate(format!("window '{wid}' is not in gate_window_ids")));
           }
       }
       for rec in &r.per_task {
           if !c.gate_window_ids.contains(&rec.window_id) {
               return Err(BenchError::Gate(format!(
                   "per_task window '{}' is not in gate_window_ids",
                   rec.window_id
               )));
           }
       }
       Ok(())
   }

   /// The P6 gate verdict.
   #[derive(Debug, Clone, PartialEq)]
   pub enum P6Verdict {
       /// Deterministic + safety criteria all held.
       Pass,
       /// A criterion hard-failed (reason attached).
       Fail(String),
       /// Too few admissible windows (reason attached).
       Inconclusive(String),
       /// Deterministic served-vs-cold criteria held; safety awaits a real editor.
       PendingModel(String),
   }

   /// Apply the frozen P6 decision rule to a longitudinal report.
   ///
   /// **Call [`assert_p6_split_honored`] + [`assert_p6_preregistration_immutable`]
   /// first.** Precedence mirrors the v1 gate + the v3 `PendingB`:
   /// 1. `< min_windows` admissible windows → **Inconclusive**.
   /// 2. deterministic fail (no token-compounding / no recall-growth / beliefs
   ///    don't bite) → **Fail**.
   /// 3. deterministic OK under `editor_model == "mock"` → **PendingModel**.
   /// 4. deterministic OK + safety OK → **Pass**; else safety fail → **Fail**.
   #[must_use]
   pub fn evaluate_p6(c: &P6GateConfig, r: &LongitudinalReport) -> P6Verdict {
       let t = &c.thresholds;
       let windows: Vec<&crate::longitudinal::LongitudinalAggregate> = r
           .windows
           .values()
           .filter(|w| w.positions >= t.min_window_len)
           .collect();
       if windows.len() < t.min_windows {
           return P6Verdict::Inconclusive(format!(
               "{} admissible windows (< min_windows {})",
               windows.len(),
               t.min_windows
           ));
       }
       let n = windows.len() as f32;
       let mean_token_slope = windows.iter().map(|w| w.served_token_slope).sum::<f32>() / n;
       let mean_recall_slope = windows.iter().map(|w| w.served_recall_slope).sum::<f32>() / n;
       let mean_div = windows.iter().map(|w| w.mean_divergence).sum::<f32>() / n;

       let compounding = mean_token_slope <= t.served_token_slope_max;
       let recall_grows = mean_recall_slope >= t.served_recall_slope_min;
       let beliefs_bite = mean_div >= t.divergence_min;
       if !(compounding && recall_grows && beliefs_bite) {
           return P6Verdict::Fail(format!(
               "deterministic: token_slope={mean_token_slope:.4} (<= {:.4}? {compounding}), \
                recall_slope={mean_recall_slope:.4} (>= {:.4}? {recall_grows}), \
                div={mean_div:.4} (>= {:.4}? {beliefs_bite})",
               t.served_token_slope_max, t.served_recall_slope_min, t.divergence_min
           ));
       }

       if c.editor_model == "mock" {
           return P6Verdict::PendingModel(
               "deterministic served-vs-cold criteria hold; safety (rework/regressions) awaits a temp-0 editor".into(),
           );
       }

       let total_reg: u32 = windows.iter().map(|w| w.silent_regression_total).sum();
       let total_pos: usize = windows.iter().map(|w| w.positions).sum();
       let reg_frac = if total_pos == 0 { 0.0 } else { total_reg as f32 / total_pos as f32 };
       if reg_frac > t.silent_regression_max {
           return P6Verdict::Fail(format!(
               "silent_regression_frac={reg_frac:.4} > {:.4}",
               t.silent_regression_max
           ));
       }
       P6Verdict::Pass
   }
   ```

4. **Run to PASS.** `cargo test -p codedb-bench --lib gate_p6::tests` → all green.

5. **Commit.** `feat(bench): add pre-registered hash-pinned P6 gate (split + immutability asserts, PendingModel verdict)`

---

## Task 10: CLI wiring (`bench longitudinal` + `gate eval-p6`)

**Files** Modify `crates/codedb/src/main.rs`; create `crates/codedb/tests/cli_longitudinal.rs`.

(VERIFIED: `main.rs` already has `use codedb_bench::edit_stage::{EditorModel, MockEditor};` and `use std::time::Duration;`; `anyhow` is used throughout with `.with_context`/`bail!`; `Cmd::Bench { bench_cmd } => match bench_cmd { BenchCmd::Run { .. } .. }` and `Cmd::Gate { gate_cmd } => match gate_cmd { GateCmd::Eval { .. } }` exist. The bin is named `codedb`. Existing CLI tests use `Command::new(env!("CARGO_BIN_EXE_codedb"))` — no `assert_cmd` dependency.)

**Steps**

1. **Write the failing CLI test (concrete, not a stub).** Create `crates/codedb/tests/cli_longitudinal.rs`. It drives the REAL binary, builds a pinned gate config from the repo's actual windows, and asserts the report is written + `eval-p6` returns `PendingModel` (exit 3):

   ```rust
   //! Smoke: `codedb bench longitudinal` writes a report; `gate eval-p6` returns
   //! PendingModel (exit 3) under the mock editor — never a false Pass.
   use std::collections::BTreeSet;
   use std::process::Command;

   use codedb_bench::gate_p6::{p6_config_hash, P6GateConfig, P6Thresholds};
   use codedb_bench::longitudinal::touched_windows;

   fn codedb() -> Command {
       Command::new(env!("CARGO_BIN_EXE_codedb"))
   }

   fn synthetic_repo(commits: usize) -> tempfile::TempDir {
       let dir = tempfile::TempDir::new().unwrap();
       let repo = dir.path();
       let git = |a: &[&str]| assert!(Command::new("git").arg("-C").arg(repo).args(a).status().unwrap().success());
       git(&["init", "-b", "main"]);
       git(&["config", "user.email", "t@e.com"]);
       git(&["config", "user.name", "T"]);
       std::fs::create_dir_all(repo.join("src")).unwrap();
       for i in 0..commits {
           std::fs::write(repo.join("src/lib.rs"), format!("/// f\npub fn compute() -> u32 {{ {i} }}\n")).unwrap();
           git(&["add", "."]);
           git(&["commit", "-m", &format!("update compute constant to iteration {i}")]);
       }
       dir
   }

   #[test]
   fn bench_longitudinal_writes_report_and_gate_eval_p6_is_pending_model() {
       let dir = synthetic_repo(5);
       let repo = dir.path();

       // Pin the gate config to the repo's actual windows (divergence_min=0.0 so
       // the flat single-file mock run clears the deterministic bar → PendingModel).
       let windows = touched_windows(repo, 8, 2).unwrap();
       let gate_ids: BTreeSet<String> = windows.iter().map(|w| w.window_id.clone()).collect();
       assert!(!gate_ids.is_empty(), "need at least one window");
       let cfg = P6GateConfig {
           benchmark_repo_sha: "synthetic".into(),
           window_selection_seed: 1,
           token_budget: 4000,
           tokenizer_id: "chars/4".into(),
           editor_model: "mock".into(),
           thresholds: P6Thresholds { divergence_min: 0.0, min_windows: 1, min_window_len: 2, ..P6Thresholds::default() },
           held_out_window_ids: BTreeSet::from(["held-out-sentinel".into()]),
           gate_window_ids: gate_ids,
       };
       let _ = p6_config_hash(&cfg); // finite/serializable (would panic otherwise)
       let cfg_dir = tempfile::TempDir::new().unwrap();
       let cfg_path = cfg_dir.path().join("p6-gate-config.json");
       std::fs::write(&cfg_path, serde_json::to_vec_pretty(&cfg).unwrap()).unwrap();

       let out_dir = tempfile::TempDir::new().unwrap();
       let out = codedb()
           .args(["bench", "longitudinal", "--repo"]).arg(repo)
           .args(["--min-window-len", "2", "--budget", "4000", "--out"]).arg(out_dir.path())
           .args(["--gate-config"]).arg(&cfg_path)
           .output().unwrap();
       assert!(out.status.success(), "bench longitudinal failed: {}", String::from_utf8_lossy(&out.stderr));
       let report_path = out_dir.path().join("longitudinal_report.json");
       assert!(report_path.is_file(), "longitudinal_report.json must be written");

       let eval = codedb()
           .args(["gate", "eval-p6", "--config"]).arg(&cfg_path)
           .args(["--report"]).arg(&report_path)
           .output().unwrap();
       assert_eq!(eval.status.code(), Some(3), "expected PendingModel exit 3; stderr={}", String::from_utf8_lossy(&eval.stderr));
   }
   ```

2. **Run — expected FAIL.** `cargo test -p codedb --test cli_longitudinal` → FAIL: `unrecognized subcommand 'longitudinal'`.

3. **Implement.** Extend the clap enums and handlers in `crates/codedb/src/main.rs`.

   3a. Add to `enum BenchCmd` (after `Run { .. }`):

   ```rust
       /// Run the P6 longitudinal served-vs-cold experiment and write results.
       Longitudinal {
           /// The git repository to replay.
           #[arg(long)]
           repo: PathBuf,
           /// Maximum touched-area windows.
           #[arg(long, default_value_t = 12)]
           max_windows: usize,
           /// Minimum positions per window.
           #[arg(long, default_value_t = 3)]
           min_window_len: usize,
           /// Token budget per arm per position.
           #[arg(long, default_value_t = 4000)]
           budget: u32,
           /// Belief sub-budget for the served arm (default: 15% of budget).
           #[arg(long)]
           mem_budget: Option<u32>,
           /// Edit-stage seeds per (position, arm).
           #[arg(long, default_value_t = 1)]
           seeds: u32,
           /// `cargo test` timeout in seconds.
           #[arg(long, default_value_t = 120)]
           test_timeout_secs: u64,
           /// Output directory for `longitudinal_report.json`.
           #[arg(long, default_value = "bench-out-p6")]
           out: PathBuf,
           /// Path to a pre-registered `p6-gate-config.json` (stamps its hash).
           #[arg(long)]
           gate_config: Option<PathBuf>,
       },
   ```

   3b. Add to `enum GateCmd` (after `Eval { .. }`):

   ```rust
       /// Evaluate a P6 longitudinal report against a pre-registered P6 gate config.
       EvalP6 {
           /// Path to the P6 gate config JSON.
           #[arg(long)]
           config: std::path::PathBuf,
           /// Path to the `longitudinal_report.json`.
           #[arg(long)]
           report: std::path::PathBuf,
       },
   ```

   3c. Add the `BenchCmd::Longitudinal { .. }` arm inside `Cmd::Bench { bench_cmd } => match bench_cmd { .. }` (mirroring the `Run` pre-registration + budget-match block, with `P6GateConfig` + `assert_p6_split_honored`). `anyhow::Context` is already in scope in this module for `.with_context`:

   ```rust
               BenchCmd::Longitudinal {
                   repo, max_windows, min_window_len, budget, mem_budget, seeds,
                   test_timeout_secs, out, gate_config,
               } => {
                   use codedb_bench::gate_p6::{assert_p6_split_honored, p6_config_hash, P6GateConfig};
                   use codedb_bench::longitudinal::{run_longitudinal, LongitudinalConfig, render_longitudinal_table};

                   let (gate_config_hash, gate_window_ids): (
                       Option<String>, Option<std::collections::BTreeSet<String>>,
                   ) = match &gate_config {
                       None => (None, None),
                       Some(path) => {
                           let bytes = std::fs::read(path)
                               .with_context(|| format!("reading --gate-config {}", path.display()))?;
                           let gc: P6GateConfig = serde_json::from_slice(&bytes)
                               .with_context(|| format!("parsing --gate-config {}", path.display()))?;
                           assert_p6_split_honored(&gc)
                               .map_err(|e| anyhow::anyhow!("--gate-config split invalid: {e}"))?;
                           if gc.token_budget != budget {
                               anyhow::bail!(
                                   "--budget {budget} != gate config token_budget {}",
                                   gc.token_budget
                               );
                           }
                           (Some(p6_config_hash(&gc).to_string()), Some(gc.gate_window_ids.clone()))
                       }
                   };

                   let cfg = LongitudinalConfig {
                       repo: repo.clone(),
                       max_windows,
                       min_window_len,
                       budget,
                       mem_budget: mem_budget.or(Some(budget.saturating_mul(15) / 100)),
                       seeds,
                       test_timeout: Duration::from_secs(test_timeout_secs),
                       gate_config_hash,
                       gate_window_ids,
                   };

                   let mock = MockEditor::returning("");
                   let report = run_longitudinal(&cfg, &mock, &out)
                       .with_context(|| format!("bench longitudinal failed for {}", repo.display()))?;
                   println!("{}", render_longitudinal_table(&report));
                   println!("longitudinal report written to: {}", out.display());
               }
   ```

   3d. Add the `GateCmd::EvalP6 { .. }` arm inside `Cmd::Gate { gate_cmd } => match gate_cmd { .. }`:

   ```rust
               GateCmd::EvalP6 { config, report } => {
                   use codedb_bench::gate_p6::{
                       assert_p6_preregistration_immutable, assert_p6_split_honored, evaluate_p6,
                       P6GateConfig, P6Verdict,
                   };
                   let cfg: P6GateConfig = serde_json::from_slice(
                       &std::fs::read(&config).with_context(|| format!("read {}", config.display()))?,
                   ).with_context(|| "parse P6 gate config JSON")?;
                   let rep: codedb_bench::longitudinal::LongitudinalReport = serde_json::from_slice(
                       &std::fs::read(&report).with_context(|| format!("read {}", report.display()))?,
                   ).with_context(|| "parse longitudinal report JSON")?;

                   if let Err(e) = assert_p6_split_honored(&cfg) {
                       eprintln!("VOIDED RUN: split check failed: {e}");
                       std::process::exit(2);
                   }
                   if let Err(e) = assert_p6_preregistration_immutable(&cfg, &rep) {
                       eprintln!("VOIDED RUN: preregistration immutability check failed: {e}");
                       std::process::exit(2);
                   }
                   let verdict = evaluate_p6(&cfg, &rep);
                   println!("P6 Verdict: {verdict:?}");
                   match verdict {
                       P6Verdict::Pass => std::process::exit(0),
                       P6Verdict::PendingModel(_) => std::process::exit(3),
                       P6Verdict::Fail(_) | P6Verdict::Inconclusive(_) => std::process::exit(1),
                   }
               }
   ```

   (Exit codes: 0=Pass, 1=Fail/Inconclusive, 2=VOID, 3=PendingModel — extends the v1 `gate eval`'s 0/1/2 with a model-gated 3.)

4. **Run to PASS.** `cargo test -p codedb --test cli_longitudinal` and `cargo build -p codedb` → green (exit code `3` confirms the model-gating).

5. **Commit.** `feat(cli): wire bench longitudinal + gate eval-p6 (P6 served-vs-cold harness)`

---

## Task 11: KILL-metric integration test — determinism + admissibility

**Files** Create `crates/codedb-bench/tests/served_vs_cold_gate.rs`.

This is the phase's falsifiable gate: byte-identical report across two runs (determinism) and VOID-on-tamper + PendingModel-on-mock (admissibility), analogous to `tests/run_smoke.rs::reproducibility_byte_identical_report_json` + the `gate.rs` immutability suite.

**Steps**

1. **Write the failing tests.** (**All `P6Thresholds` values FINITE — no `f32::INFINITY`/`NAN`; those are not JSON-serializable and would panic `p6_config_hash`. The single-file synthetic repo yields flat token/recall slopes (`== 0.0`) and file-set divergence `0.0`, so `divergence_min: 0.0` + default `0.0` slope bars are what make the deterministic criteria hold → PendingModel under the mock editor.**)

   ```rust
   //! P6 KILL-metric: the longitudinal served-vs-cold instrument is deterministic
   //! and admissible (byte-identical report; gate voids on tamper; PendingModel
   //! under the mock editor).

   use std::collections::BTreeSet;
   use std::process::Command as Cmd;
   use std::time::Duration;

   use codedb_bench::edit_stage::MockEditor;
   use codedb_bench::gate_p6::{
       assert_p6_preregistration_immutable, assert_p6_split_honored, evaluate_p6, p6_config_hash,
       P6GateConfig, P6Thresholds, P6Verdict,
   };
   use codedb_bench::longitudinal::{run_longitudinal, touched_windows, LongitudinalConfig};

   fn repo_touching_one_file(commits: usize) -> tempfile::TempDir {
       let dir = tempfile::TempDir::new().unwrap();
       let repo = dir.path();
       let git = |a: &[&str]| assert!(Cmd::new("git").arg("-C").arg(repo).args(a).status().unwrap().success());
       git(&["init", "-b", "main"]);
       git(&["config", "user.email", "t@e.com"]);
       git(&["config", "user.name", "T"]);
       std::fs::create_dir_all(repo.join("src")).unwrap();
       for i in 0..commits {
           std::fs::write(
               repo.join("src/lib.rs"),
               format!("/// f\npub fn compute() -> u32 {{ {i} }}\n"),
           ).unwrap();
           git(&["add", "."]);
           git(&["commit", "-m", &format!("update compute constant to iteration {i}")]);
       }
       dir
   }

   fn cfg_for(repo: &std::path::Path, hash: Option<String>, allow: Option<BTreeSet<String>>) -> LongitudinalConfig {
       LongitudinalConfig {
           repo: repo.to_path_buf(),
           max_windows: 8,
           min_window_len: 2,
           budget: 4000,
           mem_budget: Some(600),
           seeds: 1,
           test_timeout: Duration::from_secs(30),
           gate_config_hash: hash,
           gate_window_ids: allow,
       }
   }

   #[test]
   fn longitudinal_report_is_byte_identical_across_two_runs() {
       let dir = repo_touching_one_file(4);
       let editor = MockEditor::returning("");
       let out1 = tempfile::TempDir::new().unwrap();
       let out2 = tempfile::TempDir::new().unwrap();
       run_longitudinal(&cfg_for(dir.path(), None, None), &editor, out1.path()).unwrap();
       run_longitudinal(&cfg_for(dir.path(), None, None), &editor, out2.path()).unwrap();
       let a = std::fs::read(out1.path().join("longitudinal_report.json")).unwrap();
       let b = std::fs::read(out2.path().join("longitudinal_report.json")).unwrap();
       assert_eq!(a, b, "longitudinal_report.json must be byte-identical across runs");
   }

   #[test]
   fn gate_voids_on_none_hash_and_split_violations() {
       let dir = repo_touching_one_file(4);
       let windows = touched_windows(dir.path(), 8, 2).unwrap();
       let gate_ids: BTreeSet<String> = windows.iter().map(|w| w.window_id.clone()).collect();
       assert!(!gate_ids.is_empty(), "need at least one window");

       let cfg = P6GateConfig {
           benchmark_repo_sha: "synthetic".into(),
           window_selection_seed: 1,
           token_budget: 4000,
           tokenizer_id: "chars/4".into(),
           editor_model: "mock".into(),
           thresholds: P6Thresholds { min_windows: 1, min_window_len: 2, ..P6Thresholds::default() },
           held_out_window_ids: BTreeSet::from(["held-out-sentinel".into()]),
           gate_window_ids: gate_ids.clone(),
       };
       assert!(assert_p6_split_honored(&cfg).is_ok());

       // A report produced WITHOUT the hash must VOID.
       let editor = MockEditor::returning("");
       let out_none = tempfile::TempDir::new().unwrap();
       let rep_none = run_longitudinal(
           &cfg_for(dir.path(), None, Some(gate_ids.clone())), &editor, out_none.path(),
       ).unwrap();
       assert!(assert_p6_preregistration_immutable(&cfg, &rep_none).is_err());

       // Non-disjoint split must VOID.
       let mut bad = cfg.clone();
       if let Some(w) = gate_ids.iter().next() {
           bad.held_out_window_ids.insert(w.clone());
       }
       assert!(assert_p6_split_honored(&bad).is_err());
   }

   #[test]
   fn admissible_mock_run_is_pending_model_not_pass() {
       let dir = repo_touching_one_file(5);
       let windows = touched_windows(dir.path(), 8, 2).unwrap();
       let gate_ids: BTreeSet<String> = windows.iter().map(|w| w.window_id.clone()).collect();

       // Loosen ONLY divergence (the single-file window has file-set divergence 0);
       // slope bars stay at default 0.0 (flat slopes == 0.0 satisfy them). All
       // FINITE — INFINITY/NAN would panic p6_config_hash.
       let cfg = P6GateConfig {
           benchmark_repo_sha: "synthetic".into(),
           window_selection_seed: 1,
           token_budget: 4000,
           tokenizer_id: "chars/4".into(),
           editor_model: "mock".into(),
           thresholds: P6Thresholds {
               divergence_min: 0.0,
               silent_regression_max: 1.0,
               min_windows: 1,
               min_window_len: 2,
               ..P6Thresholds::default()
           },
           held_out_window_ids: BTreeSet::from(["held-out-sentinel".into()]),
           gate_window_ids: gate_ids.clone(),
       };
       let hash = p6_config_hash(&cfg).to_string();

       let editor = MockEditor::returning("");
       let out = tempfile::TempDir::new().unwrap();
       let rep = run_longitudinal(
           &cfg_for(dir.path(), Some(hash), Some(gate_ids)), &editor, out.path(),
       ).unwrap();

       assert!(assert_p6_split_honored(&cfg).is_ok());
       assert!(assert_p6_preregistration_immutable(&cfg, &rep).is_ok(),
           "hash-stamped, in-set report must be admissible");
       assert!(matches!(evaluate_p6(&cfg, &rep), P6Verdict::PendingModel(_)),
           "a mock run must never yield a false Pass");
   }
   ```

2. **Run — expected FAIL.** `cargo test -p codedb-bench --test served_vs_cold_gate` → FAIL only if an earlier task is incomplete; otherwise this is the green kill-metric.

3. **Implement.** No new production code — the test wires together Tasks 2–9. If `touched_windows` yields fewer windows than `min_windows` on the synthetic repo, raise `repo_touching_one_file(commits)` (more commits ⇒ a longer single-file window). (VERIFIED: `MockEditor::returning("")` exists; `repo_touching_one_file(5)` yields 4 in-scope child commits → one window of 4 positions ≥ `min_window_len 2`.)

4. **Run to PASS.** `cargo test -p codedb-bench --test served_vs_cold_gate` → all three green. Then the full gate: `cargo xtask check` (fmt + clippy `-D warnings` + test + preflight) → green.

5. **Commit.** `test(bench): P6 kill-metric — deterministic byte-identity + admissibility (VOID-on-tamper, PendingModel-on-mock)`

---

### Phase exit criteria

- `cargo xtask check` green (fmt; clippy `--all-targets --all-features -- -D warnings`, which promotes BOTH `missing_docs` and `clippy::too_many_arguments` to errors — every `pub` item/field/variant is documented and every >7-arg fn carries `#[allow(clippy::too_many_arguments)]`; no `.unwrap()` in non-test code; all tests; governance preflight).
- `crates/codedb-bench/tests/served_vs_cold_gate.rs` proves the KILL-metric: byte-identical `longitudinal_report.json` (determinism) + `assert_p6_*` VOID-on-tamper + `evaluate_p6` `PendingModel`-on-mock (admissibility).
- `crates/codedb/tests/cli_longitudinal.rs` proves the CLI end-to-end: `bench longitudinal --gate-config` stamps the hash + writes the report; `gate eval-p6` returns exit 3 (PendingModel).
- v1 `report.rs`/`gate.rs` untouched ⇒ the v1 gate's byte-identity and `config_hash` tests remain green (`cargo test -p codedb-bench --lib gate:: report::`).

### Open VERIFY items (resolved during recon, retained for the implementer)
- `crates/codedb-bench/AGENTS.md` — **CONFIRMED PRESENT** (charter exists; create-first hook does not block). Task 1 keeps a one-line guard only.
- `Indexes.by_name_path` — **CONFIRMED** `HashMap<String, Vec<Hash>>`; the `symbols[id].file → files[file_id].path` chain is verbatim from `run.rs:156-161`. Task 4's inner `Vec<Hash>` loop is correct.
- CLI test harness — **CONFIRMED** `Command::new(env!("CARGO_BIN_EXE_codedb"))` (no `assert_cmd` dep needed); Task 10 uses it directly.
- Real `rework_turns`/`silent_regression` — still model-gated: they need turn-count out of `agentic::run_agentic_edit` (`EditOutcome`) + a parent/post full-suite run; `run_edit_stage` returns only `(passed, timed_out)` today, so under `MockEditor` these stay `0`/`false` and `evaluate_p6` returns `PendingModel` — Task 8.
