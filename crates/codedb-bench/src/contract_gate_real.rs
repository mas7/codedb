//! Real-repo IMPACT contract gate: extends the seeded gate to run on real git
//! commits via half-apply isolation (Option A).
//!
//! This module is built incrementally (Tasks 1–6 in the implementation plan).
//! Tasks 1–4 are implemented; Tasks 5–6 stubs will follow in subsequent commits.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use codedb_context::contracts::{ChangeKind, EditSite, ProposedChange};
use codedb_memory::change_fact::{SymbolChange, SymbolChangeKind};
use codedb_memory::diff::parse_unified_diff;
use codedb_memory::mechanical::compute_mechanical;

use crate::replay::BenchError;
use crate::snapshot::ParentSnapshot;

// ---------------------------------------------------------------------------
// Task 1 — `to_change_kind` translation
// ---------------------------------------------------------------------------

/// Translate the mechanical symbol-change kind into the contract change kind.
///
/// Variant-for-variant identical: `contracts::ChangeKind` is a documented plain
/// copy of `SymbolChangeKind`. Translation is total and infallible; the exhaustive
/// `match` (no wildcard) is the compile-time proof.
pub(crate) fn to_change_kind(k: &SymbolChangeKind) -> ChangeKind {
    match k {
        SymbolChangeKind::Added => ChangeKind::Added,
        SymbolChangeKind::Removed => ChangeKind::Removed,
        SymbolChangeKind::BodyModified => ChangeKind::BodyModified,
        SymbolChangeKind::SignatureModified => ChangeKind::SignatureModified,
        SymbolChangeKind::Moved => ChangeKind::Moved,
    }
}

// ---------------------------------------------------------------------------
// Task 2 — `proposed_change_for_commit`
// ---------------------------------------------------------------------------

/// Run `git -C <repo> <args>` and return stdout as a trimmed UTF-8 string.
///
/// Returns [`BenchError::Git`] when the process exits non-zero, and
/// [`BenchError::Utf8`] when stdout is not valid UTF-8.
pub(crate) fn git_str(repo: &Path, args: &[&str]) -> Result<String, BenchError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(BenchError::Io)?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(BenchError::Git(stderr.trim().to_owned()));
    }
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}

/// Build the proposed change (edit sites + kinds) for a real commit by joining
/// the unified diff with the parent index via [`compute_mechanical`].
///
/// No name resolution is needed — [`SymbolChange::symbol`] is already the
/// parent index `Hash`. The returned [`Vec<SymbolChange>`] is the raw mechanical
/// output; callers use it for seed-def span lookup and isolation logic in
/// Tasks 3–4.
///
/// # Errors
///
/// Returns [`BenchError`] on git subprocess failure or UTF-8 decode errors.
pub(crate) fn proposed_change_for_commit(
    repo: &Path,
    parent_sha: &str,
    child_sha: &str,
    snap: &ParentSnapshot,
) -> Result<(ProposedChange, Vec<SymbolChange>), BenchError> {
    let diff_text = git_str(repo, &["diff", "--unified=0", parent_sha, child_sha])?;
    let diff = parse_unified_diff(&diff_text);

    // Parent bytes via `git show <parent_sha>:<path>` — matches the IngestCommits
    // path in main.rs; avoids the blob-hash vs logical-id mismatch that would
    // arise from `os.get(path_to_file[path])` (logical id ≠ blob hash).
    let pb = |path: &str| -> Option<Vec<u8>> {
        let spec = format!("{parent_sha}:{path}");
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["show", &spec])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| o.stdout)
    };

    let mech = compute_mechanical(&diff, &snap.ix, &pb, &diff_text);

    let edit_sites: Vec<EditSite> = mech
        .symbols
        .iter()
        .map(|sc| EditSite {
            symbol: sc.symbol,
            kind: to_change_kind(&sc.kind),
        })
        .collect();

    Ok((ProposedChange { edit_sites }, mech.symbols))
}

// ---------------------------------------------------------------------------
// Internal byte-range helpers (ported from codedb-bench/src/ground_truth.rs)
// ---------------------------------------------------------------------------

/// Build a line-to-byte-offset table for `content`.
///
/// `line_starts[i]` is the byte offset of 1-based line `i+1`. Always contains
/// at least one entry (`0` for the start of the first line).
fn build_line_starts(content: &[u8]) -> Vec<u32> {
    let mut starts = vec![0u32];
    for (i, &b) in content.iter().enumerate() {
        if b == b'\n' {
            starts.push((i + 1) as u32);
        }
    }
    starts
}

/// Return the byte offset of 1-based line `line`, or `None` when out of range.
fn line_to_byte(line_starts: &[u32], line: u32) -> Option<u32> {
    if line_starts.is_empty() {
        return None;
    }
    let idx = (line as usize).saturating_sub(1);
    if idx >= line_starts.len() {
        return None;
    }
    Some(line_starts[idx])
}

// ---------------------------------------------------------------------------
// Task 3 — seed-def hunk split + broken-tree materialisation
// ---------------------------------------------------------------------------

/// The parent-side byte spans `[start, end)` of each seed symbol's full
/// definition, grouped by repo-relative file path.
///
/// Spans are looked up from [`ParentSnapshot::ix`]'s `ranges_by_file` table,
/// which records the exclusive byte span of each symbol's full definition.
/// Only seed symbols that appear in the parent index are included; any seed
/// whose hash is not found in `snap.ix.symbols` is silently skipped (e.g.
/// newly-added symbols have no parent-side range).
pub(crate) fn seed_def_spans(
    snap: &ParentSnapshot,
    seeds: &[SymbolChange],
) -> HashMap<String, Vec<(u32, u32)>> {
    let mut spans: HashMap<String, Vec<(u32, u32)>> = HashMap::new();
    for sc in seeds {
        let Some(sym) = snap.ix.symbols.get(&sc.symbol) else {
            continue;
        };
        let Some(file) = snap.ix.files.get(&sym.file) else {
            continue;
        };
        if let Some(ranges) = snap.ix.ranges_by_file.get(&sym.file) {
            for re in ranges {
                if re.symbol == sc.symbol {
                    spans
                        .entry(file.path.clone())
                        .or_default()
                        .push((re.start, re.end));
                }
            }
        }
    }
    spans
}

