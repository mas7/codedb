//! TF-IDF-for-edits co-change weighting with exponential time decay.
//!
//! Two backends implement [`CoChangeBackend`]:
//! - [`EventLog`]: reference oracle (trivially order-independent).
//! - [`StoredDecayed`]: O(1) update with an anchor-based invariant that is
//!   **provably order-independent** (see invariant docs on [`DecayedEntry`]).
//!
//! # Weight formula
//!
//! `weight(pair, now) = Σ contrib_i * decay(at_i, now, HALFLIFE_SECS)`
//!
//! where `decay(at, now, H) = 0.5^((now - at) / H)`.

use std::collections::HashMap;

use codedb_store::Hash;
use serde::{Deserialize, Serialize};

use crate::edges::CoChange;

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Half-life for co-change weight decay: 90 days in seconds.
pub const HALFLIFE_SECS: i64 = 90 * 86_400;

/// Changes touching more than this many files are **dropped entirely** —
/// no pairs are stored, bounding the O(n²) cost and preventing mega-commit pollution.
pub const MAX_FANOUT: usize = 100;

/// Minimum weight for a co-change pair to be surfaced to callers (phase-04 gate).
pub const SURFACE_THRESHOLD: f32 = 0.15;

// ---------------------------------------------------------------------------
// Pure math
// ---------------------------------------------------------------------------

/// IDF-style size weight for a change touching `n_files` files.
///
/// `1.0 / log2(2 + n_files)`.  Larger changes contribute less per-pair.
#[must_use]
pub fn idf_weight(n_files: usize) -> f64 {
    1.0 / ((2 + n_files) as f64).log2()
}

/// Churn balance between two files, in `[0.0, 1.0]`.
///
/// `min(churn_a, churn_b) / max(churn_a, churn_b)`.
/// Returns `0.0` if both are zero.
#[must_use]
pub fn churn_balance(churn_a: u32, churn_b: u32) -> f64 {
    let (mn, mx) = if churn_a <= churn_b {
        (churn_a, churn_b)
    } else {
        (churn_b, churn_a)
    };
    if mx == 0 {
        0.0
    } else {
        mn as f64 / mx as f64
    }
}

/// Exponential decay factor from `at` to `now` with the given `halflife`.
///
/// `0.5^((now - at) / halflife)`.
#[must_use]
pub fn decay(at: i64, now: i64, halflife: i64) -> f64 {
    0.5_f64.powf((now - at) as f64 / halflife as f64)
}

/// Per-change contribution to a pair, before decay.
///
/// `idf_weight(n_files) * churn_balance(churn_a, churn_b)`.
#[must_use]
pub fn pair_contrib(n_files: usize, churn_a: u32, churn_b: u32) -> f64 {
    idf_weight(n_files) * churn_balance(churn_a, churn_b)
}

// ---------------------------------------------------------------------------
// PairUpdate
// ---------------------------------------------------------------------------

/// One co-change event for a canonical file pair `(a <= b)`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PairUpdate {
    /// First file hash (canonical: `a <= b`).
    pub a: Hash,
    /// Second file hash (canonical: `a <= b`).
    pub b: Hash,
    /// Unix timestamp of the change.
    pub at: i64,
    /// Contribution before decay.
    pub contrib: f64,
}

// ---------------------------------------------------------------------------
// CoChangeBackend trait
// ---------------------------------------------------------------------------

/// Trait for co-change storage backends.
pub trait CoChangeBackend {
    /// Record one pair update from one change.
    fn record(&mut self, u: PairUpdate);

    /// Return the decayed weight of pair `(a, b)` at time `now`.
    fn weight(&self, a: Hash, b: Hash, now: i64) -> f32;

    /// Return the co-occurrence count of pair `(a, b)`.
    fn support(&self, a: Hash, b: Hash) -> u32;

    /// Return the last-seen unix timestamp of pair `(a, b)`, or `0` if absent.
    fn last_seen(&self, a: Hash, b: Hash) -> i64;

    /// Return all recorded canonical pairs.
    fn pairs(&self) -> Vec<(Hash, Hash)>;
}

// ---------------------------------------------------------------------------
// EventLog backend (reference oracle)
// ---------------------------------------------------------------------------

/// Co-change backend that stores the full event list per pair.
///
/// Order-independent by construction: `weight(now) = Σ contrib_i * decay(at_i, now)`.
/// Used as a differential oracle against [`StoredDecayed`].
#[derive(Clone, Debug, Default)]
pub struct EventLog {
    entries: HashMap<(Hash, Hash), Vec<(i64, f64)>>,
}

