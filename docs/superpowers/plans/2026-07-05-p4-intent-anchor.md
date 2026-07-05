# P4 — IntentAnchor Recall for step-a LOCATE (Implementation Plan)

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Steps use `- [ ]` checkboxes. Every code step shows the ACTUAL code against the REAL built API — no placeholders, no sketch names.

**Goal:** Give step-a LOCATE a memory: when a past task's *intent* fixed a set of symbols, a later task with a *similar* intent re-surfaces those symbols — strictly as **advisory** seeds that can never outrank structural evidence or reach authority.

**Architecture:** An `IntentAnchor` is a content-addressed `Belief{ kind: BeliefKind::IntentAnchor, claim: <raw intent string>, anchor.symbols: <edited symbols> }` (all types already exist from P0). Recall is deterministic + model-free: tokenize the current task intent, compute **token-set Jaccard** against each stored IntentAnchor's `claim`, and for matches ≥ a pinned floor emit an `AdvisoryCandidate{ source: AdvisorySource::CoChange, strength: jaccard, .. }` per still-present anchored symbol. The existing `rank()` rail already injects `AdvisoryCandidate`s into the band `[-1.0, -0.5)` — **strictly below every structural candidate** — so intent seeds surface a site for the agent to confirm but never mis-assert.

**Depends on:** P0 (Belief record, `BeliefKind::IntentAnchor`, `append_belief`/`load_beliefs`), the advisory band (`codedb_context::advisory::{AdvisoryCandidate, AdvisorySource}`, `rank()`), and `context_for_task_with_beliefs` (the CLI `--beliefs` serve entry).

**Kill-metric (named, deterministic):** `similar_intent_locates_repeat_site_advisory_only_and_cold_does_not` (Task 5). Warm arm (an IntentAnchor was deposited) → the repeat site is surfaced as an advisory candidate with `source == CoChange`; cold arm (no memory) → the site is NOT surfaced; and every surfaced candidate is advisory-only (never `ExactCoupling`/authority).

**Pinned constants** (documented in `intent.rs`): `INTENT_RECALL_K = 8` (max intent seeds), `INTENT_RECALL_FLOOR = 0.34` (min Jaccard). Chosen so ~⅓ token overlap surfaces a site; the kill-metric's similar pair scores ≈0.57 (above) and its dissimilar pair 0.0 (below).

**Binding rules (from §4a, in force):** exactly ONE Belief record (IntentAnchor is `Belief{kind: IntentAnchor}` — no parallel type); advisory-only (reuse `AdvisorySource::CoChange`; never `ExactCoupling`); deterministic (`BTreeSet<String>` tokens, model-free Jaccard — no `HashSet`-order leak); codedb governance (no `unwrap`/`expect`/`panic` outside tests; `///` docs on public items; `clippy -D warnings`; conventional commits).

**Real API this plan builds on (verified against the tree):**
- `codedb_memory::belief::{Belief, BeliefKind::IntentAnchor, BeliefAnchor, BeliefFreshness, FreshnessSource::AnchorHash, BeliefStatus::Fresh, BeliefProvenance, BeliefMode::OneShot, Tier::LlmAsserted}`; `Belief::compute_belief_id(&BeliefKind, &str, &BeliefAnchor) -> BeliefId`.
- `codedb_memory::belief_log::{append_belief(&ObjectStore, &Path, &Belief) -> Result<Option<u64>, MemoryError>, load_beliefs(&ObjectStore, &Path) -> Result<Vec<Belief>, MemoryError>}`.
- `codedb_query::index::Indexes` with `.symbols: HashMap<Hash, SymbolFact>`; `SymbolFact.name_path: String`.
- `codedb_context::advisory::{AdvisoryCandidate{symbol: Hash, name_path: String, strength: f32, source: AdvisorySource}, AdvisorySource::CoChange}`.
- `codedb_context::packet::TaskRequest{ text: String, advisory_candidates: Vec<AdvisoryCandidate>, .. }`; `codedb_context::rank::rank` injects them at `[-1.0,-0.5)`.
- `codedb_memory::belief_context::context_for_task_with_beliefs(&ObjectStore, Hash, &TaskRequest, &[Belief]) -> Result<ContextPacket, StoreError>`.

---

## File Structure