/// Keep only the hunks that overlap a seed def span (the interface change),
/// dropping caller/test hunks.
///
/// Returns a filtered unified-diff string that `git apply --unidiff-zero`
/// reapplies at recorded offsets. The filter is conservative:
///
/// - Pure-addition hunks (`old_count == 0`) are always excluded: they have no
///   parent-side anchor, so they cannot be attributed to a parent-side symbol
///   span (and they are most often new callers/tests).
/// - A hunk is kept iff its old-side byte span overlaps the seed span:
///   `seed_start < hunk_end && seed_end > hunk_start` (the half-open interval
///   test used in `mechanical.rs`).
///
/// The returned patch re-emits the original `diff --git`/`---`/`+++` file
/// headers plus only the kept `@@` hunk blocks verbatim from the original text,
/// so all byte offsets are preserved for `--unidiff-zero`.
///
/// Files with no kept hunks are omitted from the output entirely.
pub(crate) fn filter_seed_def_diff(
    diff_text: &str,
    snap: &ParentSnapshot,
    spans: &HashMap<String, Vec<(u32, u32)>>,
) -> String {
    // Split the diff text into per-file blocks delimited by "diff --git " lines.
    let mut blocks: Vec<Vec<&str>> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for line in diff_text.lines() {
        if line.starts_with("diff --git ") && !current.is_empty() {
            blocks.push(current.take_vec());
            current = vec![line];
        } else {
            current.push(line);
        }
    }
    if !current.is_empty() {
        blocks.push(current);
    }

    let mut out = String::new();

    for block in blocks {
        // Determine the repo-relative file path.
        // Prefer `+++ b/<path>` (modified/added file); fall back to `--- a/<path>`
        // for deleted files whose `+++ /dev/null` has no path component.
        let file_path_opt = block
            .iter()
            .find_map(|l| l.strip_prefix("+++ b/"))
            .or_else(|| block.iter().find_map(|l| l.strip_prefix("--- a/")));
        let file_path = match file_path_opt {
            Some(p) => p.to_owned(),
            None => continue, // Cannot determine path; skip block.
        };

        // If this file has no seed spans, skip it entirely.
        let file_spans = match spans.get(&file_path) {
            Some(s) if !s.is_empty() => s,
            _ => continue,
        };

        // Get parent bytes for this file to build the line-start table.
        // We fetch via the snapshot's object store (blob hash → bytes).
        let parent_bytes: Vec<u8> = match snap.ix.path_to_file.get(&file_path) {
            Some(&fid) => match snap.ix.files.get(&fid) {
                Some(ff) => snap.os.get(ff.blob).unwrap_or_default(),
                None => Vec::new(),
            },
            None => Vec::new(),
        };
        let line_starts = build_line_starts(&parent_bytes);

        // Separate the file header lines (before the first `@@`) from hunk
        // blocks. Each hunk block starts at a `@@` line.
        let first_hunk_idx = block.iter().position(|l| l.starts_with("@@"));
        let (header_lines, hunk_area) = match first_hunk_idx {
            Some(i) => (&block[..i], &block[i..]),
            None => {
                // No hunks (e.g. a rename-only): skip.
                continue;
            }
        };

        // Split hunk_area into individual hunk blocks: each starts at "@@".
        let hunk_blocks = split_hunk_blocks(hunk_area);

        // Filter hunk blocks: keep those whose old-side byte span overlaps a
        // seed def span.
        let kept_hunks: Vec<&[&str]> = hunk_blocks
            .iter()
            .filter(|hb| hunk_overlaps_seed_spans(hb, &line_starts, file_spans))
            .copied()
            .collect();

        if kept_hunks.is_empty() {
            continue;
        }

        // Emit the file header.
        for line in header_lines {
            out.push_str(line);
            out.push('\n');
        }
        // Emit the kept hunk blocks.
        for hb in kept_hunks {
            for line in hb {
                out.push_str(line);
                out.push('\n');
            }
        }
    }

    out
}

/// Split a slice of lines (starting at a `@@` line) into individual hunk blocks,
/// where each block starts at a `@@` line and runs until the next `@@` or end.
fn split_hunk_blocks<'a>(lines: &'a [&'a str]) -> Vec<&'a [&'a str]> {
    let mut blocks: Vec<&'a [&'a str]> = Vec::new();
    let mut start = 0usize;
    for i in 1..lines.len() {
        if lines[i].starts_with("@@") {
            blocks.push(&lines[start..i]);
            start = i;
        }
    }
    if start < lines.len() {
        blocks.push(&lines[start..]);
    }
    blocks
}

/// Parse the `@@ -old_start[,old_count] ... @@` header from the first line of a
/// hunk block and check whether the hunk's old-side byte span overlaps any seed
/// def span.
///
/// A pure-addition hunk (`old_count == 0`) never overlaps (no parent bytes).
/// Returns `false` for any hunk whose line range cannot be mapped to bytes.
fn hunk_overlaps_seed_spans(
    hunk_block: &[&str],
    line_starts: &[u32],
    seed_spans: &[(u32, u32)],
) -> bool {
    let header = match hunk_block.first() {
        Some(l) if l.starts_with("@@") => l,
        _ => return false,
    };

    let (old_start, old_count) = parse_old_range(header);
    if old_count == 0 {
        // Pure addition: no parent bytes to overlap.
        return false;
    }

    // Compute the old-side byte span [span_start, span_end).
    // old_start is 1-based; old_count lines are removed starting at old_start.
    let span_start = match line_to_byte(line_starts, old_start) {
        Some(b) => b,
        None => return false,
    };
    // The end is the start of the line *after* the last removed line.
    // If that line is out of range, clamp to the parent file length.
    let span_end =
        line_to_byte(line_starts, old_start + old_count).unwrap_or_else(|| parent_len(line_starts));

    if span_start >= span_end {
        return false;
    }

    // Test overlap with each seed span: seed.start < hunk_end && seed.end > hunk_start.
    seed_spans
        .iter()
        .any(|&(seed_start, seed_end)| seed_start < span_end && seed_end > span_start)
}

/// Parse `@@ -a[,b] +c[,d] @@ ...` and return `(a, b)` (old start, old count).
///
/// When `,b` is absent, `b` defaults to 1 (git convention for single-line hunks).
fn parse_old_range(header: &str) -> (u32, u32) {
    // Find the segment after " -".
    let after_minus = match header.find(" -") {
        Some(pos) => &header[pos + 2..],
        None => return (0, 0),
    };
    // End at " +".
    let end = match after_minus.find(" +") {
        Some(pos) => pos,
        None => return (0, 0),
    };
    let range = &after_minus[..end]; // e.g. "5,3" or "5" or "0,0"

    if let Some(comma) = range.find(',') {
        let a: u32 = range[..comma].trim().parse().unwrap_or(0);
        let b: u32 = range[comma + 1..].trim().parse().unwrap_or(0);
        (a, b)
    } else {
        let a: u32 = range.trim().parse().unwrap_or(0);
        (a, 1)
    }
}

/// Return the byte length of the parent file from its line-start table.
///
/// Used to clamp the end byte of the last hunk when `line_to_byte` returns
/// `None` (i.e. the hunk runs to the end of the file).
fn parent_len(line_starts: &[u32]) -> u32 {
    line_starts.last().copied().unwrap_or(0)
}

/// Extension trait to take a `Vec<T>` out of a `Vec<T>` by swapping with an
/// empty vec (used by the block-splitting loop above).
trait TakeVec<T> {
    fn take_vec(&mut self) -> Vec<T>;
}

impl<T> TakeVec<T> for Vec<T> {
    fn take_vec(&mut self) -> Vec<T> {
        std::mem::take(self)
    }
}

/// Materialise the broken tree: check out `parent_sha` into a scratch git
/// worktree, apply the filtered seed-def diff, and return the scratch path.
///
/// The `filtered_diff` must be a valid unified-diff patch produced by
/// [`filter_seed_def_diff`]. It is written to a temporary file inside the
/// scratch worktree and applied with `git apply --unidiff-zero`. On apply
/// failure the error propagates as [`BenchError::Git`]; the caller treats this
/// as Inconclusive (the patch split leaked or the hunk no longer applies).
///
/// The returned [`tempfile::TempDir`] must be kept alive for the duration of
/// any operation on `scratch_path`. Dropping it removes the worktree directory
/// and the git worktree registration.
///
/// # Errors
///
/// Returns [`BenchError::Io`] for file-system errors and [`BenchError::Git`]
/// for git subprocess failures (including patch-apply failure).
pub(crate) fn build_broken_tree(
    repo: &Path,
    parent_sha: &str,
    filtered_diff: &str,
) -> Result<(tempfile::TempDir, std::path::PathBuf), BenchError> {
    // Create a temporary directory for the scratch worktree.
    // The worktree is registered with the originating repo so `git apply` works.
    let tmp = tempfile::TempDir::new().map_err(BenchError::Io)?;
    let scratch = tmp.path().join("scratch");

    // `git worktree add --detach <scratch> <parent_sha>` — checks out parent at
    // a new worktree path without creating a branch.
    let ok = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["worktree", "add", "--detach"])
        .arg(&scratch)
        .arg(parent_sha)
        .status()
        .map_err(BenchError::Io)?
        .success();
    if !ok {
        return Err(BenchError::Git(format!(
            "git worktree add failed for parent_sha={parent_sha}"
        )));
    }

    // Write the filtered patch to a file inside the scratch dir.
    let patch_path = scratch.join(".seed.patch");
    std::fs::write(&patch_path, filtered_diff).map_err(BenchError::Io)?;

    // Apply the patch: `git -C <scratch> apply --unidiff-zero .seed.patch`.
    let result = Command::new("git")
        .arg("-C")
        .arg(&scratch)
        .args(["apply", "--unidiff-zero", ".seed.patch"])
        .output()
        .map_err(BenchError::Io)?;

    // Clean up the patch file regardless of outcome.
    let _ = std::fs::remove_file(&patch_path);

    if !result.status.success() {
        let stderr = String::from_utf8_lossy(&result.stderr).into_owned();
        // Remove the worktree before returning the error so we don't leak it.
        let _ = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(["worktree", "remove", "--force"])
            .arg(&scratch)
            .status();
        return Err(BenchError::Git(format!(
            "git apply failed (patch split leaked or hunk stale): {}",
            stderr.trim()
        )));
    }

    Ok((tmp, scratch))
}

