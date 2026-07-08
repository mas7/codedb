//! Model-free IMPACT axis: blast-radius frontier arms and the name-grep caller
//! baseline.
//!
//! This module is the IMPACT counterpart of `baseline.rs` for the LOCATE axis.
//! It provides:
//!
//! * [`namegrep_caller_files`] — the name-grep caller baseline: for each seed
//!   symbol's short name, `git grep -l -F -e <name> <parent> -- '*.rs'` and take
//!   the files that contain it, minus the seed files.  This is the textual
//!   analogue of "who calls X" that the codedb blast-radius frontier is measured
//!   against.
//! * [`impact_frontier`] — the codedb IMPACT arm: resolves changed symbols to
//!   seed hashes from the parent snapshot's graph, then calls the
//!   `codedb_context::frontier::frontier` function directly (NOT via
//!   `context_for_task`, which text-seeds).  Takes an explicit `depth` lever so
//!   Task 5 can ablate depth 0 / 1 / 2 / 3 without an env-var override.
//! * [`impact_frontier_filtered`] — a thin wrapper around [`impact_frontier`]
//!   that post-filters the returned [`Frontier`] to only the items whose `why`
//!   chain contains at least one edge of an allowed [`codedb_resolve::EdgeKind`].
//!   Enables the Task 5 edge-kind ablation: Calls-only, +TestsCovers,
//!   +ImplementsTrait — isolating which edge type carries the blast-recall signal.
//! * [`seed_files_of`] — the parent-side files of the seed symbols, used to
//!   build the `seed_files` exclusion set for both the frontier prediction and
//!   the ripple ground truth.
//!
//! All git functions use the same no-checkout tree-grep discipline as
//! `baseline.rs`: only git object-database reads, no worktree checkout.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use codedb_context::contracts::{
    contract_frontier, ChangeKind, ContractStatus, EditSite, FrontierDir, ProposedChange,
};
use codedb_context::frontier::{frontier, Frontier, FRONTIER_MAX_ITEMS};
use codedb_context::packet::{SeedSource, SeedTrace};
use codedb_query::query::resolve_symbol_ref;
use codedb_query::result::SymbolRef;
use codedb_resolve::{Confidence, EdgeKind};

use crate::replay::BenchError;
use crate::snapshot::ParentSnapshot;

// ---------------------------------------------------------------------------
// Internal git helper (mirrors baseline.rs::git_run)
// ---------------------------------------------------------------------------

/// Run `git -C <repo> <args>` and return `(stdout, exit_success)`.
///
/// `git grep` exits 1 on "no matches" — that is NOT an error from the caller's
/// perspective.  This helper returns both the raw output and a success flag,
/// letting callers decide.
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

// ---------------------------------------------------------------------------
// Public: namegrep_caller_files (name-grep caller baseline)
// ---------------------------------------------------------------------------

/// Name-grep caller baseline: the textual analogue of "who calls X".
///
/// For each seed symbol's short name (the last `::` segment of a `name_path`,
/// or the full name if no `::` is present), runs:
///
/// ```text
/// git grep -l -F -e <name> <parent> -- '*.rs'
/// ```
///
/// and collects the files that contain the name.  Files in `seed_files` are
/// excluded so that the seed's own definition file does not appear in the result
/// (the seed is the origin; the result is the cross-file ripple).
///
/// The result is deduplicated in first-seen order (name iteration order, then
/// git grep output order within each name).
///
/// ## No-checkout discipline
///
/// Like `baseline.rs`, this function never checks out a worktree.  All content
/// is read from the git object database at `parent`.
///
/// # Errors
///
/// Returns [`BenchError`] for git subprocess or UTF-8 failures.
pub fn namegrep_caller_files(
    repo: &Path,
    parent: &str,
    seed_short_names: &[String],
    seed_files: &BTreeSet<String>,
) -> Result<Vec<String>, BenchError> {
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut out: Vec<String> = Vec::new();

    for name in seed_short_names {
        // -l: print only file names (files-with-matches).
        // -F: literal (no regex) match.
        // --no-color: suppress ANSI codes.
        // -e <name>: the search term.
        // <parent>: the tree-ish to search in (no worktree checkout).
        // -- '*.rs': restrict to Rust source files.
        let (stdout, ok) = git_run(
            repo,
            &[
                "grep",
                "-l",
                "-F",
                "--no-color",
                "-e",
                name,
                parent,
                "--",
                "*.rs",
            ],
        )?;

        if !ok || stdout.trim().is_empty() {
            // No matches for this name — not an error.
            continue;
        }

        // Output format when grepping a tree revision:
        //   <parent>:src/a.rs
        // Strip the leading "<parent>:" prefix (exactly as baseline.rs:133 does).
        for raw_line in stdout.lines() {
            let file = raw_line
                .split_once(':')
                .map(|p| p.1)
                .unwrap_or(raw_line)
                .trim();

            if file.is_empty() {
                continue;
            }
            let file = file.to_owned();

            // Exclude seed files (the origin of the change).
            if seed_files.contains(&file) {
                continue;
            }

            // Deduplicate in first-seen order.
            if seen.insert(file.clone()) {
                out.push(file);
            }
        }
    }

    Ok(out)
}

