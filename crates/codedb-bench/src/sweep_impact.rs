//! Model-free IMPACT-axis sweep driver.
//!
//! This is the runnable counterpart of `run.rs` (the LOCATE sweep) for the
//! IMPACT axis.  It reuses the **same** git-replay task enumeration as
//! [`crate::run::run_benchmark`] ([`crate::replay::selected_commits`] +
//! [`crate::replay::build_task`]) so the IMPACT sweep scores exactly the same
//! commits as the LOCATE validation — apples-to-apples.
//!
//! ## What it measures (100% model-free, zero LLM, no editor)
//!
//! For each enumerated replay task, for each frontier `depth` D in the sweep:
//!
//! 1. [`crate::ground_truth::ground_truth`] → `gt_symbols`, `gt_files`;
//!    [`crate::impact::seed_files_of`] → `seed_files`;
//!    `ripple = ripple_files(gt_files, seed_files)`.  When the ripple is empty
//!    (single-file commit / no cross-file ripple) the task is SKIPPED for
//!    scoring (`blast_recall == None`) but still counted in `n_total`.
//! 2. **codedb arm** (`codedb-impact`): [`crate::impact::impact_frontier`] at
//!    depth D → upstream [`crate::metrics::frontier_files`] →
//!    [`crate::metrics::blast_recall`] against the ripple.
//! 3. **grep arm** (`namegrep-caller`): [`crate::impact::namegrep_caller_files`]
//!    over the seed short names → `blast_recall`.  Depth-independent, so it is
//!    computed once and re-emitted (with `depth = 0`) for every swept depth so
//!    the aggregate has a grep row alongside every codedb depth.
//! 4. Optional (clearly labelled) extra records: downstream blast_recall and
//!    contracts-Renegotiated-only recall (the P2 precision arm, computed by
//!    assuming every changed symbol is a `SignatureModified` interface break —
//!    a coarse upper-bound on the actionable subset).
//!
//! Records are then aggregated per `(arm, depth)` by
//! [`crate::impact_report::aggregate_impact`] and written to
//! `impact_report.json`.  A readable Markdown table is rendered by
//! [`render_impact_table`].
//!
//! ## Interpretable numbers
//!
//! Absolute `blast_recall` is NOT interpretable in isolation — a commit's
//! changed-file set is a *bundle* (genuine blast + unrelated same-commit work),
//! so the ripple denominator is an over-optimistic target no predictor can fully
//! reach.  Bundling noise inflates the denominator equally for both arms, so it
//! cancels in the **codedb/grep ratio**.  The two interpretable readings are:
//!
//! * the **codedb/grep ratio** of pooled `blast_recall`, and
//! * the **depth-0 → depth-1 → depth-2 progression** (does graph expansion earn
//!   its keep, or does depth 0 tie depth 2 — the LOCATE-B1 "graph idle" outcome).

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use codedb_context::contracts::ChangeKind;
use codedb_context::frontier::FrontierDirection;
use codedb_resolve::Confidence;

use crate::ground_truth::ground_truth;
use crate::impact::{
    contracts_renegotiated_files, impact_frontier, namegrep_caller_files, seed_files_of,
};
use crate::impact_report::{aggregate_impact, ImpactDirection, ImpactReport, PerImpactRecord};
use crate::metrics::{blast_recall, frontier_files, ripple_files};
use crate::replay::{build_task, selected_commits, BenchError};
use crate::snapshot::{build_parent_snapshot, ParentSnapshot};

/// Arm name for the codedb blast-radius frontier prediction.
pub const ARM_CODEDB: &str = "codedb-impact";
/// Arm name for the name-grep caller baseline.
pub const ARM_GREP: &str = "namegrep-caller";
/// Arm name for the (optional) downstream-direction codedb frontier.
pub const ARM_CODEDB_DOWN: &str = "codedb-impact-downstream";
/// Arm name for the (optional) contracts-Renegotiated-only codedb precision arm.
pub const ARM_CONTRACTS: &str = "codedb-contracts-renegotiated";

