//! P3 belief freshness lifecycle: fail-closed per-anchor freshness over the v2
//! lattice, tier-aware serve decisions, and promote/demote/kill transitions.

use codedb_query::index::Indexes;
use codedb_store::Hash;
use codedb_view::effective::{resolve, EffectiveView};
use codedb_view::layer::{DurableSnapshot, EditorOverlay, WorktreeOverlay};
use codedb_view::version::RepoPath;

/// Build a durable-only [`EffectiveView`] from a structural snapshot's file set,
/// keying each file's content hash to its `FileFact::blob`.
///
/// The serve path only carries a [`Indexes`]; freshness classification (Task 5)
/// needs a live [`EffectiveView`]. This adapter presents every file the snapshot
/// knows as `Present` with `content_hash == FileFact::blob`, with no worktree or
/// editor overlays.
#[must_use]
pub fn view_from_indexes(ix: &Indexes) -> EffectiveView {
    let files: Vec<(RepoPath, Hash)> = ix
        .files
        .values()
        .map(|ff| (RepoPath::new(ff.path.clone()), ff.blob))
        .collect();
    let durable = DurableSnapshot::from_files(ix.root, files);
    resolve(
        &durable,
        &WorktreeOverlay::default(),
        &EditorOverlay::default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_extract::extract_commit;
    use codedb_query::index::Indexes;
    use codedb_resolve::{resolve_snapshot, ResolveOpts};
    use codedb_store::{read_current, ObjectStore};
    use codedb_view::version::{FileState, RepoPath};

    /// Extract+resolve a 1-file repo and return its Indexes.
    fn tiny_indexes() -> (tempfile::TempDir, Indexes) {
        let tmp = tempfile::tempdir().expect("tmp");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/lib.rs"), b"pub fn a() {}\n").expect("write");
        for args in [
            &["init", "-q"][..],
            &["config", "user.email", "t@e.com"],
            &["config", "user.name", "t"],
            &["add", "-A"],
            &["commit", "-q", "-m", "i"],
        ] {
            assert!(std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .expect("git")
                .success());
        }
        let store = tmp.path().join("store");
        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(
            &store,
            ResolveOpts {
                strict: false,
                test_depth: 2,
            },
        )
        .expect("resolve");
        let os = ObjectStore::open(&store).expect("open");
        let root = read_current(&store).expect("root");
        let ix = Indexes::build(&os, root).expect("ix");
        (tmp, ix)
    }

    #[test]
    fn view_from_indexes_presents_each_file_with_blob_hash() {
        let (_tmp, ix) = tiny_indexes();
        let view = view_from_indexes(&ix);
        for ff in ix.files.values() {
            let p = RepoPath::new(ff.path.clone());
            let fv = view.resolved.get(&p).expect("file present in view");
            assert_eq!(
                fv.content_hash, ff.blob,
                "view content_hash must equal FileFact.blob"
            );
            assert_eq!(fv.state, FileState::Present);
        }
    }
}
