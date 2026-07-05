//! P5 — R1 failure lessons on the single Belief atom.
//!
//! When a task regresses a test and then recovers (an R1 repeat-hazard), we
//! record a [`BeliefKind::FailureFact`] anchored to the edited site(s) and the
//! catching test, tier [`Tier::TestVerified`] (T1 by construction — a failure
//! fact cannot be minted without a catching test). It is served as a WARNING,
//! fresh-or-silent, and kept live until the hazard is structurally gone
//! (presence-driven freshness — see [`crate::belief_context::belief_live_status`]).
//! Model-fumbles (R2: no catching test, or the task did not pass) mint nothing.

use std::path::Path;

use codedb_store::{Hash, ObjectStore};

use crate::belief::{
    Belief, BeliefAnchor, BeliefFreshness, BeliefKind, BeliefMode, BeliefProvenance, BeliefStatus,
    FreshnessSource, Tier,
};
use crate::belief_log::append_belief;
use crate::store_log::MemoryError;

/// The observable outcome of one edit task, as seen by the verify step.
#[derive(Clone, Debug)]
pub struct TaskOutcome {
    /// The task ultimately passed (green at the end).
    pub passed: bool,
    /// Tests that flipped fail→pass during the task (regressions the suite caught).
    pub tests_recovered: Vec<Hash>,
    /// Symbols the task edited (candidate hazard sites).
    pub edit_sites: Vec<Hash>,
}

/// The structural decision to record a failure lesson (claim authored separately).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DistilledFailure {
    /// The hazard site(s) the lesson is anchored to.
    pub hazard_symbols: Vec<Hash>,
    /// The test that caught the regression (the T1 witness).
    pub catching_test: Hash,
}

/// R1/R2 filter: mint a failure lesson ONLY for a real caught-and-recovered
/// regression. Returns `None` for R2 fumbles (task did not pass, no catching
/// test, or no edit site).
#[must_use]
pub fn distill_failure(outcome: &TaskOutcome) -> Option<DistilledFailure> {
    if outcome.passed && !outcome.edit_sites.is_empty() {
        if let Some(&catching_test) = outcome.tests_recovered.first() {
            return Some(DistilledFailure {
                hazard_symbols: outcome.edit_sites.clone(),
                catching_test,
            });
        }
    }
    None
}

/// Deposit a FailureFact lesson as a content-addressed [`Belief`].
///
/// Tier is [`Tier::TestVerified`] (T1). Freshness is presence-driven
/// ([`FreshnessSource::AnchorHash`] with the FailureFact special-case in
/// [`crate::belief_context::belief_live_status`]) — the warning stays live until
/// the hazard is gone.
///
/// # Errors
/// Returns [`MemoryError`] if the belief log cannot be written.
pub fn deposit_failure_fact(
    store: &ObjectStore,
    store_root: &Path,
    claim: &str,
    hazard_symbols: &[Hash],
    catching_test: Option<Hash>,
) -> Result<Belief, MemoryError> {
    let anchor = BeliefAnchor {
        symbols: hazard_symbols.to_vec(),
        edge: None,
        test: catching_test,
    };
    let belief = Belief {
        belief_id: Belief::compute_belief_id(&BeliefKind::FailureFact, claim, &anchor),
        kind: BeliefKind::FailureFact,
        claim: claim.to_owned(),
        anchor,
        tier: Tier::TestVerified,
        freshness: BeliefFreshness {
            source: FreshnessSource::AnchorHash,
            stamp: Hash::of(claim.as_bytes()),
            status: BeliefStatus::Fresh,
        },
        provenance: BeliefProvenance {
            task_id: String::new(),
            mode: BeliefMode::AfterN,
            seen_count: 1,
        },
    };
    append_belief(store, store_root, &belief)?;
    Ok(belief)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distill_r1_mints_only_when_task_passed_and_a_test_caught_a_regression() {
        let hazard = Hash::of(b"paginate");
        let test = Hash::of(b"test_paginate");

        // R1: task passed AND a test flipped fail→pass at an edited site → mint.
        let r1 = TaskOutcome {
            passed: true,
            tests_recovered: vec![test],
            edit_sites: vec![hazard],
        };
        let d = distill_failure(&r1).expect("R1 mints");
        assert_eq!(d.hazard_symbols, vec![hazard]);
        assert_eq!(d.catching_test, test);

        // R2a: passed but NO catching test (a fumble / no regression) → None.
        assert!(distill_failure(&TaskOutcome {
            passed: true,
            tests_recovered: vec![],
            edit_sites: vec![hazard],
        })
        .is_none());
        // R2b: a test flipped but the task ultimately did NOT pass → None.
        assert!(distill_failure(&TaskOutcome {
            passed: false,
            tests_recovered: vec![test],
            edit_sites: vec![hazard],
        })
        .is_none());
        // R2c: no edit site → None.
        assert!(distill_failure(&TaskOutcome {
            passed: true,
            tests_recovered: vec![test],
            edit_sites: vec![],
        })
        .is_none());
    }

    #[test]
    fn deposit_failure_fact_is_t1_test_anchored_and_content_addressed() {
        let tmp = tempfile::tempdir().expect("tmp");
        let os = ObjectStore::open(tmp.path()).expect("open");
        let hazard = Hash::of(b"paginate");
        let test = Hash::of(b"test_paginate");

        let b = deposit_failure_fact(
            &os,
            tmp.path(),
            "off-by-one recurs here; re-check the boundary",
            &[hazard],
            Some(test),
        )
        .expect("deposit");
        assert_eq!(b.kind, BeliefKind::FailureFact);
        assert_eq!(b.tier, Tier::TestVerified);
        assert_eq!(b.anchor.symbols, vec![hazard]);
        assert_eq!(b.anchor.test, Some(test));

        let loaded = crate::belief_log::load_beliefs(&os, tmp.path()).expect("load");
        assert!(loaded.iter().any(|x| x.belief_id == b.belief_id));

        let b2 = deposit_failure_fact(
            &os,
            tmp.path(),
            "off-by-one recurs here; re-check the boundary",
            &[hazard],
            Some(test),
        )
        .expect("again");
        assert_eq!(b.belief_id, b2.belief_id);
    }
}
