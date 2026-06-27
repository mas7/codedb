//! Append-only change log: `<store_root>/changes`.
//!
//! # Format
//!
//! One ASCII line per change:
//!
//! ```text
//! <seq> <change_id_hex> <blob_hex>\n
//! ```
//!
//! - `seq` — 0-based monotonic sequence number (decimal).
//! - `change_id_hex` — the 64-char BLAKE3 hex identity of the [`ChangeFact`].
//! - `blob_hex` — the 64-char BLAKE3 hex of the postcard payload stored in the
//!   object store.
//!
//! # Atomic append
//!
//! The log is always rewritten atomically via
//! [`codedb_store::commit::atomic_write`] (read → append line → write-all).
//! Single-process guarantee: CodeDB does not support concurrent writers.
//!
//! # Idempotency
//!
//! [`append_change`] checks whether `change_id` already appears in the log
//! before appending.  Re-ingesting the same commit is therefore safe.

use std::path::Path;

use codedb_barrier::barrier::WriteBlock;
use codedb_store::{commit::atomic_write, Hash, ObjectStore, StoreError};
use thiserror::Error;

use crate::change_fact::ChangeFact;

// ---------------------------------------------------------------------------
// Errors
// ---------------------------------------------------------------------------

/// Errors from store-log and record operations.
#[derive(Debug, Error)]
pub enum MemoryError {
    /// An I/O error from the underlying store.
    #[error("store error: {0}")]
    Store(#[from] StoreError),
    /// The change-log file is malformed.
    #[error("corrupt change log at line {line}: {message}")]
    Corrupt {
        /// 1-based line number.
        line: usize,
        /// Description of the problem.
        message: String,
    },
    /// The v2 barrier blocked the write (stale input — fail-closed).
    #[error("write blocked by freshness barrier: {0:?}")]
    Blocked(WriteBlock),
    /// An external command (git, extract, resolve) failed during replay.
    #[error("external command failed: {0}")]
    External(String),
}

// ---------------------------------------------------------------------------
// LogEntry (internal)
// ---------------------------------------------------------------------------

/// One parsed entry in the change log.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LogEntry {
    /// Monotonic sequence number (0-based).
    pub seq: u64,
    /// Content-addressed identity of the [`ChangeFact`].
    pub change_id: Hash,
    /// Object-store blob hash of the postcard payload.
    pub blob: Hash,
}

// ---------------------------------------------------------------------------
// read_change_log
// ---------------------------------------------------------------------------

/// Read and parse the full change log from `<store_root>/changes`.
///
/// Returns an empty `Vec` if the log file does not yet exist.
///
/// # Errors
///
/// Returns [`MemoryError::Corrupt`] if any line does not conform to
/// `<seq> <change_id_hex> <blob_hex>`.
pub fn read_change_log(store_root: &Path) -> Result<Vec<LogEntry>, MemoryError> {
    let log_path = store_root.join("changes");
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
        let change_id = Hash::from_hex(parts[1]).map_err(|e| MemoryError::Corrupt {
            line: lineno,
            message: format!("bad change_id hex: {e}"),
        })?;
        let blob = Hash::from_hex(parts[2]).map_err(|e| MemoryError::Corrupt {
            line: lineno,
            message: format!("bad blob hex: {e}"),
        })?;
        entries.push(LogEntry {
            seq,
            change_id,
            blob,
        });
    }

    Ok(entries)
}

// ---------------------------------------------------------------------------
// next_seq
// ---------------------------------------------------------------------------

/// Return the next sequence number (max existing seq + 1, or 0 if empty).
pub fn next_seq(entries: &[LogEntry]) -> u64 {
    entries.iter().map(|e| e.seq + 1).max().unwrap_or(0)
}

// ---------------------------------------------------------------------------
// append_change
// ---------------------------------------------------------------------------

