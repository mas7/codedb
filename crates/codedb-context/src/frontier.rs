//! Blast-radius frontier: exact bidirectional transitive dependency set of the
//! edit-site seeds, tagged by direction, served as a `ContextPacket` section.
//!
//! `Upstream` = inbound callers/referrers (who-relies-on-this — the blast
//! direction). `Downstream` = outbound dependencies (what-this-relies-on).

use serde::{Deserialize, Serialize};

use codedb_resolve::Confidence;
use codedb_store::Hash;

use crate::packet::{EdgeStep, SeedTrace};

/// Direction of a frontier item relative to the edit-site seeds.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrontierDirection {
    /// Inbound: a symbol that (transitively) calls/references a seed.
    ///
    /// This is the blast direction — changing a seed can break these.
    Upstream,
    /// Outbound: a symbol a seed (transitively) depends on.
    Downstream,
}

/// One symbol on the blast-radius frontier, with its exact edge chain.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FrontierItem {
    /// Content-addressed identity of the frontier symbol.
    pub symbol: Hash,
    /// Fully-qualified name path.
    pub name_path: String,
    /// Repo-relative file path of the frontier symbol (empty if unresolved).
    pub file: String,
    /// Direction of this item relative to the seeds.
    pub direction: FrontierDirection,
    /// Hops from the nearest seed (1 = direct neighbour).
    pub depth: u32,
    /// Weakest edge confidence along the path from the seed (fail-closed floor).
    pub min_confidence: Confidence,
    /// Exact edge chain from a seed that justifies this item.
    pub why: Vec<EdgeStep>,
}

/// Result of one frontier computation.
#[derive(Clone, Debug)]
pub struct Frontier {
    /// Frontier items, deterministically ordered.
    pub items: Vec<FrontierItem>,
    /// `true` when the global item cap fired and symbols were suppressed.
    pub truncated: bool,
}

use std::collections::{HashMap, HashSet, VecDeque};

use codedb_query::index::{EdgeRef, Indexes};
use codedb_resolve::{EdgeKind, Endpoint};

/// Maximum BFS depth from a seed (matches `expand::MAX_DEPTH`).
pub const FRONTIER_MAX_DEPTH: u32 = 2;

/// Global cap on total frontier items across both directions.
pub const FRONTIER_MAX_ITEMS: usize = 200;

/// Structural edge kinds that constitute a blast-radius dependency.
///
/// Containment/module edges (`Defines`, `ModuleContains`, `Imports`) are not
/// blast-relevant and are excluded.
fn is_blast_kind(kind: EdgeKind) -> bool {
    matches!(
        kind,
        EdgeKind::Calls | EdgeKind::References | EdgeKind::ImplementsTrait | EdgeKind::TestsCovers
    )
}

/// Stable ordering rank for a direction (Upstream — the blast direction — first).
fn dir_ord(d: FrontierDirection) -> u8 {
    match d {
        FrontierDirection::Upstream => 0,
        FrontierDirection::Downstream => 1,
    }
}

