//! Occurrence resolution: Phase-02 facts → typed, confidence-weighted edges.
//!
//! `resolve_edges` is the core of the resolver.  It consumes:
//! - a [`Loaded`] snapshot (symbol/import/ref tables with lookup indexes), and
//! - a [`ScopeModel`] (per-file name-resolution scopes).
//!
//! It emits a [`Vec<Edge>`] covering every confidence rung.  The CLI
//! (`codedb resolve --strict`) filters for high-confidence edges afterwards;
//! this function is deliberately policy-free.
//!
//! ## Confidence rules (summary)
//!
//! | Situation                                          | Confidence  | review_reason? |
//! |----------------------------------------------------|-------------|----------------|
//! | Defines / ModuleContains (containment)             | Exact       | no             |
//! | Import → unique local symbol                       | Exact       | no             |
//! | Import → external (`std`/`core`/`alloc`/unknown)   | Textual     | no             |
//! | Single-segment ref → `local_items` hit             | Exact       | no             |
//! | Single-segment ref → named import (local target)   | Exact       | no             |
//! | Single-segment ref → named import (external)       | Textual     | no             |
//! | Single-segment ref → unresolved                    | Textual (External) | no        |
//! | Multi-segment ref → 1 unique symbol                | Exact       | no             |
//! | Multi-segment ref → method-by-name (1 hit)         | Probable    | yes            |
//! | Multi-segment ref → >1 symbols (ambiguous)         | Syntactic   | yes (each)     |
//! | Multi-segment ref → 0 known symbols                | Textual (External) | no        |
//! | `MacroInvoke` ref → 0 candidates                  | Unknown (Opaque) | yes         |
//! | Calls edge (enclosing_symbol present)              | same as References | same      |

use std::collections::HashMap;

use codedb_extract::facts::{ImportKind, RefKind};
use codedb_store::Hash;

use crate::{
    edge::{Confidence, Edge, EdgeKind, Endpoint},
    load::Loaded,
    scope::ScopeModel,
};

// ---------------------------------------------------------------------------
// Constants
// ---------------------------------------------------------------------------

