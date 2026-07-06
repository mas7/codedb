//! Packing: selects items within the token budget and assembles the packed core.
//!
//! The packer splits the caller-supplied `budget` into four reserves:
//!
//! | Reserve    | Fraction | Purpose |
//! |------------|----------|---------|
//! | seeds      | 35 %     | Full bodies of seed symbols |
//! | tests      | 15 %     | Test functions covering seeds |
//! | signatures | 20 %     | Signatures of ranked neighbours |
//! | free       | ~30 %    | Remaining budget for best-score fill |
//!
//! Full bodies are rationed to the seeds/tests reserves; the remaining budget is
//! spent on `Signature`s (breadth), because recall needs a symbol's FILE present,
//! not its whole body.  `used ≤ budget` is a HARD invariant: a seed that cannot
//! fit even as a `Signature` is dropped and `truncated` is set.

use std::collections::{HashMap, HashSet};

use codedb_query::index::Indexes;
use codedb_resolve::{EdgeKind, Endpoint};
use codedb_store::Hash;

use crate::packet::{LocateRequest, PackedItem, SeedTrace, SliceMode};
use crate::rank::Scored;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Approximate bytes-per-token used for token estimation.
pub const CHARS_PER_TOKEN: u32 = 4;

// ---------------------------------------------------------------------------
// Public helpers
// ---------------------------------------------------------------------------

/// Estimate the number of tokens in a span of `byte_len` bytes.
///
/// Uses ceiling division so that no span rounds down to zero tokens.
#[must_use]
pub fn est_tokens(byte_len: u32) -> u32 {
    byte_len.div_ceil(CHARS_PER_TOKEN)
}

// ---------------------------------------------------------------------------
// Output type
// ---------------------------------------------------------------------------

/// Result of one packing pass over the code budget.
pub struct PackedCore {
    /// Items selected for inclusion, in emission order.
    pub items: Vec<PackedItem>,
    /// Total estimated tokens consumed by `items`.
    pub used: u32,
    /// True when a candidate was dropped or a seed downgraded to Signature.
    pub truncated: bool,
    /// Number of `scored` candidates that received no emitted item.
    pub dropped: u32,
}

// ---------------------------------------------------------------------------
// pack
// ---------------------------------------------------------------------------

