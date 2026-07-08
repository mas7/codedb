//! Metric primitives for the Phase 06 git-replay benchmark.
//!
//! All functions are deterministic: no unseeded RNG, no hash-map iteration order
//! dependencies.  Where ordering matters (bucket breakdowns, bootstrap samples)
//! the implementation uses `BTreeMap` or sorted `Vec`s.

use std::collections::BTreeSet;

use codedb_context::contracts::{ContractStatus, EdgeContract, FrontierDir, Tier};
use codedb_context::packet::ContextPacket;
use codedb_resolve::EdgeKind;
use codedb_store::Hash;

use crate::types::{ReplayTask, SizeBucket, SurfacedItem};

// ---------------------------------------------------------------------------
// ordered_files
// ---------------------------------------------------------------------------

/// Return a deduplicated, order-preserving list of file paths from `items`.
///
/// Only the first occurrence of each path is kept (later duplicates are dropped).
/// The output order mirrors the iteration order of `items`.
#[must_use]
pub fn ordered_files(items: &[SurfacedItem]) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut result: Vec<String> = Vec::with_capacity(items.len());
    for item in items {
        if seen.insert(item.file.clone()) {
            result.push(item.file.clone());
        }
    }
    result
}

// ---------------------------------------------------------------------------
// recall_at_k
// ---------------------------------------------------------------------------

/// Compute recall@k for `ordered` against the ground-truth set `gt`.
///
/// Returns `None` if `gt` is empty (avoid division-by-zero; caller should skip
/// the data point rather than treating it as 0 or 1).
///
/// `k = usize::MAX` means "consider all items" (packet-size recall).
#[must_use]
pub fn recall_at_k(ordered: &[String], gt: &BTreeSet<String>, k: usize) -> Option<f32> {
    if gt.is_empty() {
        return None;
    }
    let top_k = if k >= ordered.len() {
        ordered
    } else {
        &ordered[..k]
    };
    let hits = top_k.iter().filter(|f| gt.contains(*f)).count();
    Some(hits as f32 / gt.len() as f32)
}

// ---------------------------------------------------------------------------
// ripple_files
// ---------------------------------------------------------------------------

/// The ripple-only ground truth for one replay task: the changed files MINUS the
/// files that the seed (changed-symbol) set already lives in.
///
/// `seed_files` are the parent-side files of the seed symbols (the origin of the
/// change). `other_changed = gt_files \ seed_files` is the observed ripple — the
/// files a change had to touch that are NOT where the edit itself sits. Scoring a
/// blast-radius predictor against `other_changed` (not `gt_files`) makes the test
/// non-circular: a frontier trivially "reaches" the seed's own file, so crediting
/// that would inflate every arm equally and measure nothing.
#[must_use]
pub fn ripple_files(
    gt_files: &BTreeSet<String>,
    seed_files: &BTreeSet<String>,
) -> BTreeSet<String> {
    gt_files.difference(seed_files).cloned().collect()
}

// ---------------------------------------------------------------------------
// frontier_files
// ---------------------------------------------------------------------------

/// Extract a deduplicated, first-seen-order list of file paths from a frontier,
/// with optional direction filtering and seed-file exclusion.
///
/// Rules applied in order:
///
/// 1. Items with an empty `file` field are skipped (unresolved symbols).
/// 2. Items whose `file` is in `seed_files` are skipped (origin of the change;
///    scoring against them would be circular — they are the seeds, not the ripple).
/// 3. If `dir` is `Some(d)`, only items whose `direction == d` are kept.
/// 4. Deduplication: only the first occurrence of each file path is kept, preserving
///    iteration order (so the result is deterministic given a deterministic frontier).
#[must_use]
pub fn frontier_files(
    items: &[codedb_context::frontier::FrontierItem],
    dir: Option<codedb_context::frontier::FrontierDirection>,
    seed_files: &BTreeSet<String>,
) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for fi in items {
        if fi.file.is_empty() || seed_files.contains(&fi.file) {
            continue;
        }
        if let Some(d) = dir {
            if fi.direction != d {
                continue;
            }
        }
        if seen.insert(fi.file.clone()) {
            out.push(fi.file.clone());
        }
    }
    out
}

// ---------------------------------------------------------------------------
// blast_recall
// ---------------------------------------------------------------------------

/// Blast recall: the fraction of the ripple (`other_changed`) that `frontier_files`
/// reaches. `frontier_files` is the deduped, ordered file list surfaced by a
/// blast-radius arm (codedb frontier OR the name-grep caller baseline), already
/// with the seed files removed.
///
/// Returns `None` when `other_changed` is empty (a self-contained commit whose
/// only changed file is the seed's own file — the data point is skipped, exactly
/// as `recall_at_k` skips empty gt).
#[must_use]
pub fn blast_recall(frontier_files: &[String], other_changed: &BTreeSet<String>) -> Option<f32> {
    // Reuses the same ratio semantics as recall_at_k with k = all.
    recall_at_k(frontier_files, other_changed, usize::MAX)
}

// ---------------------------------------------------------------------------
// pass_rate
// ---------------------------------------------------------------------------

/// Fraction of tasks whose edit passed (i.e. `outcomes[i]` is `true`).
///
/// Returns `0.0` for an empty slice.
#[must_use]
pub fn pass_rate(outcomes: &[bool]) -> f32 {
    if outcomes.is_empty() {
        return 0.0;
    }
    let passed = outcomes.iter().filter(|&&p| p).count();
    passed as f32 / outcomes.len() as f32
}

