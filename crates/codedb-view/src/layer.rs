//! Overlay layer types: `OverlaySource` trait + concrete `DurableSnapshot`,
//! `WorktreeOverlay`, and `EditorOverlay`.

use std::collections::BTreeMap;

use codedb_store::Hash;

use crate::version::{FileState, FileVersion, LayerKind, RepoPath, TOMBSTONE_HASH};

/// A snapshot identity: the BLAKE3 hash of a committed manifest.
pub type SnapshotId = Hash;

/// Trait implemented by each overlay tier.
///
/// Callers use `put`/`get`/`paths` to ingest and inspect file versions.
pub trait OverlaySource {
    /// The priority tier this source belongs to.
    fn kind(&self) -> LayerKind;

    /// Ingest a file update.
    ///
    /// - `Some(bytes)` → stores a `Present` version with `content_hash = blake3(bytes)`.
    /// - `None` → stores a `Tombstone` version with [`TOMBSTONE_HASH`].
    ///
    /// The `layer_seq` for the path is incremented on every call.
    fn put(&mut self, path: RepoPath, bytes: Option<&[u8]>);

    /// Return the most-recent [`FileVersion`] for `path`, if any.
    fn get(&self, path: &RepoPath) -> Option<&FileVersion>;

    /// All paths that have been recorded in this layer (any state).
    fn paths(&self) -> Vec<&RepoPath>;
}

// --------------------------------------------------------------------------
// Internal helpers
// --------------------------------------------------------------------------

/// Compute the next seq for a path, inserting 0 on first use.
fn next_seq(seqs: &mut BTreeMap<RepoPath, u64>, path: &RepoPath) -> u64 {
    let entry = seqs.entry(path.clone()).or_insert(0);
    let seq = *entry;
    *entry += 1;
    seq
}

fn make_version(path: RepoPath, bytes: Option<&[u8]>, layer: LayerKind, seq: u64) -> FileVersion {
    match bytes {
        Some(b) => FileVersion {
            path,
            content_hash: Hash::of(b),
            layer,
            layer_seq: seq,
            state: FileState::Present,
        },
        None => FileVersion {
            path,
            content_hash: *TOMBSTONE_HASH,
            layer,
            layer_seq: seq,
            state: FileState::Tombstone,
        },
    }
}

// --------------------------------------------------------------------------
// DurableSnapshot
// --------------------------------------------------------------------------

/// An immutable overlay seeded from a committed snapshot.
///
/// Created with [`DurableSnapshot::from_files`], which seeds `Present` versions
/// at `layer_seq = 0` for each provided `(RepoPath, Hash)` pair.
pub struct DurableSnapshot {
    /// The snapshot this was seeded from.
    base: SnapshotId,
    /// The file map.
    map: BTreeMap<RepoPath, FileVersion>,
}

impl DurableSnapshot {
    /// Seed a `DurableSnapshot` from an iterator of `(path, content_hash)` pairs.
    ///
    /// Every entry is recorded as `Present` with `layer_seq = 0`.
    pub fn from_files(base: SnapshotId, files: impl IntoIterator<Item = (RepoPath, Hash)>) -> Self {
        let mut map = BTreeMap::new();
        for (path, hash) in files {
            let v = FileVersion {
                path: path.clone(),
                content_hash: hash,
                layer: LayerKind::Durable,
                layer_seq: 0,
                state: FileState::Present,
            };
            map.insert(path, v);
        }
        Self { base, map }
    }

    /// The snapshot identity this layer was seeded from.
    #[must_use]
    pub fn base(&self) -> SnapshotId {
        self.base
    }
}

impl OverlaySource for DurableSnapshot {
    fn kind(&self) -> LayerKind {
        LayerKind::Durable
    }

    fn put(&mut self, path: RepoPath, bytes: Option<&[u8]>) {
        // DurableSnapshot doesn't track per-path seqs; seq always 0 for seed,
        // subsequent puts use a simple counter via a local field. We track
        // seqs lazily here so put() works correctly on durable layers too.
        let seq = self.map.get(&path).map(|v| v.layer_seq + 1).unwrap_or(0);
        let v = make_version(path.clone(), bytes, LayerKind::Durable, seq);
        self.map.insert(path, v);
    }

    fn get(&self, path: &RepoPath) -> Option<&FileVersion> {
        self.map.get(path)
    }