/// Idempotently append a [`ChangeFact`] to the change log and store its payload.
///
/// # Algorithm
///
/// 1. Read log and check idempotency (no put if already present).
/// 2. Serialize `fact` via [`ChangeFact::to_raw`] → postcard bytes.
/// 3. Store the payload bytes in `store` → `blob_hash`.
/// 4. Build the new line `{seq} {change_id_hex} {blob_hex}\n`.
/// 5. Append the line and rewrite the log atomically.
///
/// Returns `Some(seq)` if the fact was appended, or `None` if already present.
///
/// # Errors
///
/// Propagates [`MemoryError::Store`] or [`MemoryError::Corrupt`].
pub fn append_change(
    store: &ObjectStore,
    store_root: &Path,
    fact: &ChangeFact,
) -> Result<Option<u64>, MemoryError> {
    // Idempotency check FIRST — before writing any object — so a re-ingest
    // never creates an orphan blob in the object store.
    let mut entries = read_change_log(store_root)?;
    if entries.iter().any(|e| e.change_id == fact.change_id) {
        return Ok(None);
    }

    // New entry: serialize and store the payload.
    let raw = fact.to_raw()?;
    let blob_hash = store.put(&raw.payload)?;

    let seq = next_seq(&entries);

    // Build the new log line.
    let new_line = format!("{seq} {} {}\n", fact.change_id, blob_hash);

    // Build the full updated content.
    let log_path = store_root.join("changes");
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

    // Track in memory.
    entries.push(LogEntry {
        seq,
        change_id: fact.change_id,
        blob: blob_hash,
    });
    let _ = entries; // consumed

    Ok(Some(seq))
}

// ---------------------------------------------------------------------------
// load_change
// ---------------------------------------------------------------------------

