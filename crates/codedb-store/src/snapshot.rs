//! A frozen read view bound to one manifest.
use crate::{FactKind, Manifest, ObjectStore, RawFact, StoreError};

/// An immutable view of one snapshot (manifest + its segments).
pub struct Snapshot<'a> {
    os: &'a ObjectStore,
    manifest: Manifest,
}

impl<'a> Snapshot<'a> {
    /// Bind a snapshot view to an object store + manifest.
    #[must_use]
    pub fn new(os: &'a ObjectStore, manifest: Manifest) -> Self {
        Self { os, manifest }
    }

    /// The manifest backing this snapshot.
    #[must_use]
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    /// Total record count across all segments (for `status`).
    #[must_use]
    pub fn record_count(&self) -> u64 {
        self.manifest
            .fact_segments
            .iter()
            .map(|s| u64::from(s.record_count))
            .sum()
    }

    /// Scan every fact in segment order.
    ///
    /// Returns [`StoreError`] if any segment is missing or corrupt; never panics.
    pub fn scan(&self) -> Result<Vec<RawFact>, StoreError> {
        let mut out = Vec::new();
        for seg in &self.manifest.fact_segments {
            let h = crate::Hash::from_hex(&seg.hash)?;
            let bytes = self.os.get(h)?;
            out.extend(crate::segment::decode_segment(&bytes)?);
        }
        Ok(out)
    }

    /// Scan facts of one kind only.
    ///
    /// Returns [`StoreError`] if any segment is missing or corrupt; never panics.
    pub fn scan_kind(&self, kind: FactKind) -> Result<Vec<RawFact>, StoreError> {
        Ok(self
            .scan()?
            .into_iter()
            .filter(|f| f.kind == kind)
            .collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{begin_commit, publish, put_segment_bytes, read_current, SourceMeta};

    #[test]
    fn scan_returns_published_facts() {
        let dir = tempfile::tempdir().unwrap();
        let root_dir = dir.path();
        let os = ObjectStore::open(root_dir).unwrap();
        let facts = vec![
            RawFact {
                kind: FactKind::File,
                payload: b"f".to_vec(),
            },
            RawFact {
                kind: FactKind::Symbol,
                payload: b"s".to_vec(),
            },
        ];
        let seg = crate::segment::encode_segment(1, &facts);
        let src = SourceMeta {
            repo_path: "/x".into(),
            git_commit: "a".repeat(40),
            git_dirty: false,
            extractor_version: "0".into(),
            resolver_version: "0".into(),
        };
        let mut c = begin_commit(src, 1);
        put_segment_bytes(&mut c, &os, &seg, facts.len() as u32).unwrap();
        let root = publish(c, &os, root_dir).unwrap();

        let man = Manifest::decode(&os.get(root).unwrap()).unwrap();
        let snap = Snapshot::new(&os, man);
        let scanned: Vec<RawFact> = snap.scan().unwrap();
        assert_eq!(scanned, facts);
        assert_eq!(read_current(root_dir).unwrap(), root);
    }
}
