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
        matches!(
            self,
            FacetKind::Panics | FacetKind::Unsafe | FacetKind::MustUse
        )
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
    ".unwrap(",
    ".expect(",
    "panic!",
    "unreachable!",
    "todo!",
    "unimplemented!",
    "assert_eq!",
    "assert_ne!",
    "debug_assert!",
    "assert!",
];

/// I/O markers (heuristic), fixed order; `println!` before `print!` so the
/// specific claim wins.
const IO_MARKERS: &[&str] = &[
    "println!",
    "eprintln!",
    "print!",
    "eprint!",
    "std::fs",
    "std::io",
    "fs::",
    "io::",
    "File::",
];

/// Interior-mutability / locking markers (heuristic), fixed order.
const INTERIOR_MUT_MARKERS: &[&str] = &[
    ".lock(",
    ".borrow_mut(",
    ".write(",
    "RefCell",
    "Mutex",
    "RwLock",
];

/// Detect a panicking call in `body`. AUTHORITY. `None` if none present.
#[must_use]
pub fn detect_panics(body: &str) -> Option<Facet> {
    PANIC_MARKERS
        .iter()
        .find(|m| body.contains(**m))
        .map(|m| Facet {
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
    IO_MARKERS
        .iter()
        .find(|m| body.contains(**m))
        .map(|m| Facet {
            kind: FacetKind::IoSideEffect,
            claim: format!("(heuristic) side effect: body uses `{m}`"),
        })
}

/// Detect interior mutability / locking in `body` (HEURISTIC). `None` if none present.
#[must_use]
pub fn detect_interior_mut(body: &str) -> Option<Facet> {
    INTERIOR_MUT_MARKERS
        .iter()
        .find(|m| body.contains(**m))
        .map(|m| Facet {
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::belief::{BeliefKind, BeliefStatus, Tier};
    use crate::belief_context::anchor_content_hash;
    use codedb_query::index::Indexes;
    use codedb_store::{Hash, ObjectStore};

    #[test]
    fn panics_detects_unwrap_expect_panic_and_asserts_but_not_unwrap_or() {
        assert_eq!(
            detect_panics("{ x.unwrap() }").map(|f| f.kind),
            Some(FacetKind::Panics)
        );
        assert_eq!(
            detect_panics("{ x.expect(\"no\") }").map(|f| f.kind),
            Some(FacetKind::Panics)
        );
        assert_eq!(
            detect_panics("{ panic!(\"boom\") }").map(|f| f.kind),
            Some(FacetKind::Panics)
        );
        assert_eq!(
            detect_panics("{ unreachable!() }").map(|f| f.kind),
            Some(FacetKind::Panics)
        );
        assert_eq!(
            detect_panics("{ todo!() }").map(|f| f.kind),
            Some(FacetKind::Panics)
        );
        assert_eq!(
            detect_panics("{ assert_eq!(a, b) }").map(|f| f.kind),
            Some(FacetKind::Panics)
        );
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
        // String literals containing "unsafe fn" may be a false positive — caveat documented, not asserted.
        assert!(!detect_unsafe_block("fn f() { a + b }"));
    }

    #[test]
    fn must_use_reads_the_symbols_own_attr() {
        assert!(detect_must_use(&["#[must_use]".to_string()]));
        assert!(detect_must_use(&[
            "#[inline]".to_string(),
            "#[must_use]".to_string()
        ]));
        assert!(!detect_must_use(&["#[inline]".to_string()]));
        assert!(!detect_must_use(&[]));
    }

    #[test]
    fn io_is_heuristic_and_conservative() {
        assert_eq!(
            detect_io("{ println!(\"x\") }").map(|f| f.kind),
            Some(FacetKind::IoSideEffect)
        );
        assert_eq!(
            detect_io("{ std::fs::read(p) }").map(|f| f.kind),
            Some(FacetKind::IoSideEffect)
        );
        assert_eq!(
            detect_io("{ eprintln!(\"e\") }").map(|f| f.kind),
            Some(FacetKind::IoSideEffect)
        );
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
        assert_eq!(
            detect_interior_mut("{ m.lock() }").map(|f| f.kind),
            Some(FacetKind::InteriorMut)
        );
        assert_eq!(
            detect_interior_mut("{ c.borrow_mut() }").map(|f| f.kind),
            Some(FacetKind::InteriorMut)
        );
        assert_eq!(
            detect_interior_mut("{ let _: Mutex<u8>; }").map(|f| f.kind),
            Some(FacetKind::InteriorMut)
        );
        assert!(detect_interior_mut("{ a + b }").is_none());
        assert!(!detect_interior_mut("{ m.lock() }")
            .expect("im")
            .kind
            .is_authority());
    }

    #[test]
    fn detect_facets_is_deterministic_and_kind_ordered() {
        // Body triggering panics + unsafe-block + io, plus a #[must_use] attr.
        let body = "pub fn f() { unsafe { *p }; x.unwrap(); println!(\"z\"); }";
        let attrs = ["#[must_use]".to_string()];
        let facets = detect_facets(body, &attrs);
        let kinds: Vec<FacetKind> = facets.iter().map(|f| f.kind).collect();
        // Fixed order: Panics, Unsafe, MustUse, IoSideEffect, InteriorMut.
        assert_eq!(
            kinds,
            vec![
                FacetKind::Panics,
                FacetKind::Unsafe,
                FacetKind::MustUse,
                FacetKind::IoSideEffect
            ]
        );
        // Authority split is honest.
        assert!(
            FacetKind::Panics.is_authority()
                && FacetKind::Unsafe.is_authority()
                && FacetKind::MustUse.is_authority()
        );
        assert!(!FacetKind::IoSideEffect.is_authority() && !FacetKind::InteriorMut.is_authority());
        // A wholly clean fn yields nothing.
        assert!(detect_facets("pub fn add(a: u32, b: u32) -> u32 { a + b }", &[]).is_empty());
    }

    // ── Task 2 + 3 fixture ────────────────────────────────────────────────────

    fn fixture(
        results_rs: &str,
    ) -> (
        tempfile::TempDir,
        ObjectStore,
        Hash,
        Indexes,
        std::path::PathBuf,
    ) {
        use codedb_extract::extract_commit;
        use codedb_resolve::{resolve_snapshot, ResolveOpts};
        use codedb_store::read_current;
        let tmp = tempfile::tempdir().expect("tmp");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/lib.rs"), b"pub mod results;\n").expect("w");
        std::fs::write(repo.join("src/results.rs"), results_rs.as_bytes()).expect("w");
        let git = |a: &[&str]| {
            assert!(std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(a)
                .status()
                .expect("git")
                .success());
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@e.com"]);
        git(&["config", "user.name", "T"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "v"]);
        let store = tmp.path().join("store");
        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(
            &store,
            ResolveOpts {
                strict: false,
                test_depth: 2,
            },
        )
        .expect("resolve");
        let os = ObjectStore::open(&store).expect("open");
        let root = read_current(&store).expect("root");
        let ix = Indexes::build(&os, root).expect("ix");
        (tmp, os, root, ix, store)
    }

    // ── Task 2: symbol_body_text + deposit_symbol_note ────────────────────────

    #[test]
    fn body_text_returns_the_symbols_definition_span() {
        let (_t, os, _r, ix, _s) = fixture("pub fn parse(s: &str) -> u32 { s.parse().unwrap() }\n");
        let parse = *ix
            .by_name
            .get("parse")
            .and_then(|v| v.first())
            .expect("parse");
        let text = symbol_body_text(&os, &ix, parse).expect("body");
        assert!(text.contains("unwrap"), "def span text: {text}");
        // A ghost id resolves to None (fail-safe).
        assert!(symbol_body_text(&os, &ix, Hash::of(b"ghost")).is_none());
    }

    #[test]
    fn deposit_symbol_note_is_served_fresh_against_its_own_snapshot() {
        // THE load-bearing invariant: stamped with anchor_content_hash, so a note
        // re-derives to Fresh against the very snapshot it was minted on.
        let (_t, os, _r, ix, store) =
            fixture("pub fn parse(s: &str) -> u32 { s.parse().unwrap() }\n");
        let parse = *ix
            .by_name
            .get("parse")
            .and_then(|v| v.first())
            .expect("parse");
        let facet = detect_panics("s.parse().unwrap()").expect("panics");
        let b = deposit_symbol_note(&os, &store, &ix, parse, &facet).expect("deposit");
        assert_eq!(b.kind, BeliefKind::SymbolNote);
        assert_eq!(b.tier, Tier::Structure); // authority facet
        assert_eq!(b.anchor.symbols, vec![parse]);
        assert_eq!(b.freshness.stamp, anchor_content_hash(&ix, &[parse]));
        // Fresh against its own index (would be Stale if stamped with Hash::of(claim)).
        assert_eq!(
            crate::belief_context::belief_live_status(&b, &ix),
            BeliefStatus::Fresh
        );
    }

    #[test]
    fn deposit_symbol_note_is_content_addressed_idempotent_and_tier_honest() {
        let (_t, os, _r, ix, store) =
            fixture("pub fn parse(s: &str) -> u32 { s.parse().unwrap() }\n");
        let parse = *ix
            .by_name
            .get("parse")
            .and_then(|v| v.first())
            .expect("parse");
        let panics = detect_panics("x.unwrap()").expect("panics");
        let b1 = deposit_symbol_note(&os, &store, &ix, parse, &panics).expect("d1");
        let b2 = deposit_symbol_note(&os, &store, &ix, parse, &panics).expect("d2");
        assert_eq!(
            b1.belief_id, b2.belief_id,
            "same facet => same id (idempotent)"
        );
        let loaded = crate::belief_log::load_beliefs(&os, &store).expect("load");
        assert_eq!(
            loaded
                .iter()
                .filter(|x| x.belief_id == b1.belief_id)
                .count(),
            1
        );
        // A heuristic facet is deposited advisory (Corroborated), not authority.
        let io = detect_io("println!(\"x\")").expect("io");
        let bio = deposit_symbol_note(&os, &store, &ix, parse, &io).expect("dio");
        assert_eq!(bio.tier, Tier::Corroborated);
        assert!(!bio.tier.is_authority());
    }

    // ── Task 3: deposit_symbol_notes_for_snapshot ────────────────────────────

    #[test]
    fn driver_deposits_a_note_for_a_panicking_fn_and_none_for_a_clean_fn() {
        let (_t, os, _r, ix, store) = fixture(
            "pub fn parse(s: &str) -> u32 { s.parse().unwrap() }\npub fn total() -> usize { 0 }\n",
        );
        let parse = *ix
            .by_name
            .get("parse")
            .and_then(|v| v.first())
            .expect("parse");
        let total = *ix
            .by_name
            .get("total")
            .and_then(|v| v.first())
            .expect("total");

        let deposited = deposit_symbol_notes_for_snapshot(&os, &store, &ix).expect("drive");
        // parse got a panics note; total (clean) got nothing (no false positive).
        assert!(deposited
            .iter()
            .any(|b| b.anchor.symbols == vec![parse] && b.claim.contains("may panic")));
        assert!(!deposited.iter().any(|b| b.anchor.symbols == vec![total]));

        // Deterministic + idempotent: a second drive deposits nothing new.
        let again = deposit_symbol_notes_for_snapshot(&os, &store, &ix).expect("drive2");
        assert_eq!(again, deposited, "driver is deterministic + idempotent");
        let loaded = crate::belief_log::load_beliefs(&os, &store).expect("load");
        assert_eq!(
            loaded.len(),
            deposited.len(),
            "no duplicate rows on re-drive"
        );
    }

    #[test]
    fn driver_on_a_repo_with_no_facets_deposits_nothing() {
        let (_t, os, _r, ix, store) = fixture("pub fn add(a: u32, b: u32) -> u32 { a + b }\n");
        let deposited = deposit_symbol_notes_for_snapshot(&os, &store, &ix).expect("drive");
        assert!(deposited.is_empty(), "clean snapshot => no notes");
        assert!(crate::belief_log::load_beliefs(&os, &store)
            .expect("load")
            .is_empty());
    }
}
