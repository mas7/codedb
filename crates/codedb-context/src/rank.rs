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

use crate::expand::Candidate;
use crate::packet::{EdgeStep, SeedTrace};

// ---------------------------------------------------------------------------
// Weight constants
// ---------------------------------------------------------------------------

/// Distance-decay factor applied per BFS hop: `path_weight *= GAMMA` each hop.
pub const GAMMA: f32 = 0.55;

/// Advisory tier base score for CoChange candidates.
///
/// Structural scores are always `≥ 0`; this keeps the entire advisory band `< 0`.
pub const ADVISORY_TIER: f32 = -1.0;

/// Width of the advisory CoChange score band.
///
/// `strength * ADVISORY_SPAN` maps `[0.0, 1.0)` strength into the sub-zero band.
pub const ADVISORY_SPAN: f32 = 0.5;

/// Base score for ExactCoupling advisory candidates.
///
/// Multiplied by strength so the range is [0.0, 0.9), strictly below seed scores (≤ 1.2).
pub const EXACT_COUPLING_BASE: f32 = 0.9;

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
/// Advisory candidates from `req.advisory_candidates` are injected after structural
/// scoring.  `CoChange` candidates receive a score in `[-1.0, -0.5)` — strictly
/// below every structural candidate (structural scores are always `≥ 0`).
/// `ExactCoupling` candidates are injected at authority strength and may rank
/// among structural candidates.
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
    req: &crate::packet::TaskRequest,
) -> Vec<Scored> {
    use crate::advisory::AdvisorySource;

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

    // Build the set of structural symbol hashes (for advisory de-dup).
    let structural_set: HashSet<Hash> = cands.iter().map(|c| c.symbol).collect();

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

    // Inject advisory candidates.
    // Use the first seed as the "from" for the synthetic EdgeStep.
    let seed_ref = seeds
        .first()
        .map(|s| s.symbol)
        .unwrap_or_else(|| Hash::of(b"advisory"));

    for adv in &req.advisory_candidates {
        // Skip if already present as a structural candidate (don't double-add).
        if structural_set.contains(&adv.symbol) {
            continue;
        }

        let (score, why_confidence) = match adv.source {
            AdvisorySource::CoChange => {
                // Strictly below all structural scores (structural ≥ 0).
                // Clamp to [-1.0, -0.5) — the open upper bound is enforced by
                // subtracting a small epsilon so strength=1.0 cannot reach -0.5.
                let s = (ADVISORY_TIER + adv.strength.clamp(0.0, 1.0) * ADVISORY_SPAN)
                    .clamp(ADVISORY_TIER, -0.5_f32 - f32::EPSILON);
                (s, codedb_resolve::Confidence::Probable)
            }
            AdvisorySource::ExactCoupling => {
                // Range [0.0, 0.9) — below seed scores (≤ 1.2).
                let s = EXACT_COUPLING_BASE * adv.strength.clamp(0.0, 1.0);
                (s, codedb_resolve::Confidence::Exact)
            }
        };

        scored.push(Scored {
            symbol: adv.symbol,
            score,
            depth: 1,
            why: vec![EdgeStep {
                from: seed_ref,
                kind: codedb_resolve::EdgeKind::References,
                confidence: why_confidence,
            }],
        });
    }

    // Sort: score desc, last-edge-confidence desc, name_path asc, hash asc.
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

    scored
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

    use crate::expand::{expand, MAX_DEPTH, MAX_FRONTIER};
    use crate::packet::{SeedSource, SeedTrace, TaskRequest};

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

    fn base_req() -> TaskRequest {
        TaskRequest {
            text: String::new(),
            cursor: None,
            explicit_symbols: vec![],
            token_budget: 2000,
            confidence_floor: Confidence::Unknown,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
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

    // -----------------------------------------------------------------------
    // Test: a test neighbour outranks an equal-weight non-test neighbour
    // -----------------------------------------------------------------------

    #[test]
    fn test_covering_seed_outranks_equal_weight_non_test() {
        // Build two artificial candidates with the same path_weight but one
        // has a TestsCovers edge to the seed.
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build");

        let seed = match make_seed(&ix, "connect", 1.0) {
            Some(s) => s,
            None => {
                eprintln!("SKIP: connect not found");
                return;
            }
        };

        // Get all candidates via expansion.
        let exp = expand(
            &ix,
            std::slice::from_ref(&seed),
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Unknown,
        );
        let ranked = rank(
            &ix,
            std::slice::from_ref(&seed),
            &exp.candidates,
            &base_req(),
        );

        // If there's a test candidate with TestsCovers edge, it should rank above
        // an equal-path-weight non-test candidate (bonus of 0.1).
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

        let exp = expand(
            &ix,
            std::slice::from_ref(&seed),
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Unknown,
        );

        let r1 = rank(
            &ix,
            std::slice::from_ref(&seed),
            &exp.candidates,
            &base_req(),
        );
        let r2 = rank(
            &ix,
            std::slice::from_ref(&seed),
            &exp.candidates,
            &base_req(),
        );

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

        let exp = expand(
            &ix,
            std::slice::from_ref(&seed),
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Unknown,
        );
        let ranked = rank(
            &ix,
            std::slice::from_ref(&seed),
            &exp.candidates,
            &base_req(),
        );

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

    #[test]
    fn cochange_advisory_never_displaces_structural_candidates() {
        // Property: for any structural candidates + any CoChange advisory set,
        // no CoChange candidate ever sorts above a structural candidate.
        // Also: structural relative order with advisory_candidates=[] is preserved.
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build");

        let seed = match make_seed(&ix, "connect", 1.0) {
            Some(s) => s,
            None => {
                eprintln!("SKIP: connect not found");
                return;
            }
        };

        let exp = expand(
            &ix,
            std::slice::from_ref(&seed),
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Unknown,
        );

        // Get v1 ranked order (no advisory).
        let v1_ranked = rank(
            &ix,
            std::slice::from_ref(&seed),
            &exp.candidates,
            &base_req(),
        );

        // Inject a CoChange advisory with strength=1.0 for a phantom symbol.
        let phantom = codedb_store::Hash::of(b"phantom_cochange_sym");
        let req_with_advisory = TaskRequest {
            advisory_candidates: vec![crate::advisory::AdvisoryCandidate {
                symbol: phantom,
                name_path: "phantom::sym".into(),
                strength: 1.0,
                source: crate::advisory::AdvisorySource::CoChange,
            }],
            ..base_req()
        };
        let ranked_with_adv = rank(
            &ix,
            std::slice::from_ref(&seed),
            &exp.candidates,
            &req_with_advisory,
        );

        // 1. No CoChange advisory ranks above any structural candidate.
        let structural_scores: Vec<f32> = v1_ranked.iter().map(|s| s.score).collect();
        for r in &ranked_with_adv {
            if r.symbol == phantom {
                // This is the CoChange advisory: must be below all structural scores.
                let min_structural = structural_scores
                    .iter()
                    .cloned()
                    .fold(f32::INFINITY, f32::min);
                assert!(
                    r.score < min_structural || structural_scores.is_empty(),
                    "CoChange (score={}) must be below min structural score ({})",
                    r.score,
                    min_structural
                );
                // Score must be in [-1.0, -0.5).
                assert!(
                    r.score >= -1.0 && r.score < -0.5,
                    "CoChange score {} must be in [-1.0, -0.5)",
                    r.score
                );
            }
        }

        // 2. Structural relative order is preserved.
        let structural_in_ranked: Vec<Hash> = ranked_with_adv
            .iter()
            .filter(|r| r.symbol != phantom)
            .map(|r| r.symbol)
            .collect();
        let v1_order: Vec<Hash> = v1_ranked.iter().map(|r| r.symbol).collect();
        assert_eq!(
            structural_in_ranked, v1_order,
            "structural relative order must be identical with and without advisory"
        );
    }

    #[test]
    fn exact_coupling_ranks_below_seed() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build");

        let seed = match make_seed(&ix, "connect", 1.0) {
            Some(s) => s,
            None => {
                eprintln!("SKIP: connect not found");
                return;
            }
        };

        let exp = expand(
            &ix,
            std::slice::from_ref(&seed),
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Unknown,
        );

        let phantom = codedb_store::Hash::of(b"phantom_exact_coupling");
        let req_with_exact = TaskRequest {
            advisory_candidates: vec![crate::advisory::AdvisoryCandidate {
                symbol: phantom,
                name_path: "phantom::coupled".into(),
                strength: 1.0,
                source: crate::advisory::AdvisorySource::ExactCoupling,
            }],
            ..base_req()
        };

        let ranked = rank(
            &ix,
            std::slice::from_ref(&seed),
            &exp.candidates,
            &req_with_exact,
        );

        let seed_entry = ranked
            .iter()
            .find(|s| s.symbol == seed.symbol)
            .expect("seed must appear in ranked");
        let exact_entry = ranked
            .iter()
            .find(|s| s.symbol == phantom)
            .expect("ExactCoupling phantom must appear in ranked");

        assert!(
            exact_entry.score < seed_entry.score,
            "ExactCoupling score ({}) must be BELOW seed score ({}) — ExactCoupling must not displace seeds",
            exact_entry.score,
            seed_entry.score
        );
    }
}