    fn paths(&self) -> Vec<&RepoPath> {
        self.map.keys().collect()
    }
}

// --------------------------------------------------------------------------
// WorktreeOverlay
// --------------------------------------------------------------------------

/// A mutable overlay representing on-disk worktree changes (uncommitted).
#[derive(Default)]
pub struct WorktreeOverlay {
    /// File version map.
    map: BTreeMap<RepoPath, FileVersion>,
    /// Per-path monotonic counters.
    seqs: BTreeMap<RepoPath, u64>,
}

impl OverlaySource for WorktreeOverlay {
    fn kind(&self) -> LayerKind {
        LayerKind::Worktree
    }

    fn put(&mut self, path: RepoPath, bytes: Option<&[u8]>) {
        let seq = next_seq(&mut self.seqs, &path);
        let v = make_version(path.clone(), bytes, LayerKind::Worktree, seq);
        self.map.insert(path, v);
    }

    fn get(&self, path: &RepoPath) -> Option<&FileVersion> {
        self.map.get(path)
    }

    fn paths(&self) -> Vec<&RepoPath> {
        self.map.keys().collect()
    }
}

// --------------------------------------------------------------------------
// EditorOverlay
// --------------------------------------------------------------------------

/// A mutable overlay representing in-memory editor buffer state (highest priority).
#[derive(Default)]
pub struct EditorOverlay {
    /// File version map.
    map: BTreeMap<RepoPath, FileVersion>,
    /// Per-path monotonic counters.
    seqs: BTreeMap<RepoPath, u64>,
}

impl OverlaySource for EditorOverlay {
    fn kind(&self) -> LayerKind {
        LayerKind::Editor
    }

    fn put(&mut self, path: RepoPath, bytes: Option<&[u8]>) {
        let seq = next_seq(&mut self.seqs, &path);
        let v = make_version(path.clone(), bytes, LayerKind::Editor, seq);
        self.map.insert(path, v);
    }

    fn get(&self, path: &RepoPath) -> Option<&FileVersion> {
        self.map.get(path)
    }

    fn paths(&self) -> Vec<&RepoPath> {
        self.map.keys().collect()
    }
}

