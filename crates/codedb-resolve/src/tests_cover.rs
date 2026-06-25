//! Derive [`EdgeKind::TestsCovers`] edges by BFS over `Calls`+`References`
//! edges from test symbols.
//!
//! A *test symbol* is any symbol that satisfies at least one of:
//! - Its `attrs` list contains a string with the substring `"test"` (covers
//!   `#[test]`, `#[tokio::test]`, `#[async_std::test]`, etc.).
//! - Its `name_path` descends from a module whose name matches the
//!   `#[cfg(test)]` convention — detected as a parent symbol with name `"tests"`
//!   or `"test"` and kind `Mod` (best-effort; no type resolution).
//!
//! ## BFS walk
//!
//! Starting from each test symbol, the BFS follows an adjacency map derived
//! from two sources:
//!
//! 1. **`Calls` edges** — `src=Symbol(enc)` → `dst=Symbol(x)`.  Only emitted
//!    when the extractor recorded an `enclosing_symbol` for the call site (i.e.
//!    when the call occurs inside a scope-pushing container such as an `impl`
//!    block).
//!
//! 2. **Direct `RefOccurrence` attribution** — for `CallCallee` refs whose
//!    `enclosing_symbol` is `None` (top-level test functions are the common
//!    case), the ref's byte range is checked against each test symbol's
//!    definition range.  When the ref falls inside the test symbol's def span
//!    and resolves to exactly one local symbol, we treat that as a direct
//!    `Syntactic`-confidence hop.
//!
//! The BFS walks up to `depth` hops from the test symbol; only in-crate
//! `Symbol` destinations are visited.
//!
//! ## Confidence
//!
//! Each `TestsCovers` edge carries the **minimum confidence** along the path
//! from the test symbol to the reached symbol.  A direct `Calls` edge keeps its
//! original confidence; a range-attributed ref hop uses `Syntactic`.
//!
//! ## Deduplication
//!
//! If the same `(test_sym, reached_sym)` pair is reachable via multiple paths,
//! the edge with the **highest** min-confidence is kept.

use std::collections::{HashMap, HashSet, VecDeque};

use codedb_extract::facts::{RefKind, SymbolKind};
use codedb_store::Hash;

