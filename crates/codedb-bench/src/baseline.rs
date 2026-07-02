//! Grep-and-read baseline arms for the CodeDB benchmark.
//!
//! Two arms are provided:
//!
//! * [`baseline`] (`"baseline"`) — for each grep-matched file, surfaces the
//!   **whole file** as one [`SurfacedItem`].  Files are ranked by total match
//!   count (desc) then path (asc) for determinism.
//!
//! * [`baseline_fn`] (`"baseline-fn"`) — for each grep **match line**, surfaces
//!   only the **innermost symbol** containing that line.  Accumulates distinct
//!   symbols until the token budget is exhausted.
//!
//! Both arms use the same no-checkout approach as the oracle: `git grep` over
//! `<parent>` and `git show <parent>:<file>` for content — no worktree is ever
//! checked out, so both arms see identical bytes to the CodeDB arm.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::path::Path;
use std::process::Command;

use codedb_context::extract_identifiers;
use codedb_query::query::symbol_at;

use crate::replay::BenchError;
use crate::snapshot::ParentSnapshot;
use crate::tokens::{account, count_tokens};
use crate::types::{ContextResult, ReplayTask, SurfacedItem};

// ---------------------------------------------------------------------------
// Internal git helpers
// ---------------------------------------------------------------------------

/// Run `git -C <repo> <args>` and return `(stdout, exit_success)`.
///
/// Unlike the replay helper, `git grep` exits 1 on "no matches" — that is NOT
/// an error from the caller's perspective.  This helper therefore returns both
/// the raw output and a success flag, letting callers decide.
fn git_run(repo: &Path, args: &[&str]) -> Result<(String, bool), BenchError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(BenchError::Io)?;

    let stdout = String::from_utf8(output.stdout).map_err(BenchError::Utf8)?;
    Ok((stdout, output.status.success()))
}

/// Fetch the raw bytes of `<parent>:<file>` from the git object database.
///
/// Returns `Err(BenchError::Git)` if the file did not exist at `parent`.
fn git_show_bytes(repo: &Path, parent: &str, file: &str) -> Result<Vec<u8>, BenchError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["show", &format!("{parent}:{file}")])
        .output()
        .map_err(BenchError::Io)?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(BenchError::Git(stderr.trim().to_owned()));
    }

    Ok(output.stdout)
}

// ---------------------------------------------------------------------------
// Shared grep ranking
// ---------------------------------------------------------------------------

/// A per-file grep hit summary: total match count across all terms and the
/// lines (1-based) where at least one term matched.
struct FileHits {
    /// Total number of grep-match lines across all terms.
    total_count: u32,
    /// 1-based line numbers that had at least one match (sorted, deduped).
    match_lines: Vec<u32>,
}

/// Run `git grep -c --no-color -F -e <term> <parent> -- '*.rs'` for every term,
/// sum per-file counts, and collect match lines (via `-n` grep for baseline-fn).
///
/// Returns a `BTreeMap<file_path, FileHits>` ranked in call order (insertion is
/// deterministic because we use `BTreeMap`).
///
/// `git grep` exits 1 when there are no matches for a term — this is treated as
/// an empty result, not an error.
///
/// When `collect_lines` is `true`, a second per-term `grep -n` pass is also run
/// to gather individual match-line numbers (needed by `baseline_fn`).  When
/// `false`, only counts are collected (sufficient for `baseline`).
fn grep_rank(
    repo: &Path,
    parent: &str,
    terms: &[String],
    collect_lines: bool,
) -> Result<BTreeMap<String, FileHits>, BenchError> {
    // Use BTreeMap so the final ranking iteration is path-stable.
    let mut counts: BTreeMap<String, u32> = BTreeMap::new();
    let mut lines: BTreeMap<String, BTreeSet<u32>> = BTreeMap::new();

    for term in terms {
        // -c: count of matching lines per file.
        // -F: literal (no regex) match.
        // --no-color: suppress ANSI codes.
        let (out, ok) = git_run(
            repo,
            &[
                "grep",
                "-c",
                "--no-color",
                "-F",
                "-e",
                term,
                parent,
                "--",
                "*.rs",
            ],
        )?;
        if !ok || out.trim().is_empty() {
            // No matches for this term — not an error.
            continue;
        }

        // Output format: `<tree>:<file>:<count>` (because we're grepping a tree,
        // not the working tree).
        for raw_line in out.lines() {
            // git grep over a tree revision produces lines like:
            //   <parent>:src/lib.rs:3
            // Strip the leading "<parent>:" prefix.
            let without_rev = raw_line.split_once(':').map(|x| x.1).unwrap_or(raw_line);
            // Now split the remainder into <file>:<count>.
            if let Some(colon) = without_rev.rfind(':') {
                let file = &without_rev[..colon];
                let n: u32 = without_rev[colon + 1..].trim().parse().unwrap_or(0);
                *counts.entry(file.to_owned()).or_default() += n;
            }
        }

        if collect_lines {
            // -n: print line numbers.
            let (out_n, ok_n) = git_run(
                repo,
                &[
                    "grep",
                    "-n",
                    "--no-color",
                    "-F",
                    "-e",
                    term,
                    parent,
                    "--",
                    "*.rs",
                ],
            )?;
            if !ok_n || out_n.trim().is_empty() {
                continue;
            }
            // Format: `<parent>:<file>:<line>:<match_text>`
            for raw_line in out_n.lines() {
                // Strip leading "<parent>:" prefix.
                let without_rev = raw_line.split_once(':').map(|x| x.1).unwrap_or(raw_line);
                // Find the file and line number: format is <file>:<lineno>:<text>
                // File can contain no colons (repo-relative paths).  Line number is
                // the second colon-delimited segment.
                let mut parts = without_rev.splitn(3, ':');
                let file = parts.next().unwrap_or("");
                let lineno_str = parts.next().unwrap_or("0");
                let lineno: u32 = lineno_str.trim().parse().unwrap_or(0);
                if !file.is_empty() && lineno > 0 {
                    lines.entry(file.to_owned()).or_default().insert(lineno);
                }
            }
        }
    }

    // Build FileHits, converting the line BTreeSets to sorted Vecs.
    let mut result: BTreeMap<String, FileHits> = BTreeMap::new();
    for (file, count) in counts {
        let match_lines = if collect_lines {
            lines
                .get(&file)
                .map(|s| s.iter().copied().collect())
                .unwrap_or_default()
        } else {
            Vec::new()
        };
        result.insert(
            file,
            FileHits {
                total_count: count,
                match_lines,
            },
        );
    }

    Ok(result)
}

