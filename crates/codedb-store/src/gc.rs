//! Mark-from-roots garbage collection.
use crate::{Hash, Manifest, ObjectStore, StoreError};
use std::collections::HashSet;
use std::path::Path;

/// Result of a GC sweep.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct GcStats {
    /// Objects deleted.
    pub swept: u64,
    /// Objects retained.
    pub kept: u64,
}

/// Sweep all objects not reachable from `keep_roots`.
///
/// Walks `store_root/objects/` and deletes every file whose name is a valid
/// 64-hex hash **not** in the transitive keep set.  Non-hex filenames (e.g.
/// temporary `.tmp.*` files) are left untouched.
///
/// The keep set is: every hash in `keep_roots`, plus every segment and index
/// hash referenced by each root manifest.  Parent-chain manifests are NOT
/// auto-kept — callers must pass every root they want to retain.
pub fn gc(os: &ObjectStore, store_root: &Path, keep_roots: &[Hash]) -> Result<GcStats, StoreError> {
    let mut keep: HashSet<Hash> = HashSet::new();
    for &root in keep_roots {
        keep.insert(root);
        let man = Manifest::decode(&os.get(root)?)?;
        for s in &man.fact_segments {
            keep.insert(Hash::from_hex(&s.hash)?);
        }
        for i in &man.indexes {
            keep.insert(Hash::from_hex(&i.hash)?);
        }
    }

    let mut stats = GcStats::default();
    let objects = store_root.join("objects");
    if objects.exists() {
        for shard in read_dir(&objects)? {
            for entry in read_dir(&shard)? {
                let name = entry
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default()
                    .to_string();
                // Reconstruct the full 64-char hex by prepending the shard prefix.
                let shard_prefix = shard
                    .file_name()
                    .and_then(|s| s.to_str())
                    .unwrap_or_default();
                let full_hex = format!("{shard_prefix}{name}");
                match Hash::from_hex(&full_hex) {
                    Ok(h) if keep.contains(&h) => stats.kept += 1,
                    Ok(_) => {
                        std::fs::remove_file(&entry).map_err(|e| StoreError::Io {
                            path: entry.clone(),
                            source: e,
                        })?;
                        stats.swept += 1;
                    }
                    Err(_) => {} // ignore non-object files (e.g. .tmp files)
                }
            }
        }
    }
    Ok(stats)
}

/// Read all entries in directory `p`, sorted, returning their full paths.
fn read_dir(p: &Path) -> Result<Vec<std::path::PathBuf>, StoreError> {
    let mut out = Vec::new();
    let rd = std::fs::read_dir(p).map_err(|e| StoreError::Io {
        path: p.to_path_buf(),
        source: e,
    })?;
    for e in rd {
        let e = e.map_err(|e| StoreError::Io {
            path: p.to_path_buf(),
            source: e,
        })?;
        out.push(e.path());
    }
    out.sort();
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{begin_commit, publish, put_segment_bytes, FactKind, RawFact, SourceMeta};

    fn ingest(os: &ObjectStore, root_dir: &Path, payload: &[u8]) -> Hash {
        let seg = crate::segment::encode_segment(
            1,
            &[RawFact {
                kind: FactKind::File,
                payload: payload.to_vec(),
            }],
        );
        let src = SourceMeta {
            repo_path: "/x".into(),
            git_commit: "a".repeat(40),
            git_dirty: false,
            extractor_version: "0".into(),
            resolver_version: "0".into(),
        };
        let mut c = begin_commit(src, 1);
        put_segment_bytes(&mut c, os, &seg, 1).unwrap();
        publish(c, os, root_dir).unwrap()
    }

    #[test]
    fn gc_keeps_reachable_sweeps_orphans() {
        let dir = tempfile::tempdir().unwrap();
        let root_dir = dir.path();
        let os = ObjectStore::open(root_dir).unwrap();
        let _r1 = ingest(&os, root_dir, b"old");
        let r2 = ingest(&os, root_dir, b"new");
        let orphan = os.put(b"orphan-blob").unwrap();

        let stats = gc(&os, root_dir, &[r2]).unwrap();
        assert!(stats.swept >= 1);
        assert!(os.contains(r2));
        assert!(!os.contains(orphan));
        let man = Manifest::decode(&os.get(r2).unwrap()).unwrap();
        let seg_hash = Hash::from_hex(&man.fact_segments[0].hash).unwrap();
        assert!(os.contains(seg_hash));
    }
}
