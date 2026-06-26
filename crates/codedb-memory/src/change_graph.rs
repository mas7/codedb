//! Build and persist the provenance change graph.
//!
//! [`build_change_graph`] iterates the store's change log in sequence order,
//! derives [`ChangedBy`] + [`SupersededBy`] edges per fact, and ingests each
//! fact's file-set into the [`StoredDecayed`] co-change backend.
//!
//! [`persist_change_graph`] / [`load_change_graph`] round-trip the graph to
//! `<store_root>/change_graph.bin` atomically (postcard + tmp+rename).

use std::collections::HashMap;
use std::path::Path;

use codedb_store::{commit::atomic_write, Hash, ObjectStore, StoreError};
use serde::{Deserialize, Serialize};

use crate::change_fact::{ChangeFact, ChangeId};
use crate::cochange::{ingest_change, CoChangeBackend, DecayedEntry, StoredDecayed};
use crate::edges::{derive_changed_by, ChangedBy, CoChange, MovedSource, SupersededBy, Target};
use crate::store_log::{load_change, read_change_log, MemoryError};
use crate::supersede::derive_supersession;

// ---------------------------------------------------------------------------
// ChangeGraph
// ---------------------------------------------------------------------------

/// The fully-derived provenance graph for a store.
///
/// Indexes support O(degree) lookups from phase-03 queries.
pub struct ChangeGraph {
    /// All [`ChangedBy`] edges derived from the change log.
    pub changed_by: Vec<ChangedBy>,
    /// All [`SupersededBy`] edges derived from the change log.
    pub superseded_by: Vec<SupersededBy>,
    /// All [`MovedSource`] records derived from file renames.
    pub moved: Vec<MovedSource>,
    /// Co-change statistics (stored-decayed backend).
    pub cochange: StoredDecayed,
    /// Index: target hash → indices into `changed_by`.
    pub changed_by_index: HashMap<Hash, Vec<usize>>,
    /// Index: old_change → indices into `superseded_by`.
    pub superseded_by_index: HashMap<ChangeId, Vec<usize>>,
}

impl ChangeGraph {
    /// Materialize co-change edges with positive weight, evaluated at `now`.
    ///
    /// Zero-weight pairs (e.g., mega-commit artifacts) are not emitted.
    /// `SURFACE_THRESHOLD` filtering (`weight >= 0.15`) is applied by the phase-04
    /// gate — callers receive all pairs with `weight > 0`.
    ///
    /// Output is sorted by `(a, b)` for deterministic ordering.
    ///
    /// Always emits [`codedb_resolve::Confidence::Probable`] (enforced by
    /// [`CoChange::new`]).
    #[must_use]
    pub fn cochange_edges(&self, now: i64) -> Vec<CoChange> {
        let mut edges: Vec<CoChange> = self
            .cochange
            .pairs()
            .into_iter()
            .filter_map(|(a, b)| {
                let w = self.cochange.weight(a, b, now);
                // Do not materialise zero-weight pairs.
                if w == 0.0 {
                    return None;
                }
                let s = self.cochange.support(a, b);
                let ls = self.cochange.last_seen(a, b);
                Some(CoChange::new(a, b, w, s, ls))
            })
            .collect();
        edges.sort_by_key(|e| (e.a, e.b));
        edges
    }

    /// Return the number of distinct co-change pairs recorded.
    #[must_use]
    pub fn cochange_pair_count(&self) -> usize {
        self.cochange.pairs().len()
    }
}

// ---------------------------------------------------------------------------
// build_change_graph
// ---------------------------------------------------------------------------

/// Build a [`ChangeGraph`] from all facts in the store.
///
/// Loads facts via the change log and sorts by sequence number before
/// processing.  Derives [`ChangedBy`] and [`SupersededBy`] edges and ingests
/// the file-sets into the co-change backend.
///
/// The `prior_of` map for supersession is updated **after** deriving edges for
/// each fact so that a symbol's own change is not its own prior.
///
/// # Errors
///
/// Returns [`MemoryError`] on store or log parse errors.
pub fn build_change_graph(os: &ObjectStore, store_root: &Path) -> Result<ChangeGraph, MemoryError> {
    let entries = read_change_log(store_root)?;
    let mut facts: Vec<ChangeFact> = Vec::with_capacity(entries.len());
    for entry in &entries {
        facts.push(load_change(os, entry)?);
    }

    // Sort by seq to ensure correct order regardless of log insertion order.
    facts.sort_by_key(|f| f.seq);

    build_from_facts(&facts)
}

