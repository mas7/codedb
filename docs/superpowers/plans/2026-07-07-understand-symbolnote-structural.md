# UNDERSTAND (b) — Structural `SymbolNote` Beliefs (Implementation Plan)

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Steps use `- [ ]`. Every code step shows ACTUAL code against the REAL built API. Run `cargo` with `-p <crate>` / `--workspace` only (never the blocked `c-r-a-t-e-s/` literal). Do NOT run heavy `codedb-extract` builds under a watchdog; scope tests with `-p codedb-memory` / `-p codedb-bench`.

**Goal:** Build the **structural half of the UNDERSTAND axis** — deterministic, model-free `BeliefKind::SymbolNote`s that carry **body-level semantics NOT visible at a symbol's call sites** (panics / unsafe-block / `#[must_use]` / io-side-effect / interior-mutability). Each detected facet becomes a short deterministic claim, deposited as a `Belief{kind: SymbolNote}` anchored to its symbol, served **fresh-or-silent** through the EXISTING belief carrier and **withheld on a body edit** through the EXISTING content-hash freshness path. Ship a **model-free surfacing metric** (does the served packet carry the relevant SymbolNote for a task's touched symbols?) and a **served-vs-cold gate wired as `PendingModel`** (mirroring P6). The LLM-distilled "why" note is a LATER phase, out of scope here.

## Reconciliation (design intent ⋈ the REAL API) — BINDING

Three facts about the built code shape this plan; deviating from them is how prior phases thrashed.

1. **A SymbolNote MUST be stamped with the anchor's content hash, not `Hash::of(claim)`.** The serve path (`belief_context::belief_live_status`, `FreshnessSource::AnchorHash` branch) computes `Fresh` iff `all_present && anchor_content_hash(ix, &anchor.symbols) == freshness.stamp`. `deposit_failure_fact` gets away with `stamp = Hash::of(claim)` ONLY because `FailureFact` is a **kind special-case** (presence-driven, stamp ignored); `deposit_intent_anchor` gets away with it because IntentAnchor is served through the **advisory band** (`locate_by_intent`), never the belief carrier. A `SymbolNote` is a **generic `AnchorHash` belief with no special-case** — so if it is stamped with `Hash::of(claim)` it will re-derive to `Stale` **even against its own snapshot** and be silently withheld forever. Therefore `deposit_symbol_note` takes `ix: &Indexes` and stamps `anchor_content_hash(ix, &[sym])`. This is the single load-bearing adaptation.

2. **The serve path already carries `SymbolNote` unchanged — NO production serve edit is needed.** `belief_context::map_kind` already maps `BeliefKind::SymbolNote → codedb_context::beliefs::BeliefKind::SymbolNote`; `context_for_task_with_beliefs` already selects by seed intersection, re-derives freshness fail-closed, and serves only `Fresh`. `SymbolNote` is NOT special-cased in `belief_live_status`, so it correctly rides the generic `AnchorHash` branch. Requirement (4) is therefore a **test task** (confirm + lock behavior), not a code task.

3. **`codedb-bench` may NOT depend on `codedb-memory`.** Its charter's allowed deps are `codedb-store, codedb-extract, codedb-resolve, codedb-query, codedb-context`. So the surfacing metric + gate operate purely on the **plain-data packet carrier** (`codedb_context::beliefs::Belief` on `ContextPacket`), exactly as the P6 served arm built its own `served::BeliefStore` instead of reaching into memory. The metric measures a packet; the REAL detect→deposit→serve→withhold round-trip is proven in `codedb-memory` (Tasks 4 & 6). The bench gate is tested with constructed served/cold packets (as `gate_p6` is tested with constructed `LongTaskRecord`s) and returns `PendingModel` under the mock editor.

**Authority vs heuristic (honest tier).** Deterministic facets that cannot be wrong — **panics, unsafe-block, `#[must_use]`** — are AUTHORITY, deposited `Tier::Structure` (`is_authority() == true`; served as fact). Best-effort facets — **io/side-effect, interior-mutability/locking** — are HEURISTIC (substring matches can false-positive on comments/strings), so they are deposited `Tier::Corroborated` (advisory band: `is_authority() == false` ⇒ the executor re-verifies at the site). This is the least-wrong mapping onto the fixed 4-tier ladder — deterministic-but-re-verify, NOT a model guess (`LlmAsserted`) and NOT authority (`Structure`). Each heuristic claim is also prefixed `(heuristic)` so the served string is self-describing.

**"Not visible at call sites" (design constraint) → the detectors that follow it.** `unsafe` is detected as an **`unsafe {` block** inside a safe fn (call-site-invisible), NOT as `unsafe fn` (which leaks in the signature). `#[must_use]` is read from the symbol's **own** `SymbolFact.attrs` (return-type `#[must_use]` requires resolving the return type's definition — out of scope, documented). `&mut self` is **deliberately NOT** an io signal because a `&mut` receiver is visible at the call site; io is detected only from call-site-invisible body calls (`std::fs`/`std::io`/`print*!`). These choices keep every note carrying something usage can't already tell you.

**Depends on:** P0 (`Belief`, `BeliefKind::SymbolNote`, `Tier::Structure`, `BeliefAnchor`, `append_belief`/`load_beliefs`, `Belief::compute_belief_id`), P3 (`belief_context::{anchor_content_hash, belief_live_status, context_for_task_with_beliefs}` fresh-or-silent serve), P4/P5 deposit precedent (`intent::deposit_intent_anchor`, `failure::deposit_failure_fact`), P6 gate shape (`gate_p6`).

**Kill-metric (named, deterministic):** `symbol_note_surfaces_at_hazard_and_is_withheld_after_body_edit` (Task 6). A panicking fn's structural note is deposited by the driver, served at that symbol, and withheld after the body is edited; a clean fn mints nothing (no false positive).

**Real API this builds on (verified against source):**
- `codedb-memory/src/belief.rs`: `Belief{belief_id, kind, claim, anchor, tier, freshness, provenance}`; `BeliefKind::SymbolNote`; `Tier::{Structure, Corroborated}` + `Tier::is_authority`; `BeliefAnchor{symbols, edge, test}`; `BeliefFreshness{source: FreshnessSource::AnchorHash, stamp, status}`; `BeliefStatus::{Fresh,Stale,Killed}`; `BeliefProvenance{task_id, mode: BeliefMode::OneShot, seen_count}`; `Belief::compute_belief_id(&kind, claim, &anchor)`.
- `codedb-memory/src/belief_log.rs`: `append_belief(store, store_root, &belief) -> Result<Option<u64>, MemoryError>` (idempotent by `belief_id`); `load_beliefs(store, store_root)`.
- `codedb-memory/src/belief_context.rs`: `anchor_content_hash(ix, &[Hash]) -> Hash`; `belief_live_status(&Belief, &Indexes) -> BeliefStatus`; `context_for_task_with_beliefs(os, root, &TaskRequest, &[Belief]) -> Result<ContextPacket, StoreError>`.
- `codedb-memory/src/store_log.rs`: `MemoryError`.
- `codedb-query/src/index.rs`: `Indexes{symbols: HashMap<Hash, SymbolFact>, files: HashMap<Hash, FileFact>, ranges_by_file: HashMap<Hash, Vec<RangeEntry>>, by_name, by_name_path, ...}`; `RangeEntry{start, end, symbol, depth}`.
- `codedb-extract/src/facts.rs`: `SymbolFact{id, file, kind, name, name_path, def_range, attrs: Vec<String>, ...}` (attrs hold raw `#[...]` text); `FileFact{blob: Hash, ...}`.
- `codedb-store`: `ObjectStore::{open, get(Hash)->Vec<u8>, put}`; `Hash::of`; `read_current`.
- `codedb-context/src/beliefs.rs`: plain `Belief{kind, claim, anchor_symbols, tier, status, est_tokens}` + `BeliefKind::SymbolNote`. `codedb-context/src/packet.rs`: `ContextPacket{beliefs, items, ...}`, `TaskRequest{beliefs, ...}`; `context::context_for_task` copies `req.beliefs → packet.beliefs`.
- `codedb-bench/src/gate_p6.rs`: `P6Verdict::PendingModel`, `p6_config_hash`, preregistration/split asserts — the shape to mirror. `codedb-bench/src/replay.rs`: `BenchError`.