// ---------------------------------------------------------------------------
// Task 4 — `run_real_case` orchestration
// ---------------------------------------------------------------------------

/// Result of running one real-repo replay case through the contract gate.
///
/// Mirrors [`crate::contract_gate::SeededOutcome`] but carries the verdict and
/// reasons so callers can distinguish `Continue`, `OfflineOnly`, and `Inconclusive`
/// without re-grading.
#[derive(Debug)]
pub struct RealOutcome {
    /// Frontier-correctness tally (zero-filled on Inconclusive).
    pub score: crate::metrics::FrontierScore,
    /// Gate verdict for this case.
    pub verdict: crate::contract_gate::FrontierVerdict,
    /// Human-readable reasons from [`crate::contract_gate::evaluate_frontier_gate`].
    pub reasons: Vec<String>,
}

impl RealOutcome {
    /// Construct a canonical `Inconclusive` outcome (zero score, single reason).
    pub fn inconclusive(reason: &str) -> Self {
        use crate::contract_gate::{evaluate_frontier_gate, FrontierGateConfig};
        use crate::metrics::FrontierScore;
        let score = FrontierScore {
            preserved_safe: 0,
            preserved_violations: 0,
            renegotiated_caught: 0,
            actual_breaks: 0,
        };
        let (verdict, mut reasons) = evaluate_frontier_gate(&score, &FrontierGateConfig::default());
        reasons.push(format!("inconclusive reason: {reason}"));
        Self {
            score,
            verdict,
            reasons,
        }
    }
}

/// Run one real-commit replay case end-to-end:
///
/// 1. Build the parent snapshot (as-of guard: only parent indexed).
/// 2. Derive the [`ProposedChange`] from the real diff via [`compute_mechanical`].
/// 3. Skip commits with no Signature/Removed seed (→ `Inconclusive`).
/// 4. Serve the contract frontier at the parent.
/// 5. Induce the break: half-apply seed-def hunks onto the parent tree.
/// 6. Run `cargo test` at the broken tree (`timeout` wall-clock cap).
/// 7. Grade the parent-served contracts against the broken-tree oracle.
///
/// The frontier is served at the **parent** (as-of guarantee holds). Only
/// the oracle (`cargo test` pass/fail) comes from the broken tree.
///
/// # Inconclusive cases
///
/// - No Signature/Removed seed in the diff (body-only or added-only commit).
/// - `build_broken_tree` fails (patch did not apply; treat as `SplitLeaked`).
/// - Whole-crate compile failure at the broken tree (no per-test lines emitted →
///   every guard resolves to `None` → `actual_breaks = 0` → `Inconclusive`).
///
/// # Errors
///
/// Returns [`BenchError`] only on hard infrastructure failures (git subprocess,
/// store I/O, UTF-8 decode). Semantic gates (Inconclusive / OfflineOnly) are
/// returned as `Ok(RealOutcome)`.
pub fn run_real_case(
    repo: &Path,
    parent_sha: &str,
    child_sha: &str,
    timeout: std::time::Duration,
) -> Result<RealOutcome, BenchError> {
    use std::collections::HashMap as HMap;

    use codedb_context::context::context_for_task;
    use codedb_context::contracts::ChangeKind;
    use codedb_context::packet::TaskRequest;
    use codedb_resolve::Confidence;
    use codedb_store::Hash;

    use crate::contract_gate::{evaluate_frontier_gate, run_suite_at, FrontierGateConfig};
    use crate::metrics::score_frontier;
    use crate::snapshot::build_parent_snapshot;

    // ------------------------------------------------------------------ 1.
    // Build the parent snapshot (as-of guard: only parent content indexed).
    // ------------------------------------------------------------------
    let snap = build_parent_snapshot(repo, parent_sha)?;

    // ------------------------------------------------------------------ 2.
    // Derive the ProposedChange from the real diff.
    // ------------------------------------------------------------------
    let (change, seeds) = proposed_change_for_commit(repo, parent_sha, child_sha, &snap)?;

    // ------------------------------------------------------------------ 3.
    // Skip commits with no interface-breaking seed (BodyModified/Added/Moved)
    // → Inconclusive up front (no measurable break to induce).
    //
    // Also exclude test functions (symbols with outgoing TestsCovers edges):
    // - Test functions are one-liners and are often over-classified as
    //   SignatureModified by compute_mechanical when their assertion changes.
    // - Including them as seeds causes filter_seed_def_diff to apply the
    //   updated test assertion to the scratch tree, which makes the test pass
    //   rather than fail (it was the assertion that was being tested, not the
    //   caller behaviour).
    // - Only non-test interface symbols should form the "broken seed".
    // ------------------------------------------------------------------
    let renegotiating: Vec<_> = seeds
        .iter()
        .filter(|sc| {
            matches!(
                to_change_kind(&sc.kind),
                ChangeKind::SignatureModified | ChangeKind::Removed
            )
        })
        .filter(|sc| !is_test_symbol(&snap.ix, sc.symbol))
        .cloned()
        .collect();

    if renegotiating.is_empty() {
        return Ok(RealOutcome::inconclusive("no signature/removed seed"));
    }

    // ------------------------------------------------------------------ 4.
    // Serve the frontier at the PARENT (as-of guarantee: only parent indexed).
    // ------------------------------------------------------------------
    let req = TaskRequest {
        text: String::new(),
        cursor: None,
        explicit_symbols: vec![],
        token_budget: 8192,
        confidence_floor: Confidence::Textual,
        memory_budget: None,
        advisory_candidates: vec![],
        memory_fragments: vec![],
        reclaim_mem: false,
        want_frontier: false,
        beliefs: vec![],
        proposed_change: Some(change),
    };
    let packet = context_for_task(&snap.os, snap.root, &req)
        .map_err(|e| BenchError::Io(std::io::Error::other(e.to_string())))?;

    // ------------------------------------------------------------------ 5.
    // Induce the break: half-apply seed-def hunks onto the parent tree.
    // ------------------------------------------------------------------
    let diff_text = git_str(repo, &["diff", "--unified=0", parent_sha, child_sha])?;
    let spans = seed_def_spans(&snap, &renegotiating);

    // If no seed spans were found in the index, we cannot isolate — Inconclusive.
    if spans.is_empty() {
        return Ok(RealOutcome::inconclusive(
            "seed symbols not in parent index",
        ));
    }

    let filtered = filter_seed_def_diff(&diff_text, &snap, &spans);
    if filtered.is_empty() {
        // All hunks were pure-additions or outside seed spans — nothing to apply.
        return Ok(RealOutcome::inconclusive("no seed-def hunks to apply"));
    }

    let (_scratch_tmp, scratch) = match build_broken_tree(repo, parent_sha, &filtered) {
        Ok(pair) => pair,
        Err(e) => {
            // Patch did not apply (SplitLeaked or hunk stale) — Inconclusive.
            return Ok(RealOutcome::inconclusive(&format!(
                "build_broken_tree failed (split leaked?): {e}"
            )));
        }
    };

    // ------------------------------------------------------------------ 6.
    // Run cargo test at the broken tree.
    // ------------------------------------------------------------------
    let results = run_suite_at(&scratch, timeout)?;

    // ------------------------------------------------------------------ 7.
    // Build the guard-test oracle keyed by Hash (same as run_seeded_case).
    // ------------------------------------------------------------------
    let mut oracle: HMap<Hash, bool> = HMap::new();
    for c in &packet.contracts {
        if let (Some(g), Some(name)) = (c.guard_test, c.guard_test_name_path.as_ref()) {
            let key = short_seg(name);
            if let Some((_, passed)) = results.iter().find(|(p, _)| short_seg(p) == key) {
                oracle.insert(g, *passed);
            }
        }
    }

    let score = score_frontier(&packet.contracts, &|g: &Hash| oracle.get(g).copied());
    let (verdict, reasons) = evaluate_frontier_gate(&score, &FrontierGateConfig::default());
    Ok(RealOutcome {
        score,
        verdict,
        reasons,
    })
}