/// Fixed CI seed for the IMPACT bootstrap (distinct from the LOCATE `0xC0DEDB`).
pub const IMPACT_CI_SEED: u64 = 0x0000_1A9E_C0DE; // any fixed value keeps the CI deterministic.

// ---------------------------------------------------------------------------
// Config
// ---------------------------------------------------------------------------

/// Configuration for a single IMPACT sweep over one repository.
#[derive(Debug, Clone)]
pub struct ImpactSweepConfig {
    /// The git repository to sweep (must contain the replayed commits).
    pub repo: PathBuf,
    /// Maximum number of in-scope replay tasks (mirrors `RunConfig::max_tasks`;
    /// enumerated newest-first, 4× over-sampled to skip out-of-scope commits).
    pub max_tasks: usize,
    /// Frontier depths to sweep (the code lever; e.g. `[0, 1, 2]`).
    pub depths: Vec<u32>,
    /// Confidence floor for the frontier BFS (production default: `Probable`).
    pub floor: Confidence,
    /// Emit the optional downstream + contracts-Renegotiated records.
    pub extra_arms: bool,
}

impl ImpactSweepConfig {
    /// Construct a config with the production defaults (`Probable` floor, extra
    /// arms on).
    #[must_use]
    pub fn new(repo: PathBuf, max_tasks: usize, depths: Vec<u32>) -> Self {
        Self {
            repo,
            max_tasks,
            depths,
            floor: Confidence::Probable,
            extra_arms: true,
        }
    }
}

// ---------------------------------------------------------------------------
// Sweep result
// ---------------------------------------------------------------------------

/// The aggregated result of one repo's IMPACT sweep, plus the counts needed for
/// the per-repo table row.
#[derive(Debug, Clone)]
pub struct ImpactSweepResult {
    /// The repository this result is for (basename used as the table row label).
    pub repo: PathBuf,
    /// The aggregated report (per `(arm, depth)` means + bootstrap CIs).
    pub report: ImpactReport,
    /// Total enumerated in-scope tasks (each contributes one codedb record per
    /// depth and one grep record).
    pub n_total: usize,
    /// Tasks with a non-empty ripple (scored for `blast_recall`).
    pub n_scored: usize,
    /// The depths that were swept (echoed for table column headers).
    pub depths: Vec<u32>,
}

// ---------------------------------------------------------------------------
// Internal: short seed names for the grep arm
// ---------------------------------------------------------------------------

/// The last `::` segment of each `gt_symbol` name-path (or the whole name when
/// there is no `::`).  These are the grep search terms — the textual analogue of
/// "who calls X" that the codedb frontier is measured against.
fn seed_short_names(gt_symbols: &BTreeSet<String>) -> Vec<String> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut out = Vec::new();
    for name in gt_symbols {
        let short = name.rsplit("::").next().unwrap_or(name.as_str()).to_owned();
        if seen.insert(short.clone()) {
            out.push(short);
        }
    }
    out
}

/// Estimate the whole-file token cost of surfacing `files` in `snap`.
///
/// This is a *whole-file* cost (each surfaced file's `byte_len` fed through the
/// shared [`crate::tokens::count_tokens`] estimator), applied identically to
/// both arms so the token comparison is apples-to-apples.  It intentionally
/// over-counts the codedb frontier (which surfaces symbols, not whole files);
/// absolute token counts are not the interpretable metric (see module docs) —
/// the arms are compared, not read absolutely.
fn whole_file_tokens(snap: &ParentSnapshot, files: &[String]) -> u32 {
    let mut total_bytes: u32 = 0;
    let mut seen: BTreeSet<&str> = BTreeSet::new();
    for f in files {
        if !seen.insert(f.as_str()) {
            continue;
        }
        if let Some(fid) = snap.ix.path_to_file.get(f) {
            if let Some(ff) = snap.ix.files.get(fid) {
                total_bytes = total_bytes.saturating_add(ff.byte_len);
            }
        }
    }
    crate::tokens::count_tokens(total_bytes)
}