// ---------------------------------------------------------------------------
// TokenStats + tokens_to_correct_edit
// ---------------------------------------------------------------------------

/// Aggregated token statistics split across passed and failed tasks.
///
/// A failed task is deliberately excluded from the "tokens to a correct edit"
/// statistics — a miss is never cheap.
#[derive(Debug, Clone, PartialEq)]
pub struct TokenStats {
    /// Median token count among tasks whose edit passed.
    ///
    /// `None` when no tasks passed.
    pub median_on_pass: Option<f32>,
    /// Mean token count among tasks whose edit passed.
    ///
    /// `None` when no tasks passed.
    pub mean_on_pass: Option<f32>,
    /// Mean token count among tasks whose edit failed.
    ///
    /// `None` when no tasks failed.
    pub tokens_on_failures_mean: Option<f32>,
}

/// Compute token statistics separated by pass/fail outcome.
///
/// `per_task` is a slice of `(token_count, passed)` pairs.
/// Failures are never counted as cheap: they are reported separately in
/// [`TokenStats::tokens_on_failures_mean`] and excluded from median/mean-on-pass.
#[must_use]
pub fn tokens_to_correct_edit(per_task: &[(u32, bool)]) -> TokenStats {
    let mut passing_tokens: Vec<u32> = per_task
        .iter()
        .filter_map(|&(t, passed)| if passed { Some(t) } else { None })
        .collect();
    let failing_tokens: Vec<u32> = per_task
        .iter()
        .filter_map(|&(t, passed)| if !passed { Some(t) } else { None })
        .collect();

    // Median on pass.
    let median_on_pass = if passing_tokens.is_empty() {
        None
    } else {
        passing_tokens.sort_unstable();
        let n = passing_tokens.len();
        if n % 2 == 1 {
            Some(passing_tokens[n / 2] as f32)
        } else {
            Some((passing_tokens[n / 2 - 1] as f32 + passing_tokens[n / 2] as f32) / 2.0)
        }
    };

    // Mean on pass.
    let mean_on_pass = if passing_tokens.is_empty() {
        None
    } else {
        let sum: u64 = passing_tokens.iter().map(|&t| t as u64).sum();
        Some(sum as f32 / passing_tokens.len() as f32)
    };

    // Mean on failures.
    let tokens_on_failures_mean = if failing_tokens.is_empty() {
        None
    } else {
        let sum: u64 = failing_tokens.iter().map(|&t| t as u64).sum();
        Some(sum as f32 / failing_tokens.len() as f32)
    };

    TokenStats {
        median_on_pass,
        mean_on_pass,
        tokens_on_failures_mean,
    }
}

// ---------------------------------------------------------------------------
// connection_surfaced
// ---------------------------------------------------------------------------

/// Return `true` when codedb surfaced a structural blast-radius connection into
/// the changed code.
///
/// Returns `true` iff some `PackedItem` in `packet.items` satisfies BOTH of:
///
/// 1. `item.file` is in `gt_files` (the item is ground-truth relevant), AND
/// 2. `item.why` contains an [`EdgeStep`] whose `kind` is one of `Calls`,
///    `TestsCovers`, or `ImplementsTrait` — i.e. codedb's graph WALK reached it
///    (not just a bare lexical seed).
///
/// **Intra-file connections count.** codedb surfacing "`downcast` is called by
/// `downcast_ref`" is real blast-radius information whether or not the caller is
/// in a different file, and whether or not a whole-file baseline also read it.
/// (The earlier definition required a *cross-file* edge into a file the baseline
/// missed; that is structurally impossible on mono-file-per-module crates like
/// anyhow, where all edges are intra-file, so it under-counted codedb's real
/// connection-finding. codedb's *token* advantage over grep is measured
/// separately by the recall / token metrics.)
///
/// [`EdgeStep`]: codedb_context::packet::EdgeStep
#[must_use]
pub fn connection_surfaced(packet: &ContextPacket, gt_files: &BTreeSet<String>) -> bool {
    packet.items.iter().any(|item| {
        gt_files.contains(&item.file)
            && item.why.iter().any(|step| {
                matches!(
                    step.kind,
                    EdgeKind::Calls | EdgeKind::TestsCovers | EdgeKind::ImplementsTrait
                )
            })
    })
}

// ---------------------------------------------------------------------------
// frontier_surfaced
// ---------------------------------------------------------------------------

/// Return `true` when codedb's served blast-radius frontier reaches at least one
/// ground-truth-changed file.
///
/// Deterministic (no editor): reads `packet.frontier` and `gt_files`. Like
/// [`connection_surfaced`], this credits the frontier reaching relevant code
/// regardless of whether a whole-file baseline also read that file — otherwise
/// mono-file-per-module crates (where the baseline reads the one file) can never
/// register a frontier hit even when codedb computed the blast radius correctly.
#[must_use]
pub fn frontier_surfaced(packet: &ContextPacket, gt_files: &BTreeSet<String>) -> bool {
    packet.frontier.iter().any(|fi| gt_files.contains(&fi.file))
}

// ---------------------------------------------------------------------------
// FrontierScore + score_frontier
// ---------------------------------------------------------------------------