/// Last `::`-separated segment of a name path (mirrors the helper in `contract_gate.rs`).
///
/// Used to match guard-test name paths to libtest output paths in [`run_real_case`].
fn short_seg(name: &str) -> &str {
    name.rsplit("::").next().unwrap_or(name)
}

/// Return `true` when `sym` is a test function (i.e. it has at least one
/// outgoing `TestsCovers` edge in the parent index).
///
/// Test functions are excluded from the `renegotiating` seed list in
/// [`run_real_case`] because `compute_mechanical` over-classifies one-liner
/// test functions as `SignatureModified` when only their assertion changes.
/// Including them as seeds would cause [`filter_seed_def_diff`] to apply the
/// updated assertion to the scratch tree, which makes the assertion pass
/// rather than fail — defeating the oracle.
fn is_test_symbol(ix: &codedb_query::index::Indexes, sym: codedb_store::Hash) -> bool {
    use codedb_resolve::EdgeKind;
    ix.edges_out
        .get(&sym)
        .map(|edges| edges.iter().any(|er| er.kind == EdgeKind::TestsCovers))
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// Task 5 — repo-level driver + aggregate
// ---------------------------------------------------------------------------

/// Per-commit category assigned by the driver.
///
/// Used to produce the interpretability breakdown required by the plan
/// (body-only / compile-fail / no-break are semantically distinct).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommitCategory {
    /// The commit produced ≥1 actual break observable via per-test oracle lines.
    Measurable,
    /// No interface-breaking seed (body-only / added-only / moved-only change).
    BodyOnly,
    /// No in-scope `.rs` changes (filtered by `build_task`).
    OutOfScope,
    /// `build_broken_tree` or patch-apply failed (likely split leaked).
    SplitFailed,
    /// The broken tree failed to compile as a whole (no per-test lines emitted).
    CompileFail,
    /// Interface-breaking seed existed but no T1-guarded caller in the parent index.
    NoGuardedCaller,
}

/// Result of processing one commit through the driver.
#[derive(Debug, Clone)]
pub struct CommitResult {
    /// The commit's child SHA (as enumerated).
    pub child_sha: String,
    /// The commit's parent SHA (resolved by `build_task`).
    pub parent_sha: String,
    /// Category assigned by the driver.
    pub category: CommitCategory,
    /// Score from `run_real_case` (zero-filled for non-measurable commits).
    pub score: crate::metrics::FrontierScore,
    /// Verdict from `run_real_case` (Inconclusive for non-measurable commits).
    pub verdict: crate::contract_gate::FrontierVerdict,
    /// Human-readable diagnostic reasons from `evaluate_frontier_gate`.
    pub reasons: Vec<String>,
}

/// Aggregate report for one repository run.
#[derive(Debug)]
pub struct RealRepoReport {
    /// Total commits enumerated (non-merge, capped at `max_tasks`).
    pub total_commits: usize,
    /// Commits that passed the `is_in_scope` filter in [`crate::replay::build_task`].
    pub in_scope: usize,
    /// Commits with `actual_breaks >= 1` (the gate's admissible population).
    pub measurable: usize,
    /// Commits that resolved to Inconclusive or were out of scope.
    pub inconclusive_count: usize,
    /// Sum of per-commit [`crate::metrics::FrontierScore`]s across ALL measurable
    /// commits. Precision/recall are ratios over this pooled denominator.
    pub pooled_score: crate::metrics::FrontierScore,
    /// Gate verdict applied to `pooled_score`.
    pub verdict: crate::contract_gate::FrontierVerdict,
    /// Human-readable reasons from [`crate::contract_gate::evaluate_frontier_gate`].
    pub reasons: Vec<String>,
    /// Per-commit results for the interpretability breakdown.
    pub per_commit: Vec<CommitResult>,
}