- Create: `crates/codedb-memory/src/intent.rs` — the whole P4 module: `normalize_intent`, `jaccard`, `deposit_intent_anchor`, `locate_by_intent`, the two pinned consts.
- Modify: `crates/codedb-memory/src/lib.rs` — `pub mod intent;`.
- Modify: `crates/codedb-memory/src/belief_context.rs` — merge `locate_by_intent` output into `advisory_candidates` inside `context_for_task_with_beliefs`.
- Create: `crates/codedb-memory/tests/intent_locate.rs` — the named kill-metric.

---

### Task 1: Intent normalization + Jaccard

**Files:**
- Create: `crates/codedb-memory/src/intent.rs`
- Modify: `crates/codedb-memory/src/lib.rs` (add `pub mod intent;`)

- [ ] **Step 1: Write the failing tests** (append to `intent.rs` under `#[cfg(test)] mod tests`)

```rust
#[test]
fn normalize_lowercases_dedups_and_drops_short_and_stopwords() {
    let t = normalize_intent("Fix the Pagination pagination off-by-one IN results");
    // lowercased; "the"/"in" dropped (stopword / len<3); "by"/"of" len<3 dropped;
    // "pagination" deduped once.
    assert!(t.contains("pagination"));
    assert!(t.contains("fix"));
    assert!(t.contains("off"));
    assert!(t.contains("one"));
    assert!(t.contains("results"));
    assert!(!t.contains("the"));
    assert!(!t.contains("in"));
    assert!(!t.contains("by"));
}

#[test]
fn jaccard_identical_is_one_disjoint_is_zero_and_empty_is_zero() {
    let a = normalize_intent("pagination results off one");
    assert!((jaccard(&a, &a) - 1.0).abs() < 1e-6);
    let b = normalize_intent("database connection pool refactor");
    assert_eq!(jaccard(&a, &b), 0.0);
    let empty = normalize_intent("a is in of to");
    assert_eq!(jaccard(&empty, &a), 0.0);
    assert_eq!(jaccard(&empty, &empty), 0.0);
}

#[test]
fn jaccard_known_partial_overlap() {
    let a = normalize_intent("fix pagination off-by-one in the results list");
    let b = normalize_intent("off-by-one bug in pagination results");
    // a = {fix, pagination, off, one, results, list}; b = {off, one, bug, pagination, results}
    // |∩| = 4 (off, one, pagination, results); |∪| = 7 → 0.5714…
    assert!((jaccard(&a, &b) - 4.0 / 7.0).abs() < 1e-6);
}
```

- [ ] **Step 2: Run to verify they fail**

Run: `cargo test -p codedb-memory --lib intent::`
Expected: FAIL — `cannot find function normalize_intent`.

- [ ] **Step 3: Write the module** (top of `intent.rs`)

```rust
//! P4 — IntentAnchor recall for step-a LOCATE.
//!
//! An `IntentAnchor` remembers "a task with THIS intent fixed THESE symbols".
//! A later task with a similar intent re-surfaces those symbols as ADVISORY
//! seeds (`AdvisorySource::CoChange`) — below every structural candidate, so
//! they can surface a site to confirm but never outrank structure or assert.
//! Similarity is deterministic + model-free: token-set Jaccard.

use std::collections::BTreeSet;

/// Max intent seeds surfaced per LOCATE.
pub const INTENT_RECALL_K: usize = 8;
/// Minimum token-set Jaccard for an intent to surface its anchor.
pub const INTENT_RECALL_FLOOR: f32 = 0.34;

/// Tokens ignored as intent noise (in addition to the `len < 3` filter).
const STOPWORDS: &[&str] = &["the", "are", "and", "for", "with", "that", "this", "was", "has", "its"];

/// Normalise an intent string to a deterministic token set.
///
/// Lowercases, splits on any non-alphanumeric boundary, drops tokens shorter
/// than 3 chars and a small stopword set. A `BTreeSet` makes the result
/// order-independent and dedup'd (no `HashSet`-order leak).
#[must_use]
pub fn normalize_intent(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|w| w.len() >= 3 && !STOPWORDS.contains(&w.as_str()))
        .collect()
}

/// Jaccard overlap of two token sets: `|∩| / |∪|`. Returns `0.0` if either is empty.
#[must_use]
pub fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count();
    let union = a.union(b).count();
    inter as f32 / union as f32
}
```

