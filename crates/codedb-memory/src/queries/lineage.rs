//! `lineage` — the headline supersession-chain query.
//!
//! Returns the ordered history of *contract changes* to a symbol, newest
//! first, each annotated with its reason and freshness.
//!
//! # Scope
//!
//! Only `SupersededBy` edges contribute to lineage — these represent
//! contract-level changes (`SignatureModified`, `Removed`, `Moved`, `Added`).
//! Pure `BodyModified` history produces **empty** lineage; use
//! [`crate::queries::changed_by::changed_by`] for all touches.
//!
//! # v3 Symbol Scope
//!
//! Lineage is **symbol-scoped** in v3.  The public API takes a symbol
//! [`codedb_store::Hash`] directly — there is no file-target path.
//! File-level lineage and rename-identity following require the v1
//! symbol↔file graph, which is not present in v3 (symbol ids are
//! content-derived and change across renames).  See `LIMITATIONS.md`.
//!
//! # First-parent assumption
//!
//! Lineage walks the first-parent meaning chain (single-writer linear
//! history is the norm). Merge-DAG fan-out is a documented v3 limitation;
//! `--all-parents` support is deferred.

use serde::{Deserialize, Serialize};

use crate::change_fact::{ChangeId, Provenance, Reason, SymbolChangeKind};
use crate::edges::Target;
use crate::freshness_bridge::{reason_still_applies, ReasonFreshness};
use crate::view::MemoryView;
use codedb_store::Hash;

// ---------------------------------------------------------------------------
// LineageEntry
// ---------------------------------------------------------------------------

/// One entry in a symbol's lineage chain.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LineageEntry {
    /// The change that introduced this contract version.
    pub change: ChangeId,
    /// Unix timestamp of the change.
    pub at: i64,
    /// Git commit OID hex, if the change originated from a commit.
    pub commit: Option<String>,
    /// How the symbol was affected (the edge's kind).
    pub kind: SymbolChangeKind,
    /// Agent-supplied reason, or `None`.
    pub reason: Option<Reason>,
    /// Whether the reason is still current.
    pub freshness: ReasonFreshness,
    /// How the change was produced.
    pub provenance: Provenance,
}

// ---------------------------------------------------------------------------
// lineage
// ---------------------------------------------------------------------------

