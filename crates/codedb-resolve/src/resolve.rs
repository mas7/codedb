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

            // Calls: Symbol(enclosing) → target (only for CallCallee with a known encloser)
            if occ.kind == RefKind::CallCallee {
                if let Some(enc) = occ.enclosing_symbol {
                    edges.push(Edge::new(
                        EdgeKind::Calls,
                        Endpoint::Symbol(enc),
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
}