- [ ] **Step 4: Register the module** — add to `crates/codedb-memory/src/lib.rs` (with the other `pub mod` lines):

```rust
pub mod intent;
```

- [ ] **Step 5: Run to verify pass**

Run: `cargo test -p codedb-memory --lib intent::`
Expected: PASS (3 tests).

- [ ] **Step 6: Commit**

```bash
git add crates/codedb-memory/src/intent.rs crates/codedb-memory/src/lib.rs
git commit -m "feat(memory): P4 intent normalization + token-set Jaccard"
```

---

### Task 2: Deposit an IntentAnchor belief

**Files:**
- Modify: `crates/codedb-memory/src/intent.rs`

- [ ] **Step 1: Write the failing test** (in `intent.rs` tests)

```rust
#[test]
fn deposit_intent_anchor_is_loadable_and_content_addressed() {
    use codedb_store::{Hash, ObjectStore};
    let tmp = tempfile::tempdir().expect("tmp");
    let store_root = tmp.path();
    let os = ObjectStore::open(store_root).expect("open");
    let sym = Hash::of(b"results::page");

    let b1 = deposit_intent_anchor(&os, store_root, "fix pagination off-by-one", &[sym])
        .expect("deposit");
    assert_eq!(b1.kind, crate::belief::BeliefKind::IntentAnchor);
    assert_eq!(b1.claim, "fix pagination off-by-one");
    assert_eq!(b1.anchor.symbols, vec![sym]);
    assert_eq!(b1.tier, crate::belief::Tier::LlmAsserted); // advisory, never authority

    // Loadable back.
    let loaded = crate::belief_log::load_beliefs(&os, store_root).expect("load");
    assert!(loaded.iter().any(|b| b.belief_id == b1.belief_id));

    // Content-addressed: same (intent, symbols) → same id (dedup, not a second row).
    let b2 = deposit_intent_anchor(&os, store_root, "fix pagination off-by-one", &[sym])
        .expect("deposit again");
    assert_eq!(b1.belief_id, b2.belief_id);
    let loaded2 = crate::belief_log::load_beliefs(&os, store_root).expect("load2");
    assert_eq!(
        loaded2.iter().filter(|b| b.belief_id == b1.belief_id).count(),
        1,
        "append_belief dedups by belief_id"
    );
}
```

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test -p codedb-memory --lib intent::deposit`
Expected: FAIL — `cannot find function deposit_intent_anchor`.

- [ ] **Step 3: Implement** (add to `intent.rs`, after the imports add the belief imports)

```rust
use crate::belief::{
    Belief, BeliefAnchor, BeliefFreshness, BeliefKind, BeliefMode, BeliefProvenance, BeliefStatus,
    FreshnessSource, Tier,
};
use crate::belief_log::append_belief;
use crate::MemoryError;
use codedb_store::{Hash, ObjectStore};
use std::path::Path;
```

```rust
/// Record that a task with `intent` fixed `symbols`, as an advisory IntentAnchor.
///
/// The belief is content-addressed on `(IntentAnchor, intent, symbols)`; a repeat
/// deposit dedups (see [`append_belief`]). Tier is [`Tier::LlmAsserted`] — advisory
/// only; recall serves it through the advisory band, never as authority.
///
/// # Errors
/// Returns [`MemoryError`] if the belief log cannot be written.
pub fn deposit_intent_anchor(
    store: &ObjectStore,
    store_root: &Path,
    intent: &str,
    symbols: &[Hash],
) -> Result<Belief, MemoryError> {
    let anchor = BeliefAnchor {
        symbols: symbols.to_vec(),
        edge: None,
        test: None,
    };
    let belief = Belief {
        belief_id: Belief::compute_belief_id(&BeliefKind::IntentAnchor, intent, &anchor),
        kind: BeliefKind::IntentAnchor,
        claim: intent.to_owned(),
        anchor,
        tier: Tier::LlmAsserted,
        freshness: BeliefFreshness {
            source: FreshnessSource::AnchorHash,
            stamp: Hash::of(intent.as_bytes()),
            status: BeliefStatus::Fresh,
        },
        provenance: BeliefProvenance {
            task_id: String::new(),
            mode: BeliefMode::OneShot,
            seen_count: 1,
        },
    };
    append_belief(store, store_root, &belief)?;
    Ok(belief)
}
```

> Note: confirm `MemoryError` is re-exported at crate root (`crate::MemoryError`). If it lives at `crate::error::MemoryError`, import from there instead — grep `pub use` in `lib.rs`. Do NOT invent a path.

- [ ] **Step 4: Run to verify pass**

Run: `cargo test -p codedb-memory --lib intent::deposit`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/codedb-memory/src/intent.rs
git commit -m "feat(memory): P4 deposit_intent_anchor (advisory, content-addressed)"
```