// ---------------------------------------------------------------------------
// Public: impact_frontier (Task 4)
// ---------------------------------------------------------------------------

/// Build a blast-radius frontier seeded from the oracle's changed symbols.
///
/// Resolves each `gt_symbol` name-path to one or more symbol hashes in the
/// parent snapshot's graph, constructs [`SeedTrace`] entries with
/// [`SeedSource::Explicit`] and strength `1.0`, then calls
/// [`codedb_context::frontier::frontier`] **directly** — NOT via
/// `context_for_task`, which text-seeds from the task description.  The direct
/// call is the honest, non-circular seeding: seeds = the symbols the commit
/// changed, not words the task description contains.
///
/// `depth` is an explicit code lever (not an env-var override) so the Task 5
/// attribution ablation can compare depth 0 / 1 / 2 / 3 without changing the
/// `FRONTIER_MAX_DEPTH` constant.
///
/// `floor` defaults to [`Confidence::Probable`] in callers (the production
/// `TaskRequest` default), but accepting it as a parameter lets Task 5b ablate
/// the confidence floor independently.
///
/// Symbols that cannot be resolved in the parent snapshot (e.g. pure additions
/// that didn't exist at the parent) contribute no seeds — this is correct: a
/// brand-new symbol has no prior callers, so it has no blast.
#[must_use]
pub fn impact_frontier(
    snap: &ParentSnapshot,
    gt_symbols: &BTreeSet<String>,
    depth: u32,
    floor: Confidence,
) -> Frontier {
    let ix = &snap.ix;
    let mut seeds: Vec<SeedTrace> = Vec::new();

    for name in gt_symbols {
        for id in resolve_symbol_ref(ix, &SymbolRef::NamePath(name.clone())) {
            let name_path = ix
                .symbols
                .get(&id)
                .map(|s| s.name_path.clone())
                .unwrap_or_else(|| name.clone());
            seeds.push(SeedTrace {
                symbol: id,
                name_path,
                source: SeedSource::Explicit,
                strength: 1.0,
            });
        }
    }

    frontier(ix, &seeds, depth, FRONTIER_MAX_ITEMS, floor)
}

// ---------------------------------------------------------------------------
// Public: impact_frontier_filtered (Task 5 — edge-kind ablation)
// ---------------------------------------------------------------------------

/// Edge-kind ablation wrapper: calls [`impact_frontier`] then post-filters the
/// [`Frontier`] to keep only items whose `why` chain contains at least one edge
/// of a kind in `allowed_kinds`.
///
/// This is the Task 5 code lever for the edge-kind attribution ablation: run
/// three passes restricting to `Calls`-only, `Calls+TestsCovers`,
/// `Calls+TestsCovers+ImplementsTrait` and compare `blast_recall` per pass to
/// isolate which edge type carries the recall signal.
///
/// ## Design
///
/// The frontier BFS inside `impact_frontier` already restricts traversal to
/// `is_blast_kind` edges (Calls, References, ImplementsTrait, TestsCovers).
/// Post-filtering the `why` chain narrows the *attribution*: an item is kept
/// only when its *justifying* edge chain includes an edge of an allowed kind.
/// This is a lighter-weight ablation than re-running the BFS with a restricted
/// edge set, and it is sufficient for the "which edge kind carries the signal?"
/// question — items reached via a Calls edge but whose `why` includes only
/// References would not appear in a Calls-only filter, which is the honest
/// attribution.
///
/// An empty `allowed_kinds` slice yields an empty frontier (every item is
/// filtered out) — this is the expected behaviour (no allowed edges ⇒ no
/// attributable recall).
///
/// `depth` and `floor` are passed directly to [`impact_frontier`]; see that
/// function's documentation for their semantics.
#[must_use]
pub fn impact_frontier_filtered(
    snap: &ParentSnapshot,
    gt_symbols: &BTreeSet<String>,
    depth: u32,
    floor: Confidence,
    allowed_kinds: &[EdgeKind],
) -> Frontier {
    let raw = impact_frontier(snap, gt_symbols, depth, floor);
    let items = raw
        .items
        .into_iter()
        .filter(|fi| fi.why.iter().any(|step| allowed_kinds.contains(&step.kind)))
        .collect();
    Frontier {
        items,
        truncated: raw.truncated,
    }
}

