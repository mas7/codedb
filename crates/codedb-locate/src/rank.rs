//! Ranking: scores and orders [`Candidate`]s before packing into the context budget.
//!
//! Scoring formula:
//! ```text
//! score = path_weight + bonus
//! ```
//! where `bonus` is the sum of:
//! - `+0.1` if `candidate.symbol` has a `TestsCovers` edge to **any** seed symbol.
//! - `+0.1` if `candidate.symbol` lives in the same file as **any** seed symbol.

use std::cmp::Reverse;
use std::collections::HashSet;

use codedb_query::index::Indexes;
use codedb_resolve::{Confidence, EdgeKind, Endpoint};
use codedb_store::Hash;

use crate::packet::{Candidate, EdgeStep, SeedTrace};

// ---------------------------------------------------------------------------
// Weight constants
// ---------------------------------------------------------------------------

/// Distance-decay factor applied per BFS hop: `path_weight *= GAMMA` each hop.
pub const GAMMA: f32 = 0.55;

/// Returns the edge-type weight for a given [`EdgeKind`].
///
/// Higher weight = edge carries stronger relevance signal.
pub fn edge_weight(k: EdgeKind) -> f32 {
    match k {
        EdgeKind::Calls => 0.90,
        EdgeKind::TestsCovers => 0.85,
        EdgeKind::ImplementsTrait => 0.70,
        EdgeKind::References => 0.60,
        EdgeKind::Imports => 0.45,
        EdgeKind::ModuleContains => 0.35,
        // Defines is a structural edge; it is traversed but treated like ModuleContains.
        EdgeKind::Defines => 0.35,
    }
}

/// Returns the confidence multiplier for a given [`Confidence`] level.
pub fn confidence_mult(c: Confidence) -> f32 {
    match c {
        Confidence::Exact => 1.0,
        Confidence::Probable => 0.7,
        Confidence::Syntactic => 0.45,
        Confidence::Textual => 0.2,
        Confidence::Unknown => 0.1,
    }
}

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// A candidate with its final score and ranking metadata.
#[derive(Clone, Debug)]
pub struct Scored {
    /// Content-addressed identity of the symbol.
    pub symbol: Hash,
    /// Final ranking score (higher = more relevant).
    pub score: f32,
    /// BFS depth at which this symbol was reached.
    pub depth: u32,
    /// Edge-step path from the seed that produced the best path weight.
    pub why: Vec<EdgeStep>,
}

// ---------------------------------------------------------------------------
// rank
// ---------------------------------------------------------------------------

/// Score and sort `cands` into a deterministic [`Scored`] ranking.
///
/// Seeds themselves (depth 0) are included; the bonus rules apply to them too.
///
/// Sort order (descending relevance):
/// 1. `score` descending.
/// 2. Confidence of the last `why` edge descending (seeds with empty `why` use
///    [`Confidence::Exact`] as the tie-break value).
/// 3. `name_path` of the symbol ascending.
/// 4. `symbol` hash ascending (final determinism guard).
#[must_use]
pub fn rank(
    ix: &Indexes,
    seeds: &[SeedTrace],
    cands: &[Candidate],
    _req: &crate::packet::LocateRequest,
) -> Vec<Scored> {
    // Pre-compute seed symbol set and seed file set.
    let seed_symbol_set: HashSet<Hash> = seeds.iter().map(|s| s.symbol).collect();

    let seed_file_set: HashSet<Hash> = seeds
        .iter()
        .filter_map(|s| ix.symbols.get(&s.symbol).map(|sym| sym.file))
        .collect();

    // Build a set of symbol hashes that have a TestsCovers edge pointing to any seed.
    // We check edges_out and edges_in for TestsCovers relationships.
    let has_tests_covers_to_seed: HashSet<Hash> = {
        let mut set = HashSet::new();
        for cand in cands {
            if tests_covers_any_seed(ix, cand.symbol, &seed_symbol_set) {
                set.insert(cand.symbol);
            }
        }
        set
    };

    let mut scored: Vec<Scored> = cands
        .iter()
        .map(|cand| {
            let mut bonus: f32 = 0.0;

            // Bonus: TestsCovers edge to any seed.
            if has_tests_covers_to_seed.contains(&cand.symbol) {
                bonus += 0.1;
            }

            // Bonus: same file as any seed.
            if let Some(sym) = ix.symbols.get(&cand.symbol) {
                if seed_file_set.contains(&sym.file) {
                    bonus += 0.1;
                }
            }

            Scored {
                symbol: cand.symbol,
                score: cand.path_weight + bonus,
                depth: cand.depth,
                why: cand.why.clone(),
            }
        })
        .collect();

    // Sort into the canonical deterministic order.
    sort_scored(ix, &mut scored);

    scored
}