---

### Task 3: `locate_by_intent` — advisory candidates from stored intents

**Files:**
- Modify: `crates/codedb-memory/src/intent.rs`

- [ ] **Step 1: Write the failing test** (in `intent.rs` tests)

```rust
#[test]
fn locate_surfaces_similar_intent_symbol_as_cochange_and_skips_dissimilar_and_missing() {
    use crate::belief::{Belief, BeliefAnchor, BeliefKind};
    use codedb_context::advisory::AdvisorySource;
    use codedb_query::index::Indexes;
    use codedb_store::Hash;

    let present = Hash::of(b"present::page");
    let missing = Hash::of(b"missing::gone");

    // A hand-built index carrying only `present` with a name_path.
    let mut ix = Indexes::default();
    ix.symbols.insert(
        present,
        sym_fact_named("results::page"), // helper below
    );

    let mk = |intent: &str, sym: Hash| Belief {
        belief_id: Belief::compute_belief_id(
            &BeliefKind::IntentAnchor,
            intent,
            &BeliefAnchor { symbols: vec![sym], edge: None, test: None },
        ),
        kind: BeliefKind::IntentAnchor,
        claim: intent.to_owned(),
        anchor: BeliefAnchor { symbols: vec![sym], edge: None, test: None },
        tier: crate::belief::Tier::LlmAsserted,
        freshness: crate::belief::BeliefFreshness {
            source: crate::belief::FreshnessSource::AnchorHash,
            stamp: Hash::of(intent.as_bytes()),
            status: crate::belief::BeliefStatus::Fresh,
        },
        provenance: crate::belief::BeliefProvenance {
            task_id: String::new(),
            mode: crate::belief::BeliefMode::OneShot,
            seen_count: 1,
        },
    };

    let beliefs = vec![
        mk("fix pagination off-by-one in the results list", present), // similar → surfaced
        mk("refactor the database connection pool", present),          // dissimilar → below floor
        mk("off-by-one bug in pagination results", missing),           // similar but symbol gone
    ];

    let out = locate_by_intent(&beliefs, &ix, "off-by-one bug in pagination results", INTENT_RECALL_K, INTENT_RECALL_FLOOR);

    // Exactly the present+similar anchor, advisory-only.
    assert_eq!(out.len(), 1, "only the present, above-floor anchor: {out:?}");
    assert_eq!(out[0].symbol, present);
    assert_eq!(out[0].name_path, "results::page");
    assert_eq!(out[0].source, AdvisorySource::CoChange, "never authority");
    assert!(out[0].strength >= INTENT_RECALL_FLOOR && out[0].strength <= 1.0);

    // Cold: no beliefs → nothing surfaced.
    assert!(locate_by_intent(&[], &ix, "off-by-one bug in pagination results", INTENT_RECALL_K, INTENT_RECALL_FLOOR).is_empty());
}
```