/// Sort a grep-result map into a ranked `Vec<(file, FileHits)>`:
/// descending by total match count, then ascending by path (deterministic).
fn rank_files(hits: BTreeMap<String, FileHits>) -> Vec<(String, FileHits)> {
    let mut ranked: Vec<(String, FileHits)> = hits.into_iter().collect();
    // Sort: count desc, path asc.
    ranked.sort_by(|a, b| {
        b.1.total_count
            .cmp(&a.1.total_count)
            .then_with(|| a.0.cmp(&b.0))
    });
    ranked
}

// ---------------------------------------------------------------------------
// Line-to-byte helpers (mirror of ground_truth internals, self-contained)
// ---------------------------------------------------------------------------

/// Build a line-start byte table for `content`.
///
/// `line_starts[i]` is the byte offset of 1-based line `i + 1`.  The first
/// entry (`line_starts[0]`) is always `0` (line 1 starts at byte 0).
fn build_line_starts(content: &[u8]) -> Vec<u32> {
    let mut starts = vec![0u32];
    for (i, &b) in content.iter().enumerate() {
        if b == b'\n' {
            starts.push((i + 1) as u32);
        }
    }
    starts
}

/// Return the byte offset of 1-based line `line`.  Clamps to the last valid
/// entry; never panics on an empty or out-of-range `line_starts`.
fn line_to_byte(line_starts: &[u32], line: u32) -> u32 {
    if line_starts.is_empty() {
        return 0;
    }
    let idx = (line as usize).saturating_sub(1).min(line_starts.len() - 1);
    line_starts[idx]
}

// ---------------------------------------------------------------------------
// Symbol range lookup
// ---------------------------------------------------------------------------

/// Given a file path and a symbol hash (from `symbol_at`), return the
/// `(start, end)` byte range of that symbol by scanning `snap.ix.ranges_by_file`.
///
/// Returns `None` if the symbol is not found in the ranges index.
fn symbol_byte_range(
    snap: &ParentSnapshot,
    file: &str,
    symbol: codedb_store::Hash,
) -> Option<(u32, u32)> {
    let file_id = snap.ix.path_to_file.get(file)?;
    let entries = snap.ix.ranges_by_file.get(file_id)?;
    entries
        .iter()
        .find(|e| e.symbol == symbol)
        .map(|e| (e.start, e.end))
}

// ---------------------------------------------------------------------------
// Budget truncation helper
// ---------------------------------------------------------------------------

