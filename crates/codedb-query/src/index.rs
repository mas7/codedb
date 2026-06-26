//! In-memory indexes built from snapshot facts for fast query evaluation.

use std::cmp::Reverse;
use std::collections::HashMap;

use codedb_extract::facts::{FileFact, ImportFact, RangeFact, RefOccurrenceFact, SymbolFact};
use codedb_resolve::{Confidence, EdgeKind, Endpoint};
use codedb_store::{FactKind, Hash, Manifest, ObjectStore, Snapshot, StoreError};

// ---------------------------------------------------------------------------
// RangeEntry
// ---------------------------------------------------------------------------

/// A symbol's positional entry within a file's range index.
#[derive(Clone, Debug)]
pub struct RangeEntry {
    /// Inclusive start byte offset of the symbol's full definition.
    pub start: u32,
    /// Exclusive end byte offset of the symbol's full definition.
    pub end: u32,
    /// The logical id of the symbol fact.
    pub symbol: Hash,
    /// Number of ancestor symbols in the `parent` chain (0 = top-level).
    pub depth: u32,
}

// ---------------------------------------------------------------------------
// EdgeRef
// ---------------------------------------------------------------------------

/// A lightweight reference to an edge as seen from one endpoint.
#[derive(Clone, Debug)]
pub struct EdgeRef {
    /// The relationship kind.
    pub kind: EdgeKind,
    /// The other endpoint of the edge (source when stored in `edges_in`, destination when stored in `edges_out`).
    pub other: Endpoint,
    /// Confidence of this edge.
    pub confidence: Confidence,
    /// The logical id of the originating edge fact.
    pub edge_id: Hash,
}

/// Returns a stable sort key for an [`EdgeKind`] by its declaration order.
fn edge_kind_ord(k: &EdgeKind) -> u8 {
    match k {
        EdgeKind::Defines => 0,
        EdgeKind::ModuleContains => 1,
        EdgeKind::Imports => 2,
        EdgeKind::References => 3,
        EdgeKind::Calls => 4,
        EdgeKind::ImplementsTrait => 5,
        EdgeKind::TestsCovers => 6,
    }
}

// ---------------------------------------------------------------------------
// Indexes
// ---------------------------------------------------------------------------

/// All in-memory indexes derived from one snapshot root.
pub struct Indexes {
    /// The manifest root hash the indexes were built from.
    pub root: Hash,
    /// The git commit SHA the snapshot was extracted at.
    pub git_commit: String,
    /// All file facts keyed by their logical id.
    pub files: HashMap<Hash, FileFact>,
    /// Maps repo-relative path → file logical id.
    pub path_to_file: HashMap<String, Hash>,
    /// All symbol facts keyed by their logical id.
    pub symbols: HashMap<Hash, SymbolFact>,
    /// Maps short unqualified name → list of symbol ids.
    pub by_name: HashMap<String, Vec<Hash>>,
    /// Maps fully-qualified name path → list of symbol ids.
    pub by_name_path: HashMap<String, Vec<Hash>>,
    /// Maps the last `::` segment of `name_path` → list of symbol ids.
    ///
    /// For `crate::net::Client::connect` the key is `connect`.
    /// For `crate::net::Client` the key is `Client`.
    pub by_suffix: HashMap<String, Vec<Hash>>,
    /// Per-file ordered list of symbol range entries, sorted by `(start, Reverse(end))`.
    pub ranges_by_file: HashMap<Hash, Vec<RangeEntry>>,
    /// Outbound edges keyed by the source endpoint hash (Symbol / File / RefOccurrence).
    pub edges_out: HashMap<Hash, Vec<EdgeRef>>,
    /// Inbound edges keyed by the destination endpoint hash (Symbol / File / RefOccurrence).
    pub edges_in: HashMap<Hash, Vec<EdgeRef>>,
    /// All import facts.
    pub imports: Vec<ImportFact>,
    /// All reference-occurrence facts, indexed for name-dependency closure queries.
    ///
    /// Each entry records an unresolved reference token found in source. The
    /// [`RefOccurrenceFact::file`] field identifies the enclosing file and
    /// [`RefOccurrenceFact::text`] holds the raw reference text for name matching.
    pub refs: Vec<RefOccurrenceFact>,
}

