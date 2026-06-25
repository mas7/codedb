//! The manifest: the content-addressed description of one snapshot.
use crate::StoreError;
use serde::{Deserialize, Serialize};

/// Source metadata recorded for a snapshot (identity-bearing).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceMeta {
    /// Absolute repo path ingested.
    pub repo_path: String,
    /// 40-hex commit SHA observed (snapshot identity).
    pub git_commit: String,
    /// Was the worktree dirty at ingest? (honesty stamp; identity-bearing).
    pub git_dirty: bool,
    /// Extractor semver (Phase 02).
    pub extractor_version: String,
    /// Resolver semver (Phase 03).
    pub resolver_version: String,
}

/// A reference to a fact segment within a snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentRef {
    /// Content hash of the segment (hex).
    pub hash: String,
    /// Record count (denormalized for `status`).
    pub record_count: u32,
}

/// A reference to an index within a snapshot (filled in Phase 04).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexRef {
    /// Index name (e.g. "symbol", "path").
    pub name: String,
    /// Content hash of the index object (hex).
    pub hash: String,
}

/// A snapshot description; its content hash is the snapshot identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Manifest format version.
    pub format_version: u16,
    /// Fact schema version of the segments.
    pub fact_schema_version: u16,
    /// Source metadata.
    pub source: SourceMeta,
    /// Fact segments composing the snapshot (canonical order: sorted by hash).
    pub fact_segments: Vec<SegmentRef>,
    /// Indexes composing the snapshot (canonical order: sorted by name).
    pub indexes: Vec<IndexRef>,
    /// Previous snapshot's manifest hash (history chain; not freshness).
    pub parent_manifest: Option<String>,
}

impl Manifest {
    /// Canonically serialize: sort segments by hash and indexes by name, then postcard.
    pub fn encode(&self) -> Result<Vec<u8>, StoreError> {
        let mut m = self.clone();
        m.fact_segments.sort_by(|a, b| a.hash.cmp(&b.hash));
        m.indexes.sort_by(|a, b| a.name.cmp(&b.name));
        postcard::to_stdvec(&m).map_err(|e| StoreError::Decode(format!("manifest encode: {e}")))
    }

    /// Decode a manifest from its canonical bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, StoreError> {
        postcard::from_bytes(bytes).map_err(|e| StoreError::Decode(format!("manifest decode: {e}")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Hash;

    fn man(parent: Option<String>) -> Manifest {
        Manifest {
            format_version: 1,
            fact_schema_version: 1,
            source: SourceMeta {
                repo_path: "/x".into(),
                git_commit: "a".repeat(40),
                git_dirty: false,
                extractor_version: "0".into(),
                resolver_version: "0".into(),
            },
            fact_segments: vec![
                SegmentRef {
                    hash: "bb".into(),
                    record_count: 2,
                },
                SegmentRef {
                    hash: "aa".into(),
                    record_count: 1,
                },
            ],
            indexes: vec![],
            parent_manifest: parent,
        }
    }

    #[test]
    fn canonical_encode_is_deterministic_and_sorts() {
        let a = man(None).encode().unwrap();
        let b = man(None).encode().unwrap();
        assert_eq!(a, b);
        let decoded = Manifest::decode(&a).unwrap();
        assert_eq!(decoded.fact_segments[0].hash, "aa"); // sorted: aa before bb
    }

    #[test]
    fn hash_changes_with_parent() {
        let h0 = Hash::of(&man(None).encode().unwrap());
        let h1 = Hash::of(&man(Some("zz".into())).encode().unwrap());
        assert_ne!(h0, h1);
    }
}
