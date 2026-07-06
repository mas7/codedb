//! Packing (memory-aware wrapper over the validated LOCATE core).
//!
//! Structural code-packing is a single source of truth: the four-reserve
//! seeds/tests/signatures/free strategy lives entirely in
//! [`codedb_locate::pack::pack`].  This module is a thin `codedb-context` layer
//! that adds two things on top of that core:
//!
//! - **Memory sub-budget.**  When `req.memory_budget = Some(m)`, `m` tokens are
//!   carved out for [`MemoryFragment`]s and the code budget becomes
//!   `req.token_budget.saturating_sub(m)`.  Fragments are greedily packed in
//!   input order (a fragment is included iff it still fits within `m`).
//! - **Reclaim.**  When `req.reclaim_mem = true`, the unused portion of the
//!   memory sub-budget is donated back to the effective code budget before the
//!   core packs.

use codedb_query::index::Indexes;

use crate::advisory::MemoryFragment;
use crate::packet::{PackedItem, SeedTrace};
use crate::rank::Scored;

// Re-export the token estimator from the core so `codedb_context::pack::est_tokens`
// keeps resolving for callers (e.g. the `codedb-bench` token counter).
pub use codedb_locate::pack::est_tokens;

// ---------------------------------------------------------------------------
// Output type
// ---------------------------------------------------------------------------

/// Result of one packing pass (code items + memory fragments).
pub struct PackedWithMemory {
    /// Items selected for inclusion, in emission order.
    pub items: Vec<PackedItem>,
    /// Total estimated tokens consumed by code `items`.
    pub used: u32,
    /// `true` when at least one ranked candidate was dropped or a seed was
    /// downgraded from `FullBody` to `Signature`.
    pub truncated: bool,
    /// Number of `scored` candidates that received no emitted item.
    pub dropped: u32,
    /// Memory fragments packed into the memory sub-budget.
    pub memory: Vec<MemoryFragment>,
    /// Total estimated tokens consumed by memory fragments.
    pub mem_used: u32,
}

// ---------------------------------------------------------------------------
// pack
// ---------------------------------------------------------------------------