/// Return the supersession chain for a symbol, newest first.
///
/// Collects all [`SupersededBy`][crate::edges::SupersededBy] edges whose
/// target is `Target::Symbol(symbol)`, orders by `new_change` sequence DESC,
/// and for each builds a [`LineageEntry`] from the owner [`ChangeFact`].
///
/// # v3 Symbol Scope
///
/// The function takes a symbol [`Hash`] directly (not a [`crate::edges::Target`])
/// — making the symbol scope type-enforced.  File-level lineage and
/// rename-identity following are not supported in v3; see `LIMITATIONS.md`.
#[must_use]
pub fn lineage(view: &MemoryView, symbol: Hash) -> Vec<LineageEntry> {
    let target = Target::Symbol(symbol);
    let mut entries: Vec<(u64, LineageEntry)> = Vec::new();

    for sup in view
        .graph
        .superseded_by
        .iter()
        .filter(|s| s.target == target)
    {
        if let Some(fact) = view.fact(&sup.new_change) {
            let freshness = reason_still_applies(view, fact);
            entries.push((
                fact.seq,
                LineageEntry {
                    change: fact.change_id,
                    at: fact.at,
                    commit: fact.commit.clone(),
                    kind: sup.kind.clone(),
                    reason: fact.reason.clone(),
                    freshness,
                    provenance: fact.provenance.clone(),
                },
            ));
        }
    }

    // Sort by seq descending (newest first); secondary key = change for determinism.
    entries.sort_by(|(seq_a, ea), (seq_b, eb)| {
        seq_b.cmp(seq_a).then_with(|| eb.change.cmp(&ea.change))
    });

    entries.into_iter().map(|(_, e)| e).collect()
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change_fact::{
        ChangeFact, FileChange, FileOp, Reason, SuiteStatus, SymbolChange, SymbolChangeKind,
        Verification,
    };
    use crate::change_graph::build_from_facts;
    use crate::edges::Target;
    use crate::view::MemoryView;
    use codedb_resolve::Confidence;
    use codedb_store::Hash;
    use std::collections::BTreeMap;

    fn h(seed: &[u8]) -> Hash {
        Hash::of(seed)
    }

    fn make_reason(intent: &str) -> Reason {
        Reason {
            intent: intent.into(),
            constraints: vec![],
            verification: Verification {
                tests_passed: vec![],
                suite_status: SuiteStatus::AllGreen,
                anchors_at_verify: vec![],
            },
        }
    }

    fn make_fact(
        sym: Hash,
        file: Hash,
        path: &str,
        kind: SymbolChangeKind,
        seq: u64,
        seed: &str,
        reason: Option<Reason>,
    ) -> ChangeFact {
        use crate::change_fact::Provenance;
        let diff_blob = Hash::of(seed.as_bytes());
        let input_version = Hash::of(b"snap");
        let files = vec![FileChange {
            file,
            path: path.to_owned(),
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
        let prov = match &reason {
            Some(_) => Provenance::Rich {
                agent: "a".into(),
                session: "s".into(),
            },
            None => Provenance::Observed,
        };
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
            reason,
            provenance: prov,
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

    // ---- chain of 2 signature changes: lineage returns 2 entries, newest first ----

    #[test]
    fn lineage_chain_two_sig_changes() {
        let sym = h(b"sym_lin");
        let file = h(b"file_lin");

        // fact0: Added (no prior → no SupersededBy edge, but we still have it in graph)
        let fact0 = make_fact(
            sym,
            file,
            "src/lib.rs",
            SymbolChangeKind::Added,
            0,
            "c-lin-0",
            Some(make_reason("initial")),
        );

        // fact1: Sig change → SupersededBy(old=fact0, new=fact1)
        let fact1 = make_fact(
            sym,
            file,
            "src/lib.rs",
            SymbolChangeKind::SignatureModified,
            1,
            "c-lin-1",
            Some(make_reason("sig change 1")),
        );

        // fact2: Another Sig change → SupersededBy(old=fact1, new=fact2)
        let fact2 = make_fact(
            sym,
            file,
            "src/lib.rs",
            SymbolChangeKind::SignatureModified,
            2,
            "c-lin-2",
            Some(make_reason("sig change 2")),
        );

        let view = build_view(&[fact0.clone(), fact1.clone(), fact2.clone()]);
        let result = lineage(&view, sym);

        // SupersededBy edges: (fact0→fact1, S) and (fact1→fact2, S).
        // Both new_changes are fact1 and fact2.
        assert_eq!(result.len(), 2, "expected 2 lineage entries");
        // Newest first: fact2 (seq=2) before fact1 (seq=1).
        assert_eq!(
            result[0].change, fact2.change_id,
            "newest entry must be fact2"
        );
        assert_eq!(
            result[1].change, fact1.change_id,
            "older entry must be fact1"
        );

        // fact2 is not superseded → Applies; fact1 IS superseded by fact2 → Stale.
        assert_eq!(result[0].freshness, ReasonFreshness::Applies);
        assert_eq!(result[1].freshness, ReasonFreshness::Stale);

        // Reasons are included.
        assert!(result[0].reason.is_some());
        assert!(result[1].reason.is_some());
    }

    // ---- BodyModified-only history: lineage empty, changed_by non-empty ----

    #[test]
    fn body_modified_only_gives_empty_lineage() {
        let sym = h(b"sym_body");
        let file = h(b"file_body");

        let fact0 = make_fact(
            sym,
            file,
            "src/lib.rs",
            SymbolChangeKind::Added,
            0,
            "c-body-0",
            None,
        );
        let fact1 = make_fact(
            sym,
            file,
            "src/lib.rs",
            SymbolChangeKind::BodyModified,
            1,
            "c-body-1",
            None,
        );

        let view = build_view(&[fact0.clone(), fact1.clone()]);

        // lineage for sym: no SupersededBy edges → empty.
        let lin = lineage(&view, sym);
        assert!(
            lin.is_empty(),
            "BodyModified-only history must produce empty lineage"
        );

        // changed_by must NOT be empty (both facts touched sym).
        let cb = crate::queries::changed_by::changed_by(&view, &Target::Symbol(sym));
        assert!(
            !cb.is_empty(),
            "changed_by must include BodyModified touches"
        );
    }

    // ---- Freshness: lineage entry for owner with later supersession → Stale ----

    #[test]
    fn lineage_freshness_stale_on_later_supersession() {
        let sym = h(b"sym_fresh");
        let file = h(b"file_fresh");

        let fact0 = make_fact(
            sym,
            file,
            "src/lib.rs",
            SymbolChangeKind::Added,
            0,
            "c-fresh-0",
            Some(make_reason("r0")),
        );
        let fact1 = make_fact(
            sym,
            file,
            "src/lib.rs",
            SymbolChangeKind::SignatureModified,
            1,
            "c-fresh-1",
            Some(make_reason("r1")),
        );
        let fact2 = make_fact(
            sym,
            file,
            "src/lib.rs",
            SymbolChangeKind::SignatureModified,
            2,
            "c-fresh-2",
            Some(make_reason("r2")),
        );

        let view = build_view(&[fact0, fact1.clone(), fact2.clone()]);
        let result = lineage(&view, sym);

        // fact2 (seq=2) — un-superseded → Applies.
        // fact1 (seq=1) — superseded by fact2 → Stale.
        assert_eq!(result.len(), 2);
        let entry_fact2 = result
            .iter()
            .find(|e| e.change == fact2.change_id)
            .expect("fact2");
        let entry_fact1 = result
            .iter()
            .find(|e| e.change == fact1.change_id)
            .expect("fact1");
        assert_eq!(entry_fact2.freshness, ReasonFreshness::Applies);
        assert_eq!(entry_fact1.freshness, ReasonFreshness::Stale);
    }

    // ---- Type-enforced symbol scope: lineage takes Hash, not Target ----

    #[test]
    fn lineage_takes_hash_not_target_enforces_symbol_scope() {
        // `fn lineage(view, symbol: Hash)` takes a plain Hash — not a Target enum.
        // This makes the symbol scope type-enforced: there is no file-target code path
        // in the v3 API.  Calling with an unknown hash returns empty.
        let view = build_view(&[]);
        let unknown = h(b"scope_enforcement_unknown");
        assert!(
            lineage(&view, unknown).is_empty(),
            "lineage for unknown symbol must be empty (type-enforced symbol scope)"
        );
    }
}