impl Indexes {
    /// Build all in-memory indexes from the snapshot rooted at `root`.
    ///
    /// Reads and decodes every fact segment reachable from the manifest stored
    /// at `root` in `os`.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError`] if any segment or object is missing or corrupt,
    /// or if a fact payload cannot be decoded.
    pub fn build(os: &ObjectStore, root: Hash) -> Result<Self, StoreError> {
        // Decode the manifest and bind a snapshot view.
        let man_bytes = os.get(root)?;
        let man = Manifest::decode(&man_bytes)?;
        let git_commit = man.source.git_commit.clone();
        let snap = Snapshot::new(os, man);

        // Scan each fact kind once.
        let file_raws = snap.scan_kind(FactKind::File)?;
        let symbol_raws = snap.scan_kind(FactKind::Symbol)?;
        let range_raws = snap.scan_kind(FactKind::Range)?;
        let import_raws = snap.scan_kind(FactKind::Import)?;
        let edge_raws = snap.scan_kind(FactKind::Edge)?;
        let ref_raws = snap.scan_kind(FactKind::RefOccurrence)?;

        // Decode files.
        let mut files: HashMap<Hash, FileFact> = HashMap::new();
        let mut path_to_file: HashMap<String, Hash> = HashMap::new();
        for raw in &file_raws {
            let f = FileFact::from_raw(raw)?;
            path_to_file.insert(f.path.clone(), f.id);
            files.insert(f.id, f);
        }

        // Decode symbols.
        let mut symbols: HashMap<Hash, SymbolFact> = HashMap::new();
        for raw in &symbol_raws {
            let s = SymbolFact::from_raw(raw)?;
            symbols.insert(s.id, s);
        }

        // Decode ranges (keyed by id for fast def_range lookup).
        let mut ranges: HashMap<Hash, RangeFact> = HashMap::new();
        for raw in &range_raws {
            let r = RangeFact::from_raw(raw)?;
            ranges.insert(r.id, r);
        }

        // Decode imports.
        let mut imports: Vec<ImportFact> = Vec::with_capacity(import_raws.len());
        for raw in &import_raws {
            imports.push(ImportFact::from_raw(raw)?);
        }

        // Decode ref-occurrences.
        let mut refs: Vec<RefOccurrenceFact> = Vec::with_capacity(ref_raws.len());
        for raw in &ref_raws {
            refs.push(RefOccurrenceFact::from_raw(raw)?);
        }

        // Build name indexes over symbols.
        let mut by_name: HashMap<String, Vec<Hash>> = HashMap::new();
        let mut by_name_path: HashMap<String, Vec<Hash>> = HashMap::new();
        let mut by_suffix: HashMap<String, Vec<Hash>> = HashMap::new();

        for sym in symbols.values() {
            by_name.entry(sym.name.clone()).or_default().push(sym.id);
            by_name_path
                .entry(sym.name_path.clone())
                .or_default()
                .push(sym.id);

            // Last segment after `::`, or the whole name_path if no `::`.
            let suffix = sym
                .name_path
                .rsplit("::")
                .next()
                .unwrap_or(&sym.name_path)
                .to_owned();
            by_suffix.entry(suffix).or_default().push(sym.id);
        }

        // Build ranges_by_file: group symbols by file, compute depth via parent chain.
        let mut ranges_by_file: HashMap<Hash, Vec<RangeEntry>> = HashMap::new();

        for sym in symbols.values() {
            // Resolve the def_range.
            let range = match ranges.get(&sym.def_range) {
                Some(r) => r,
                None => continue, // defensive: skip symbol with missing range
            };

            // Compute depth by following the parent chain (cycle-guarded so a
            // corrupt snapshot with a parent cycle can never hang the build).
            let mut depth: u32 = 0;
            let mut cursor = sym.parent;
            let mut seen = std::collections::HashSet::new();
            while let Some(parent_id) = cursor {
                if !seen.insert(parent_id) {
                    break; // cycle detected — stop counting
                }
                depth += 1;
                cursor = symbols.get(&parent_id).and_then(|p| p.parent);
            }

            let entry = RangeEntry {
                start: range.start_byte,
                end: range.end_byte,
                symbol: sym.id,
                depth,
            };
            ranges_by_file.entry(sym.file).or_default().push(entry);
        }

        // Sort each file's range entries by (start, Reverse(end)).
        for entries in ranges_by_file.values_mut() {
            entries.sort_by_key(|e| (e.start, Reverse(e.end)));
        }

        // Build edge maps.
        let mut edges_out: HashMap<Hash, Vec<EdgeRef>> = HashMap::new();
        let mut edges_in: HashMap<Hash, Vec<EdgeRef>> = HashMap::new();

        for raw in &edge_raws {
            let edge = codedb_resolve::Edge::from_raw(raw)?;

            // Extract the hash from a local endpoint (Symbol / File / RefOccurrence).
            fn endpoint_hash(ep: &Endpoint) -> Option<Hash> {
                match ep {
                    Endpoint::Symbol(h) | Endpoint::File(h) | Endpoint::RefOccurrence(h) => {
                        Some(*h)
                    }
                    Endpoint::External { .. } | Endpoint::Opaque => None,
                }
            }

            // Push into edges_out keyed by the source endpoint hash.
            if let Some(src_hash) = endpoint_hash(&edge.src) {
                edges_out.entry(src_hash).or_default().push(EdgeRef {
                    kind: edge.kind,
                    other: edge.dst.clone(),
                    confidence: edge.confidence,
                    edge_id: edge.id,
                });
            }

            // Push into edges_in keyed by the destination endpoint hash.
            if let Some(dst_hash) = endpoint_hash(&edge.dst) {
                edges_in.entry(dst_hash).or_default().push(EdgeRef {
                    kind: edge.kind,
                    other: edge.src.clone(),
                    confidence: edge.confidence,
                    edge_id: edge.id,
                });
            }
        }

        // Sort each edge slice by (kind discriminant, Reverse(confidence), edge_id).
        let sort_edge_refs = |v: &mut Vec<EdgeRef>| {
            v.sort_by(|a, b| {
                edge_kind_ord(&a.kind)
                    .cmp(&edge_kind_ord(&b.kind))
                    .then_with(|| b.confidence.cmp(&a.confidence)) // Reverse(confidence)
                    .then_with(|| a.edge_id.cmp(&b.edge_id))
            });
        };

        for v in edges_out.values_mut() {
            sort_edge_refs(v);
        }
        for v in edges_in.values_mut() {
            sort_edge_refs(v);
        }

        Ok(Self {
            root,
            git_commit,
            files,
            path_to_file,
            symbols,
            by_name,
            by_name_path,
            by_suffix,
            ranges_by_file,
            edges_out,
            edges_in,
            imports,
            refs,
        })
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_extract::extract_commit;
    use codedb_resolve::{resolve_snapshot, ResolveOpts};
    use codedb_store::{read_current, ObjectStore};
    use std::process::Command;

    fn git(repo: &std::path::Path, args: &[&str]) {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .status()
                .expect("git")
                .success(),
            "git {args:?} failed"
        );
    }

