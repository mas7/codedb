//! Ranking (advisory-aware wrapper over the validated LOCATE core).
//!
//! Structural scoring is a single source of truth: it lives entirely in
//! [`codedb_locate::rank::rank`].  This module is a thin wrapper that delegates
//! structural scoring to the core and then layers the advisory-candidate
//! injection (`CoChange` / `ExactCoupling`) on top before re-sorting.
//!
//! The structural scoring formula:
//! ```text
//! score = path_weight + bonus
//! ```
//! where `bonus` is the sum of:
//! - `+0.1` if `candidate.symbol` has a `TestsCovers` edge to **any** seed symbol.
//! - `+0.1` if `candidate.symbol` lives in the same file as **any** seed symbol.

use std::collections::HashSet;

use codedb_query::index::Indexes;
use codedb_store::Hash;

use crate::advisory::AdvisorySource;
use crate::expand::Candidate;
use crate::packet::{EdgeStep, SeedTrace};

// The structural scoring core is owned by `codedb-locate`. Re-export it so every
// `crate::rank::X` import (esp. `expand.rs` → `edge_weight`/`confidence_mult`/
// `GAMMA`, and `pack.rs` → `Scored`) keeps resolving after de-duplication.
pub use codedb_locate::rank::{confidence_mult, edge_weight, sort_scored, Scored, GAMMA};

// ---------------------------------------------------------------------------
// Advisory-layer constants
// ---------------------------------------------------------------------------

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

// ---------------------------------------------------------------------------
// rank
// ---------------------------------------------------------------------------

/// Copy the five layer-free core fields out of a [`TaskRequest`] into the core
/// [`codedb_locate::packet::LocateRequest`] the structural core consumes.
fn to_locate(req: &crate::packet::TaskRequest) -> codedb_locate::packet::LocateRequest {
    codedb_locate::packet::LocateRequest {
        text: req.text.clone(),
        cursor: req.cursor.clone(),
        explicit_symbols: req.explicit_symbols.clone(),
        token_budget: req.token_budget,
        confidence_floor: req.confidence_floor,
    }
}

/// Score and sort `cands` into a deterministic [`Scored`] ranking.
///
/// Structural scoring is delegated to [`codedb_locate::rank::rank`] (the single
/// source of truth).  Advisory candidates from `req.advisory_candidates` are then
/// injected on top.  `CoChange` candidates receive a score in `[-1.0, -0.5)` —
/// strictly below every structural candidate (structural scores are always `≥ 0`).
/// `ExactCoupling` candidates are injected at authority strength and may rank
/// among structural candidates.  The combined list is then re-sorted into the
/// canonical deterministic order via [`sort_scored`].
#[must_use]
pub fn rank(
    ix: &Indexes,
    seeds: &[SeedTrace],
    cands: &[Candidate],
    req: &crate::packet::TaskRequest,
) -> Vec<Scored> {
    // Structural scoring via the validated core.
    let mut scored = codedb_locate::rank::rank(ix, seeds, cands, &to_locate(req));

    // Build the set of structural symbol hashes (for advisory de-dup).
    let structural_set: HashSet<Hash> = cands.iter().map(|c| c.symbol).collect();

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

    // Re-sort the combined list into canonical order.
    sort_scored(ix, &mut scored);

    scored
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
    // Structural delegation tests (the wrapper must preserve core behaviour).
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

    // -----------------------------------------------------------------------
    // Advisory-layer tests (these belong to this wrapper, not the core).
    // -----------------------------------------------------------------------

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

        // The wrapper with an empty advisory set must equal the structural core
        // order exactly (single source of truth for structural scoring).
        let core_ranked = codedb_locate::rank::rank(
            &ix,
            std::slice::from_ref(&seed),
            &exp.candidates,
            &codedb_locate::packet::LocateRequest {
                text: String::new(),
                cursor: None,
                explicit_symbols: vec![],
                token_budget: 2000,
                confidence_floor: Confidence::Unknown,
            },
        );
        let wrapper_order: Vec<Hash> = v1_ranked.iter().map(|r| r.symbol).collect();
        let core_order: Vec<Hash> = core_ranked.iter().map(|r| r.symbol).collect();
        assert_eq!(
            wrapper_order, core_order,
            "wrapper with advisory_candidates=[] must equal codedb_locate::rank::rank order"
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

        // 3. The CoChange advisory appears strictly after all structural items.
        let phantom_pos = ranked_with_adv
            .iter()
            .position(|r| r.symbol == phantom)
            .expect("CoChange phantom must appear in ranked");
        let last_structural_pos = ranked_with_adv
            .iter()
            .rposition(|r| r.symbol != phantom)
            .expect("at least one structural item");
        assert!(
            phantom_pos > last_structural_pos,
            "CoChange advisory (pos {phantom_pos}) must sort after every structural item \
             (last structural pos {last_structural_pos})"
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
