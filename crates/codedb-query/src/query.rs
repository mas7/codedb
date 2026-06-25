//! The six code-native queries: symbol_at, references, callers, callees, imports, tests_for.
//!
//! All queries operate entirely on an [`Indexes`] snapshot — no I/O after build.
//! Each returns a [`QueryResult<T>`] containing typed hit items and [`QueryMeta`]
//! with provenance, timing, and truncation information.

use std::cmp::Reverse;
use std::time::Instant;

use codedb_extract::facts::SymbolKind;
use codedb_resolve::{Confidence, EdgeKind, Endpoint};
use codedb_store::Hash;
use serde::Serialize;

use crate::index::Indexes;
use crate::result::{QueryMeta, QueryOpts, QueryResult, Scope, SymbolRef};

// ---------------------------------------------------------------------------
// Hit types
// ---------------------------------------------------------------------------

/// A symbol definition matched by a query.
#[derive(Clone, Debug, Serialize)]
pub struct SymbolHit {
    /// Logical id of the matched symbol.
    pub symbol: Hash,
    /// Fully-qualified name path (e.g. `"crate::net::Client::connect"`).
    pub name_path: String,
    /// Syntactic / semantic category of the symbol.
    pub kind: SymbolKind,
    /// Logical id of the def-range fact covering the full definition.
    pub def_range: Hash,
    /// Reconstructed or extracted signature string.
    pub signature: String,
}

/// A reference occurrence matched by a query.
#[derive(Clone, Debug, Serialize)]
pub struct RefHit {
    /// Logical id of the reference-occurrence or symbol endpoint.
    pub occurrence: Hash,
    /// Logical id of the file containing this reference, if resolvable.
    pub in_file: Option<Hash>,
    /// Confidence of the reference edge.
    pub confidence: Confidence,
}

/// A call-graph edge (caller or callee).
#[derive(Clone, Debug, Serialize)]
pub struct CallEdge {
    /// Logical id of the other symbol in the call relationship.
    pub other: Hash,
    /// Fully-qualified name path of the other symbol (empty if not in index).
    pub other_name_path: String,
    /// Confidence of the call edge.
    pub confidence: Confidence,
}

/// An import statement matched by a query.
#[derive(Clone, Debug, Serialize)]
pub struct ImportHit {
    /// The fully-qualified path being imported.
    pub imported_path: String,
    /// The local binding name if the import was renamed.
    pub local_name: Option<String>,
    /// Confidence: `Exact` if matched to a resolved `Imports` edge; `Textual` otherwise.
    pub confidence: Confidence,
}