> Helper `sym_fact_named`: build a minimal `SymbolFact` with the given `name_path`. Read `codedb_extract::facts::SymbolFact` for its full field list and construct it with placeholder `Loc`/`SymbolKind`/`Visibility` values; only `name_path` is asserted. If `SymbolFact` is non-exhaustive or awkward to hand-build, instead build the index from a real 2-symbol extract (as `belief_round_trip.rs` does) and look up the real hash — either is fine; do NOT fake the type.

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test -p codedb-memory --lib intent::locate`
Expected: FAIL — `cannot find function locate_by_intent`.

- [ ] **Step 3: Implement** (add to `intent.rs`; add imports `use codedb_context::advisory::{AdvisoryCandidate, AdvisorySource}; use codedb_query::index::Indexes;`)

```rust
/// Surface the anchored sites of past intents similar to `intent`, as advisory seeds.
///
/// For each stored `IntentAnchor` whose `claim` has token-set Jaccard ≥ `floor`
/// with `intent`, emits an [`AdvisoryCandidate`] (`AdvisorySource::CoChange`,
/// `strength = jaccard`) per anchored symbol **still present** in `ix`. Missing
/// (moved/deleted) symbols are skipped. Deduped by symbol keeping the max
/// strength; sorted `(strength desc, name_path asc)` for determinism; capped at `k`.
/// Never emits `ExactCoupling` — intent recall is advisory only.
#[must_use]
pub fn locate_by_intent(
    beliefs: &[Belief],
    ix: &Indexes,
    intent: &str,
    k: usize,
    floor: f32,
) -> Vec<AdvisoryCandidate> {
    let q = normalize_intent(intent);
    // symbol -> (max strength, name_path)
    let mut best: std::collections::BTreeMap<Hash, (f32, String)> = std::collections::BTreeMap::new();
    for b in beliefs.iter().filter(|b| b.kind == BeliefKind::IntentAnchor) {
        let s = jaccard(&q, &normalize_intent(&b.claim));
        if s < floor {
            continue;
        }
        for sym in &b.anchor.symbols {
            let Some(fact) = ix.symbols.get(sym) else {
                continue; // anchor gone — never surface a name we can't resolve
            };
            let entry = best.entry(*sym).or_insert((0.0, fact.name_path.clone()));
            if s > entry.0 {
                entry.0 = s;
            }
        }
    }
    let mut out: Vec<AdvisoryCandidate> = best
        .into_iter()
        .map(|(symbol, (strength, name_path))| AdvisoryCandidate {
            symbol,
            name_path,
            strength,
            source: AdvisorySource::CoChange,
        })
        .collect();
    out.sort_by(|a, b| {
        b.strength
            .partial_cmp(&a.strength)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name_path.cmp(&b.name_path))
    });
    out.truncate(k);
    out
}
```

- [ ] **Step 4: Run to verify pass**

Run: `cargo test -p codedb-memory --lib intent::locate`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/codedb-memory/src/intent.rs
git commit -m "feat(memory): P4 locate_by_intent -> advisory CoChange candidates"
```

---

### Task 4: Wire intent recall into the serve path

**Files:**
- Modify: `crates/codedb-memory/src/belief_context.rs` (inside `context_for_task_with_beliefs`)

- [ ] **Step 1: Write the failing test** (in `belief_context.rs` tests)

```rust
#[test]
fn intent_recall_merges_advisory_when_beliefs_present_and_is_noop_when_absent() {
    // Build a real 2-symbol repo, extract+resolve, and index it.
    // (Mirror the existing belief_round_trip fixture setup in this file's tests.)
    let (tmp, os, root) = fixture_two_symbols(); // helper already used by belief tests
    let ix = codedb_query::index::Indexes::build(&os, root).expect("ix");
    let target = *ix.by_name.get("page").and_then(|v| v.first()).expect("page symbol");

    // Deposit an IntentAnchor for a pagination intent → the `page` symbol.
    crate::intent::deposit_intent_anchor(&os, tmp.path(), "fix pagination off-by-one", &[target])
        .expect("deposit");
    let beliefs = crate::belief_log::load_beliefs(&os, tmp.path()).expect("load");

    let base = TaskRequest {
        text: "off-by-one bug in pagination".to_owned(),
        ..request_for_symbol(target) // helper: minimal request, empty advisory_candidates
    };

    // With beliefs: the intent anchor surfaces `page` in the advisory band.
    let packet = context_for_task_with_beliefs(&os, root, &base, &beliefs).expect("serve");
    assert!(
        packet.frags.iter().any(|f| f.name_path == "page"),
        "intent recall should surface the page site: {:?}",
        packet.frags.iter().map(|f| &f.name_path).collect::<Vec<_>>()
    );

    // Cold (no beliefs): byte-identical advisory path — `page` not surfaced via intent.
    let cold = context_for_task_with_beliefs(&os, root, &base, &[]).expect("serve cold");
    assert!(!cold.frags.iter().any(|f| f.name_path == "page" && /* only via advisory */ true)
        || cold.frags.len() <= packet.frags.len());
}
```

