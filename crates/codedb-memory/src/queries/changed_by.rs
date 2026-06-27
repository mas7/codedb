//! `changed_by` — all changes that touched a target.
//!
//! Uses the O(degree) `changed_by_index` from the phase-02 [`ChangeGraph`]
//! and returns results in descending sequence order (most-recent first).
//!
//! Includes **all** change kinds (`BodyModified`, `SignatureModified`, etc.)
//! — every commit that touched the target is returned.  For contract-level
//! history only, use [`crate::queries::lineage::lineage`].

use serde::{Deserialize, Serialize};

use crate::change_fact::{ChangeId, Provenance};
use crate::edges::Target;
use crate::view::MemoryView;

// ---------------------------------------------------------------------------
// ChangeRef
// ---------------------------------------------------------------------------

/// A lightweight reference to a change that touched a target.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ChangeRef {
    /// The change that touched the target.
    pub change: ChangeId,
    /// Unix timestamp of the change.
    pub at: i64,
    /// Git commit OID hex, if the change originated from a commit.
    pub commit: Option<String>,
    /// Sequence number of the change.
    pub seq: u64,
    /// How the change was produced.
    pub provenance: Provenance,
}

// ---------------------------------------------------------------------------
// changed_by
// ---------------------------------------------------------------------------

/// Return all changes that touched the given target, ordered by `seq` DESC.
///
/// Uses the O(degree) `changed_by_index` from the phase-02 [`ChangeGraph`].
/// Includes all change kinds — body edits, signature changes, additions, removals.
#[must_use]
pub fn changed_by(view: &MemoryView, target: &Target) -> Vec<ChangeRef> {
    let key = match target {
        Target::Symbol(h) | Target::File(h) => h,
    };

    let indices = match view.graph.changed_by_index.get(key) {
        Some(v) => v,
        None => return vec![],
    };

    let mut refs: Vec<ChangeRef> = indices
        .iter()
        .filter_map(|&i| {
            let cb = &view.graph.changed_by[i];
            // Exact target match (guards against Symbol/File hash-collision).
            if cb.target != *target {
                return None;
            }
            view.fact(&cb.change).map(|fact| ChangeRef {
                change: fact.change_id,
                at: fact.at,
                commit: fact.commit.clone(),
                seq: fact.seq,
                provenance: fact.provenance.clone(),
            })
        })
        .collect();

    // Descending by seq (most-recent first).
    refs.sort_by_key(|r| std::cmp::Reverse(r.seq));
    refs
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change_fact::{
        ChangeFact, FileChange, FileOp, Provenance, SymbolChange, SymbolChangeKind,
    };
    use crate::change_graph::build_from_facts;
    use crate::view::MemoryView;
    use codedb_resolve::Confidence;
    use codedb_store::Hash;
    use std::collections::BTreeMap;

    fn h(seed: &[u8]) -> Hash {
        Hash::of(seed)
    }

    fn make_fact(
        sym: Hash,
        file: Hash,
        kind: SymbolChangeKind,
        seq: u64,
        seed: &str,
    ) -> ChangeFact {
        let diff_blob = Hash::of(seed.as_bytes());
        let input_version = Hash::of(b"snap");
        let files = vec![FileChange {
            file,
            path: "src/lib.rs".into(),
            op: FileOp::Modified,
            hunks: vec![],
            churn: 0,
        }];
        let symbols = vec![SymbolChange {
            symbol: sym,
            name_path: "crate::foo".into(),
            kind,
            confidence: Confidence::Exact,
        }];
        let change_id = ChangeFact::compute_change_id(
            &[],
            &Some(seed.to_owned()),
            &input_version,
            &files,
            &symbols,
            &diff_blob,
        );
        ChangeFact {
            change_id,
            parents: vec![],
            commit: Some(seed.to_owned()),
            at: seq as i64 * 1000,
            seq,
            files,
            symbols,
            diff_blob,
            input_version,
            reason: None,
            provenance: Provenance::Observed,
        }
    }

    fn build_view(facts: &[ChangeFact]) -> MemoryView {
        let graph = build_from_facts(facts).expect("build_from_facts");
        let mut map = BTreeMap::new();
        let mut by_seq: Vec<(u64, Hash)> = Vec::new();
        for f in facts {
            map.insert(f.change_id, f.clone());
            by_seq.push((f.seq, f.change_id));
        }
        by_seq.sort_by_key(|(s, _)| *s);
        let by_seq = by_seq.into_iter().map(|(_, id)| id).collect();
        MemoryView {
            graph,
            facts: map,
            by_seq,
        }
    }

    // ---- changed_by includes all kinds (body edits too), seq desc ----

    #[test]
    fn changed_by_includes_body_edits_seq_desc() {
        let sym = h(b"sym_cb");
        let file = h(b"file_cb");

        let fact0 = make_fact(sym, file, SymbolChangeKind::Added, 0, "c0");
        let fact1 = make_fact(sym, file, SymbolChangeKind::BodyModified, 1, "c1");
        let fact2 = make_fact(sym, file, SymbolChangeKind::SignatureModified, 2, "c2");

        let view = build_view(&[fact0.clone(), fact1.clone(), fact2.clone()]);

        let result = changed_by(&view, &Target::Symbol(sym));
        assert_eq!(result.len(), 3, "expected 3 entries (all kinds)");
        // Descending order.
        assert!(
            result.windows(2).all(|w| w[0].seq >= w[1].seq),
            "changed_by must be descending by seq"
        );
        assert_eq!(result[0].seq, 2);
        assert_eq!(result[1].seq, 1);
        assert_eq!(result[2].seq, 0);
    }

    // ---- File target returns all file-touching changes ----

    #[test]
    fn changed_by_file_target_returns_all_touches() {
        let sym = h(b"sym_ft");
        let file = h(b"file_ft");

        let fact0 = make_fact(sym, file, SymbolChangeKind::BodyModified, 0, "cf0");
        let fact1 = make_fact(sym, file, SymbolChangeKind::BodyModified, 1, "cf1");

        let view = build_view(&[fact0.clone(), fact1.clone()]);

        let result = changed_by(&view, &Target::File(file));
        assert_eq!(
            result.len(),
            2,
            "file target must return all touching changes"
        );
    }

    // ---- Unknown target returns empty ----

    #[test]
    fn changed_by_unknown_target_returns_empty() {
        let sym = h(b"sym_unk");
        let file = h(b"file_unk");
        let fact = make_fact(sym, file, SymbolChangeKind::BodyModified, 0, "c-unk");
        let view = build_view(&[fact]);

        let ghost = h(b"ghost_sym_not_in_graph");
        let result = changed_by(&view, &Target::Symbol(ghost));
        assert!(result.is_empty());
    }
}