/// BFS one direction over `adjacency`, appending resolved items to `out`.
///
/// `remaining` is the shared global item budget (decremented only for newly
/// admitted symbols); when it hits zero, `truncated` is set and new symbols are
/// suppressed. Seeds are never emitted as their own frontier items.
#[allow(clippy::too_many_arguments)]
fn walk(
    ix: &Indexes,
    seed_ids: &HashSet<Hash>,
    adjacency: &HashMap<Hash, Vec<EdgeRef>>,
    direction: FrontierDirection,
    max_depth: u32,
    floor: Confidence,
    remaining: &mut usize,
    truncated: &mut bool,
    out: &mut Vec<FrontierItem>,
) {
    // best[symbol] = (depth, min_confidence, why) within THIS direction.
    let mut best: HashMap<Hash, (u32, Confidence, Vec<EdgeStep>)> = HashMap::new();
    let mut queue: VecDeque<(Hash, u32, Confidence, Vec<EdgeStep>)> = VecDeque::new();

    // Deterministic seed enqueue order (HashSet iteration is unordered).
    let mut seed_vec: Vec<Hash> = seed_ids.iter().copied().collect();
    seed_vec.sort();
    for sid in &seed_vec {
        queue.push_back((*sid, 0, Confidence::Exact, Vec::new()));
    }

    while let Some((node, depth, path_conf, why)) = queue.pop_front() {
        if depth >= max_depth {
            continue;
        }
        let empty: Vec<EdgeRef> = Vec::new();
        let edges = adjacency.get(&node).unwrap_or(&empty);
        for er in edges {
            if !is_blast_kind(er.kind) {
                continue;
            }
            // Fail-closed: below floor or Unknown edges are not traversed.
            if er.confidence == Confidence::Unknown || er.confidence < floor {
                continue;
            }
            let neighbour = match &er.other {
                Endpoint::Symbol(h) if ix.symbols.contains_key(h) => *h,
                _ => continue,
            };
            if seed_ids.contains(&neighbour) {
                continue;
            }
            let step_conf = path_conf.min(er.confidence);
            let new_depth = depth + 1;
            let mut next_why = why.clone();
            next_why.push(EdgeStep {
                from: node,
                kind: er.kind,
                confidence: er.confidence,
            });

            let improved = match best.get(&neighbour) {
                None => true,
                Some((d, c, _)) => new_depth < *d || (new_depth == *d && step_conf > *c),
            };
            if !improved {
                continue;
            }
            if !best.contains_key(&neighbour) {
                if *remaining == 0 {
                    *truncated = true;
                    continue;
                }
                *remaining -= 1;
            }
            best.insert(neighbour, (new_depth, step_conf, next_why.clone()));
            queue.push_back((neighbour, new_depth, step_conf, next_why));
        }
    }

    for (sym, (depth, min_confidence, why)) in best {
        let sym_fact = ix.symbols.get(&sym);
        let name_path = sym_fact.map(|s| s.name_path.clone()).unwrap_or_default();
        let file = sym_fact
            .and_then(|s| ix.files.get(&s.file))
            .map(|f| f.path.clone())
            .unwrap_or_default();
        out.push(FrontierItem {
            symbol: sym,
            name_path,
            file,
            direction,
            depth,
            min_confidence,
            why,
        });
    }
}

/// Deterministic total order: (direction, depth asc, confidence desc, name_path, symbol).
fn sort_frontier(items: &mut [FrontierItem]) {
    use std::cmp::Reverse;
    items.sort_by(|a, b| {
        (
            dir_ord(a.direction),
            a.depth,
            Reverse(a.min_confidence),
            a.name_path.as_str(),
            a.symbol,
        )
            .cmp(&(
                dir_ord(b.direction),
                b.depth,
                Reverse(b.min_confidence),
                b.name_path.as_str(),
                b.symbol,
            ))
    });
}