/// Build a [`ChangeGraph`] from an already-loaded ordered slice of [`ChangeFact`]s.
///
/// The facts must be in ascending sequence order.
pub fn build_from_facts(facts: &[ChangeFact]) -> Result<ChangeGraph, MemoryError> {
    let mut changed_by: Vec<ChangedBy> = Vec::new();
    let mut superseded_by: Vec<SupersededBy> = Vec::new();
    let mut moved: Vec<MovedSource> = Vec::new();
    let mut cochange = StoredDecayed::new();
    let mut changed_by_index: HashMap<Hash, Vec<usize>> = HashMap::new();
    let mut superseded_by_index: HashMap<ChangeId, Vec<usize>> = HashMap::new();

    // Running map: symbol hash → latest change that touched it.
    let mut latest_per_symbol: HashMap<Hash, ChangeId> = HashMap::new();

    for fact in facts {
        // Derive ChangedBy edges.
        for cb in derive_changed_by(fact) {
            let idx = changed_by.len();
            let key = match &cb.target {
                Target::Symbol(h) | Target::File(h) => *h,
            };
            changed_by_index.entry(key).or_default().push(idx);
            changed_by.push(cb);
        }

        // Derive SupersededBy + MovedSource BEFORE updating latest_per_symbol.
        let (sups, movs) = derive_supersession(fact, &|sym| latest_per_symbol.get(&sym).copied());
        for sup in sups {
            let idx = superseded_by.len();
            superseded_by_index
                .entry(sup.old_change)
                .or_default()
                .push(idx);
            superseded_by.push(sup);
        }
        moved.extend(movs);

        // Update latest_per_symbol AFTER deriving supersession for this fact.
        for sc in &fact.symbols {
            latest_per_symbol.insert(sc.symbol, fact.change_id);
        }

        // Ingest file set into co-change backend.
        let file_vec: Vec<(Hash, u32)> = fact.files.iter().map(|fc| (fc.file, fc.churn)).collect();
        ingest_change(&mut cochange, &file_vec, fact.at);
    }

    Ok(ChangeGraph {
        changed_by,
        superseded_by,
        moved,
        cochange,
        changed_by_index,
        superseded_by_index,
    })
}

// ---------------------------------------------------------------------------
// Persistence
// ---------------------------------------------------------------------------

/// Serializable snapshot of a [`ChangeGraph`].
#[derive(Serialize, Deserialize)]
struct ChangeGraphBlob {
    changed_by: Vec<ChangedBy>,
    superseded_by: Vec<SupersededBy>,
    moved: Vec<MovedSource>,
    cochange_entries: Vec<((Hash, Hash), DecayedEntry)>,
}

/// Persist a [`ChangeGraph`] to `<store_root>/change_graph.bin` atomically.
///
/// Uses postcard serialization + tmp+rename (mirrors [`crate::store_log`]).
///
/// # Errors
///
/// Returns [`StoreError`] on serialization or I/O failure.
pub fn persist_change_graph(store_root: &Path, graph: &ChangeGraph) -> Result<(), StoreError> {
    // Sort entries by canonical pair key before serialising so that
    // `change_graph.bin` is byte-identical across process runs.
    let mut cochange_entries = graph.cochange.to_entries();
    cochange_entries.sort_by_key(|((a, b), _)| (*a, *b));
    let blob = ChangeGraphBlob {
        changed_by: graph.changed_by.clone(),
        superseded_by: graph.superseded_by.clone(),
        moved: graph.moved.clone(),
        cochange_entries,
    };
    let bytes = postcard::to_stdvec(&blob).map_err(|e| StoreError::Decode(e.to_string()))?;
    let dest = store_root.join("change_graph.bin");
    atomic_write(&dest, &bytes)
}