/// Truncate `s` to at most `max_bytes` bytes, retreating to the nearest valid
/// UTF-8 character boundary so the result is always valid UTF-8.
///
/// If `max_bytes >= s.len()` the original string is returned unchanged.
fn truncate_to_char_boundary(s: &str, max_bytes: usize) -> &str {
    if max_bytes >= s.len() {
        return s;
    }
    let mut end = max_bytes;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

// ---------------------------------------------------------------------------
// Public: baseline (whole-file arm)
// ---------------------------------------------------------------------------

/// Grep-and-read baseline: surfaces **whole files** in match-count ranked order.
///
/// ## Algorithm
///
/// 1. Extract terms from `task.task_text` using the shared
///    [`extract_identifiers`] splitter (identical to the CodeDB seeder).
/// 2. For each term run `git grep -c -F -e <term> <parent> -- '*.rs'` to get
///    per-file match counts; sum across terms per file.
/// 3. Rank files by total match count desc, then path asc.
/// 4. Read files in rank order via `git show <parent>:<file>`; accumulate
///    whole-file items `(0, file_len)` until adding the next file would exceed
///    `budget` tokens (checked via [`account`] over the accumulated ranges).
/// 5. `surfaced_symbols` = every symbol whose def-range lies in a surfaced file
///    (whole file ⇒ all symbols in that file).
///
/// No worktree checkout — only git object-database reads.
///
/// # Errors
///
/// Returns [`BenchError`] for git subprocess or UTF-8 failures.
pub fn baseline(
    repo: &Path,
    parent_sha: &str,
    task: &ReplayTask,
    budget: u32,
    snap: &ParentSnapshot,
) -> Result<ContextResult, BenchError> {
    let terms = extract_identifiers(&task.task_text);

    // Grep and rank.
    let hits = grep_rank(repo, parent_sha, &terms, false)?;
    let ranked = rank_files(hits);

    let mut items: Vec<SurfacedItem> = Vec::new();
    let mut ranges: Vec<(String, (u32, u32))> = Vec::new();
    let mut surfaced_files: BTreeSet<String> = BTreeSet::new();
    let mut surfaced_symbols: BTreeSet<String> = BTreeSet::new();

    for (file, _hits) in ranked {
        // Read the file bytes to determine its length.
        let bytes = match git_show_bytes(repo, parent_sha, &file) {
            Ok(b) => b,
            Err(_) => continue, // file disappeared — skip
        };
        // Use UTF-8 lossy content so that content.len() is consistent with est_tokens.
        let content = String::from_utf8_lossy(&bytes).into_owned();
        let file_len = content.len() as u32;
        let candidate_range = (file.clone(), (0u32, file_len));

        // Would adding this file exceed the budget?
        let mut probe = ranges.clone();
        probe.push(candidate_range.clone());
        if account(&probe) > budget {
            // Adding the full file would exceed the remaining budget.
            //
            // Truncate to the leading `remaining_budget * 4` bytes (on a UTF-8
            // char boundary) so that total_tokens ≤ budget is always guaranteed.
            // A real reader given a huge top-ranked file reads only the top of it;
            // force-including an oversized first file would bias the token
            // criterion toward CodeDB.
            let current_tokens = account(&ranges);
            let remaining_budget = budget.saturating_sub(current_tokens);
            if remaining_budget > 0 {
                let remaining_bytes = (remaining_budget as usize).saturating_mul(4);
                let truncated = truncate_to_char_boundary(&content, remaining_bytes);
                let truncated_len = truncated.len() as u32;
                ranges.push((file.clone(), (0u32, truncated_len)));
                items.push(SurfacedItem {
                    file: file.clone(),
                    byte_range: (0, truncated_len),
                    est_tokens: count_tokens(truncated_len),
                    content: truncated.to_owned(),
                });
                surfaced_files.insert(file.clone());
                // Only include symbols whose full def-range lies within the
                // truncated read bytes.
                if let Some(file_id) = snap.ix.path_to_file.get(&file) {
                    if let Some(entries) = snap.ix.ranges_by_file.get(file_id) {
                        for entry in entries {
                            if entry.end <= truncated_len {
                                if let Some(sym) = snap.ix.symbols.get(&entry.symbol) {
                                    surfaced_symbols.insert(sym.name_path.clone());
                                }
                            }
                        }
                    }
                }
            }
            break;
        }

        // Accept the full file.
        ranges.push(candidate_range);
        let est = count_tokens(file_len);
        items.push(SurfacedItem {
            file: file.clone(),
            byte_range: (0, file_len),
            est_tokens: est,
            content,
        });
        surfaced_files.insert(file.clone());

        // Collect all symbols in this file.
        if let Some(file_id) = snap.ix.path_to_file.get(&file) {
            if let Some(entries) = snap.ix.ranges_by_file.get(file_id) {
                for entry in entries {
                    if let Some(sym) = snap.ix.symbols.get(&entry.symbol) {
                        surfaced_symbols.insert(sym.name_path.clone());
                    }
                }
            }
        }
    }

    let total_tokens = account(&ranges);

    Ok(ContextResult {
        arm: "baseline".to_owned(),
        items,
        total_tokens,
        surfaced_files,
        surfaced_symbols,
    })
}

// ---------------------------------------------------------------------------
// Public: baseline_fn (innermost-symbol arm)
// ---------------------------------------------------------------------------

/// Grep-and-read baseline: surfaces the **innermost containing symbol** for
/// each grep-match line.
///
/// ## Algorithm
///
/// 1. Extract terms from `task.task_text` via [`extract_identifiers`].
/// 2. Run `git grep -c -F` (for ranking) and `git grep -n -F` (for match lines)
///    across all terms.
/// 3. Rank files by total match count desc, then path asc; iterate match lines
///    within each file in their ranked order.
/// 4. For each match line in each file:
///    - Read the file bytes (once per file, cached across terms) via
///      `git show <parent>:<file>`.
///    - Build a line-to-byte table over those bytes.
///    - Convert the 1-based line number to a byte offset.
///    - Call `symbol_at(&snap.ix, file, byte)` to find the innermost symbol.
///    - Accumulate distinct symbols (by name_path) until adding the next
///      symbol's byte range would exceed `budget` tokens.
/// 5. `surfaced_symbols` = the accumulated symbol `name_path`s.
///    `surfaced_files` = the files those symbols belong to.
///
/// No worktree checkout — only git object-database reads.
///
/// # Errors
///
/// Returns [`BenchError`] for git subprocess or UTF-8 failures.
pub fn baseline_fn(
    repo: &Path,
    parent_sha: &str,
    task: &ReplayTask,
    budget: u32,
    snap: &ParentSnapshot,
) -> Result<ContextResult, BenchError> {
    let terms = extract_identifiers(&task.task_text);

    // Grep and rank (with line numbers for baseline-fn).
    let hits = grep_rank(repo, parent_sha, &terms, true)?;
    let ranked = rank_files(hits);

    let mut items: Vec<SurfacedItem> = Vec::new();
    let mut ranges: Vec<(String, (u32, u32))> = Vec::new();
    let mut surfaced_files: BTreeSet<String> = BTreeSet::new();
    let mut surfaced_symbols: BTreeSet<String> = BTreeSet::new();

    // Cache file bytes (we may look at multiple match lines per file).
    let mut file_cache: HashMap<String, Vec<u8>> = HashMap::new();
    // Track which symbol name_paths we have already surfaced.
    let mut seen_symbols: BTreeSet<String> = BTreeSet::new();

    'outer: for (file, file_hits) in ranked {
        for lineno in &file_hits.match_lines {
            // Fetch file bytes (cached).
            if !file_cache.contains_key(&file) {
                match git_show_bytes(repo, parent_sha, &file) {
                    Ok(b) => {
                        file_cache.insert(file.clone(), b);
                    }
                    Err(_) => break, // file gone — skip all lines in this file
                }
            }
            let file_bytes = match file_cache.get(&file) {
                Some(b) => b,
                None => break,
            };

            // Convert 1-based line to byte offset.
            let line_starts = build_line_starts(file_bytes);
            let byte = line_to_byte(&line_starts, *lineno);

            // Find the innermost symbol at that byte.
            let result = symbol_at(&snap.ix, &file, byte);
            let hit = match result.items.into_iter().next() {
                Some(h) => h,
                None => continue,
            };

            // Skip already-surfaced symbols.
            if seen_symbols.contains(&hit.name_path) {
                continue;
            }

            // Resolve the symbol's byte range via ranges_by_file.
            let (sym_start, sym_end) = match symbol_byte_range(snap, &file, hit.symbol) {
                Some(r) => r,
                None => continue,
            };

            // Would adding this symbol exceed the budget?
            let candidate = (file.clone(), (sym_start, sym_end));
            let mut probe = ranges.clone();
            probe.push(candidate.clone());
            if account(&probe) > budget {
                // Symbol exceeds remaining budget.  Truncate its content to the
                // leading `remaining_budget * 4` bytes (on a UTF-8 char boundary)
                // so total_tokens ≤ budget is always guaranteed — even for the
                // first symbol.
                let current_tokens = account(&ranges);
                let remaining_budget = budget.saturating_sub(current_tokens);
                if remaining_budget > 0 {
                    let remaining_bytes = (remaining_budget as usize).saturating_mul(4);
                    let sym_bytes = file_bytes
                        .get(sym_start as usize..sym_end as usize)
                        .unwrap_or(&[]);
                    let sym_full = String::from_utf8_lossy(sym_bytes).into_owned();
                    let truncated = truncate_to_char_boundary(&sym_full, remaining_bytes);
                    let truncated_len = truncated.len() as u32;
                    let trunc_end = sym_start + truncated_len;
                    ranges.push((file.clone(), (sym_start, trunc_end)));
                    seen_symbols.insert(hit.name_path.clone());
                    surfaced_symbols.insert(hit.name_path);
                    surfaced_files.insert(file.clone());
                    items.push(SurfacedItem {
                        file: file.clone(),
                        byte_range: (sym_start, trunc_end),
                        est_tokens: count_tokens(truncated_len),
                        content: truncated.to_owned(),
                    });
                }
                break 'outer;
            }

            // Accept the full symbol: materialize content from the cached file bytes.
            let content = String::from_utf8_lossy(
                file_bytes
                    .get(sym_start as usize..sym_end as usize)
                    .unwrap_or(&[]),
            )
            .into_owned();
            let est = count_tokens(content.len() as u32);
            ranges.push(candidate);
            seen_symbols.insert(hit.name_path.clone());
            surfaced_symbols.insert(hit.name_path);
            surfaced_files.insert(file.clone());
            items.push(SurfacedItem {
                file: file.clone(),
                byte_range: (sym_start, sym_end),
                est_tokens: est,
                content,
            });
        }
    }

    let total_tokens = account(&ranges);

    Ok(ContextResult {
        arm: "baseline-fn".to_owned(),
        items,
        total_tokens,
        surfaced_files,
        surfaced_symbols,
    })
}