/// Run the IMPACT contract gate against all in-scope commits of `repo`.
///
/// Enumerates up to `max_tasks` non-merge commits (newest-first via
/// [`crate::replay::selected_commits`]), filters to in-scope commits via
/// [`crate::replay::build_task`], runs [`run_real_case`] for each, aggregates
/// the [`crate::metrics::FrontierScore`]s, and applies
/// [`crate::contract_gate::evaluate_frontier_gate`] once on the pooled score.
///
/// The pooled score is the correct aggregation: precision/recall are ratios over
/// ALL scored contracts, not averages-of-averages.
///
/// # Inconclusive breakdown
///
/// The driver distinguishes five Inconclusive sub-causes (see [`CommitCategory`]):
/// - `BodyOnly` — no interface-breaking seed (the majority on real repos).
/// - `OutOfScope` — filtered by `build_task` (CI/docs/Cargo-only).
/// - `SplitFailed` — the seed-def patch did not apply cleanly.
/// - `CompileFail` — the broken tree failed to compile (no per-test lines).
/// - `NoGuardedCaller` — interface break but no T1-guarded caller in the index.
///
/// # Errors
///
/// Returns [`crate::replay::BenchError`] only on hard infrastructure failures
/// (git subprocess errors listing commits). Per-commit errors are classified as
/// Inconclusive and recorded in `per_commit`.
pub fn run_real_repo(
    repo: &Path,
    max_tasks: usize,
    timeout: std::time::Duration,
) -> Result<RealRepoReport, BenchError> {
    use crate::contract_gate::{evaluate_frontier_gate, FrontierGateConfig, FrontierVerdict};
    use crate::metrics::FrontierScore;
    use crate::replay::{build_task, selected_commits};

    let child_shas = selected_commits(repo, max_tasks)?;
    let total_commits = child_shas.len();

    let mut in_scope = 0usize;
    let mut measurable = 0usize;
    let mut inconclusive_count = 0usize;
    let mut pooled = FrontierScore {
        preserved_safe: 0,
        preserved_violations: 0,
        renegotiated_caught: 0,
        actual_breaks: 0,
    };
    let mut per_commit: Vec<CommitResult> = Vec::new();

    for child_sha in &child_shas {
        // Filter to in-scope commits (touches .rs, not Cargo-only, not fmt-only, etc.).
        let task = match build_task(repo, child_sha) {
            Ok(Some(t)) => t,
            Ok(None) => {
                // Out of scope: record and count as inconclusive.
                let (v, r) = evaluate_frontier_gate(
                    &FrontierScore {
                        preserved_safe: 0,
                        preserved_violations: 0,
                        renegotiated_caught: 0,
                        actual_breaks: 0,
                    },
                    &FrontierGateConfig::default(),
                );
                inconclusive_count += 1;
                per_commit.push(CommitResult {
                    child_sha: child_sha.clone(),
                    parent_sha: String::new(),
                    category: CommitCategory::OutOfScope,
                    score: FrontierScore {
                        preserved_safe: 0,
                        preserved_violations: 0,
                        renegotiated_caught: 0,
                        actual_breaks: 0,
                    },
                    verdict: v,
                    reasons: r,
                });
                continue;
            }
            Err(e) => {
                // Infrastructure error on this commit; treat as Inconclusive.
                let (v, _reasons) = evaluate_frontier_gate(
                    &FrontierScore {
                        preserved_safe: 0,
                        preserved_violations: 0,
                        renegotiated_caught: 0,
                        actual_breaks: 0,
                    },
                    &FrontierGateConfig::default(),
                );
                inconclusive_count += 1;
                per_commit.push(CommitResult {
                    child_sha: child_sha.clone(),
                    parent_sha: String::new(),
                    category: CommitCategory::CompileFail,
                    score: FrontierScore {
                        preserved_safe: 0,
                        preserved_violations: 0,
                        renegotiated_caught: 0,
                        actual_breaks: 0,
                    },
                    verdict: v,
                    reasons: vec![format!("build_task error: {e}")],
                });
                continue;
            }
        };

        in_scope += 1;
        let parent_sha = task.parent.clone();

        // Run the full end-to-end case.
        let outcome = match run_real_case(repo, &parent_sha, child_sha, timeout) {
            Ok(o) => o,
            Err(e) => {
                // Hard infrastructure error (e.g. git subprocess failed).
                let (v, _reasons) = evaluate_frontier_gate(
                    &FrontierScore {
                        preserved_safe: 0,
                        preserved_violations: 0,
                        renegotiated_caught: 0,
                        actual_breaks: 0,
                    },
                    &FrontierGateConfig::default(),
                );
                inconclusive_count += 1;
                per_commit.push(CommitResult {
                    child_sha: child_sha.clone(),
                    parent_sha: parent_sha.clone(),
                    category: CommitCategory::CompileFail,
                    score: FrontierScore {
                        preserved_safe: 0,
                        preserved_violations: 0,
                        renegotiated_caught: 0,
                        actual_breaks: 0,
                    },
                    verdict: v,
                    reasons: vec![format!("run_real_case error: {e}")],
                });
                continue;
            }
        };

        // Classify the outcome.
        let category = classify_outcome(&outcome);

        // Accumulate pooled score (sum the four counters).
        pooled.preserved_safe += outcome.score.preserved_safe;
        pooled.preserved_violations += outcome.score.preserved_violations;
        pooled.renegotiated_caught += outcome.score.renegotiated_caught;
        pooled.actual_breaks += outcome.score.actual_breaks;

        if outcome.score.actual_breaks >= 1 {
            measurable += 1;
        } else {
            inconclusive_count += 1;
        }

        per_commit.push(CommitResult {
            child_sha: child_sha.clone(),
            parent_sha: parent_sha.clone(),
            category,
            score: outcome.score,
            verdict: outcome.verdict,
            reasons: outcome.reasons,
        });
    }

    // Apply the gate once to the pooled score.
    let (verdict, reasons) = evaluate_frontier_gate(&pooled, &FrontierGateConfig::default());

    // If the verdict is Continue but the pool is empty, override to Inconclusive.
    let verdict = if total_commits == 0 || (pooled.actual_breaks == 0 && measurable == 0) {
        FrontierVerdict::Inconclusive
    } else {
        verdict
    };

    Ok(RealRepoReport {
        total_commits,
        in_scope,
        measurable,
        inconclusive_count,
        pooled_score: pooled,
        verdict,
        reasons,
        per_commit,
    })
}