/// Load a previously-persisted [`ChangeGraph`] from `<store_root>/change_graph.bin`.
///
/// # Errors
///
/// Returns [`StoreError`] on I/O or deserialization failure.
pub fn load_change_graph(store_root: &Path) -> Result<ChangeGraph, StoreError> {
    let dest = store_root.join("change_graph.bin");
    let bytes = std::fs::read(&dest).map_err(|e| StoreError::Io {
        path: dest.clone(),
        source: e,
    })?;
    let blob: ChangeGraphBlob =
        postcard::from_bytes(&bytes).map_err(|e| StoreError::Decode(e.to_string()))?;

    let mut changed_by_index: HashMap<Hash, Vec<usize>> = HashMap::new();
    let mut superseded_by_index: HashMap<ChangeId, Vec<usize>> = HashMap::new();

    for (idx, cb) in blob.changed_by.iter().enumerate() {
        let key = match &cb.target {
            Target::Symbol(h) | Target::File(h) => *h,
        };
        changed_by_index.entry(key).or_default().push(idx);
    }
    for (idx, sup) in blob.superseded_by.iter().enumerate() {
        superseded_by_index
            .entry(sup.old_change)
            .or_default()
            .push(idx);
    }

    Ok(ChangeGraph {
        changed_by: blob.changed_by,
        superseded_by: blob.superseded_by,
        moved: blob.moved,
        cochange: StoredDecayed::from_entries(blob.cochange_entries),
        changed_by_index,
        superseded_by_index,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change_fact::{
        ChangeFact, FileChange, FileOp, Provenance, SymbolChange, SymbolChangeKind,
    };
    use codedb_resolve::Confidence;
    use codedb_store::Hash;

    fn h(seed: &[u8]) -> Hash {
        Hash::of(seed)
    }

    fn make_fact(
        symbols: Vec<SymbolChange>,
        files: Vec<FileChange>,
        seq: u64,
        at: i64,
        commit_str: &str,
    ) -> ChangeFact {
        let diff_blob = Hash::of(commit_str.as_bytes());
        let input_version = Hash::of(b"snap");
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
            at,
            seq,
            files,
            symbols,
            diff_blob,
            input_version,
            reason: None,
            provenance: Provenance::Observed,
        }
    }

    fn sym(hash: Hash, kind: SymbolChangeKind) -> SymbolChange {
        SymbolChange {
            symbol: hash,
            name_path: "crate::foo".into(),
            kind,
            confidence: Confidence::Exact,
        }
    }

    fn file(hash: Hash, path: &str) -> FileChange {
        FileChange {
            file: hash,
            path: path.into(),
            op: FileOp::Modified,
            hunks: vec![],
            churn: 5,
        }
    }

    // ---- 3-fact scenario: BodyModified then SignatureModified ----

    #[test]
    fn body_then_signature_yields_one_superseded_by() {
        let sym_hash = h(b"fn_foo");
        let file_hash = h(b"src/lib.rs");

        // fact0: introduces the symbol (Added).
        let fact0 = make_fact(
            vec![sym(sym_hash, SymbolChangeKind::Added)],
            vec![file(file_hash, "src/lib.rs")],
            0,
            1000,
            "commit-0",
        );

        // fact1: body-only change — no supersession.
        let fact1 = make_fact(
            vec![sym(sym_hash, SymbolChangeKind::BodyModified)],
            vec![file(file_hash, "src/lib.rs")],
            1,
            2000,
            "commit-1",
        );

        // fact2: signature change — supersedes fact1 (the most-recent prior).
        let fact2 = make_fact(
            vec![sym(sym_hash, SymbolChangeKind::SignatureModified)],
            vec![file(file_hash, "src/lib.rs")],
            2,
            3000,
            "commit-2",
        );

        let graph = build_from_facts(&[fact0.clone(), fact1.clone(), fact2.clone()])
            .expect("build_from_facts");

        // Exactly one SupersededBy: the signature change supersedes fact1.
        assert_eq!(
            graph.superseded_by.len(),
            1,
            "expected exactly one SupersededBy"
        );
        assert_eq!(graph.superseded_by[0].old_change, fact1.change_id);
        assert_eq!(graph.superseded_by[0].new_change, fact2.change_id);
        assert_eq!(
            graph.superseded_by[0].kind,
            SymbolChangeKind::SignatureModified
        );

        // ChangedBy count: 3 facts × (1 symbol + 1 file) = 6.
        assert_eq!(graph.changed_by.len(), 6);
    }

    // ---- co-change: two files appearing together twice ----

    #[test]
    fn cochange_pair_accumulates_support() {
        let fa = h(b"file_a");
        let fb = h(b"file_b");
        let now = 1_000_000_i64;

        let fact0 = make_fact(
            vec![],
            vec![file(fa, "src/a.rs"), file(fb, "src/b.rs")],
            0,
            100_000,
            "commit-a",
        );
        let fact1 = make_fact(
            vec![],
            vec![file(fa, "src/a.rs"), file(fb, "src/b.rs")],
            1,
            200_000,
            "commit-b",
        );

        let graph = build_from_facts(&[fact0, fact1]).expect("build_from_facts");
        assert_eq!(graph.cochange.support(fa, fb), 2);
        assert!(graph.cochange.weight(fa, fb, now) > 0.0);
    }

    // ---- persist → load round-trip ----

    #[test]
    fn persist_load_roundtrip() {
        let sym_hash = h(b"sym");
        let file_hash = h(b"file");
        let fact = make_fact(
            vec![sym(sym_hash, SymbolChangeKind::BodyModified)],
            vec![file(file_hash, "src/lib.rs")],
            0,
            1000,
            "commit-rt",
        );

        let graph = build_from_facts(&[fact]).expect("build_from_facts");

        let tmp = tempfile::tempdir().expect("tempdir");
        persist_change_graph(tmp.path(), &graph).expect("persist");
        let loaded = load_change_graph(tmp.path()).expect("load");

        assert_eq!(loaded.changed_by.len(), graph.changed_by.len());
        assert_eq!(loaded.superseded_by.len(), graph.superseded_by.len());
        assert_eq!(loaded.cochange_pair_count(), graph.cochange_pair_count());

        // Indexes rebuilt correctly.
        assert!(loaded.changed_by_index.contains_key(&sym_hash));
        assert!(loaded.changed_by_index.contains_key(&file_hash));
    }

    // ---- rebuild is deterministic ----

    #[test]
    fn rebuild_is_deterministic() {
        let fa = h(b"f_a");
        let fb = h(b"f_b");
        let fact = make_fact(
            vec![],
            vec![file(fa, "a.rs"), file(fb, "b.rs")],
            0,
            500_000,
            "commit-det",
        );

        let g1 = build_from_facts(std::slice::from_ref(&fact)).expect("build 1");
        let g2 = build_from_facts(std::slice::from_ref(&fact)).expect("build 2");

        assert_eq!(g1.cochange.support(fa, fb), g2.cochange.support(fa, fb));
        let now = 1_000_000_i64;
        let w1 = g1.cochange.weight(fa, fb, now);
        let w2 = g2.cochange.weight(fa, fb, now);
        assert!((w1 - w2).abs() < 1e-6, "rebuild must be deterministic");
    }

    // ---- persist bytes are deterministic across builds ----

    #[test]
    fn persist_bytes_are_deterministic_across_builds() {
        // Verify that change_graph.bin is byte-identical across two builds from the
        // same facts. Without sorted serialisation the HashMap iteration order
        // differs across process runs, producing non-identical byte sequences.
        let fa = h(b"det_fa");
        let fb = h(b"det_fb");
        let fc = h(b"det_fc");

        let fact = make_fact(
            vec![],
            vec![file(fa, "a.rs"), file(fb, "b.rs"), file(fc, "c.rs")],
            0,
            1000,
            "commit-det-persist",
        );

        let g1 = build_from_facts(std::slice::from_ref(&fact)).expect("build 1");
        let g2 = build_from_facts(std::slice::from_ref(&fact)).expect("build 2");

        let tmp1 = tempfile::tempdir().expect("tmpdir 1");
        let tmp2 = tempfile::tempdir().expect("tmpdir 2");

        persist_change_graph(tmp1.path(), &g1).expect("persist 1");
        persist_change_graph(tmp2.path(), &g2).expect("persist 2");

        let bytes1 = std::fs::read(tmp1.path().join("change_graph.bin")).expect("read bytes 1");
        let bytes2 = std::fs::read(tmp2.path().join("change_graph.bin")).expect("read bytes 2");

        assert_eq!(
            bytes1, bytes2,
            "change_graph.bin must be byte-identical across builds of the same facts"
        );
    }
}
