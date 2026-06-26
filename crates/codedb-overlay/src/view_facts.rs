//! View-facts queries: file-owned facts and the cross-file incident set.
//!
//! Two entry points are provided:
//!
//! - [`file_owned`] — returns the logical ids of every fact whose owning file
//!   equals the given path.
//! - [`cross_file_incident`] — returns the cross-file edges and external
//!   reference-occurrence ids that an edit to `path` can change.

use codedb_query::index::Indexes;
use codedb_resolve::Endpoint;
use codedb_store::Hash;
use codedb_view::version::RepoPath;

// ---------------------------------------------------------------------------
// FileOwned
// ---------------------------------------------------------------------------

/// All facts whose owning file is the given path.
///
/// Every `Hash` in the collections is the logical id of the corresponding
/// fact.  The sets are disjoint — a fact id appears in at most one field.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct FileOwned {
    /// Logical ids of all [`SymbolFact`]s defined in this file.
    ///
    /// [`SymbolFact`]: codedb_extract::facts::SymbolFact
    pub symbols: Vec<Hash>,
    /// Logical ids of all [`RangeEntry`] range-entries keyed to this file.
    ///
    /// [`RangeEntry`]: codedb_query::index::RangeEntry
    pub ranges: Vec<Hash>,
    /// Logical ids of all [`ImportFact`]s whose enclosing file is this file.
    ///
    /// [`ImportFact`]: codedb_extract::facts::ImportFact
    pub imports: Vec<Hash>,
    /// Logical ids of all [`RefOccurrenceFact`]s whose enclosing file is this
    /// file.
    ///
    /// [`RefOccurrenceFact`]: codedb_extract::facts::RefOccurrenceFact
    pub refs: Vec<Hash>,
    /// Logical ids of all edges (via their [`edge_id`]) where **both** the
    /// source and the destination resolve to symbols or files that live in
    /// this file.
    ///
    /// [`edge_id`]: codedb_query::index::EdgeRef::edge_id
    pub intra_edges: Vec<Hash>,
}

// ---------------------------------------------------------------------------
// Incident
// ---------------------------------------------------------------------------

/// Cross-file facts that an edit to a file can change.
///
/// The affected set consists of:
///
/// - Edges that cross the file boundary in either direction.
/// - External [`RefOccurrenceFact`] ids in other files whose reference text
///   matches a name currently defined by `path` (name-dependency closure).
///
/// [`RefOccurrenceFact`]: codedb_extract::facts::RefOccurrenceFact
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Incident {
    /// Logical ids of edges that cross the file boundary — either their
    /// source is in `path` and their destination is in another file, or their
    /// destination is in `path` and their source is in another file.
    pub edges: Vec<Hash>,
    /// Logical ids of [`RefOccurrenceFact`]s in files other than `path` whose
    /// reference text (`.text` field) matches the short name of a symbol
    /// currently defined by `path`.
    ///
    /// These are the "old-side" name-dependency closure hits: if `path`
    /// changes or renames a symbol, these ref-occurrences in other files may
    /// need to be re-resolved.
    ///
    /// [`RefOccurrenceFact`]: codedb_extract::facts::RefOccurrenceFact
    pub external_refs: Vec<Hash>,
}

// ---------------------------------------------------------------------------
// file_owned
// ---------------------------------------------------------------------------

/// Return all facts whose owning file is `path`.
///
/// If `path` is not in the snapshot, returns an empty [`FileOwned`].
///
/// # Complexity
///
/// Linear in the number of symbols, imports, ref-occurrences, and edges
/// keyed to the resolved file id.
#[must_use]
pub fn file_owned(ix: &Indexes, path: &RepoPath) -> FileOwned {
    // Resolve the string path to a file-id Hash.
    let file_id = match ix.path_to_file.get(path.as_str()) {
        Some(id) => *id,
        None => return FileOwned::default(),
    };

    // Collect symbol ids.
    let symbols: Vec<Hash> = ix
        .symbols
        .values()
        .filter(|s| s.file == file_id)
        .map(|s| s.id)
        .collect();

    // Collect range entry symbol-hashes (each RangeEntry.symbol is a symbol id,
    // but the range itself is identified by its position; we expose the
    // symbol ids here as the range-fact proxy since Indexes carries RangeEntry
    // rather than raw RangeFact ids).
    let ranges: Vec<Hash> = ix
        .ranges_by_file
        .get(&file_id)
        .map(|entries| entries.iter().map(|e| e.symbol).collect())
        .unwrap_or_default();

    // Collect import ids.
    let imports: Vec<Hash> = ix
        .imports
        .iter()
        .filter(|imp| imp.file == file_id)
        .map(|imp| imp.id)
        .collect();

    // Collect ref-occurrence ids.
    let refs: Vec<Hash> = ix
        .refs
        .iter()
        .filter(|r| r.file == file_id)
        .map(|r| r.id)
        .collect();

    // Build a set of all local hashes for the intra-edge check: the file id,
    // all symbol ids, and all ref-occurrence ids owned by this file.
    let local_hashes: std::collections::HashSet<Hash> = symbols
        .iter()
        .copied()
        .chain([file_id])
        .chain(ix.refs.iter().filter(|r| r.file == file_id).map(|r| r.id))
        .collect();

    // Collect intra-file edges: edges where BOTH endpoints resolve to
    // symbols, files, or ref-occurrences within this file.
    let mut intra_edge_ids: std::collections::HashSet<Hash> = std::collections::HashSet::new();
    for (src_hash, edge_refs) in &ix.edges_out {
        if !local_hashes.contains(src_hash) {
            continue;
        }
        for er in edge_refs {
            let dst_local = match &er.other {
                Endpoint::Symbol(h) | Endpoint::File(h) | Endpoint::RefOccurrence(h) => {
                    local_hashes.contains(h)
                }
                Endpoint::External { .. } | Endpoint::Opaque => false,
            };
            if dst_local {
                intra_edge_ids.insert(er.edge_id);
            }
        }
    }
    let intra_edges: Vec<Hash> = intra_edge_ids.into_iter().collect();

    FileOwned {
        symbols,
        ranges,
        imports,
        refs,
        intra_edges,
    }
}

