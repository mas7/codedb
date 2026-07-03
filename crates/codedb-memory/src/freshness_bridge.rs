//! Freshness decision for recorded reasons: [`reason_still_applies`].
//!
//! Decides whether the reason attached to a [`ChangeFact`] is still current
//! via the [`SupersededBy`][crate::edges::SupersededBy] partial order — the
//! phase-02 change-analogue of the v2 version lattice.
//!
//! **Fail-closed:** targets absent from the change graph return
//! [`ReasonFreshness::Unknown`].  The system never claims a reason
//! [`Applies`][ReasonFreshness::Applies] when it cannot determine the target's
//! history.
//!
//! # Decision algorithm
//!
//! 1. No reason → [`NoReason`][ReasonFreshness::NoReason].
//! 2. Build a target set: `owner.symbols` as `Symbol` targets + constraint
//!    targets from `CouplesWith`/`Invariant{guard_test}`.
//! 3. If the target set is empty, fall back to `owner.files` as `File` targets.
//! 4. If still empty (pure meta-change) → `Unknown`.
//! 5. For each target:
//!    - No `ChangedBy` presence in the graph → `Unknown` (fail-closed).
//!    - `latest_supersession_seq(target) > owner.seq` → `Stale`.
//! 6. All targets passed → `Applies`.

use std::fmt;

use serde::{Deserialize, Serialize};

use crate::change_fact::{ChangeFact, Constraint, FileOrSymbol, Reason};
use crate::edges::Target;
use crate::view::MemoryView;

// ---------------------------------------------------------------------------
// ReasonFreshness
// ---------------------------------------------------------------------------

/// Freshness status of the reason attached to a [`ChangeFact`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ReasonFreshness {
    /// All targets in the reason are still current — no later supersession.
    Applies,
    /// At least one target has been superseded by a change that post-dates the reason.
    Stale,
    /// A target is absent from the change graph; cannot determine freshness (fail-closed).
    Unknown,
    /// The change has no recorded reason.
    NoReason,
}

impl fmt::Display for ReasonFreshness {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Applies => write!(f, "Applies"),
            Self::Stale => write!(f, "Stale"),
            Self::Unknown => write!(f, "Unknown"),
            Self::NoReason => write!(f, "NoReason"),
        }
    }
}

// ---------------------------------------------------------------------------
// latest_supersession_seq
// ---------------------------------------------------------------------------

/// Return the maximum sequence number among all changes that supersede the
/// given target (i.e., the `new_change` side of any
/// [`SupersededBy`][crate::edges::SupersededBy] edge for this target).
///
/// Returns `None` if the target has never been superseded.
#[must_use]
pub fn latest_supersession_seq(view: &MemoryView, target: &Target) -> Option<u64> {
    view.graph
        .superseded_by
        .iter()
        .filter(|sup| sup.target == *target)
        .filter_map(|sup| view.seq_of(&sup.new_change))
        .max()
}

// ---------------------------------------------------------------------------
// resolve_constraint_targets (private)
// ---------------------------------------------------------------------------

/// Extract the resolvable [`Target`]s from the constraints of a [`Reason`].
///
/// - `CouplesWith { other: File(h) }` → `Target::File(h)`.
/// - `CouplesWith { other: Symbol(h) }` → `Target::Symbol(h)`.
/// - `Invariant { guard_test: Some(h) }` → `Target::Symbol(h)` (the test guard).
/// - `Convention` and `Invariant` without a `guard_test` → no target emitted.
fn resolve_constraint_targets(reason: &Reason) -> Vec<Target> {
    reason
        .constraints
        .iter()
        .filter_map(|c| match c {
            Constraint::CouplesWith { other, .. } => Some(match other {
                FileOrSymbol::File(h) => Target::File(*h),
                FileOrSymbol::Symbol(h) => Target::Symbol(*h),
            }),
            Constraint::Invariant {
                guard_test: Some(h),
                ..
            } => Some(Target::Symbol(*h)),
            _ => None,
        })
        .collect()
}