impl EventLog {
    /// Create an empty [`EventLog`].
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }
}

impl CoChangeBackend for EventLog {
    fn record(&mut self, u: PairUpdate) {
        let key = CoChange::pair_key(u.a, u.b);
        self.entries.entry(key).or_default().push((u.at, u.contrib));
    }

    fn weight(&self, a: Hash, b: Hash, now: i64) -> f32 {
        let key = CoChange::pair_key(a, b);
        self.entries
            .get(&key)
            .map(|events| {
                events
                    .iter()
                    .map(|&(at, c)| c * decay(at, now, HALFLIFE_SECS))
                    .sum::<f64>() as f32
            })
            .unwrap_or(0.0)
    }

    fn support(&self, a: Hash, b: Hash) -> u32 {
        let key = CoChange::pair_key(a, b);
        self.entries
            .get(&key)
            .map(|ev| ev.len() as u32)
            .unwrap_or(0)
    }

    fn last_seen(&self, a: Hash, b: Hash) -> i64 {
        let key = CoChange::pair_key(a, b);
        self.entries
            .get(&key)
            .and_then(|ev| ev.iter().map(|&(at, _)| at).max())
            .unwrap_or(0)
    }

    fn pairs(&self) -> Vec<(Hash, Hash)> {
        self.entries.keys().copied().collect()
    }
}

// ---------------------------------------------------------------------------
// StoredDecayed backend
// ---------------------------------------------------------------------------

/// Per-pair state for the [`StoredDecayed`] backend.
///
/// # Invariant
///
/// After any sequence of [`CoChangeBackend::record`] calls (in any order):
/// - `anchor == max(at_i)` over all recorded updates for this pair.
/// - `weight_at_anchor == Σ contrib_i * decay(at_i, anchor, H)`.
///
/// This invariant is **order-independent**: the two update cases below preserve
/// it regardless of the order updates arrive.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DecayedEntry {
    /// Accumulated weight normalized to the anchor timestamp.
    pub weight_at_anchor: f64,
    /// The anchor: always `max(at_i)` over all recorded updates.
    pub anchor: i64,
    /// Number of times this pair appeared together.
    pub support: u32,
    /// Unix timestamp of the most-recent co-change.
    pub last_seen: i64,
}

/// Co-change backend with O(1) incremental update.
///
/// Stores one [`DecayedEntry`] per pair. The anchor-based normalization
/// guarantees that `weight(a, b, now) = entry.weight_at_anchor * decay(anchor, now)`
/// independently of the order in which updates are recorded.
#[derive(Clone, Debug, Default)]
pub struct StoredDecayed {
    entries: HashMap<(Hash, Hash), DecayedEntry>,
}

impl StoredDecayed {
    /// Create an empty [`StoredDecayed`] backend.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Drain all entries into a `Vec` for serialization.
    #[must_use]
    pub fn to_entries(&self) -> Vec<((Hash, Hash), DecayedEntry)> {
        self.entries.iter().map(|(k, v)| (*k, v.clone())).collect()
    }

    /// Reconstruct from a serialized entry list.
    #[must_use]
    pub fn from_entries(entries: Vec<((Hash, Hash), DecayedEntry)>) -> Self {
        Self {
            entries: entries.into_iter().collect(),
        }
    }
}

impl CoChangeBackend for StoredDecayed {
    /// Record one pair update, maintaining the anchor invariant.
    ///
    /// Case 1 (`u.at >= e.anchor`): new event is the most recent.
    ///   - Re-normalise old weight to the new anchor: `old * decay(old_anchor → new_anchor)`.
    ///   - Add `u.contrib` at the new anchor.
    ///   - Update anchor = `u.at`.
    ///
    /// Case 2 (`u.at < e.anchor`): new event is older.
    ///   - Decay the new contribution UP to the existing anchor: `u.contrib * decay(u.at → anchor)`.
    ///   - Add to `weight_at_anchor` without changing the anchor.
    fn record(&mut self, u: PairUpdate) {
        let key = CoChange::pair_key(u.a, u.b);
        match self.entries.get_mut(&key) {
            None => {
                self.entries.insert(
                    key,
                    DecayedEntry {
                        weight_at_anchor: u.contrib,
                        anchor: u.at,
                        support: 1,
                        last_seen: u.at,
                    },
                );
            }
            Some(e) => {
                if u.at >= e.anchor {
                    // Re-normalise existing weight to new anchor, then add new contrib.
                    e.weight_at_anchor =
                        e.weight_at_anchor * decay(e.anchor, u.at, HALFLIFE_SECS) + u.contrib;
                    e.anchor = u.at;
                } else {
                    // Decay the new contrib UP to the existing anchor.
                    e.weight_at_anchor += u.contrib * decay(u.at, e.anchor, HALFLIFE_SECS);
                }
                e.support += 1;
                e.last_seen = e.last_seen.max(u.at);
            }
        }
    }