// ---------------------------------------------------------------------------
// Public: run_impact_sweep
// ---------------------------------------------------------------------------

/// Run the model-free IMPACT sweep over one repository and return the aggregated
/// result.
///
/// Enumerates replay tasks exactly as [`crate::run::run_benchmark`] does
/// (newest-first, 4× over-sampled, `build_task`-filtered), then for each task
/// and each swept depth computes the codedb + grep blast-recall records.  The
/// grep arm is depth-independent (computed once per task, emitted at `depth = 0`
/// so it appears alongside every codedb depth in the aggregate).
///
/// # Errors
///
/// Returns [`BenchError`] for git subprocess, I/O, extract/resolve, or UTF-8
/// failures.
pub fn run_impact_sweep(cfg: &ImpactSweepConfig) -> Result<ImpactSweepResult, BenchError> {
    // ------------------------------------------------------------------
    // Step 1: enumerate tasks (identical discipline to run_benchmark).
    // ------------------------------------------------------------------
    let mut tasks = Vec::new();
    let candidate_shas = selected_commits(&cfg.repo, cfg.max_tasks.saturating_mul(4))?;
    for sha in &candidate_shas {
        if tasks.len() >= cfg.max_tasks {
            break;
        }
        if let Some(task) = build_task(&cfg.repo, sha)? {
            tasks.push(task);
        }
    }

    let mut records: Vec<PerImpactRecord> = Vec::new();
    let mut n_total = 0usize;
    let mut n_scored = 0usize;

    // ------------------------------------------------------------------
    // Step 2: per-task, per-depth scoring.
    // ------------------------------------------------------------------
    for task in &tasks {
        // Build the parent snapshot once; shared across all depths + arms.
        let snap = build_parent_snapshot(&cfg.repo, &task.parent)?;

        // Oracle ground truth (gt_files + gt_symbols).
        let gt = ground_truth(&cfg.repo, task, &snap)?;

        // Seed files (parent-side files of the resolved changed symbols).
        let seed_files = seed_files_of(&snap, &gt.symbols);

        // Ripple = gt_files \ seed_files. Empty ripple → skipped for scoring.
        let ripple = ripple_files(&gt.files, &seed_files);
        let ripple_empty = ripple.is_empty();

        n_total += 1;
        if !ripple_empty {
            n_scored += 1;
        }

        // ----------------------------------------------------------------
        // grep arm — depth-independent; compute once, emit at depth 0.
        // ----------------------------------------------------------------
        let grep_files = namegrep_caller_files(
            &cfg.repo,
            &task.parent,
            &seed_short_names(&gt.symbols),
            &seed_files,
        )?;
        let grep_recall = if ripple_empty {
            None
        } else {
            blast_recall(&grep_files, &ripple)
        };
        records.push(PerImpactRecord {
            task_id: task.id.clone(),
            arm: ARM_GREP.to_owned(),
            blast_recall: grep_recall,
            frontier_tokens: whole_file_tokens(&snap, &grep_files),
            n_ripple: ripple.len(),
            depth: 0,
            direction: ImpactDirection::Upstream,
        });

        // ----------------------------------------------------------------
        // codedb arm — one record per swept depth.
        // ----------------------------------------------------------------
        for &depth in &cfg.depths {
            let front = impact_frontier(&snap, &gt.symbols, depth, cfg.floor);

            // Upstream (the blast direction).
            let up_files =
                frontier_files(&front.items, Some(FrontierDirection::Upstream), &seed_files);
            let up_recall = if ripple_empty {
                None
            } else {
                blast_recall(&up_files, &ripple)
            };
            records.push(PerImpactRecord {
                task_id: task.id.clone(),
                arm: ARM_CODEDB.to_owned(),
                blast_recall: up_recall,
                frontier_tokens: whole_file_tokens(&snap, &up_files),
                n_ripple: ripple.len(),
                depth,
                direction: ImpactDirection::Upstream,
            });

            if cfg.extra_arms {
                // Downstream (outbound deps) — optional, clearly labelled arm.
                let down_files = frontier_files(
                    &front.items,
                    Some(FrontierDirection::Downstream),
                    &seed_files,
                );
                let down_recall = if ripple_empty {
                    None
                } else {
                    blast_recall(&down_files, &ripple)
                };
                records.push(PerImpactRecord {
                    task_id: task.id.clone(),
                    arm: ARM_CODEDB_DOWN.to_owned(),
                    blast_recall: down_recall,
                    frontier_tokens: whole_file_tokens(&snap, &down_files),
                    n_ripple: ripple.len(),
                    depth,
                    direction: ImpactDirection::Downstream,
                });
            }
        }

        // ----------------------------------------------------------------
        // contracts-Renegotiated-only precision arm — optional, depth-fixed
        // (uses MAX_CONTRACT_DEPTH internally). Coarse upper bound: assume
        // every changed symbol is a SignatureModified interface break.
        // ----------------------------------------------------------------
        if cfg.extra_arms {
            let change_kinds: Vec<(String, ChangeKind)> = gt
                .symbols
                .iter()
                .map(|s| (s.clone(), ChangeKind::SignatureModified))
                .collect();
            let reneg = contracts_renegotiated_files(&snap, &change_kinds, &seed_files, cfg.floor);
            let reneg_recall = if ripple_empty {
                None
            } else {
                blast_recall(&reneg, &ripple)
            };
            records.push(PerImpactRecord {
                task_id: task.id.clone(),
                arm: ARM_CONTRACTS.to_owned(),
                blast_recall: reneg_recall,
                frontier_tokens: whole_file_tokens(&snap, &reneg),
                n_ripple: ripple.len(),
                depth: 0,
                direction: ImpactDirection::Upstream,
            });
        }
    }

    let report = aggregate_impact(&records, IMPACT_CI_SEED);

    Ok(ImpactSweepResult {
        repo: cfg.repo.clone(),
        report,
        n_total,
        n_scored,
        depths: cfg.depths.clone(),
    })
}

