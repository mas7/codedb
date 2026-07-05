# P5 — R1 Failure Lessons on the Belief Atom (Implementation Plan)

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Steps use `- [ ]`. Every code step shows ACTUAL code against the REAL built API.

**Goal:** When a task introduces a regression that a test catches (an **R1** repeat-hazard), record a `FailureFact` so a later task at that site is **warned** — served fresh-or-silent, and kept live only **until the hazard is structurally gone**. Model-fumbles (**R2**) are filtered out and never recorded.

## Reconciliation (why this differs from Part II P5) — BINDING

Part II P5 (plan lines 5775–7262) was written against the **pre-P0** codebase: it builds a parallel v3 carrier (`change_fact::Constraint::FailureConstraint`, `FragKind::Failure`, `failures_for`) and states "no `tier` field exists." **Part I §R-1 SUPERSEDES it:** P0 landed the Belief atom, so failure knowledge flows through **`Belief{ kind: BeliefKind::FailureFact }`** in the belief log, served through the plain-data belief carrier — **no** `FailureConstraint`, **no** `FragKind::Failure`, **no** `failures_for`; the v3 change-fact rails are left untouched. (Grep-confirmed: 0 occurrences of those three in the built code — nothing to delete, only *not to add*.) This plan is the R-1 realization and is therefore smaller than Part II P5, reusing the P0/P3/P4 belief infrastructure.

**Freshness (§4a R-5) realized on the real enum.** The spec's `FreshnessSource::AnchorLattice` does not exist; the built enum is `{AnchorHash, TestPass}`. A `FailureFact` is **anchor-presence-driven, not pass/fail-driven** — "a warning that stays live until the hazard is structurally gone." Realized as a **kind special-case in `belief_live_status`**: a `FailureFact` is `Fresh` iff all anchored hazard symbols (and its catching test, if any) are still present in the live index; a body edit does **not** clear it (the site stays historically dangerous), only structural removal does. `Killed` still absorbs.

