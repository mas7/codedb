//! The read substrate for phase-03 queries.
//!
//! [`MemoryView`] loads the full change log and the pre-built change graph
//! into memory in one pass, providing O(1) lookups for the phase-03 query
//! functions ([`crate::queries`]).
//!
//! The graph must have been persisted via
//! [`crate::change_graph::persist_change_graph`] before calling
//! [`load_memory_view`].

use std::collections::BTreeMap;
use std::path::Path;

use codedb_store::ObjectStore;

use crate::change_fact::{ChangeFact, ChangeId};
use crate::change_graph::{load_change_graph, ChangeGraph};
use crate::edges::Target;
use crate::store_log::{load_change, read_change_log, MemoryError};

// ---------------------------------------------------------------------------
// MemoryView
// ---------------------------------------------------------------------------

/// The fully-loaded read substrate for phase-03 queries.
///
/// Load once with [`load_memory_view`]; all query functions accept an immutable
/// reference so they can be called concurrently.
pub struct MemoryView {
    /// The derived provenance graph (ChangedBy / SupersededBy / CoChange).
    pub graph: ChangeGraph,
    /// All change facts keyed by content-addressed id.
    pub facts: BTreeMap<ChangeId, ChangeFact>,
    /// Change ids in ascending sequence order.
    pub by_seq: Vec<ChangeId>,
}

impl MemoryView {
    /// Retrieve a [`ChangeFact`] by its content-addressed id.
    #[must_use]
    pub fn fact(&self, id: &ChangeId) -> Option<&ChangeFact> {
        self.facts.get(id)
    }

    /// Return the sequence number of a change, or `None` if not found.
    #[must_use]
    pub fn seq_of(&self, id: &ChangeId) -> Option<u64> {
        self.facts.get(id).map(|f| f.seq)
    }

    /// Return all [`ChangeFact`]s that touched the given [`Target`], sorted
    /// by ascending sequence number.
    ///
    /// Uses the O(degree) `changed_by_index` from the [`ChangeGraph`].
    #[must_use]
    pub fn changes_for_target(&self, target: &Target) -> Vec<&ChangeFact> {
        let key = match target {
            Target::Symbol(h) | Target::File(h) => h,
        };
        let indices = match self.graph.changed_by_index.get(key) {
            Some(v) => v,
            None => return vec![],
        };
        let mut facts: Vec<&ChangeFact> = indices
            .iter()
            .filter_map(|&i| {
                let cb = &self.graph.changed_by[i];
                // Exact match guard: both Symbol and File hash to the same key.
                if cb.target == *target {
                    self.facts.get(&cb.change)
                } else {
                    None
                }
            })
            .collect();
        facts.sort_by_key(|f| f.seq);
        facts
    }
}

// ---------------------------------------------------------------------------
// load_memory_view
// ---------------------------------------------------------------------------

