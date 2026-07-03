//! `untraced_changes` + `trace_rate` — coverage of agent narration.
//!
//! An "untraced" change is one that was observed from git history
//! (`Provenance::Observed`) and has no agent-supplied reason.
//!
//! [`trace_rate`] returns the fraction of facts that ARE traced (have a rich
//! provenance or a reason).  An all-observed ingest yields `trace_rate = 0.0`;
//! a fully narrated codebase yields `1.0`.

use serde::{Deserialize, Serialize};

use crate::change_fact::Provenance;
use crate::queries::changed_by::ChangeRef;
use crate::view::MemoryView;
use codedb_store::Hash;

// ---------------------------------------------------------------------------
// Scope
// ---------------------------------------------------------------------------

/// Scope for [`untraced_changes`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    /// Only changes that touched a specific file.
    File(Hash),
    /// Only changes that touched a specific symbol.
    Symbol(Hash),
    /// All changes in the store.
    All,
}

// ---------------------------------------------------------------------------
// untraced_changes
// ---------------------------------------------------------------------------

/// Return all untraced change-facts in the given scope, ordered by `seq` DESC.
///
/// A change is "untraced" when its [`Provenance`] is `Observed` **and** it
/// has no `reason` — i.e., it was ingested from git history without agent
/// narration.
///
/// `scope` limits the search to a specific file, symbol, or all changes.
#[must_use]
pub fn untraced_changes(view: &MemoryView, scope: &Scope) -> Vec<ChangeRef> {
    let mut refs: Vec<ChangeRef> = view
        .facts
        .values()
        .filter(|fact| matches!(&fact.provenance, Provenance::Observed) && fact.reason.is_none())
        .filter(|fact| match scope {
            Scope::All => true,
            Scope::File(h) => fact.files.iter().any(|fc| fc.file == *h),
            Scope::Symbol(h) => fact.symbols.iter().any(|sc| sc.symbol == *h),
        })
        .map(|fact| ChangeRef {
            change: fact.change_id,
            at: fact.at,
            commit: fact.commit.clone(),
            seq: fact.seq,
            provenance: fact.provenance.clone(),
        })
        .collect();

    refs.sort_by_key(|r| std::cmp::Reverse(r.seq));
    refs
}

// ---------------------------------------------------------------------------
// trace_rate
// ---------------------------------------------------------------------------