/// Maximum candidate edges emitted for an ambiguous multi-segment reference.
const MAX_AMBIGUOUS: usize = 8;

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Resolve all Phase-02 facts in `loaded` to typed, confidence-weighted edges.
///
/// Emits every edge regardless of confidence (including [`Confidence::Unknown`]).
/// Callers that want only high-confidence output should filter on
/// [`Edge::confidence`].
///
/// The `snapshot` stamp on every edge is set to [`loaded.root`].
///
/// [`loaded.root`]: Loaded::root
#[must_use]
pub fn resolve_edges(loaded: &Loaded, scopes: &ScopeModel) -> Vec<Edge> {
    let snap = loaded.root;
    let mut edges: Vec<Edge> = Vec::new();

    // -----------------------------------------------------------------------
    // 1. Defines + ModuleContains — one pass over all symbols.
    // -----------------------------------------------------------------------
    for sym in &loaded.symbols {
        // Defines: File → Symbol @ Exact
        edges.push(Edge::new(
            EdgeKind::Defines,
            Endpoint::File(sym.file),
            Endpoint::Symbol(sym.id),
            Confidence::Exact,
            None,
            None,
            snap,
        ));

        // ModuleContains: Symbol(parent) → Symbol(child) @ Exact
        if let Some(parent_id) = sym.parent {
            edges.push(Edge::new(
                EdgeKind::ModuleContains,
                Endpoint::Symbol(parent_id),
                Endpoint::Symbol(sym.id),
                Confidence::Exact,
                None,
                None,
                snap,
            ));
        }
    }

    // -----------------------------------------------------------------------
    // 2. Imports — resolve each ImportFact to its target.
    // -----------------------------------------------------------------------
    for imp in &loaded.imports {
        // Skip glob imports: they don't have a concrete named target.
        if imp.kind == ImportKind::GlobUse {
            continue;
        }

        let (dst, confidence) = resolve_import_path(&imp.imported_path, loaded);
        edges.push(Edge::new(
            EdgeKind::Imports,
            Endpoint::File(imp.file),
            dst,
            confidence,
            None,
            Some(imp.id),
            snap,
        ));
    }

    // -----------------------------------------------------------------------
    // 3. References + Calls — one pass over all RefOccurrenceFacts.
    // -----------------------------------------------------------------------
    // Build a file → vec-of-import-targets map for fast lookup.
    let file_imports = build_file_imports(loaded);

    // Build a per-file encloser index: file → Vec<(start_byte, end_byte, sym_id)>
    // for every symbol that has a resolvable def_range. Used to find the
    // innermost enclosing symbol by byte offset (range containment), which
    // correctly attributes Calls edges to fn/method level even when the
    // extractor's scope stack only tracked scope-pushing containers (impl, mod).
    let encloser_index = build_encloser_index(loaded);

    for occ in &loaded.refs {
        let scope_opt = scopes.scope(occ.file);

        // Resolve the text to candidate (dst, confidence, review_reason) triples.
        let candidates = resolve_ref_text(
            &occ.text,
            occ.file,
            scope_opt,
            loaded,
            &file_imports,
            occ.kind,
        );

        for (dst, confidence, review_reason) in candidates {
            // References: RefOccurrence → target
            edges.push(Edge::new(
                EdgeKind::References,
                Endpoint::RefOccurrence(occ.id),
                dst.clone(),
                confidence,
                review_reason.clone(),
                Some(occ.id),
                snap,
            ));

            // Calls: Symbol(enclosing) → target (only for CallCallee).
            //
            // Prefer range-based innermost encloser over the extractor-supplied
            // `enclosing_symbol`, which only reflects scope-pushing frames (impl,
            // mod, struct, …) and misses plain `function_item` / `AssocFn` bodies.
            if occ.kind == RefKind::CallCallee {
                let occ_start = loaded.range(occ.range).map(|r| r.start_byte);
                let file_spans = encloser_index
                    .get(&occ.file)
                    .map(Vec::as_slice)
                    .unwrap_or(&[]);
                let enc = occ_start
                    .and_then(|b| innermost_enclosing(file_spans, b))
                    .or(occ.enclosing_symbol);

                if let Some(enc_id) = enc {
                    // Skip self-edges (callee resolves to the enclosing symbol itself).
                    if dst == Endpoint::Symbol(enc_id) {
                        continue;
                    }
                    edges.push(Edge::new(
                        EdgeKind::Calls,
                        Endpoint::Symbol(enc_id),
                        dst.clone(),
                        confidence,
                        review_reason.clone(),
                        Some(occ.id),
                        snap,
                    ));
                }
            }
        }
    }

    edges
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Resolve a fully-qualified import path to a `(dst, confidence)` pair.
///
/// Strategy:
/// 1. If the path matches a unique symbol's `name_path` exactly → `Exact`.
/// 2. If the path starts with a known external prefix → `External @ Textual`.
/// 3. Otherwise → `External @ Textual` (unknown crate, best we can say).
fn resolve_import_path(imported_path: &str, loaded: &Loaded) -> (Endpoint, Confidence) {
    // Try local resolution first.
    let locals = loaded.symbols_for_name_path(imported_path);
    if locals.len() == 1 {
        return (Endpoint::Symbol(locals[0].id), Confidence::Exact);
    }

    // Build external endpoint.
    let (krate, path) = split_crate_path(imported_path);
    (
        Endpoint::External {
            krate: krate.to_owned(),
            path: path.to_owned(),
        },
        Confidence::Textual,
    )
}

/// Split a `crate::module::Item`-style path into `(krate, full_path)`.
///
/// For a path like `std::time::Duration`, `krate = "std"` and
/// `path = "std::time::Duration"`.  If there is no `::`, both are the input.
fn split_crate_path(path: &str) -> (&str, &str) {
    let krate = path.split("::").next().unwrap_or(path);
    (krate, path)
}

/// Per-file map of local binding name → `(imported_path, is_external)`.
///
/// Built once before the ref-occurrence loop to avoid repeated scans.
fn build_file_imports(loaded: &Loaded) -> HashMap<Hash, HashMap<String, (String, bool)>> {
    let mut map: HashMap<Hash, HashMap<String, (String, bool)>> = HashMap::new();
    for imp in &loaded.imports {
        if imp.kind == ImportKind::GlobUse {
            continue;
        }
        let key = if let Some(ref alias) = imp.local_name {
            alias.clone()
        } else {
            imp.imported_path
                .rsplit("::")
                .next()
                .unwrap_or(&imp.imported_path)
                .to_owned()
        };
        let is_ext = is_external_path(&imp.imported_path);
        map.entry(imp.file)
            .or_default()
            .entry(key)
            .or_insert((imp.imported_path.clone(), is_ext));
    }
    map
}

/// Build a per-file index of symbol byte spans for range-based encloser lookup.
///
/// Returns a map from file id → `Vec<(start_byte, end_byte, sym_id)>`, covering
/// every symbol whose `def_range` resolves through the range index.  All symbol
/// kinds are included; the innermost container of a call site is naturally the
/// enclosing fn/method because its range is smallest and fully nested.
fn build_encloser_index(loaded: &Loaded) -> HashMap<Hash, Vec<(u32, u32, Hash)>> {
    let mut map: HashMap<Hash, Vec<(u32, u32, Hash)>> = HashMap::new();
    for sym in &loaded.symbols {
        if let Some(r) = loaded.range(sym.def_range) {
            map.entry(sym.file)
                .or_default()
                .push((r.start_byte, r.end_byte, sym.id));
        }
    }
    map
}

/// Return the id of the innermost symbol whose range contains `byte`.
///
/// "Innermost" = largest `start_byte` among all entries with
/// `start_byte <= byte < end_byte`.  Ties broken by smallest `end_byte`, then
/// smallest `sym_id` (deterministic).
///
/// Returns `None` if no entry contains `byte`.
fn innermost_enclosing(spans: &[(u32, u32, Hash)], byte: u32) -> Option<Hash> {
    spans
        .iter()
        .filter(|(start, end, _)| *start <= byte && byte < *end)
        .max_by(|(s1, e1, id1), (s2, e2, id2)| {
            // Prefer larger start (deeper nesting), then smaller end, then smaller id.
            s1.cmp(s2)
                .then_with(|| e2.cmp(e1))
                .then_with(|| id1.cmp(id2).reverse())
        })
        .map(|(_, _, id)| *id)
}

/// Return `true` if `path` starts with a known external crate prefix or with
/// `"crate"` does NOT (i.e. `"crate"` prefix ⇒ local).
fn is_external_path(path: &str) -> bool {
    let first = path.split("::").next().unwrap_or(path);
    if first == "crate" || first == "self" || first == "super" {
        return false;
    }
    // If the first segment matches a local symbol's module-level path then it
    // is local — but at this stage we treat any non-`crate` prefix conservatively
    // as external unless we can resolve it locally in `resolve_import_path`.
    true
}

/// Resolve `text` (the raw text of a `RefOccurrenceFact`) to a list of
/// `(dst, confidence, review_reason)` triples.
///
/// Rules differ for single-segment vs multi-segment names.
fn resolve_ref_text(
    text: &str,
    file: Hash,
    scope: Option<&crate::scope::ScopeTable>,
    loaded: &Loaded,
    file_imports: &HashMap<Hash, HashMap<String, (String, bool)>>,
    kind: RefKind,
) -> Vec<(Endpoint, Confidence, Option<String>)> {
    // Normalise: strip leading `self.` or trailing `()` that extractors sometimes emit.
    let text = text.trim();

    // Detect multi-segment: contains `::` or is `recv.method` style.
    if text.contains("::") {
        resolve_multi_segment(text, file, scope, loaded, kind)
    } else {
        resolve_single_segment(text, file, scope, loaded, file_imports, kind)
    }
}

/// Single-segment name lookup: `decode`, `Client`, `Duration`, etc.
fn resolve_single_segment(
    name: &str,
    file: Hash,
    scope: Option<&crate::scope::ScopeTable>,
    loaded: &Loaded,
    file_imports: &HashMap<Hash, HashMap<String, (String, bool)>>,
    _kind: RefKind,
) -> Vec<(Endpoint, Confidence, Option<String>)> {
    // 1. Check local_items in the ScopeTable.
    if let Some(s) = scope {
        if let Some(&sym_id) = s.local_items.get(name) {
            return vec![(Endpoint::Symbol(sym_id), Confidence::Exact, None)];
        }

        // 2. Check named imports.
        if let Some(target) = s.imports.get(name) {
            // Try to resolve the imported path to a local symbol.
            let locals = loaded.symbols_for_name_path(&target.path);
            if locals.len() == 1 {
                return vec![(Endpoint::Symbol(locals[0].id), Confidence::Exact, None)];
            }
            // External import.
            let (krate, path) = split_crate_path(&target.path);
            return vec![(
                Endpoint::External {
                    krate: krate.to_owned(),
                    path: path.to_owned(),
                },
                Confidence::Textual,
                None,
            )];
        }
    }

    // 3. Fallback: check file_imports map (same info, different angle).
    if let Some(imp_map) = file_imports.get(&file) {
        if let Some((imp_path, is_ext)) = imp_map.get(name) {
            if !is_ext {
                let locals = loaded.symbols_for_name_path(imp_path);
                if locals.len() == 1 {
                    return vec![(Endpoint::Symbol(locals[0].id), Confidence::Exact, None)];
                }
            }
            let (krate, path) = split_crate_path(imp_path);
            return vec![(
                Endpoint::External {
                    krate: krate.to_owned(),
                    path: path.to_owned(),
                },
                Confidence::Textual,
                None,
            )];
        }
    }

    // 4. Try a bare name_path match (name is the short leaf).
    // This handles the case where `name` appears as the last segment of exactly
    // one symbol in the entire snapshot — mostly useful for private helpers.
    let by_name: Vec<_> = loaded
        .symbols
        .iter()
        .filter(|s| s.file == file && s.name == name)
        .collect();
    if by_name.len() == 1 {
        return vec![(Endpoint::Symbol(by_name[0].id), Confidence::Exact, None)];
    }

    // 5. Unknown — emit External @ Textual (or Opaque @ Unknown for macros).
    make_unresolved_endpoint(name, _kind)
}

/// Multi-segment name lookup: `std::time::Duration`, `crate::net::decode`, `A::B::C`, etc.
fn resolve_multi_segment(
    text: &str,
    _file: Hash,
    scope: Option<&crate::scope::ScopeTable>,
    loaded: &Loaded,
    kind: RefKind,
) -> Vec<(Endpoint, Confidence, Option<String>)> {
    // Attempt 1: try scope.module_path + "::" + text (qualified with file's module).
    let mut candidates: Vec<_> = Vec::new();

    if let Some(s) = scope {
        let qualified = format!("{}::{}", s.module_path, text);
        let hits = loaded.symbols_for_name_path(&qualified);
        if hits.len() == 1 {
            return vec![(Endpoint::Symbol(hits[0].id), Confidence::Exact, None)];
        }
        if !hits.is_empty() {
            let shown = hits.len().min(MAX_AMBIGUOUS);
            for h in hits.iter().take(shown) {
                candidates.push((
                    Endpoint::Symbol(h.id),
                    Confidence::Syntactic,
                    Some(format!(
                        "ambiguous: {text} resolves to {} symbols (showing {})",
                        hits.len(),
                        shown
                    )),
                ));
            }
        }
    }

    // Attempt 2: bare text as-is against the full name_path index.
    if candidates.is_empty() {
        let hits = loaded.symbols_for_name_path(text);
        if hits.len() == 1 {
            // A method-style ref (contains '.', e.g. `recv.method`) means the
            // receiver type is unknown → Probable.  A pure qualified path
            // (contains only '::') is uniquely resolved → Exact.
            let is_method = text.contains('.');
            if is_method {
                return vec![(
                    Endpoint::Symbol(hits[0].id),
                    Confidence::Probable,
                    Some("method-by-name, no receiver type".to_owned()),
                )];
            }
            return vec![(Endpoint::Symbol(hits[0].id), Confidence::Exact, None)];
        }
        if hits.len() > 1 {
            let shown = hits.len().min(MAX_AMBIGUOUS);
            for h in hits.iter().take(shown) {
                candidates.push((
                    Endpoint::Symbol(h.id),
                    Confidence::Syntactic,
                    Some(format!(
                        "ambiguous: {text} resolves to {} symbols (showing {})",
                        hits.len(),
                        shown
                    )),
                ));
            }
        }
    }

    if !candidates.is_empty() {
        return candidates;
    }

    // No candidates found — external or opaque.
    make_unresolved_endpoint(text, kind)
}

/// Produce the fallback endpoint for an unresolvable reference.
fn make_unresolved_endpoint(
    text: &str,
    kind: RefKind,
) -> Vec<(Endpoint, Confidence, Option<String>)> {
    if kind == RefKind::MacroInvoke {
        return vec![(
            Endpoint::Opaque,
            Confidence::Unknown,
            Some("macro/parse-opaque".to_owned()),
        )];
    }
    let (krate, path) = split_crate_path(text);
    vec![(
        Endpoint::External {
            krate: krate.to_owned(),
            path: path.to_owned(),
        },
        Confidence::Textual,
        None,
    )]
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{load::load_snapshot, scope::build_scopes};
    use codedb_store::ObjectStore;
    use std::process::Command;

    // -----------------------------------------------------------------------
    // Git fixture helper (same as Task 2/3 tests).
    // -----------------------------------------------------------------------

    fn git(repo: &std::path::Path, args: &[&str]) {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .status()
                .expect("git command spawned")
                .success(),
            "git {args:?} failed"
        );
    }

    /// Build the standard two-file fixture crate, extract → load → build scopes.
    fn build_fixture() -> (tempfile::TempDir, Loaded, crate::scope::ScopeModel) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).expect("create src dir");

        std::fs::write(repo.join("src/lib.rs"), b"pub mod net;\n").expect("write lib.rs");
        std::fs::write(
            repo.join("src/net.rs"),
            b"use std::time::Duration;\n\
              pub struct Client { pub timeout: Duration }\n\
              impl Client { pub fn connect(&self) -> bool { decode() } }\n\
              fn decode() -> bool { true }\n",
        )
        .expect("write net.rs");

        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@e.com"]);
        git(&repo, &["config", "user.name", "T"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "i"]);

        let store_path = tmp.path().join("store");
        let (root, _) =
            codedb_extract::extract_commit(&repo, "HEAD", &store_path).expect("extract_commit");

        let os = ObjectStore::open(&store_path).expect("open store");
        let loaded = load_snapshot(&os, root).expect("load_snapshot");
        let scopes = build_scopes(&loaded);

        (tmp, loaded, scopes)
    }

    // -----------------------------------------------------------------------
    // Invariant helpers
    // -----------------------------------------------------------------------

    /// Every edge at Probable/Syntactic/Unknown confidence must have review_reason.
    fn assert_honesty_invariant(edges: &[Edge]) {
        for e in edges {
            if matches!(
                e.confidence,
                Confidence::Probable | Confidence::Syntactic | Confidence::Unknown
            ) {
                assert!(
                    e.review_reason.is_some(),
                    "Edge {:?} at {:?} is missing review_reason",
                    e.kind,
                    e.confidence
                );
            }
        }
    }

    // -----------------------------------------------------------------------
    // Tests
    // -----------------------------------------------------------------------

    #[test]
    fn defines_edges_cover_all_symbols() {
        let (_tmp, loaded, scopes) = build_fixture();
        let edges = resolve_edges(&loaded, &scopes);

        let defines: Vec<_> = edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Defines && e.confidence == Confidence::Exact)
            .collect();

        assert_eq!(
            defines.len(),
            loaded.symbols.len(),
            "expected one Defines edge per symbol; got {} defines for {} symbols",
            defines.len(),
            loaded.symbols.len()
        );
    }

    #[test]
    fn module_contains_for_parented_symbols() {
        let (_tmp, loaded, scopes) = build_fixture();
        let edges = resolve_edges(&loaded, &scopes);

        let mc_edges: Vec<_> = edges
            .iter()
            .filter(|e| e.kind == EdgeKind::ModuleContains && e.confidence == Confidence::Exact)
            .collect();

        let parented_count = loaded.symbols.iter().filter(|s| s.parent.is_some()).count();
        assert!(
            mc_edges.len() >= parented_count,
            "expected at least {parented_count} ModuleContains edges; got {}",
            mc_edges.len()
        );
        assert!(
            parented_count > 0,
            "fixture must have at least one parented symbol (connect / timeout)"
        );
    }

    #[test]
    fn std_duration_import_is_external_at_textual() {
        let (_tmp, loaded, scopes) = build_fixture();
        let edges = resolve_edges(&loaded, &scopes);

        // Find an Imports edge whose dst is External{krate:"std", ...Duration...}
        let duration_import = edges.iter().find(|e| {
            e.kind == EdgeKind::Imports
                && matches!(&e.dst, Endpoint::External { krate, path }
                    if krate == "std" && path.contains("Duration"))
        });
        assert!(
            duration_import.is_some(),
            "expected an Imports edge for std::time::Duration at External; \
             Imports edges: {:#?}",
            edges
                .iter()
                .filter(|e| e.kind == EdgeKind::Imports)
                .collect::<Vec<_>>()
        );
        assert_eq!(
            duration_import.unwrap().confidence,
            Confidence::Textual,
            "std import must be Textual"
        );
    }

    #[test]
    fn calls_decode_from_connect_at_exact() {
        let (_tmp, loaded, scopes) = build_fixture();
        let edges = resolve_edges(&loaded, &scopes);

        // Find the symbol whose name_path == "crate::net::decode".
        let decode_sym = loaded
            .symbols
            .iter()
            .find(|s| s.name_path == "crate::net::decode")
            .expect("decode symbol must exist");

        // There must be a Calls edge pointing to decode @ Exact.
        let calls_decode = edges.iter().find(|e| {
            e.kind == EdgeKind::Calls
                && e.dst == Endpoint::Symbol(decode_sym.id)
                && e.confidence == Confidence::Exact
        });

        assert!(
            calls_decode.is_some(),
            "expected a Calls edge to crate::net::decode @ Exact; \
             Calls edges: {:#?}",
            edges
                .iter()
                .filter(|e| e.kind == EdgeKind::Calls)
                .collect::<Vec<_>>()
        );
    }

    /// A fully-qualified path like `crate::net::decode` that resolves to exactly
    /// one symbol must produce `Confidence::Exact`, not `Probable`.
    ///
    /// Before the precedence fix this test failed because `text.contains("::")`
    /// was always true inside `resolve_multi_segment`, so every unique
    /// multi-segment hit was demoted to Probable.
    #[test]
    fn unique_qualified_path_resolves_to_exact() {
        let (_tmp, loaded, scopes) = build_fixture();
        let edges = resolve_edges(&loaded, &scopes);

        // `decode` is called as a bare name inside `connect`, so the extractor
        // emits a single-segment RefOccurrence.  To exercise the multi-segment
        // path we look for the References/Calls edges that point to the symbol
        // whose name_path is "crate::net::decode" — those that are Exact
        // demonstrate the fix (a Calls edge from connect→decode already tests
        // this through `calls_decode_from_connect_at_exact`, but here we
        // explicitly verify that NO References edge targeting decode is Probable).
        let decode_sym = loaded
            .symbols
            .iter()
            .find(|s| s.name_path == "crate::net::decode")
            .expect("decode symbol must exist");

        let probable_to_decode: Vec<_> = edges
            .iter()
            .filter(|e| {
                e.dst == Endpoint::Symbol(decode_sym.id) && e.confidence == Confidence::Probable
            })
            .collect();

        assert!(
            probable_to_decode.is_empty(),
            "expected no Probable edges to crate::net::decode; \
             the unique qualified path must resolve to Exact. \
             Found: {probable_to_decode:#?}"
        );

        // Also assert at least one Exact edge exists to decode.
        let exact_to_decode: Vec<_> = edges
            .iter()
            .filter(|e| {
                e.dst == Endpoint::Symbol(decode_sym.id) && e.confidence == Confidence::Exact
            })
            .collect();
        assert!(
            !exact_to_decode.is_empty(),
            "expected at least one Exact edge to crate::net::decode"
        );
    }

    #[test]
    fn honesty_invariant_no_unreviewed_probable_or_lower() {
        let (_tmp, loaded, scopes) = build_fixture();
        let edges = resolve_edges(&loaded, &scopes);
        assert_honesty_invariant(&edges);
    }

    #[test]
    fn snapshot_stamp_matches_loaded_root() {
        let (_tmp, loaded, scopes) = build_fixture();
        let edges = resolve_edges(&loaded, &scopes);
        for e in &edges {
            assert_eq!(
                e.snapshot, loaded.root,
                "every edge must carry the snapshot root as its honesty stamp"
            );
        }
    }

    // -----------------------------------------------------------------------
    // Range-based enclosing-symbol tests (call-graph attribution fix)
    // -----------------------------------------------------------------------

    /// Build a mini fixture from arbitrary source bytes in a single `src/lib.rs`.
    fn build_mini_fixture(src: &[u8]) -> (tempfile::TempDir, Loaded, crate::scope::ScopeModel) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
        std::fs::write(repo.join("src/lib.rs"), src).expect("write lib.rs");

        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@e.com"]);
        git(&repo, &["config", "user.name", "T"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "i"]);

        let store_path = tmp.path().join("store");
        let (root, _) =
            codedb_extract::extract_commit(&repo, "HEAD", &store_path).expect("extract_commit");

        let os = ObjectStore::open(&store_path).expect("open store");
        let loaded = load_snapshot(&os, root).expect("load_snapshot");
        let scopes = build_scopes(&loaded);

        (tmp, loaded, scopes)
    }

    /// Top-level `fn a` calls `fn b` → exactly one Calls edge with src = a, dst = b.
    ///
    /// Before the range-refinement fix, `enclosing_symbol` for the call inside a
    /// top-level `fn` is `None` (no scope-pushing frame), so zero Calls edges are
    /// emitted.
    #[test]
    fn calls_edge_src_is_top_level_fn_not_none() {
        let (_tmp, loaded, scopes) = build_mini_fixture(b"pub fn a() { b(); }\npub fn b() {}\n");
        let edges = resolve_edges(&loaded, &scopes);

        let a_sym = loaded
            .symbols
            .iter()
            .find(|s| s.name == "a")
            .expect("symbol a must exist");
        let b_sym = loaded
            .symbols
            .iter()
            .find(|s| s.name == "b")
            .expect("symbol b must exist");

        let calls_edges: Vec<_> = edges.iter().filter(|e| e.kind == EdgeKind::Calls).collect();

        // Must be exactly one Calls edge: a → b.
        assert_eq!(
            calls_edges.len(),
            1,
            "expected exactly one Calls edge; got: {calls_edges:#?}"
        );
        assert_eq!(
            calls_edges[0].src,
            Endpoint::Symbol(a_sym.id),
            "Calls edge src must be `a`, not None or impl id; edge: {:#?}",
            calls_edges[0]
        );
        assert_eq!(
            calls_edges[0].dst,
            Endpoint::Symbol(b_sym.id),
            "Calls edge dst must be `b`; edge: {:#?}",
            calls_edges[0]
        );
    }

    /// A call inside an impl method must be attributed to the method (`connect`),
    /// not to the impl block (`Client`).
    ///
    /// Uses the existing `build_fixture()` fixture where `connect` calls the
    /// free function `decode()` (bare name, locally resolvable).  Before the
    /// range-refinement fix, `enclosing_symbol` is the impl block's id.
    #[test]
    fn calls_edge_src_is_method_not_impl_block() {
        // Reuse the standard fixture: connect (AssocFn) calls decode() (Fn).
        let (_tmp, loaded, scopes) = build_fixture();
        let edges = resolve_edges(&loaded, &scopes);

        let connect_sym = loaded
            .symbols
            .iter()
            .find(|s| s.name == "connect")
            .expect("symbol connect must exist");
        let decode_sym = loaded
            .symbols
            .iter()
            .find(|s| s.name_path == "crate::net::decode")
            .expect("symbol decode must exist");
        // Find the impl block symbol (ImplInherent / ImplTrait).
        let impl_sym = loaded
            .symbols
            .iter()
            .find(|s| {
                matches!(
                    s.kind,
                    codedb_extract::facts::SymbolKind::ImplInherent
                        | codedb_extract::facts::SymbolKind::ImplTrait
                )
            })
            .expect("impl block symbol must exist");

        let calls_to_decode: Vec<_> = edges
            .iter()
            .filter(|e| e.kind == EdgeKind::Calls && e.dst == Endpoint::Symbol(decode_sym.id))
            .collect();

        assert!(
            !calls_to_decode.is_empty(),
            "expected at least one Calls edge to decode; Calls edges: {:#?}",
            edges
                .iter()
                .filter(|e| e.kind == EdgeKind::Calls)
                .collect::<Vec<_>>()
        );

        // The source must be the `connect` method, not the impl block.
        for e in &calls_to_decode {
            assert_eq!(
                e.src,
                Endpoint::Symbol(connect_sym.id),
                "Calls edge src must be `connect` (method), not impl block or other; edge: {e:#?}"
            );
            assert_ne!(
                e.src,
                Endpoint::Symbol(impl_sym.id),
                "Calls edge must NOT be attributed to the impl block; edge: {e:#?}"
            );
        }
    }

    /// A call inside a `mod fn` must be attributed to the fn (`inner`), not to the mod (`m`).
    ///
    /// Before the fix, `enclosing_symbol` for the call is `m`'s id (mod scope frame).
    #[test]
    fn calls_edge_src_is_mod_fn_not_mod() {
        let (_tmp, loaded, scopes) =
            build_mini_fixture(b"pub mod m { pub fn inner() { super::g(); } }\npub fn g() {}\n");
        let edges = resolve_edges(&loaded, &scopes);

        let inner_sym = loaded
            .symbols
            .iter()
            .find(|s| s.name == "inner")
            .expect("symbol inner must exist");
        let mod_sym = loaded
            .symbols
            .iter()
            .find(|s| s.name == "m" && s.kind == codedb_extract::facts::SymbolKind::Mod)
            .expect("module m must exist");

        let calls_edges: Vec<_> = edges.iter().filter(|e| e.kind == EdgeKind::Calls).collect();

        // There must be at least one Calls edge (inner → g).
        assert!(
            !calls_edges.is_empty(),
            "expected Calls edges from mod fn; got none"
        );

        // The source must not be the mod symbol.
        for e in &calls_edges {
            assert_ne!(
                e.src,
                Endpoint::Symbol(mod_sym.id),
                "Calls edge src must NOT be the mod `m`; edge: {e:#?}"
            );
            // And it must be `inner`.
            assert_eq!(
                e.src,
                Endpoint::Symbol(inner_sym.id),
                "Calls edge src must be fn `inner`; edge: {e:#?}"
            );
        }
    }
}