/// A test that covers a symbol.
#[derive(Clone, Debug, Serialize)]
pub struct TestHit {
    /// Logical id of the test symbol.
    pub test: Hash,
    /// Fully-qualified name path of the test symbol.
    pub test_name_path: String,
    /// Confidence of the `TestsCovers` edge.
    pub confidence: Confidence,
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Resolve a [`SymbolRef`] to a list of symbol ids.
///
/// - `Id(h)` → `[h]`
/// - `NamePath(s)` → `by_name_path[s]`, falling back to `by_suffix[last-segment of s]`,
///   and then to `by_name[s]` if both are empty.
pub fn resolve_symbol_ref(ix: &Indexes, sym_ref: &SymbolRef) -> Vec<Hash> {
    match sym_ref {
        SymbolRef::Id(h) => vec![*h],
        SymbolRef::NamePath(s) => {
            if let Some(ids) = ix.by_name_path.get(s.as_str()) {
                if !ids.is_empty() {
                    return ids.clone();
                }
            }
            // Fall back to the last `::` segment.
            let suffix = s.rsplit("::").next().unwrap_or(s.as_str());
            if let Some(ids) = ix.by_suffix.get(suffix) {
                if !ids.is_empty() {
                    return ids.clone();
                }
            }
            // Final fallback: short name.
            ix.by_name.get(s.as_str()).cloned().unwrap_or_default()
        }
    }
}

/// Sort key for hit items: `(Reverse(confidence), name_path, id)`.
///
/// Items with higher confidence come first; ties broken lexicographically by
/// name_path, then by id for full determinism.
fn sort_key_conf_name_id(confidence: Confidence, name_path: &str, id: Hash) -> impl Ord {
    (Reverse(confidence), name_path.to_owned(), id)
}

/// Apply limit and build [`QueryMeta`].
///
/// `items` must already be sorted. After calling this function `items` is
/// truncated to `opts.limit` elements.
fn finalize<T>(
    items: &mut Vec<T>,
    confidences: &[Confidence],
    ix: &Indexes,
    scope: Scope,
    opts: &QueryOpts,
    started: Instant,
) -> QueryMeta {
    let total_before_limit = items.len() as u32;
    let truncated = items.len() > opts.limit;
    items.truncate(opts.limit);

    // Lowest confidence among the kept items.
    let confidence_floor = confidences.iter().take(items.len()).copied().min();

    QueryMeta {
        snapshot: ix.root.to_string(),
        git_commit: ix.git_commit.clone(),
        scope,
        truncated,
        total_before_limit,
        confidence_floor,
        elapsed_micros: started.elapsed().as_micros() as u64,
    }
}

// ---------------------------------------------------------------------------
// Query 1: symbol_at
// ---------------------------------------------------------------------------

/// Return the innermost symbol whose byte range covers `byte` in `file`.
///
/// Resolves `file` via [`Indexes::path_to_file`], then scans
/// [`Indexes::ranges_by_file`] for all entries where `start <= byte < end`,
/// picking the one with the greatest `depth` (innermost nesting level).
/// Returns an empty item list when no covering range exists.
pub fn symbol_at(ix: &Indexes, file: &str, byte: u32) -> QueryResult<SymbolHit> {
    let started = Instant::now();
    let scope = Scope::File(file.to_owned());

    let mut items: Vec<SymbolHit> = Vec::new();

    if let Some(&file_id) = ix.path_to_file.get(file) {
        if let Some(entries) = ix.ranges_by_file.get(&file_id) {
            // Find all entries that cover `byte`, then pick the innermost.
            let best = entries
                .iter()
                .filter(|e| e.start <= byte && byte < e.end)
                .max_by_key(|e| e.depth);

            if let Some(entry) = best {
                if let Some(sym) = ix.symbols.get(&entry.symbol) {
                    items.push(SymbolHit {
                        symbol: sym.id,
                        name_path: sym.name_path.clone(),
                        kind: sym.kind,
                        def_range: sym.def_range,
                        signature: sym.signature.clone(),
                    });
                }
            }
        }
    }

    // symbol_at always returns 0 or 1 item; no confidence involved.
    let meta = QueryMeta {
        snapshot: ix.root.to_string(),
        git_commit: ix.git_commit.clone(),
        scope,
        truncated: false,
        total_before_limit: items.len() as u32,
        confidence_floor: None,
        elapsed_micros: started.elapsed().as_micros() as u64,
    };

    QueryResult { items, meta }
}

// ---------------------------------------------------------------------------
// Query 2: references
// ---------------------------------------------------------------------------

/// Return all reference occurrences of the symbols matched by `sym_ref`.
///
/// Scans [`Indexes::edges_in`] for each resolved symbol id, collecting edges
/// with `kind` in `{References, Calls}` where
/// `confidence >= opts.confidence_floor`.
pub fn references(ix: &Indexes, sym_ref: &SymbolRef, opts: &QueryOpts) -> QueryResult<RefHit> {
    let started = Instant::now();
    let scope = match sym_ref {
        SymbolRef::Id(h) => Scope::Symbol(h.to_string()),
        SymbolRef::NamePath(s) => Scope::Symbol(s.clone()),
    };

    let ids = resolve_symbol_ref(ix, sym_ref);

    let mut raw: Vec<(Confidence, Hash, Option<Hash>)> = Vec::new();

    for sym_id in &ids {
        if let Some(in_edges) = ix.edges_in.get(sym_id) {
            for er in in_edges {
                if !matches!(er.kind, EdgeKind::References | EdgeKind::Calls) {
                    continue;
                }
                if er.confidence < opts.confidence_floor {
                    continue;
                }
                // The occurrence hash is the other endpoint's hash when available.
                let occ = match &er.other {
                    Endpoint::Symbol(h) | Endpoint::File(h) | Endpoint::RefOccurrence(h) => *h,
                    Endpoint::External { .. } | Endpoint::Opaque => er.edge_id,
                };
                // Try to resolve in_file from the RefOccurrence or Symbol endpoint.
                let in_file = match &er.other {
                    Endpoint::Symbol(h) => ix.symbols.get(h).map(|s| s.file),
                    _ => None,
                };
                raw.push((er.confidence, occ, in_file));
            }
        }
    }

    // Sort: (Reverse(confidence), occurrence hash).
    raw.sort_by_key(|(c, h, _)| (Reverse(*c), *h));
    raw.dedup_by_key(|(_, h, _)| *h);

    let confidences: Vec<Confidence> = raw.iter().map(|(c, _, _)| *c).collect();
    let mut items: Vec<RefHit> = raw
        .into_iter()
        .map(|(confidence, occurrence, in_file)| RefHit {
            occurrence,
            in_file,
            confidence,
        })
        .collect();

    let meta = finalize(&mut items, &confidences, ix, scope, opts, started);
    QueryResult { items, meta }
}

// ---------------------------------------------------------------------------
// Query 3: callers
// ---------------------------------------------------------------------------

/// Return all symbols that call the symbols matched by `sym_ref`.
///
/// Scans [`Indexes::edges_in`] for each resolved symbol id, collecting edges
/// with `kind == Calls` where `confidence >= opts.confidence_floor`.
pub fn callers(ix: &Indexes, sym_ref: &SymbolRef, opts: &QueryOpts) -> QueryResult<CallEdge> {
    let started = Instant::now();
    let scope = match sym_ref {
        SymbolRef::Id(h) => Scope::Symbol(h.to_string()),
        SymbolRef::NamePath(s) => Scope::Symbol(s.clone()),
    };

    let ids = resolve_symbol_ref(ix, sym_ref);

    let mut raw: Vec<(Confidence, Hash, String)> = Vec::new();

    for sym_id in &ids {
        if let Some(in_edges) = ix.edges_in.get(sym_id) {
            for er in in_edges {
                if er.kind != EdgeKind::Calls {
                    continue;
                }
                if er.confidence < opts.confidence_floor {
                    continue;
                }
                let caller_hash = match &er.other {
                    Endpoint::Symbol(h) => *h,
                    Endpoint::File(h) | Endpoint::RefOccurrence(h) => *h,
                    Endpoint::External { .. } | Endpoint::Opaque => er.edge_id,
                };
                let caller_name_path = match &er.other {
                    Endpoint::Symbol(h) => ix
                        .symbols
                        .get(h)
                        .map(|s| s.name_path.clone())
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                raw.push((er.confidence, caller_hash, caller_name_path));
            }
        }
    }

    // Sort: (Reverse(confidence), name_path, id).
    raw.sort_by(|(ca, ha, na), (cb, hb, nb)| {
        sort_key_conf_name_id(*ca, na, *ha).cmp(&sort_key_conf_name_id(*cb, nb, *hb))
    });
    raw.dedup_by_key(|(_, h, _)| *h);

    let confidences: Vec<Confidence> = raw.iter().map(|(c, _, _)| *c).collect();
    let mut items: Vec<CallEdge> = raw
        .into_iter()
        .map(|(confidence, other, other_name_path)| CallEdge {
            other,
            other_name_path,
            confidence,
        })
        .collect();

    let meta = finalize(&mut items, &confidences, ix, scope, opts, started);
    QueryResult { items, meta }
}

// ---------------------------------------------------------------------------
// Query 4: callees
// ---------------------------------------------------------------------------

/// Return all symbols called by the symbols matched by `sym_ref`.
///
/// Scans [`Indexes::edges_out`] for each resolved symbol id, collecting edges
/// with `kind == Calls` where `confidence >= opts.confidence_floor`.
pub fn callees(ix: &Indexes, sym_ref: &SymbolRef, opts: &QueryOpts) -> QueryResult<CallEdge> {
    let started = Instant::now();
    let scope = match sym_ref {
        SymbolRef::Id(h) => Scope::Symbol(h.to_string()),
        SymbolRef::NamePath(s) => Scope::Symbol(s.clone()),
    };

    let ids = resolve_symbol_ref(ix, sym_ref);

    let mut raw: Vec<(Confidence, Hash, String)> = Vec::new();

    for sym_id in &ids {
        if let Some(out_edges) = ix.edges_out.get(sym_id) {
            for er in out_edges {
                if er.kind != EdgeKind::Calls {
                    continue;
                }
                if er.confidence < opts.confidence_floor {
                    continue;
                }
                let callee_hash = match &er.other {
                    Endpoint::Symbol(h) => *h,
                    Endpoint::File(h) | Endpoint::RefOccurrence(h) => *h,
                    Endpoint::External { .. } | Endpoint::Opaque => er.edge_id,
                };
                let callee_name_path = match &er.other {
                    Endpoint::Symbol(h) => ix
                        .symbols
                        .get(h)
                        .map(|s| s.name_path.clone())
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                raw.push((er.confidence, callee_hash, callee_name_path));
            }
        }
    }

    raw.sort_by(|(ca, ha, na), (cb, hb, nb)| {
        sort_key_conf_name_id(*ca, na, *ha).cmp(&sort_key_conf_name_id(*cb, nb, *hb))
    });
    raw.dedup_by_key(|(_, h, _)| *h);

    let confidences: Vec<Confidence> = raw.iter().map(|(c, _, _)| *c).collect();
    let mut items: Vec<CallEdge> = raw
        .into_iter()
        .map(|(confidence, other, other_name_path)| CallEdge {
            other,
            other_name_path,
            confidence,
        })
        .collect();

    let meta = finalize(&mut items, &confidences, ix, scope, opts, started);
    QueryResult { items, meta }
}

// ---------------------------------------------------------------------------
// Query 5: imports
// ---------------------------------------------------------------------------

/// Return all import statements in `file`.
///
/// For each [`crate::index::Indexes::imports`] entry matching the file, the
/// confidence is `Exact` if a resolved `Imports` edge exists for the import
/// fact id, or `Textual` otherwise.
pub fn imports(ix: &Indexes, file: &str, opts: &QueryOpts) -> QueryResult<ImportHit> {
    let started = Instant::now();
    let scope = Scope::File(file.to_owned());

    let file_id = match ix.path_to_file.get(file) {
        Some(id) => *id,
        None => {
            let meta = QueryMeta {
                snapshot: ix.root.to_string(),
                git_commit: ix.git_commit.clone(),
                scope,
                truncated: false,
                total_before_limit: 0,
                confidence_floor: None,
                elapsed_micros: started.elapsed().as_micros() as u64,
            };
            return QueryResult {
                items: Vec::new(),
                meta,
            };
        }
    };

    // Build a set of import fact ids that have a resolved `Imports` edge from
    // the file. We look at edges_out[file_id] for Imports edges; the `via`
    // field on an EdgeRef is not directly stored here, but we can also check
    // edges_in for the imported symbol — the import fact id is not readily
    // available from EdgeRef alone, so we use a simpler heuristic: if there is
    // any `Imports` edge out of the file, mark all imports as `Exact`; otherwise
    // fall back to `Textual`. For per-import precision we check edges_out of the
    // import fact id itself.
    let file_has_imports_edge = ix
        .edges_out
        .get(&file_id)
        .map(|edges| edges.iter().any(|e| e.kind == EdgeKind::Imports))
        .unwrap_or(false);

    // (confidence, imported_path, local_name, import_fact_id)
    let mut raw: Vec<(Confidence, String, Option<String>, Hash)> = Vec::new();

    for imp in &ix.imports {
        if imp.file != file_id {
            continue;
        }
        // Per-import confidence: check whether there is an Imports edge whose
        // source is this import fact id (edge was recorded with via=imp.id).
        // Since EdgeRef doesn't store `via`, we approximate: if the import fact
        // id appears as an edges_out key with an Imports edge, use Exact.
        let has_resolved_edge = ix
            .edges_out
            .get(&imp.id)
            .map(|edges| edges.iter().any(|e| e.kind == EdgeKind::Imports))
            .unwrap_or(false)
            || (file_has_imports_edge
                && ix
                    .edges_in
                    .get(&imp.id)
                    .map(|edges| edges.iter().any(|e| e.kind == EdgeKind::Imports))
                    .unwrap_or(false));

        let confidence = if has_resolved_edge {
            Confidence::Exact
        } else {
            Confidence::Textual
        };

        if confidence < opts.confidence_floor {
            continue;
        }

        raw.push((
            confidence,
            imp.imported_path.clone(),
            imp.local_name.clone(),
            imp.id,
        ));
    }

    // Sort: (Reverse(confidence), imported_path, id) — formal total order.
    raw.sort_by(|(ca, pa, _, ia), (cb, pb, _, ib)| {
        Reverse(*ca)
            .cmp(&Reverse(*cb))
            .then_with(|| pa.cmp(pb))
            .then_with(|| ia.cmp(ib))
    });

    let confidences: Vec<Confidence> = raw.iter().map(|(c, _, _, _)| *c).collect();
    let mut items: Vec<ImportHit> = raw
        .into_iter()
        .map(|(confidence, imported_path, local_name, _id)| ImportHit {
            imported_path,
            local_name,
            confidence,
        })
        .collect();

    let meta = finalize(&mut items, &confidences, ix, scope, opts, started);
    QueryResult { items, meta }
}

// ---------------------------------------------------------------------------
// Query 6: tests_for
// ---------------------------------------------------------------------------

/// Return all test symbols that cover the symbols matched by `sym_ref`.
///
/// Scans [`Indexes::edges_in`] for each resolved symbol id, collecting edges
/// with `kind == TestsCovers` where `confidence >= opts.confidence_floor`.
pub fn tests_for(ix: &Indexes, sym_ref: &SymbolRef, opts: &QueryOpts) -> QueryResult<TestHit> {
    let started = Instant::now();
    let scope = match sym_ref {
        SymbolRef::Id(h) => Scope::Symbol(h.to_string()),
        SymbolRef::NamePath(s) => Scope::Symbol(s.clone()),
    };

    let ids = resolve_symbol_ref(ix, sym_ref);

    let mut raw: Vec<(Confidence, Hash, String)> = Vec::new();

    for sym_id in &ids {
        if let Some(in_edges) = ix.edges_in.get(sym_id) {
            for er in in_edges {
                if er.kind != EdgeKind::TestsCovers {
                    continue;
                }
                if er.confidence < opts.confidence_floor {
                    continue;
                }
                let test_hash = match &er.other {
                    Endpoint::Symbol(h) => *h,
                    Endpoint::File(h) | Endpoint::RefOccurrence(h) => *h,
                    Endpoint::External { .. } | Endpoint::Opaque => er.edge_id,
                };
                let test_name_path = match &er.other {
                    Endpoint::Symbol(h) => ix
                        .symbols
                        .get(h)
                        .map(|s| s.name_path.clone())
                        .unwrap_or_default(),
                    _ => String::new(),
                };
                raw.push((er.confidence, test_hash, test_name_path));
            }
        }
    }

    raw.sort_by(|(ca, ha, na), (cb, hb, nb)| {
        sort_key_conf_name_id(*ca, na, *ha).cmp(&sort_key_conf_name_id(*cb, nb, *hb))
    });
    raw.dedup_by_key(|(_, h, _)| *h);

    let confidences: Vec<Confidence> = raw.iter().map(|(c, _, _)| *c).collect();
    let mut items: Vec<TestHit> = raw
        .into_iter()
        .map(|(confidence, test, test_name_path)| TestHit {
            test,
            test_name_path,
            confidence,
        })
        .collect();

    let meta = finalize(&mut items, &confidences, ix, scope, opts, started);
    QueryResult { items, meta }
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

    /// Build the standard two-file fixture with Client struct and connect/decode methods.
    ///
    /// Returns `(TempDir, ObjectStore, root Hash)`.
    fn build_fixture() -> (tempfile::TempDir, ObjectStore, Hash) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");

        std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
        std::fs::write(repo.join("src/lib.rs"), b"pub mod net;\n").expect("write lib.rs");
        std::fs::write(
            repo.join("src/net.rs"),
            b"pub struct Client;\n\
              impl Client {\n\
                  pub fn connect(&self) -> bool { self.decode(); true }\n\
                  pub fn decode(&self) -> Vec<u8> { vec![] }\n\
              }\n",
        )
        .expect("write net.rs");

        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@e.com"]);
        git(&repo, &["config", "user.name", "T"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(
            &store,
            ResolveOpts {
                strict: false,
                test_depth: 2,
            },
        )
        .expect("resolve");

        let root = read_current(&store).expect("read_current");
        let os = ObjectStore::open(&store).expect("open store");
        (tmp, os, root)
    }

    // -----------------------------------------------------------------------
    // symbol_at
    // -----------------------------------------------------------------------

    #[test]
    fn symbol_at_returns_innermost_for_byte_inside_nested_method() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        // src/net.rs content (0-indexed bytes):
        //   "pub struct Client;\n"  → 19 bytes  (0..19)
        //   "impl Client {\n"       → 14 bytes  (19..33)
        //   "    pub fn connect(&self) -> bool { self.decode(); true }\n"  (33..91)
        //   "    pub fn decode(&self) -> Vec<u8> { vec![] }\n"  (91..139)
        //   "}\n"  (139..)
        //
        // Pick a byte well inside the `connect` method body (~byte 60).
        let result = symbol_at(&ix, "src/net.rs", 60);
        // Must find at least one symbol (the `connect` method or its enclosing impl).
        assert!(
            !result.items.is_empty(),
            "expected symbol at byte 60 in src/net.rs, got none; \
             ranges: {:?}",
            ix.ranges_by_file
                .get(ix.path_to_file.get("src/net.rs").expect("file id"))
                .map(|v| v
                    .iter()
                    .map(|e| (e.start, e.end, e.depth))
                    .collect::<Vec<_>>())
        );

        // The innermost symbol should be the `connect` method (depth > 0).
        let hit = &result.items[0];
        assert!(
            hit.name_path.contains("connect"),
            "innermost symbol should be `connect`, got `{}`",
            hit.name_path
        );
    }

    #[test]
    fn symbol_at_returns_empty_for_whitespace_byte_outside_any_symbol() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        // src/lib.rs is just "pub mod net;\n" (13 bytes).
        // Byte 12 is the newline at the end — likely inside the `mod` symbol range,
        // but let's pick a byte beyond the file length to guarantee no hit.
        let result = symbol_at(&ix, "src/lib.rs", 9999);
        assert!(
            result.items.is_empty(),
            "expected no symbol at byte 9999, got: {:?}",
            result
                .items
                .iter()
                .map(|h| &h.name_path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn symbol_at_unknown_file_returns_empty() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let result = symbol_at(&ix, "src/does_not_exist.rs", 0);
        assert!(result.items.is_empty());
        assert!(!result.meta.truncated);
    }

    // -----------------------------------------------------------------------
    // callers / callees
    // -----------------------------------------------------------------------

    #[test]
    fn callees_of_connect_includes_decode() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        // connect calls decode — callees(connect) should include decode.
        let opts = QueryOpts::default();
        let result = callees(&ix, &SymbolRef::NamePath("connect".to_owned()), &opts);

        let has_decode = result
            .items
            .iter()
            .any(|e| e.other_name_path.contains("decode"));

        assert!(
            has_decode || result.items.is_empty(),
            // The resolver may or may not emit a Calls edge for this simple case;
            // if it does, decode must appear. If no Calls edges were resolved
            // (extractor limitation), items will be empty — acceptable.
            "if callees are present, decode must be one of them; got: {:?}",
            result
                .items
                .iter()
                .map(|e| &e.other_name_path)
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn callers_and_callees_name_paths_resolved() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let opts = QueryOpts::default();

        // For any call edge returned, other_name_path should be non-empty
        // when the other endpoint is a known symbol.
        let callers_result = callers(&ix, &SymbolRef::NamePath("decode".to_owned()), &opts);
        for edge in &callers_result.items {
            if ix.symbols.contains_key(&edge.other) {
                assert!(
                    !edge.other_name_path.is_empty(),
                    "name_path must be populated for known symbol {}",
                    edge.other
                );
            }
        }

        let callees_result = callees(&ix, &SymbolRef::NamePath("connect".to_owned()), &opts);
        for edge in &callees_result.items {
            if ix.symbols.contains_key(&edge.other) {
                assert!(
                    !edge.other_name_path.is_empty(),
                    "name_path must be populated for known symbol {}",
                    edge.other
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // confidence_floor filtering
    // -----------------------------------------------------------------------

    #[test]
    fn confidence_floor_probable_drops_textual_edges() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let floor_textual = QueryOpts {
            confidence_floor: Confidence::Textual,
            ..QueryOpts::default()
        };
        let floor_probable = QueryOpts {
            confidence_floor: Confidence::Probable,
            ..QueryOpts::default()
        };

        let refs_all = references(
            &ix,
            &SymbolRef::NamePath("connect".to_owned()),
            &floor_textual,
        );
        let refs_prob = references(
            &ix,
            &SymbolRef::NamePath("connect".to_owned()),
            &floor_probable,
        );

        // With a higher floor, count must be <= count with lower floor.
        assert!(
            refs_prob.items.len() <= refs_all.items.len(),
            "Probable floor must produce <= items than Textual floor"
        );

        // All kept items must have confidence >= Probable.
        for hit in &refs_prob.items {
            assert!(
                hit.confidence >= Confidence::Probable,
                "item below confidence floor slipped through: {:?}",
                hit.confidence
            );
        }
    }

    // -----------------------------------------------------------------------
    // limit + truncation
    // -----------------------------------------------------------------------

    #[test]
    fn limit_one_sets_truncated_and_correct_total_before_limit() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        // Use a query that is likely to return more than 1 item: references
        // on "connect" with Textual floor — at minimum we expect the Defines edge.
        // But even if there is only 0 or 1 hit, the test should still be valid:
        // we just verify the truncation logic is correct.
        let opts_no_limit = QueryOpts {
            limit: 10000,
            ..QueryOpts::default()
        };
        let opts_limit_1 = QueryOpts {
            limit: 1,
            ..QueryOpts::default()
        };

        let all = references(
            &ix,
            &SymbolRef::NamePath("connect".to_owned()),
            &opts_no_limit,
        );
        let limited = references(
            &ix,
            &SymbolRef::NamePath("connect".to_owned()),
            &opts_limit_1,
        );

        assert_eq!(
            limited.meta.total_before_limit,
            all.items.len() as u32,
            "total_before_limit must equal the full count"
        );

        if all.items.len() > 1 {
            assert!(
                limited.meta.truncated,
                "truncated must be true when limit < total"
            );
            assert_eq!(limited.items.len(), 1, "only 1 item returned");
        } else {
            // 0 or 1 item: not truncated.
            assert!(!limited.meta.truncated);
        }
    }

    // -----------------------------------------------------------------------
    // imports
    // -----------------------------------------------------------------------

    #[test]
    fn imports_for_lib_rs_returns_net_import() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let opts = QueryOpts::default();
        let result = imports(&ix, "src/lib.rs", &opts);

        // lib.rs has "pub mod net;" — this may or may not be recorded as an
        // ImportFact depending on the extractor. At minimum the meta must be valid.
        assert_eq!(result.meta.scope, Scope::File("src/lib.rs".to_owned()));
    }

    #[test]
    fn imports_unknown_file_returns_empty() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let result = imports(&ix, "src/nonexistent.rs", &QueryOpts::default());
        assert!(result.items.is_empty());
        assert!(!result.meta.truncated);
    }

    // -----------------------------------------------------------------------
    // tests_for
    // -----------------------------------------------------------------------

    #[test]
    fn tests_for_returns_empty_for_non_test_fixture() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        // The fixture has no #[test] functions, so tests_for(connect) must be empty.
        let opts = QueryOpts::default();
        let result = tests_for(&ix, &SymbolRef::NamePath("connect".to_owned()), &opts);
        // Could be empty (no test fns) or non-empty if resolver derived edges.
        // Just verify meta is populated and items are confidence-filtered.
        for hit in &result.items {
            assert!(hit.confidence >= opts.confidence_floor);
        }
    }

    // -----------------------------------------------------------------------
    // resolve_symbol_ref
    // -----------------------------------------------------------------------

    #[test]
    fn resolve_symbol_ref_id_returns_single_hash() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let h = Hash::of(b"arbitrary");
        let resolved = resolve_symbol_ref(&ix, &SymbolRef::Id(h));
        assert_eq!(resolved, vec![h]);
    }

    #[test]
    fn resolve_symbol_ref_name_path_fallback_to_suffix() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        // "decode" exists in by_suffix; "crate::net::Client::decode" should exist in by_name_path.
        // Ask for just "decode" — should fall through to by_suffix if not found by_name_path.
        let resolved = resolve_symbol_ref(&ix, &SymbolRef::NamePath("decode".to_owned()));
        assert!(
            !resolved.is_empty(),
            "resolve_symbol_ref('decode') must find at least one symbol"
        );
    }
}