/// Frontier-correctness tally scored against a per-guard-test pass/fail oracle.
///
/// Only **upstream, T1** contracts are scored: their guard test (covering the
/// relier) is the machine-checkable oracle of whether the reliance held.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrontierScore {
    /// Preserved contracts whose guard test PASSED at child (correct firewalls).
    pub preserved_safe: u32,
    /// Preserved contracts whose guard test FAILED at child (silent-regression errors).
    pub preserved_violations: u32,
    /// Renegotiated contracts whose guard test FAILED at child (correct catches).
    pub renegotiated_caught: u32,
    /// Total upstream-T1 contracts whose guard test actually FAILED at child.
    pub actual_breaks: u32,
}

impl FrontierScore {
    /// Fraction of scored Preserved contracts that were actually safe.
    ///
    /// `1.0` when there are no Preserved contracts (vacuous). Below `1.0` means a
    /// served firewall actually broke — the fail-closed gate failure.
    #[must_use]
    pub fn preserved_precision(&self) -> f32 {
        let denom = self.preserved_safe + self.preserved_violations;
        if denom == 0 {
            1.0
        } else {
            self.preserved_safe as f32 / denom as f32
        }
    }

    /// Fraction of actual breaks that were served as Renegotiated.
    ///
    /// `1.0` when nothing actually broke (vacuous).
    #[must_use]
    pub fn renegotiated_recall(&self) -> f32 {
        if self.actual_breaks == 0 {
            1.0
        } else {
            self.renegotiated_caught as f32 / self.actual_breaks as f32
        }
    }
}

/// Score a served frontier against a guard-test oracle `passed(test_hash) -> Option<bool>`.
///
/// `Some(true)` = the guard test passed at child, `Some(false)` = failed, `None` =
/// no result (guard could not be run) — such contracts are skipped. Only
/// `Upstream` + `Tier::T1` contracts with a runnable guard are counted.
#[must_use]
pub fn score_frontier(
    contracts: &[EdgeContract],
    passed: &dyn Fn(&Hash) -> Option<bool>,
) -> FrontierScore {
    let mut s = FrontierScore {
        preserved_safe: 0,
        preserved_violations: 0,
        renegotiated_caught: 0,
        actual_breaks: 0,
    };
    for c in contracts {
        if c.direction != FrontierDir::Upstream || c.tier != Tier::T1 {
            continue;
        }
        let guard = match &c.guard_test {
            Some(g) => g,
            None => continue,
        };
        let test_passed = match passed(guard) {
            Some(p) => p,
            None => continue,
        };
        let broke = !test_passed;
        if broke {
            s.actual_breaks += 1;
        }
        match c.status {
            ContractStatus::Preserved => {
                if broke {
                    s.preserved_violations += 1;
                } else {
                    s.preserved_safe += 1;
                }
            }
            ContractStatus::Renegotiated => {
                if broke {
                    s.renegotiated_caught += 1;
                }
            }
        }
    }
    s
}

// ---------------------------------------------------------------------------
// bootstrap_ci
// ---------------------------------------------------------------------------

/// Compute a 95% percentile bootstrap confidence interval by resampling with
/// replacement using a deterministic seeded LCG.
///
/// # Determinism guarantee
///
/// Same `(samples, iters, seed)` always produces identical `(lo, hi)`.
/// The LCG update rule is:
/// ```text
/// state = state.wrapping_mul(6364136223846793005)
///              .wrapping_add(1442695040888963407)
/// index = (state >> 33) % n
/// ```
///
/// # Empty / zero-iter input
///
/// Returns `(0.0, 0.0)` when `samples` is empty **or** when `iters == 0`
/// (documented contract; both guard against an empty `means` slice panic).
#[must_use]
pub fn bootstrap_ci(samples: &[f32], iters: usize, seed: u64) -> (f32, f32) {
    let n = samples.len();
    if n == 0 || iters == 0 {
        return (0.0, 0.0);
    }

    let mut state = seed;
    let mut means: Vec<f32> = Vec::with_capacity(iters);

    for _ in 0..iters {
        let mut sum = 0.0_f32;
        for _ in 0..n {
            // Advance LCG.
            state = state
                .wrapping_mul(6_364_136_223_846_793_005)
                .wrapping_add(1_442_695_040_888_963_407);
            let idx = ((state >> 33) as usize) % n;
            sum += samples[idx];
        }
        means.push(sum / n as f32);
    }

    means.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));

    // 2.5th and 97.5th percentiles.
    let lo_idx = (0.025 * iters as f32) as usize;
    let hi_idx = ((0.975 * iters as f32) as usize).min(iters.saturating_sub(1));
    let lo = means[lo_idx];
    let hi = means[hi_idx];
    (lo, hi)
}

// ---------------------------------------------------------------------------
// bucket
// ---------------------------------------------------------------------------

/// Classify a replay task into a [`SizeBucket`] by ground-truth file count.
#[must_use]
pub fn bucket(task: &ReplayTask) -> SizeBucket {
    SizeBucket::of(task.gt_files.len())
}

// ---------------------------------------------------------------------------
// P6: longitudinal_slope
// ---------------------------------------------------------------------------