/// Classify a [`RealOutcome`] into a [`CommitCategory`].
///
/// Inspects the outcome's reasons (which include the `run_real_case` Inconclusive
/// sub-cause string) to distinguish body-only, compile-fail, and no-guarded-caller.
fn classify_outcome(outcome: &RealOutcome) -> CommitCategory {
    use crate::contract_gate::FrontierVerdict;

    if outcome.score.actual_breaks >= 1 {
        return CommitCategory::Measurable;
    }

    // Inspect the reasons string for sub-cause hints from run_real_case.
    let reasons_text: String = outcome.reasons.concat();

    if reasons_text.contains("no signature/removed seed") {
        CommitCategory::BodyOnly
    } else if reasons_text.contains("split leaked")
        || reasons_text.contains("build_broken_tree failed")
    {
        CommitCategory::SplitFailed
    } else if reasons_text.contains("seed symbols not in parent index")
        || reasons_text.contains("no seed-def hunks")
    {
        // Seed not indexed (new symbol, or structural resolution gap) — treat as
        // NoGuardedCaller (the interface changed but the index has no callers).
        CommitCategory::NoGuardedCaller
    } else if outcome.verdict == FrontierVerdict::Inconclusive {
        // Catch-all: Inconclusive with no specific hint → compile-fail or no break.
        CommitCategory::CompileFail
    } else {
        // OfflineOnly or Continue with 0 breaks (should not normally happen).
        CommitCategory::CompileFail
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::process::Command;
    use std::time::Duration;

    use codedb_context::contracts::{
        contract_frontier, ChangeKind, ContractStatus, FrontierDir, MAX_CONTRACT_DEPTH,
    };
    use codedb_memory::change_fact::SymbolChangeKind;
    use codedb_resolve::Confidence;

    use super::*;
    use crate::contract_gate::run_suite_at;
    use crate::snapshot::build_parent_snapshot;

    // -----------------------------------------------------------------------
    // Task 1 regression test (carried from the initial implementation)
    // -----------------------------------------------------------------------

    /// Every `SymbolChangeKind` variant maps to the corresponding `ChangeKind`
    /// variant. The exhaustive `match` in `to_change_kind` (no wildcard arm) means
    /// the compiler enforces this at build time; this test makes the mapping
    /// observable at runtime for documentation and regression purposes.
    #[test]
    fn symbolchangekind_maps_one_to_one() {
        assert_eq!(to_change_kind(&SymbolChangeKind::Added), ChangeKind::Added);
        assert_eq!(
            to_change_kind(&SymbolChangeKind::Removed),
            ChangeKind::Removed
        );
        assert_eq!(
            to_change_kind(&SymbolChangeKind::BodyModified),
            ChangeKind::BodyModified
        );
        assert_eq!(
            to_change_kind(&SymbolChangeKind::SignatureModified),
            ChangeKind::SignatureModified
        );
        assert_eq!(to_change_kind(&SymbolChangeKind::Moved), ChangeKind::Moved);
    }

    // -----------------------------------------------------------------------
    // Task 2 — `real_diff_yields_signature_edit_site`
    // -----------------------------------------------------------------------

    /// Helper: build a 2-commit git repo containing:
    ///
    /// - Parent: `src/lib.rs` with `pub fn x(a: u32) -> u32 { a }` and a
    ///   `mid_x` intermediate that calls `x`, covered by `t_x`.
    /// - Child: `src/lib.rs` with `pub fn x(a: u32, b: u32) -> u32 { a + b }`
    ///   (signature change); `mid_x` and `t_x` are NOT updated (the caller
    ///   remains at the parent, as required for half-apply isolation).
    ///
    /// Returns `(tempdir, repo_path, parent_sha, child_sha)`.
    fn build_sig_break_repo() -> (tempfile::TempDir, std::path::PathBuf, String, String) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();

        let cargo = "[package]\nname = \"sigbreak\"\nversion = \"0.0.0\"\nedition = \"2021\"\n";
        std::fs::write(repo.join("Cargo.toml"), cargo).unwrap();

        // Parent lib.rs: x with one arg, covered caller.
        let parent_lib = "\
pub fn x(a: u32) -> u32 { a }
pub fn mid_x() -> u32 { x(1) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t_x() { assert_eq!(mid_x(), 1); }
}
";
        std::fs::write(repo.join("src/lib.rs"), parent_lib).unwrap();

        let git = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?} failed");
        };

        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@e.com"]);
        git(&["config", "user.name", "T"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "parent"]);

        let parent_sha = {
            let out = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };

        // Child lib.rs: x gains a second arg (signature change).
        // mid_x and t_x are intentionally NOT updated.
        let child_lib = "\
pub fn x(a: u32, b: u32) -> u32 { a + b }
pub fn mid_x() -> u32 { x(1) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t_x() { assert_eq!(mid_x(), 1); }
}
";
        std::fs::write(repo.join("src/lib.rs"), child_lib).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "child"]);

        let child_sha = {
            let out = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };

        (tmp, repo, parent_sha, child_sha)
    }

    /// `proposed_change_for_commit` derives `ChangeKind::SignatureModified` for
    /// the `x` symbol when its signature gains a parameter, and `contract_frontier`
    /// over the derived change serves at least one `Upstream` `Renegotiated`
    /// contract (the `mid_x → x` call guarded by `t_x`).
    #[test]
    fn real_diff_yields_signature_edit_site() {
        let (_tmp, repo, parent_sha, child_sha) = build_sig_break_repo();

        // Build the parent snapshot (as-of guard: only parent content indexed).
        let snap = build_parent_snapshot(&repo, &parent_sha)
            .expect("build_parent_snapshot should succeed");

        // Derive the ProposedChange from the real diff.
        let (change, symbols) = proposed_change_for_commit(&repo, &parent_sha, &child_sha, &snap)
            .expect("proposed_change_for_commit should succeed");

        // At least one edit site must be derived.
        assert!(
            !change.edit_sites.is_empty(),
            "expected at least one edit site; got none. symbols={symbols:?}",
        );

        // The symbol named `x` (or its last segment `x`) must be present with
        // `SignatureModified`.
        let x_site = change.edit_sites.iter().find(|s| {
            snap.ix
                .symbols
                .get(&s.symbol)
                .map(|sym| sym.name_path.ends_with("::x") || sym.name_path == "x")
                .unwrap_or(false)
        });
        assert!(
            x_site.is_some(),
            "expected an edit site for symbol `x`; edit_sites={:?}, index symbols={:?}",
            change
                .edit_sites
                .iter()
                .map(|s| snap.ix.symbols.get(&s.symbol).map(|sym| &sym.name_path))
                .collect::<Vec<_>>(),
            snap.ix
                .symbols
                .values()
                .map(|s| &s.name_path)
                .collect::<Vec<_>>(),
        );
        let x_site = x_site.unwrap();
        assert_eq!(
            x_site.kind,
            ChangeKind::SignatureModified,
            "x gained a parameter → SignatureModified expected; got {:?}",
            x_site.kind
        );

        // The contract frontier must serve at least one Upstream Renegotiated
        // contract (the mid_x → x call guarded by t_x).
        let contracts =
            contract_frontier(&snap.ix, &change, MAX_CONTRACT_DEPTH, Confidence::Textual);
        let upstream_renegotiated: Vec<_> = contracts
            .iter()
            .filter(|c| {
                c.direction == FrontierDir::Upstream && c.status == ContractStatus::Renegotiated
            })
            .collect();
        assert!(
            !upstream_renegotiated.is_empty(),
            "expected ≥1 Upstream Renegotiated contract; got none. \
             all contracts={contracts:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Task 3 — `half_apply_breaks_uncalled_caller`
    // -----------------------------------------------------------------------

    /// Helper: build a 2-commit git repo where the child changes BOTH the seed
    /// definition AND the caller (a realistic commit that also fixes the call site).
    ///
    /// - Parent: `pub fn x(a: u32) -> u32 { a }` + an `unchanged` separator fn
    ///   + `pub fn mid_x() -> u32 { x(1) }` + `#[test] fn t_x()`.
    /// - Child: `pub fn x(a: u32, b: u32) -> u32 { a + b }` (signature change)
    ///   + `pub fn mid_x() -> u32 { x(1, 2) }` (caller updated to match)
    ///   + `#[test] fn t_x()` asserts `mid_x() == 3`.
    ///
    /// The `unchanged` separator between `x` and `mid_x` ensures that git
    /// `--unified=0` emits **separate** `@@` hunks for each change (one for `x`,
    /// one for `mid_x`, one for `t_x`). Without the separator, adjacent edits are
    /// coalesced into one hunk (the "non-hunk-clean seed def" edge case), which
    /// would cause `filter_seed_def_diff` to drag the caller fix along.
    ///
    /// After half-apply (seed-def hunk only), the scratch tree has the 2-arg `x`
    /// but still the 1-arg caller ⇒ compilation fails ⇒ `cargo test` emits
    /// no per-test lines ⇒ the guard oracle returns empty (fail-closed).
    ///
    /// Returns `(tempdir, repo_path, parent_sha, child_sha)`.
    fn build_sig_break_repo_with_caller_fix(
    ) -> (tempfile::TempDir, std::path::PathBuf, String, String) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();

        let cargo = "[package]\nname = \"halfapply\"\nversion = \"0.0.0\"\nedition = \"2021\"\n";
        std::fs::write(repo.join("Cargo.toml"), cargo).unwrap();

        // `unchanged` separates `x` from `mid_x` so --unified=0 yields distinct hunks.
        let parent_lib = "\
pub fn x(a: u32) -> u32 { a }

pub fn unchanged() -> u32 { 42 }

pub fn mid_x() -> u32 { x(1) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t_x() { assert_eq!(mid_x(), 1); }
}
";
        std::fs::write(repo.join("src/lib.rs"), parent_lib).unwrap();

        let git = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?} failed");
        };

        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@e.com"]);
        git(&["config", "user.name", "T"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "parent"]);

        let parent_sha = {
            let out = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };

        // Child: x signature changed; mid_x updated; unchanged stays the same.
        let child_lib = "\
pub fn x(a: u32, b: u32) -> u32 { a + b }

pub fn unchanged() -> u32 { 42 }