// ---------------------------------------------------------------------------
// Public: render_impact_table
// ---------------------------------------------------------------------------

/// The basename of a repo path, for use as a table row label.
fn repo_label(repo: &Path) -> String {
    repo.file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| repo.display().to_string())
}

/// Look up the mean `blast_recall` for `(arm, depth)` in a report, formatted.
///
/// Records are keyed by arm only in `by_arm`, but the per-task rows carry depth,
/// so we recompute the per-`(arm, depth)` mean here over the flat `per_task`
/// slice (skipping `None`).  Returns `"—"` when there is no scored sample.
fn mean_at(report: &ImpactReport, arm: &str, depth: u32) -> String {
    let mut sum = 0.0f64;
    let mut n = 0usize;
    for r in &report.per_task {
        if r.arm == arm && r.depth == depth {
            if let Some(v) = r.blast_recall {
                sum += f64::from(v);
                n += 1;
            }
        }
    }
    if n == 0 {
        "—".to_owned()
    } else {
        format!("{:.4}", sum / n as f64)
    }
}

/// The raw `(mean, n)` for `(arm, depth)`, for ratio computation.
fn mean_n_at(report: &ImpactReport, arm: &str, depth: u32) -> (f64, usize) {
    let mut sum = 0.0f64;
    let mut n = 0usize;
    for r in &report.per_task {
        if r.arm == arm && r.depth == depth {
            if let Some(v) = r.blast_recall {
                sum += f64::from(v);
                n += 1;
            }
        }
    }
    if n == 0 {
        (0.0, 0)
    } else {
        (sum / n as f64, n)
    }
}