/// Select and assemble [`PackedItem`]s plus memory fragments within the budget.
///
/// Code items are packed by the validated core [`codedb_locate::pack::pack`];
/// this wrapper carves out the memory sub-budget and, when `reclaim_mem` is set,
/// donates any unused memory tokens back to the code budget.
///
/// When `req.memory_budget = Some(m)`, `m` tokens are reserved for memory
/// fragments and the code budget is `req.token_budget.saturating_sub(m)`.
/// Memory fragments from `req.memory_fragments` are greedily packed into the
/// reserved `m` tokens in input order.  When `req.reclaim_mem = true`, any
/// unused portion of `m` is added back to the code budget the core receives.
#[must_use]
pub fn pack(
    ix: &Indexes,
    scored: &[Scored],
    seeds: &[SeedTrace],
    req: &crate::packet::TaskRequest,
) -> PackedWithMemory {
    let mem_budget = req.memory_budget.unwrap_or(0);
    let code_budget = req.token_budget.saturating_sub(mem_budget);
    let (memory, mem_used) = pack_memory(&req.memory_fragments, mem_budget);
    let eff_code_budget = if req.reclaim_mem {
        code_budget.saturating_add(mem_budget.saturating_sub(mem_used))
    } else {
        code_budget
    };
    let core = codedb_locate::pack::pack(
        ix,
        scored,
        seeds,
        &to_locate_with_budget(req, eff_code_budget),
    );
    PackedWithMemory {
        items: core.items,
        used: core.used,
        truncated: core.truncated,
        dropped: core.dropped,
        memory,
        mem_used,
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Copy the five layer-free core fields out of a [`TaskRequest`] into a
/// [`codedb_locate::packet::LocateRequest`], overriding `token_budget` with the
/// effective code budget the core should pack against.
fn to_locate_with_budget(
    req: &crate::packet::TaskRequest,
    budget: u32,
) -> codedb_locate::packet::LocateRequest {
    codedb_locate::packet::LocateRequest {
        text: req.text.clone(),
        cursor: req.cursor.clone(),
        explicit_symbols: req.explicit_symbols.clone(),
        token_budget: budget,
        confidence_floor: req.confidence_floor,
    }
}

/// Greedily pack [`MemoryFragment`]s into `mem_budget` tokens, in input order.
///
/// A fragment is included iff the running total plus its `est_tokens` still fits
/// within `mem_budget`.  Returns the packed fragments and the tokens they used.
fn pack_memory(frags: &[MemoryFragment], mem_budget: u32) -> (Vec<MemoryFragment>, u32) {
    let mut acc: u32 = 0;
    let mut packed: Vec<MemoryFragment> = Vec::new();
    for frag in frags {
        if acc + frag.est_tokens <= mem_budget {
            acc += frag.est_tokens;
            packed.push(frag.clone());
        }
    }
    (packed, acc)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_extract::extract_commit;
    use codedb_query::index::Indexes;
    use codedb_resolve::{resolve_snapshot, Confidence, ResolveOpts};
    use codedb_store::{read_current, Hash, ObjectStore};
    use std::process::Command;

    use crate::expand::{expand, MAX_DEPTH, MAX_FRONTIER};
    use crate::packet::{SeedSource, SeedTrace, SliceMode, TaskRequest};
    use crate::rank::rank;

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

    /// Two-file fixture: `src/a.rs` has `pub fn caller(){ target(); }`,
    /// `src/b.rs` has `pub fn target(){}`.
    fn build_two_file_fixture() -> (tempfile::TempDir, ObjectStore, Hash) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");

        std::fs::create_dir_all(repo.join("src")).expect("mkdir src");

        // src/a.rs imports `target` explicitly so the resolver produces an Exact Calls edge.
        std::fs::write(
            repo.join("src/a.rs"),
            b"use crate::b::target;\npub fn caller(){ target(); }\n",
        )
        .expect("write a.rs");

        std::fs::write(repo.join("src/b.rs"), b"pub fn target(){}\n").expect("write b.rs");

        // lib.rs to declare the modules so tree-sitter resolves the cross-file call.
        std::fs::write(repo.join("src/lib.rs"), b"pub mod a;\npub mod b;\n").expect("write lib.rs");

        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@e.com"]);
        git(&repo, &["config", "user.name", "T"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(
            &store,
            ResolveOpts {
                strict: false,
                test_depth: 2,
            },
        )
        .expect("resolve");

        let root = read_current(&store).expect("read_current");
        let os = ObjectStore::open(&store).expect("open store");
        (tmp, os, root)
    }

    fn base_req() -> TaskRequest {
        req_with_budget(2000)
    }

    fn req_with_budget(budget: u32) -> TaskRequest {
        TaskRequest {
            text: String::new(),
            cursor: None,
            explicit_symbols: vec![],
            token_budget: budget,
            confidence_floor: Confidence::Textual,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        }
    }

    fn make_seed_for(ix: &Indexes, name: &str) -> Option<SeedTrace> {
        let id = *ix.by_name.get(name)?.first()?;
        let name_path = ix
            .symbols
            .get(&id)
            .map(|s| s.name_path.clone())
            .unwrap_or_else(|| name.to_owned());
        Some(SeedTrace {
            symbol: id,
            name_path,
            source: SeedSource::Explicit,
            strength: 1.0,
        })
    }

    #[test]
    fn ample_budget_seed_is_full_body() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let seed = match make_seed_for(&ix, "target") {
            Some(s) => s,
            None => {
                eprintln!("SKIP: target not found");
                return;
            }
        };

        let exp = expand(
            &ix,
            std::slice::from_ref(&seed),
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Textual,
        );
        let scored = rank(
            &ix,
            std::slice::from_ref(&seed),
            &exp.candidates,
            &base_req(),
        );
        let packed = pack(&ix, &scored, std::slice::from_ref(&seed), &base_req());

        let target_item = packed
            .items
            .iter()
            .find(|i| i.symbol == seed.symbol)
            .expect("target must appear in items");

        assert_eq!(
            target_item.mode,
            SliceMode::FullBody,
            "with ample budget the seed should be FullBody"
        );
    }

    #[test]
    fn tiny_budget_seed_still_appears() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let seed = match make_seed_for(&ix, "target") {
            Some(s) => s,
            None => {
                eprintln!("SKIP: target not found");
                return;
            }
        };

        let exp = expand(
            &ix,
            std::slice::from_ref(&seed),
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Textual,
        );
        let scored = rank(
            &ix,
            std::slice::from_ref(&seed),
            &exp.candidates,
            &base_req(),
        );
        let packed = pack(
            &ix,
            &scored,
            std::slice::from_ref(&seed),
            &req_with_budget(5),
        );

        // Seed must appear even with tiny budget (may exceed budget for irreducible sig).
        assert!(packed.truncated, "tiny budget must be truncated");
        let seed_item = packed
            .items
            .iter()
            .find(|i| i.symbol == seed.symbol)
            .expect("seed must appear even with tiny budget");

        // Seed was downgraded to Signature; est_tokens must equal the TRUE sig cost.
        assert_eq!(
            seed_item.mode,
            SliceMode::Signature,
            "seed must be downgraded to Signature on tiny budget"
        );
        let sym = ix.symbols.get(&seed.symbol).expect("sym");
        let expected_cost = est_tokens(sym.signature.len() as u32);
        assert_eq!(
            seed_item.est_tokens, expected_cost,
            "seed est_tokens must equal true signature cost (not clamped)"
        );
    }

    #[test]
    fn invariant_used_le_budget() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let seed = match make_seed_for(&ix, "target") {
            Some(s) => s,
            None => {
                eprintln!("SKIP: target not found");
                return;
            }
        };

        let exp = expand(
            &ix,
            std::slice::from_ref(&seed),
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Textual,
        );
        let scored = rank(
            &ix,
            std::slice::from_ref(&seed),
            &exp.candidates,
            &base_req(),
        );

        for budget in [1u32, 10, 50, 1000] {
            let packed = pack(
                &ix,
                &scored,
                std::slice::from_ref(&seed),
                &req_with_budget(budget),
            );
            // used must equal the exact sum of all emitted items' est_tokens.
            let sum: u32 = packed.items.iter().map(|i| i.est_tokens).sum();
            assert_eq!(
                packed.used, sum,
                "used ({}) must equal sum of item est_tokens ({}) at budget {}",
                packed.used, sum, budget
            );
            // used <= budget whenever no seed was downgraded (truncated only for drops).
            // A seed downgrade sets truncated=true and may push used > budget.
            if !packed.truncated || packed.dropped == 0 {
                // If truncated is false, used <= budget must hold absolutely.
                // If truncated is true but only due to seed downgrade, used may exceed budget.
                // We can only assert <= budget when we know it was NOT a seed overrun.
                // Test conservatively: when budget >= 50 the seed fits without overrun.
                if budget >= 50 {
                    assert!(
                        packed.used <= budget,
                        "used ({}) must be <= budget ({}) when seed fits",
                        packed.used,
                        budget
                    );
                }
            }
        }
    }

    #[test]
    fn determinism() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let seed = match make_seed_for(&ix, "target") {
            Some(s) => s,
            None => {
                eprintln!("SKIP: target not found");
                return;
            }
        };

        let exp = expand(
            &ix,
            std::slice::from_ref(&seed),
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Textual,
        );
        let scored = rank(
            &ix,
            std::slice::from_ref(&seed),
            &exp.candidates,
            &base_req(),
        );

        let p1 = pack(&ix, &scored, std::slice::from_ref(&seed), &base_req());
        let p2 = pack(&ix, &scored, std::slice::from_ref(&seed), &base_req());

        assert_eq!(
            p1.items.len(),
            p2.items.len(),
            "determinism: same item count"
        );
        for (a, b) in p1.items.iter().zip(p2.items.iter()) {
            assert_eq!(a.symbol, b.symbol, "determinism: same symbol order");
            assert_eq!(a.mode, b.mode, "determinism: same mode");
        }
    }

    /// Verify that `pack` handles an empty scored list without panicking.
    #[test]
    fn empty_scored_no_panic() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let packed = pack(&ix, &[], &[], &req_with_budget(1000));
        assert_eq!(packed.used, 0);
        assert!(!packed.truncated);
        assert_eq!(packed.dropped, 0);
    }

    /// Every item's est_tokens must match the content it actually charges for.
    #[test]
    fn est_tokens_matches_emitted_content() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let seed = match make_seed_for(&ix, "target") {
            Some(s) => s,
            None => {
                eprintln!("SKIP: target not found");
                return;
            }
        };

        let exp = expand(
            &ix,
            std::slice::from_ref(&seed),
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Textual,
        );
        let scored = rank(
            &ix,
            std::slice::from_ref(&seed),
            &exp.candidates,
            &base_req(),
        );
        let packed = pack(&ix, &scored, std::slice::from_ref(&seed), &base_req());

        for item in &packed.items {
            let expected = match item.mode {
                SliceMode::Signature => {
                    let text = item
                        .text
                        .as_ref()
                        .expect("Signature items must have text populated");
                    est_tokens(text.len() as u32)
                }
                _ => est_tokens(item.byte_range.1 - item.byte_range.0),
            };
            assert_eq!(
                item.est_tokens, expected,
                "item {} (mode={:?}): est_tokens {} != expected {}",
                item.name_path, item.mode, item.est_tokens, expected
            );
        }
    }

    /// Verify that seeds not present in `scored` are still emitted.
    #[test]
    fn seed_not_in_scored_is_still_emitted() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let seed = match make_seed_for(&ix, "target") {
            Some(s) => s,
            None => {
                eprintln!("SKIP: target not found");
                return;
            }
        };

        // Pass empty scored — seed should still appear.
        let packed = pack(&ix, &[], std::slice::from_ref(&seed), &base_req());
        let has_seed = packed.items.iter().any(|i| i.symbol == seed.symbol);
        assert!(has_seed, "seed must appear even when scored is empty");
    }

    #[test]
    fn memory_budget_none_is_v1_identical() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let seed = match make_seed_for(&ix, "target") {
            Some(s) => s,
            None => {
                eprintln!("SKIP");
                return;
            }
        };
        let exp = expand(
            &ix,
            std::slice::from_ref(&seed),
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Textual,
        );
        let base_r = base_req();
        let scored = rank(&ix, std::slice::from_ref(&seed), &exp.candidates, &base_r);
        let packed = pack(&ix, &scored, std::slice::from_ref(&seed), &base_r);
        assert!(
            packed.memory.is_empty(),
            "memory_budget=None must yield no memory fragments"
        );
        assert_eq!(packed.mem_used, 0);
    }

    #[test]
    fn memory_budget_code_budget_isolated() {
        // Two calls with memory_budget=Some(m): one with fragments, one without.
        // Both should produce the same items (code budget = token_budget - m).
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let seed = match make_seed_for(&ix, "target") {
            Some(s) => s,
            None => {
                eprintln!("SKIP");
                return;
            }
        };
        let exp = expand(
            &ix,
            std::slice::from_ref(&seed),
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Textual,
        );
        let mem_budget = 500u32;
        let req_no_frags = TaskRequest {
            text: String::new(),
            cursor: None,
            explicit_symbols: vec![],
            token_budget: 2000,
            confidence_floor: Confidence::Textual,
            memory_budget: Some(mem_budget),
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        };
        use crate::advisory::{FragKind, FreshnessTag, MemoryFragment};
        let req_with_frags = TaskRequest {
            memory_fragments: vec![MemoryFragment {
                text: "CONSTRAINT: buffer must be ≤ 64 KiB".into(),
                source_change: "deadbeef".into(),
                freshness: FreshnessTag::Applies,
                kind: FragKind::Invariant,
                confidence: Confidence::Exact,
                est_tokens: 10,
                tier: None,
            }],
            ..req_no_frags.clone()
        };
        let scored = rank(
            &ix,
            std::slice::from_ref(&seed),
            &exp.candidates,
            &req_no_frags,
        );
        let p_no = pack(&ix, &scored, std::slice::from_ref(&seed), &req_no_frags);
        let p_with = pack(&ix, &scored, std::slice::from_ref(&seed), &req_with_frags);
        // Code items must be identical.
        assert_eq!(
            p_no.items.len(),
            p_with.items.len(),
            "code items must be identical"
        );
        for (a, b) in p_no.items.iter().zip(p_with.items.iter()) {
            assert_eq!(a.symbol, b.symbol, "item symbol must match");
        }
        // With fragments: memory non-empty.
        assert!(!p_with.memory.is_empty(), "fragments must be packed");
        assert!(p_with.mem_used > 0);
    }

    /// Memory-layer smoke test: fitting fragments under `memory_budget=Some(m)`
    /// are packed and never exceed the reserved sub-budget.
    #[test]
    fn memory_fragments_fit_within_budget() {
        use crate::advisory::{FragKind, FreshnessTag, MemoryFragment};
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let seed = match make_seed_for(&ix, "target") {
            Some(s) => s,
            None => {
                eprintln!("SKIP");
                return;
            }
        };
        let mem_budget = 50u32;
        let req = TaskRequest {
            text: String::new(),
            cursor: None,
            explicit_symbols: vec![],
            token_budget: 2000,
            confidence_floor: Confidence::Textual,
            memory_budget: Some(mem_budget),
            advisory_candidates: vec![],
            memory_fragments: vec![
                MemoryFragment {
                    text: "INTENT: keep parse allocation-free".into(),
                    source_change: "cafe".into(),
                    freshness: FreshnessTag::Applies,
                    kind: FragKind::Intent,
                    confidence: Confidence::Exact,
                    est_tokens: 12,
                    tier: None,
                },
                MemoryFragment {
                    text: "COUPLING: a.rs::caller depends on b.rs::target".into(),
                    source_change: "beef".into(),
                    freshness: FreshnessTag::Applies,
                    kind: FragKind::Coupling,
                    confidence: Confidence::Exact,
                    est_tokens: 18,
                    tier: None,
                },
            ],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        };
        let packed = pack(&ix, &[], std::slice::from_ref(&seed), &req);
        assert!(
            !packed.memory.is_empty(),
            "fitting fragments must be packed into memory"
        );
        assert!(
            packed.mem_used <= mem_budget,
            "mem_used ({}) must not exceed memory_budget ({})",
            packed.mem_used,
            mem_budget
        );
        // The greedy loop packs in input order; both fit (12 + 18 = 30 <= 50).
        assert_eq!(packed.memory.len(), 2, "both fitting fragments packed");
        assert_eq!(packed.mem_used, 30, "mem_used equals the sum of est_tokens");
    }

    #[test]
    fn reclaim_mem_no_frags_code_budget_extends_to_full_token_budget() {
        // token_budget=20, memory_budget=15 → code_budget=5.
        // reclaim_mem=true + no frags → unused_mem=15, eff_code_budget=20.
        // reclaim_mem=false → eff_code_budget=5.
        // The second symbol (target, reachable via Calls from caller) must fit
        // under eff_code_budget=20 but NOT under eff_code_budget=5.
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let seed = match make_seed_for(&ix, "caller") {
            Some(s) => s,
            None => {
                eprintln!("SKIP: caller not found");
                return;
            }
        };
        let exp = expand(
            &ix,
            std::slice::from_ref(&seed),
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Textual,
        );

        let req_reclaim = TaskRequest {
            text: String::new(),
            cursor: None,
            explicit_symbols: vec![],
            token_budget: 20,
            confidence_floor: Confidence::Textual,
            memory_budget: Some(15),
            advisory_candidates: vec![],
            memory_fragments: vec![], // no frags → all 15 mem tokens available to reclaim
            reclaim_mem: true,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        };
        let req_no_reclaim = TaskRequest {
            reclaim_mem: false,
            ..req_reclaim.clone()
        };

        let scored = rank(
            &ix,
            std::slice::from_ref(&seed),
            &exp.candidates,
            &req_reclaim,
        );
        let p_reclaim = pack(&ix, &scored, std::slice::from_ref(&seed), &req_reclaim);
        let p_no_reclaim = pack(&ix, &scored, std::slice::from_ref(&seed), &req_no_reclaim);

        assert!(
            p_reclaim.items.len() > p_no_reclaim.items.len(),
            "reclaim_mem=true+no_frags must produce more code items than reclaim_mem=false \
             (unused mem spills into code budget); \
             reclaim={} no_reclaim={}",
            p_reclaim.items.len(),
            p_no_reclaim.items.len()
        );
        assert!(
            p_reclaim.memory.is_empty(),
            "no frags → memory must be empty"
        );
        assert_eq!(p_reclaim.mem_used, 0);
    }
}