// ---------------------------------------------------------------------------
// cross_file_incident
// ---------------------------------------------------------------------------

/// Return cross-file facts that an edit to `path` can change.
///
/// Computes:
///
/// (a) Edges whose source endpoint is a symbol or file in `path` but whose
///     destination is in a **different** file.
///
/// (b) Edges whose destination endpoint is a symbol or file in `path` but
///     whose source is in a **different** file.
///
/// (c) Name-dependency closure (old side): [`RefOccurrenceFact`] ids in
///     files other than `path` whose `.text` matches a short name currently
///     defined in `path`.
///
/// If `path` is not in the snapshot, returns an empty [`Incident`].
///
/// [`RefOccurrenceFact`]: codedb_extract::facts::RefOccurrenceFact
#[must_use]
pub fn cross_file_incident(ix: &Indexes, path: &RepoPath) -> Incident {
    let file_id = match ix.path_to_file.get(path.as_str()) {
        Some(id) => *id,
        None => return Incident::default(),
    };

    // Build a set of hashes that belong to `path`: the file id itself, all
    // symbol ids, and all ref-occurrence ids defined in this file.
    let local_hashes: std::collections::HashSet<Hash> = ix
        .symbols
        .values()
        .filter(|s| s.file == file_id)
        .map(|s| s.id)
        .chain([file_id])
        .chain(ix.refs.iter().filter(|r| r.file == file_id).map(|r| r.id))
        .collect();

    // Helper: resolve an endpoint to its hash (if local).
    let endpoint_hash = |ep: &Endpoint| -> Option<Hash> {
        match ep {
            Endpoint::Symbol(h) | Endpoint::File(h) | Endpoint::RefOccurrence(h) => Some(*h),
            Endpoint::External { .. } | Endpoint::Opaque => None,
        }
    };

    // Precompute a ref-id → file map once (O(refs)).  The `hash_file` closure
    // below is invoked per incident endpoint, so a linear `ix.refs.iter().find`
    // there made `cross_file_incident` O(edges × refs) — quadratic on hub files
    // with many incident edges.
    let ref_file: std::collections::HashMap<Hash, Hash> =
        ix.refs.iter().map(|r| (r.id, r.file)).collect();

    // Determine which file a hash belongs to.
    // A hash can be a file id, a symbol id, or a ref-occurrence id.
    let hash_file = |h: Hash| -> Option<Hash> {
        if h == file_id {
            return Some(file_id);
        }
        if let Some(sym) = ix.symbols.get(&h) {
            return Some(sym.file);
        }
        // RefOccurrence endpoints: O(1) lookup in the precomputed map.
        ref_file.get(&h).copied()
    };

    let mut edge_ids: std::collections::HashSet<Hash> = std::collections::HashSet::new();

    // (a) Out-edges from local hashes whose destination is in a different file.
    for local_hash in &local_hashes {
        if let Some(out_edges) = ix.edges_out.get(local_hash) {
            for er in out_edges {
                let dst_foreign = match endpoint_hash(&er.other) {
                    Some(h) => {
                        let dst_file = hash_file(h);
                        dst_file != Some(file_id)
                    }
                    None => true, // External / Opaque endpoints are always "foreign"
                };
                if dst_foreign {
                    edge_ids.insert(er.edge_id);
                }
            }
        }
    }

    // (b) In-edges into local hashes whose source is in a different file.
    for local_hash in &local_hashes {
        if let Some(in_edges) = ix.edges_in.get(local_hash) {
            for er in in_edges {
                let src_foreign = match endpoint_hash(&er.other) {
                    Some(h) => {
                        let src_file = hash_file(h);
                        src_file != Some(file_id)
                    }
                    None => true,
                };
                if src_foreign {
                    edge_ids.insert(er.edge_id);
                }
            }
        }
    }

    // (c) Name-dependency closure: collect short names of symbols in `path`,
    // then find ref-occurrences in OTHER files whose .text matches any of
    // those names.
    let defined_names: std::collections::HashSet<&str> = ix
        .symbols
        .values()
        .filter(|s| s.file == file_id)
        .map(|s| s.name.as_str())
        .collect();

    let external_refs: Vec<Hash> = if defined_names.is_empty() {
        Vec::new()
    } else {
        ix.refs
            .iter()
            .filter(|r| r.file != file_id && defined_names.contains(r.text.as_str()))
            .map(|r| r.id)
            .collect()
    };

    Incident {
        edges: edge_ids.into_iter().collect(),
        external_refs,
    }
}