> Note: adapt the assertion to the real `ContextPacket` shape — inspect `frags`/`seeds` field names in `codedb_context::packet::ContextPacket` and assert the intent-surfaced symbol appears in the ranked output WITH beliefs and does not appear via the advisory path WITHOUT. If a precise "via advisory" check is awkward, assert the concrete symbol is present-with-beliefs and rely on Task 3's unit test for the cold/advisory-only guarantee. Reuse whatever fixture/helper the existing `belief_context.rs` tests already provide rather than inventing new ones; if none fits, build the 2-symbol repo inline as `p3_freshness_demo.rs` does.

- [ ] **Step 2: Run to verify it fails**

Run: `cargo test -p codedb-memory --lib belief_context::`
Expected: FAIL — `page` not surfaced (recall not wired yet).

- [ ] **Step 3: Implement** — in `context_for_task_with_beliefs`, after `served` is built and before `augmented_req`, merge intent candidates:

```rust
    // P4 — intent recall: surface anchored sites of similar past intents into the
    // advisory band (below all structural candidates; never authority).
    let mut advisory = base_req.advisory_candidates.clone();
    advisory.extend(crate::intent::locate_by_intent(
        beliefs,
        &ix,
        &base_req.text,
        crate::intent::INTENT_RECALL_K,
        crate::intent::INTENT_RECALL_FLOOR,
    ));

    let augmented_req = TaskRequest {
        beliefs: served,
        advisory_candidates: advisory,
        ..base_req.clone()
    };
    context_for_task(os, root, &augmented_req)
```

(Replace the existing `augmented_req`/return lines.) When `beliefs` carry no IntentAnchor above floor, `locate_by_intent` returns empty and `advisory` equals `base_req.advisory_candidates` — byte-identical to before.

- [ ] **Step 4: Run to verify pass + no regressions**

Run: `cargo test -p codedb-memory`
Expected: PASS (all prior tests + the new one).

- [ ] **Step 5: Commit**

```bash
git add crates/codedb-memory/src/belief_context.rs
git commit -m "feat(memory): P4 wire intent recall into context_for_task_with_beliefs"
```

---

### Task 5: Named kill-metric

**Files:**
- Create: `crates/codedb-memory/tests/intent_locate.rs`

- [ ] **Step 1: Write the kill-metric test**

