//! [`VersionVector`]: the lattice element recording which version of each input
//! was used to derive a fact.
//!
//! A [`VersionVector`] maps each [`InputId`] to a [`VersionCoord`].  Two
//! vectors are ordered by the join-semilattice defined in [`crate::lattice`],
//! using a [`crate::lineage::Lineage`] to order individual coordinates.

use std::collections::BTreeMap;

use codedb_store::Hash;
use codedb_view::version::RepoPath;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// InputId
// ---------------------------------------------------------------------------

/// Identifies one input to a derivation step.
///
/// The ordering is total so that [`VersionVector`] can be stored in a
/// `BTreeMap`-backed structure with deterministic iteration.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum InputId {
    /// A source file, keyed by its repo-relative path.
    File(RepoPath),
    /// The extractor tool version (tree-sitter grammar + walker).
    Extractor,
    /// The resolver tool version (edge / reference resolution pass).
    Resolver,
    /// A specific upstream fact used as an input.
    UpstreamFact(Hash),
}

// ---------------------------------------------------------------------------
// VersionCoord
// ---------------------------------------------------------------------------

/// A coordinate within the partial order of versions for a single input.
///
/// Two coordinates are related by [`crate::lineage::Lineage::compare`]:
/// - `Content(h)` versions are ordered by supersession edges derived from
///   [`codedb_overlay::shadow::ShadowFact`].
/// - `Tool` versions are ordered by an explicit chain added via
///   [`crate::lineage::Lineage::add_tool_chain`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub enum VersionCoord {
    /// A content-addressed version: the hash of the fact / file.
    Content(Hash),
    /// A tool version identified by a semantic version string and a VCS commit.
    Tool {
        /// Semantic version of the tool (e.g. `"0.26.0"`).
        semver: String,
        /// VCS commit hash of the tool at build time.
        commit: String,
    },
}

// ---------------------------------------------------------------------------
// VersionVector
// ---------------------------------------------------------------------------

/// A mapping from [`InputId`] to [`VersionCoord`] that forms the lattice
/// element for freshness comparison.
///
/// The bottom element (⊥) is [`VersionVector::empty`], which maps nothing.
/// The join operation is defined in [`crate::lattice::join`].
///
/// # Serialization
///
/// `entries` is serialized as a list of `(InputId, VersionCoord)` pairs
/// because `InputId` is an enum and therefore cannot be a JSON object key.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VersionVector {
    /// The entries of this version vector.
    pub entries: BTreeMap<InputId, VersionCoord>,
}

// ---------------------------------------------------------------------------
// Manual serde: encode entries as a Vec<(InputId, VersionCoord)>
// ---------------------------------------------------------------------------

impl serde::Serialize for VersionVector {
    fn serialize<S: serde::Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeStruct;
        let mut st = s.serialize_struct("VersionVector", 1)?;
        let pairs: Vec<(&InputId, &VersionCoord)> = self.entries.iter().collect();
        st.serialize_field("entries", &pairs)?;
        st.end()
    }
}

impl<'de> serde::Deserialize<'de> for VersionVector {
    fn deserialize<D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        #[derive(Deserialize)]
        struct Helper {
            entries: Vec<(InputId, VersionCoord)>,
        }
        let h = Helper::deserialize(d)?;
        Ok(VersionVector {
            entries: h.entries.into_iter().collect(),
        })
    }
}

impl VersionVector {
    /// Construct the bottom element ⊥ (an empty mapping).
    pub fn empty() -> Self {
        Self {
            entries: BTreeMap::new(),
        }
    }

    /// Return a new `VersionVector` with `id` mapped to `coord`.
    ///
    /// If `id` was already present the old mapping is replaced.
    pub fn with(mut self, id: InputId, coord: VersionCoord) -> Self {
        self.entries.insert(id, coord);
        self
    }

    /// Look up the coordinate for `id`, if present.
    pub fn coord(&self, id: &InputId) -> Option<&VersionCoord> {
        self.entries.get(id)
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_store::Hash;
    use codedb_view::version::RepoPath;

    fn h(b: &[u8]) -> Hash {
        Hash::of(b)
    }

    #[test]
    fn empty_has_no_entries() {
        assert!(VersionVector::empty().entries.is_empty());
    }

    #[test]
    fn with_inserts_and_overrides() {
        let path = RepoPath::new("src/lib.rs");
        let id = InputId::File(path);
        let coord = VersionCoord::Content(h(b"v1"));
        let vv = VersionVector::empty().with(id.clone(), coord.clone());
        assert_eq!(vv.coord(&id), Some(&coord));

        // Override with a new coord.
        let coord2 = VersionCoord::Content(h(b"v2"));
        let vv2 = vv.with(id.clone(), coord2.clone());
        assert_eq!(vv2.coord(&id), Some(&coord2));
    }

    #[test]
    fn coord_returns_none_for_missing_id() {
        let vv = VersionVector::empty();
        assert_eq!(vv.coord(&InputId::Extractor), None);
    }

    #[test]
    fn version_vector_roundtrips_serde_json() {
        let vv = VersionVector::empty()
            .with(
                InputId::Extractor,
                VersionCoord::Tool {
                    semver: "0.26.0".into(),
                    commit: "abc123".into(),
                },
            )
            .with(
                InputId::File(RepoPath::new("src/main.rs")),
                VersionCoord::Content(h(b"content")),
            );
        let json = serde_json::to_string(&vv).unwrap();
        let back: VersionVector = serde_json::from_str(&json).unwrap();
        assert_eq!(vv, back);
    }
}
