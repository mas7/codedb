//! High-level resolve-and-publish operation for Phase 03.
//!
//! [`resolve_snapshot`] loads the current Phase-02 snapshot, derives all edge
//! kinds, optionally filters by confidence, and publishes a **self-contained**
//! new snapshot that chains the Phase-02 parent and carries all of its fact
//! segments forward.

use std::path::Path;

use codedb_store::{
    begin_commit, publish, put_segment_bytes, read_current, segment, Hash, Manifest, ObjectStore,
    StoreError,
};

use crate::diagnostics::ResolveStats;
use crate::{
    build_scopes, derive_implements_trait, derive_tests_covers, load_snapshot, resolve_edges,
    Confidence,
};

/// Options controlling the resolve-and-publish pass.
#[derive(Debug, Clone)]
pub struct ResolveOpts {
    /// When `true`, edges with confidence below [`Confidence::Probable`] are
    /// discarded before the snapshot is published.
    pub strict: bool,
    /// How many hops to follow when deriving [`TestsCovers`] edges.
    ///
    /// Default: `2`.
    ///
    /// [`TestsCovers`]: crate::EdgeKind::TestsCovers
    pub test_depth: usize,
}

impl Default for ResolveOpts {
    fn default() -> Self {
        Self {
            strict: false,
            test_depth: 2,
        }
    }
}

/// Errors returned by [`resolve_snapshot`].
#[derive(Debug, thiserror::Error)]
pub enum ResolveError {
    /// An underlying storage error.
    #[error("store error: {0}")]
    Store(#[from] StoreError),
    /// An edge could not be serialised to a [`RawFact`].
    ///
    /// [`RawFact`]: codedb_store::RawFact
    #[error("edge serialisation error: {0}")]
    EdgeEncode(StoreError),
}

/// Load the current Phase-02 snapshot, derive all edges, and publish a
/// self-contained Phase-03 snapshot that:
///
/// 1. Chains the Phase-02 manifest as its parent.
/// 2. Carries forward every Phase-02 fact segment (so the new snapshot is
///    fully self-contained — no dangling references to the Phase-02 root).
/// 3. Appends a new segment containing the resolved edges.
///
/// When `opts.strict` is `true`, edges with [`Confidence`] below
/// [`Confidence::Probable`] are excluded from the published segment.
///
/// # Errors
///
/// Returns [`ResolveError::Store`] for any I/O or decode error, and
/// [`ResolveError::EdgeEncode`] if an edge cannot be serialised.
pub fn resolve_snapshot(
    store: &Path,
    opts: ResolveOpts,
) -> Result<(Hash, ResolveStats), ResolveError> {
    // 1. Open the object store and read the current (Phase-02) root.
    let os = ObjectStore::open(store)?;
    let parent_root = read_current(store)?;

    // 2. Load Phase-02 facts and build scope + edge models.
    let loaded = load_snapshot(&os, parent_root)?;
    let scopes = build_scopes(&loaded);

    // 3. Derive all edge kinds.
    let mut edges = resolve_edges(&loaded, &scopes);
    edges.extend(derive_implements_trait(&loaded, &scopes));
    let base = edges.clone();
    edges.extend(derive_tests_covers(&loaded, &base, opts.test_depth));

    // 4. Strict mode: discard edges with confidence below Probable.
    if opts.strict {
        edges.retain(|e| e.confidence >= Confidence::Probable);
    }

    // 5. Compute stats BEFORE encoding (over the final edge set).
    let total = edges.len();
    let stats = ResolveStats::from_edges(edges.iter().map(|e| (&e.kind, &e.confidence)), total);

    // 6. Publish a self-contained snapshot.
    //    a. Read the parent manifest.
    let parent_bytes = os.get(parent_root)?;
    let parent_manifest = Manifest::decode(&parent_bytes)?;

    //    b. Clone source metadata; stamp resolver version.
    let mut source = parent_manifest.source.clone();
    source.resolver_version = concat!("rust-syntactic@", env!("CARGO_PKG_VERSION")).to_owned();

    //    c. Begin a commit.
    let mut c = begin_commit(source, 1u16);

    //    d. Carry forward every Phase-02 segment (content-addressed no-op writes).
    for seg in &parent_manifest.fact_segments {
        let seg_hash = Hash::from_hex(&seg.hash)?;
        let seg_bytes = os.get(seg_hash)?;
        put_segment_bytes(&mut c, &os, &seg_bytes, seg.record_count)?;
    }

    //    e. Encode and add the edge segment (skip if no edges).
    if !edges.is_empty() {
        let raws: Vec<codedb_store::RawFact> = edges
            .iter()
            .map(|e| e.to_raw())
            .collect::<Result<_, _>>()
            .map_err(ResolveError::EdgeEncode)?;
        let seg_bytes = segment::encode_segment(1, &raws);
        put_segment_bytes(&mut c, &os, &seg_bytes, raws.len() as u32)?;
    }

    //    f. Publish (automatically chains current root as parent).
    let root = publish(c, &os, store)?;

    Ok((root, stats))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(repo: &std::path::Path, args: &[&str]) {
        assert!(Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .expect("git")
            .success());
    }

    #[test]
    fn default_test_depth_is_2() {
        let opts = ResolveOpts::default();
        assert_eq!(opts.test_depth, 2);
        assert!(!opts.strict);
    }

    #[test]
    fn resolve_snapshot_smoke() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), b"pub fn hi() -> u8 { 42 }\n").unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@e.com"]);
        git(&repo, &["config", "user.name", "T"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "i"]);
        let store = tmp.path().join("store");
        let (parent_root, _) = codedb_extract::extract_commit(&repo, "HEAD", &store).unwrap();
        let (new_root, stats) = resolve_snapshot(&store, ResolveOpts::default()).unwrap();
        assert_ne!(new_root, parent_root);
        assert!(stats.total > 0, "must produce at least one edge");
    }
}
