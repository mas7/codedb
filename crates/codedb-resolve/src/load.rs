//! Load Phase-02 facts from a published snapshot into in-memory tables with
//! lookup indexes for use during relationship resolution.

use std::collections::HashMap;

use codedb_extract::facts::{ImportFact, RangeFact, RefOccurrenceFact, SymbolFact};
use codedb_store::{FactKind, Hash, Manifest, ObjectStore, Snapshot, StoreError};

/// All Phase-02 facts of one snapshot, with lookup indexes for resolution.
pub struct Loaded {
    /// All symbol facts extracted from the snapshot.
    pub symbols: Vec<SymbolFact>,
    /// All import facts extracted from the snapshot.
    pub imports: Vec<ImportFact>,
    /// All unresolved reference occurrence facts extracted from the snapshot.
    pub refs: Vec<RefOccurrenceFact>,
    /// All range facts extracted from the snapshot.
    pub ranges: Vec<RangeFact>,
    /// The snapshot root hash these facts were loaded from (honesty stamp for edges).
    pub root: Hash,
    sym_by_id: HashMap<Hash, usize>,
    by_name_path: HashMap<String, Vec<usize>>,
    range_by_id: HashMap<Hash, usize>,
}

impl Loaded {
    /// Construct a `Loaded` directly from pre-built fact vectors and a root hash.
    ///
    /// This is the symmetric counterpart to [`load_snapshot`]: it accepts the
    /// four fact vectors and the snapshot root hash, builds the private lookup
    /// indexes (`sym_by_id`, `by_name_path`, `range_by_id`), and returns a
    /// fully-initialized `Loaded`.
    ///
    /// Typical use: the overlay's incremental re-resolution path assembles an
    /// updated fact set from the base snapshot plus overlay deltas and hands it
    /// to the resolver without going through the object store.
    #[must_use]
    pub fn from_parts(
        symbols: Vec<SymbolFact>,
        imports: Vec<ImportFact>,
        refs: Vec<RefOccurrenceFact>,
        ranges: Vec<RangeFact>,
        root: Hash,
    ) -> Self {
        let mut sym_by_id = HashMap::new();
        let mut by_name_path: HashMap<String, Vec<usize>> = HashMap::new();
        for (i, s) in symbols.iter().enumerate() {
            sym_by_id.insert(s.id, i);
            by_name_path.entry(s.name_path.clone()).or_default().push(i);
        }

        let mut range_by_id = HashMap::new();
        for (i, r) in ranges.iter().enumerate() {
            range_by_id.insert(r.id, i);
        }

        Self {
            symbols,
            imports,
            refs,
            ranges,
            root,
            sym_by_id,
            by_name_path,
            range_by_id,
        }
    }

    /// Look up a symbol by its logical id.
    #[must_use]
    pub fn symbol(&self, id: Hash) -> Option<&SymbolFact> {
        self.sym_by_id.get(&id).map(|&i| &self.symbols[i])
    }

    /// Return all symbols whose `name_path` equals `name_path` (for resolution).
    #[must_use]
    pub fn symbols_for_name_path(&self, name_path: &str) -> Vec<&SymbolFact> {
        self.by_name_path
            .get(name_path)
            .map(|v| v.iter().map(|&i| &self.symbols[i]).collect())
            .unwrap_or_default()
    }

    /// Look up a range fact by its logical id.
    #[must_use]
    pub fn range(&self, id: Hash) -> Option<&RangeFact> {
        self.range_by_id.get(&id).map(|&i| &self.ranges[i])
    }
}

/// Load every Phase-02 fact from the snapshot rooted at `root`.
///
/// Reads the manifest object at `root`, opens the associated snapshot, and
/// scans all `Symbol`, `Import`, `RefOccurrence`, and `Range` facts into
/// in-memory `Vec`s, building lookup indexes for symbol-by-id, symbol-by-name-path,
/// and range-by-id.
///
/// # Errors
///
/// Returns [`StoreError`] if the manifest or any segment object cannot be read,
/// or if a fact payload cannot be decoded.
pub fn load_snapshot(os: &ObjectStore, root: Hash) -> Result<Loaded, StoreError> {
    let manifest = Manifest::decode(&os.get(root)?)?;
    let snap = Snapshot::new(os, manifest);

    let mut symbols = Vec::new();
    for raw in snap.scan_kind(FactKind::Symbol)? {
        symbols.push(SymbolFact::from_raw(&raw)?);
    }

    let mut imports = Vec::new();
    for raw in snap.scan_kind(FactKind::Import)? {
        imports.push(ImportFact::from_raw(&raw)?);
    }

    let mut refs = Vec::new();
    for raw in snap.scan_kind(FactKind::RefOccurrence)? {
        refs.push(RefOccurrenceFact::from_raw(&raw)?);
    }

    let mut ranges = Vec::new();
    for raw in snap.scan_kind(FactKind::Range)? {
        ranges.push(RangeFact::from_raw(&raw)?);
    }

    let mut sym_by_id = HashMap::new();
    let mut by_name_path: HashMap<String, Vec<usize>> = HashMap::new();
    for (i, s) in symbols.iter().enumerate() {
        sym_by_id.insert(s.id, i);
        by_name_path.entry(s.name_path.clone()).or_default().push(i);
    }

    let mut range_by_id = HashMap::new();
    for (i, r) in ranges.iter().enumerate() {
        range_by_id.insert(r.id, i);
    }

    Ok(Loaded {
        symbols,
        imports,
        refs,
        ranges,
        root,
        sym_by_id,
        by_name_path,
        range_by_id,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    fn git(repo: &std::path::Path, args: &[&str]) {
        assert!(Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .unwrap()
            .success());
    }

    #[test]
    fn loads_symbols_imports_refs_from_snapshot() {
        let tmp = tempfile::tempdir().unwrap();
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(repo.join("src/lib.rs"), b"pub mod net;\n").unwrap();
        std::fs::write(
            repo.join("src/net.rs"),
            b"use std::time::Duration;\npub struct Client { pub timeout: Duration }\nimpl Client { pub fn connect(&self) -> bool { decode() } }\nfn decode() -> bool { true }\n",
        )
        .unwrap();
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@e.com"]);
        git(&repo, &["config", "user.name", "T"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "i"]);

        let store = tmp.path().join("store");
        let (root, _) = codedb_extract::extract_commit(&repo, "HEAD", &store).unwrap();

        let os = codedb_store::ObjectStore::open(&store).unwrap();
        let loaded = load_snapshot(&os, root).unwrap();

        assert!(!loaded.symbols.is_empty(), "symbols loaded");
        assert!(!loaded.imports.is_empty(), "imports loaded");
        assert!(!loaded.refs.is_empty(), "refs loaded");
        // name_path index resolves a known symbol
        assert!(
            !loaded
                .symbols_for_name_path("crate::net::decode")
                .is_empty(),
            "decode resolvable"
        );
        // a symbol's def_range resolves through the range index
        let some = &loaded.symbols[0];
        assert!(loaded.range(some.def_range).is_some(), "def_range present");
    }
}