    /// Build the standard fixture: a two-file crate with `src/lib.rs` (pub mod net)
    /// and `src/net.rs` (Client struct + connect + decode methods).
    fn build_fixture() -> (tempfile::TempDir, Hash) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");

        std::fs::create_dir_all(repo.join("src")).expect("mkdir src");

        std::fs::write(repo.join("src/lib.rs"), b"pub mod net;\n").expect("write lib.rs");

        std::fs::write(
            repo.join("src/net.rs"),
            b"pub struct Client;\n\
              impl Client {\n\
                  pub fn connect(&self) -> bool { true }\n\
                  pub fn decode(&self) -> Vec<u8> { vec![] }\n\
              }\n",
        )
        .expect("write net.rs");

        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@e.com"]);
        git(&repo, &["config", "user.name", "T"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        // Phase 02: extract
        extract_commit(&repo, "HEAD", &store).expect("extract");

        // Phase 03: resolve
        resolve_snapshot(
            &store,
            ResolveOpts {
                strict: false,
                test_depth: 2,
            },
        )
        .expect("resolve");

        // The current root is the Phase-03 snapshot root.
        let root = read_current(&store).expect("read_current");
        let os = ObjectStore::open(&store).expect("open store");
        // Verify the root is a valid manifest before returning.
        let man_bytes = os.get(root).expect("get root");
        Manifest::decode(&man_bytes).expect("decode manifest");

        (tmp, root)
    }

    #[test]
    fn indexes_build_and_path_to_file_contains_net_rs() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");

        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/lib.rs"), b"pub mod net;\n").expect("write");
        std::fs::write(
            repo.join("src/net.rs"),
            b"pub struct Client;\nimpl Client { pub fn connect(&self) -> bool { true } pub fn decode(&self) -> Vec<u8> { vec![] } }\n",
        ).expect("write");

        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@e.com"]);
        git(&repo, &["config", "user.name", "T"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "i"]);

        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(
            &store,
            ResolveOpts {
                strict: false,
                test_depth: 2,
            },
        )
        .expect("resolve");

        let root = read_current(&store).expect("root");
        let os = ObjectStore::open(&store).expect("os");
        let idx = Indexes::build(&os, root).expect("build indexes");

        assert!(
            idx.path_to_file.contains_key("src/net.rs"),
            "path_to_file must contain src/net.rs; keys: {:?}",
            idx.path_to_file.keys().collect::<Vec<_>>()
        );
    }

