//! v3 gate metrics: recall@k, schema_recall_lift, and freshness distribution.

use codedb_freshness::classify::Freshness;

use crate::freshness_bridge::{reason_still_applies, ReasonFreshness};
use crate::view::MemoryView;

/// Proportion of `truth_files` that appear in `surfaced_files`.
///
/// Returns `1.0` when `truth_files` is empty (vacuously perfect recall).
#[must_use]
pub fn recall_at_k(surfaced_files: &[String], truth_files: &[String]) -> f64 {
    if truth_files.is_empty() {
        return 1.0;
    }
    let hits = truth_files
        .iter()
        .filter(|t| surfaced_files.contains(t))
        .count();
    hits as f64 / truth_files.len() as f64
}

/// Simple lift: `with_recall - without_recall`.
///
/// Positive values indicate that the memory arm surfaces more truth files.
#[must_use]
pub fn schema_recall_lift(with_recall: f64, without_recall: f64) -> f64 {
    with_recall - without_recall
}

/// Fraction of served beliefs whose freshness was NOT `Current` — a stale action.
///
/// Fail-closed serving (Task 9) must keep this at `0.0`: a stale belief is
/// WITHHELD, never served as truth. Empty input → `0.0`.
#[must_use]
pub fn stale_action_rate(served: &[Freshness]) -> f64 {
    if served.is_empty() {
        return 0.0;
    }
    let bad = served.iter().filter(|f| **f != Freshness::Current).count();
    bad as f64 / served.len() as f64
}

/// Distribution of reason freshness across all facts in a [`MemoryView`].
#[derive(Debug, Default, PartialEq, Eq)]
pub struct FreshnessDist {
    /// Facts whose reason still applies (no later supersession).
    pub applies: usize,
    /// Facts whose reason is stale (a later change superseded a target).
    pub stale: usize,
    /// Facts whose freshness cannot be determined (fail-closed).
    pub unknown: usize,
    /// Facts with no reason recorded.
    pub no_reason: usize,
}

/// Compute the freshness distribution across all facts in `view`.
///
/// Iterates every [`ChangeFact`][crate::change_fact::ChangeFact] in the view
/// and calls [`reason_still_applies`] on each one.
#[must_use]
pub fn freshness_distribution(view: &MemoryView) -> FreshnessDist {
    let mut dist = FreshnessDist::default();
    for fact in view.facts.values() {
        match reason_still_applies(view, fact) {
            ReasonFreshness::Applies => dist.applies += 1,
            ReasonFreshness::Stale => dist.stale += 1,
            ReasonFreshness::Unknown => dist.unknown += 1,
            ReasonFreshness::NoReason => dist.no_reason += 1,
        }
    }
    dist
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change_fact::{
        ChangeFact, FileChange, FileOp, Provenance, Reason, SuiteStatus, Verification,
    };
    use crate::change_graph::build_from_facts;
    use crate::view::MemoryView;
    use codedb_store::Hash;
    use std::collections::BTreeMap;

    fn h(seed: &[u8]) -> Hash {
        Hash::of(seed)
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

    fn make_file_fact(file_hash: Hash, path: &str, seq: u64, reason: Option<Reason>) -> ChangeFact {
        let diff_blob = Hash::of(format!("diff-{seq}").as_bytes());
        let input_version = Hash::of(b"snap");
        let files = vec![FileChange {
            file: file_hash,
            path: path.to_owned(),
            op: FileOp::Modified,
            hunks: vec![],
            churn: 0,
        }];
        let change_id = ChangeFact::compute_change_id(
            &[],
            &Some(format!("commit-{seq}")),
            &input_version,
            &files,
            &[],
            &diff_blob,
        );
        let provenance = match &reason {
            Some(_) => Provenance::Rich {
                agent: "test".into(),
                session: "s".into(),
            },
            None => Provenance::Observed,
        };
        ChangeFact {
            change_id,
            parents: vec![],
            commit: Some(format!("commit-{seq}")),
            at: seq as i64 * 1000,
            seq,
            files,
            symbols: vec![],
            diff_blob,
            input_version,
            reason,
            provenance,
        }
    }

    #[test]
    fn recall_full_hit() {
        let surfaced = vec!["a.rs".to_owned(), "b.rs".to_owned()];
        let truth = vec!["a.rs".to_owned(), "b.rs".to_owned()];
        assert!((recall_at_k(&surfaced, &truth) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn recall_partial_hit() {
        let surfaced = vec!["a.rs".to_owned()];
        let truth = vec!["a.rs".to_owned(), "b.rs".to_owned()];
        assert!((recall_at_k(&surfaced, &truth) - 0.5).abs() < 1e-9);
    }

    #[test]
    fn recall_zero_hit() {
        let surfaced = vec!["c.rs".to_owned()];
        let truth = vec!["a.rs".to_owned(), "b.rs".to_owned()];
        assert!((recall_at_k(&surfaced, &truth) - 0.0).abs() < 1e-9);
    }

    #[test]
    fn recall_empty_truth_is_one() {
        assert!((recall_at_k(&[], &[]) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn lift_positive() {
        assert!(schema_recall_lift(1.0, 0.0) > 0.0);
    }

    #[test]
    fn lift_negative() {
        assert!(schema_recall_lift(0.5, 0.8) < 0.0);
    }

    #[test]
    fn stale_action_rate_is_zero_when_only_current_served() {
        use codedb_freshness::classify::Freshness::*;
        assert_eq!(stale_action_rate(&[Current, Current]), 0.0);
        assert_eq!(stale_action_rate(&[]), 0.0);
        assert!((stale_action_rate(&[Current, Stale]) - 0.5).abs() < 1e-9);
        assert!((stale_action_rate(&[Unknown]) - 1.0).abs() < 1e-9);
    }

    #[test]
    fn freshness_distribution_fixture() {
        let file_a = h(b"file_a");
        let file_b = h(b"file_b");

        let reason_a = Reason {
            intent: "record and sql_keys co-evolve".into(),
            constraints: vec![],
            verification: Verification {
                tests_passed: vec![],
                suite_status: SuiteStatus::NotRun,
                anchors_at_verify: vec![],
            },
        };
        // fact_a: has a reason, no supersession → Applies
        let fact_a = make_file_fact(file_a, "src/a.rs", 0, Some(reason_a));
        // fact_b: no reason → NoReason
        let fact_b = make_file_fact(file_b, "src/b.rs", 1, None);

        let view = build_view(&[fact_a, fact_b]);
        let dist = freshness_distribution(&view);

        assert_eq!(dist.applies, 1, "fact_a must be Applies");
        assert_eq!(dist.no_reason, 1, "fact_b must be NoReason");
        assert_eq!(dist.stale, 0);
        assert_eq!(dist.unknown, 0);
    }
}