// ---------------------------------------------------------------------------
// reason_still_applies
// ---------------------------------------------------------------------------

/// Decide whether the reason attached to `owner` is still current.
///
/// # Decision rules
///
/// 1. `owner.reason` is `None` → [`ReasonFreshness::NoReason`].
/// 2. Build targets = `owner.symbols` (as [`Target::Symbol`]) ∪
///    [`resolve_constraint_targets`] from the reason's constraints.
/// 3. If targets is empty, fall back to `owner.files` as `Target::File`.
/// 4. If still empty → `Unknown` (fail-closed; cannot decide for a pure
///    meta-change with no code targets).
/// 5. For each target:
///    a. If target has no `ChangedBy` presence in the graph → `Unknown`.
///    b. If [`latest_supersession_seq`]`(target)` > `owner.seq` → `Stale`.
/// 6. After all targets: `Applies`.
///
/// The invariant: this function **never** returns `Applies` when some target
/// has `latest_supersession_seq > owner.seq`.
#[must_use]
pub fn reason_still_applies(view: &MemoryView, owner: &ChangeFact) -> ReasonFreshness {
    let reason = match &owner.reason {
        Some(r) => r,
        None => return ReasonFreshness::NoReason,
    };

    // Build the target set.
    let mut targets: Vec<Target> = owner
        .symbols
        .iter()
        .map(|sc| Target::Symbol(sc.symbol))
        .collect();
    targets.extend(resolve_constraint_targets(reason));

    // Fall back to files if no symbol/constraint targets.
    if targets.is_empty() {
        targets = owner.files.iter().map(|fc| Target::File(fc.file)).collect();
    }

    // Truly empty change — fail-closed.
    if targets.is_empty() {
        return ReasonFreshness::Unknown;
    }

    for target in &targets {
        let key = match target {
            Target::Symbol(h) | Target::File(h) => h,
        };

        // Presence check: there must be at least one exact ChangedBy edge for
        // this target (guards against Symbol/File hash-collision ambiguity).
        let has_presence = view
            .graph
            .changed_by_index
            .get(key)
            .map(|indices| {
                indices
                    .iter()
                    .any(|&i| view.graph.changed_by[i].target == *target)
            })
            .unwrap_or(false);

        if !has_presence {
            return ReasonFreshness::Unknown;
        }

        // Supersession check: a later change superseding this target → Stale.
        if let Some(sup_seq) = latest_supersession_seq(view, target) {
            if sup_seq > owner.seq {
                return ReasonFreshness::Stale;
            }
        }
    }

    ReasonFreshness::Applies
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

    fn make_reason() -> Reason {
        Reason {
            intent: "fix the bug".into(),
            constraints: vec![],
            verification: Verification {
                tests_passed: vec![],
                suite_status: SuiteStatus::AllGreen,
                anchors_at_verify: vec![],
            },
        }
    }

    fn make_fact_sym(
        sym: Hash,
        file: Hash,
        kind: SymbolChangeKind,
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
            reason,
            provenance,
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

    // ---- None reason → NoReason ----

    #[test]
    fn no_reason_returns_no_reason() {
        let sym = h(b"sym");
        let file = h(b"file");
        let fact = make_fact_sym(
            sym,
            file,
            SymbolChangeKind::BodyModified,
            0,
            "c0",
            None,
            Provenance::Observed,
        );
        let view = build_view(std::slice::from_ref(&fact));
        assert_eq!(
            reason_still_applies(&view, &fact),
            ReasonFreshness::NoReason
        );
    }

    // ---- Target never superseded → Applies ----

    #[test]
    fn no_supersession_returns_applies() {
        let sym = h(b"sym_unsup");
        let file = h(b"file_unsup");
        let fact = make_fact_sym(
            sym,
            file,
            SymbolChangeKind::BodyModified,
            0,
            "c-unsup",
            Some(make_reason()),
            Provenance::Rich {
                agent: "agent".into(),
                session: "s".into(),
            },
        );
        let view = build_view(std::slice::from_ref(&fact));
        assert_eq!(reason_still_applies(&view, &fact), ReasonFreshness::Applies);
    }

    // ---- Target superseded later → Stale ----

    #[test]
    fn later_supersession_returns_stale() {
        let sym = h(b"sym_stale");
        let file = h(b"file_stale");

        // fact0: Added sym (no prior → no SupersededBy), has a reason.
        let fact0 = make_fact_sym(
            sym,
            file,
            SymbolChangeKind::Added,
            0,
            "c-stale-0",
            Some(make_reason()),
            Provenance::Rich {
                agent: "a".into(),
                session: "s".into(),
            },
        );

        // fact1: SignatureModified sym → SupersededBy(old=fact0, new=fact1)
        let fact1 = make_fact_sym(
            sym,
            file,
            SymbolChangeKind::SignatureModified,
            1,
            "c-stale-1",
            None,
            Provenance::Observed,
        );

        let view = build_view(&[fact0.clone(), fact1.clone()]);

        // fact0's reason should be Stale: sym was superseded at seq=1 > owner.seq=0.
        assert_eq!(reason_still_applies(&view, &fact0), ReasonFreshness::Stale);
    }

    // ---- Target absent from graph → Unknown ----

    #[test]
    fn absent_target_returns_unknown() {
        let sym = h(b"sym_unknown");
        let file = h(b"file_unknown");

        // Construct a fact with a reason that references a symbol NOT in the
        // change graph.  We do this by building an empty graph and querying
        // a fact that was not ingested.
        let fact = make_fact_sym(
            sym,
            file,
            SymbolChangeKind::BodyModified,
            0,
            "c-unknown",
            Some(make_reason()),
            Provenance::Rich {
                agent: "a".into(),
                session: "s".into(),
            },
        );

        // Empty graph: the fact's targets have no ChangedBy edges.
        let graph = build_from_facts(&[]).expect("build_from_facts on empty slice");
        let mut facts_map = BTreeMap::new();
        facts_map.insert(fact.change_id, fact.clone());
        let view = MemoryView {
            graph,
            facts: facts_map,
            by_seq: vec![fact.change_id],
        };

        assert_eq!(reason_still_applies(&view, &fact), ReasonFreshness::Unknown);
    }

    // ---- Property: NEVER Applies when target has sup_seq > owner.seq ----

    #[test]
    fn property_never_applies_when_superseded_after_owner() {
        let sym = h(b"sym_prop");
        let file = h(b"file_prop");

        let fact0 = make_fact_sym(
            sym,
            file,
            SymbolChangeKind::Added,
            0,
            "c-prop-0",
            Some(make_reason()),
            Provenance::Rich {
                agent: "a".into(),
                session: "s".into(),
            },
        );

        // Multiple successive supersessions.
        let fact1 = make_fact_sym(
            sym,
            file,
            SymbolChangeKind::SignatureModified,
            1,
            "c-prop-1",
            None,
            Provenance::Observed,
        );
        let fact2 = make_fact_sym(
            sym,
            file,
            SymbolChangeKind::SignatureModified,
            2,
            "c-prop-2",
            None,
            Provenance::Observed,
        );

        let view = build_view(&[fact0.clone(), fact1.clone(), fact2.clone()]);

        // fact0.seq = 0, latest_supersession_seq(sym) = 2 > 0 → must NOT be Applies.
        let freshness = reason_still_applies(&view, &fact0);
        assert_ne!(
            freshness,
            ReasonFreshness::Applies,
            "must NOT return Applies when sym was superseded at seq=2 after owner.seq=0"
        );
        assert_eq!(freshness, ReasonFreshness::Stale);
    }
}