/// Load the full [`MemoryView`] from a store.
///
/// Reads the change log, deserialises every [`ChangeFact`], and loads the
/// pre-built change graph from `<store_root>/change_graph.bin`.
///
/// # Errors
///
/// Returns [`MemoryError`] on I/O, log-parse, or graph-load failure.
pub fn load_memory_view(os: &ObjectStore, store_root: &Path) -> Result<MemoryView, MemoryError> {
    let entries = read_change_log(store_root)?;

    let mut facts: BTreeMap<ChangeId, ChangeFact> = BTreeMap::new();
    let mut id_seq: Vec<(u64, ChangeId)> = Vec::with_capacity(entries.len());

    for entry in &entries {
        let fact = load_change(os, entry)?;
        id_seq.push((fact.seq, fact.change_id));
        facts.insert(fact.change_id, fact);
    }

    // Sort by seq ascending.
    id_seq.sort_by_key(|(seq, _)| *seq);
    let by_seq: Vec<ChangeId> = id_seq.into_iter().map(|(_, id)| id).collect();

    let graph = load_change_graph(store_root)?;

    Ok(MemoryView {
        graph,
        facts,
        by_seq,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change_fact::{FileChange, FileOp, Provenance, SymbolChange, SymbolChangeKind};
    use crate::change_graph::{build_from_facts, persist_change_graph};
    use crate::store_log::append_change;
    use codedb_resolve::Confidence;
    use codedb_store::{Hash, ObjectStore};

    fn h(seed: &[u8]) -> Hash {
        Hash::of(seed)
    }

    fn make_fact(
        sym_hash: Hash,
        file_hash: Hash,
        path: &str,
        seq: u64,
        commit_str: &str,
    ) -> ChangeFact {
        let diff_blob = Hash::of(commit_str.as_bytes());
        let input_version = Hash::of(b"snap");
        let files = vec![FileChange {
            file: file_hash,
            path: path.to_owned(),
            op: FileOp::Modified,
            hunks: vec![],
            churn: 0,
        }];
        let symbols = vec![SymbolChange {
            symbol: sym_hash,
            name_path: "crate::foo".into(),
            kind: SymbolChangeKind::BodyModified,
            confidence: Confidence::Exact,
        }];
        let change_id = ChangeFact::compute_change_id(
            &[],
            &Some(commit_str.to_owned()),
            &input_version,
            &files,
            &symbols,
            &diff_blob,
        );
        ChangeFact {
            change_id,
            parents: vec![],
            commit: Some(commit_str.to_owned()),
            at: seq as i64 * 1000,
            seq,
            files,
            symbols,
            diff_blob,
            input_version,
            reason: None,
            provenance: Provenance::Observed,
        }
    }

    fn setup_store(facts: &[ChangeFact]) -> (tempfile::TempDir, ObjectStore) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let store_root = tmp.path().to_path_buf();
        std::fs::create_dir_all(store_root.join("objects")).expect("mkdir objects");
        let os = ObjectStore::open(&store_root).expect("open store");

        for fact in facts {
            append_change(&os, &store_root, fact)
                .expect("append_change")
                .expect("expected Some(seq) for new fact");
        }

        // Build + persist the change graph.
        let graph = build_from_facts(facts).expect("build_from_facts");
        persist_change_graph(&store_root, &graph).expect("persist_change_graph");

        (tmp, os)
    }

    // ---- Task 0: load round-trips ----

    #[test]
    fn load_memory_view_round_trips() {
        let sym = h(b"sym");
        let file = h(b"file");
        let fact0 = make_fact(sym, file, "src/lib.rs", 0, "commit-0");
        let fact1 = make_fact(sym, file, "src/lib.rs", 1, "commit-1");

        let (tmp, os) = setup_store(&[fact0.clone(), fact1.clone()]);
        let view = load_memory_view(&os, tmp.path()).expect("load_memory_view");

        assert_eq!(view.facts.len(), 2);
        assert!(view.fact(&fact0.change_id).is_some());
        assert!(view.fact(&fact1.change_id).is_some());
    }

    #[test]
    fn by_seq_is_ascending() {
        let sym = h(b"sym");
        let file = h(b"file");
        // Append in reverse seq order to test sort.
        let fact1 = make_fact(sym, file, "src/lib.rs", 1, "commit-1");
        let fact0 = make_fact(sym, file, "src/lib.rs", 0, "commit-0");

        let (tmp, os) = setup_store(&[fact1.clone(), fact0.clone()]);
        let view = load_memory_view(&os, tmp.path()).expect("load_memory_view");

        assert_eq!(view.by_seq.len(), 2);
        let seq0 = view.seq_of(&view.by_seq[0]).expect("seq 0");
        let seq1 = view.seq_of(&view.by_seq[1]).expect("seq 1");
        assert!(
            seq0 <= seq1,
            "by_seq must be ascending: got seq {seq0} then {seq1}"
        );
    }

    #[test]
    fn fact_and_seq_of_resolve() {
        let sym = h(b"sym");
        let file = h(b"file");
        let fact = make_fact(sym, file, "src/lib.rs", 7, "commit-seq7");

        let (tmp, os) = setup_store(std::slice::from_ref(&fact));
        let view = load_memory_view(&os, tmp.path()).expect("load_memory_view");

        assert_eq!(view.fact(&fact.change_id).map(|f| f.seq), Some(7));
        assert_eq!(view.seq_of(&fact.change_id), Some(7));
        assert!(view.fact(&Hash::of(b"not-present")).is_none());
        assert!(view.seq_of(&Hash::of(b"not-present")).is_none());
    }

    #[test]
    fn changes_for_target_returns_sorted_facts() {
        let sym = h(b"sym");
        let file = h(b"file");
        let fact0 = make_fact(sym, file, "src/lib.rs", 0, "commit-A");
        let fact1 = make_fact(sym, file, "src/lib.rs", 1, "commit-B");
        let fact2 = make_fact(sym, file, "src/lib.rs", 2, "commit-C");

        let (tmp, os) = setup_store(&[fact0.clone(), fact1.clone(), fact2.clone()]);
        let view = load_memory_view(&os, tmp.path()).expect("load_memory_view");

        let target = Target::File(file);
        let result = view.changes_for_target(&target);
        assert_eq!(result.len(), 3);
        assert!(
            result.windows(2).all(|w| w[0].seq <= w[1].seq),
            "changes_for_target must be ascending by seq"
        );
    }
}
