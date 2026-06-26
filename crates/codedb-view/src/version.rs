//! Core versioning types: `RepoPath`, `LayerKind`, `FileState`, and `FileVersion`.

use codedb_store::Hash;

/// A repo-relative file path, fully canonicalized to match Git's path model.
///
/// # Normalization rules (applied by [`RepoPath::new`])
///
/// 1. Backslashes (`\\`) are converted to forward slashes.
/// 2. Segments are split on `/`; empty segments (from `//`, leading `/`,
///    trailing `/`) and `.` segments are dropped.
/// 3. `..` segments are resolved lexically: each one pops the preceding real
///    segment.  A `..` with nothing to pop is silently dropped (paths can
///    never escape the repo root).
/// 4. Segments are re-joined with `/`.  The result has no leading slash, no
///    trailing slash, no `.`/`..`, and no consecutive slashes.
///
/// Case is **preserved** — Git's path model is case-sensitive.  Collisions on
/// case-insensitive file systems are a documented non-goal.
///
/// Ordering is lexicographic on the normalized string.
#[derive(
    Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub struct RepoPath(String);

impl RepoPath {
    /// Construct a `RepoPath`, applying full canonicalization (see type docs).
    pub fn new(s: impl Into<String>) -> Self {
        let s: String = s.into().replace('\\', "/");
        let mut segments: Vec<&str> = Vec::new();
        for seg in s.split('/') {
            match seg {
                // Drop empty segments (from `//`, leading `/`, trailing `/`) and `.`
                "" | "." => {}
                // `..` pops the last real segment; if nothing to pop, drop silently
                ".." => {
                    segments.pop();
                }
                other => segments.push(other),
            }
        }
        Self(segments.join("/"))
    }

    /// The normalized path string.
    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Construct a `RepoPath` from a raw string **without** normalization.
    ///
    /// This is intentionally `pub(crate)` and test-only: it exists so that
    /// stamp collision tests can construct paths that contain control bytes
    /// (e.g. `0x00`, `0x1E`) without going through `new`'s canonicalizer.
    #[cfg(test)]
    pub(crate) fn raw(s: impl Into<String>) -> Self {
        Self(s.into())
    }
}

impl std::fmt::Display for RepoPath {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// Priority tier for overlay layers. Higher numeric value = higher priority.
///
/// `Ord` follows the `repr(u8)` order so `Editor > Worktree > Durable`.
#[repr(u8)]
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, serde::Serialize, serde::Deserialize,
)]
pub enum LayerKind {
    /// Committed, immutable snapshot content.
    Durable = 0,
    /// On-disk worktree modifications (uncommitted).
    Worktree = 1,
    /// In-memory editor buffer (highest priority).
    Editor = 2,
}

/// Whether a file is present or has been deleted (tombstoned) in a layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FileState {
    /// The file exists in this layer with valid content.
    Present,
    /// The file was deleted in this layer; content hash is [`TOMBSTONE_HASH`].
    Tombstone,
}

/// A versioned record of a file's content within a specific overlay layer.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct FileVersion {
    /// Repo-relative path of the file.
    pub path: RepoPath,
    /// BLAKE3 hash of the file's content, or [`TOMBSTONE_HASH`] for deletions.
    pub content_hash: Hash,
    /// Which layer tier this version belongs to.
    pub layer: LayerKind,
    /// Monotonically increasing sequence number for this path within its layer.
    /// Each `put` on a given path increments this counter.
    pub layer_seq: u64,
    /// Whether the file is present or tombstoned.
    pub state: FileState,
}

/// All-zero 256-bit hash used as the sentinel content hash for tombstone records.
///
/// This is not a valid BLAKE3 hash of any real content (BLAKE3 never produces
/// all-zero output for any input), making it a safe sentinel.
///
/// Constructed via [`Hash::from_hex`] with 64 `'0'` characters.
pub static TOMBSTONE_HASH: std::sync::LazyLock<Hash> = std::sync::LazyLock::new(|| {
    // 64 hex zeros → [0u8; 32].  `from_hex` only fails on bad nibbles; this is safe.
    #[allow(clippy::unwrap_used)]
    Hash::from_hex(&"0".repeat(64)).unwrap()
});

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    // -----------------------------------------------------------------------
    // Existing tests (preserved; names unchanged)
    // -----------------------------------------------------------------------

    #[test]
    fn repo_path_normalizes_backslashes() {
        let p = RepoPath::new("src\\foo\\bar.rs");
        assert_eq!(p.as_str(), "src/foo/bar.rs");
    }

    #[test]
    fn repo_path_strips_leading_dot_slash() {
        let p = RepoPath::new("./src/main.rs");
        assert_eq!(p.as_str(), "src/main.rs");
    }

    #[test]
    fn repo_path_no_change_when_already_clean() {
        let p = RepoPath::new("src/main.rs");
        assert_eq!(p.as_str(), "src/main.rs");
    }

    #[test]
    fn repo_path_ord_is_lexicographic() {
        let a = RepoPath::new("a/b.rs");
        let b = RepoPath::new("b/a.rs");
        assert!(a < b);
    }

    #[test]
    fn layer_kind_ordering() {
        assert!(LayerKind::Editor > LayerKind::Worktree);
        assert!(LayerKind::Worktree > LayerKind::Durable);
        assert!(LayerKind::Editor > LayerKind::Durable);
    }

    #[test]
    fn tombstone_hash_is_all_zeros() {
        assert_eq!(*TOMBSTONE_HASH.as_bytes(), [0u8; 32]);
    }

    // -----------------------------------------------------------------------
    // I2: full canonicalization — table-driven cases
    // -----------------------------------------------------------------------

    #[test]
    fn repo_path_table_cases() {
        let cases: &[(&str, &str)] = &[
            ("././a.rs", "a.rs"),
            (".//a.rs", "a.rs"),
            ("src//main.rs", "src/main.rs"),
            ("src/main.rs/", "src/main.rs"),
            ("src/../src/main.rs", "src/main.rs"),
            ("/abs.rs", "abs.rs"),
            ("a\\b.rs", "a/b.rs"),
            // extras for completeness
            ("./src/main.rs", "src/main.rs"),
            ("src/./main.rs", "src/main.rs"),
            ("../../escape.rs", "escape.rs"),
            ("a/b/../c.rs", "a/c.rs"),
        ];
        for (input, expected) in cases {
            assert_eq!(
                RepoPath::new(*input).as_str(),
                *expected,
                "RepoPath::new({input:?}) should equal {expected:?}"
            );
        }
    }

    // -----------------------------------------------------------------------
    // I2: idempotence proptest — new(new(x)) == new(x) for any string
    // -----------------------------------------------------------------------

    proptest! {
        #[test]
        fn repo_path_new_is_idempotent(s in "[ -~]{0,64}") {
            // `[ -~]` is printable ASCII 0x20–0x7E; includes `.`, `/`, `\`, etc.
            let once = RepoPath::new(&s);
            let twice = RepoPath::new(once.as_str());
            prop_assert_eq!(
                once.as_str(),
                twice.as_str(),
                "RepoPath::new must be idempotent for input {:?}",
                s
            );
        }
    }
}
