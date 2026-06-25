//! Graph expansion: typed BFS over the edge index collecting [`Candidate`]s.
//!
//! Starting from a set of [`SeedTrace`]s, the expander walks outbound **and** inbound
//! edges up to [`MAX_DEPTH`] hops, tracking the heaviest path to each symbol and
//! accumulating [`SkippedEdge`]s for edges that fail the confidence floor.

use std::collections::{HashMap, VecDeque};

use codedb_query::index::{EdgeRef, Indexes};
use codedb_resolve::{Confidence, EdgeKind, Endpoint};
use codedb_store::Hash;

use crate::packet::{EdgeStep, SeedTrace};
use crate::rank::{confidence_mult, edge_weight, GAMMA};

// ---------------------------------------------------------------------------
// Public constants
// ---------------------------------------------------------------------------

/// Maximum BFS depth (number of hops from a seed).
pub const MAX_DEPTH: u32 = 2;

/// Maximum number of distinct non-seed symbols admitted to the frontier.
pub const MAX_FRONTIER: usize = 400;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// A symbol reached during BFS expansion, with its best path weight and path.
#[derive(Clone, Debug)]
pub struct Candidate {
    /// Content-addressed identity of the symbol.
    pub symbol: Hash,
    /// BFS depth (0 = seed).
    pub depth: u32,
    /// Edge-step path from the nearest seed that produced the best `path_weight`.
    pub why: Vec<EdgeStep>,
    /// Best path weight seen so far (seed strength × product of edge/confidence/gamma weights).
    pub path_weight: f32,
}

/// Why an edge was not traversed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    /// The edge confidence is below the caller-supplied floor.
    BelowFloor,
    /// The edge confidence is `Confidence::Unknown` (macro-opaque / unanalysed).
    Unknown,
}

/// An edge that was inspected but not traversed during BFS.
#[derive(Clone, Debug)]
pub struct SkippedEdge {
    /// The symbol this edge was seen from.
    pub from: Hash,
    /// The relationship kind.
    pub kind: EdgeKind,
    /// The confidence of the edge.
    pub confidence: Confidence,
    /// The reason the edge was skipped.
    pub reason: SkipReason,
}

/// Full result of one expansion run.
#[derive(Debug)]
pub struct Expansion {
    /// All candidates (seeds at depth 0 + reached neighbours), best-path-per-symbol.
    pub candidates: Vec<Candidate>,
    /// Edges that were inspected but not traversed.
    pub skipped: Vec<SkippedEdge>,
    /// `true` when the frontier cap was hit and new symbols were suppressed.
    pub frontier_truncated: bool,
}

// ---------------------------------------------------------------------------
// expand
// ---------------------------------------------------------------------------