use crate::{
    edge::{Confidence, Edge, EdgeKind, Endpoint},
    load::Loaded,
};

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Derive `TestsCovers` edges by BFS over `Calls`+`References` edges and
/// direct range-attributed `CallCallee` ref occurrences.
///
/// `base_edges` must be the slice produced by [`crate::resolve::resolve_edges`].
/// `depth` is the maximum number of hops from a test symbol (the task spec
/// default is 2).
///
/// [`crate::resolve::resolve_edges`]: crate::resolve::resolve_edges
#[must_use]
pub fn derive_tests_covers(loaded: &Loaded, base_edges: &[Edge], depth: usize) -> Vec<Edge> {
    let snap = loaded.root;

    // Identify all test symbols.
    let test_syms = collect_test_symbols(loaded);
    let test_set: HashSet<Hash> = test_syms.iter().copied().collect();

    // Build an adjacency map: Symbol(src_id) → [(Symbol(dst_id), confidence)].
    //
    // Source 1: Calls edges with Symbol src (requires enclosing_symbol from extractor).
    let mut adj = build_adjacency_from_edges(base_edges);

    // Source 2: Direct range attribution for refs without enclosing_symbol.
    //   For each test symbol, find CallCallee refs whose byte range falls inside
    //   the test symbol's def range, then resolve the ref text to a symbol.
    augment_adjacency_from_refs(loaded, &test_set, &mut adj);

    // De-duplication map: (test_id, reached_id) → best_min_confidence.
    let mut best: HashMap<(Hash, Hash), Confidence> = HashMap::new();

    for &test_id in &test_syms {
        bfs_from_test(test_id, &adj, depth, &mut best);
    }

    // Convert best map to Edge vec.
    let mut edges: Vec<Edge> = Vec::with_capacity(best.len());
    for ((test_id, reached_id), conf) in best {
        edges.push(Edge::new(
            EdgeKind::TestsCovers,
            Endpoint::Symbol(test_id),
            Endpoint::Symbol(reached_id),
            conf,
            None,
            None,
            snap,
        ));
    }

    edges
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// BFS from a single test symbol, recording the min-confidence path to every
/// reached in-crate symbol.
fn bfs_from_test(
    test_id: Hash,
    adj: &HashMap<Hash, Vec<(Hash, Confidence)>>,
    depth: usize,
    best: &mut HashMap<(Hash, Hash), Confidence>,
) {
    // Queue entries: (sym_id, min_confidence_so_far, hops_taken)
    let mut queue: VecDeque<(Hash, Confidence, usize)> = VecDeque::new();
    let mut visited: HashSet<Hash> = HashSet::new();
    queue.push_back((test_id, Confidence::Exact, 0));
    visited.insert(test_id);

    while let Some((cur_id, cur_min_conf, hops)) = queue.pop_front() {
        // Emit a TestsCovers edge for every non-test reachable symbol.
        if cur_id != test_id {
            let entry = best.entry((test_id, cur_id)).or_insert(Confidence::Unknown);
            if cur_min_conf > *entry {
                *entry = cur_min_conf;
            }
        }

        // Stop expanding beyond depth.
        if hops >= depth {
            continue;
        }

        if let Some(neighbors) = adj.get(&cur_id) {
            for &(dst_id, edge_conf) in neighbors {
                if !visited.contains(&dst_id) {
                    visited.insert(dst_id);
                    let hop_min = cur_min_conf.min(edge_conf);
                    queue.push_back((dst_id, hop_min, hops + 1));
                }
            }
        }
    }
}

/// Build an adjacency map from `Calls` and `References` edges.
///
/// Only `Symbol(id) → Symbol(id)` hops are included; `External` and `Opaque`
/// destinations are excluded.
fn build_adjacency_from_edges(base_edges: &[Edge]) -> HashMap<Hash, Vec<(Hash, Confidence)>> {
    let mut adj: HashMap<Hash, Vec<(Hash, Confidence)>> = HashMap::new();
    for edge in base_edges {
        if !matches!(edge.kind, EdgeKind::Calls | EdgeKind::References) {
            continue;
        }
        let src_id = match &edge.src {
            Endpoint::Symbol(id) => *id,
            // References edges may have RefOccurrence sources — skip those.
            _ => continue,
        };
        let dst_id = match &edge.dst {
            Endpoint::Symbol(id) => *id,
            _ => continue, // skip External / Opaque
        };
        adj.entry(src_id)
            .or_default()
            .push((dst_id, edge.confidence));
    }
    adj
}

/// Augment the adjacency map with direct `CallCallee` refs that lack an
/// `enclosing_symbol` (common for top-level test functions, because
/// `function_item` does not push a scope frame in the extractor).
///
/// For each test symbol, we check every `CallCallee` ref whose range falls
/// inside the test symbol's definition span.  If the ref text resolves to
/// exactly one local symbol, we add a `Syntactic`-confidence hop.
fn augment_adjacency_from_refs(
    loaded: &Loaded,
    test_ids: &HashSet<Hash>,
    adj: &mut HashMap<Hash, Vec<(Hash, Confidence)>>,
) {
    // Build a map: test_sym_id → (file, def_start_byte, def_end_byte).
    let mut test_ranges: Vec<(Hash, Hash, u32, u32)> = Vec::new(); // (sym_id, file, start, end)
    for sym in &loaded.symbols {
        if test_ids.contains(&sym.id) {
            if let Some(def_range) = loaded.range(sym.def_range) {
                test_ranges.push((sym.id, sym.file, def_range.start_byte, def_range.end_byte));
            }
        }
    }

    // For each CallCallee ref without an enclosing_symbol, attempt attribution.
    for occ in &loaded.refs {
        if occ.kind != RefKind::CallCallee {
            continue;
        }
        if occ.enclosing_symbol.is_some() {
            // Already captured via Calls edges in the base graph.
            continue;
        }

        // Look up the ref's byte position.
        let ref_range = match loaded.range(occ.range) {
            Some(r) => r,
            None => continue,
        };

        // Find which test symbol (if any) contains this ref.
        let enclosing_test = test_ranges.iter().find(|&&(_, file, start, end)| {
            file == occ.file && ref_range.start_byte >= start && ref_range.start_byte < end
        });

        let test_id = match enclosing_test {
            Some(&(sym_id, _, _, _)) => sym_id,
            None => continue,
        };

        // Resolve the ref text to a local symbol.
        let candidates: Vec<_> = loaded
            .symbols
            .iter()
            .filter(|s| s.file == occ.file && s.name == occ.text)
            .collect();

        let resolved = if candidates.len() == 1 {
            candidates
        } else {
            // Try name_path suffix match for qualified names.
            let by_name_path = loaded.symbols_for_name_path(&occ.text);
            if by_name_path.len() == 1 {
                by_name_path
            } else {
                // Ambiguous or not found — skip.
                continue;
            }
        };

        for sym in resolved {
            adj.entry(test_id)
                .or_default()
                .push((sym.id, Confidence::Syntactic));
        }
    }
}

/// Collect the logical ids of all test symbols in the snapshot.
///
/// A symbol is considered a test symbol if:
/// 1. Any attribute string contains the substring `"test"` (case-sensitive), OR
/// 2. Its parent symbol (if any) has `name == "tests" || name == "test"` and
///    `kind == Mod` — a best-effort approximation of `#[cfg(test)]` modules.
fn collect_test_symbols(loaded: &Loaded) -> Vec<Hash> {
    // Build a quick parent-id → SymbolFact map for condition 2.
    let sym_map: HashMap<Hash, &codedb_extract::facts::SymbolFact> =
        loaded.symbols.iter().map(|s| (s.id, s)).collect();

    let mut out: Vec<Hash> = Vec::new();
    for sym in &loaded.symbols {
        if is_test_symbol(sym, &sym_map) {
            out.push(sym.id);
        }
    }
    out
}

/// Return `true` if `sym` qualifies as a test symbol.
fn is_test_symbol(
    sym: &codedb_extract::facts::SymbolFact,
    sym_map: &HashMap<Hash, &codedb_extract::facts::SymbolFact>,
) -> bool {
    // Condition 1: any attribute contains "test".
    if sym.attrs.iter().any(|a| a.contains("test")) {
        return true;
    }

    // Condition 2: parent is a test module.
    if let Some(parent_id) = sym.parent {
        if let Some(&parent) = sym_map.get(&parent_id) {
            if parent.kind == SymbolKind::Mod && (parent.name == "test" || parent.name == "tests") {
                return true;
            }
        }
    }

    false
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edge::{Confidence, Edge, EdgeKind, Endpoint};
    use codedb_store::Hash;

    fn sym(tag: &[u8]) -> Endpoint {
        Endpoint::Symbol(Hash::of(tag))
    }

    fn id(tag: &[u8]) -> Hash {
        Hash::of(tag)
    }

    fn snap() -> Hash {
        Hash::of(b"snap")
    }

    fn calls_edge(src: &[u8], dst: &[u8], conf: Confidence) -> Edge {
        Edge::new(
            EdgeKind::Calls,
            sym(src),
            sym(dst),
            conf,
            None,
            None,
            snap(),
        )
    }

    /// Minimal adjacency: test → A → B (depth 2).
    /// Edge from test→A at Exact, A→B at Probable.
    /// TestsCovers for test→A should be Exact, test→B should be Probable (min).
    #[test]
    fn min_confidence_propagated_along_path() {
        let test_id = id(b"test");
        let a_id = id(b"A");
        let b_id = id(b"B");

        let base = vec![
            calls_edge(b"test", b"A", Confidence::Exact),
            calls_edge(b"A", b"B", Confidence::Probable),
        ];

        let adj = build_adjacency_from_edges(&base);

        let mut best: HashMap<(Hash, Hash), Confidence> = HashMap::new();
        bfs_from_test(test_id, &adj, 2, &mut best);

        assert_eq!(best.get(&(test_id, a_id)), Some(&Confidence::Exact));
        assert_eq!(best.get(&(test_id, b_id)), Some(&Confidence::Probable));
    }

    /// External and Opaque destinations must not appear in the adjacency map.
    #[test]
    fn adjacency_skips_external_and_opaque() {
        let base = vec![
            Edge::new(
                EdgeKind::Calls,
                sym(b"src"),
                Endpoint::External {
                    krate: "std".to_owned(),
                    path: "std::io::read".to_owned(),
                },
                Confidence::Textual,
                None,
                None,
                snap(),
            ),
            Edge::new(
                EdgeKind::Calls,
                sym(b"src"),
                Endpoint::Opaque,
                Confidence::Unknown,
                Some("macro".to_owned()),
                None,
                snap(),
            ),
        ];
        let adj = build_adjacency_from_edges(&base);
        assert!(
            adj.is_empty(),
            "adjacency map must be empty for non-Symbol destinations"
        );
    }
}
