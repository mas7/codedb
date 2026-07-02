//! Blast-radius frontier: exact bidirectional transitive dependency set of the
//! edit-site seeds, tagged by direction, served as a `ContextPacket` section.
//!
//! `Upstream` = inbound callers/referrers (who-relies-on-this — the blast
//! direction). `Downstream` = outbound dependencies (what-this-relies-on).

use serde::{Deserialize, Serialize};

use codedb_resolve::Confidence;
use codedb_store::Hash;

use crate::packet::EdgeStep;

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
        assert!(json.contains("\"Upstream\""), "direction tag must serialize");
    }
}