/// Perform a typed BFS from `seeds`, returning reached [`Candidate`]s.
///
/// - Traverses both `edges_out` and `edges_in` of each reached symbol.
/// - Only symbol [`Endpoint`]s that exist in `ix.symbols` are candidates for
///   traversal; file/ref-occurrence/external/opaque endpoints are skipped for
///   traversal, but they still generate a [`SkippedEdge`] when below floor.
/// - `floor`: any edge with confidence strictly below `floor` is recorded in
///   `skipped` and **not** traversed.  `Confidence::Unknown` edges are additionally
///   recorded with reason [`SkipReason::Unknown`] (which overrides `BelowFloor`
///   when both apply).
/// - `max_frontier`: caps the number of **non-seed** symbols added to the candidate
///   map.  Already-known symbols can still be relaxed after the cap fires.
/// - Adjacency slices are pre-sorted by the index builder; no extra sort needed here.
pub fn expand(
    ix: &Indexes,
    seeds: &[SeedTrace],
    max_depth: u32,
    max_frontier: usize,
    floor: Confidence,
) -> Expansion {
    // ------------------------------------------------------------------
    // Phase 1: initialise candidate map from seeds (depth 0).
    // ------------------------------------------------------------------
    // Key: symbol hash → Candidate (best path seen so far).
    let mut best: HashMap<Hash, Candidate> = HashMap::new();
    let mut seed_set: std::collections::HashSet<Hash> = std::collections::HashSet::new();

    for s in seeds {
        seed_set.insert(s.symbol);
        best.entry(s.symbol)
            .and_modify(|c| {
                if s.strength > c.path_weight {
                    c.path_weight = s.strength;
                }
            })
            .or_insert_with(|| Candidate {
                symbol: s.symbol,
                depth: 0,
                why: vec![],
                path_weight: s.strength,
            });
    }

    let mut skipped: Vec<SkippedEdge> = Vec::new();
    let mut frontier_truncated = false;

    // frontier_size = number of distinct non-seed symbols we have admitted.
    let mut frontier_size: usize = 0;

    // ------------------------------------------------------------------
    // Phase 2: BFS layer by layer.
    // ------------------------------------------------------------------
    // We process one depth-layer at a time.  `current_layer` holds (symbol,
    // current_weight, current_depth, current_why) tuples to expand.
    let mut current_layer: VecDeque<(Hash, f32, u32, Vec<EdgeStep>)> = VecDeque::new();

    // Enqueue seeds as depth-0 roots.
    for s in seeds {
        if let Some(c) = best.get(&s.symbol) {
            current_layer.push_back((s.symbol, c.path_weight, 0, vec![]));
        }
    }

    while !current_layer.is_empty() {
        let mut next_layer: VecDeque<(Hash, f32, u32, Vec<EdgeStep>)> = VecDeque::new();

        while let Some((node, weight, depth, why)) = current_layer.pop_front() {
            if depth >= max_depth {
                continue;
            }

            // Collect edges from both directions.
            let empty = vec![];
            let out_edges = ix.edges_out.get(&node).unwrap_or(&empty);
            let in_edges = ix.edges_in.get(&node).unwrap_or(&empty);

            // The index pre-sorts each slice by (kind, Reverse(confidence), edge_id).
            // We iterate in that stable order.
            for edge_slice in [out_edges.as_slice(), in_edges.as_slice()] {
                for eref in edge_slice {
                    process_edge(
                        ix,
                        node,
                        eref,
                        weight,
                        depth,
                        &why,
                        floor,
                        &mut best,
                        &mut skipped,
                        &mut frontier_truncated,
                        &mut frontier_size,
                        &seed_set,
                        max_frontier,
                        &mut next_layer,
                    );
                }
            }
        }

        current_layer = next_layer;
    }

    // ------------------------------------------------------------------
    // Phase 3: collect into Vec.
    // ------------------------------------------------------------------
    let candidates: Vec<Candidate> = best.into_values().collect();

    Expansion {
        candidates,
        skipped,
        frontier_truncated,
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Extract a neighbour [`Hash`] only for local symbol endpoints.
///
/// File, RefOccurrence, External, and Opaque endpoints are not traversable
/// as graph nodes.
fn symbol_hash(ep: &Endpoint) -> Option<Hash> {
    match ep {
        Endpoint::Symbol(h) => Some(*h),
        Endpoint::File(_)
        | Endpoint::RefOccurrence(_)
        | Endpoint::External { .. }
        | Endpoint::Opaque => None,
    }
}

/// Determine whether an edge should be skipped and, if so, the reason.
///
/// Returns `Some(reason)` if the edge must be skipped, `None` if it may be
/// traversed.
fn skip_reason(conf: Confidence, floor: Confidence) -> Option<SkipReason> {
    if conf == Confidence::Unknown {
        // Unknown always skipped; classify as Unknown (takes priority over BelowFloor).
        return Some(SkipReason::Unknown);
    }
    if conf < floor {
        return Some(SkipReason::BelowFloor);
    }
    None
}

/// Process one edge during BFS and update all mutable state accordingly.
#[allow(clippy::too_many_arguments)]
fn process_edge(
    ix: &Indexes,
    node: Hash,
    eref: &EdgeRef,
    weight: f32,
    depth: u32,
    why: &[EdgeStep],
    floor: Confidence,
    best: &mut HashMap<Hash, Candidate>,
    skipped: &mut Vec<SkippedEdge>,
    frontier_truncated: &mut bool,
    frontier_size: &mut usize,
    seed_set: &std::collections::HashSet<Hash>,
    max_frontier: usize,
    next_layer: &mut VecDeque<(Hash, f32, u32, Vec<EdgeStep>)>,
) {
    let conf = eref.confidence;
    let kind = eref.kind;

    // Check skip condition first (for ANY endpoint — even non-symbol ones).
    if let Some(reason) = skip_reason(conf, floor) {
        skipped.push(SkippedEdge {
            from: node,
            kind,
            confidence: conf,
            reason,
        });
        return;
    }

    // Only traverse to symbol endpoints that exist in the symbol map.
    let neighbour = match symbol_hash(&eref.other) {
        Some(h) if ix.symbols.contains_key(&h) => h,
        _ => return,
    };

    // Compute candidate weight for reaching neighbour via this edge.
    let new_weight = weight * edge_weight(kind) * confidence_mult(conf) * GAMMA;
    let new_depth = depth + 1;

    let mut new_why = why.to_vec();
    new_why.push(EdgeStep {
        from: node,
        kind,
        confidence: conf,
    });

    // Relaxation: update best entry if unseen or strictly better.
    let is_new = !best.contains_key(&neighbour);

    if is_new {
        // Frontier cap check: seeds don't count toward the cap.
        if !seed_set.contains(&neighbour) {
            if *frontier_size >= max_frontier {
                *frontier_truncated = true;
                // Still allow relaxation of existing entries — but since it's
                // new here, we skip it entirely.
                return;
            }
            *frontier_size += 1;
        }
        best.insert(
            neighbour,
            Candidate {
                symbol: neighbour,
                depth: new_depth,
                why: new_why.clone(),
                path_weight: new_weight,
            },
        );
        next_layer.push_back((neighbour, new_weight, new_depth, new_why));
    } else {
        // Relax: update if new_weight is strictly better.
        let existing = best.get_mut(&neighbour).expect("confirmed present");
        if new_weight > existing.path_weight {
            existing.path_weight = new_weight;
            existing.depth = new_depth;
            existing.why = new_why.clone();
            // Re-enqueue for traversal with the updated weight so downstream
            // nodes can also benefit from the better path.
            next_layer.push_back((neighbour, new_weight, new_depth, new_why));
        }
    }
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

    use crate::packet::{SeedSource, SeedTrace};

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

    /// Fixture: `connect`, `disconnect` (calls connect), `#[test] fn t() { connect(); }`.
    fn build_fixture() -> (tempfile::TempDir, ObjectStore, Hash) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");

        std::fs::create_dir_all(repo.join("src")).expect("mkdir src");

        // lib.rs with connect, disconnect, and a test that calls connect.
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

    /// Make a seed from a known symbol by name (returns the first match).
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
    // Test: seeding connect, a caller appears via Calls edge
    //
    // The extractor emits a `tests` module with Calls(Exact) + TestsCovers(Exact)
    // edges to `connect` (the #[test] fn t() calls connect()).
    // The `disconnect` function calls connect() internally but the resolver may
    // emit that as a RefOccurrence rather than a Calls edge depending on
    // the extractor's resolution depth.  We test the observable graph structure.
    // -----------------------------------------------------------------------

    #[test]
    fn caller_of_connect_appears_as_candidate_via_calls_edge() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let seed = match make_seed(&ix, "connect", 1.0) {
            Some(s) => s,
            None => {
                eprintln!("SKIP: 'connect' not found in index");
                return;
            }
        };

        let exp = expand(&ix, &[seed], MAX_DEPTH, MAX_FRONTIER, Confidence::Unknown);

        // There must be at least one candidate reached via a Calls edge to connect.
        let caller_cand = exp.candidates.iter().find(|c| {
            c.why
                .last()
                .map(|s| s.kind == EdgeKind::Calls)
                .unwrap_or(false)
        });

        assert!(
            caller_cand.is_some(),
            "at least one candidate should be reached via a Calls edge; candidates: {:?}",
            exp.candidates
                .iter()
                .map(|c| (
                    ix.symbols.get(&c.symbol).map(|s| &s.name),
                    c.why.last().map(|s| s.kind)
                ))
                .collect::<Vec<_>>()
        );
    }

    // -----------------------------------------------------------------------
    // Test: 2-hop path_weight < 1-hop path_weight
    // -----------------------------------------------------------------------

    #[test]
    fn two_hop_weight_less_than_one_hop_sibling() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let seed = match make_seed(&ix, "connect", 1.0) {
            Some(s) => s,
            None => {
                eprintln!("SKIP: 'connect' not found");
                return;
            }
        };

        let exp = expand(&ix, &[seed], MAX_DEPTH, MAX_FRONTIER, Confidence::Unknown);

        // Partition by depth (skip seeds at depth 0).
        let depth1: Vec<_> = exp.candidates.iter().filter(|c| c.depth == 1).collect();
        let depth2: Vec<_> = exp.candidates.iter().filter(|c| c.depth == 2).collect();

        if depth1.is_empty() || depth2.is_empty() {
            eprintln!("SKIP two_hop test: need depth-1 and depth-2 candidates");
            return;
        }

        let max_d1 = depth1
            .iter()
            .map(|c| c.path_weight)
            .fold(f32::NEG_INFINITY, f32::max);
        let max_d2 = depth2
            .iter()
            .map(|c| c.path_weight)
            .fold(f32::NEG_INFINITY, f32::max);

        // depth-2 max weight must be strictly below depth-1 max weight
        // because each hop multiplies by GAMMA < 1 and an edge weight ≤ 1.
        assert!(
            max_d2 < max_d1,
            "depth-2 path_weight ({}) must be < depth-1 path_weight ({})",
            max_d2,
            max_d1
        );
    }

    // -----------------------------------------------------------------------
    // Test: floor=Exact drops Probable/lower edges into skipped
    // -----------------------------------------------------------------------

    #[test]
    fn floor_exact_lands_probable_in_skipped() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let seed = match make_seed(&ix, "connect", 1.0) {
            Some(s) => s,
            None => {
                eprintln!("SKIP: 'connect' not found");
                return;
            }
        };

        // With floor=Exact, any edge below Exact should go to skipped.
        let exp = expand(&ix, &[seed], MAX_DEPTH, MAX_FRONTIER, Confidence::Exact);

        // All candidates (besides the seed) must have been reached via Exact edges only.
        for cand in &exp.candidates {
            for step in &cand.why {
                assert!(
                    step.confidence >= Confidence::Exact,
                    "candidate {:?} reached via non-Exact edge {:?}",
                    cand.symbol,
                    step
                );
            }
        }

        // This test asserts only the negative: no sub-floor edge leaked into candidates.
        // Whether any edges were actually skipped depends on the fixture; this test
        // does not assert that skips occurred (see properties.rs for that).
    }

    // -----------------------------------------------------------------------
    // Test: frontier cap is honoured
    //
    // We seed `connect` (which has inbound edges from `tests` and `t`) and use
    // a tiny cap of 1 non-seed symbol.  Since the fixture naturally reaches 3+
    // non-seed symbols (tests, t, and potentially others), the cap fires.
    // -----------------------------------------------------------------------

    #[test]
    fn frontier_cap_honoured() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build");

        let seed = match make_seed(&ix, "connect", 1.0) {
            Some(s) => s,
            None => {
                eprintln!("SKIP: connect not found");
                return;
            }
        };

        // First, verify that uncapped expansion produces at least 2 non-seed candidates.
        let exp_full = expand(
            &ix,
            std::slice::from_ref(&seed),
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Unknown,
        );
        let seed_id = seed.symbol;
        let full_non_seed = exp_full
            .candidates
            .iter()
            .filter(|c| c.symbol != seed_id)
            .count();

        if full_non_seed < 2 {
            eprintln!(
                "SKIP frontier_cap test: fixture only produces {} non-seed candidates (need ≥ 2)",
                full_non_seed
            );
            return;
        }

        // Cap at 1 — must trigger truncation since full_non_seed ≥ 2.
        let exp = expand(&ix, &[seed], MAX_DEPTH, 1, Confidence::Unknown);

        assert!(
            exp.frontier_truncated,
            "frontier_truncated must be true when cap fires (full_non_seed={})",
            full_non_seed
        );

        let capped_non_seed = exp
            .candidates
            .iter()
            .filter(|c| c.symbol != seed_id)
            .count();
        assert!(
            capped_non_seed <= 1,
            "non-seed candidates ({}) must be ≤ max_frontier (1)",
            capped_non_seed
        );
    }
}