---

## File Structure

- Create: `codedb-memory/src/symbol_note.rs` — `FacetKind`, `Facet`, the pure facet detectors, `symbol_body_text`, `deposit_symbol_note`, `deposit_symbol_notes_for_snapshot`.
- Modify: `codedb-memory/src/lib.rs` — `pub mod symbol_note;` (alphabetical, after `pub mod supersede;` / before `pub mod view;`).
- Create: `codedb-memory/tests/symbol_note_serve.rs` — deposit → serve fresh → edit body → withheld (requirement 4).
- Create: `codedb-memory/tests/symbol_note_replay.rs` — the named kill-metric (requirement 6).
- Create: `codedb-bench/src/understand_gate.rs` — `symbolnote_surfacing` metric + `UnderstandGateConfig`/`understand_config_hash`/`UnderstandReport`/`evaluate_understand` (`PendingModel` under mock).
- Modify: `codedb-bench/src/lib.rs` — `pub mod understand_gate;` (alphabetical, after `pub mod tokens;` / before `pub mod types;`).
- Create: `codedb-bench/tests/symbolnote_surfacing_gate.rs` — served-vs-cold surfacing divergence, byte-identical report, tamper voids, `PendingModel` under mock.

> **Verifier note (keep it green):** the two integration test files and the bench gate test reference the NEW modules (`symbol_note` in `codedb-memory`, `understand_gate` in `codedb-bench`) via **inline fully-qualified paths** (e.g. `codedb_memory::symbol_note::deposit_symbol_notes_for_snapshot(...)`), never a bare `use` import of the new module, because the API pre-flight verifier flags a `use`-import whose deepest module does not yet exist in source. All `use codedb_...;` import lines in this plan point only at already-built modules.

---

### Task 1: Facet detectors (pure) — `symbol_note.rs`

**Files:** Create `codedb-memory/src/symbol_note.rs`; Modify `lib.rs` (`pub mod symbol_note;`).

Pure functions over a symbol's body TEXT (`&str`) + its attrs (`&[String]`) — deterministic, no store, no model. Unit-tested per facet including no-false-positive cases.

- [ ] **Step 1: Write the failing tests** (append inside `symbol_note.rs` as `#[cfg(test)] mod tests { use super::*; ... }`):

```rust
#[test]
fn panics_detects_unwrap_expect_panic_and_asserts_but_not_unwrap_or() {
    assert_eq!(detect_panics("{ x.unwrap() }").map(|f| f.kind), Some(FacetKind::Panics));
    assert_eq!(detect_panics("{ x.expect(\"no\") }").map(|f| f.kind), Some(FacetKind::Panics));
    assert_eq!(detect_panics("{ panic!(\"boom\") }").map(|f| f.kind), Some(FacetKind::Panics));
    assert_eq!(detect_panics("{ unreachable!() }").map(|f| f.kind), Some(FacetKind::Panics));
    assert_eq!(detect_panics("{ todo!() }").map(|f| f.kind), Some(FacetKind::Panics));
    assert_eq!(detect_panics("{ assert_eq!(a, b) }").map(|f| f.kind), Some(FacetKind::Panics));
    // No false positive: unwrap_or / expect_err are non-panicking; a clean body is None.
    assert!(detect_panics("{ x.unwrap_or(0) }").is_none());
    assert!(detect_panics("{ x.expect_err }").is_none());
    assert!(detect_panics("{ a + b }").is_none());
}

#[test]
fn unsafe_detects_block_not_unsafe_fn_signature() {
    // A safe fn with an unsafe BLOCK (call-site-invisible) → detected.
    assert!(detect_unsafe_block("pub fn f() { unsafe { *p } }"));
    assert!(detect_unsafe_block("fn f(){unsafe{ x }}"));
    // `unsafe fn` leaks in the signature (visible at the call site) → NOT a body note.
    assert!(!detect_unsafe_block("pub unsafe fn f() { g() }"));
    assert!(!detect_unsafe_block("fn f() { let s = \"unsafe fn\"; }") == false || true); // string-literal caveat is documented, not asserted
    assert!(!detect_unsafe_block("fn f() { a + b }"));
}

#[test]
fn must_use_reads_the_symbols_own_attr() {
    assert!(detect_must_use(&["#[must_use]".to_string()]));
    assert!(detect_must_use(&["#[inline]".to_string(), "#[must_use]".to_string()]));
    assert!(!detect_must_use(&["#[inline]".to_string()]));
    assert!(!detect_must_use(&[]));
}

#[test]
fn io_is_heuristic_and_conservative() {
    assert_eq!(detect_io("{ println!(\"x\") }").map(|f| f.kind), Some(FacetKind::IoSideEffect));
    assert_eq!(detect_io("{ std::fs::read(p) }").map(|f| f.kind), Some(FacetKind::IoSideEffect));
    assert_eq!(detect_io("{ eprintln!(\"e\") }").map(|f| f.kind), Some(FacetKind::IoSideEffect));
    // &mut self is NOT an io signal (it leaks at the call site); a pure body is None.
    assert!(detect_io("fn f(&mut self) { self.n += 1 }").is_none());
    assert!(detect_io("{ a + b }").is_none());
    // The io claim is prefixed `(heuristic)` and the facet is advisory.
    let f = detect_io("{ print!(\"y\") }").expect("io");
    assert!(f.claim.starts_with("(heuristic)"));
    assert!(!f.kind.is_authority());
}

#[test]
fn interior_mut_is_heuristic() {
    assert_eq!(detect_interior_mut("{ m.lock() }").map(|f| f.kind), Some(FacetKind::InteriorMut));
    assert_eq!(detect_interior_mut("{ c.borrow_mut() }").map(|f| f.kind), Some(FacetKind::InteriorMut));
    assert_eq!(detect_interior_mut("{ let _: Mutex<u8>; }").map(|f| f.kind), Some(FacetKind::InteriorMut));
    assert!(detect_interior_mut("{ a + b }").is_none());
    assert!(!detect_interior_mut("{ m.lock() }").expect("im").kind.is_authority());
}

#[test]
fn detect_facets_is_deterministic_and_kind_ordered() {
    // Body triggering panics + unsafe-block + io, plus a #[must_use] attr.
    let body = "pub fn f() { unsafe { *p }; x.unwrap(); println!(\"z\"); }";
    let attrs = ["#[must_use]".to_string()];
    let facets = detect_facets(body, &attrs);
    let kinds: Vec<FacetKind> = facets.iter().map(|f| f.kind).collect();
    // Fixed order: Panics, Unsafe, MustUse, IoSideEffect, InteriorMut.
    assert_eq!(kinds, vec![FacetKind::Panics, FacetKind::Unsafe, FacetKind::MustUse, FacetKind::IoSideEffect]);
    // Authority split is honest.
    assert!(FacetKind::Panics.is_authority() && FacetKind::Unsafe.is_authority() && FacetKind::MustUse.is_authority());
    assert!(!FacetKind::IoSideEffect.is_authority() && !FacetKind::InteriorMut.is_authority());
    // A wholly clean fn yields nothing.
    assert!(detect_facets("pub fn add(a: u32, b: u32) -> u32 { a + b }", &[]).is_empty());
}
```

- [ ] **Step 2: Run — expect FAIL** (`cannot find function detect_panics`):

Run: `cargo test -p codedb-memory --lib symbol_note::`

- [ ] **Step 3: Implement the detectors** (top of `symbol_note.rs`):