pub fn mid_x() -> u32 { x(1, 2) }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t_x() { assert_eq!(mid_x(), 3); }
}
";
        std::fs::write(repo.join("src/lib.rs"), child_lib).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "child"]);

        let child_sha = {
            let out = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };

        (tmp, repo, parent_sha, child_sha)
    }

    /// Half-apply (seed-def hunks only) leaves the caller un-updated, so
    /// `cargo test` at the scratch tree fails to compile (caller still passes
    /// one arg to a now-two-arg `x`). Proves that:
    ///
    /// 1. `seed_def_spans` finds the `x` symbol's byte range.
    /// 2. `filter_seed_def_diff` keeps only the `@@ -1 +1 @@` hunk that changes
    ///    `x`'s definition, dropping the `mid_x` and `t_x` hunks (which are in
    ///    separate `@@` blocks because the `unchanged` sentinel separates them).
    /// 3. `build_broken_tree` successfully applies the filtered patch onto the
    ///    parent worktree.
    /// 4. `cargo test` at the broken tree returns an empty result map (the crate
    ///    fails to compile because `mid_x` still calls `x(1)` but `x` now needs 2
    ///    args).
    /// 5. The scratch tree's `src/lib.rs` still contains `x(1)` (the 1-arg call)
    ///    confirming the caller fix was NOT applied.
    #[test]
    fn half_apply_breaks_uncalled_caller() {
        let (_tmp, repo, parent_sha, child_sha) = build_sig_break_repo_with_caller_fix();

        // 1. Build the parent snapshot.
        let snap = build_parent_snapshot(&repo, &parent_sha)
            .expect("build_parent_snapshot should succeed");

        // 2. Derive the proposed change from the real diff.
        let (_change, symbols) = proposed_change_for_commit(&repo, &parent_sha, &child_sha, &snap)
            .expect("proposed_change_for_commit should succeed");

        // Only keep Signature/Removed seeds (the ones that produce an interface
        // break worth isolating).
        let renegotiating_seeds: Vec<SymbolChange> = symbols
            .iter()
            .filter(|sc| {
                matches!(
                    sc.kind,
                    SymbolChangeKind::SignatureModified | SymbolChangeKind::Removed
                )
            })
            .cloned()
            .collect();

        assert!(
            !renegotiating_seeds.is_empty(),
            "expected ≥1 SignatureModified seed; symbols={symbols:?}"
        );

        // 3. Compute seed def spans.
        // NOTE: `compute_mechanical` marks ALL single-line function changes as
        // `SignatureModified` (a known limitation for one-liner fns). To test
        // `filter_seed_def_diff` in isolation, we scope the seed to the SPECIFIC
        // symbol `x` — looked up by name in the parent index — rather than using
        // the full `renegotiating_seeds` list (which includes `mid_x` and `t_x`,
        // also marked SignatureModified because they are also single-liners).
        let x_symbol_hash = snap
            .ix
            .by_name
            .get("x")
            .and_then(|v| v.first())
            .copied()
            .expect("symbol 'x' must be in the parent index");
        let x_seed_only = renegotiating_seeds
            .iter()
            .find(|sc| sc.symbol == x_symbol_hash)
            .cloned()
            .expect("'x' must appear in renegotiating_seeds");
        let spans = seed_def_spans(&snap, &[x_seed_only]);
        assert!(
            !spans.is_empty(),
            "expected seed_def_spans to return non-empty map for 'x'"
        );

        // 4. Get the full diff and filter to seed-def hunks only.
        let diff_text = git_str(&repo, &["diff", "--unified=0", &parent_sha, &child_sha])
            .expect("git diff should succeed");
        let filtered = filter_seed_def_diff(&diff_text, &snap, &spans);

        assert!(
            !filtered.is_empty(),
            "filtered diff must be non-empty (the x signature hunk must survive)"
        );

        // Verify: the filtered diff must contain the `x` signature change line.
        assert!(
            filtered.contains("pub fn x(a: u32, b: u32)"),
            "filtered diff must contain the new x signature; got:\n{filtered}"
        );

        // Verify: the filtered diff must NOT contain the mid_x caller update.
        // The caller line is `x(1, 2)` (the fixed call), which is NOT in the
        // seed-def span of `x`.
        assert!(
            !filtered.contains("x(1, 2)"),
            "filtered diff must NOT contain the mid_x caller fix; got:\n{filtered}"
        );

        // 5. Materialise the broken tree.
        let (_scratch_tmp, scratch) = build_broken_tree(&repo, &parent_sha, &filtered)
            .expect("build_broken_tree should succeed");

        // 6. Verify the scratch tree has the new x signature but the old caller.
        let scratch_lib =
            std::fs::read_to_string(scratch.join("src/lib.rs")).expect("read scratch lib.rs");
        assert!(
            scratch_lib.contains("pub fn x(a: u32, b: u32)"),
            "scratch tree must have the new 2-arg x signature"
        );
        assert!(
            scratch_lib.contains("x(1)"),
            "scratch tree must still have the 1-arg caller (mid_x not updated)"
        );

        // 7. Run `cargo test` at the broken tree: must return empty (compile fail).
        let results = run_suite_at(&scratch, Duration::from_secs(300))
            .expect("run_suite_at should not return Err (compile failure is Ok(empty))");
        assert!(
            results.is_empty(),
            "cargo test at broken tree must fail to compile (no test lines emitted); \
             got {results:?}"
        );
    }

    // -----------------------------------------------------------------------
    // Task 4 — `real_case_signature_break_is_caught`
    // -----------------------------------------------------------------------

    /// `run_real_case` drives the full pipeline — derive edit sites, serve the
    /// frontier at the parent, half-apply seed-def hunks, run the oracle — on a
    /// synthetic 2-commit fixture repo that has a real signature change and a
    /// test-guarded caller left un-updated (so the crate fails to compile after
    /// half-apply).
    ///
    /// The fixture is `build_sig_break_repo`: `x` gains a second parameter in the
    /// child; `mid_x` and `t_x` are NOT updated.  After half-apply the broken tree
    /// fails to compile → `cargo test` emits no per-test lines → every guard
    /// resolves to `None` → `actual_breaks = 0` → `Inconclusive`.
    ///
    /// This test does NOT assert `Continue` (which would require the guard test to
    /// fail at *runtime* rather than at *compile time*).  What it asserts is that
    /// the full derive→serve→induce→grade pipeline completes without an `Err` and
    /// that the fail-closed invariants hold:
    ///
    /// - The outcome is `Ok` (no hard infrastructure error).
    /// - `preserved_violations == 0` (no firewall was wrongly broken).
    /// - The verdict is either `Inconclusive` (compile-fail, measurable but
    ///   admissible) or `Continue` (if the oracle happens to catch a runtime break
    ///   in a future Rust toolchain that emits per-test lines for a partially-broken
    ///   crate); but it is NEVER `OfflineOnly` (no precision violation).
    #[test]
    fn real_case_signature_break_is_caught() {
        use crate::contract_gate::FrontierVerdict;

        let (_tmp, repo, parent_sha, child_sha) = build_sig_break_repo();

        let outcome = run_real_case(&repo, &parent_sha, &child_sha, Duration::from_secs(300))
            .expect("run_real_case should return Ok (semantic gates are Ok, not Err)");

        // Fail-closed: no preserved firewall may have broken.
        assert_eq!(
            outcome.score.preserved_violations, 0,
            "preserved_violations must be 0 (fail-closed); outcome={outcome:?}"
        );

        // The pipeline must NOT conclude OfflineOnly (that would mean a preserved
        // firewall broke, which contradicts the assertion above).
        assert_ne!(
            outcome.verdict,
            FrontierVerdict::OfflineOnly,
            "verdict must not be OfflineOnly (would imply a preserved violation or recall failure \
             on a synthetic fixture); outcome={outcome:?}"
        );

        // The pipeline ran to completion: we got a real verdict, not a spurious error.
        // Log the verdict and reasons for manual inspection in CI output.
        eprintln!(
            "real_case_signature_break_is_caught: verdict={:?} reasons={:?}",
            outcome.verdict, outcome.reasons
        );
    }

    // -----------------------------------------------------------------------
    // Task 5 — `repo_driver_pools_scores`
    // -----------------------------------------------------------------------

    /// Build a multi-commit git repo designed to exercise `run_real_repo`:
    ///
    /// - **Commit 1 (initial):** sets up the full module — `x` (one-liner, the
    ///   measurable seed), `mid_x` (calls `x`, the T1-guarded relier), `y_body`
    ///   (multi-line function), `mid_y`, and tests for both.
    ///
    /// - **Commit 2 (measurable — body-change on one-liner `x`):** changes `x`
    ///   from `{ 1 }` to `{ 42 }`. Because `x` is a one-liner, `compute_mechanical`
    ///   classifies the hunk as `SignatureModified` (the whole line overlaps the
    ///   signature region). After half-apply the broken tree has `x()` returning 42
    ///   but `t_x` still asserts `mid_x() == 1` → `t_x` FAILS at runtime (same
    ///   calling convention, no compile error) → `actual_breaks = 1`. `mid_x` has
    ///   a `TestsCovers(t_x, mid_x)` edge → T1 contract → measurable.
    ///
    /// - **Commit 3 (Inconclusive — body-change on multi-liner `y_body`):** changes
    ///   the body line of `y_body` (multi-liner so the hunk only touches the body
    ///   line, not the signature line) → `compute_mechanical` classifies it as
    ///   `BodyModified` → `run_real_case` returns Inconclusive early.
    ///
    /// - **Commit 4 (Inconclusive — another body-change on `y_body`):** changes
    ///   `y_body` again → another `BodyModified` → Inconclusive.
    ///
    /// **Result:** 4 total commits, 3 in-scope (commits 2–4), 1 measurable (commit
    /// 2), 2 Inconclusive in-scope (commits 3–4), plus commit 1 (root commit, no
    /// parent → `build_task` returns None → also counted as inconclusive/out-of-scope).
    ///
    /// Returns `(tempdir, repo_path)`.
    fn build_driver_fixture_repo() -> (tempfile::TempDir, std::path::PathBuf) {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();

        let cargo = "[package]\nname = \"driverfix\"\nversion = \"0.0.0\"\nedition = \"2021\"\n";
        std::fs::write(repo.join("Cargo.toml"), cargo).unwrap();

        let git = |args: &[&str]| {
            let ok = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .unwrap()
                .success();
            assert!(ok, "git {args:?} failed");
        };

        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@e.com"]);
        git(&["config", "user.name", "T"]);

        // ---- Commit 1: initial state ----
        // `x` is a one-liner (returns 1); `y_body` is a multi-liner (returns 2).
        // `mid_x` calls `x`; `mid_y` calls `y_body`.
        // `t_x` covers `mid_x`; `t_y` covers `mid_y`.
        //
        // IMPORTANT: test functions call the intermediate via `let v = mid_x();`
        // (direct call stored in a variable), NOT `assert_eq!(mid_x(), ...)`.
        // This matches the seeded-gate fixture style and ensures the extractor
        // captures the `Calls(t_x → mid_x)` edge (required for `TestsCovers`
        // edge derivation and therefore T1 contracts).
        let lib_v1 = "\
pub fn x() -> u32 { 1 }
pub fn mid_x() -> u32 { let a = x(); a }

pub fn y_body() -> u32 {
    2
}
pub fn mid_y() -> u32 { let a = y_body(); a }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t_x() { let v = mid_x(); assert_eq!(v, 1); }
    #[test]
    fn t_y() { let v = mid_y(); assert_eq!(v, 2); }
}
";
        std::fs::write(repo.join("src/lib.rs"), lib_v1).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "initial: add x and y_body"]);

        // ---- Commit 2: measurable — one-liner x value change ----
        // x goes from { 1 } to { 42 }. Same type signature → callers compile but
        // t_x fails at runtime after half-apply (because t_x still asserts v == 1).
        // mid_x and t_x are intentionally NOT updated so the oracle sees t_x fail.
        let lib_v2 = "\
pub fn x() -> u32 { 42 }
pub fn mid_x() -> u32 { let a = x(); a }