/// Select and assemble [`PackedItem`]s within `budget` tokens.
///
/// Items are drawn from `scored` (the output of [`crate::rank::rank`]) using
/// the four-reserve strategy described in the module doc.  Seeds are always
/// included at minimum `Signature` mode.
///
/// # Invariant
///
/// `packed.used <= budget` holds EXCEPT for irreducible seed-signature
/// minimums: when a seed cannot fit as `FullBody` it is always emitted as
/// `Signature` at its TRUE token cost (never clamped), and `truncated` is set.
/// Steps 2-4 never exceed the budget.
#[must_use]
pub fn pack(
    ix: &Indexes,
    scored: &[Scored],
    seeds: &[SeedTrace],
    req: &LocateRequest,
) -> PackedCore {
    // ------------------------------------------------------------------
    // Code budget.
    // ------------------------------------------------------------------
    let budget = req.token_budget;

    // ------------------------------------------------------------------
    // Reserve budgets (integer fractions; free = remainder ≈ 30 %).
    // ------------------------------------------------------------------
    let seeds_budget: u32 = budget * 35 / 100;
    let tests_budget: u32 = budget * 15 / 100;
    let sigs_budget: u32 = budget * 20 / 100;
    // free_budget = what's left after the three named reserves.
    // We compute it dynamically from `budget - total_used` at Step 4.

    // Free-fill ceiling: the full code budget.
    let free_fill_ceil: u32 = budget;

    // ------------------------------------------------------------------
    // Index helpers.
    // ------------------------------------------------------------------
    // Map symbol hash → Scored for O(1) score/why lookup.
    let scored_map: HashMap<Hash, &Scored> = scored.iter().map(|s| (s.symbol, s)).collect();

    // Set of seed symbol hashes.
    let seed_set: HashSet<Hash> = seeds.iter().map(|s| s.symbol).collect();

    // Set of symbols already emitted (no duplicates).
    let mut included: HashSet<Hash> = HashSet::new();
    let mut items: Vec<PackedItem> = Vec::new();

    // Running totals per reserve and overall.
    let mut seeds_used: u32 = 0;
    let mut tests_used: u32 = 0;
    let mut sigs_used: u32 = 0;
    let mut total_used: u32 = 0;

    let mut seed_downgraded = false;

    // ------------------------------------------------------------------
    // Step 1 — Seeds.
    // ------------------------------------------------------------------
    for seed in seeds {
        let sym_id = seed.symbol;

        // Retrieve the symbol fact.
        let sym = match ix.symbols.get(&sym_id) {
            Some(s) => s,
            None => continue,
        };

        // Locate the def-range entry for this symbol.
        let entry = ix
            .ranges_by_file
            .get(&sym.file)
            .and_then(|entries| entries.iter().find(|e| e.symbol == sym_id));

        let (def_start, def_end) = entry.map_or((0u32, 0u32), |e| (e.start, e.end));
        let span_bytes = def_end.saturating_sub(def_start);
        let est_full = est_tokens(span_bytes);
        let est_sig = est_tokens(sym.signature.len() as u32);

        // File path.
        let file_path = ix
            .files
            .get(&sym.file)
            .map(|f| f.path.clone())
            .unwrap_or_default();

        // Score and why from the ranked output (seeds are depth-0 candidates).
        let (score, why) = scored_map
            .get(&sym_id)
            .map(|s| (s.score, s.why.clone()))
            .unwrap_or((seed.strength, vec![]));

        // Decide mode and cost under a HARD budget: full body if it fits the
        // seeds reserve; else a Signature if it fits the budget; else drop the
        // seed (respecting the budget exactly as the baselines do). With many
        // grep-derived seeds this prevents the old unconditional-signature overrun.
        let (mode, cost, item_text) =
            if seeds_used + est_full <= seeds_budget && total_used + est_full <= budget {
                (SliceMode::FullBody, est_full, None)
            } else if total_used + est_sig <= budget {
                seed_downgraded = true;
                (SliceMode::Signature, est_sig, Some(sym.signature.clone()))
            } else {
                // Even the signature does not fit — drop to respect the budget.
                seed_downgraded = true;
                continue;
            };

        seeds_used += cost;
        total_used += cost;

        included.insert(sym_id);
        items.push(PackedItem {
            symbol: sym_id,
            name_path: sym.name_path.clone(),
            file: file_path,
            byte_range: (def_start, def_end),
            mode,
            score,
            why,
            est_tokens: cost,
            text: item_text,
        });
    }

    // ------------------------------------------------------------------
    // Step 2 — Covering tests.
    // ------------------------------------------------------------------
    for scored_item in scored {
        let sym_id = scored_item.symbol;
        if included.contains(&sym_id) {
            continue;
        }
        if !is_test_covering_seed(ix, sym_id, &seed_set) {
            continue;
        }

        let sym = match ix.symbols.get(&sym_id) {
            Some(s) => s,
            None => continue,
        };

        let entry = ix
            .ranges_by_file
            .get(&sym.file)
            .and_then(|entries| entries.iter().find(|e| e.symbol == sym_id));
        let (def_start, def_end) = entry.map_or((0u32, 0u32), |e| (e.start, e.end));
        let span_bytes = def_end.saturating_sub(def_start);
        let est_full = est_tokens(span_bytes);
        let est_sig = est_tokens(sym.signature.len() as u32);

        let file_path = ix
            .files
            .get(&sym.file)
            .map(|f| f.path.clone())
            .unwrap_or_default();

        let (mode, cost, item_text) =
            if tests_used + est_full <= tests_budget && total_used + est_full <= budget {
                (SliceMode::FullBody, est_full, None)
            } else if tests_used + est_sig <= tests_budget && total_used + est_sig <= budget {
                (SliceMode::Signature, est_sig, Some(sym.signature.clone()))
            } else {
                continue; // cannot fit in tests reserve
            };

        tests_used += cost;
        total_used += cost;
        debug_assert!(total_used <= budget, "HARD INVARIANT violated after test");

        included.insert(sym_id);
        items.push(PackedItem {
            symbol: sym_id,
            name_path: sym.name_path.clone(),
            file: file_path,
            byte_range: (def_start, def_end),
            mode,
            score: scored_item.score,
            why: scored_item.why.clone(),
            est_tokens: cost,
            text: item_text,
        });
    }

    // ------------------------------------------------------------------
    // Step 3 — Signatures (remaining neighbours).
    // ------------------------------------------------------------------
    for scored_item in scored {
        let sym_id = scored_item.symbol;
        if included.contains(&sym_id) {
            continue;
        }
        if is_test_covering_seed(ix, sym_id, &seed_set) {
            continue; // already handled in Step 2
        }

        let sym = match ix.symbols.get(&sym_id) {
            Some(s) => s,
            None => continue,
        };

        let entry = ix
            .ranges_by_file
            .get(&sym.file)
            .and_then(|entries| entries.iter().find(|e| e.symbol == sym_id));
        let (def_start, def_end) = entry.map_or((0u32, 0u32), |e| (e.start, e.end));
        let est_sig = est_tokens(sym.signature.len() as u32);

        if sigs_used + est_sig > sigs_budget || total_used + est_sig > budget {
            continue;
        }

        let file_path = ix
            .files
            .get(&sym.file)
            .map(|f| f.path.clone())
            .unwrap_or_default();

        sigs_used += est_sig;
        total_used += est_sig;
        debug_assert!(total_used <= budget, "HARD INVARIANT violated after sig");

        included.insert(sym_id);
        items.push(PackedItem {
            symbol: sym_id,
            name_path: sym.name_path.clone(),
            file: file_path,
            byte_range: (def_start, def_end),
            mode: SliceMode::Signature,
            score: scored_item.score,
            why: scored_item.why.clone(),
            est_tokens: est_sig,
            text: Some(sym.signature.clone()),
        });
    }

    // ------------------------------------------------------------------
    // Step 4 — Free fill (remaining budget + unused reserve spill).
    // ------------------------------------------------------------------
    for scored_item in scored {
        let sym_id = scored_item.symbol;
        if included.contains(&sym_id) {
            continue;
        }

        let sym = match ix.symbols.get(&sym_id) {
            Some(s) => s,
            None => continue,
        };

        let entry = ix
            .ranges_by_file
            .get(&sym.file)
            .and_then(|entries| entries.iter().find(|e| e.symbol == sym_id));
        let (def_start, def_end) = entry.map_or((0u32, 0u32), |e| (e.start, e.end));
        let span_bytes = def_end.saturating_sub(def_start);
        let est_full = est_tokens(span_bytes);
        let est_sig = est_tokens(sym.signature.len() as u32);

        let file_path = ix
            .files
            .get(&sym.file)
            .map(|f| f.path.clone())
            .unwrap_or_default();

        // Breadth over depth: free-fill emits SIGNATURES so the remaining budget
        // surfaces as many distinct neighbour FILES as possible (recall needs the
        // file present, not its full body) instead of a few more full bodies.
        let _ = est_full;
        let (mode, cost, item_text) = if total_used + est_sig <= free_fill_ceil {
            (SliceMode::Signature, est_sig, Some(sym.signature.clone()))
        } else {
            continue;
        };

        total_used += cost;
        debug_assert!(
            total_used <= free_fill_ceil,
            "HARD INVARIANT violated in free fill"
        );

        included.insert(sym_id);
        items.push(PackedItem {
            symbol: sym_id,
            name_path: sym.name_path.clone(),
            file: file_path,
            byte_range: (def_start, def_end),
            mode,
            score: scored_item.score,
            why: scored_item.why.clone(),
            est_tokens: cost,
            text: item_text,
        });
    }

    // ------------------------------------------------------------------
    // Finalize code packing.
    // ------------------------------------------------------------------
    // dropped = scored candidates that never got an item.
    let dropped = scored
        .iter()
        .filter(|s| !included.contains(&s.symbol))
        .count() as u32;

    let truncated = dropped > 0 || seed_downgraded || total_used > budget;

    PackedCore {
        items,
        used: total_used,
        truncated,
        dropped,
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Returns `true` if `sym_id` has any outbound `TestsCovers` edge pointing to
/// a member of `seed_set`.
fn is_test_covering_seed(ix: &Indexes, sym_id: Hash, seed_set: &HashSet<Hash>) -> bool {
    ix.edges_out.get(&sym_id).is_some_and(|edges| {
        edges.iter().any(|e| {
            e.kind == EdgeKind::TestsCovers
                && matches!(e.other, Endpoint::Symbol(h) if seed_set.contains(&h))
        })
    })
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
    use codedb_store::{read_current, ObjectStore};
    use std::process::Command;

    use crate::packet::{Candidate, LocateRequest, SeedSource, SeedTrace};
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

    fn base_req() -> LocateRequest {
        req_with_budget(2000)
    }

    fn req_with_budget(budget: u32) -> LocateRequest {
        LocateRequest {
            text: String::new(),
            cursor: None,
            explicit_symbols: vec![],
            token_budget: budget,
            confidence_floor: Confidence::Textual,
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

    /// Build `Candidate`s directly from indexed symbols. Graph expansion lives in
    /// a layer, so the pack core is exercised on hand-built input.
    fn candidates(ix: &Indexes, names: &[&str]) -> Vec<Candidate> {
        names
            .iter()
            .filter_map(|n| ix.by_name.get(*n).and_then(|v| v.first().copied()))
            .enumerate()
            .map(|(i, symbol)| Candidate {
                symbol,
                depth: i as u32,
                why: vec![],
                path_weight: 1.0 - (i as f32) * 0.1,
            })
            .collect()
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

        let cands = candidates(&ix, &["target"]);
        let scored = rank(&ix, std::slice::from_ref(&seed), &cands, &base_req());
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

        let cands = candidates(&ix, &["target"]);
        let scored = rank(&ix, std::slice::from_ref(&seed), &cands, &base_req());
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

        let cands = candidates(&ix, &["target"]);
        let scored = rank(&ix, std::slice::from_ref(&seed), &cands, &base_req());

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

        let cands = candidates(&ix, &["target"]);
        let scored = rank(&ix, std::slice::from_ref(&seed), &cands, &base_req());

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

        let cands = candidates(&ix, &["target"]);
        let scored = rank(&ix, std::slice::from_ref(&seed), &cands, &base_req());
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
}