**Tier.** `FailureFact` carries `Tier::TestVerified` (R-1's "T1") — it cannot be minted without a catching test, so it is T1 by construction.

**Depends on:** P0 (`BeliefKind::FailureFact`, `Belief`, `append_belief`/`load_beliefs`, `BeliefAnchor.test`), P3 (`context_for_task_with_beliefs` fresh-or-silent serve).

**Kill-metric (named, deterministic):** `failure_warns_until_hazard_gone_and_r2_fumbles_are_not_recorded` (Task 3). An R1 outcome mints + serves a `FailureFact` warning at the hazard site; after the hazard symbol is structurally removed it is withheld; R2 fumbles (no catching test / task did not pass) mint nothing.

**Real API this builds on (verified):** `Belief`, `BeliefAnchor{symbols, edge, test}`, `BeliefKind::FailureFact`, `Tier::TestVerified`, `BeliefFreshness{source: FreshnessSource::AnchorHash, stamp, status}`, `BeliefStatus::{Fresh,Stale,Killed}`, `BeliefProvenance{task_id, mode: BeliefMode::AfterN, seen_count}`, `Belief::compute_belief_id`; `belief_log::{append_belief, load_beliefs}`; `belief_context::{belief_live_status, context_for_task_with_beliefs}`; `codedb_query::index::Indexes.symbols`.

**Live agentic-loop feed is DEFERRED** (as it was even in Part II P5): threading the per-round test-flip accumulator out of `run_agentic_edit` and the `codedb` bin's deposit. P5 delivers the pure distiller + deposit + serve + kill-metric; the bench-loop wiring is a mechanical follow-up (call it out, do not block).

---

## File Structure

- Create: `crates/codedb-memory/src/failure.rs` — `TaskOutcome`, `DistilledFailure`, `distill_failure` (R1/R2 filter), `deposit_failure_fact`.
- Modify: `crates/codedb-memory/src/lib.rs` — `pub mod failure;`.
- Modify: `crates/codedb-memory/src/belief_context.rs` — `belief_live_status` FailureFact presence special-case.
- Create: `crates/codedb-memory/tests/failure_replay.rs` — the named kill-metric.

---

### Task 1: Failure distiller + deposit (`failure.rs`)

**Files:** Create `crates/codedb-memory/src/failure.rs`; Modify `lib.rs` (`pub mod failure;`).

- [ ] **Step 1: Write the failing tests**

```rust
#[test]
fn distill_r1_mints_only_when_task_passed_and_a_test_caught_a_regression() {
    use codedb_store::Hash;
    let hazard = Hash::of(b"paginate");
    let test = Hash::of(b"test_paginate");

    // R1: task passed AND a test flipped fail→pass at an edited site → mint.
    let r1 = TaskOutcome { passed: true, tests_recovered: vec![test], edit_sites: vec![hazard] };
    let d = distill_failure(&r1).expect("R1 mints");
    assert_eq!(d.hazard_symbols, vec![hazard]);
    assert_eq!(d.catching_test, test);

    // R2a: passed but NO catching test (a fumble / no regression) → None.
    assert!(distill_failure(&TaskOutcome { passed: true, tests_recovered: vec![], edit_sites: vec![hazard] }).is_none());
    // R2b: a test flipped but the task ultimately did NOT pass → None (still broken).
    assert!(distill_failure(&TaskOutcome { passed: false, tests_recovered: vec![test], edit_sites: vec![hazard] }).is_none());
    // R2c: no edit site → None.
    assert!(distill_failure(&TaskOutcome { passed: true, tests_recovered: vec![test], edit_sites: vec![] }).is_none());
}

#[test]
fn deposit_failure_fact_is_t1_test_anchored_and_content_addressed() {
    use codedb_store::{Hash, ObjectStore};
    let tmp = tempfile::tempdir().expect("tmp");
    let os = ObjectStore::open(tmp.path()).expect("open");
    let hazard = Hash::of(b"paginate");
    let test = Hash::of(b"test_paginate");

    let b = deposit_failure_fact(&os, tmp.path(), "off-by-one recurs here; re-check the boundary", &[hazard], Some(test)).expect("deposit");
    assert_eq!(b.kind, crate::belief::BeliefKind::FailureFact);
    assert_eq!(b.tier, crate::belief::Tier::TestVerified);   // T1 by construction
    assert_eq!(b.anchor.symbols, vec![hazard]);
    assert_eq!(b.anchor.test, Some(test));

    let loaded = crate::belief_log::load_beliefs(&os, tmp.path()).expect("load");
    assert!(loaded.iter().any(|x| x.belief_id == b.belief_id));
    // Content-addressed: repeat deposit dedups.
    let b2 = deposit_failure_fact(&os, tmp.path(), "off-by-one recurs here; re-check the boundary", &[hazard], Some(test)).expect("again");
    assert_eq!(b.belief_id, b2.belief_id);
}
```

- [ ] **Step 2: Run — expect FAIL** (`cannot find function distill_failure`)

Run: `cargo test -p codedb-memory --lib failure::`

- [ ] **Step 3: Implement `failure.rs`**

```rust
//! P5 — R1 failure lessons on the single Belief atom.
//!
//! When a task regresses a test and then recovers (an R1 repeat-hazard), we
//! record a [`BeliefKind::FailureFact`] anchored to the edited site(s) and the
//! catching test, tier [`Tier::TestVerified`] (T1 by construction — a failure
//! fact cannot be minted without a catching test). It is served as a WARNING,
//! fresh-or-silent, and kept live until the hazard is structurally gone
//! (presence-driven freshness — see `belief_context::belief_live_status`).
//! Model-fumbles (R2: no catching test, or the task did not pass) mint nothing.

use std::path::Path;

use codedb_store::{Hash, ObjectStore};

use crate::belief::{
    Belief, BeliefAnchor, BeliefFreshness, BeliefKind, BeliefMode, BeliefProvenance, BeliefStatus,
    FreshnessSource, Tier,
};
use crate::belief_log::append_belief;
use crate::store_log::MemoryError;

/// The observable outcome of one edit task, as seen by the verify step.
#[derive(Clone, Debug)]
pub struct TaskOutcome {
    /// The task ultimately passed (green at the end).
    pub passed: bool,
    /// Tests that flipped fail→pass during the task (regressions the suite caught).
    pub tests_recovered: Vec<Hash>,
    /// Symbols the task edited (candidate hazard sites).
    pub edit_sites: Vec<Hash>,
}

/// The structural decision to record a failure lesson (claim authored separately).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DistilledFailure {
    /// The hazard site(s) the lesson is anchored to.
    pub hazard_symbols: Vec<Hash>,
    /// The test that caught the regression (the T1 witness).
    pub catching_test: Hash,
}

/// R1/R2 filter: mint a failure lesson ONLY for a real caught-and-recovered
/// regression. Returns `None` for R2 fumbles (task did not pass, no catching
/// test, or no edit site).
#[must_use]
pub fn distill_failure(outcome: &TaskOutcome) -> Option<DistilledFailure> {
    if outcome.passed && !outcome.edit_sites.is_empty() {
        if let Some(&catching_test) = outcome.tests_recovered.first() {
            return Some(DistilledFailure {
                hazard_symbols: outcome.edit_sites.clone(),
                catching_test,
            });
        }
    }
    None
}

/// Deposit a FailureFact lesson as a content-addressed [`Belief`].
///
/// Tier is [`Tier::TestVerified`] (T1). Freshness is presence-driven
/// ([`FreshnessSource::AnchorHash`] with the FailureFact special-case in
/// `belief_live_status`) — the warning stays live until the hazard is gone.
///
/// # Errors
/// Returns [`MemoryError`] if the belief log cannot be written.
pub fn deposit_failure_fact(
    store: &ObjectStore,
    store_root: &Path,
    claim: &str,
    hazard_symbols: &[Hash],
    catching_test: Option<Hash>,
) -> Result<Belief, MemoryError> {
    let anchor = BeliefAnchor {
        symbols: hazard_symbols.to_vec(),
        edge: None,
        test: catching_test,
    };
    let belief = Belief {
        belief_id: Belief::compute_belief_id(&BeliefKind::FailureFact, claim, &anchor),
        kind: BeliefKind::FailureFact,
        claim: claim.to_owned(),
        anchor,
        tier: Tier::TestVerified,
        freshness: BeliefFreshness {
            source: FreshnessSource::AnchorHash,
            stamp: Hash::of(claim.as_bytes()),
            status: BeliefStatus::Fresh,
        },
        provenance: BeliefProvenance {
            task_id: String::new(),
            mode: BeliefMode::AfterN,
            seen_count: 1,
        },
    };
    append_belief(store, store_root, &belief)?;
    Ok(belief)
}
```

- [ ] **Step 4: Register** — add `pub mod failure;` to `lib.rs` (alphabetical, after `pub mod diff;` / before `pub mod edges;` — match the existing order).

- [ ] **Step 5: Run — expect PASS.** Commit:

```bash
git add crates/codedb-memory/src/failure.rs crates/codedb-memory/src/lib.rs
git commit -m "feat(memory): P5 failure distiller + deposit_failure_fact on the Belief atom"
```

---

### Task 2: warn-until-hazard-gone freshness (`belief_context.rs`)

**Files:** Modify `crates/codedb-memory/src/belief_context.rs`.

- [ ] **Step 1: Write failing tests** (in `belief_context.rs` tests, reuse `build_ix()`):

```rust
#[test]
fn failure_fact_fresh_while_hazard_present_regardless_of_body_edit() {
    let (_tmp, ix) = build_ix();
    let record_sym = *ix.by_name.get("record").and_then(|v| v.first()).expect("record");
    // A FailureFact with a STALE content stamp (as if the body changed) stays Fresh:
    // warn-until-hazard-gone is presence-driven, not content-driven.
    let b = Belief {
        belief_id: Belief::compute_belief_id(
            &BeliefKind::FailureFact, "hazard",
            &BeliefAnchor { symbols: vec![record_sym], edge: None, test: None }),
        kind: BeliefKind::FailureFact,
        claim: "hazard".into(),
        anchor: BeliefAnchor { symbols: vec![record_sym], edge: None, test: None },
        tier: Tier::TestVerified,
        freshness: BeliefFreshness { source: FreshnessSource::AnchorHash, stamp: Hash::of(b"stale-body"), status: BeliefStatus::Fresh },
        provenance: BeliefProvenance { task_id: String::new(), mode: BeliefMode::AfterN, seen_count: 1 },
    };
    assert_eq!(belief_live_status(&b, &ix), BeliefStatus::Fresh);
}

#[test]
fn failure_fact_stale_when_hazard_symbol_gone() {
    let (_tmp, ix) = build_ix();
    let b = Belief {
        belief_id: Belief::compute_belief_id(
            &BeliefKind::FailureFact, "hazard",
            &BeliefAnchor { symbols: vec![Hash::of(b"gone")], edge: None, test: None }),
        kind: BeliefKind::FailureFact,
        claim: "hazard".into(),
        anchor: BeliefAnchor { symbols: vec![Hash::of(b"gone")], edge: None, test: None },
        tier: Tier::TestVerified,
        freshness: BeliefFreshness { source: FreshnessSource::AnchorHash, stamp: Hash::of(b"s"), status: BeliefStatus::Fresh },
        provenance: BeliefProvenance { task_id: String::new(), mode: BeliefMode::AfterN, seen_count: 1 },
    };
    assert_eq!(belief_live_status(&b, &ix), BeliefStatus::Stale, "hazard gone → withheld");
}
```

- [ ] **Step 2: Run — expect FAIL** (the second test passes already via the content path, but the first FAILS: a mismatched stamp currently → Stale).

- [ ] **Step 3: Implement** — in `belief_live_status`, before the `match belief.freshness.source`, add the FailureFact special-case:

```rust
    // FailureFact: warn-until-hazard-gone (§4a R-5). Presence-driven, NOT
    // content/pass-fail: the pitfall stays live while the hazard site (and its
    // catching test, if any) exist; a body edit does not clear it, only
    // structural removal does.
    if belief.kind == BeliefKind::FailureFact {
        let hazard_present = !belief.anchor.symbols.is_empty()
            && belief
                .anchor
                .symbols
                .iter()
                .all(|h| ix.symbols.contains_key(h));
        let test_present = belief
            .anchor
            .test
            .map_or(true, |t| ix.symbols.contains_key(&t));
        return if hazard_present && test_present {
            BeliefStatus::Fresh
        } else {
            BeliefStatus::Stale
        };
    }
```

(`BeliefKind` is already imported in this file — see the `use crate::belief::{... BeliefKind ...}` line.)

- [ ] **Step 4: Run — expect PASS** (`cargo test -p codedb-memory`). Commit:

```bash
git add crates/codedb-memory/src/belief_context.rs
git commit -m "feat(memory): P5 warn-until-hazard-gone freshness for FailureFact (presence-driven)"
```

---

### Task 3: Named kill-metric (`tests/failure_replay.rs`)

**Files:** Create `crates/codedb-memory/tests/failure_replay.rs`.

- [ ] **Step 1: Write the kill-metric** — R1 mints + serves a warning; hazard removal withholds it; R2 mints nothing. Build two snapshots (with/without the hazard symbol) via the extract fixture pattern from `intent_locate.rs`; deposit at v1; serve `context_for_task_with_beliefs` with `explicit_symbols = [hazard name]`; assert the FailureFact belief is present in `packet.beliefs` warm and absent after the hazard is gone; assert `distill_failure` returns `None` for the R2 fumble. Use the REAL API (`TaskOutcome`, `distill_failure`, `deposit_failure_fact`, `context_for_task_with_beliefs`). Confirm field/lookup names against the built code as you write.

- [ ] **Step 2: Run the kill-metric** — `cargo test -p codedb-memory --test failure_replay`. Expect PASS.

- [ ] **Step 3: Full gate** — `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test --all`. All green.

- [ ] **Step 4: Commit**

```bash
git add crates/codedb-memory/tests/failure_replay.rs
git commit -m "test(memory): P5 kill-metric — failure warns until hazard gone; R2 fumbles unrecorded"
```

---

## Self-Review

- **R-1 compliance:** everything is `Belief{kind: FailureFact}` on the belief log + served through the existing carrier; no `FailureConstraint`/`FragKind::Failure`/`failures_for`; v3 rails untouched.
- **Fork 3 (warn-until-hazard-gone):** presence-driven freshness special-case; body edit does not clear, structural removal does.
- **Fork/tier:** `Tier::TestVerified` (T1) by construction; a FailureFact needs a catching test.
- **R1/R2 filter:** `distill_failure` mints only on passed + caught regression + edited site; fumbles → `None`.
- **Determinism:** content-addressed belief_id; presence checks over `ix.symbols`; no hash-order dependence.