    fn weight(&self, a: Hash, b: Hash, now: i64) -> f32 {
        let key = CoChange::pair_key(a, b);
        self.entries
            .get(&key)
            .map(|e| (e.weight_at_anchor * decay(e.anchor, now, HALFLIFE_SECS)) as f32)
            .unwrap_or(0.0)
    }

    fn support(&self, a: Hash, b: Hash) -> u32 {
        let key = CoChange::pair_key(a, b);
        self.entries.get(&key).map(|e| e.support).unwrap_or(0)
    }

    fn last_seen(&self, a: Hash, b: Hash) -> i64 {
        let key = CoChange::pair_key(a, b);
        self.entries.get(&key).map(|e| e.last_seen).unwrap_or(0)
    }

    fn pairs(&self) -> Vec<(Hash, Hash)> {
        self.entries.keys().copied().collect()
    }
}

// ---------------------------------------------------------------------------
// Incremental update helper
// ---------------------------------------------------------------------------

/// Ingest one change's file-set into a [`CoChangeBackend`].
///
/// `files` is a slice of `(file_id, churn)`.
///
/// - If fewer than 2 files: no pairs emitted, returns immediately.
/// - If `files.len() > MAX_FANOUT`: the change is **dropped entirely** — no pairs
///   are stored and no support is bumped, bounding the O(n²) cost and preventing
///   mega-commit pollution.
/// - Otherwise: each unordered pair gets `contrib = pair_contrib(n, churn_a, churn_b)`.
pub fn ingest_change<B: CoChangeBackend>(backend: &mut B, files: &[(Hash, u32)], at: i64) {
    let n = files.len();
    // Mega-commits (> MAX_FANOUT files) are dropped entirely: skip the O(n²) loop.
    if !(2..=MAX_FANOUT).contains(&n) {
        return;
    }
    for i in 0..n {
        for j in (i + 1)..n {
            let (a, ca) = files[i];
            let (b, cb) = files[j];
            let (lo, hi) = CoChange::pair_key(a, b);
            backend.record(PairUpdate {
                a: lo,
                b: hi,
                at,
                contrib: pair_contrib(n, ca, cb),
            });
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_resolve::Confidence;
    use proptest::prelude::*;

    fn h(seed: &[u8]) -> Hash {
        Hash::of(seed)
    }

    // ---- pure math ----

    #[test]
    fn idf_weight_decreases_with_size() {
        let w2 = idf_weight(2);
        let w10 = idf_weight(10);
        let w100 = idf_weight(100);
        assert!(w2 > w10, "larger changes should have lower idf weight");
        assert!(w10 > w100);
    }

    #[test]
    fn churn_balance_symmetric() {
        assert!((churn_balance(3, 5) - churn_balance(5, 3)).abs() < 1e-10);
        assert_eq!(churn_balance(0, 0), 0.0);
        assert!((churn_balance(5, 5) - 1.0).abs() < 1e-10);
    }

    #[test]
    fn decay_at_halflife_is_half() {
        let d = decay(0, HALFLIFE_SECS, HALFLIFE_SECS);
        assert!(
            (d - 0.5).abs() < 1e-10,
            "decay at halflife should be 0.5, got {d}"
        );
    }

    // ---- CoChange confidence ----

    #[test]
    fn cochange_confidence_always_probable() {
        let cc = CoChange::new(h(b"a"), h(b"b"), 0.5, 2, 0);
        assert_eq!(cc.confidence, Confidence::Probable);
        assert_ne!(cc.confidence, Confidence::Exact);
    }

    // ---- decay monotonicity ----

    #[test]
    fn decay_monotonicity() {
        let a = h(b"file_a");
        let b = h(b"file_b");
        let at = 0_i64;

        let mut sd = StoredDecayed::new();
        ingest_change(&mut sd, &[(a, 5), (b, 5)], at);

        let w0 = sd.weight(a, b, at) as f64;
        let w1 = sd.weight(a, b, at + 86_400) as f64; // 1 day later
        let w_half = sd.weight(a, b, at + HALFLIFE_SECS) as f64;

        assert!(w1 < w0, "weight should decrease over time: w0={w0} w1={w1}");
        let rel_err = ((w_half - w0 / 2.0) / w0).abs();
        assert!(
            rel_err < 0.001,
            "weight at halflife should be ~half: w0={w0} w_half={w_half} rel_err={rel_err}"
        );
    }

    // ---- pollution bound ----

    #[test]
    fn pollution_bound() {
        let mut sd = StoredDecayed::new();
        let now = 86_400_i64 * 30; // 30 days after epoch
        let at = 0_i64;

        // 102-file mega-change (> MAX_FANOUT=100) → dropped entirely, no pairs stored.
        let mega_files: Vec<(Hash, u32)> = (0u32..102)
            .map(|i| (Hash::of(&i.to_le_bytes()), 1))
            .collect();

        // 2-file focused change with disjoint file ids.
        let fa = Hash::of(&1000_u32.to_le_bytes());
        let fb = Hash::of(&1001_u32.to_le_bytes());

        ingest_change(&mut sd, &mega_files, at);
        ingest_change(&mut sd, &[(fa, 5), (fb, 5)], at);

        // Mega-commit pairs must be completely absent (dropped, not stored with weight=0).
        let mega_support = sd.support(mega_files[0].0, mega_files[1].0);
        assert_eq!(
            mega_support, 0,
            "mega-commit pairs must be absent (support=0, not in graph), got {mega_support}"
        );
        // Only the focused pair should be in the graph.
        assert!(
            sd.pairs()
                .iter()
                .all(|&(a, b)| a == fa || a == fb || b == fa || b == fb),
            "only the focused pair should exist; mega-commit pairs leaked into the graph"
        );

        let focused_w = sd.weight(fa, fb, now) as f64;
        assert!(focused_w > 0.0, "focused pair must have positive weight");
    }

    // ---- EventLog and StoredDecayed agree on exact same inputs ----

    #[test]
    fn backends_agree_simple() {
        let a = h(b"file_a");
        let b = h(b"file_b");
        let now = 1_000_000_i64;

        let updates: Vec<(i64, f64)> = vec![(0, 0.3), (100_000, 0.2), (500_000, 0.1)];

        let mut el = EventLog::new();
        let mut sd = StoredDecayed::new();

        for (at, contrib) in &updates {
            let (lo, hi) = CoChange::pair_key(a, b);
            let u = PairUpdate {
                a: lo,
                b: hi,
                at: *at,
                contrib: *contrib,
            };
            el.record(u.clone());
            sd.record(u);
        }

        let w_el = el.weight(a, b, now) as f64;
        let w_sd = sd.weight(a, b, now) as f64;
        let max_val = w_el.abs().max(w_sd.abs()).max(1e-10);
        let rel_err = (w_el - w_sd).abs() / max_val;
        assert!(
            rel_err < 1e-4,
            "EventLog and StoredDecayed must agree: el={w_el} sd={w_sd}"
        );

        assert_eq!(el.support(a, b), 3);
        assert_eq!(sd.support(a, b), 3);
        assert_eq!(el.last_seen(a, b), 500_000);
        assert_eq!(sd.last_seen(a, b), 500_000);
    }

    // ---- proptest: backends agree on random updates ----

    proptest! {
        #[test]
        fn backends_agree_differential(
            at_values in prop::collection::vec(0_i64..=999_999_999_i64, 1..=15),
            contribs in prop::collection::vec(0.0_f64..=1.0_f64, 1..=15),
        ) {
            let a = h(b"fa");
            let b_hash = h(b"fb");
            let len = at_values.len().min(contribs.len());

            let mut el = EventLog::new();
            let mut sd = StoredDecayed::new();

            for i in 0..len {
                let (lo, hi) = CoChange::pair_key(a, b_hash);
                let u = PairUpdate { a: lo, b: hi, at: at_values[i], contrib: contribs[i] };
                el.record(u.clone());
                sd.record(u);
            }

            // Check agreement at a far-future `now` (original check).
            // With now >> all at_i, both values are near subnormal which can hide bugs.
            let now_far = 2_000_000_000_i64;
            let w_el_far = el.weight(a, b_hash, now_far) as f64;
            let w_sd_far = sd.weight(a, b_hash, now_far) as f64;
            let max_far = w_el_far.abs().max(w_sd_far.abs()).max(1e-12);
            let rel_err_far = (w_el_far - w_sd_far).abs() / max_far;
            prop_assert!(rel_err_far < 1e-4,
                "far-future: EventLog={w_el_far} StoredDecayed={w_sd_far} rel_err={rel_err_far}");

            // Also check at now = max(at_i) — normal-f32 range where bugs are more visible.
            let now_max = at_values[..len].iter().copied().max().unwrap_or(0);
            let w_el_max = el.weight(a, b_hash, now_max) as f64;
            let w_sd_max = sd.weight(a, b_hash, now_max) as f64;
            let max_max = w_el_max.abs().max(w_sd_max.abs()).max(1e-12);
            let rel_err_max = (w_el_max - w_sd_max).abs() / max_max;
            prop_assert!(rel_err_max < 1e-4,
                "at max(at): EventLog={w_el_max} StoredDecayed={w_sd_max} rel_err={rel_err_max}");
        }
    }

    // ---- proptest: StoredDecayed is order-independent ----

    proptest! {
        #[test]
        fn order_independence(
            at_values in prop::collection::vec(0_i64..=999_999_999_i64, 2..=12),
            contribs in prop::collection::vec(0.0_f64..=1.0_f64, 2..=12),
            seed in any::<u64>(),
        ) {
            let a = h(b"fa");
            let b_hash = h(b"fb");
            let (lo, hi) = CoChange::pair_key(a, b_hash);
            let now = 2_000_000_000_i64;
            let len = at_values.len().min(contribs.len());

            let updates: Vec<PairUpdate> = (0..len)
                .map(|i| PairUpdate { a: lo, b: hi, at: at_values[i], contrib: contribs[i] })
                .collect();

            // Forward order.
            let mut sd1 = StoredDecayed::new();
            for u in &updates {
                sd1.record(u.clone());
            }

            // Shuffled order (deterministic LCG).
            let mut shuffled = updates.clone();
            let mut rng = seed;
            for i in (1..shuffled.len()).rev() {
                rng = rng
                    .wrapping_mul(6_364_136_223_846_793_005)
                    .wrapping_add(1_442_695_040_888_963_407);
                let j = (rng >> 33) as usize % (i + 1);
                shuffled.swap(i, j);
            }
            let mut sd2 = StoredDecayed::new();
            for u in &shuffled {
                sd2.record(u.clone());
            }

            let w1 = sd1.weight(lo, hi, now) as f64;
            let w2 = sd2.weight(lo, hi, now) as f64;
            let max_val = w1.abs().max(w2.abs()).max(1e-12);
            let rel_err = (w1 - w2).abs() / max_val;
            prop_assert!(
                rel_err < 1e-4,
                "order dependence detected: fwd={w1} shuffled={w2} rel_err={rel_err}"
            );
        }
    }

    // ---- ingest_change: fewer than 2 files → no update ----

    #[test]
    fn single_file_no_pairs() {
        let mut sd = StoredDecayed::new();
        ingest_change(&mut sd, &[(h(b"a"), 1)], 0);
        assert!(sd.pairs().is_empty());
    }

    // ---- ingest_change: MAX_FANOUT guard ----

    #[test]
    fn max_fanout_zeroes_contrib() {
        // Over-fanout commits are now dropped entirely: no pairs stored at all.
        let files: Vec<(Hash, u32)> = (0u32..=MAX_FANOUT as u32)
            .map(|i| (Hash::of(&i.to_le_bytes()), 1))
            .collect();

        let mut sd = StoredDecayed::new();
        ingest_change(&mut sd, &files, 0);

        // No pairs present — the commit is dropped, nothing is recorded.
        assert!(
            sd.pairs().is_empty(),
            "over-fanout commit must produce no pairs, got {}",
            sd.pairs().len()
        );
    }

    // ---- ingest_change: mega-commit cost guard ----

    #[test]
    fn mega_commit_does_not_explode_storage() {
        // Without the MAX_FANOUT cost guard, a 5 000-file commit would create
        // ≈ 12.5 M pairs, consuming hundreds of MB and taking many seconds.
        // After the fix the function returns immediately → 0 pairs.
        let mut sd = StoredDecayed::new();
        let files: Vec<(Hash, u32)> = (0u32..5000)
            .map(|i| (Hash::of(&i.to_le_bytes()), 1))
            .collect();
        ingest_change(&mut sd, &files, 0);
        assert!(
            sd.pairs().is_empty(),
            "mega-commit (5 000 files > MAX_FANOUT) must store 0 pairs, got {}",
            sd.pairs().len()
        );
    }
}
