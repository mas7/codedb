//! Build an in-memory CodeDB snapshot rooted at a specific parent commit.
//!
//! [`build_parent_snapshot`] runs the full extract→resolve→index pipeline
//! against `parent_sha` in the caller-supplied git repository and returns an
//! all-in-one [`ParentSnapshot`] that is reused by multiple benchmark arms
//! (Task 2 ground-truth extraction, Task 4 codedb context arm, …).
//!
//! **As-of guard:** only `parent_sha` content is read into the indexes.  The
//! child commit's changes are *never* indexed here; they appear only in the
//! diff used by [`crate::ground_truth`] for line mapping.

use std::path::Path;

use codedb_extract::{extract_commit, ExtractError};
use codedb_query::Indexes;
use codedb_resolve::{resolve_snapshot, ResolveError, ResolveOpts};
use codedb_store::{Hash, ObjectStore, StoreError};
use tempfile::TempDir;

use crate::replay::BenchError;

// ---------------------------------------------------------------------------
// Error conversion
// ---------------------------------------------------------------------------

impl From<ExtractError> for BenchError {
    fn from(e: ExtractError) -> Self {
        BenchError::Io(std::io::Error::other(e.to_string()))
    }
}

impl From<ResolveError> for BenchError {
    fn from(e: ResolveError) -> Self {
        BenchError::Io(std::io::Error::other(e.to_string()))
    }
}

impl From<StoreError> for BenchError {
    fn from(e: StoreError) -> Self {
        BenchError::Io(std::io::Error::other(e.to_string()))
    }
}

// ---------------------------------------------------------------------------
// ParentSnapshot
// ---------------------------------------------------------------------------

/// An in-memory snapshot of a repository at a specific parent commit.
///
/// Contains the temporary store directory (kept alive via [`TempDir`]),
/// the open [`ObjectStore`], the manifest root [`Hash`], and the fully-built
/// [`Indexes`] over that snapshot.
pub struct ParentSnapshot {
    /// The temporary directory that holds the on-disk store.
    ///
    /// Must remain alive for the lifetime of `os` and `ix`; dropped when
    /// `ParentSnapshot` is dropped, which cleans up the store directory.
    pub _tmp: TempDir,
    /// The open object store backed by `_tmp`.
    pub os: ObjectStore,
    /// The Phase-03 manifest root (after resolve).
    pub root: Hash,
    /// All in-memory indexes built from `root`.
    pub ix: Indexes,
}

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Build a [`ParentSnapshot`] by extracting and resolving `parent_sha` in `repo`.
///
/// The pipeline mirrors the standard two-phase flow used throughout the test
/// suite:
///
/// 1. Create a temporary store directory (auto-deleted on drop).
/// 2. `extract_commit(repo, parent_sha, &store)` — reads file content directly
///    from the git object database at `parent_sha`; no worktree checkout needed.
/// 3. `resolve_snapshot(&store, ResolveOpts { strict: false, test_depth: 2 })`
///    — derives all edges and publishes a Phase-03 snapshot.
/// 4. `Indexes::build(&os, root)` — builds all in-memory indexes.
///
/// The `repo` argument must be a git repository that contains `parent_sha` in
/// its object store (i.e. the commit is reachable from some ref or loose).
///
/// # Errors
///
/// Returns [`BenchError`] for any I/O, git subprocess, or decode failure.
pub fn build_parent_snapshot(repo: &Path, parent_sha: &str) -> Result<ParentSnapshot, BenchError> {
    // 1. Scratch store directory — lives inside a TempDir.
    let tmp = TempDir::new().map_err(BenchError::Io)?;
    let store = tmp.path().join("store");

    // 2. Extract the parent commit.
    //    extract_commit reads each *.rs file via `git show <parent_sha>:<path>`;
    //    no worktree checkout is required.
    extract_commit(repo, parent_sha, &store)?;

    // 3. Resolve: derive edges, publish Phase-03 snapshot.
    let (_root_after_resolve, _stats) = resolve_snapshot(
        &store,
        ResolveOpts {
            strict: false,
            test_depth: 2,
        },
    )?;

    // 4. Read the current root (Phase-03 manifest) and open the store.
    let os = ObjectStore::open(&store)?;
    let root = codedb_store::read_current(&store)?;

    // 5. Build in-memory indexes.
    let ix = Indexes::build(&os, root)?;

    Ok(ParentSnapshot {
        _tmp: tmp,
        os,
        root,
        ix,
    })
}