/// Compute the blast-radius frontier for `seeds`.
///
/// Walks `ix.edges_in` (Upstream — inbound callers, the blast direction) and
/// `ix.edges_out` (Downstream — outbound deps), each up to `max_depth` hops over
/// blast-relevant structural edges with confidence `>= floor`, capped globally at
/// `max_items`.
#[must_use]
pub fn frontier(
    ix: &Indexes,
    seeds: &[SeedTrace],
    max_depth: u32,
    max_items: usize,
    floor: Confidence,
) -> Frontier {
    let seed_ids: HashSet<Hash> = seeds.iter().map(|s| s.symbol).collect();
    let mut remaining = max_items;
    let mut truncated = false;
    let mut items: Vec<FrontierItem> = Vec::new();

    walk(
        ix,
        &seed_ids,
        &ix.edges_in,
        FrontierDirection::Upstream,
        max_depth,
        floor,
        &mut remaining,
        &mut truncated,
        &mut items,
    );

    walk(
        ix,
        &seed_ids,
        &ix.edges_out,
        FrontierDirection::Downstream,
        max_depth,
        floor,
        &mut remaining,
        &mut truncated,
        &mut items,
    );

    sort_frontier(&mut items);
    Frontier { items, truncated }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_resolve::EdgeKind;

    #[test]
    fn frontier_item_round_trips_serde() {
        let sym = Hash::of(b"caller");
        let item = FrontierItem {
            symbol: sym,
            name_path: "crate::a::caller".into(),
            file: "src/a.rs".into(),
            direction: FrontierDirection::Upstream,
            depth: 1,
            min_confidence: Confidence::Exact,
            why: vec![EdgeStep {
                from: Hash::of(b"target"),
                kind: EdgeKind::Calls,
                confidence: Confidence::Exact,
            }],
        };
        let json = serde_json::to_string(&item).expect("serialize");
        let back: FrontierItem = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.symbol, item.symbol);
        assert_eq!(back.name_path, item.name_path);
        assert_eq!(back.direction, item.direction);
        assert_eq!(back.depth, item.depth);
        assert_eq!(back.min_confidence, item.min_confidence);
        assert_eq!(back.why.len(), 1);
        assert!(
            json.contains("\"Upstream\""),
            "direction tag must serialize"
        );
    }

    use codedb_extract::extract_commit;
    use codedb_query::index::Indexes;
    use codedb_resolve::{resolve_snapshot, ResolveOpts};
    use codedb_store::{read_current, ObjectStore};
    use std::process::Command;

    use crate::packet::SeedSource;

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

    /// `src/a.rs::caller` calls `src/b.rs::target` (Exact cross-file Calls edge).
    fn build_two_file_fixture() -> (tempfile::TempDir, ObjectStore, Hash) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
        std::fs::write(
            repo.join("src/a.rs"),
            b"use crate::b::target;\npub fn caller(){ target(); }\n",
        )
        .expect("write a.rs");
        std::fs::write(repo.join("src/b.rs"), b"pub fn target(){}\n").expect("write b.rs");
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

    fn seed_for(ix: &Indexes, name: &str) -> SeedTrace {
        let id = *ix
            .by_name
            .get(name)
            .and_then(|v| v.first())
            .unwrap_or_else(|| panic!("symbol {name} not in index"));
        SeedTrace {
            symbol: id,
            name_path: ix
                .symbols
                .get(&id)
                .map(|s| s.name_path.clone())
                .unwrap_or_default(),
            source: SeedSource::Explicit,
            strength: 1.0,
        }
    }

    #[test]
    fn upstream_contains_caller_of_target() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let seed = seed_for(&ix, "target");

        let front = frontier(
            &ix,
            &[seed],
            FRONTIER_MAX_DEPTH,
            FRONTIER_MAX_ITEMS,
            Confidence::Probable,
        );

        let up_caller = front.items.iter().find(|fi| {
            fi.direction == FrontierDirection::Upstream && fi.name_path.contains("caller")
        });
        assert!(
            up_caller.is_some(),
            "caller must appear as an Upstream frontier item; items: {:?}",
            front
                .items
                .iter()
                .map(|i| (&i.name_path, i.direction))
                .collect::<Vec<_>>()
        );
        let up_caller = up_caller.expect("checked above");
        assert_eq!(up_caller.file, "src/a.rs", "caller lives in a.rs");
        assert!(
            up_caller.why.iter().any(|s| s.kind == EdgeKind::Calls),
            "upstream justification must include a Calls edge"
        );
    }

    #[test]
    fn downstream_contains_target_from_caller() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let seed = seed_for(&ix, "caller");

        let front = frontier(
            &ix,
            &[seed],
            FRONTIER_MAX_DEPTH,
            FRONTIER_MAX_ITEMS,
            Confidence::Probable,
        );

        let down_target = front.items.iter().find(|fi| {
            fi.direction == FrontierDirection::Downstream
                && fi.name_path.contains("target")
                && !fi.name_path.contains("caller")
        });
        assert!(
            down_target.is_some(),
            "target must appear as a Downstream frontier item; items: {:?}",
            front
                .items
                .iter()
                .map(|i| (&i.name_path, i.direction))
                .collect::<Vec<_>>()
        );
        assert_eq!(down_target.expect("checked").file, "src/b.rs");
    }

    #[test]
    fn seed_is_never_its_own_frontier_item() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let seed = seed_for(&ix, "target");
        let seed_id = seed.symbol;
        let front = frontier(
            &ix,
            &[seed],
            FRONTIER_MAX_DEPTH,
            FRONTIER_MAX_ITEMS,
            Confidence::Probable,
        );
        assert!(
            front.items.iter().all(|fi| fi.symbol != seed_id),
            "no frontier item may be the seed itself"
        );
    }

    #[test]
    fn frontier_is_byte_deterministic_across_calls() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let seed = seed_for(&ix, "target");

        let a = frontier(
            &ix,
            std::slice::from_ref(&seed),
            FRONTIER_MAX_DEPTH,
            FRONTIER_MAX_ITEMS,
            Confidence::Probable,
        );
        let b = frontier(
            &ix,
            &[seed],
            FRONTIER_MAX_DEPTH,
            FRONTIER_MAX_ITEMS,
            Confidence::Probable,
        );

        let ja = serde_json::to_string(&a.items).expect("serialize a");
        let jb = serde_json::to_string(&b.items).expect("serialize b");
        assert_eq!(
            ja, jb,
            "frontier item ordering + content must be byte-identical"
        );
    }

    #[test]
    fn each_symbol_appears_at_most_once_per_direction() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let seed = seed_for(&ix, "target");
        let front = frontier(
            &ix,
            &[seed],
            FRONTIER_MAX_DEPTH,
            FRONTIER_MAX_ITEMS,
            Confidence::Probable,
        );

        let mut seen: std::collections::HashSet<(Hash, u8)> = std::collections::HashSet::new();
        for fi in &front.items {
            let key = (fi.symbol, dir_ord(fi.direction));
            assert!(
                seen.insert(key),
                "duplicate (symbol,direction) in frontier: {}",
                fi.name_path
            );
        }
    }

    #[test]
    fn cap_of_zero_yields_empty_and_truncated() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let seed = seed_for(&ix, "target");
        // Cap 0 with a fixture that has >=1 reachable Probable+ neighbour must truncate.
        let front = frontier(&ix, &[seed], FRONTIER_MAX_DEPTH, 0, Confidence::Probable);
        assert!(front.items.is_empty(), "cap 0 admits no items");
        assert!(
            front.truncated,
            "cap 0 with reachable neighbours must set truncated"
        );
    }

    #[test]
    fn every_step_meets_floor_and_min_confidence_is_the_weakest() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let seed = seed_for(&ix, "target");

        // Floor = Exact: no traversed edge may be below Exact.
        let front = frontier(
            &ix,
            &[seed],
            FRONTIER_MAX_DEPTH,
            FRONTIER_MAX_ITEMS,
            Confidence::Exact,
        );
        for fi in &front.items {
            for step in &fi.why {
                assert!(
                    step.confidence >= Confidence::Exact,
                    "floor=Exact leaked a {:?} edge into {}",
                    step.confidence,
                    fi.name_path
                );
            }
            // min_confidence must equal the weakest edge on the path.
            let weakest = fi
                .why
                .iter()
                .map(|s| s.confidence)
                .fold(Confidence::Exact, Confidence::min);
            assert_eq!(
                fi.min_confidence, weakest,
                "min_confidence for {} must be the weakest edge ({:?}), got {:?}",
                fi.name_path, weakest, fi.min_confidence
            );
        }
    }
}