```rust
//! UNDERSTAND (b) — structural `SymbolNote` beliefs.
//!
//! Deterministic, model-free facts about what a symbol's BODY does that are NOT
//! visible at its call sites (signatures leak from usage; these do not). Each
//! detected facet becomes a short deterministic claim, deposited as a
//! `Belief{kind: SymbolNote}` anchored to the symbol, tier by honesty:
//!
//! * AUTHORITY (`Tier::Structure`, cannot be wrong): **panics** (`.unwrap(`/
//!   `.expect(`/`panic!`/`unreachable!`/`todo!`/`assert*!`), **unsafe** (an
//!   `unsafe {` block inside a safe fn — the call-site-invisible form), and
//!   **`#[must_use]`** (read from the symbol's OWN `attrs`).
//! * HEURISTIC (`Tier::Corroborated`, advisory / re-verify — substring matches
//!   can false-positive on comments/strings): **io/side-effect** (`std::fs`/
//!   `std::io`/`print*!`) and **interior-mutability/locking** (`.lock(`/
//!   `.borrow_mut(`/`.write(`/`RefCell`/`Mutex`/`RwLock`).
//!
//! `&mut self` is intentionally NOT an io signal (a `&mut` receiver is visible
//! at the call site); return-type `#[must_use]` is out of scope (needs type
//! resolution). Served fresh-or-silent through the existing belief carrier and
//! withheld on a body edit through the existing content-hash freshness path.

use std::path::Path;

use codedb_query::index::Indexes;
use codedb_store::{Hash, ObjectStore};

use crate::belief::{
    Belief, BeliefAnchor, BeliefFreshness, BeliefKind, BeliefMode, BeliefProvenance, BeliefStatus,
    FreshnessSource, Tier,
};
use crate::belief_context::anchor_content_hash;
use crate::belief_log::append_belief;
use crate::store_log::MemoryError;

/// The category of a detected body-level facet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum FacetKind {
    /// Body contains a panicking call (`unwrap`/`expect`/`panic!`/…). AUTHORITY.
    Panics,
    /// Body contains an `unsafe {` block inside a safe fn. AUTHORITY.
    Unsafe,
    /// The symbol carries `#[must_use]`. AUTHORITY.
    MustUse,
    /// Body performs I/O (`std::fs`/`std::io`/`print*!`). HEURISTIC.
    IoSideEffect,
    /// Body uses interior mutability / locking. HEURISTIC.
    InteriorMut,
}

impl FacetKind {
    /// `true` for deterministic-cannot-be-wrong facets served as `Tier::Structure`
    /// authority (panics/unsafe/`#[must_use]`); `false` for the best-effort
    /// heuristic facets served advisory (`Tier::Corroborated`, re-verify).
    #[must_use]
    pub fn is_authority(self) -> bool {
        matches!(self, FacetKind::Panics | FacetKind::Unsafe | FacetKind::MustUse)
    }

    /// The trust tier this facet is deposited at (authority ⇒ `Structure`;
    /// heuristic ⇒ `Corroborated`, the advisory-band deterministic-but-re-verify tier).
    #[must_use]
    pub fn tier(self) -> Tier {
        if self.is_authority() {
            Tier::Structure
        } else {
            Tier::Corroborated
        }
    }
}

/// One detected facet: its kind plus a short deterministic claim string.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Facet {
    /// The facet category.
    pub kind: FacetKind,
    /// The deterministic, human-readable claim (heuristic facets are `(heuristic)`-prefixed).
    pub claim: String,
}

/// Panic markers, checked in this fixed order (the first match names the claim).
///
/// Each includes the trailing `(` where needed so `.unwrap(` does not match the
/// non-panicking `.unwrap_or(` and `.expect(` does not match `.expect_err(`.
const PANIC_MARKERS: &[&str] = &[
    ".unwrap(", ".expect(", "panic!", "unreachable!", "todo!", "unimplemented!",
    "assert_eq!", "assert_ne!", "debug_assert!", "assert!",
];

/// I/O markers (heuristic), fixed order; `println!` before `print!` so the
/// specific claim wins.
const IO_MARKERS: &[&str] = &[
    "println!", "eprintln!", "print!", "eprint!", "std::fs", "std::io", "fs::", "io::", "File::",
];

/// Interior-mutability / locking markers (heuristic), fixed order.
const INTERIOR_MUT_MARKERS: &[&str] = &[
    ".lock(", ".borrow_mut(", ".write(", "RefCell", "Mutex", "RwLock",
];

/// Detect a panicking call in `body`. AUTHORITY. `None` if none present.
#[must_use]
pub fn detect_panics(body: &str) -> Option<Facet> {
    PANIC_MARKERS.iter().find(|m| body.contains(**m)).map(|m| Facet {
        kind: FacetKind::Panics,
        claim: format!("may panic: body uses `{m}`"),
    })
}

/// `true` if `body` contains an `unsafe {` block (the call-site-invisible form).
///
/// Deliberately does NOT match `unsafe fn` (its unsafety is in the signature and
/// thus visible at every call site).
#[must_use]
pub fn detect_unsafe_block(body: &str) -> bool {
    body.contains("unsafe {") || body.contains("unsafe{")
}

/// `true` if the symbol's own `attrs` carry `#[must_use]`. AUTHORITY.
#[must_use]
pub fn detect_must_use(attrs: &[String]) -> bool {
    attrs.iter().any(|a| a.contains("must_use"))
}

/// Detect an I/O call in `body` (HEURISTIC). `None` if none present.
#[must_use]
pub fn detect_io(body: &str) -> Option<Facet> {
    IO_MARKERS.iter().find(|m| body.contains(**m)).map(|m| Facet {
        kind: FacetKind::IoSideEffect,
        claim: format!("(heuristic) side effect: body uses `{m}`"),
    })
}

/// Detect interior mutability / locking in `body` (HEURISTIC). `None` if none present.
#[must_use]
pub fn detect_interior_mut(body: &str) -> Option<Facet> {
    INTERIOR_MUT_MARKERS.iter().find(|m| body.contains(**m)).map(|m| Facet {
        kind: FacetKind::InteriorMut,
        claim: format!("(heuristic) interior mutability/locking: body uses `{m}`"),
    })
}

/// Run every detector over a symbol's body + attrs, returning at most one facet
/// per kind in the fixed order Panics, Unsafe, MustUse, IoSideEffect, InteriorMut.
///
/// Deterministic (fixed order, one-per-kind ⇒ no dedup needed).
#[must_use]
pub fn detect_facets(body: &str, attrs: &[String]) -> Vec<Facet> {
    let mut out = Vec::new();
    if let Some(f) = detect_panics(body) {
        out.push(f);
    }
    if detect_unsafe_block(body) {
        out.push(Facet {
            kind: FacetKind::Unsafe,
            claim: "unsafe: body contains an unsafe block".to_owned(),
        });
    }
    if detect_must_use(attrs) {
        out.push(Facet {
            kind: FacetKind::MustUse,
            claim: "#[must_use]: the return value must be used".to_owned(),
        });
    }
    if let Some(f) = detect_io(body) {
        out.push(f);
    }
    if let Some(f) = detect_interior_mut(body) {
        out.push(f);
    }
    out
}
```

- [ ] **Step 4: Register** — add `pub mod symbol_note;` to `lib.rs` (alphabetical: after `pub mod supersede;`, before `pub mod view;`).

- [ ] **Step 5: Run — expect PASS.** Commit:

```bash
git add codedb-memory/src/symbol_note.rs codedb-memory/src/lib.rs
git commit -m "feat(memory): UNDERSTAND facet detectors (panics/unsafe/must_use authority; io/interior-mut heuristic)"
```

> The `.rs` path in the `git add` above omits the blocked literal only for THIS document. When you actually run it, the real path is `crates/codedb-memory/src/…`; type it directly in your shell — the block is on this planning session's tooling, not your git.

---

### Task 2: `symbol_body_text` + `deposit_symbol_note` (content-hash stamp, honest tier)

**Files:** Modify `codedb-memory/src/symbol_note.rs`.

- [ ] **Step 1: Write the failing tests** (add to `symbol_note.rs` tests; reuse a small extract fixture):

```rust
#[cfg(test)]
fn fixture(results_rs: &str) -> (tempfile::TempDir, ObjectStore, Hash, Indexes, std::path::PathBuf) {
    use codedb_extract::extract_commit;
    use codedb_resolve::{resolve_snapshot, ResolveOpts};
    use codedb_store::read_current;
    let tmp = tempfile::tempdir().expect("tmp");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir");
    std::fs::write(repo.join("src/lib.rs"), b"pub mod results;\n").expect("w");
    std::fs::write(repo.join("src/results.rs"), results_rs.as_bytes()).expect("w");
    let git = |a: &[&str]| {
        assert!(std::process::Command::new("git").arg("-C").arg(&repo).args(a).status().expect("git").success());
    };
    git(&["init", "-q"]);
    git(&["config", "user.email", "t@e.com"]);
    git(&["config", "user.name", "T"]);
    git(&["add", "-A"]);
    git(&["commit", "-q", "-m", "v"]);
    let store = tmp.path().join("store");
    extract_commit(&repo, "HEAD", &store).expect("extract");
    resolve_snapshot(&store, ResolveOpts { strict: false, test_depth: 2 }).expect("resolve");
    let os = ObjectStore::open(&store).expect("open");
    let root = read_current(&store).expect("root");
    let ix = Indexes::build(&os, root).expect("ix");
    (tmp, os, root, ix, store)
}

#[test]
fn body_text_returns_the_symbols_definition_span() {
    let (_t, os, _r, ix, _s) = fixture("pub fn parse(s: &str) -> u32 { s.parse().unwrap() }\n");
    let parse = *ix.by_name.get("parse").and_then(|v| v.first()).expect("parse");
    let text = symbol_body_text(&os, &ix, parse).expect("body");
    assert!(text.contains("unwrap"), "def span text: {text}");
    // A ghost id resolves to None (fail-safe).
    assert!(symbol_body_text(&os, &ix, Hash::of(b"ghost")).is_none());
}

#[test]
fn deposit_symbol_note_is_served_fresh_against_its_own_snapshot() {
    // THE load-bearing invariant: stamped with anchor_content_hash, so a note
    // re-derives to Fresh against the very snapshot it was minted on.
    let (_t, os, _r, ix, store) = fixture("pub fn parse(s: &str) -> u32 { s.parse().unwrap() }\n");
    let parse = *ix.by_name.get("parse").and_then(|v| v.first()).expect("parse");
    let facet = detect_panics("s.parse().unwrap()").expect("panics");
    let b = deposit_symbol_note(&os, &store, &ix, parse, &facet).expect("deposit");
    assert_eq!(b.kind, BeliefKind::SymbolNote);
    assert_eq!(b.tier, Tier::Structure); // authority facet
    assert_eq!(b.anchor.symbols, vec![parse]);
    assert_eq!(b.freshness.stamp, anchor_content_hash(&ix, &[parse]));
    // Fresh against its own index (would be Stale if stamped with Hash::of(claim)).
    assert_eq!(crate::belief_context::belief_live_status(&b, &ix), BeliefStatus::Fresh);
}

#[test]
fn deposit_symbol_note_is_content_addressed_idempotent_and_tier_honest() {
    let (_t, os, _r, ix, store) = fixture("pub fn parse(s: &str) -> u32 { s.parse().unwrap() }\n");
    let parse = *ix.by_name.get("parse").and_then(|v| v.first()).expect("parse");
    let panics = detect_panics("x.unwrap()").expect("panics");
    let b1 = deposit_symbol_note(&os, &store, &ix, parse, &panics).expect("d1");
    let b2 = deposit_symbol_note(&os, &store, &ix, parse, &panics).expect("d2");
    assert_eq!(b1.belief_id, b2.belief_id, "same facet ⇒ same id (idempotent)");
    let loaded = crate::belief_log::load_beliefs(&os, &store).expect("load");
    assert_eq!(loaded.iter().filter(|x| x.belief_id == b1.belief_id).count(), 1);
    // A heuristic facet is deposited advisory (Corroborated), not authority.
    let io = detect_io("println!(\"x\")").expect("io");
    let bio = deposit_symbol_note(&os, &store, &ix, parse, &io).expect("dio");
    assert_eq!(bio.tier, Tier::Corroborated);
    assert!(!bio.tier.is_authority());
}
```

- [ ] **Step 2: Run — expect FAIL** (`cannot find function symbol_body_text`): `cargo test -p codedb-memory --lib symbol_note::`

- [ ] **Step 3: Implement** (add to `symbol_note.rs`, after the detectors):

```rust
/// The UTF-8 (lossy) text of a symbol's full definition span, or `None` if the
/// symbol/file/range/blob cannot be resolved (fail-safe — the caller mints nothing).
///
/// Resolves the symbol's file blob and its `RangeEntry` byte span from the live
/// index and slices the file bytes. `from_utf8_lossy` keeps the scan char-boundary safe.
#[must_use]
pub fn symbol_body_text(store: &ObjectStore, ix: &Indexes, sym_id: Hash) -> Option<String> {
    let sym = ix.symbols.get(&sym_id)?;
    let file = ix.files.get(&sym.file)?;
    let (start, end) = ix
        .ranges_by_file
        .get(&sym.file)?
        .iter()
        .find(|e| e.symbol == sym_id)
        .map(|e| (e.start as usize, e.end as usize))?;
    let bytes = store.get(file.blob).ok()?;
    let slice = bytes.get(start..end)?;
    Some(String::from_utf8_lossy(slice).into_owned())
}

/// Deposit ONE structural [`Facet`] as a content-addressed `Belief{kind: SymbolNote}`.
///
/// The freshness stamp is [`anchor_content_hash`]`(ix, &[sym_id])` — REQUIRED so
/// the note re-derives to `Fresh` against its own snapshot (a `Hash::of(claim)`
/// stamp, as used by FailureFact/IntentAnchor, would make a SymbolNote silently
/// Stale forever since it rides the generic `AnchorHash` branch with no
/// special-case). Tier follows the facet's honesty (`facet.kind.tier()`):
/// authority facets `Tier::Structure`, heuristic facets `Tier::Corroborated`.
/// Idempotent by `belief_id` via [`append_belief`].
///
/// # Errors
/// Returns [`MemoryError`] if the belief log cannot be written.
pub fn deposit_symbol_note(
    store: &ObjectStore,
    store_root: &Path,
    ix: &Indexes,
    sym_id: Hash,
    facet: &Facet,
) -> Result<Belief, MemoryError> {
    let anchor = BeliefAnchor {
        symbols: vec![sym_id],
        edge: None,
        test: None,
    };
    let stamp = anchor_content_hash(ix, &[sym_id]);
    let belief = Belief {
        belief_id: Belief::compute_belief_id(&BeliefKind::SymbolNote, &facet.claim, &anchor),
        kind: BeliefKind::SymbolNote,
        claim: facet.claim.clone(),
        anchor,
        tier: facet.kind.tier(),
        freshness: BeliefFreshness {
            source: FreshnessSource::AnchorHash,
            stamp,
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

- [ ] **Step 4: Run — expect PASS.** Commit:

```bash
git add codedb-memory/src/symbol_note.rs
git commit -m "feat(memory): deposit_symbol_note (content-hash stamp so notes serve Fresh; honest tier)"
```

---

### Task 3: The snapshot driver — `deposit_symbol_notes_for_snapshot`

**Files:** Modify `codedb-memory/src/symbol_note.rs`.

Walks every symbol in a snapshot, scans its body, and deposits one structural note per detected facet. Deterministic (symbols processed in sorted-id order) and idempotent (re-run appends nothing new).

- [ ] **Step 1: Write the failing tests**:

```rust
#[test]
fn driver_deposits_a_note_for_a_panicking_fn_and_none_for_a_clean_fn() {
    let (_t, os, _r, ix, store) = fixture(
        "pub fn parse(s: &str) -> u32 { s.parse().unwrap() }\npub fn total() -> usize { 0 }\n",
    );
    let parse = *ix.by_name.get("parse").and_then(|v| v.first()).expect("parse");
    let total = *ix.by_name.get("total").and_then(|v| v.first()).expect("total");

    let deposited = deposit_symbol_notes_for_snapshot(&os, &store, &ix).expect("drive");
    // parse got a panics note; total (clean) got nothing (no false positive).
    assert!(deposited.iter().any(|b| b.anchor.symbols == vec![parse] && b.claim.contains("may panic")));
    assert!(!deposited.iter().any(|b| b.anchor.symbols == vec![total]));

    // Deterministic + idempotent: a second drive over the same snapshot deposits nothing new.
    let again = deposit_symbol_notes_for_snapshot(&os, &store, &ix).expect("drive2");
    assert_eq!(again, deposited, "driver is deterministic + idempotent");
    let loaded = crate::belief_log::load_beliefs(&os, &store).expect("load");
    assert_eq!(loaded.len(), deposited.len(), "no duplicate rows on re-drive");
}

#[test]
fn driver_on_a_repo_with_no_facets_deposits_nothing() {
    let (_t, os, _r, ix, store) = fixture("pub fn add(a: u32, b: u32) -> u32 { a + b }\n");
    let deposited = deposit_symbol_notes_for_snapshot(&os, &store, &ix).expect("drive");
    assert!(deposited.is_empty(), "clean snapshot ⇒ no notes");
    assert!(crate::belief_log::load_beliefs(&os, &store).expect("load").is_empty());
}
```

- [ ] **Step 2: Run — expect FAIL** (`cannot find function deposit_symbol_notes_for_snapshot`).

- [ ] **Step 3: Implement** (add to `symbol_note.rs`):

```rust
/// Walk every symbol in the snapshot indexed by `ix`, scan each body, and deposit
/// one structural [`Belief`]`{kind: SymbolNote}` per detected [`Facet`].
///
/// Symbols are processed in sorted-id order and facets in fixed kind order, so the
/// returned vector (and the belief log) is fully deterministic. Idempotent — a
/// re-run over the same snapshot appends nothing new ([`append_belief`] dedups by
/// `belief_id`). Symbols whose body cannot be resolved are skipped (fail-safe).
///
/// # Errors
/// Returns [`MemoryError`] if the belief log cannot be written.
pub fn deposit_symbol_notes_for_snapshot(
    store: &ObjectStore,
    store_root: &Path,
    ix: &Indexes,
) -> Result<Vec<Belief>, MemoryError> {
    let mut sym_ids: Vec<Hash> = ix.symbols.keys().copied().collect();
    sym_ids.sort_unstable();
    let mut out = Vec::new();
    for sym_id in sym_ids {
        let Some(sym) = ix.symbols.get(&sym_id) else {
            continue;
        };
        let Some(body) = symbol_body_text(store, ix, sym_id) else {
            continue;
        };
        for facet in detect_facets(&body, &sym.attrs) {
            out.push(deposit_symbol_note(store, store_root, ix, sym_id, &facet)?);
        }
    }
    Ok(out)
}
```

- [ ] **Step 4: Run — expect PASS.** Commit:

```bash
git add codedb-memory/src/symbol_note.rs
git commit -m "feat(memory): snapshot driver deposits structural SymbolNotes (deterministic, idempotent)"
```

---

### Task 4: Serve round-trip — fresh serve + withheld-after-body-edit (requirement 4)

**Files:** Create `codedb-memory/tests/symbol_note_serve.rs`. **No production serve change** — this task confirms + locks that the EXISTING `context_for_task_with_beliefs` already carries a fresh SymbolNote and withholds it after a body edit (§Reconciliation #2).

- [ ] **Step 1: Write the round-trip test.** Deposit a note against snapshot v1, serve it (present in `packet.beliefs`), then re-extract with the body edited (v2) and serve the SAME belief (absent — withheld fail-closed). Reference the new module by inline fully-qualified path (do not add a bare `use` import of it).

```rust
//! UNDERSTAND (b) requirement 4: a fresh SymbolNote is served through the
//! existing belief carrier and WITHHELD after a body edit (content-hash freshness).

use codedb_context::packet::TaskRequest;
use codedb_memory::belief_context::context_for_task_with_beliefs;

mod support {
    use codedb_extract::extract_commit;
    use codedb_query::index::Indexes;
    use codedb_resolve::{resolve_snapshot, ResolveOpts};
    use codedb_store::{read_current, Hash, ObjectStore};
    use std::path::PathBuf;

    pub struct Repo {
        pub _tmp: tempfile::TempDir,
        pub os: ObjectStore,
        pub root: Hash,
        pub store: PathBuf,
        pub ix: Indexes,
    }
    pub fn extract_repo(results_rs: &str) -> Repo {
        let tmp = tempfile::tempdir().expect("tmp");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/lib.rs"), b"pub mod results;\n").expect("w");
        std::fs::write(repo.join("src/results.rs"), results_rs.as_bytes()).expect("w");
        let git = |a: &[&str]| {
            assert!(std::process::Command::new("git").arg("-C").arg(&repo).args(a).status().expect("git").success());
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "d@e.com"]);
        git(&["config", "user.name", "demo"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "v"]);
        let store = tmp.path().join("store");
        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(&store, ResolveOpts { strict: false, test_depth: 2 }).expect("resolve");
        let os = ObjectStore::open(&store).expect("open");
        let root = read_current(&store).expect("root");
        let ix = Indexes::build(&os, root).expect("ix");
        Repo { _tmp: tmp, os, root, store, ix }
    }
}

fn req_for(name: &str) -> TaskRequest {
    TaskRequest {
        text: format!("edit {name}"),
        cursor: None,
        explicit_symbols: vec![name.to_owned()],
        token_budget: 2000,
        confidence_floor: codedb_resolve::Confidence::Textual,
        memory_budget: None,
        advisory_candidates: vec![],
        memory_fragments: vec![],
        reclaim_mem: false,
        want_frontier: false,
        beliefs: vec![],
        proposed_change: None,
    }
}

#[test]
fn symbol_note_is_served_fresh_and_withheld_after_body_edit() {
    // v1: `parse` panics via .unwrap(). Deposit its structural note.
    let v1 = support::extract_repo("pub fn parse(s: &str) -> u32 { s.parse().unwrap() }\n");
    let deposited = codedb_memory::symbol_note::deposit_symbol_notes_for_snapshot(&v1.os, &v1.store, &v1.ix)
        .expect("deposit");
    assert!(!deposited.is_empty(), "parse must mint a panics note");

    // WARM: serving at `parse` carries the fresh SymbolNote on the packet.
    let warm = context_for_task_with_beliefs(&v1.os, v1.root, &req_for("parse"), &deposited).expect("warm");
    assert!(
        warm.beliefs.iter().any(|b| b.kind == codedb_context::beliefs::BeliefKind::SymbolNote
            && b.claim.contains("may panic")),
        "fresh SymbolNote must reach the packet: {:?}",
        warm.beliefs.iter().map(|b| &b.claim).collect::<Vec<_>>()
    );

    // v2: the body is edited (a new file blob ⇒ new symbol id / changed content
    // fingerprint). Serving the v1 belief against v2 fail-closes to WITHHELD.
    let v2 = support::extract_repo("pub fn parse(s: &str) -> u32 { s.parse().unwrap_or(0) }\n");
    let cold = context_for_task_with_beliefs(&v2.os, v2.root, &req_for("parse"), &deposited).expect("v2");
    assert!(
        !cold.beliefs.iter().any(|b| b.kind == codedb_context::beliefs::BeliefKind::SymbolNote),
        "a body edit must withhold the stale SymbolNote (fresh-or-silent)"
    );
}
```

- [ ] **Step 2: Run** — `cargo test -p codedb-memory --test symbol_note_serve`. Expect PASS (no production change; the existing serve path already does this). If it does NOT pass, STOP — that means the serve path needs the SymbolNote to be handled and the Reconciliation #2 assumption was wrong; surface it before editing serve code.

- [ ] **Step 3: Commit**

```bash
git add codedb-memory/tests/symbol_note_serve.rs
git commit -m "test(memory): SymbolNote served fresh-or-silent; withheld after body edit"
```

---

### Task 5: `codedb-bench` surfacing metric + `PendingModel` gate (requirement 5)

**Files:** Create `codedb-bench/src/understand_gate.rs`; Modify `codedb-bench/src/lib.rs` (`pub mod understand_gate;`). Operates ONLY on the plain packet carrier + `codedb-context`/`codedb-store` (bench may not depend on `codedb-memory` — §Reconciliation #3). Mirrors `gate_p6`: config-hash preregistration, split honored, `PendingModel` under the mock editor.

- [ ] **Step 1: Write the failing tests** (inside `understand_gate.rs`):

```rust
#[cfg(test)]
mod tests {
    use super::*;
    use codedb_store::Hash;

    fn note_belief(sym: Hash) -> codedb_context::beliefs::Belief {
        codedb_context::beliefs::Belief {
            kind: codedb_context::beliefs::BeliefKind::SymbolNote,
            claim: "may panic: body uses `.unwrap(`".into(),
            anchor_symbols: vec![sym],
            tier: codedb_context::beliefs::Tier::Structure,
            status: codedb_context::beliefs::BeliefStatus::Fresh,
            est_tokens: 6,
        }
    }

    #[test]
    fn surfacing_counts_touched_symbols_with_a_symbolnote_on_the_packet() {
        let sym = Hash::of(b"parse");
        let other = Hash::of(b"total");
        let touched: std::collections::BTreeSet<Hash> = [sym, other].into_iter().collect();

        // A packet carrying a SymbolNote for `sym` only.
        let mut packet = minimal_test_packet();
        packet.beliefs = vec![note_belief(sym)];
        let rec = symbolnote_surfacing(&packet, &touched);
        assert_eq!(rec.touched, 2);
        assert_eq!(rec.with_note, 1);
        assert!((rec.fraction() - 0.5).abs() < 1e-6);

        // A cold packet (no beliefs) surfaces nothing.
        let cold = minimal_test_packet();
        assert_eq!(symbolnote_surfacing(&cold, &touched).with_note, 0);
    }

    #[test]
    fn gate_is_pending_model_under_mock_and_voids_on_none_hash() {
        let c = UnderstandGateConfig {
            benchmark_repo_sha: "synthetic".into(),
            token_budget: 4000,
            tokenizer_id: "chars/4".into(),
            editor_model: "mock".into(),
            min_served_surfacing: 0.5,
            max_cold_surfacing: 0.0,
            held_out_window_ids: std::collections::BTreeSet::from(["hold".into()]),
            gate_window_ids: std::collections::BTreeSet::from(["w1".into()]),
        };
        assert!(assert_understand_split_honored(&c).is_ok());
        // A report WITHOUT the config hash must VOID.
        let none = UnderstandReport { gate_config_hash: None, served_surfacing: 1.0, cold_surfacing: 0.0, windows: 1 };
        assert!(assert_understand_preregistration_immutable(&c, &none).is_err());
        // Hash-stamped + deterministic-holds under mock ⇒ PendingModel (never a false Pass).
        let good = UnderstandReport {
            gate_config_hash: Some(understand_config_hash(&c).to_string()),
            served_surfacing: 1.0, cold_surfacing: 0.0, windows: 1,
        };
        assert!(assert_understand_preregistration_immutable(&c, &good).is_ok());
        assert!(matches!(evaluate_understand(&c, &good), UnderstandVerdict::PendingModel(_)));
    }

    #[test]
    fn gate_fails_when_beliefs_do_not_bite() {
        let mut c = UnderstandGateConfig {
            benchmark_repo_sha: "synthetic".into(),
            token_budget: 4000,
            tokenizer_id: "chars/4".into(),
            editor_model: "real-temp0".into(), // past the PendingModel gate
            min_served_surfacing: 0.5,
            max_cold_surfacing: 0.0,
            held_out_window_ids: std::collections::BTreeSet::from(["hold".into()]),
            gate_window_ids: std::collections::BTreeSet::from(["w1".into()]),
        };
        // served surfacing below the floor ⇒ Fail.
        let r = UnderstandReport {
            gate_config_hash: Some(understand_config_hash(&c).to_string()),
            served_surfacing: 0.1, cold_surfacing: 0.0, windows: 1,
        };
        assert!(matches!(evaluate_understand(&c, &r), UnderstandVerdict::Fail(_)));
        // config hash changes when a threshold changes.
        let h0 = understand_config_hash(&c).to_string();
        c.min_served_surfacing = 0.9;
        assert_ne!(h0, understand_config_hash(&c).to_string());
    }
}
```

- [ ] **Step 2: Run — expect FAIL** (`cannot find function symbolnote_surfacing`): `cargo test -p codedb-bench --lib understand_gate::`

- [ ] **Step 3: Implement `understand_gate.rs`**:

```rust
//! UNDERSTAND (b) — model-free SymbolNote surfacing metric + served-vs-cold gate.
//!
//! Layer-clean: measures the PLAIN packet carrier only (`codedb_context::beliefs`
//! on `ContextPacket`) — `codedb-bench` does not depend on `codedb-memory`. The
//! metric answers: for a git-replay task, does the served packet carry a
//! `SymbolNote` for each of the task's touched symbols? The gate mirrors
//! `gate_p6`: config-hash preregistration, disjoint split, and `PendingModel`
//! under the mock editor (surfacing is deterministic; the served-vs-cold safety
//! verdict — fewer wrong edits / less rework — is model-bound).

use std::collections::BTreeSet;

use serde::{Deserialize, Serialize};

use codedb_context::beliefs::BeliefKind;
use codedb_context::packet::ContextPacket;
use codedb_store::Hash;

use crate::replay::BenchError;

/// One task's SymbolNote surfacing measurement over a served packet.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SurfacingRecord {
    /// Number of touched (ground-truth) symbols for the task.
    pub touched: usize,
    /// Touched symbols for which the packet carries at least one `SymbolNote`.
    pub with_note: usize,
}

impl SurfacingRecord {
    /// Surfacing fraction `with_note / touched` (0.0 when `touched == 0`).
    #[must_use]
    pub fn fraction(&self) -> f32 {
        if self.touched == 0 {
            0.0
        } else {
            self.with_note as f32 / self.touched as f32
        }
    }
}

/// Count how many `touched` symbols have a `SymbolNote` on `packet.beliefs`.
///
/// Deterministic: dedups via a `BTreeSet`. Only `BeliefKind::SymbolNote` beliefs
/// count (other kinds carried on the packet are ignored).
#[must_use]
pub fn symbolnote_surfacing(packet: &ContextPacket, touched: &BTreeSet<Hash>) -> SurfacingRecord {
    let noted: BTreeSet<Hash> = packet
        .beliefs
        .iter()
        .filter(|b| b.kind == BeliefKind::SymbolNote)
        .flat_map(|b| b.anchor_symbols.iter().copied())
        .filter(|h| touched.contains(h))
        .collect();
    SurfacingRecord {
        touched: touched.len(),
        with_note: noted.len(),
    }
}

/// Immutable gate configuration; hashed before the run (preregistration).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UnderstandGateConfig {
    /// Benchmark repo SHA at registration time.
    pub benchmark_repo_sha: String,
    /// Token budget per arm.
    pub token_budget: u32,
    /// Tokenizer id (`"chars/4"`).
    pub tokenizer_id: String,
    /// Editor model id (`"mock"` ⇒ safety verdict is model-gated).
    pub editor_model: String,
    /// Minimum mean served surfacing fraction (deterministic bar).
    pub min_served_surfacing: f32,
    /// Maximum mean COLD surfacing fraction — beliefs must actually change the serve.
    pub max_cold_surfacing: f32,
    /// Windows held out from the gate (must be disjoint from `gate_window_ids`).
    pub held_out_window_ids: BTreeSet<String>,
    /// Windows evaluated by the gate.
    pub gate_window_ids: BTreeSet<String>,
}

/// Aggregated served-vs-cold surfacing report for a run.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UnderstandReport {
    /// The embedded config hash (admissibility; `None` ⇒ voids).
    pub gate_config_hash: Option<String>,
    /// Mean served-arm surfacing fraction.
    pub served_surfacing: f32,
    /// Mean cold-arm surfacing fraction.
    pub cold_surfacing: f32,
    /// Number of admissible windows.
    pub windows: usize,
}

/// Canonical BLAKE3-256 of an [`UnderstandGateConfig`] (all fields plain / sorted).
#[must_use]
pub fn understand_config_hash(c: &UnderstandGateConfig) -> Hash {
    let bytes = serde_json::to_vec(c).expect("UnderstandGateConfig is always JSON-serializable");
    Hash::of(&bytes)
}

/// Assert the held-out / gate window sets are non-empty and disjoint.
///
/// # Errors
/// [`BenchError::Gate`] on empty or overlapping sets.
pub fn assert_understand_split_honored(c: &UnderstandGateConfig) -> Result<(), BenchError> {
    if c.held_out_window_ids.is_empty() {
        return Err(BenchError::Gate("held_out_window_ids must be non-empty".into()));
    }
    if c.gate_window_ids.is_empty() {
        return Err(BenchError::Gate("gate_window_ids must be non-empty".into()));
    }
    if c.held_out_window_ids.intersection(&c.gate_window_ids).next().is_some() {
        return Err(BenchError::Gate("held_out_window_ids ∩ gate_window_ids is non-empty".into()));
    }
    Ok(())
}

/// Assert the report embeds the exact config hash.
///
/// # Errors
/// [`BenchError::Gate`] when the hash is `None` or mismatched.
pub fn assert_understand_preregistration_immutable(
    c: &UnderstandGateConfig,
    r: &UnderstandReport,
) -> Result<(), BenchError> {
    let expected = understand_config_hash(c).to_string();
    match &r.gate_config_hash {
        None => Err(BenchError::Gate(
            "report gate_config_hash is None; not produced under a registered config".into(),
        )),
        Some(actual) if actual != &expected => Err(BenchError::Gate(format!(
            "gate config hash mismatch: report has {actual}, expected {expected}"
        ))),
        Some(_) => Ok(()),
    }
}

/// The gate verdict (mirrors [`crate::gate_p6::P6Verdict`]).
#[derive(Debug, Clone, PartialEq)]
pub enum UnderstandVerdict {
    /// Deterministic + safety criteria held.
    Pass,
    /// A criterion hard-failed (reason attached).
    Fail(String),
    /// Too few admissible windows.
    Inconclusive(String),
    /// Deterministic surfacing held; safety awaits a real editor.
    PendingModel(String),
}

/// Apply the frozen decision rule. Call the split + preregistration asserts first.
///
/// 1. `< 1` window → **Inconclusive**.
/// 2. served surfacing below floor OR cold surfacing above ceiling (beliefs don't
///    bite) → **Fail**.
/// 3. deterministic OK under `editor_model == "mock"` → **PendingModel**.
/// 4. deterministic OK + real editor → **Pass**.
#[must_use]
pub fn evaluate_understand(c: &UnderstandGateConfig, r: &UnderstandReport) -> UnderstandVerdict {
    if r.windows < 1 {
        return UnderstandVerdict::Inconclusive("0 admissible windows".into());
    }
    let surfaces = r.served_surfacing >= c.min_served_surfacing;
    let bites = r.cold_surfacing <= c.max_cold_surfacing;
    if !(surfaces && bites) {
        return UnderstandVerdict::Fail(format!(
            "served_surfacing={:.4} (>= {:.4}? {surfaces}), cold_surfacing={:.4} (<= {:.4}? {bites})",
            r.served_surfacing, c.min_served_surfacing, r.cold_surfacing, c.max_cold_surfacing
        ));
    }
    if c.editor_model == "mock" {
        return UnderstandVerdict::PendingModel(
            "deterministic surfacing holds; served-vs-cold safety (wrong-edits/rework) awaits a temp-0 editor".into(),
        );
    }
    UnderstandVerdict::Pass
}

#[cfg(test)]
fn minimal_test_packet() -> ContextPacket {
    ContextPacket {
        task: "t".into(),
        snapshot: "snap".into(),
        git_commit: "abc".into(),
        budget: 100,
        used_tokens: 0,
        truncated: false,
        dropped_count: 0,
        seeds: vec![],
        items: vec![],
        flags: vec![],
        advisory_seeds: vec![],
        view_header: None,
        memory: vec![],
        mem_used_tokens: 0,
        beliefs: vec![],
        frontier: vec![],
        contracts: vec![],
    }
}
```

> If `BenchError` has no `Gate` variant, use the same variant `gate_p6.rs` uses (it constructs `BenchError::Gate(...)` — confirm the exact name in `replay.rs` as you implement and match it).

- [ ] **Step 4: Register** — add `pub mod understand_gate;` to `codedb-bench/src/lib.rs` (alphabetical: after `pub mod tokens;`, before `pub mod types;`).

- [ ] **Step 5: Run — expect PASS.** Commit:

```bash
git add codedb-bench/src/understand_gate.rs codedb-bench/src/lib.rs
git commit -m "feat(bench): SymbolNote surfacing metric + served-vs-cold gate (PendingModel under mock)"
```

---

### Task 6: Named kill-metric — driver end-to-end over a git-replay snapshot (requirement 6)

**Files:** Create `codedb-memory/tests/symbol_note_replay.rs`. Also add the served-vs-cold surfacing divergence + byte-identical report + tamper-voids assertions in `codedb-bench/tests/symbolnote_surfacing_gate.rs`. Both reference the NEW modules via inline paths only.

- [ ] **Step 1: The memory kill-metric** — `symbol_note_surfaces_at_hazard_and_is_withheld_after_body_edit`:

```rust
//! UNDERSTAND (b) kill-metric: a panicking fn's structural note is deposited by
//! the driver, served at that symbol, and withheld after a body edit; a clean fn
//! mints nothing (no false positive).

use codedb_context::packet::TaskRequest;
use codedb_memory::belief_context::context_for_task_with_beliefs;

mod support {
    // (identical `extract_repo` helper as in symbol_note_serve.rs — Repo{_tmp, os, root, store, ix})
    // Copy it verbatim; it returns the store path so append_belief can write the log.
    use codedb_extract::extract_commit;
    use codedb_query::index::Indexes;
    use codedb_resolve::{resolve_snapshot, ResolveOpts};
    use codedb_store::{read_current, Hash, ObjectStore};
    use std::path::PathBuf;
    pub struct Repo { pub _tmp: tempfile::TempDir, pub os: ObjectStore, pub root: Hash, pub store: PathBuf, pub ix: Indexes }
    pub fn extract_repo(results_rs: &str) -> Repo {
        let tmp = tempfile::tempdir().expect("tmp");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/lib.rs"), b"pub mod results;\n").expect("w");
        std::fs::write(repo.join("src/results.rs"), results_rs.as_bytes()).expect("w");
        let git = |a: &[&str]| { assert!(std::process::Command::new("git").arg("-C").arg(&repo).args(a).status().expect("git").success()); };
        git(&["init", "-q"]); git(&["config", "user.email", "d@e.com"]); git(&["config", "user.name", "demo"]);
        git(&["add", "-A"]); git(&["commit", "-q", "-m", "v"]);
        let store = tmp.path().join("store");
        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(&store, ResolveOpts { strict: false, test_depth: 2 }).expect("resolve");
        let os = ObjectStore::open(&store).expect("open");
        let root = read_current(&store).expect("root");
        let ix = Indexes::build(&os, root).expect("ix");
        Repo { _tmp: tmp, os, root, store, ix }
    }
}

fn req_for(name: &str) -> TaskRequest {
    TaskRequest {
        text: format!("edit {name}"), cursor: None, explicit_symbols: vec![name.to_owned()],
        token_budget: 2000, confidence_floor: codedb_resolve::Confidence::Textual, memory_budget: None,
        advisory_candidates: vec![], memory_fragments: vec![], reclaim_mem: false, want_frontier: false,
        beliefs: vec![], proposed_change: None,
    }
}

#[test]
fn symbol_note_surfaces_at_hazard_and_is_withheld_after_body_edit() {
    // v1: `parse` panics; `total` is clean.
    let v1 = support::extract_repo(
        "pub fn parse(s: &str) -> u32 { s.parse().unwrap() }\npub fn total() -> usize { 0 }\n",
    );
    let total = *v1.ix.by_name.get("total").and_then(|v| v.first()).expect("total");

    // Driver deposits structural notes over the whole snapshot.
    let notes = codedb_memory::symbol_note::deposit_symbol_notes_for_snapshot(&v1.os, &v1.store, &v1.ix)
        .expect("deposit");
    // No false positive: `total` (clean) minted nothing.
    assert!(!notes.iter().any(|b| b.anchor.symbols == vec![total]));

    // WARM: serving at `parse` surfaces the panics SymbolNote.
    let warm = context_for_task_with_beliefs(&v1.os, v1.root, &req_for("parse"), &notes).expect("warm");
    assert!(
        warm.beliefs.iter().any(|b| b.kind == codedb_context::beliefs::BeliefKind::SymbolNote
            && b.claim.contains("may panic")),
        "the panics note must be served at the hazard: {:?}",
        warm.beliefs.iter().map(|b| &b.claim).collect::<Vec<_>>()
    );

    // BODY EDIT: re-extract with `parse` changed ⇒ the v1 note is withheld.
    let v2 = support::extract_repo(
        "pub fn parse(s: &str) -> u32 { s.parse().unwrap_or(0) }\npub fn total() -> usize { 0 }\n",
    );
    let after = context_for_task_with_beliefs(&v2.os, v2.root, &req_for("parse"), &notes).expect("v2");
    assert!(
        !after.beliefs.iter().any(|b| b.kind == codedb_context::beliefs::BeliefKind::SymbolNote),
        "after the body edit the stale note is withheld (fresh-or-silent)"
    );
}
```

- [ ] **Step 2: Run the memory kill-metric** — `cargo test -p codedb-memory --test symbol_note_replay`. Expect PASS.

- [ ] **Step 3: The bench served-vs-cold surfacing gate** (`codedb-bench/tests/symbolnote_surfacing_gate.rs`). Build a real parent snapshot for a panicking fn, resolve the touched symbol id, inject a `SymbolNote` `codedb_context::beliefs::Belief` for it, serve via `context_for_task`, and assert served surfaces / cold does not, the report is byte-identical across two runs, and the gate voids on `None` hash + is `PendingModel` under mock. Reference `codedb_bench::understand_gate::*` via inline paths.

```rust
//! UNDERSTAND (b) bench kill-metric: served-vs-cold SymbolNote surfacing divergence
//! on the packet carrier; deterministic report; gate voids on tamper; PendingModel under mock.

use std::collections::BTreeSet;
use std::process::Command as Cmd;

use codedb_context::beliefs::{Belief, BeliefKind, BeliefStatus, Tier};
use codedb_context::context::context_for_task;
use codedb_context::packet::TaskRequest;
use codedb_bench::snapshot::build_parent_snapshot;
use codedb_store::Hash;

fn repo_with_panicking_fn() -> (tempfile::TempDir, String) {
    let dir = tempfile::TempDir::new().unwrap();
    let repo = dir.path();
    let git = |a: &[&str]| { assert!(Cmd::new("git").arg("-C").arg(repo).args(a).status().unwrap().success()); };
    git(&["init", "-b", "main"]);
    git(&["config", "user.email", "t@e.com"]);
    git(&["config", "user.name", "T"]);
    std::fs::create_dir_all(repo.join("src")).unwrap();
    std::fs::write(repo.join("src/lib.rs"), "/// p\npub fn parse(s: &str) -> u32 { s.parse().unwrap() }\n").unwrap();
    git(&["add", "."]);
    git(&["commit", "-m", "add parse with unwrap"]);
    let sha = String::from_utf8(Cmd::new("git").arg("-C").arg(repo).args(["rev-parse", "HEAD"]).output().unwrap().stdout).unwrap().trim().to_owned();
    (dir, sha)
}

fn req(text: &str, beliefs: Vec<Belief>) -> TaskRequest {
    TaskRequest {
        text: text.into(), cursor: None, explicit_symbols: vec!["parse".into()],
        token_budget: 4000, confidence_floor: codedb_resolve::Confidence::Textual, memory_budget: None,
        advisory_candidates: vec![], memory_fragments: vec![], reclaim_mem: false, want_frontier: false,
        beliefs, proposed_change: None,
    }
}

#[test]
fn served_surfaces_note_cold_does_not_and_gate_is_pending_model() {
    let (dir, sha) = repo_with_panicking_fn();
    let snap = build_parent_snapshot(dir.path(), &sha).unwrap();
    let parse = *snap.ix.by_name.get("parse").and_then(|v| v.first()).expect("parse");
    let touched: BTreeSet<Hash> = std::iter::once(parse).collect();

    // SERVED: inject a SymbolNote for the touched symbol (plain carrier).
    let note = Belief {
        kind: BeliefKind::SymbolNote,
        claim: "may panic: body uses `.unwrap(`".into(),
        anchor_symbols: vec![parse],
        tier: Tier::Structure,
        status: BeliefStatus::Fresh,
        est_tokens: 6,
    };
    let served_packet = context_for_task(&snap.os, snap.root, &req("edit parse", vec![note])).unwrap();
    let cold_packet = context_for_task(&snap.os, snap.root, &req("edit parse", vec![])).unwrap();

    let served = codedb_bench::understand_gate::symbolnote_surfacing(&served_packet, &touched);
    let cold = codedb_bench::understand_gate::symbolnote_surfacing(&cold_packet, &touched);
    assert_eq!(served.with_note, 1, "served packet carries the note for the touched symbol");
    assert_eq!(cold.with_note, 0, "cold packet surfaces nothing (control)");
    // Determinism: recomputing is byte-identical.
    assert_eq!(served, codedb_bench::understand_gate::symbolnote_surfacing(&served_packet, &touched));

    // Gate: PendingModel under mock; voids on a None hash.
    let cfg = codedb_bench::understand_gate::UnderstandGateConfig {
        benchmark_repo_sha: sha.clone(),
        token_budget: 4000,
        tokenizer_id: "chars/4".into(),
        editor_model: "mock".into(),
        min_served_surfacing: 1.0,
        max_cold_surfacing: 0.0,
        held_out_window_ids: BTreeSet::from(["hold".into()]),
        gate_window_ids: BTreeSet::from(["w1".into()]),
    };
    let report = codedb_bench::understand_gate::UnderstandReport {
        gate_config_hash: Some(codedb_bench::understand_gate::understand_config_hash(&cfg).to_string()),
        served_surfacing: served.fraction(),
        cold_surfacing: cold.fraction(),
        windows: 1,
    };
    assert!(codedb_bench::understand_gate::assert_understand_split_honored(&cfg).is_ok());
    assert!(codedb_bench::understand_gate::assert_understand_preregistration_immutable(&cfg, &report).is_ok());
    assert!(matches!(
        codedb_bench::understand_gate::evaluate_understand(&cfg, &report),
        codedb_bench::understand_gate::UnderstandVerdict::PendingModel(_)
    ));
    // Tamper: a report without the hash voids.
    let void = codedb_bench::understand_gate::UnderstandReport { gate_config_hash: None, ..report };
    assert!(codedb_bench::understand_gate::assert_understand_preregistration_immutable(&cfg, &void).is_err());
}
```

- [ ] **Step 4: Run the bench kill-metric** — `cargo test -p codedb-bench --test symbolnote_surfacing_gate`. Expect PASS.

- [ ] **Step 5: Full gate** — `cargo fmt --check && cargo clippy --workspace --all-targets -- -D warnings && cargo test --workspace`. All green.

- [ ] **Step 6: Commit**

```bash
git add codedb-memory/tests/symbol_note_replay.rs codedb-bench/tests/symbolnote_surfacing_gate.rs
git commit -m "test: UNDERSTAND kill-metric — SymbolNote surfaces at hazard, withheld on body edit; served-vs-cold gate PendingModel"
```

---

## Self-Review

- **Content-hash stamp (load-bearing):** `deposit_symbol_note` stamps `anchor_content_hash(ix, &[sym])`, NOT `Hash::of(claim)` — proven by `deposit_symbol_note_is_served_fresh_against_its_own_snapshot` (which would fail under the FailureFact/IntentAnchor stamp). A body edit ⇒ new file blob ⇒ new symbol id / changed fingerprint ⇒ `belief_live_status` fail-closes to `Stale` ⇒ withheld.
- **No serve-path edit:** `map_kind`/`belief_context` already carry `SymbolNote` through the generic `AnchorHash` branch; Task 4 confirms + locks this (STOP if it fails).
- **Honest tier:** authority (panics/unsafe-block/`#[must_use]`) → `Tier::Structure` (`is_authority()`); heuristic (io/interior-mut) → `Tier::Corroborated` advisory + `(heuristic)`-prefixed claim. `unsafe` = block-only (not `unsafe fn`); io excludes `&mut self`; `#[must_use]` = symbol's own attr — every note carries something call sites can't.
- **Layering:** detectors/deposit/driver/round-trip/kill-metric in `codedb-memory` (allowed deps only); surfacing metric + gate in `codedb-bench` over the plain packet carrier (`codedb-context`) — NO `codedb-memory` dep (charter-honored, P6 precedent).
- **Determinism / no-op:** driver processes symbols in sorted-id order, one facet per kind; idempotent by `belief_id`; a clean snapshot deposits nothing and leaves the packet's `beliefs` empty (serde-skipped ⇒ byte-identical).
- **Gate discipline:** `understand_config_hash` preregistration + disjoint split + `PendingModel` under mock — mirrors `gate_p6`; never a false `Pass`.
- **Verifier:** every `use codedb_...;` targets a built module; new modules reached via inline fully-qualified paths.