/// Render the per-repo Markdown table for a set of sweep results.
///
/// Columns: repo, grep `blast_recall`, codedb `blast_recall` at each swept
/// depth, the codedb(max-depth)/grep ratio, and `n_scored / n_total`.  A header
/// states plainly that the ratio and the depth progression are the interpretable
/// numbers, not the absolute recall.
#[must_use]
pub fn render_impact_table(results: &[ImpactSweepResult]) -> String {
    use std::fmt::Write as _;

    // Union of swept depths across all results (for stable column headers).
    let mut depths: BTreeSet<u32> = BTreeSet::new();
    for r in results {
        for &d in &r.depths {
            depths.insert(d);
        }
    }
    let depths: Vec<u32> = depths.into_iter().collect();
    let max_depth = depths.iter().copied().max().unwrap_or(0);

    let mut out = String::new();
    out.push_str("# IMPACT-axis cross-architecture sweep (model-free)\n\n");
    out.push_str(
        "**How to read this.** Absolute `blast_recall` is NOT interpretable on its own: a \
         commit's changed-file set is a bundle (real blast + unrelated same-commit work), so \
         the ripple denominator is an over-optimistic target. Bundling noise inflates the \
         denominator equally for both arms, so it cancels in the **codedb/grep ratio**. The two \
         interpretable readings are (1) the **codedb/grep ratio** and (2) the **depth-0 → \
         depth-1 → depth-2 progression** (does graph expansion earn its keep, or does depth 0 \
         tie depth 2 — the LOCATE-B1 \"graph idle\" outcome). Recall is upstream, ripple-only; \
         empty-ripple tasks are skipped (counted in n_total, not n_scored).\n\n",
    );

    // Header row.
    out.push_str("| repo | grep | ");
    for &d in &depths {
        let _ = write!(out, "codedb@d{d} | ");
    }
    let _ = writeln!(out, "ratio (codedb@d{max_depth}/grep) | n_scored/n_total |");

    // Separator.
    out.push_str("|------|------|");
    for _ in &depths {
        out.push_str("---------|");
    }
    out.push_str("--------------------|------------------|\n");

    for res in results {
        let label = repo_label(&res.repo);
        let grep = mean_at(&res.report, ARM_GREP, 0);
        let _ = write!(out, "| {label} | {grep} | ");
        for &d in &depths {
            let cell = mean_at(&res.report, ARM_CODEDB, d);
            let _ = write!(out, "{cell} | ");
        }
        // Ratio codedb@max_depth / grep.
        let (grep_m, grep_n) = mean_n_at(&res.report, ARM_GREP, 0);
        let (cod_m, cod_n) = mean_n_at(&res.report, ARM_CODEDB, max_depth);
        let ratio = if grep_n == 0 || cod_n == 0 || grep_m <= 0.0 {
            "—".to_owned()
        } else {
            format!("{:.3}x", cod_m / grep_m)
        };
        let _ = writeln!(out, "{ratio} | {}/{} |", res.n_scored, res.n_total);
    }

    out.push('\n');
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seed_short_names_takes_last_segment_and_dedups() {
        let syms: BTreeSet<String> = [
            "crate::net::Client::connect".to_owned(),
            "crate::other::connect".to_owned(), // same short name → deduped
            "bare".to_owned(),
        ]
        .into_iter()
        .collect();
        let names = seed_short_names(&syms);
        assert!(names.contains(&"connect".to_owned()));
        assert!(names.contains(&"bare".to_owned()));
        // "connect" appears exactly once despite two source symbols.
        assert_eq!(names.iter().filter(|n| *n == "connect").count(), 1);
    }

    #[test]
    fn repo_label_uses_basename() {
        assert_eq!(repo_label(Path::new("/tmp/bench-anyhow")), "bench-anyhow");
        assert_eq!(repo_label(Path::new("/Users/x/anyhow")), "anyhow");
    }
}
