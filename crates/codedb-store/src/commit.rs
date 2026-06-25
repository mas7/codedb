//! Crash-safe writes and the commit/publish protocol.
//!
//! Publish sequence: write objects to `tmp/` → fsync → rename into place →
//! fsync(dir) → write manifest the same way → write `current.tmp` → fsync →
//! rename to `current` → fsync(store dir). At every crash point `current`
//! names exactly one complete manifest.
use crate::{Hash, IndexRef, Manifest, ObjectStore, SegmentRef, SourceMeta, StoreError};
use std::io::Write as _;
use std::path::{Path, PathBuf};

/// A staged commit accumulating segments + indexes to publish atomically.
pub struct Commit {
    /// Source metadata for this snapshot.
    pub source: SourceMeta,
    /// Fact segment references accumulated so far.
    pub segments: Vec<SegmentRef>,
    /// Index references accumulated so far.
    pub indexes: Vec<IndexRef>,
    /// Fact schema version of the segments.
    pub fact_schema_version: u16,
}

/// Crash-safe write of `bytes` to `dest` (same-filesystem temp+fsync+rename+dir-fsync).
///
/// Ordering: create temp → write → `sync_all` → `rename` → fsync(dir).
pub fn atomic_write(dest: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let parent = dest
        .parent()
        .ok_or_else(|| StoreError::Decode("dest has no parent".into()))?;
    std::fs::create_dir_all(parent).map_err(|e| StoreError::Io {
        path: parent.to_path_buf(),
        source: e,
    })?;
    let mut tmp = PathBuf::from(parent);
    let stamp = dest.file_name().and_then(|s| s.to_str()).unwrap_or("obj");
    tmp.push(format!(".{stamp}.tmp.{}", std::process::id()));
    {
        let mut f = std::fs::File::create(&tmp).map_err(|e| StoreError::Io {
            path: tmp.clone(),
            source: e,
        })?;
        f.write_all(bytes).map_err(|e| StoreError::Io {
            path: tmp.clone(),
            source: e,
        })?;
        f.sync_all().map_err(|e| StoreError::Io {
            path: tmp.clone(),
            source: e,
        })?;
    }
    std::fs::rename(&tmp, dest).map_err(|e| StoreError::Io {
        path: dest.to_path_buf(),
        source: e,
    })?;
    fsync_dir(parent)?;
    Ok(())
}

/// Begin a commit for the given source + schema version.
#[must_use]
pub fn begin_commit(source: SourceMeta, fact_schema_version: u16) -> Commit {
    Commit {
        source,
        segments: Vec::new(),
        indexes: Vec::new(),
        fact_schema_version,
    }
}

/// Store pre-encoded segment bytes and record the reference.
pub fn put_segment_bytes(
    c: &mut Commit,
    os: &ObjectStore,
    seg_bytes: &[u8],
    record_count: u32,
) -> Result<Hash, StoreError> {
    let h = os.put(seg_bytes)?;
    c.segments.push(SegmentRef {
        hash: h.to_string(),
        record_count,
    });
    Ok(h)
}

/// Store an index object and record the reference.
pub fn put_index_bytes(
    c: &mut Commit,
    os: &ObjectStore,
    name: &str,
    bytes: &[u8],
) -> Result<Hash, StoreError> {
    let h = os.put(bytes)?;
    c.indexes.push(IndexRef {
        name: name.to_string(),
        hash: h.to_string(),
    });
    Ok(h)
}

/// Publish the commit: build + store the manifest, then atomically flip `current`.
pub fn publish(c: Commit, os: &ObjectStore, store_root: &Path) -> Result<Hash, StoreError> {
    let parent = read_current(store_root).ok().map(|h| h.to_string());
    let mut manifest = Manifest {
        format_version: 1,
        fact_schema_version: c.fact_schema_version,
        source: c.source,
        fact_segments: c.segments,
        indexes: c.indexes,
        parent_manifest: parent,
    };
    manifest.fact_segments.sort_by(|a, b| a.hash.cmp(&b.hash));
    manifest.indexes.sort_by(|a, b| a.name.cmp(&b.name));
    let bytes = manifest.encode()?;
    let root = os.put(&bytes)?;

    let tmp = store_root.join("current.tmp");
    atomic_write(&tmp, root.to_string().as_bytes())?;
    let current = store_root.join("current");
    std::fs::rename(&tmp, &current).map_err(|e| StoreError::Io {
        path: current,
        source: e,
    })?;
    fsync_dir(store_root)?;
    Ok(root)
}

/// Read the current root pointer (the hash stored in `<store_root>/current`).
///
/// Returns [`StoreError::NotFound`] when `current` does not exist yet.
pub fn read_current(store_root: &Path) -> Result<Hash, StoreError> {
    let p = store_root.join("current");
    let s = std::fs::read_to_string(&p).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            StoreError::NotFound("current".into())
        } else {
            StoreError::Io {
                path: p.clone(),
                source: e,
            }
        }
    })?;
    Hash::from_hex(s.trim())
}

fn fsync_dir(dir: &Path) -> Result<(), StoreError> {
    let f = std::fs::File::open(dir).map_err(|e| StoreError::Io {
        path: dir.to_path_buf(),
        source: e,
    })?;
    f.sync_all().map_err(|e| StoreError::Io {
        path: dir.to_path_buf(),
        source: e,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{FactKind, RawFact};

    #[test]
    fn publish_flips_current_to_a_readable_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let store_root = dir.path();
        let os = ObjectStore::open(store_root).unwrap();

        let src = SourceMeta {
            repo_path: "/x".into(),
            git_commit: "a".repeat(40),
            git_dirty: false,
            extractor_version: "0".into(),
            resolver_version: "0".into(),
        };
        let mut c = begin_commit(src, 1);
        let seg_bytes = crate::segment::encode_segment(
            1,
            &[RawFact {
                kind: FactKind::File,
                payload: b"f".to_vec(),
            }],
        );
        put_segment_bytes(&mut c, &os, &seg_bytes, 1).unwrap();
        let root = publish(c, &os, store_root).unwrap();

        let current = std::fs::read_to_string(store_root.join("current")).unwrap();
        assert_eq!(current.trim(), root.to_string());
        let man = Manifest::decode(&os.get(root).unwrap()).unwrap();
        assert_eq!(man.fact_segments.len(), 1);
    }
}
