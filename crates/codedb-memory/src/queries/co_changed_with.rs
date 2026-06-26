//! `co_changed_with` — co-change neighbors, top-k decayed (advisory).
//!
//! Returns the top-`k` co-change neighbors of a file, with exponential time
//! decay applied at `now`.  All results carry [`Confidence::Probable`].
//!
//! **Advisory only**: callers must branch on `Probable` and present
//! `support`/`weight` rather than auto-applying the signal.

use serde::{Deserialize, Serialize};

use crate::cochange::CoChangeBackend;
use crate::view::MemoryView;
use codedb_resolve::Confidence;
use codedb_store::Hash;

// ---------------------------------------------------------------------------
// CoChangeHit
// ---------------------------------------------------------------------------

/// A co-change neighbor with its advisory signal.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct CoChangeHit {
    /// The other file in the co-change pair.
    pub other: Hash,
    /// Decayed co-change weight at `now`.
    pub weight: f32,
    /// Number of changes where both files appeared together.
    pub support: u32,
    /// Unix timestamp of the most-recent co-change.
    pub last_seen: i64,
    /// Always [`Confidence::Probable`] — co-change is a statistical signal,
    /// never an authority claim.
    pub confidence: Confidence,
}

// ---------------------------------------------------------------------------
// co_changed_with
// ---------------------------------------------------------------------------

/// Return the top-`k` co-change neighbors of `file`, decayed to `now`.
///
/// Pairs with zero weight (fully decayed or absent) are excluded.  Ties in
/// weight are broken by `other` hash for deterministic ordering.
///
/// Every hit carries [`Confidence::Probable`].
///
/// # No wall-clock
///
/// `now` must be a passed-in Unix timestamp (seconds).  This function
/// never calls `SystemTime::now()`.
#[must_use]
pub fn co_changed_with(view: &MemoryView, file: Hash, k: usize, now: i64) -> Vec<CoChangeHit> {
    let all_pairs = view.graph.cochange.pairs();

    let mut hits: Vec<CoChangeHit> = all_pairs
        .into_iter()
        .filter_map(|(a, b)| {
            // Only process pairs involving `file`.
            let other = if a == file {
                b
            } else if b == file {
                a
            } else {
                return None;
            };

            let weight = view.graph.cochange.weight(file, other, now);
            if weight == 0.0 {
                return None;
            }

            let support = view.graph.cochange.support(file, other);
            let last_seen = view.graph.cochange.last_seen(file, other);

            Some(CoChangeHit {
                other,
                weight,
                support,
                last_seen,
                confidence: Confidence::Probable,
            })
        })
        .collect();

    // Descending by weight; ties broken by `other` hash for determinism.
    hits.sort_by(|a, b| {
        b.weight
            .partial_cmp(&a.weight)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.other.cmp(&b.other))
    });

    hits.truncate(k);
    hits
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change_fact::{ChangeFact, FileChange, FileOp, Provenance};
    use crate::change_graph::build_from_facts;
    use crate::view::MemoryView;
    use codedb_store::Hash;
    use std::collections::BTreeMap;

    fn h(seed: &[u8]) -> Hash {
        Hash::of(seed)
    }

    fn make_file_fact(files: &[(Hash, &str)], seq: u64, seed: &str) -> ChangeFact {
        let diff_blob = Hash::of(seed.as_bytes());
        let input_version = Hash::of(b"snap");
        let file_changes: Vec<FileChange> = files
            .iter()
            .map(|(fh, path)| FileChange {
                file: *fh,
                path: (*path).to_owned(),
                op: FileOp::Modified,
                hunks: vec![],
                churn: 5,
            })
            .collect();
        let change_id = ChangeFact::compute_change_id(
            &[],
            &Some(seed.to_owned()),
            &input_version,
            &file_changes,
            &[],
            &diff_blob,
        );
        ChangeFact {
            change_id,
            parents: vec![],
            commit: Some(seed.to_owned()),
            at: seq as i64 * 1000,
            seq,
            files: file_changes,
            symbols: vec![],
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

    // ---- top-k is decayed, Probable, deterministic ----

    #[test]
    fn co_changed_with_top_k_decayed_probable_deterministic() {
        let fa = h(b"file_a");
        let fb = h(b"file_b");
        let fc = h(b"file_c");
        let now = 1_000_000_i64;

        // fa co-changes with fb twice, fa co-changes with fc once.
        let fact0 = make_file_fact(&[(fa, "a.rs"), (fb, "b.rs")], 0, "d0");
        let fact1 = make_file_fact(&[(fa, "a.rs"), (fb, "b.rs")], 1, "d1");
        let fact2 = make_file_fact(&[(fa, "a.rs"), (fc, "c.rs")], 2, "d2");

        let view = build_view(&[fact0, fact1, fact2]);

        // top-1: fb should rank higher (support=2 vs support=1).
        let hits = co_changed_with(&view, fa, 1, now);
        assert_eq!(hits.len(), 1);
        assert_eq!(
            hits[0].other, fb,
            "fa's strongest co-change partner must be fb"
        );
        assert_eq!(hits[0].confidence, Confidence::Probable);
        assert!(hits[0].weight > 0.0);
        assert_eq!(hits[0].support, 2);

        // top-2: both fb and fc returned, descending by weight.
        let hits2 = co_changed_with(&view, fa, 2, now);
        assert_eq!(hits2.len(), 2);
        assert!(hits2[0].weight >= hits2[1].weight, "must be descending");

        // Determinism: calling twice gives identical order.
        let hits3 = co_changed_with(&view, fa, 2, now);
        assert_eq!(hits2[0].other, hits3[0].other);
        assert_eq!(hits2[1].other, hits3[1].other);
    }

    // ---- zero-weight pairs excluded ----

    #[test]
    fn zero_weight_excluded() {
        // Set now to a very far future: the f64 decay value underflows to 0.0 when
        // cast to f32. f32 subnormals bottom out at 2^-149 ≈ 1.4e-45; after 200
        // half-lives 0.5^200 ≈ 6.2e-61 which casts to exactly 0.0_f32.
        let fa = h(b"file_decay_a");
        let fb = h(b"file_decay_b");

        let fact = make_file_fact(&[(fa, "a.rs"), (fb, "b.rs")], 0, "decay_fact");
        let view = build_view(&[fact]);

        let far_future = 200 * crate::cochange::HALFLIFE_SECS;
        let hits = co_changed_with(&view, fa, 10, far_future);
        assert!(
            hits.is_empty(),
            "fully-decayed (f32 zero) pair must be excluded; got {} hits",
            hits.len()
        );
    }

    // ---- confidence always Probable ----

    #[test]
    fn all_hits_confidence_probable() {
        let fa = h(b"fa_prob");
        let fb = h(b"fb_prob");
        let fact = make_file_fact(&[(fa, "a.rs"), (fb, "b.rs")], 0, "prob_fact");
        let view = build_view(&[fact]);
        let now = 86_400_i64;

        let hits = co_changed_with(&view, fa, 10, now);
        assert!(!hits.is_empty());
        for hit in &hits {
            assert_eq!(
                hit.confidence,
                Confidence::Probable,
                "all co-change hits must carry Probable confidence"
            );
        }
    }
}
