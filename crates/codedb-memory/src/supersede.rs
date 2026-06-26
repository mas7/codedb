//! Derives [`SupersededBy`] edges: contract-level supersession between changes.
//!
//! `BodyModified` edits never emit a supersession — the contract is unchanged.
//! Only `SignatureModified`, `Removed`, `Moved`, and `Added` (when a prior exists)
//! form supersession edges.

use codedb_resolve::Confidence;
use codedb_store::Hash;

use crate::change_fact::{ChangeFact, ChangeId, FileOp, SymbolChangeKind};
use crate::edges::{MovedSource, SupersededBy, Target};

/// Derive [`SupersededBy`] and [`MovedSource`] edges for a single change.
///
/// # Parameters
///
/// - `change`: the new change being processed.
/// - `prior_of`: given a symbol hash, returns the most-recent earlier change that
///   touched that symbol (linear-history approximation; merge history is a documented
///   v3 limitation).  Returns `None` for symbols never seen before.
///
/// # Contract
///
/// For each [`crate::change_fact::SymbolChange`] with a contract-altering kind
/// (`SignatureModified`, `Removed`, `Moved`, `Added`) and a known prior, one
/// [`SupersededBy`] is emitted.
///
/// `BodyModified` → no supersession (body changed, contract unchanged).
/// `Added` with no prior → no supersession (first introduction of the symbol).
///
/// Also emits a [`MovedSource`] for each file with [`FileOp::Renamed`].
pub fn derive_supersession(
    change: &ChangeFact,
    prior_of: &dyn Fn(Hash) -> Option<ChangeId>,
) -> (Vec<SupersededBy>, Vec<MovedSource>) {
    let mut superseded: Vec<SupersededBy> = Vec::new();
    let mut moved: Vec<MovedSource> = Vec::new();

    for sc in &change.symbols {
        let contract_changed = matches!(
            sc.kind,
            SymbolChangeKind::SignatureModified
                | SymbolChangeKind::Removed
                | SymbolChangeKind::Moved
                | SymbolChangeKind::Added
        );

        if !contract_changed {
            continue; // BodyModified → no supersession.
        }

        if let Some(old) = prior_of(sc.symbol) {
            superseded.push(SupersededBy {
                old_change: old,
                new_change: change.change_id,
                target: Target::Symbol(sc.symbol),
                kind: sc.kind.clone(),
                confidence: Confidence::Exact,
            });
        }
        // Added with no prior → nothing to supersede.
    }

    // MovedSource edges from file renames.
    for fc in &change.files {
        if let FileOp::Renamed { from } = &fc.op {
            moved.push(MovedSource {
                old_path: from.clone(),
                new_path: fc.path.clone(),
                change: change.change_id,
            });
        }
    }

    (superseded, moved)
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
    use codedb_store::Hash;

    fn h(seed: &[u8]) -> Hash {
        Hash::of(seed)
    }

    fn make_fact(
        symbols: Vec<SymbolChange>,
        files: Vec<FileChange>,
        seq: u64,
        at: i64,
    ) -> ChangeFact {
        let diff_blob = Hash::of(b"diff");
        let input_version = Hash::of(b"snap");
        let change_id = ChangeFact::compute_change_id(
            &[],
            &Some(format!("commit-{seq}")),
            &input_version,
            &files,
            &symbols,
            &diff_blob,
        );
        ChangeFact {
            change_id,
            parents: vec![],
            commit: Some(format!("commit-{seq}")),
            at,
            seq,
            files,
            symbols,
            diff_blob,
            input_version,
            reason: None,
            provenance: Provenance::Observed,
        }
    }

    fn sym_change(sym: Hash, kind: SymbolChangeKind) -> SymbolChange {
        SymbolChange {
            symbol: sym,
            name_path: format!("crate::{:?}", kind),
            kind,
            confidence: Confidence::Exact,
        }
    }

    // ---- signature-modified with a prior → one SupersededBy ----

    #[test]
    fn signature_modified_with_prior_emits_superseded_by() {
        let sym = h(b"fn_foo");
        let prior_id = h(b"prior-change");

        let fact = make_fact(
            vec![sym_change(sym, SymbolChangeKind::SignatureModified)],
            vec![],
            1,
            1000,
        );

        let (sups, _) = derive_supersession(&fact, &|s| {
            if s == sym {
                Some(prior_id)
            } else {
                None
            }
        });

        assert_eq!(sups.len(), 1);
        assert_eq!(sups[0].old_change, prior_id);
        assert_eq!(sups[0].new_change, fact.change_id);
        assert_eq!(sups[0].kind, SymbolChangeKind::SignatureModified);
        assert_eq!(sups[0].confidence, Confidence::Exact);
        assert!(matches!(sups[0].target, Target::Symbol(s) if s == sym));
    }

    // ---- body-modified → no SupersededBy ----

    #[test]
    fn body_modified_emits_no_supersession() {
        let sym = h(b"fn_bar");
        let prior_id = h(b"prior");

        let fact = make_fact(
            vec![sym_change(sym, SymbolChangeKind::BodyModified)],
            vec![],
            2,
            2000,
        );

        let (sups, _) = derive_supersession(&fact, &|_| Some(prior_id));
        assert!(sups.is_empty(), "BodyModified must not emit SupersededBy");
    }

    // ---- added with no prior → no supersession ----

    #[test]
    fn added_with_no_prior_emits_nothing() {
        let sym = h(b"fn_new");

        let fact = make_fact(
            vec![sym_change(sym, SymbolChangeKind::Added)],
            vec![],
            3,
            3000,
        );

        let (sups, _) = derive_supersession(&fact, &|_| None);
        assert!(sups.is_empty());
    }

    // ---- removed with prior → SupersededBy{kind:Removed} ----

    #[test]
    fn removed_with_prior_emits_superseded_by() {
        let sym = h(b"fn_gone");
        let prior_id = h(b"prior-remove");

        let fact = make_fact(
            vec![sym_change(sym, SymbolChangeKind::Removed)],
            vec![],
            4,
            4000,
        );

        let (sups, _) = derive_supersession(&fact, &|s| {
            if s == sym {
                Some(prior_id)
            } else {
                None
            }
        });

        assert_eq!(sups.len(), 1);
        assert_eq!(sups[0].kind, SymbolChangeKind::Removed);
    }

    // ---- most-recent prior is used ----

    #[test]
    fn most_recent_prior_selected() {
        let sym = h(b"fn_multi");
        let latest_prior = h(b"latest-change");

        let fact = make_fact(
            vec![sym_change(sym, SymbolChangeKind::SignatureModified)],
            vec![],
            5,
            5000,
        );

        // prior_of always returns `latest_prior` regardless — the caller is
        // responsible for maintaining the running map; we just check it flows through.
        let (sups, _) = derive_supersession(&fact, &|_| Some(latest_prior));
        assert_eq!(sups[0].old_change, latest_prior);
    }

    // ---- rename emits MovedSource ----

    #[test]
    fn renamed_file_emits_moved_source() {
        let fact = make_fact(
            vec![],
            vec![FileChange {
                file: h(b"file"),
                path: "src/new_name.rs".into(),
                op: FileOp::Renamed {
                    from: "src/old_name.rs".into(),
                },
                hunks: vec![],
                churn: 0,
            }],
            6,
            6000,
        );

        let (sups, movs) = derive_supersession(&fact, &|_| None);
        assert!(sups.is_empty());
        assert_eq!(movs.len(), 1);
        assert_eq!(movs[0].old_path, "src/old_name.rs");
        assert_eq!(movs[0].new_path, "src/new_name.rs");
    }
}