/// Fraction of change-facts that are traced (have rich provenance or a reason).
///
/// `traced / (traced + untraced)`.  Returns `1.0` if there are no facts.
#[must_use]
pub fn trace_rate(view: &MemoryView) -> f64 {
    let total = view.facts.len();
    if total == 0 {
        return 1.0;
    }
    // A fact is "traced" if it has a reason OR its provenance is Rich.
    let traced = view
        .facts
        .values()
        .filter(|f| f.reason.is_some() || matches!(&f.provenance, Provenance::Rich { .. }))
        .count();
    traced as f64 / total as f64
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change_fact::{
        ChangeFact, FileChange, FileOp, Provenance, Reason, SuiteStatus, SymbolChange,
        SymbolChangeKind, Verification,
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
        seq: u64,
        seed: &str,
        reason: Option<Reason>,
        provenance: Provenance,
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
            kind: SymbolChangeKind::BodyModified,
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
            reason,
            provenance,
        }
    }

    fn make_reason() -> Reason {
        Reason {
            intent: "fix".into(),
            constraints: vec![],
            verification: Verification {
                tests_passed: vec![],
                suite_status: SuiteStatus::AllGreen,
                anchors_at_verify: vec![],
            },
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

    // ---- untraced_changes returns exactly the observed-path changes ----

    #[test]
    fn untraced_returns_only_observed_no_reason() {
        let sym = h(b"sym_ut");
        let file = h(b"file_ut");

        // Observed, no reason → untraced.
        let observed = make_fact(sym, file, 0, "u0", None, Provenance::Observed);
        // Rich, has reason → traced.
        let rich = make_fact(
            sym,
            file,
            1,
            "u1",
            Some(make_reason()),
            Provenance::Rich {
                agent: "a".into(),
                session: "s".into(),
            },
        );
        // Rich, no reason → traced (rich provenance means narrated).
        let rich_no_reason = make_fact(
            sym,
            file,
            2,
            "u2",
            None,
            Provenance::Rich {
                agent: "a".into(),
                session: "s".into(),
            },
        );

        let view = build_view(&[observed.clone(), rich.clone(), rich_no_reason.clone()]);

        let result = untraced_changes(&view, &Scope::All);
        assert_eq!(result.len(), 1, "exactly one untraced change");
        assert_eq!(result[0].change, observed.change_id);
    }

    // ---- trace_rate correct on mixed history ----

    #[test]
    fn trace_rate_correct_mixed_history() {
        let sym = h(b"sym_tr");
        let file = h(b"file_tr");

        let obs0 = make_fact(sym, file, 0, "tr0", None, Provenance::Observed);
        let obs1 = make_fact(sym, file, 1, "tr1", None, Provenance::Observed);
        let rich = make_fact(
            sym,
            file,
            2,
            "tr2",
            Some(make_reason()),
            Provenance::Rich {
                agent: "a".into(),
                session: "s".into(),
            },
        );

        let view = build_view(&[obs0, obs1, rich]);
        let rate = trace_rate(&view);
        // 1 traced out of 3 total.
        let expected = 1.0 / 3.0;
        assert!(
            (rate - expected).abs() < 1e-10,
            "trace_rate must be 1/3, got {rate}"
        );
    }

    // ---- empty store → trace_rate = 1.0 ----

    #[test]
    fn trace_rate_empty_store_is_one() {
        let graph = build_from_facts(&[]).expect("empty build");
        let view = MemoryView {
            graph,
            facts: BTreeMap::new(),
            by_seq: vec![],
        };
        assert_eq!(trace_rate(&view), 1.0);
    }

    // ---- Scope::File limits results ----

    #[test]
    fn untraced_scope_file_limits_to_file() {
        let sym = h(b"sym_scope");
        let file_a = h(b"file_scope_a");
        let file_b = h(b"file_scope_b");

        let sym2 = h(b"sym_scope2");

        // Build two different facts with different files.
        let diff_blob_a = Hash::of(b"da");
        let diff_blob_b = Hash::of(b"db");
        let iv = Hash::of(b"snap");

        let files_a = vec![FileChange {
            file: file_a,
            path: "a.rs".into(),
            op: FileOp::Modified,
            hunks: vec![],
            churn: 0,
        }];
        let files_b = vec![FileChange {
            file: file_b,
            path: "b.rs".into(),
            op: FileOp::Modified,
            hunks: vec![],
            churn: 0,
        }];
        let syms_a = vec![SymbolChange {
            symbol: sym,
            name_path: "a".into(),
            kind: SymbolChangeKind::BodyModified,
            confidence: Confidence::Exact,
        }];
        let syms_b = vec![SymbolChange {
            symbol: sym2,
            name_path: "b".into(),
            kind: SymbolChangeKind::BodyModified,
            confidence: Confidence::Exact,
        }];

        let id_a = ChangeFact::compute_change_id(
            &[],
            &Some("ca".into()),
            &iv,
            &files_a,
            &syms_a,
            &diff_blob_a,
        );
        let id_b = ChangeFact::compute_change_id(
            &[],
            &Some("cb".into()),
            &iv,
            &files_b,
            &syms_b,
            &diff_blob_b,
        );

        let fact_a = ChangeFact {
            change_id: id_a,
            parents: vec![],
            commit: Some("ca".into()),
            at: 0,
            seq: 0,
            files: files_a,
            symbols: syms_a,
            diff_blob: diff_blob_a,
            input_version: iv,
            reason: None,
            provenance: Provenance::Observed,
        };
        let fact_b = ChangeFact {
            change_id: id_b,
            parents: vec![],
            commit: Some("cb".into()),
            at: 1000,
            seq: 1,
            files: files_b,
            symbols: syms_b,
            diff_blob: diff_blob_b,
            input_version: iv,
            reason: None,
            provenance: Provenance::Observed,
        };

        let view = build_view(&[fact_a.clone(), fact_b.clone()]);

        let result_a = untraced_changes(&view, &Scope::File(file_a));
        assert_eq!(result_a.len(), 1);
        assert_eq!(result_a[0].change, fact_a.change_id);

        let result_b = untraced_changes(&view, &Scope::File(file_b));
        assert_eq!(result_b.len(), 1);
        assert_eq!(result_b[0].change, fact_b.change_id);
    }
}
