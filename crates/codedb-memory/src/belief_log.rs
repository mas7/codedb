//! Append-only belief log: `<store_root>/beliefs`.
//!
//! One ASCII line per belief: `<seq> <belief_id_hex> <blob_hex>\n`.  The payload
//! is the postcard-encoded [`Belief`] stored in the object store.  Idempotent by
//! `belief_id` (a re-write of the same identity is a no-op — mutable
//! freshness/provenance updates via supersession are a later phase).

use std::path::Path;

use codedb_store::{commit::atomic_write, Hash, ObjectStore, StoreError};

use crate::belief::Belief;
use crate::store_log::MemoryError;

/// One parsed entry in the belief log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BeliefLogEntry {
    /// Monotonic sequence number (0-based).
    pub seq: u64,
    /// Content-addressed identity of the [`Belief`].
    pub belief_id: Hash,
    /// Object-store blob hash of the postcard payload.
    pub blob: Hash,
}

/// Read and parse the full belief log. Returns an empty `Vec` if absent.
///
/// # Errors
/// [`MemoryError::Corrupt`] if any line is not `<seq> <belief_id_hex> <blob_hex>`.
pub fn read_belief_log(store_root: &Path) -> Result<Vec<BeliefLogEntry>, MemoryError> {
    let log_path = store_root.join("beliefs");
    let content = match std::fs::read_to_string(&log_path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(vec![]),
        Err(e) => {
            return Err(MemoryError::Store(StoreError::Io {
                path: log_path,
                source: e,
            }))
        }
    };
    let mut entries = Vec::new();
    for (idx, line) in content.lines().enumerate() {
        let lineno = idx + 1;
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() != 3 {
            return Err(MemoryError::Corrupt {
                line: lineno,
                message: format!("expected 3 fields, got {}", parts.len()),
            });
        }
        let seq: u64 = parts[0].parse().map_err(|_| MemoryError::Corrupt {
            line: lineno,
            message: format!("seq is not a number: {}", parts[0]),
        })?;
        let belief_id = Hash::from_hex(parts[1]).map_err(|e| MemoryError::Corrupt {
            line: lineno,
            message: format!("bad belief_id hex: {e}"),
        })?;
        let blob = Hash::from_hex(parts[2]).map_err(|e| MemoryError::Corrupt {
            line: lineno,
            message: format!("bad blob hex: {e}"),
        })?;
        entries.push(BeliefLogEntry {
            seq,
            belief_id,
            blob,
        });
    }
    Ok(entries)
}

/// Return the next sequence number (max existing + 1, or 0).
#[must_use]
pub fn next_belief_seq(entries: &[BeliefLogEntry]) -> u64 {
    entries.iter().map(|e| e.seq + 1).max().unwrap_or(0)
}

/// Idempotently append a [`Belief`] and store its payload.
///
/// Returns `Some(seq)` if appended, `None` if `belief_id` already present.
///
/// # Errors
/// Propagates [`MemoryError::Store`] / [`MemoryError::Corrupt`].
pub fn append_belief(
    store: &ObjectStore,
    store_root: &Path,
    belief: &Belief,
) -> Result<Option<u64>, MemoryError> {
    let entries = read_belief_log(store_root)?;
    if entries.iter().any(|e| e.belief_id == belief.belief_id) {
        return Ok(None);
    }
    let raw = belief.to_raw()?;
    let blob_hash = store.put(&raw.payload)?;
    let seq = next_belief_seq(&entries);
    let new_line = format!("{seq} {} {}\n", belief.belief_id, blob_hash);

    let log_path = store_root.join("beliefs");
    let mut content = match std::fs::read_to_string(&log_path) {
        Ok(c) => c,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => {
            return Err(MemoryError::Store(StoreError::Io {
                path: log_path,
                source: e,
            }))
        }
    };
    content.push_str(&new_line);
    atomic_write(&log_path, content.as_bytes())?;
    Ok(Some(seq))
}

/// Load and deserialize a [`Belief`] by its log entry.
///
/// # Errors
/// [`MemoryError::Store`] if the blob is missing or decode fails.
pub fn load_belief(store: &ObjectStore, entry: &BeliefLogEntry) -> Result<Belief, MemoryError> {
    let payload = store.get(entry.blob)?;
    let belief: Belief =
        postcard::from_bytes(&payload).map_err(|e| StoreError::Decode(e.to_string()))?;
    Ok(belief)
}

/// Load every belief in the log, in append order.
///
/// # Errors
/// Propagates [`MemoryError`] from reading the log or loading a blob.
pub fn load_beliefs(store: &ObjectStore, store_root: &Path) -> Result<Vec<Belief>, MemoryError> {
    let entries = read_belief_log(store_root)?;
    entries.iter().map(|e| load_belief(store, e)).collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::belief::{
        Belief, BeliefAnchor, BeliefFreshness, BeliefKind, BeliefMode, BeliefProvenance,
        BeliefStatus, FreshnessSource, Tier,
    };
    use codedb_store::{Hash, ObjectStore};

    fn mk_belief(claim: &str) -> Belief {
        let anchor = BeliefAnchor {
            symbols: vec![Hash::of(claim.as_bytes())],
            edge: None,
            test: None,
        };
        let belief_id = Belief::compute_belief_id(&BeliefKind::SymbolNote, claim, &anchor);
        Belief {
            belief_id,
            kind: BeliefKind::SymbolNote,
            claim: claim.into(),
            anchor,
            tier: Tier::TestVerified,
            freshness: BeliefFreshness {
                source: FreshnessSource::AnchorHash,
                stamp: Hash::of(b"stamp"),
                status: BeliefStatus::Fresh,
            },
            provenance: BeliefProvenance {
                task_id: "t".into(),
                mode: BeliefMode::OneShot,
                seen_count: 1,
            },
        }
    }

    fn open_store(dir: &std::path::Path) -> ObjectStore {
        // ObjectStore::open creates objects/ itself; this is belt-and-braces.
        std::fs::create_dir_all(dir.join("objects")).expect("mkdir objects");
        ObjectStore::open(dir).expect("open store")
    }

    #[test]
    fn append_and_read_back_belief() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let store = open_store(root);
        let b = mk_belief("alpha");

        let seq = append_belief(&store, root, &b)
            .expect("append")
            .expect("first append is Some");
        assert_eq!(seq, 0);

        let entries = read_belief_log(root).expect("read log");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].belief_id, b.belief_id);
    }

    #[test]
    fn append_belief_is_idempotent() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let store = open_store(root);
        let b = mk_belief("beta");

        assert!(append_belief(&store, root, &b).expect("1").is_some());
        assert!(
            append_belief(&store, root, &b).expect("2").is_none(),
            "second append of same belief_id must be None"
        );
        assert_eq!(read_belief_log(root).expect("read").len(), 1);
    }

    #[test]
    fn load_beliefs_roundtrips() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let root = tmp.path();
        let store = open_store(root);
        let b1 = mk_belief("gamma");
        let b2 = mk_belief("delta");
        append_belief(&store, root, &b1).expect("a1");
        append_belief(&store, root, &b2).expect("a2");

        let loaded = load_beliefs(&store, root).expect("load_beliefs");
        assert_eq!(loaded.len(), 2);
        assert!(loaded.iter().any(|b| b.claim == "gamma"));
        assert!(loaded.iter().any(|b| b.claim == "delta"));
    }
}
