//! Shadow types: `ShadowFact` variants for superseded, invalidated, and moved facts.
//!
//! A [`ShadowFact`] records the fate of a stale fact that is hidden by an overlay
//! delta.  Three variants capture the three ways a fact can become stale:
//!
//! - [`SupersededBy`]: the fact was updated in place (same path, new content).
//! - [`InvalidatedBy`]: the fact was derived from a file that changed, making the
//!   fact's content incorrect even though it is not directly replaced.
//! - [`MovedSource`]: the source file was renamed; the fact's `path` changed but
//!   the logical content is preserved.
//!
//! [`SupersededBy`]: ShadowFact::SupersededBy
//! [`InvalidatedBy`]: ShadowFact::InvalidatedBy
//! [`MovedSource`]: ShadowFact::MovedSource

use codedb_store::Hash;
use codedb_view::stamp::ViewStamp;
use codedb_view::version::{FileVersion, RepoPath};
use serde::{Deserialize, Serialize};

/// A record of how a stale fact was hidden by an overlay delta.
///
/// All variants carry:
/// - the logical id (`old: Hash`) of the stale fact being shadowed,
/// - the view stamp (`in_view: ViewStamp`) at which the shadow was recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum ShadowFact {
    /// The stale fact was directly replaced by a new fact with the same
    /// logical identity key but updated content.
    SupersededBy {
        /// Logical id of the stale fact being replaced.
        old: Hash,
        /// Logical id of the new fact that supersedes it.
        new: Hash,
        /// View stamp at which the shadow was recorded.
        in_view: ViewStamp,
    },

    /// The stale fact was derived from a file that changed, making the fact
    /// incorrect, but there is no direct replacement in the new overlay.
    InvalidatedBy {
        /// Logical id of the stale fact being invalidated.
        old: Hash,
        /// The `FileVersion` of the changed file that caused the invalidation.
        cause: FileVersion,
        /// View stamp at which the shadow was recorded.
        in_view: ViewStamp,
    },

    /// The source file for the fact was renamed; the fact's path changed but
    /// the logical fact content is carried forward under a new id.
    MovedSource {
        /// Logical id of the stale fact (under the old path).
        old: Hash,
        /// The new repo-relative path of the renamed file.
        new_path: RepoPath,
        /// Logical id of the replacement fact (under the new path).
        new: Hash,
        /// View stamp at which the shadow was recorded.
        in_view: ViewStamp,
    },
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_store::Hash;
    use codedb_view::stamp::ViewStamp;
    use codedb_view::version::{FileState, FileVersion, LayerKind, RepoPath};
    use std::collections::BTreeMap;

    fn empty_stamp() -> ViewStamp {
        ViewStamp::of(&BTreeMap::new())
    }

    fn dummy_file_version() -> FileVersion {
        FileVersion {
            path: RepoPath::new("src/foo.rs"),
            content_hash: Hash::of(b"foo"),
            layer: LayerKind::Worktree,
            layer_seq: 1,
            state: FileState::Present,
        }
    }

    // -----------------------------------------------------------------------
    // Each ShadowFact variant round-trips through serde_json
    // -----------------------------------------------------------------------

    #[test]
    fn superseded_by_roundtrips_serde_json() {
        let sf = ShadowFact::SupersededBy {
            old: Hash::of(b"old-fact"),
            new: Hash::of(b"new-fact"),
            in_view: empty_stamp(),
        };
        let json = serde_json::to_string(&sf).expect("serialize SupersededBy");
        let back: ShadowFact = serde_json::from_str(&json).expect("deserialize SupersededBy");
        assert_eq!(sf, back, "SupersededBy must round-trip through serde_json");
    }

    #[test]
    fn invalidated_by_roundtrips_serde_json() {
        let sf = ShadowFact::InvalidatedBy {
            old: Hash::of(b"stale-fact"),
            cause: dummy_file_version(),
            in_view: empty_stamp(),
        };
        let json = serde_json::to_string(&sf).expect("serialize InvalidatedBy");
        let back: ShadowFact = serde_json::from_str(&json).expect("deserialize InvalidatedBy");
        assert_eq!(sf, back, "InvalidatedBy must round-trip through serde_json");
    }

    #[test]
    fn moved_source_roundtrips_serde_json() {
        let sf = ShadowFact::MovedSource {
            old: Hash::of(b"old-path-fact"),
            new_path: RepoPath::new("src/bar.rs"),
            new: Hash::of(b"new-path-fact"),
            in_view: empty_stamp(),
        };
        let json = serde_json::to_string(&sf).expect("serialize MovedSource");
        let back: ShadowFact = serde_json::from_str(&json).expect("deserialize MovedSource");
        assert_eq!(sf, back, "MovedSource must round-trip through serde_json");
    }
}