/// Ordinary-least-squares slope of `y` over integer positions `0..y.len()`.
///
/// Deterministic. Returns `0.0` for fewer than two points or a degenerate
/// x-variance. A task-N+1 < task-N (compounding) effect on served cost shows
/// as a **negative** slope; a growing served recall shows as a **positive** slope.
#[must_use]
pub fn longitudinal_slope(y: &[f32]) -> f32 {
    let n = y.len();
    if n < 2 {
        return 0.0;
    }
    let nf = n as f32;
    let sum_x: f32 = (0..n).map(|i| i as f32).sum();
    let sum_y: f32 = y.iter().sum();
    let sum_xy: f32 = y.iter().enumerate().map(|(i, &v)| i as f32 * v).sum();
    let sum_xx: f32 = (0..n).map(|i| (i as f32) * (i as f32)).sum();
    let denom = nf * sum_xx - sum_x * sum_x;
    if denom.abs() < f32::EPSILON {
        return 0.0;
    }
    (nf * sum_xy - sum_x * sum_y) / denom
}

// ---------------------------------------------------------------------------
// P6: served_cold_divergence
// ---------------------------------------------------------------------------

/// Jaccard divergence in `[0,1]` between the served packet's file set and the
/// cold packet's file set: `1 - |cold ∩ served| / |cold ∪ served|`.
///
/// `0.0` = beliefs changed nothing about which files got served; `1.0` = disjoint.
/// Both-empty is defined as `0.0`. Deterministic (`BTreeSet` over `PackedItem.file`).
/// NOTE: this is a FILE-set metric; beliefs that only reorder items or add
/// `ContextPacket.memory` fragments (no new file) register `0.0` here.
#[must_use]
pub fn served_cold_divergence(cold: &ContextPacket, served: &ContextPacket) -> f32 {
    let cset: BTreeSet<&str> = cold.items.iter().map(|i| i.file.as_str()).collect();
    let sset: BTreeSet<&str> = served.items.iter().map(|i| i.file.as_str()).collect();
    if cset.is_empty() && sset.is_empty() {
        return 0.0;
    }
    let inter = cset.intersection(&sset).count() as f32;
    let uni = cset.union(&sset).count() as f32;
    1.0 - inter / uni
}

// ---------------------------------------------------------------------------
// P6: safety metrics (model-gated; recorded, verdict PendingModel under mock)
// ---------------------------------------------------------------------------

/// Number of edit turns beyond the first (rework). `0` for a one-shot pass.
///
/// Model-dependent: meaningful only under a real agentic editor. Under
/// `MockEditor` (single-shot) this is always `0`.
#[must_use]
pub fn rework_turns(turns_used: u32) -> u32 {
    turns_used.saturating_sub(1)
}