// ---------------------------------------------------------------------------
// Public: seed_files_of (Task 4)
// ---------------------------------------------------------------------------

/// Return the parent-side file paths of the seed symbols.
///
/// For each name in `gt_symbols`, resolves it to symbol hashes in the parent
/// snapshot, then looks up each symbol's enclosing file to get the
/// repo-relative path.  These paths form the `seed_files` exclusion set used
/// by both:
///
/// * [`crate::metrics::frontier_files`] — to strip the seed's own file from the
///   frontier *prediction* (avoid crediting trivial intra-file results), and
/// * [`crate::metrics::ripple_files`] — to strip the seed's own file from the
///   *ground truth* (the observed ripple is `gt_files \ seed_files`).
///
/// Symbols that fail to resolve contribute nothing (silently skipped), which is
/// the right behaviour for pure additions that didn't exist at the parent.
#[must_use]
pub fn seed_files_of(snap: &ParentSnapshot, gt_symbols: &BTreeSet<String>) -> BTreeSet<String> {
    let ix = &snap.ix;
    let mut files: BTreeSet<String> = BTreeSet::new();

    for name in gt_symbols {
        for id in resolve_symbol_ref(ix, &SymbolRef::NamePath(name.clone())) {
            if let Some(sym_fact) = ix.symbols.get(&id) {
                if let Some(file_fact) = ix.files.get(&sym_fact.file) {
                    if !file_fact.path.is_empty() {
                        files.insert(file_fact.path.clone());
                    }
                }
            }
        }
    }

    files
}

// ---------------------------------------------------------------------------
// Public: contracts_renegotiated_files (Task 6)
// ---------------------------------------------------------------------------

