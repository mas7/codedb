//! Content-addressed blob store: `objects/<aa>/<hash>`.
use crate::{Hash, StoreError};
use std::path::{Path, PathBuf};

/// A content-addressed blob store rooted at a `objects/` directory.
pub struct ObjectStore {
    root: PathBuf, // the store root; objects live under root/objects/
}

impl ObjectStore {
    /// Open (creating `objects/` if needed) a store rooted at `root`.
    pub fn open(root: &Path) -> Result<Self, StoreError> {
        let objects = root.join("objects");
        std::fs::create_dir_all(&objects).map_err(|e| StoreError::Io {
            path: objects,
            source: e,
        })?;
        Ok(Self {
            root: root.to_path_buf(),
        })
    }

    fn path_for(&self, h: Hash) -> PathBuf {
        let (shard, rest) = h.shard();
        self.root.join("objects").join(shard).join(rest)
    }

    /// True if the object exists on disk.
    #[must_use]
    pub fn contains(&self, h: Hash) -> bool {
        self.path_for(h).exists()
    }

    /// Store bytes; returns their content hash. Idempotent.
    pub fn put(&self, bytes: &[u8]) -> Result<Hash, StoreError> {
        let h = Hash::of(bytes);
        let dest = self.path_for(h);
        if dest.exists() {
            return Ok(h);
        }
        let parent = dest.parent().expect("object path has parent").to_path_buf();
        std::fs::create_dir_all(&parent).map_err(|e| StoreError::Io {
            path: parent,
            source: e,
        })?;
        // TEMP (Task 2): direct write; Task 6 replaces this with the crash-safe atomic_write.
        std::fs::write(&dest, bytes).map_err(|e| StoreError::Io {
            path: dest,
            source: e,
        })?;
        Ok(h)
    }

    /// Load an object by hash.
    pub fn get(&self, h: Hash) -> Result<Vec<u8>, StoreError> {
        let p = self.path_for(h);
        match std::fs::read(&p) {
            Ok(b) => Ok(b),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(StoreError::NotFound(h.to_string()))
            }
            Err(e) => Err(StoreError::Io { path: p, source: e }),
        }
    }

    /// Re-hash an object and confirm it matches its address.
    pub fn verify(&self, h: Hash) -> Result<(), StoreError> {
        let bytes = self.get(h)?;
        let actual = Hash::of(&bytes);
        if actual == h {
            Ok(())
        } else {
            Err(StoreError::Integrity {
                expected: h.to_string(),
                actual: actual.to_string(),
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_is_idempotent_and_get_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let os = ObjectStore::open(dir.path()).unwrap();
        let h1 = os.put(b"alpha").unwrap();
        let h2 = os.put(b"alpha").unwrap(); // idempotent
        assert_eq!(h1, h2);
        assert_eq!(os.get(h1).unwrap(), b"alpha");
        assert!(os.contains(h1));
        os.verify(h1).unwrap();
    }

    #[test]
    fn get_missing_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let os = ObjectStore::open(dir.path()).unwrap();
        let missing = Hash::of(b"never written");
        assert!(matches!(os.get(missing), Err(StoreError::NotFound(_))));
    }
}