    #[test]
    fn by_suffix_decode_resolves_a_symbol() {
        let (_tmp, _root) = build_fixture();
        // Reopen the store from the tempdir — we need the path; use the root to open.
        // Since build_fixture returns root but the store path is inside `_tmp`, we
        // need to reopen via the ObjectStore stored in the fixture.
        // Work around: use a second helper that returns the store path too.
        // Instead, inline a version of the fixture that returns the ObjectStore.
        let tmp2 = tempfile::tempdir().expect("tempdir");
        let repo2 = tmp2.path().join("repo");
        let store2 = tmp2.path().join("store");
        std::fs::create_dir_all(repo2.join("src")).expect("mkdir");
        std::fs::write(repo2.join("src/lib.rs"), b"pub mod net;\n").expect("write");
        std::fs::write(
            repo2.join("src/net.rs"),
            b"pub struct Client;\nimpl Client { pub fn connect(&self) -> bool { true } pub fn decode(&self) -> Vec<u8> { vec![] } }\n",
        ).expect("write");
        git(&repo2, &["init", "-q"]);
        git(&repo2, &["config", "user.email", "t@e.com"]);
        git(&repo2, &["config", "user.name", "T"]);
        git(&repo2, &["add", "-A"]);
        git(&repo2, &["commit", "-q", "-m", "i"]);
        extract_commit(&repo2, "HEAD", &store2).expect("extract");
        resolve_snapshot(
            &store2,
            ResolveOpts {
                strict: false,
                test_depth: 2,
            },
        )
        .expect("resolve");
        let root2 = read_current(&store2).expect("root");
        let os2 = ObjectStore::open(&store2).expect("os");
        let idx = Indexes::build(&os2, root2).expect("build");

        let ids = idx
            .by_suffix
            .get("decode")
            .expect("by_suffix[decode] must exist");
        assert!(
            !ids.is_empty(),
            "by_suffix[decode] must resolve at least one symbol"
        );

        // Each id should exist in the symbol map.
        for id in ids {
            assert!(
                idx.symbols.contains_key(id),
                "symbol id from by_suffix not found in symbols map"
            );
        }
    }

