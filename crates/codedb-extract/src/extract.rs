//! Drive a whole-repo extraction at one git commit and publish a snapshot.
//!
//! Enumerates every tracked `*.rs` file at the given commit, reads each file's
//! bytes from the git object store (not the worktree), walks it with
//! [`crate::walk::walk_file`], groups the resulting facts by [`FactKind`] into
//! one immutable segment per kind, and publishes a new snapshot via the storage
//! core. Deterministic for a given commit (sorted file order + deterministic
//! walk + deterministic codec).

use std::path::Path;
use std::process::Command;

use codedb_store::{
    begin_commit, publish, put_segment_bytes, segment, Hash, ObjectStore, RawFact, SourceMeta,
    StoreError,
};

use crate::walk::walk_file;

/// Extractor identity recorded in the snapshot's `SourceMeta` (pin for repro).
const EXTRACTOR_VERSION: &str = concat!("rust-tree-sitter@", env!("CARGO_PKG_VERSION"));
/// Fact schema version stamped into segments.
const FACT_SCHEMA_VERSION: u16 = 1;

/// Errors from a repo extraction.
#[derive(Debug, thiserror::Error)]
pub enum ExtractError {
    /// A storage operation failed.
    #[error("store: {0}")]
    Store(#[from] StoreError),
    /// A `git` invocation failed.
    #[error("git {cmd} failed: {msg}")]
    Git {
        /// The git command that failed.
        cmd: String,
        /// The failure detail (stderr or spawn error).
        msg: String,
    },
}

/// Per-kind fact counts produced by an extraction (for CLI reporting).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct ExtractStats {
    /// Number of `File` facts.
    pub files: usize,
    /// Number of `Symbol` facts.
    pub symbols: usize,
    /// Number of `Range` facts.
    pub ranges: usize,
    /// Number of `Import` facts.
    pub imports: usize,
    /// Number of `RefOccurrence` facts.
    pub refs: usize,
}

/// Extract every tracked `*.rs` file at `commit` in `repo` into the store at
/// `store`, publishing a new snapshot.
///
/// Returns the new manifest root and per-kind fact counts.
///
/// # Errors
/// Returns [`ExtractError`] if a `git` command fails or a storage operation fails.
pub fn extract_commit(
    repo: &Path,
    commit: &str,
    store: &Path,
) -> Result<(Hash, ExtractStats), ExtractError> {
    let os = ObjectStore::open(store)?;

    // Enumerate tracked *.rs paths at the commit, in a stable order.
    let mut paths = git_ls_rs(repo, commit)?;
    paths.sort();

    let mut file_raws: Vec<RawFact> = Vec::new();
    let mut symbol_raws: Vec<RawFact> = Vec::new();
    let mut range_raws: Vec<RawFact> = Vec::new();
    let mut import_raws: Vec<RawFact> = Vec::new();
    let mut ref_raws: Vec<RawFact> = Vec::new();

    for path in &paths {
        let bytes = git_show(repo, commit, path)?;
        // Persist the raw file blob (content-addressed; the object hash equals
        // `FileFact.blob = Hash::of(bytes)`, so this is idempotent and dedupes
        // identical files). This is what lets the query side grep file CONTENT —
        // comments, string literals, test names — not just symbol names, which
        // the seeder needs to reach files whose relevance is not in a symbol name.
        // NOTE: the blob is referenced by `FileFact.blob` but not by the manifest
        // root, so a future `gc` that only walks the manifest would reclaim it;
        // re-extract restores it. (GC blob-reachability is a follow-up.)
        os.put(&bytes)?;
        let fx = walk_file(path, &bytes);
        file_raws.push(fx.file.to_raw()?);
        for s in &fx.symbols {
            symbol_raws.push(s.to_raw()?);
        }
        for r in &fx.ranges {
            range_raws.push(r.to_raw()?);
        }
        for i in &fx.imports {
            import_raws.push(i.to_raw()?);
        }
        for rf in &fx.refs {
            ref_raws.push(rf.to_raw()?);
        }
    }

    let stats = ExtractStats {
        files: file_raws.len(),
        symbols: symbol_raws.len(),
        ranges: range_raws.len(),
        imports: import_raws.len(),
        refs: ref_raws.len(),
    };

    let source = SourceMeta {
        repo_path: repo.display().to_string(),
        git_commit: git_rev_parse(repo, commit)?,
        git_dirty: git_is_dirty(repo)?,
        extractor_version: EXTRACTOR_VERSION.to_owned(),
        resolver_version: "none".to_owned(),
    };

    let mut commit_handle = begin_commit(source, FACT_SCHEMA_VERSION);
    for raws in [file_raws, symbol_raws, range_raws, import_raws, ref_raws] {
        if !raws.is_empty() {
            let count = u32::try_from(raws.len()).unwrap_or(u32::MAX);
            let seg = segment::encode_segment(FACT_SCHEMA_VERSION, &raws);
            put_segment_bytes(&mut commit_handle, &os, &seg, count)?;
        }
    }
    let root = publish(commit_handle, &os, store)?;
    Ok((root, stats))
}

/// Run `git -C <repo> <args...>`, returning stdout bytes or an [`ExtractError`].
fn run_git(repo: &Path, args: &[&str]) -> Result<Vec<u8>, ExtractError> {
    let cmd_desc = format!("git {}", args.join(" "));
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .map_err(|e| ExtractError::Git {
            cmd: cmd_desc.clone(),
            msg: e.to_string(),
        })?;
    if output.status.success() {
        Ok(output.stdout)
    } else {
        Err(ExtractError::Git {
            cmd: cmd_desc,
            msg: String::from_utf8_lossy(&output.stderr).into_owned(),
        })
    }
}

/// List tracked `*.rs` paths at `commit`.
fn git_ls_rs(repo: &Path, commit: &str) -> Result<Vec<String>, ExtractError> {
    let out = run_git(repo, &["ls-tree", "-r", "--name-only", commit])?;
    let text = String::from_utf8_lossy(&out);
    Ok(text
        .lines()
        .filter(|l| l.ends_with(".rs"))
        .map(str::to_owned)
        .collect())
}

/// Read a file's bytes from the commit's tree (not the worktree).
fn git_show(repo: &Path, commit: &str, path: &str) -> Result<Vec<u8>, ExtractError> {
    run_git(repo, &["show", &format!("{commit}:{path}")])
}

/// Resolve `commit` to its full 40-hex SHA.
fn git_rev_parse(repo: &Path, commit: &str) -> Result<String, ExtractError> {
    let out = run_git(repo, &["rev-parse", commit])?;
    Ok(String::from_utf8_lossy(&out).trim().to_owned())
}

/// Whether the worktree has uncommitted changes (honesty stamp).
fn git_is_dirty(repo: &Path) -> Result<bool, ExtractError> {
    let out = run_git(repo, &["status", "--porcelain"])?;
    Ok(!out.is_empty())
}