/// Load and deserialize a [`ChangeFact`] by its log entry.
///
/// Retrieves the payload from the object store and deserializes it.
///
/// # Errors
///
/// Returns [`MemoryError::Store`] if the blob is missing or deserialization fails.
pub fn load_change(store: &ObjectStore, entry: &LogEntry) -> Result<ChangeFact, MemoryError> {
    let payload = store.get(entry.blob)?;
    let fact: ChangeFact =
        postcard::from_bytes(&payload).map_err(|e| StoreError::Decode(e.to_string()))?;
    Ok(fact)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change_fact::{ChangeFact, FileChange, FileOp, Provenance};
    use codedb_store::{Hash, ObjectStore};

    fn make_fact(commit: &str, input_version: Hash) -> ChangeFact {
        let diff_blob_bytes = format!("diff-{commit}").into_bytes();
        let diff_blob = Hash::of(&diff_blob_bytes);
        let files = vec![FileChange {
            file: Hash::of(commit.as_bytes()),
            path: "src/lib.rs".into(),
            op: FileOp::Modified,
            hunks: vec![],
            churn: 0,
        }];
        let parents = vec![];
        let commit_str = Some(commit.to_owned());

        let change_id = ChangeFact::compute_change_id(
            &parents,
            &commit_str,
            &input_version,
            &files,
            &[],
            &diff_blob,
        );

        ChangeFact {
            change_id,
            parents,
            commit: commit_str,
            at: 0,
            seq: 0,
            files,
            symbols: vec![],
            diff_blob,
            input_version,
            reason: None,
            provenance: Provenance::Observed,
        }
    }

    fn count_store_objects(objects_dir: &std::path::Path) -> usize {
        let mut count = 0;
        if let Ok(rd) = std::fs::read_dir(objects_dir) {
            for shard in rd.flatten() {
                if shard.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                    if let Ok(shard_rd) = std::fs::read_dir(shard.path()) {
                        count += shard_rd.flatten().count();
                    }
                }
            }
        }
        count
    }

    // -----------------------------------------------------------------------
    // FIX D: No orphan blob on re-ingest with reordered symbols
    // -----------------------------------------------------------------------

    #[test]
    fn append_no_orphan_on_reingest_reordered_symbols() {
        // A fact with two symbols recorded twice — second time with reversed symbol
        // order (same change_id via compute_change_id which sorts). Before FIX D:
        // the second call stores a new orphan blob before the idempotency check fires.
        // After FIX D: idempotency check fires first, no new blob written.
        use crate::change_fact::{Provenance, SymbolChange, SymbolChangeKind};

        let tmp = tempfile::tempdir().expect("tempdir");
        let store_root = tmp.path().to_path_buf();
        std::fs::create_dir_all(store_root.join("objects")).expect("mkdir");
        let store = ObjectStore::open(&store_root).expect("open store");

        let iv = Hash::of(b"snap");
        let commit = Some("a".repeat(40));
        let diff_blob = Hash::of(b"diff-two-fns");

        let sym_a = SymbolChange {
            symbol: Hash::of(b"fn_a"),
            name_path: "crate::fn_a".into(),
            kind: SymbolChangeKind::BodyModified,
            confidence: codedb_resolve::Confidence::Exact,
        };
        let sym_b = SymbolChange {
            symbol: Hash::of(b"fn_b"),
            name_path: "crate::fn_b".into(),
            kind: SymbolChangeKind::BodyModified,
            confidence: codedb_resolve::Confidence::Exact,
        };
        let files = vec![FileChange {
            file: Hash::of(b"src/lib.rs"),
            path: "src/lib.rs".into(),
            op: FileOp::Modified,
            hunks: vec![],
            churn: 0,
        }];

        // Two orderings of the same symbols; compute_change_id sorts internally
        // so change_id is the same, but serialized bytes differ.
        let change_id = ChangeFact::compute_change_id(
            &[],
            &commit,
            &iv,
            &files,
            &[sym_a.clone(), sym_b.clone()],
            &diff_blob,
        );
        let change_id2 = ChangeFact::compute_change_id(
            &[],
            &commit,
            &iv,
            &files,
            &[sym_b.clone(), sym_a.clone()],
            &diff_blob,
        );
        assert_eq!(
            change_id, change_id2,
            "change_id must be stable under symbol reordering"
        );

        let fact = ChangeFact {
            change_id,
            parents: vec![],
            commit: commit.clone(),
            at: 0,
            seq: 0,
            files: files.clone(),
            symbols: vec![sym_a.clone(), sym_b.clone()],
            diff_blob,
            input_version: iv,
            reason: None,
            provenance: Provenance::Observed,
        };

        let fact2 = ChangeFact {
            change_id: change_id2,
            parents: vec![],
            commit: commit.clone(),
            at: 0,
            seq: 0,
            files: files.clone(),
            symbols: vec![sym_b, sym_a], // reversed order → different serialized bytes
            diff_blob,
            input_version: iv,
            reason: None,
            provenance: Provenance::Observed,
        };

        // First ingest.
        let _ = append_change(&store, &store_root, &fact).expect("first append");
        let count1 = count_store_objects(store_root.join("objects").as_path());

        // Second ingest (same change_id, different symbol order → different bytes).
        // Before fix: stores an orphan blob. After fix: returns early, no new blob.
        let result2 = append_change(&store, &store_root, &fact2).expect("second append");
        assert!(
            result2.is_none(),
            "second append must return None (idempotent)"
        );

        let count2 = count_store_objects(store_root.join("objects").as_path());
        assert_eq!(
            count1, count2,
            "re-ingest must not add orphan objects: was {count1}, now {count2}"
        );

        let log = read_change_log(&store_root).expect("read log");
        assert_eq!(
            log.len(),
            1,
            "log must have exactly one entry after idempotent re-ingest"
        );
    }

    // -----------------------------------------------------------------------
    // Empty log returns empty vec
    // -----------------------------------------------------------------------

    #[test]
    fn empty_log_returns_empty() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let log = read_change_log(tmp.path()).expect("read_change_log");
        assert!(log.is_empty());
    }

    // -----------------------------------------------------------------------
    // Append + read back
    // -----------------------------------------------------------------------

    #[test]
    fn append_and_read_back() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store_root = tmp.path().to_path_buf();
        let obj_dir = store_root.join("objects");
        std::fs::create_dir_all(&obj_dir).expect("mkdir objects");
        let store = ObjectStore::open(&store_root).expect("open store");

        let iv = Hash::of(b"snap");
        let fact = make_fact("aabbcc", iv);

        let seq = append_change(&store, &store_root, &fact)
            .expect("append_change")
            .expect("should be Some for first append");

        assert_eq!(seq, 0);

        let entries = read_change_log(&store_root).expect("read after append");
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].seq, 0);
        assert_eq!(entries[0].change_id, fact.change_id);
    }

    // -----------------------------------------------------------------------
    // Idempotency: second append of same change_id returns None
    // -----------------------------------------------------------------------

    #[test]
    fn append_is_idempotent() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store_root = tmp.path().to_path_buf();
        let obj_dir = store_root.join("objects");
        std::fs::create_dir_all(&obj_dir).expect("mkdir objects");
        let store = ObjectStore::open(&store_root).expect("open store");

        let iv = Hash::of(b"snap");
        let fact = make_fact("deadbeef", iv);

        let first = append_change(&store, &store_root, &fact).expect("first append");
        assert!(first.is_some(), "first append should return Some(seq)");

        let second = append_change(&store, &store_root, &fact).expect("second append");
        assert!(
            second.is_none(),
            "second append of same change_id should return None"
        );

        let entries = read_change_log(&store_root).expect("read log");
        assert_eq!(entries.len(), 1, "log should have exactly one entry");
    }

    // -----------------------------------------------------------------------
    // Multiple facts appended in order
    // -----------------------------------------------------------------------

    #[test]
    fn multiple_appends_in_order() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store_root = tmp.path().to_path_buf();
        let obj_dir = store_root.join("objects");
        std::fs::create_dir_all(&obj_dir).expect("mkdir objects");
        let store = ObjectStore::open(&store_root).expect("open store");

        let iv = Hash::of(b"snap");
        let fact_a = make_fact("commit_a", iv);
        let fact_b = make_fact("commit_b", iv);
        let fact_c = make_fact("commit_c", iv);

        append_change(&store, &store_root, &fact_a).expect("append a");
        append_change(&store, &store_root, &fact_b).expect("append b");
        append_change(&store, &store_root, &fact_c).expect("append c");

        let entries = read_change_log(&store_root).expect("read log");
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].seq, 0);
        assert_eq!(entries[1].seq, 1);
        assert_eq!(entries[2].seq, 2);
        assert_eq!(entries[0].change_id, fact_a.change_id);
        assert_eq!(entries[1].change_id, fact_b.change_id);
        assert_eq!(entries[2].change_id, fact_c.change_id);
    }

    // -----------------------------------------------------------------------
    // load_change roundtrips
    // -----------------------------------------------------------------------

    #[test]
    fn load_change_roundtrips() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store_root = tmp.path().to_path_buf();
        let obj_dir = store_root.join("objects");
        std::fs::create_dir_all(&obj_dir).expect("mkdir objects");
        let store = ObjectStore::open(&store_root).expect("open store");

        let iv = Hash::of(b"snap");
        let fact = make_fact("abcdef01", iv);

        append_change(&store, &store_root, &fact).expect("append");

        let entries = read_change_log(&store_root).expect("read log");
        assert_eq!(entries.len(), 1);

        let loaded = load_change(&store, &entries[0]).expect("load_change");
        assert_eq!(loaded.change_id, fact.change_id);
        assert_eq!(loaded.commit, fact.commit);
        assert_eq!(loaded.files, fact.files);
    }

    // -----------------------------------------------------------------------
    // next_seq
    // -----------------------------------------------------------------------

    #[test]
    fn next_seq_empty_is_zero() {
        assert_eq!(next_seq(&[]), 0);
    }

    #[test]
    fn next_seq_after_entries() {
        let entries = vec![
            LogEntry {
                seq: 0,
                change_id: Hash::of(b"a"),
                blob: Hash::of(b"ba"),
            },
            LogEntry {
                seq: 1,
                change_id: Hash::of(b"b"),
                blob: Hash::of(b"bb"),
            },
        ];
        assert_eq!(next_seq(&entries), 2);
    }
}