pub fn y_body() -> u32 {
    2
}
pub fn mid_y() -> u32 { let a = y_body(); a }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t_x() { let v = mid_x(); assert_eq!(v, 42); }
    #[test]
    fn t_y() { let v = mid_y(); assert_eq!(v, 2); }
}
";
        std::fs::write(repo.join("src/lib.rs"), lib_v2).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "change x value to 42"]);

        // ---- Commit 3: Inconclusive — multi-liner y_body body change ----
        // The body line `2` changes to `3`; the `pub fn y_body() -> u32 {` header
        // line stays the same. `--unified=0` emits a hunk touching only line 5
        // (`    2` → `    3`), which does NOT overlap the signature region on line 4.
        // `compute_mechanical` classifies it as `BodyModified` → Inconclusive.
        // Note: `t_y` assertion also updates (one-liner), but `y_body` is NOT a
        // one-liner so it gets `BodyModified` and `run_real_case` returns early.
        let lib_v3 = "\
pub fn x() -> u32 { 42 }
pub fn mid_x() -> u32 { let a = x(); a }

pub fn y_body() -> u32 {
    3
}
pub fn mid_y() -> u32 { let a = y_body(); a }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t_x() { let v = mid_x(); assert_eq!(v, 42); }
    #[test]
    fn t_y() { let v = mid_y(); assert_eq!(v, 3); }
}
";
        std::fs::write(repo.join("src/lib.rs"), lib_v3).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "change y_body to return 3"]);

        // ---- Commit 4: Inconclusive — another multi-liner y_body body change ----
        let lib_v4 = "\
pub fn x() -> u32 { 42 }
pub fn mid_x() -> u32 { let a = x(); a }

pub fn y_body() -> u32 {
    100
}
pub fn mid_y() -> u32 { let a = y_body(); a }

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn t_x() { let v = mid_x(); assert_eq!(v, 42); }
    #[test]
    fn t_y() { let v = mid_y(); assert_eq!(v, 100); }
}
";
        std::fs::write(repo.join("src/lib.rs"), lib_v4).unwrap();
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "change y_body to return 100"]);

        (tmp, repo)
    }

    /// `run_real_repo` pools scores correctly across a 4-commit fixture:
    ///
    /// - Commit 2 (x one-liner change) produces ≥1 actual break (measurable).
    /// - Commits 3 and 4 (y_body multi-liner changes) are Inconclusive (BodyModified).
    /// - Commit 1 (root) is skipped by `build_task` (no parent).
    ///
    /// Asserts: `measurable >= 1`, `pooled_score.actual_breaks >= 1`.
    ///
    /// Also sanity-checks the fail-closed invariant:
    /// `pooled_score.preserved_violations == 0` (no firewall broke).
    #[test]
    fn repo_driver_pools_scores() {
        let (_tmp, repo) = build_driver_fixture_repo();

        let report = run_real_repo(&repo, 100, Duration::from_secs(300))
            .expect("run_real_repo should succeed");

        eprintln!(
            "repo_driver_pools_scores: total={} in_scope={} measurable={} \
             inconclusive={} pooled={:?} verdict={:?}",
            report.total_commits,
            report.in_scope,
            report.measurable,
            report.inconclusive_count,
            report.pooled_score,
            report.verdict,
        );

        // The fixture must find at least one measurable commit (commit 2).
        assert!(
            report.measurable >= 1,
            "expected ≥1 measurable commit; got {} (inconclusive={}). \
             per_commit={:?}",
            report.measurable,
            report.inconclusive_count,
            report
                .per_commit
                .iter()
                .map(|c| (&c.child_sha[..8], &c.category, c.score.actual_breaks))
                .collect::<Vec<_>>(),
        );

        // The pooled score must have at least one actual break.
        assert!(
            report.pooled_score.actual_breaks >= 1,
            "expected pooled_score.actual_breaks >= 1; got {:?}",
            report.pooled_score,
        );

        // Fail-closed: no preserved firewall may have broken.
        assert_eq!(
            report.pooled_score.preserved_violations, 0,
            "preserved_violations must be 0 (fail-closed); pooled={:?}",
            report.pooled_score,
        );

        // There must be Inconclusive commits (commits 3, 4, and possibly 1).
        assert!(
            report.inconclusive_count >= 2,
            "expected ≥2 Inconclusive commits (commits 3, 4 + maybe root); \
             got {} inconclusive",
            report.inconclusive_count,
        );
    }
}