// ---------------------------------------------------------------------------
// Shared content-grep seeding (used by the CodeDB arm)
// ---------------------------------------------------------------------------

/// Map the task's content-grep hits to the innermost enclosing symbol
/// `name_path`s, so the CodeDB arm can **seed** from the same entry points the
/// baselines read from.
///
/// This levels the retrieval doorway: the baselines grep the task terms against
/// file *content* and read the hits, while CodeDB's lexical seeder only matched
/// terms against symbol *names* — so on any task whose text names a concept
/// rather than a symbol, CodeDB seeded nothing and surfaced nothing. Feeding
/// these grep-derived symbols through the existing `explicit_symbols` door lets
/// CodeDB's structural expansion run from the same start the baselines get; the
/// comparison then isolates whether structure adds value over plain grep+read.
///
/// Returns deduped `name_path`s in grep-rank order (match-count desc, path asc,
/// then match-line order within a file), capped at `max`.
///
/// # Errors
///
/// Returns [`BenchError`] for git subprocess or UTF-8 failures.
pub(crate) fn grep_seed_symbols(
    repo: &Path,
    parent: &str,
    task_text: &str,
    snap: &ParentSnapshot,
    max: usize,
) -> Result<Vec<String>, BenchError> {
    let terms = extract_identifiers(task_text);
    let hits = grep_rank(repo, parent, &terms, true)?;
    let ranked = rank_files(hits);

    let mut out: Vec<String> = Vec::new();
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut file_cache: HashMap<String, Vec<u8>> = HashMap::new();

    'outer: for (file, file_hits) in ranked {
        for lineno in &file_hits.match_lines {
            if !file_cache.contains_key(&file) {
                match git_show_bytes(repo, parent, &file) {
                    Ok(b) => {
                        file_cache.insert(file.clone(), b);
                    }
                    Err(_) => break, // file gone at parent — skip its lines
                }
            }
            let Some(bytes) = file_cache.get(&file) else {
                break;
            };
            let line_starts = build_line_starts(bytes);
            let byte = line_to_byte(&line_starts, *lineno);
            if let Some(hit) = symbol_at(&snap.ix, &file, byte).items.into_iter().next() {
                if seen.insert(hit.name_path.clone()) {
                    out.push(hit.name_path);
                    if out.len() >= max {
                        break 'outer;
                    }
                }
            }
        }
    }

    Ok(out)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::snapshot::build_parent_snapshot;
    use std::process::Command as Cmd;

    // -----------------------------------------------------------------------
    // Synthetic repo helper
    // -----------------------------------------------------------------------

    fn make_repo() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().to_path_buf();
        let run = |args: &[&str]| {
            assert!(
                Cmd::new("git")
                    .arg("-C")
                    .arg(&path)
                    .args(args)
                    .status()
                    .expect("git")
                    .success(),
                "git {args:?} failed"
            );
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
        (dir, path)
    }

    fn write_commit(repo: &Path, files: &[(&str, &str)], message: &str) -> String {
        for (name, content) in files {
            if let Some(parent) = std::path::Path::new(name).parent() {
                std::fs::create_dir_all(repo.join(parent)).expect("mkdir");
            }
            std::fs::write(repo.join(name), content).expect("write");
        }
        let out = |args: &[&str]| {
            Cmd::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .output()
                .expect("git")
        };
        assert!(out(&["add", "."]).status.success());
        let commit = out(&["commit", "-m", message]);
        assert!(
            commit.status.success(),
            "commit failed: {}",
            String::from_utf8_lossy(&commit.stderr)
        );
        let sha = out(&["rev-parse", "HEAD"]);
        String::from_utf8(sha.stdout)
            .expect("utf8")
            .trim()
            .to_owned()
    }

    // -----------------------------------------------------------------------
    // Helper: build a two-commit repo + ParentSnapshot
    // -----------------------------------------------------------------------

    /// Returns `(TempDir, repo, parent_sha, snap)`.
    ///
    /// Parent commit has:
    /// - `src/lib.rs`     — exports `pub mod auth` and `pub mod net`.
    /// - `src/auth.rs`    — contains `pub fn authenticate_user()`.
    /// - `src/net.rs`     — contains `pub fn connect_socket()`.
    ///
    /// Child commit touches `src/auth.rs` (adds a line), which is the commit
    /// that would generate the task.
    fn setup_repo() -> (
        tempfile::TempDir,
        std::path::PathBuf,
        String,
        ParentSnapshot,
    ) {
        let (dir, repo) = make_repo();

        let parent_sha = write_commit(
            &repo,
            &[
                ("src/lib.rs", "pub mod auth;\npub mod net;\n"),
                (
                    "src/auth.rs",
                    "/// Authenticate a user.\npub fn authenticate_user() -> bool { true }\n",
                ),
                (
                    "src/net.rs",
                    "/// Connect a socket.\npub fn connect_socket() -> bool { false }\n",
                ),
            ],
            "add auth and net modules with initial implementations",
        );

        // Child commit (changes auth.rs so we have a proper parent/child).
        write_commit(
            &repo,
            &[(
                "src/auth.rs",
                "/// Authenticate a user.\npub fn authenticate_user() -> bool { false }\n",
            )],
            "fix authenticate_user to return false by default",
        );

        let snap = build_parent_snapshot(&repo, &parent_sha).expect("build_parent_snapshot");

        (dir, repo, parent_sha, snap)
    }

    // -----------------------------------------------------------------------
    // Test: grep_seed_symbols maps a content-grep hit to the enclosing symbol
    // -----------------------------------------------------------------------

    /// A task whose text names a concept present in a file's CONTENT (but here
    /// also as a symbol) must yield the enclosing symbol as a seed — this is the
    /// doorway CodeDB was missing (its lexical seeder only matched symbol names).
    #[test]
    fn grep_seed_symbols_maps_hit_to_enclosing_symbol() {
        let (_dir, repo, parent_sha, snap) = setup_repo();

        // "authenticate" appears in src/auth.rs (both in the doc comment and the
        // fn name); grep-seeding must surface the enclosing `authenticate_user`.
        let seeds = grep_seed_symbols(&repo, &parent_sha, "authenticate the user", &snap, 24)
            .expect("grep_seed_symbols must not error");

        assert!(
            seeds.iter().any(|s| s.ends_with("authenticate_user")),
            "expected a seed ending in authenticate_user; got {seeds:?}"
        );
    }

    /// A task whose text matches nothing in file content yields no seeds (and no
    /// error) — the honest empty case.
    #[test]
    fn grep_seed_symbols_empty_on_no_match() {
        let (_dir, repo, parent_sha, snap) = setup_repo();
        let seeds = grep_seed_symbols(
            &repo,
            &parent_sha,
            "xyzzy_absolutely_no_match_possible_zzz",
            &snap,
            24,
        )
        .expect("grep_seed_symbols must not error on no matches");
        assert!(seeds.is_empty(), "no seeds expected; got {seeds:?}");
    }

    // -----------------------------------------------------------------------
    // Test: non-strawman sanity — grep finds the right file
    // -----------------------------------------------------------------------

    /// A task whose natural text contains a grep-able function name (`authenticate`)
    /// should cause `baseline` to include `src/auth.rs` in `surfaced_files`.
    ///
    /// This ensures the baseline is non-trivial: it actually finds and ranks the
    /// relevant file, which is necessary for a meaningful comparison with CodeDB.
    #[test]
    fn baseline_sanity_finds_auth_file() {
        let (_dir, repo, parent_sha, snap) = setup_repo();

        let task = ReplayTask {
            id: "test-task".to_owned(),
            parent: parent_sha.clone(),
            task_text: "implement authenticate user login flow".to_owned(),
            gt_files: BTreeSet::from(["src/auth.rs".to_owned()]),
            gt_symbols: BTreeSet::new(),
            test_signal: crate::types::TestSignal::RepoDefault,
            class: crate::types::TaskClass::Clear,
            leakage_flag: false,
        };

        let result =
            baseline(&repo, &parent_sha, &task, 8192, &snap).expect("baseline must not error");

        // The relevant file must be surfaced.
        assert!(
            result.surfaced_files.contains("src/auth.rs"),
            "baseline must surface src/auth.rs; surfaced: {:?}",
            result.surfaced_files
        );

        // Recall: gt_file found → recall = 1.0 for this single-file task.
        let recall = result
            .surfaced_files
            .iter()
            .filter(|f| task.gt_files.contains(f.as_str()))
            .count() as f64
            / task.gt_files.len() as f64;
        assert!(
            recall >= 0.5,
            "recall must be ≥ 0.5 for a grep-able task; got {recall}"
        );
    }

    // -----------------------------------------------------------------------
    // Test: total_tokens <= budget even when the top-ranked file alone exceeds
    // -----------------------------------------------------------------------

    /// Guards the I2 truncation fix: previously the `!ranges.is_empty()` guard
    /// force-included the first file regardless of size, so a huge top-ranked
    /// file would make total_tokens > budget.
    #[test]
    fn baseline_truncates_when_first_file_exceeds_budget() {
        let (dir, repo) = make_repo();

        // A file larger than budget: 500 repetitions of a searchable term.
        // 500 × 14 bytes = 7000 bytes ≈ 1750 tokens (budget is 100).
        let large_content = "use_this_term\n".repeat(500);
        let budget = 100u32;

        let parent_sha = write_commit(
            &repo,
            &[
                ("src/big.rs", &large_content),
                ("src/small.rs", "// tiny file\n"),
            ],
            "add oversized file",
        );
        // Child commit so parent_sha has a proper parent/child relationship.
        write_commit(&repo, &[("src/small.rs", "// updated\n")], "update");

        let snap = build_parent_snapshot(&repo, &parent_sha).expect("build_parent_snapshot");

        let task = ReplayTask {
            id: "t".to_owned(),
            parent: parent_sha.clone(),
            task_text: "use_this_term".to_owned(),
            gt_files: BTreeSet::new(),
            gt_symbols: BTreeSet::new(),
            test_signal: crate::types::TestSignal::RepoDefault,
            class: crate::types::TaskClass::Clear,
            leakage_flag: false,
        };

        let result =
            baseline(&repo, &parent_sha, &task, budget, &snap).expect("baseline must not error");

        assert!(
            result.total_tokens <= budget,
            "baseline total_tokens {} must not exceed budget {} \
             even when the top-ranked file alone exceeds budget",
            result.total_tokens,
            budget,
        );
        // The oversized file must still appear in surfaced_files (just truncated).
        assert!(
            result.surfaced_files.contains("src/big.rs"),
            "truncated file must still appear in surfaced_files; got: {:?}",
            result.surfaced_files
        );

        drop(dir);
    }

    /// Same truncation guarantee for `baseline_fn`: the first symbol must not
    /// inflate total_tokens above budget even if its body alone exceeds it.
    #[test]
    fn baseline_fn_truncates_when_first_symbol_exceeds_budget() {
        let (_dir, repo, parent_sha, snap) = setup_repo();

        // Budget so small (1 token = 4 bytes) that even the shortest function
        // body will exceed it.
        let budget = 1u32;

        let task = ReplayTask {
            id: "t".to_owned(),
            parent: parent_sha.clone(),
            task_text: "authenticate user".to_owned(),
            gt_files: BTreeSet::new(),
            gt_symbols: BTreeSet::new(),
            test_signal: crate::types::TestSignal::RepoDefault,
            class: crate::types::TaskClass::Clear,
            leakage_flag: false,
        };

        let result = baseline_fn(&repo, &parent_sha, &task, budget, &snap)
            .expect("baseline_fn must not error");

        assert!(
            result.total_tokens <= budget,
            "baseline_fn total_tokens {} must not exceed budget {} \
             even when the first symbol alone exceeds budget",
            result.total_tokens,
            budget,
        );
    }

    // -----------------------------------------------------------------------
    // Test: total_tokens <= budget for baseline
    // -----------------------------------------------------------------------

    #[test]
    fn baseline_respects_token_budget() {
        let (_dir, repo, parent_sha, snap) = setup_repo();

        let task = ReplayTask {
            id: "t".to_owned(),
            parent: parent_sha.clone(),
            task_text: "authenticate user connect socket".to_owned(),
            gt_files: BTreeSet::new(),
            gt_symbols: BTreeSet::new(),
            test_signal: crate::types::TestSignal::RepoDefault,
            class: crate::types::TaskClass::Clear,
            leakage_flag: false,
        };

        for budget in [64u32, 256, 4096] {
            let result = baseline(&repo, &parent_sha, &task, budget, &snap)
                .expect("baseline must not error");
            assert!(
                result.total_tokens <= budget,
                "baseline total_tokens {} exceeds budget {} (budget={})",
                result.total_tokens,
                budget,
                budget
            );
        }
    }

    // -----------------------------------------------------------------------
    // Test: total_tokens <= budget for baseline_fn
    // -----------------------------------------------------------------------

    #[test]
    fn baseline_fn_respects_token_budget() {
        let (_dir, repo, parent_sha, snap) = setup_repo();

        let task = ReplayTask {
            id: "t".to_owned(),
            parent: parent_sha.clone(),
            task_text: "authenticate user connect socket".to_owned(),
            gt_files: BTreeSet::new(),
            gt_symbols: BTreeSet::new(),
            test_signal: crate::types::TestSignal::RepoDefault,
            class: crate::types::TaskClass::Clear,
            leakage_flag: false,
        };

        for budget in [64u32, 256, 4096] {
            let result = baseline_fn(&repo, &parent_sha, &task, budget, &snap)
                .expect("baseline_fn must not error");
            assert!(
                result.total_tokens <= budget,
                "baseline_fn total_tokens {} exceeds budget {} (budget={})",
                result.total_tokens,
                budget,
                budget
            );
        }
    }

    // -----------------------------------------------------------------------
    // Test: fairness — token counting uses count_tokens (same fn as codedb arm)
    // -----------------------------------------------------------------------

    /// Verify that a whole-file read's `total_tokens` matches `count_tokens(file_len)`.
    ///
    /// This guards the fairness invariant: the baseline and CodeDB arms use
    /// identical token estimation.
    #[test]
    fn baseline_uses_shared_count_tokens() {
        let (_dir, repo, parent_sha, snap) = setup_repo();

        // Task text that matches a unique-enough term to surface exactly auth.rs.
        let task = ReplayTask {
            id: "t".to_owned(),
            parent: parent_sha.clone(),
            task_text: "authenticate user login".to_owned(),
            gt_files: BTreeSet::new(),
            gt_symbols: BTreeSet::new(),
            test_signal: crate::types::TestSignal::RepoDefault,
            class: crate::types::TaskClass::Clear,
            leakage_flag: false,
        };

        let result =
            baseline(&repo, &parent_sha, &task, 8192, &snap).expect("baseline must not error");

        // For each surfaced item, est_tokens must equal count_tokens(content.len()).
        for item in &result.items {
            let expected = count_tokens(item.content.len() as u32);
            assert_eq!(
                item.est_tokens,
                expected,
                "est_tokens for {} should be count_tokens(content.len()={}) = {}, got {}",
                item.file,
                item.content.len(),
                expected,
                item.est_tokens
            );
            // byte_range must reflect the content length (for whole-file items).
            let (start, end) = item.byte_range;
            assert_eq!(
                end.saturating_sub(start),
                item.content.len() as u32,
                "byte_range span for {} must equal content.len()",
                item.file
            );
        }

        // total_tokens must equal account() over the whole-file ranges.
        let ranges: Vec<(String, (u32, u32))> = result
            .items
            .iter()
            .map(|i| (i.file.clone(), i.byte_range))
            .collect();
        let expected_total = account(&ranges);
        assert_eq!(
            result.total_tokens, expected_total,
            "total_tokens must equal account() over surfaced ranges"
        );
    }

    // -----------------------------------------------------------------------
    // Test: baseline_fn surfaces ≤ tokens than baseline (functions, not whole files)
    // -----------------------------------------------------------------------

    #[test]
    fn baseline_fn_surfaces_fewer_or_equal_tokens_than_baseline() {
        let (_dir, repo, parent_sha, snap) = setup_repo();

        let task = ReplayTask {
            id: "t".to_owned(),
            parent: parent_sha.clone(),
            task_text: "authenticate user connect socket".to_owned(),
            gt_files: BTreeSet::new(),
            gt_symbols: BTreeSet::new(),
            test_signal: crate::types::TestSignal::RepoDefault,
            class: crate::types::TaskClass::Clear,
            leakage_flag: false,
        };

        let budget = 8192u32;
        let result_whole =
            baseline(&repo, &parent_sha, &task, budget, &snap).expect("baseline must not error");
        let result_fn = baseline_fn(&repo, &parent_sha, &task, budget, &snap)
            .expect("baseline_fn must not error");

        assert!(
            result_fn.total_tokens <= result_whole.total_tokens,
            "baseline_fn ({} tokens) must use ≤ tokens than baseline ({} tokens)",
            result_fn.total_tokens,
            result_whole.total_tokens
        );
    }

    // -----------------------------------------------------------------------
    // Test: empty grep (no term matches) → empty result, no error
    // -----------------------------------------------------------------------

    #[test]
    fn baseline_empty_grep_returns_empty_result() {
        let (_dir, repo, parent_sha, snap) = setup_repo();

        // Task text that will produce no grep matches in the repo.
        let task = ReplayTask {
            id: "t".to_owned(),
            parent: parent_sha.clone(),
            task_text: "xyzzy_absolutely_no_match_possible_zzz".to_owned(),
            gt_files: BTreeSet::new(),
            gt_symbols: BTreeSet::new(),
            test_signal: crate::types::TestSignal::RepoDefault,
            class: crate::types::TaskClass::Clear,
            leakage_flag: false,
        };

        let result = baseline(&repo, &parent_sha, &task, 8192, &snap)
            .expect("baseline must not error on no matches");

        assert!(
            result.items.is_empty(),
            "no items expected when grep finds nothing"
        );
        assert!(result.surfaced_files.is_empty(), "no files expected");
        assert!(result.surfaced_symbols.is_empty(), "no symbols expected");
        assert_eq!(result.total_tokens, 0, "zero tokens for empty result");
    }

    #[test]
    fn baseline_fn_empty_grep_returns_empty_result() {
        let (_dir, repo, parent_sha, snap) = setup_repo();

        let task = ReplayTask {
            id: "t".to_owned(),
            parent: parent_sha.clone(),
            task_text: "xyzzy_absolutely_no_match_possible_zzz".to_owned(),
            gt_files: BTreeSet::new(),
            gt_symbols: BTreeSet::new(),
            test_signal: crate::types::TestSignal::RepoDefault,
            class: crate::types::TaskClass::Clear,
            leakage_flag: false,
        };

        let result = baseline_fn(&repo, &parent_sha, &task, 8192, &snap)
            .expect("baseline_fn must not error on no matches");

        assert!(
            result.items.is_empty(),
            "no items expected when grep finds nothing"
        );
        assert!(result.surfaced_files.is_empty(), "no files expected");
        assert!(result.surfaced_symbols.is_empty(), "no symbols expected");
        assert_eq!(result.total_tokens, 0, "zero tokens for empty result");
    }
}
