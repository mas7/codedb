//! Packing: selects items within the token budget and assembles the final [`ContextPacket`].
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
//! Seeds always get at least a `Signature` slot, even if that slightly dips
//! into later reserves (the hard invariant `used ≤ budget` is maintained
//! by clamping the token contribution to `budget - used`).

use std::collections::{HashMap, HashSet};

use codedb_query::index::Indexes;
use codedb_resolve::{EdgeKind, Endpoint};
use codedb_store::Hash;

use crate::packet::{PackedItem, SeedTrace, SliceMode};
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

/// Result of one packing pass.
pub struct Packed {
    /// Items selected for inclusion, in emission order.
    pub items: Vec<PackedItem>,
    /// Total estimated tokens consumed by `items`.
    pub used: u32,
    /// `true` when at least one ranked candidate was dropped or a seed was
    /// downgraded from `FullBody` to `Signature`.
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
/// `packed.used <= budget` always holds after this function returns.
#[must_use]
pub fn pack(ix: &Indexes, scored: &[Scored], seeds: &[SeedTrace], budget: u32) -> Packed {
    // ------------------------------------------------------------------
    // Reserve budgets (integer fractions; free = remainder ≈ 30 %).
    // ------------------------------------------------------------------
    let seeds_budget: u32 = budget * 35 / 100;
    let tests_budget: u32 = budget * 15 / 100;
    let sigs_budget: u32 = budget * 20 / 100;
    // free_budget = what's left after the three named reserves.
    // We compute it dynamically from `budget - total_used` at Step 4.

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

        // Decide mode and cost, honouring both seeds reserve and total budget.
        let (mode, cost) =
            if seeds_used + est_full <= seeds_budget && total_used + est_full <= budget {
                (SliceMode::FullBody, est_full)
            } else {
                // Downgrade to Signature; clamp so total_used never exceeds budget.
                seed_downgraded = true;
                let available = budget.saturating_sub(total_used);
                let cost = est_sig.min(available);
                (SliceMode::Signature, cost)
            };

        seeds_used += cost;
        total_used += cost;
        debug_assert!(total_used <= budget, "HARD INVARIANT violated after seed");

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

        let (mode, cost) =
            if tests_used + est_full <= tests_budget && total_used + est_full <= budget {
                (SliceMode::FullBody, est_full)
            } else if tests_used + est_sig <= tests_budget && total_used + est_sig <= budget {
                (SliceMode::Signature, est_sig)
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

        let (mode, cost) = if total_used + est_full <= budget {
            (SliceMode::FullBody, est_full)
        } else if total_used + est_sig <= budget {
            (SliceMode::Signature, est_sig)
        } else {
            continue;
        };

        total_used += cost;
        debug_assert!(total_used <= budget, "HARD INVARIANT violated in free fill");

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
        });
    }

    // ------------------------------------------------------------------
    // Finalize.
    // ------------------------------------------------------------------
    // dropped = scored candidates that never got an item.
    let dropped = scored
        .iter()
        .filter(|s| !included.contains(&s.symbol))
        .count() as u32;

    let truncated = dropped > 0 || seed_downgraded;

    Packed {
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

    use crate::expand::{expand, MAX_DEPTH, MAX_FRONTIER};
    use crate::packet::{SeedSource, SeedTrace};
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
            &[seed.clone()],
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Textual,
        );
        let scored = rank(&ix, &[seed.clone()], &exp.candidates);
        let packed = pack(&ix, &scored, &[seed.clone()], 2000);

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
            &[seed.clone()],
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Textual,
        );
        let scored = rank(&ix, &[seed.clone()], &exp.candidates);
        let packed = pack(&ix, &scored, &[seed.clone()], 5);

        assert!(
            packed.used <= 5,
            "used ({}) must not exceed budget (5)",
            packed.used
        );
        assert!(packed.truncated, "tiny budget must be truncated");
        let has_seed = packed.items.iter().any(|i| i.symbol == seed.symbol);
        assert!(has_seed, "seed must appear even with tiny budget");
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
            &[seed.clone()],
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Textual,
        );
        let scored = rank(&ix, &[seed.clone()], &exp.candidates);

        for budget in [1u32, 10, 50, 1000] {
            let packed = pack(&ix, &scored, &[seed.clone()], budget);
            assert!(
                packed.used <= budget,
                "used ({}) must be <= budget ({}) — HARD INVARIANT",
                packed.used,
                budget
            );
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
            &[seed.clone()],
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Textual,
        );
        let scored = rank(&ix, &[seed.clone()], &exp.candidates);

        let p1 = pack(&ix, &scored, &[seed.clone()], 2000);
        let p2 = pack(&ix, &scored, &[seed.clone()], 2000);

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

        let packed = pack(&ix, &[], &[], 1000);
        assert_eq!(packed.used, 0);
        assert!(!packed.truncated);
        assert_eq!(packed.dropped, 0);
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
        let packed = pack(&ix, &[], &[seed.clone()], 2000);
        let has_seed = packed.items.iter().any(|i| i.symbol == seed.symbol);
        assert!(has_seed, "seed must appear even when scored is empty");
    }
}