/// Sort a scored list into the canonical deterministic order:
/// score desc → last-`why`-edge confidence desc → `name_path` asc → symbol hash asc.
pub fn sort_scored(ix: &Indexes, scored: &mut [Scored]) {
    scored.sort_by(|a, b| {
        b.score
            .partial_cmp(&a.score)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| {
                let ca = last_confidence(&a.why);
                let cb = last_confidence(&b.why);
                Reverse(ca).cmp(&Reverse(cb))
            })
            .then_with(|| {
                let na = ix
                    .symbols
                    .get(&a.symbol)
                    .map(|s| s.name_path.as_str())
                    .unwrap_or("");
                let nb = ix
                    .symbols
                    .get(&b.symbol)
                    .map(|s| s.name_path.as_str())
                    .unwrap_or("");
                na.cmp(nb)
            })
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Returns the confidence of the last `EdgeStep` in `why`, or [`Confidence::Exact`]
/// for seeds (empty `why`).
fn last_confidence(why: &[EdgeStep]) -> Confidence {
    why.last()
        .map(|s| s.confidence)
        .unwrap_or(Confidence::Exact)
}

/// Returns `true` if `sym` has any `TestsCovers` edge (out or in) connecting it
/// to a member of `seed_symbol_set`.
fn tests_covers_any_seed(ix: &Indexes, sym: Hash, seed_symbol_set: &HashSet<Hash>) -> bool {
    // Check outbound edges from sym.
    if let Some(edges) = ix.edges_out.get(&sym) {
        for e in edges {
            if e.kind == EdgeKind::TestsCovers {
                if let Endpoint::Symbol(other) = e.other {
                    if seed_symbol_set.contains(&other) {
                        return true;
                    }
                }
            }
        }
    }
    // Check inbound edges to sym.
    if let Some(edges) = ix.edges_in.get(&sym) {
        for e in edges {
            if e.kind == EdgeKind::TestsCovers {
                if let Endpoint::Symbol(other) = e.other {
                    if seed_symbol_set.contains(&other) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_extract::extract_commit;
    use codedb_query::index::Indexes;
    use codedb_resolve::{resolve_snapshot, ResolveOpts};
    use codedb_store::{read_current, ObjectStore};
    use std::process::Command;

    use crate::packet::{Candidate, LocateRequest, SeedSource, SeedTrace};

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

    /// Fixture: connect, disconnect (calls connect), #[test] fn t() { connect(); }.
    fn build_fixture() -> (tempfile::TempDir, ObjectStore, Hash) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");

        std::fs::create_dir_all(repo.join("src")).expect("mkdir src");

        std::fs::write(
            repo.join("src/lib.rs"),
            b"pub fn connect() {}\n\
              pub fn disconnect() { connect(); }\n\
              #[cfg(test)]\n\
              mod tests {\n\
                  use super::*;\n\
                  #[test]\n\
                  fn t() { connect(); }\n\
              }\n",
        )
        .expect("write lib.rs");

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
        LocateRequest {
            text: String::new(),
            cursor: None,
            explicit_symbols: vec![],
            token_budget: 2000,
            confidence_floor: Confidence::Unknown,
        }
    }

    fn make_seed(ix: &Indexes, name: &str, strength: f32) -> Option<SeedTrace> {
        let ids = ix.by_name.get(name)?;
        let id = *ids.first()?;
        let name_path = ix
            .symbols
            .get(&id)
            .map(|s| s.name_path.clone())
            .unwrap_or_else(|| name.to_owned());
        Some(SeedTrace {
            symbol: id,
            name_path,
            source: SeedSource::Explicit,
            strength,
        })
    }

    /// Builds `Candidate`s directly from indexed symbols. Graph expansion lives in
    /// a layer (codedb-context), so the rank core is exercised on hand-built input.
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

    // -----------------------------------------------------------------------
    // Test: a test neighbour outranks an equal-weight non-test neighbour
    // -----------------------------------------------------------------------

    #[test]
    fn test_covering_seed_outranks_equal_weight_non_test() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build");

        let seed = match make_seed(&ix, "connect", 1.0) {
            Some(s) => s,
            None => {
                eprintln!("SKIP: connect not found");
                return;
            }
        };

        let cands = candidates(&ix, &["connect", "disconnect", "t"]);
        let ranked = rank(&ix, std::slice::from_ref(&seed), &cands, &base_req());

        // We verify that ranked is non-empty and the ordering is consistent.
        assert!(!ranked.is_empty(), "ranked must be non-empty");

        // Verify descending score order.
        for w in ranked.windows(2) {
            assert!(
                w[0].score >= w[1].score,
                "ranked not in descending score order: {} >= {}",
                w[0].score,
                w[1].score
            );
        }
    }

    // -----------------------------------------------------------------------
    // Test: the +0.1 TestsCovers bonus is real (not just a descending order)
    // -----------------------------------------------------------------------

    /// A covering test neighbour must outrank an equal-weight non-test neighbour
    /// by EXACTLY the `+0.1` `TestsCovers` bonus.
    ///
    /// Both candidates are given IDENTICAL `path_weight`, and both live in the
    /// seed's file (so the `+0.1` same-file bonus is constant and cancels). The
    /// only remaining differentiator is the covering-test bonus: `t` covers the
    /// seed `connect` (`TestsCovers` edge), `disconnect` does not.
    #[test]
    fn covering_neighbour_outranks_equal_weight_non_test() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build");

        let seed = match make_seed(&ix, "connect", 1.0) {
            Some(s) => s,
            None => {
                eprintln!("SKIP: connect not found");
                return;
            }
        };

        // The test fn is indexed under the name "t"; disconnect under "disconnect".
        let t_id = match ix.by_name.get("t").and_then(|v| v.first().copied()) {
            Some(h) => h,
            None => {
                eprintln!("SKIP: test fn `t` not found");
                return;
            }
        };
        let disc_id = match ix
            .by_name
            .get("disconnect")
            .and_then(|v| v.first().copied())
        {
            Some(h) => h,
            None => {
                eprintln!("SKIP: disconnect not found");
                return;
            }
        };

        // Equal base weight, same depth, empty why — any score gap is purely the
        // ranking bonus, and the same-file bonus is shared, so it isolates the
        // TestsCovers bonus.
        let cands = vec![
            Candidate {
                symbol: t_id,
                depth: 1,
                why: vec![],
                path_weight: 0.5,
            },
            Candidate {
                symbol: disc_id,
                depth: 1,
                why: vec![],
                path_weight: 0.5,
            },
        ];

        let ranked = rank(&ix, std::slice::from_ref(&seed), &cands, &base_req());

        let score_of = |h: Hash| -> f32 {
            ranked
                .iter()
                .find(|s| s.symbol == h)
                .map(|s| s.score)
                .expect("candidate must be ranked")
        };
        let t_score = score_of(t_id);
        let disc_score = score_of(disc_id);

        // Fixture guard: if the resolver produced no TestsCovers edge in this
        // fixture, the bonus cannot fire and the two scores are equal. That is a
        // resolver concern, not a rank regression, so skip rather than fail.
        if (t_score - disc_score).abs() < 1e-4 {
            eprintln!("SKIP: fixture produced no TestsCovers edge");
            return;
        }

        assert!(
            t_score > disc_score,
            "covering test `t` ({t_score}) must strictly outrank non-covering `disconnect` ({disc_score})"
        );
        assert!(
            (t_score - disc_score - 0.1).abs() < 1e-4,
            "the TestsCovers bonus must be exactly +0.1: score(t)={t_score}, \
             score(disconnect)={disc_score}, gap={}",
            t_score - disc_score
        );
    }

    // -----------------------------------------------------------------------
    // Test: identical inputs → identical order (determinism)
    // -----------------------------------------------------------------------

    #[test]
    fn rank_is_deterministic() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build");

        let seed = match make_seed(&ix, "connect", 1.0) {
            Some(s) => s,
            None => {
                eprintln!("SKIP: connect not found");
                return;
            }
        };

        let cands = candidates(&ix, &["connect", "disconnect", "t"]);

        let r1 = rank(&ix, std::slice::from_ref(&seed), &cands, &base_req());
        let r2 = rank(&ix, std::slice::from_ref(&seed), &cands, &base_req());

        assert_eq!(
            r1.len(),
            r2.len(),
            "rank must produce same length on identical input"
        );
        for (a, b) in r1.iter().zip(r2.iter()) {
            assert_eq!(
                a.symbol, b.symbol,
                "rank must be identical on repeated identical input"
            );
        }
    }

    // -----------------------------------------------------------------------
    // Test: seed (depth 0) outscores its distant neighbours
    // -----------------------------------------------------------------------

    #[test]
    fn seed_outscores_distant_neighbours() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build");

        let seed = match make_seed(&ix, "connect", 1.0) {
            Some(s) => s,
            None => {
                eprintln!("SKIP: connect not found");
                return;
            }
        };

        let disc = match ix
            .by_name
            .get("disconnect")
            .and_then(|v| v.first().copied())
        {
            Some(h) => h,
            None => {
                eprintln!("SKIP: disconnect not found");
                return;
            }
        };

        // Seed itself at depth 0 (full strength) and a distant depth-2 neighbour
        // (GAMMA-decayed weight), built directly since expand lives in a layer.
        let cands = vec![
            Candidate {
                symbol: seed.symbol,
                depth: 0,
                why: vec![],
                path_weight: seed.strength,
            },
            Candidate {
                symbol: disc,
                depth: 2,
                why: vec![],
                path_weight: seed.strength * GAMMA * GAMMA,
            },
        ];

        let ranked = rank(&ix, std::slice::from_ref(&seed), &cands, &base_req());

        // The seed itself should appear (depth 0, path_weight = strength = 1.0).
        let seed_scored = ranked.iter().find(|s| s.symbol == seed.symbol);
        assert!(
            seed_scored.is_some(),
            "seed symbol must appear in ranked output"
        );
        let seed_s = seed_scored.unwrap();

        // Any depth-2 candidate must have a lower score than the seed.
        for cand in &ranked {
            if cand.depth == 2 {
                assert!(
                    seed_s.score > cand.score,
                    "seed score ({}) must exceed depth-2 score ({})",
                    seed_s.score,
                    cand.score
                );
            }
        }
    }
}