    #[test]
    fn edges_out_and_in_non_empty() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/lib.rs"), b"pub mod net;\n").expect("write");
        std::fs::write(
            repo.join("src/net.rs"),
            b"pub struct Client;\nimpl Client { pub fn connect(&self) -> bool { true } }\n",
        )
        .expect("write");
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@e.com"]);
        git(&repo, &["config", "user.name", "T"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "i"]);
        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(
            &store,
            ResolveOpts {
                strict: false,
                test_depth: 2,
            },
        )
        .expect("resolve");
        let root = read_current(&store).expect("root");
        let os = ObjectStore::open(&store).expect("os");
        let idx = Indexes::build(&os, root).expect("build");

        assert!(!idx.edges_out.is_empty(), "edges_out must be non-empty");
        assert!(!idx.edges_in.is_empty(), "edges_in must be non-empty");
    }

    #[test]
    fn ranges_by_file_has_entry_for_symbol() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/lib.rs"), b"pub mod net;\n").expect("write");
        std::fs::write(
            repo.join("src/net.rs"),
            b"pub struct Client;\nimpl Client { pub fn connect(&self) -> bool { true } }\n",
        )
        .expect("write");
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@e.com"]);
        git(&repo, &["config", "user.name", "T"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "i"]);
        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(
            &store,
            ResolveOpts {
                strict: false,
                test_depth: 2,
            },
        )
        .expect("resolve");
        let root = read_current(&store).expect("root");
        let os = ObjectStore::open(&store).expect("os");
        let idx = Indexes::build(&os, root).expect("build");

        assert!(
            !idx.ranges_by_file.is_empty(),
            "ranges_by_file must be non-empty"
        );

        // Every entry in ranges_by_file should refer to a file that exists in the files map.
        for (file_id, entries) in &idx.ranges_by_file {
            assert!(
                idx.files.contains_key(file_id),
                "file_id in ranges_by_file not in files map"
            );
            // Verify sorted order: (start, Reverse(end)).
            let sorted = {
                let mut v = entries.clone();
                v.sort_by_key(|e| (e.start, Reverse(e.end)));
                v
            };
            for (a, b) in entries.iter().zip(sorted.iter()) {
                assert_eq!(
                    (a.start, a.end),
                    (b.start, b.end),
                    "ranges not sorted correctly"
                );
            }
        }
    }

    #[test]
    fn depth_is_zero_for_top_level_symbols() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/lib.rs"), b"pub fn top_level() {}\n").expect("write");
        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@e.com"]);
        git(&repo, &["config", "user.name", "T"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "i"]);
        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(
            &store,
            ResolveOpts {
                strict: false,
                test_depth: 2,
            },
        )
        .expect("resolve");
        let root = read_current(&store).expect("root");
        let os = ObjectStore::open(&store).expect("os");
        let idx = Indexes::build(&os, root).expect("build");

        // Find `top_level` in by_name.
        let ids = idx
            .by_name
            .get("top_level")
            .expect("top_level must be indexed by name");
        for id in ids {
            let sym = idx.symbols.get(id).expect("symbol must exist");
            assert!(sym.parent.is_none(), "top_level should have no parent");
            // Find its range entry and check depth == 0.
            if let Some(entries) = idx.ranges_by_file.get(&sym.file) {
                for e in entries {
                    if e.symbol == *id {
                        assert_eq!(e.depth, 0, "top-level symbol must have depth 0");
                    }
                }
            }
        }
    }
}
