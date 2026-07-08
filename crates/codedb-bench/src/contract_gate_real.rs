//! Real-repo IMPACT contract gate: extends the seeded gate to run on real git
//! commits via half-apply isolation (Option A).
//!
//! This module is built incrementally (Tasks 1–6 in the implementation plan).
//! Tasks 1–2 are implemented; Tasks 3–6 stubs will follow in subsequent commits.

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
// Tasks 3+ will call this; allow dead_code until then.
#[allow(dead_code)]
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
// Tasks 3+ will call this via proposed_change_for_commit; allow dead_code until then.
#[allow(dead_code)]
fn git_str(repo: &Path, args: &[&str]) -> Result<String, BenchError> {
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
// Tasks 3+ will call this; allow dead_code until then.
#[allow(dead_code)]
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
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use std::process::Command;

    use codedb_context::contracts::{
        contract_frontier, ChangeKind, ContractStatus, FrontierDir, MAX_CONTRACT_DEPTH,
    };
    use codedb_memory::change_fact::SymbolChangeKind;
    use codedb_resolve::Confidence;

    use super::*;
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
}