/// Model-free contracts precision: upstream Renegotiated files for a proposed
/// change.
///
/// For each `(name, kind)` pair in `change_kinds`, resolves `name` to a symbol
/// hash in the parent snapshot, builds a [`ProposedChange`] with one
/// [`EditSite`] per resolved symbol, then calls
/// [`codedb_context::contracts::contract_frontier`] directly to classify every
/// upstream caller as [`ContractStatus::Preserved`] or
/// [`ContractStatus::Renegotiated`].
///
/// Returns the deduplicated, first-seen-order list of file paths for upstream
/// **Renegotiated** contracts, with the `seed_files` excluded.  This is the
/// "actionable blast subset": only symbols whose callers are genuinely exposed
/// by the interface change appear here.  Preserved contracts (body-only changes)
/// yield an empty result, reflecting the model-free prediction that those callers
/// do not need to change.
///
/// ## Non-circular guarantee
///
/// `seed_files` (the origin files of the changed symbols) are excluded from the
/// result by the same rule applied to [`crate::metrics::frontier_files`] — the
/// seed's own file is the edit origin, not the ripple.
///
/// ## Confidence floor
///
/// `floor` is passed directly to [`contract_frontier`]; callers should use
/// [`Confidence::Probable`] (the production default) for the main sweep or
/// [`Confidence::Textual`] for a permissive ablation.
///
/// ## Note on `MAX_CONTRACT_DEPTH`
///
/// This function uses the [`codedb_context::contracts::MAX_CONTRACT_DEPTH`]
/// constant (2) for the BFS depth — the same default as production serving.
/// The Task 5 depth lever applies to the blast-radius frontier BFS
/// ([`impact_frontier`]), not to the contracts BFS.
#[must_use]
pub fn contracts_renegotiated_files(
    snap: &ParentSnapshot,
    change_kinds: &[(String, ChangeKind)],
    seed_files: &BTreeSet<String>,
    floor: Confidence,
) -> Vec<String> {
    use codedb_context::contracts::MAX_CONTRACT_DEPTH;

    let ix = &snap.ix;

    // Build the proposed change from (name, kind) pairs.
    let mut edit_sites: Vec<EditSite> = Vec::new();
    for (name, kind) in change_kinds {
        // Use the short name (last `::` segment) for lookup, mirroring
        // `contract_gate.rs:200` which does `ix.by_name.get(name)`.
        let short = name.rsplit("::").next().unwrap_or(name.as_str());
        if let Some(ids) = ix.by_name.get(short) {
            for &id in ids {
                edit_sites.push(EditSite {
                    symbol: id,
                    kind: *kind,
                });
            }
        }
    }

    if edit_sites.is_empty() {
        return Vec::new();
    }

    let proposed = ProposedChange { edit_sites };
    let contracts = contract_frontier(ix, &proposed, MAX_CONTRACT_DEPTH, floor);

    // Collect upstream Renegotiated relier file paths, excluding seed files,
    // deduplicated in first-seen order (deterministic: contracts are sorted).
    let mut seen: BTreeSet<String> = BTreeSet::new();
    let mut out: Vec<String> = Vec::new();
    for c in &contracts {
        if c.direction != FrontierDir::Upstream || c.status != ContractStatus::Renegotiated {
            continue;
        }
        // Resolve the relier's file path via the symbols index.
        let file = ix
            .symbols
            .get(&c.relier)
            .and_then(|sym| ix.files.get(&sym.file))
            .map(|ff| ff.path.clone())
            .unwrap_or_default();

        if file.is_empty() || seed_files.contains(&file) {
            continue;
        }
        if seen.insert(file.clone()) {
            out.push(file);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as Cmd;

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

    /// Build the canonical three-file repo used by the unit tests.
    ///
    /// Returns `(TempDir, repo_path, parent_sha)`.
    fn setup_repo() -> (tempfile::TempDir, std::path::PathBuf, String) {
        let (dir, repo) = make_repo();

        let parent_sha = write_commit(
            &repo,
            &[
                (
                    "src/b.rs",
                    "/// The target function.\npub fn target() -> bool { true }\n",
                ),
                (
                    "src/a.rs",
                    "/// Calls target.\npub fn caller() -> bool { target() }\n",
                ),
                (
                    "src/c.rs",
                    "/// Completely unrelated.\npub fn unrelated() -> u32 { 42 }\n",
                ),
            ],
            "add target, caller, and unrelated",
        );

        // Child commit: change the seed symbol.
        write_commit(
            &repo,
            &[(
                "src/b.rs",
                "/// The target function (updated).\npub fn target() -> bool { false }\n",
            )],
            "change target",
        );

        (dir, repo, parent_sha)
    }

    #[test]
    fn namegrep_finds_caller_excludes_seed() {
        let (_dir, repo, parent_sha) = setup_repo();

        let names = vec!["target".to_owned()];
        let seed_files: BTreeSet<String> = ["src/b.rs".to_owned()].into_iter().collect();

        let result =
            namegrep_caller_files(&repo, &parent_sha, &names, &seed_files).expect("must not error");

        assert!(
            result.contains(&"src/a.rs".to_owned()),
            "src/a.rs must appear (calls target); got: {result:?}"
        );
        assert!(
            !result.contains(&"src/b.rs".to_owned()),
            "src/b.rs (seed) must not appear; got: {result:?}"
        );
        assert!(
            !result.contains(&"src/c.rs".to_owned()),
            "src/c.rs must not appear (no reference to target); got: {result:?}"
        );
    }

    #[test]
    fn namegrep_empty_on_no_match() {
        let (_dir, repo, parent_sha) = setup_repo();

        let names = vec!["xyzzy_no_such_name_in_any_file".to_owned()];
        let seed_files: BTreeSet<String> = ["src/b.rs".to_owned()].into_iter().collect();

        let result = namegrep_caller_files(&repo, &parent_sha, &names, &seed_files)
            .expect("must not error on empty");

        assert!(result.is_empty(), "expected empty; got: {result:?}");
    }

    #[test]
    fn namegrep_deduplicates_across_names() {
        let (_dir, repo, parent_sha) = setup_repo();

        // Both "target" and "caller" appear in src/a.rs.
        // "target" also appears in src/b.rs (seed → excluded).
        let names = vec!["target".to_owned(), "caller".to_owned()];
        let seed_files: BTreeSet<String> = ["src/b.rs".to_owned()].into_iter().collect();

        let result =
            namegrep_caller_files(&repo, &parent_sha, &names, &seed_files).expect("must not error");

        // src/a.rs must appear exactly once (not twice).
        let count_a = result.iter().filter(|f| f.as_str() == "src/a.rs").count();
        assert_eq!(
            count_a, 1,
            "src/a.rs must appear exactly once; got: {result:?}"
        );
    }
}