// --------------------------------------------------------------------------
// Tests
// --------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::version::TOMBSTONE_HASH;

    // Helper: a fresh worktree overlay
    fn wt() -> WorktreeOverlay {
        WorktreeOverlay::default()
    }

    // Helper: a fresh editor overlay
    fn ed() -> EditorOverlay {
        EditorOverlay::default()
    }

    fn path(s: &str) -> RepoPath {
        RepoPath::new(s)
    }

    // --- put(Some) then get → Present + correct hash ---

    #[test]
    fn worktree_put_present_hash_matches() {
        let mut ov = wt();
        let bytes = b"hello overlay";
        ov.put(path("src/foo.rs"), Some(bytes));
        let v = ov.get(&path("src/foo.rs")).expect("must be present");
        assert_eq!(v.state, FileState::Present);
        assert_eq!(v.content_hash, Hash::of(bytes));
    }

    #[test]
    fn editor_put_present_hash_matches() {
        let mut ov = ed();
        let bytes = b"fn main() {}";
        ov.put(path("src/main.rs"), Some(bytes));
        let v = ov.get(&path("src/main.rs")).expect("must be present");
        assert_eq!(v.state, FileState::Present);
        assert_eq!(v.content_hash, Hash::of(bytes));
    }

    #[test]
    fn identical_bytes_produce_identical_hash() {
        let mut ov = wt();
        ov.put(path("a.rs"), Some(b"same content"));
        let h1 = ov.get(&path("a.rs")).unwrap().content_hash;

        let mut ov2 = wt();
        ov2.put(path("a.rs"), Some(b"same content"));
        let h2 = ov2.get(&path("a.rs")).unwrap().content_hash;

        assert_eq!(h1, h2);
    }

    // --- put(None) → Tombstone + TOMBSTONE_HASH ---

    #[test]
    fn worktree_put_none_gives_tombstone() {
        let mut ov = wt();
        ov.put(path("gone.rs"), None);
        let v = ov.get(&path("gone.rs")).expect("tombstone recorded");
        assert_eq!(v.state, FileState::Tombstone);
        assert_eq!(v.content_hash, *TOMBSTONE_HASH);
    }

    #[test]
    fn editor_put_none_gives_tombstone() {
        let mut ov = ed();
        ov.put(path("deleted.rs"), None);
        let v = ov.get(&path("deleted.rs")).expect("tombstone recorded");
        assert_eq!(v.state, FileState::Tombstone);
        assert_eq!(v.content_hash, *TOMBSTONE_HASH);
    }

    // --- tombstone then present flips back; seq strictly increases ---

    #[test]
    fn tombstone_then_present_flips_and_seq_increases() {
        let mut ov = wt();
        let p = path("src/lib.rs");

        ov.put(p.clone(), None);
        let seq0 = ov.get(&p).expect("first put").layer_seq;
        assert_eq!(seq0, 0);

        ov.put(p.clone(), Some(b"new content"));
        let v1 = ov.get(&p).expect("second put");
        assert_eq!(v1.state, FileState::Present);
        assert!(
            v1.layer_seq > seq0,
            "seq must strictly increase: {} > {}",
            v1.layer_seq,
            seq0
        );
    }

    #[test]
    fn seq_monotonically_increases_across_multiple_puts() {
        let mut ov = ed();
        let p = path("file.rs");
        let mut last_seq: Option<u64> = None;
        for i in 0..5u64 {
            ov.put(p.clone(), Some(format!("content {i}").as_bytes()));
            let seq = ov.get(&p).unwrap().layer_seq;
            if let Some(prev) = last_seq {
                assert!(seq > prev, "seq {seq} must be > prev {prev}");
            }
            last_seq = Some(seq);
        }
    }

    // --- DurableSnapshot::from_files ---

    #[test]
    fn durable_from_files_seeds_present_versions() {
        let base = Hash::of(b"base manifest");
        let files = vec![
            (path("a.rs"), Hash::of(b"content a")),
            (path("b.rs"), Hash::of(b"content b")),
        ];
        let snap = DurableSnapshot::from_files(base, files);

        let va = snap.get(&path("a.rs")).expect("a.rs present");
        assert_eq!(va.state, FileState::Present);
        assert_eq!(va.layer, LayerKind::Durable);
        assert_eq!(va.layer_seq, 0);
        assert_eq!(va.content_hash, Hash::of(b"content a"));

        let vb = snap.get(&path("b.rs")).expect("b.rs present");
        assert_eq!(vb.state, FileState::Present);
        assert_eq!(vb.content_hash, Hash::of(b"content b"));
    }

    #[test]
    fn durable_paths_lists_all_seeded() {
        let base = Hash::of(b"snap");
        let files = vec![
            (path("x.rs"), Hash::of(b"x")),
            (path("y.rs"), Hash::of(b"y")),
        ];
        let snap = DurableSnapshot::from_files(base, files);
        let mut paths: Vec<&str> = snap.paths().iter().map(|p| p.as_str()).collect();
        paths.sort_unstable();
        assert_eq!(paths, ["x.rs", "y.rs"]);
    }

    #[test]
    fn durable_base_returns_snapshot_id() {
        let base = Hash::of(b"the manifest");
        let snap = DurableSnapshot::from_files(base, vec![]);
        assert_eq!(snap.base(), base);
    }

    // --- LayerKind ordering ---

    #[test]
    fn layer_kind_ordering_editor_gt_worktree_gt_durable() {
        assert!(LayerKind::Editor > LayerKind::Worktree);
        assert!(LayerKind::Worktree > LayerKind::Durable);
        assert!(LayerKind::Editor > LayerKind::Durable);
    }

    // --- kind() reports correct tier ---

    #[test]
    fn kind_reports_correct_tier() {
        assert_eq!(wt().kind(), LayerKind::Worktree);
        assert_eq!(ed().kind(), LayerKind::Editor);
        let snap = DurableSnapshot::from_files(Hash::of(b"s"), vec![]);
        assert_eq!(snap.kind(), LayerKind::Durable);
    }

    // --- get on missing path returns None ---

    #[test]
    fn get_missing_path_returns_none() {
        let ov = wt();
        assert!(ov.get(&path("nonexistent.rs")).is_none());
    }

    // --- paths() is empty for fresh overlays ---

    #[test]
    fn paths_empty_for_fresh_overlay() {
        assert!(wt().paths().is_empty());
        assert!(ed().paths().is_empty());
    }
}