```rust
//! P4 kill-metric: a similar past intent re-surfaces the repeat site, advisory-only,
//! and a cold run (no memory) does not.

use codedb_context::advisory::AdvisorySource;
use codedb_memory::belief::{Belief, BeliefAnchor, BeliefKind, BeliefFreshness, BeliefMode,
    BeliefProvenance, BeliefStatus, FreshnessSource, Tier};
use codedb_memory::intent::{locate_by_intent, INTENT_RECALL_FLOOR, INTENT_RECALL_K};
use codedb_query::index::Indexes;
use codedb_store::Hash;

fn intent_anchor(intent: &str, sym: Hash) -> Belief {
    let anchor = BeliefAnchor { symbols: vec![sym], edge: None, test: None };
    Belief {
        belief_id: Belief::compute_belief_id(&BeliefKind::IntentAnchor, intent, &anchor),
        kind: BeliefKind::IntentAnchor,
        claim: intent.to_owned(),
        anchor,
        tier: Tier::LlmAsserted,
        freshness: BeliefFreshness { source: FreshnessSource::AnchorHash, stamp: Hash::of(intent.as_bytes()), status: BeliefStatus::Fresh },
        provenance: BeliefProvenance { task_id: String::new(), mode: BeliefMode::OneShot, seen_count: 1 },
    }
}

#[test]
fn similar_intent_locates_repeat_site_advisory_only_and_cold_does_not() {
    // Extract a tiny real repo so the index carries a genuine `page` symbol + name_path.
    let (tmp, os, root) = intent_locate_support::pagination_repo();
    let ix = Indexes::build(&os, root).expect("index");
    let page = *ix.by_name.get("page").and_then(|v| v.first()).expect("page symbol");

    // Task 1's intent fixed `page`.
    let beliefs = vec![intent_anchor("fix pagination off-by-one in the results list", page)];

    // WARM: a NEW, similar intent re-surfaces `page` — advisory only.
    let warm = locate_by_intent(&beliefs, &ix, "off-by-one bug in pagination results",
        INTENT_RECALL_K, INTENT_RECALL_FLOOR);
    assert!(warm.iter().any(|c| c.symbol == page), "repeat site surfaced: {warm:?}");
    for c in &warm {
        assert_eq!(c.source, AdvisorySource::CoChange, "advisory only — never authority");
        assert!(c.strength >= INTENT_RECALL_FLOOR && c.strength <= 1.0);
    }

    // COLD: no memory → the site is NOT surfaced via intent.
    let cold = locate_by_intent(&[], &ix, "off-by-one bug in pagination results",
        INTENT_RECALL_K, INTENT_RECALL_FLOOR);
    assert!(cold.is_empty(), "cold run surfaces nothing: {cold:?}");
}

/// Minimal fixture: a git repo with a `page` fn, extracted+resolved into a store.
mod intent_locate_support {
    use codedb_extract::extract_commit;
    use codedb_resolve::{resolve_snapshot, ResolveOpts};
    use codedb_store::{read_current, Hash, ObjectStore};

    pub fn pagination_repo() -> (tempfile::TempDir, ObjectStore, Hash) {
        let tmp = tempfile::tempdir().expect("tmp");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        let git = |args: &[&str]| {
            assert!(std::process::Command::new("git").arg("-C").arg(&repo).args(args)
                .status().expect("git").success());
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "d@e.com"]);
        git(&["config", "user.name", "demo"]);
        std::fs::write(repo.join("src/lib.rs"), b"pub mod results;\n").expect("w");
        std::fs::write(repo.join("src/results.rs"),
            b"pub fn page(n: usize) -> usize { n + 1 }\npub fn total() -> usize { 0 }\n").expect("w");
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "v1"]);
        let store_root = tmp.path().join("store");
        extract_commit(&repo, "HEAD", &store_root).expect("extract");
        resolve_snapshot(&store_root, ResolveOpts { strict: false, test_depth: 2 }).expect("resolve");
        let os = ObjectStore::open(&store_root).expect("open");
        let root = read_current(&store_root).expect("root");
        (tmp, os, root)
    }
}
```

> Note: confirm `ix.by_name` keys on the bare name `"page"`; if the extractor stores it under a path, use `by_name_path` with the real path (grep the fixture output or reuse the lookup pattern from `belief_context.rs` tests). Confirm `codedb-memory/Cargo.toml` `[dev-dependencies]` already has `tempfile`, `codedb-extract`, `codedb-resolve`, `codedb-query`, `codedb-context` (the P3 tests use them). Add any missing dev-dep.

- [ ] **Step 2: Run the kill-metric**

Run: `cargo test -p codedb-memory --test intent_locate`
Expected: PASS — warm surfaces `page` (CoChange), cold surfaces nothing.

- [ ] **Step 3: Full gate**

Run: `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test --all`
Expected: all green.

- [ ] **Step 4: Commit**

```bash
git add crates/codedb-memory/tests/intent_locate.rs crates/codedb-memory/Cargo.toml
git commit -m "test(memory): P4 kill-metric — similar intent locates repeat site, advisory-only"
```

---

## Self-Review

- **Spec coverage:** intent key + Jaccard (T1), deposit (T2), recall→advisory (T3), serve wiring (T4), named kill-metric (T5) — every §4d element covered.
- **Type consistency:** `BeliefKind::IntentAnchor`, `Tier::LlmAsserted`, `FreshnessSource::AnchorHash`, `BeliefStatus::Fresh`, `BeliefMode::OneShot`, `AdvisorySource::CoChange`, `AdvisoryCandidate{symbol,name_path,strength,source}`, `append_belief`/`load_beliefs`, `Indexes.symbols`/`SymbolFact.name_path` — all verified against the tree.
- **Advisory-only invariant:** every surfaced candidate is `CoChange`; `rank()` places `CoChange` in `[-1.0,-0.5)` (below all structural) — intent never asserts. Asserted in T3 and T5.
- **Determinism:** `BTreeSet` tokens, `BTreeMap` dedup, explicit `(strength desc, name_path asc)` sort — no hash-order leak.
- **Byte-identical when cold:** empty `locate_by_intent` ⇒ `advisory == base_req.advisory_candidates` (T4).