/// Whether an edit introduced a **silent regression**: the task's own target
/// test passed, the parent test suite was green, and the post-edit suite is red.
///
/// Model-dependent (needs a real editor that mutates the tree and a full-suite
/// pre/post run). Recorded for the model-gated safety verdict.
#[must_use]
pub fn silent_regression(
    parent_suite_green: bool,
    post_edit_suite_green: bool,
    target_passed: bool,
) -> bool {
    target_passed && parent_suite_green && !post_edit_suite_green
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_context::packet::{ContextPacket, EdgeStep, PackedItem, SliceMode};
    use codedb_resolve::Confidence;
    use codedb_store::Hash;

    // -----------------------------------------------------------------------
    // ordered_files
    // -----------------------------------------------------------------------

    #[test]
    fn ordered_files_deduplicates_preserving_order() {
        let items = vec![
            SurfacedItem {
                file: "a.rs".to_owned(),
                byte_range: (0, 1),
                est_tokens: 1,
                content: "a".to_owned(),
            },
            SurfacedItem {
                file: "b.rs".to_owned(),
                byte_range: (0, 1),
                est_tokens: 1,
                content: "b".to_owned(),
            },
            SurfacedItem {
                file: "a.rs".to_owned(),
                byte_range: (1, 2),
                est_tokens: 1,
                content: "a".to_owned(),
            },
            SurfacedItem {
                file: "c.rs".to_owned(),
                byte_range: (0, 1),
                est_tokens: 1,
                content: "c".to_owned(),
            },
        ];
        let files = ordered_files(&items);
        assert_eq!(files, vec!["a.rs", "b.rs", "c.rs"]);
    }

    #[test]
    fn ordered_files_empty() {
        assert!(ordered_files(&[]).is_empty());
    }

    // -----------------------------------------------------------------------
    // recall_at_k
    // -----------------------------------------------------------------------

    #[test]
    fn recall_at_k_basic() {
        let ordered = vec!["a".to_owned(), "b".to_owned(), "c".to_owned()];
        let gt: BTreeSet<String> = ["a".to_owned(), "c".to_owned()].into_iter().collect();

        // k=2: only "a" is in top-2 ("b" is not in gt); recall = 1/2 = 0.5.
        let r2 = recall_at_k(&ordered, &gt, 2).expect("Some");
        assert!((r2 - 0.5).abs() < 1e-6, "recall@2 should be 0.5, got {r2}");

        // k=∞: both "a" and "c" hit; recall = 2/2 = 1.0.
        let r_all = recall_at_k(&ordered, &gt, usize::MAX).expect("Some");
        assert!(
            (r_all - 1.0).abs() < 1e-6,
            "recall@∞ should be 1.0, got {r_all}"
        );
    }

    #[test]
    fn recall_at_k_empty_gt_returns_none() {
        let ordered = vec!["a".to_owned()];
        let gt = BTreeSet::new();
        assert!(recall_at_k(&ordered, &gt, 5).is_none());
    }

    #[test]
    fn recall_at_k_no_hits() {
        let ordered = vec!["x".to_owned(), "y".to_owned()];
        let gt: BTreeSet<String> = ["a".to_owned()].into_iter().collect();
        let r = recall_at_k(&ordered, &gt, 2).expect("Some");
        assert!((r - 0.0).abs() < 1e-6, "no hits → 0.0, got {r}");
    }

    // -----------------------------------------------------------------------
    // pass_rate
    // -----------------------------------------------------------------------

    #[test]
    fn pass_rate_empty() {
        assert!((pass_rate(&[]) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn pass_rate_all_pass() {
        assert!((pass_rate(&[true, true, true]) - 1.0).abs() < 1e-6);
    }

    #[test]
    fn pass_rate_half() {
        assert!((pass_rate(&[true, false]) - 0.5).abs() < 1e-6);
    }

    // -----------------------------------------------------------------------
    // tokens_to_correct_edit
    // -----------------------------------------------------------------------

    #[test]
    fn tokens_basic() {
        // (100, pass), (50, fail), (200, pass) → median_on_pass=150, failures_mean=50.
        let stats = tokens_to_correct_edit(&[(100, true), (50, false), (200, true)]);
        let median = stats.median_on_pass.expect("median_on_pass should be Some");
        assert!(
            (median - 150.0).abs() < 1e-3,
            "median_on_pass should be 150, got {median}"
        );
        let fail_mean = stats
            .tokens_on_failures_mean
            .expect("tokens_on_failures_mean should be Some");
        assert!(
            (fail_mean - 50.0).abs() < 1e-3,
            "failures_mean should be 50, got {fail_mean}"
        );
    }

    #[test]
    fn tokens_no_passes() {
        let stats = tokens_to_correct_edit(&[(100, false), (200, false)]);
        assert!(
            stats.median_on_pass.is_none(),
            "no passes → median_on_pass should be None"
        );
        assert!(
            stats.mean_on_pass.is_none(),
            "no passes → mean_on_pass should be None"
        );
        let fail_mean = stats
            .tokens_on_failures_mean
            .expect("failures_mean should be Some");
        assert!(
            (fail_mean - 150.0).abs() < 1e-3,
            "failures_mean = (100+200)/2"
        );
    }

    #[test]
    fn tokens_no_failures() {
        let stats = tokens_to_correct_edit(&[(100, true), (300, true)]);
        assert!(stats.median_on_pass.is_some());
        assert!(
            stats.tokens_on_failures_mean.is_none(),
            "no failures → failures_mean should be None"
        );
    }

    #[test]
    fn tokens_odd_median() {
        // Three passing tasks: [10, 30, 20] → sorted [10, 20, 30] → median=20.
        let stats = tokens_to_correct_edit(&[(10, true), (30, true), (20, true)]);
        let median = stats.median_on_pass.expect("Some");
        assert!(
            (median - 20.0).abs() < 1e-3,
            "odd median should be 20, got {median}"
        );
    }

    // -----------------------------------------------------------------------
    // connection_surfaced
    // -----------------------------------------------------------------------

    fn make_minimal_packet(item_file: &str, why_steps: Vec<EdgeStep>) -> ContextPacket {
        let sym = Hash::of(item_file.as_bytes());
        ContextPacket {
            task: "t".into(),
            snapshot: "snap".into(),
            git_commit: "abc".into(),
            budget: 4096,
            used_tokens: 10,
            truncated: false,
            dropped_count: 0,
            seeds: vec![],
            items: vec![PackedItem {
                symbol: sym,
                name_path: "crate::foo".into(),
                file: item_file.to_owned(),
                byte_range: (0, 10),
                mode: SliceMode::FullBody,
                score: 1.0,
                why: why_steps,
                est_tokens: 10,
                text: None,
            }],
            flags: vec![],
            advisory_seeds: vec![],
            view_header: None,
            memory: vec![],
            mem_used_tokens: 0,
            beliefs: vec![],
            frontier: vec![],
            contracts: vec![],
        }
    }

    #[test]
    fn connection_surfaced_true_structural_edge_into_gt_file() {
        let gt: BTreeSet<String> = ["src/lib.rs".to_owned()].into_iter().collect();
        let packet = make_minimal_packet(
            "src/lib.rs",
            vec![EdgeStep {
                from: Hash::of(b"caller_fn"),
                kind: EdgeKind::Calls,
                confidence: Confidence::Exact,
            }],
        );
        assert!(connection_surfaced(&packet, &gt));
    }

    #[test]
    fn connection_surfaced_true_intra_file_edge() {
        // Same-file Calls edge now COUNTS: mono-file connections are real
        // blast-radius information (e.g. `downcast_ref` calls `downcast`).
        let gt: BTreeSet<String> = ["src/lib.rs".to_owned()].into_iter().collect();
        let packet = make_minimal_packet(
            "src/lib.rs",
            vec![EdgeStep {
                from: Hash::of(b"same_file_fn"),
                kind: EdgeKind::Calls,
                confidence: Confidence::Exact,
            }],
        );
        assert!(connection_surfaced(&packet, &gt));
    }

    #[test]
    fn connection_surfaced_true_even_when_baseline_read_file() {
        // The metric no longer depends on what the baseline read.
        let gt: BTreeSet<String> = ["src/lib.rs".to_owned()].into_iter().collect();
        let packet = make_minimal_packet(
            "src/lib.rs",
            vec![EdgeStep {
                from: Hash::of(b"caller_fn"),
                kind: EdgeKind::TestsCovers,
                confidence: Confidence::Exact,
            }],
        );
        assert!(connection_surfaced(&packet, &gt));
    }

    #[test]
    fn connection_surfaced_false_no_structural_edge() {
        // Item in a gt file but reached only by ModuleContains (or a bare seed):
        // not a Calls/TestsCovers/ImplementsTrait connection.
        let gt: BTreeSet<String> = ["src/lib.rs".to_owned()].into_iter().collect();
        let packet = make_minimal_packet(
            "src/lib.rs",
            vec![EdgeStep {
                from: Hash::of(b"mod"),
                kind: EdgeKind::ModuleContains,
                confidence: Confidence::Exact,
            }],
        );
        assert!(!connection_surfaced(&packet, &gt));
    }

    #[test]
    fn connection_surfaced_false_not_in_gt() {
        // Item file is not in gt_files.
        let gt: BTreeSet<String> = ["src/other.rs".to_owned()].into_iter().collect();
        let packet = make_minimal_packet(
            "src/lib.rs", // NOT in gt
            vec![EdgeStep {
                from: Hash::of(b"caller"),
                kind: EdgeKind::Calls,
                confidence: Confidence::Exact,
            }],
        );
        assert!(!connection_surfaced(&packet, &gt));
    }

    // -----------------------------------------------------------------------
    // frontier_surfaced
    // -----------------------------------------------------------------------

    #[test]
    fn frontier_surfaced_true_when_gt_file_not_read_by_baseline() {
        use codedb_context::frontier::{FrontierDirection, FrontierItem};

        let mut packet = make_minimal_packet("src/z.rs", vec![]);
        packet.frontier = vec![FrontierItem {
            symbol: Hash::of(b"caller"),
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
        }];

        let gt: BTreeSet<String> = ["src/a.rs".to_owned()].into_iter().collect();

        assert!(frontier_surfaced(&packet, &gt));
    }

    #[test]
    fn frontier_surfaced_true_even_when_baseline_read_the_file() {
        use codedb_context::frontier::{FrontierDirection, FrontierItem};

        let mut packet = make_minimal_packet("src/z.rs", vec![]);
        packet.frontier = vec![FrontierItem {
            symbol: Hash::of(b"caller"),
            name_path: "crate::a::caller".into(),
            file: "src/a.rs".into(),
            direction: FrontierDirection::Upstream,
            depth: 1,
            min_confidence: Confidence::Exact,
            why: vec![],
        }];
        let gt: BTreeSet<String> = ["src/a.rs".to_owned()].into_iter().collect();
        // The frontier reaches a gt file → true, regardless of what the baseline read.
        assert!(frontier_surfaced(&packet, &gt));
    }

    // -----------------------------------------------------------------------
    // score_frontier
    // -----------------------------------------------------------------------

    #[test]
    fn score_frontier_preserved_precision_and_recall() {
        use codedb_context::contracts::{ContractStatus, EdgeContract, FrontierDir, Tier};
        use codedb_store::Hash;
        let mk = |relier: &[u8], status, guard: Option<&[u8]>| EdgeContract {
            relier: Hash::of(relier),
            relier_name_path: String::from_utf8_lossy(relier).into_owned(),
            relied_on: Hash::of(b"X"),
            relied_on_name_path: "X".into(),
            edge_confidence: codedb_resolve::Confidence::Exact,
            hops: 1,
            direction: FrontierDir::Upstream,
            status,
            tier: if guard.is_some() { Tier::T1 } else { Tier::T0 },
            guard_test: guard.map(Hash::of),
            guard_test_name_path: guard.map(|g| String::from_utf8_lossy(g).into_owned()),
        };
        let contracts = vec![
            mk(b"a", ContractStatus::Renegotiated, Some(b"ta")), // guard fails ⇒ correct catch
            mk(b"b", ContractStatus::Preserved, Some(b"tb")),    // guard passes ⇒ safe firewall
            mk(b"c", ContractStatus::Preserved, Some(b"tc")), // guard FAILS ⇒ preserved violation!
            mk(b"d", ContractStatus::Renegotiated, None),     // T0 ⇒ excluded from scoring
        ];
        let oracle = |t: &Hash| -> Option<bool> {
            if *t == Hash::of(b"ta") {
                Some(false)
            } else if *t == Hash::of(b"tb") {
                Some(true)
            } else if *t == Hash::of(b"tc") {
                Some(false)
            } else {
                None
            }
        };
        let s = score_frontier(&contracts, &oracle);
        assert_eq!(s.preserved_safe, 1); // b
        assert_eq!(s.preserved_violations, 1); // c
        assert_eq!(s.renegotiated_caught, 1); // a
        assert_eq!(s.actual_breaks, 2); // a, c both broke
        assert!((s.preserved_precision() - 0.5).abs() < 1e-6); // 1/(1+1)
        assert!((s.renegotiated_recall() - 0.5).abs() < 1e-6); // 1/2
    }

    #[test]
    fn score_frontier_empty_is_perfect_and_vacuous() {
        let s = score_frontier(&[], &|_: &codedb_store::Hash| None);
        assert_eq!(
            s.preserved_precision(),
            1.0,
            "no preserved ⇒ precision vacuously 1.0"
        );
        assert_eq!(
            s.renegotiated_recall(),
            1.0,
            "no breaks ⇒ recall vacuously 1.0"
        );
    }

    // -----------------------------------------------------------------------
    // bootstrap_ci
    // -----------------------------------------------------------------------

    #[test]
    fn bootstrap_ci_deterministic() {
        let samples: Vec<f32> = vec![0.1, 0.3, 0.5, 0.7, 0.9];
        let (lo1, hi1) = bootstrap_ci(&samples, 1000, 42);
        let (lo2, hi2) = bootstrap_ci(&samples, 1000, 42);
        assert_eq!(lo1, lo2, "bootstrap_ci must be deterministic");
        assert_eq!(hi1, hi2, "bootstrap_ci must be deterministic");
    }

    #[test]
    fn bootstrap_ci_lo_le_hi() {
        let samples: Vec<f32> = vec![0.2, 0.4, 0.6, 0.8, 1.0];
        let (lo, hi) = bootstrap_ci(&samples, 500, 7);
        assert!(lo <= hi, "lo ({lo}) must be <= hi ({hi})");
    }

    #[test]
    fn bootstrap_ci_empty_returns_zeros() {
        let (lo, hi) = bootstrap_ci(&[], 100, 1);
        assert_eq!((lo, hi), (0.0, 0.0));
    }

    #[test]
    fn bootstrap_ci_zero_iters_returns_zeros() {
        // iters=0 would produce an empty `means` vec → index panic without guard.
        let (lo, hi) = bootstrap_ci(&[0.1, 0.2, 0.3], 0, 42);
        assert_eq!((lo, hi), (0.0, 0.0));
    }

    #[test]
    fn bootstrap_ci_different_seeds_may_differ() {
        let samples: Vec<f32> = vec![0.0, 0.5, 1.0];
        let (lo1, _) = bootstrap_ci(&samples, 200, 1);
        let (lo2, _) = bootstrap_ci(&samples, 200, 9999);
        // They CAN be equal by chance, but with a random-ish sample the seeds
        // should produce different states. We just assert both complete without panic.
        let _ = (lo1, lo2);
    }

    // -----------------------------------------------------------------------
    // bucket
    // -----------------------------------------------------------------------

    #[test]
    fn bucket_small() {
        let task = crate::types::ReplayTask {
            id: "t".into(),
            parent: "p".into(),
            task_text: "t".into(),
            gt_files: ["a.rs".to_owned()].into_iter().collect(),
            gt_symbols: BTreeSet::new(),
            test_signal: crate::types::TestSignal::RepoDefault,
            class: crate::types::TaskClass::Clear,
            leakage_flag: false,
        };
        assert_eq!(bucket(&task), SizeBucket::Small);
    }

    #[test]
    fn bucket_medium() {
        let task = crate::types::ReplayTask {
            id: "t".into(),
            parent: "p".into(),
            task_text: "t".into(),
            gt_files: ["a.rs", "b.rs", "c.rs"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            gt_symbols: BTreeSet::new(),
            test_signal: crate::types::TestSignal::RepoDefault,
            class: crate::types::TaskClass::Clear,
            leakage_flag: false,
        };
        assert_eq!(bucket(&task), SizeBucket::Medium);
    }

    #[test]
    fn bucket_large() {
        let task = crate::types::ReplayTask {
            id: "t".into(),
            parent: "p".into(),
            task_text: "t".into(),
            gt_files: ["a.rs", "b.rs", "c.rs", "d.rs", "e.rs", "f.rs"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
            gt_symbols: BTreeSet::new(),
            test_signal: crate::types::TestSignal::RepoDefault,
            class: crate::types::TaskClass::Clear,
            leakage_flag: false,
        };
        assert_eq!(bucket(&task), SizeBucket::Large);
    }

    // ------------------------------------------------------------------
    // P6: longitudinal_slope
    // ------------------------------------------------------------------

    #[test]
    fn longitudinal_slope_constant_is_zero() {
        assert!((longitudinal_slope(&[5.0, 5.0, 5.0, 5.0]) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn longitudinal_slope_strictly_decreasing_is_negative() {
        let s = longitudinal_slope(&[100.0, 80.0, 60.0, 40.0]);
        assert!(
            s < 0.0,
            "decreasing series must have negative slope, got {s}"
        );
    }

    #[test]
    fn longitudinal_slope_strictly_increasing_is_positive() {
        let s = longitudinal_slope(&[0.1, 0.2, 0.3, 0.4]);
        assert!(
            s > 0.0,
            "increasing series must have positive slope, got {s}"
        );
    }

    #[test]
    fn longitudinal_slope_under_two_points_is_zero() {
        assert_eq!(longitudinal_slope(&[]), 0.0);
        assert_eq!(longitudinal_slope(&[42.0]), 0.0);
    }

    // ------------------------------------------------------------------
    // P6: served_cold_divergence
    // ------------------------------------------------------------------

    #[test]
    fn served_cold_divergence_identical_is_zero() {
        let mk = |file: &str| ContextPacket {
            task: "t".into(),
            snapshot: "s".into(),
            git_commit: "c".into(),
            budget: 10,
            used_tokens: 1,
            truncated: false,
            dropped_count: 0,
            seeds: vec![],
            items: vec![PackedItem {
                symbol: Hash::of(file.as_bytes()),
                name_path: "n".into(),
                file: file.to_owned(),
                byte_range: (0, 1),
                mode: SliceMode::FullBody,
                score: 1.0,
                why: vec![],
                est_tokens: 1,
                text: None,
            }],
            flags: vec![],
            advisory_seeds: vec![],
            view_header: None,
            memory: vec![],
            mem_used_tokens: 0,
            beliefs: vec![],
            frontier: vec![],
            contracts: vec![],
        };
        assert!((served_cold_divergence(&mk("a.rs"), &mk("a.rs")) - 0.0).abs() < 1e-6);
    }

    #[test]
    fn served_cold_divergence_disjoint_is_one() {
        let mk = |file: &str| ContextPacket {
            task: "t".into(),
            snapshot: "s".into(),
            git_commit: "c".into(),
            budget: 10,
            used_tokens: 1,
            truncated: false,
            dropped_count: 0,
            seeds: vec![],
            items: vec![PackedItem {
                symbol: Hash::of(file.as_bytes()),
                name_path: "n".into(),
                file: file.to_owned(),
                byte_range: (0, 1),
                mode: SliceMode::FullBody,
                score: 1.0,
                why: vec![],
                est_tokens: 1,
                text: None,
            }],
            flags: vec![],
            advisory_seeds: vec![],
            view_header: None,
            memory: vec![],
            mem_used_tokens: 0,
            beliefs: vec![],
            frontier: vec![],
            contracts: vec![],
        };
        assert!((served_cold_divergence(&mk("a.rs"), &mk("b.rs")) - 1.0).abs() < 1e-6);
    }

    // -----------------------------------------------------------------------
    // frontier_files (Task 2)
    // -----------------------------------------------------------------------

    #[test]
    fn frontier_files_direction_filter_and_seed_exclusion() {
        use codedb_context::frontier::{FrontierDirection, FrontierItem};
        use codedb_resolve::Confidence;

        let mk = |file: &str, dir: FrontierDirection| FrontierItem {
            symbol: Hash::of(file.as_bytes()),
            name_path: format!("crate::{file}"),
            file: file.to_owned(),
            direction: dir,
            depth: 1,
            min_confidence: Confidence::Exact,
            why: vec![],
        };

        let items = vec![
            mk("src/a.rs", FrontierDirection::Upstream),
            mk("src/b.rs", FrontierDirection::Downstream),
            mk("src/seed.rs", FrontierDirection::Upstream), // in seed_files → excluded
        ];
        let seed_files: BTreeSet<String> = ["src/seed.rs".to_owned()].into_iter().collect();

        // direction=None: both non-seed files, order matches item order.
        let all = frontier_files(&items, None, &seed_files);
        assert_eq!(all, vec!["src/a.rs", "src/b.rs"]);

        // direction=Some(Upstream): only the upstream non-seed file.
        let up = frontier_files(&items, Some(FrontierDirection::Upstream), &seed_files);
        assert_eq!(up, vec!["src/a.rs"]);

        // direction=Some(Downstream): only the downstream file.
        let down = frontier_files(&items, Some(FrontierDirection::Downstream), &seed_files);
        assert_eq!(down, vec!["src/b.rs"]);
    }

    // -----------------------------------------------------------------------
    // ripple_files + blast_recall (Task 1)
    // -----------------------------------------------------------------------

    #[test]
    fn ripple_excludes_seed_files() {
        let gt: BTreeSet<String> = ["a.rs", "b.rs", "c.rs"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let seed: BTreeSet<String> = ["a.rs".to_owned()].into_iter().collect();
        let ripple = ripple_files(&gt, &seed);
        assert_eq!(
            ripple,
            ["b.rs", "c.rs"].iter().map(|s| s.to_string()).collect()
        );
    }

    #[test]
    fn blast_recall_half_and_none_on_empty_ripple() {
        let front = vec!["b.rs".to_owned(), "z.rs".to_owned()];
        let ripple: BTreeSet<String> = ["b.rs", "c.rs"].iter().map(|s| s.to_string()).collect();
        // Frontier hits b.rs (1 of 2 ripple files) → 0.5.
        assert!((blast_recall(&front, &ripple).expect("some") - 0.5).abs() < 1e-6);
        // Empty ripple (self-contained commit) → None (skip).
        assert!(blast_recall(&front, &BTreeSet::new()).is_none());
    }

    // ------------------------------------------------------------------
    // P6: rework_turns + silent_regression (model-gated shape)
    // ------------------------------------------------------------------

    #[test]
    fn rework_turns_one_shot_is_zero() {
        assert_eq!(rework_turns(1), 0);
        assert_eq!(rework_turns(0), 0);
        assert_eq!(rework_turns(3), 2);
    }

    #[test]
    fn silent_regression_only_when_target_green_and_suite_breaks() {
        assert!(silent_regression(true, false, true));
        assert!(!silent_regression(true, true, true));
        assert!(!silent_regression(true, false, false));
    }
}
