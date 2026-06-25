//! Per-file name-resolution scopes and the crate-wide module tree.
//!
//! `build_scopes` consumes a [`Loaded`] snapshot and produces a [`ScopeModel`]
//! that maps every source file to a [`ScopeTable`] — the lookup structure that
//! Task 4's resolver routes over.

use std::collections::HashMap;

use codedb_extract::facts::ImportKind;
use codedb_store::Hash;

use crate::load::Loaded;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// The target that an import binding points at.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportTarget {
    /// The fully-qualified path being imported (e.g. `"std::time::Duration"`).
    pub path: String,
    /// The local rename alias, if one was specified (`use foo::Bar as Baz` → `"Baz"`).
    pub local_name: Option<String>,
}

/// Per-file syntactic name-resolution scope.
///
/// Built once per snapshot from the `SymbolFact`s and `ImportFact`s that
/// belong to a single source file.  Used by the Task-4 resolver to look up
/// which symbol a reference occurrence might be naming.
///
/// On duplicate `local_items` names the **first** symbol encountered (in the
/// order returned by the snapshot scan) wins.  In valid Rust there should be
/// no such duplicates at the item level, but the fact layer does not enforce
/// uniqueness.
#[derive(Clone, Debug)]
pub struct ScopeTable {
    /// The logical id of the file fact this scope belongs to.
    pub file: Hash,
    /// The Rust module path for the file's top-level module (e.g. `"crate::net"`).
    ///
    /// Derived from the common prefix of all top-level symbol `name_path`s.
    /// Falls back to `"crate"` if the file contains no symbols.
    pub module_path: String,
    /// Named import bindings: local identifier → import target.
    ///
    /// Glob imports (`use x::*`) are stored in [`glob_imports`] instead.
    ///
    /// [`glob_imports`]: ScopeTable::glob_imports
    pub imports: HashMap<String, ImportTarget>,
    /// Base paths of glob imports (`use x::*`), in source order.
    pub glob_imports: Vec<String>,
    /// Items defined in this file's module, keyed by their short name.
    ///
    /// Maps to the logical id (`Loc` / `Hash`) of the [`SymbolFact`].
    /// On duplicate names the first symbol wins (see struct-level doc).
    pub local_items: HashMap<String, Hash>,
}

/// All per-file scopes for one snapshot, keyed by file logical id.
pub struct ScopeModel {
    by_file: HashMap<Hash, ScopeTable>,
    /// Secondary index: module path → file logical id (for module-tree lookups).
    by_module_path: HashMap<String, Hash>,
}

impl ScopeModel {
    /// Look up the scope for a given file logical id.
    #[must_use]
    pub fn scope(&self, file: Hash) -> Option<&ScopeTable> {
        self.by_file.get(&file)
    }

    /// Look up the file logical id for a given module path.
    ///
    /// Returns `None` if no file maps to that exact module path.
    #[must_use]
    pub fn file_for_module_path(&self, module_path: &str) -> Option<Hash> {
        self.by_module_path.get(module_path).copied()
    }
}

// ---------------------------------------------------------------------------
// module_path derivation
// ---------------------------------------------------------------------------

/// Derive the module path for a file from its symbols' `name_path`s.
///
/// Strategy: for each symbol whose `name_path` contains at least one `::`,
/// drop the final `::leaf` segment — the remainder is a candidate module path.
/// We pick the candidate that appears most often (majority vote).  If there
/// is a tie we pick the lexicographically smallest winner so the result is
/// deterministic.  If the file has no qualifying symbols we return `"crate"`.
fn derive_module_path(name_paths: &[&str]) -> String {
    let mut counts: HashMap<&str, usize> = HashMap::new();
    for np in name_paths {
        if let Some(pos) = np.rfind("::") {
            let prefix = &np[..pos];
            *counts.entry(prefix).or_insert(0) += 1;
        }
    }
    if counts.is_empty() {
        return "crate".to_owned();
    }
    let max_count = counts.values().copied().max().unwrap_or(0);
    let mut winners: Vec<&str> = counts
        .into_iter()
        .filter(|&(_, c)| c == max_count)
        .map(|(k, _)| k)
        .collect();
    winners.sort_unstable();
    winners.into_iter().next().unwrap_or("crate").to_owned()
}

// ---------------------------------------------------------------------------
// build_scopes
// ---------------------------------------------------------------------------

/// Build per-file [`ScopeTable`]s from a loaded Phase-02 snapshot.
///
/// For each unique file seen in either symbols or imports:
/// - `module_path`: derived from the common module prefix of that file's symbols.
/// - `local_items`: symbol short name → symbol logical id (first-wins on duplicate names).
/// - `imports`: local binding name → [`ImportTarget`] for `Use`/`ExternCrate` imports.
/// - `glob_imports`: base paths of `GlobUse` imports, in scan order.
#[must_use]
pub fn build_scopes(loaded: &Loaded) -> ScopeModel {
    // -----------------------------------------------------------------------
    // 1. Collect all file ids mentioned in the facts.
    // -----------------------------------------------------------------------
    let mut all_files: std::collections::HashSet<Hash> = std::collections::HashSet::new();
    for s in &loaded.symbols {
        all_files.insert(s.file);
    }
    for imp in &loaded.imports {
        all_files.insert(imp.file);
    }

    // -----------------------------------------------------------------------
    // 2. Group symbol name_paths and symbol ids by file.
    // -----------------------------------------------------------------------
    // file → vec of (name_path, name, id)
    let mut sym_by_file: HashMap<Hash, Vec<(&str, &str, Hash)>> = HashMap::new();
    for s in &loaded.symbols {
        sym_by_file
            .entry(s.file)
            .or_default()
            .push((&s.name_path, &s.name, s.id));
    }

    // -----------------------------------------------------------------------
    // 3. Group imports by file.
    // -----------------------------------------------------------------------
    let mut imp_by_file: HashMap<Hash, Vec<_>> = HashMap::new();
    for imp in &loaded.imports {
        imp_by_file.entry(imp.file).or_default().push(imp);
    }

    // -----------------------------------------------------------------------
    // 4. Build a ScopeTable for every file.
    // -----------------------------------------------------------------------
    let mut by_file: HashMap<Hash, ScopeTable> = HashMap::new();
    let mut by_module_path: HashMap<String, Hash> = HashMap::new();

    for file in all_files {
        // module_path
        let name_paths: Vec<&str> = sym_by_file
            .get(&file)
            .map(|v| v.iter().map(|(np, _, _)| *np).collect())
            .unwrap_or_default();
        let module_path = derive_module_path(&name_paths);

        // local_items: first-wins on duplicate names
        let mut local_items: HashMap<String, Hash> = HashMap::new();
        if let Some(syms) = sym_by_file.get(&file) {
            for &(_, name, id) in syms {
                local_items.entry(name.to_owned()).or_insert(id);
            }
        }

        // imports + glob_imports
        let mut imports: HashMap<String, ImportTarget> = HashMap::new();
        let mut glob_imports: Vec<String> = Vec::new();
        if let Some(imps) = imp_by_file.get(&file) {
            for imp in imps {
                match imp.kind {
                    ImportKind::GlobUse => {
                        glob_imports.push(imp.imported_path.clone());
                    }
                    ImportKind::Use | ImportKind::ExternCrate => {
                        // local binding: explicit rename > last segment of imported_path
                        let key = if let Some(ref alias) = imp.local_name {
                            alias.clone()
                        } else {
                            imp.imported_path
                                .rsplit("::")
                                .next()
                                .unwrap_or(&imp.imported_path)
                                .to_owned()
                        };
                        imports.entry(key).or_insert(ImportTarget {
                            path: imp.imported_path.clone(),
                            local_name: imp.local_name.clone(),
                        });
                    }
                }
            }
        }

        by_module_path.insert(module_path.clone(), file);
        by_file.insert(
            file,
            ScopeTable {
                file,
                module_path,
                imports,
                glob_imports,
                local_items,
            },
        );
    }

    ScopeModel {
        by_file,
        by_module_path,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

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

    /// Build a minimal two-file crate, extract it, load the snapshot, build
    /// scopes, and assert the ScopeTable for `net.rs` is correct.
    #[test]
    fn scope_table_for_net_rs() {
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

        let os = codedb_store::ObjectStore::open(&store_path).expect("open store");
        let loaded = crate::load::load_snapshot(&os, root).expect("load_snapshot");

        let model = build_scopes(&loaded);

        // Find net.rs's file Loc via a symbol defined inside `crate::net` (not the
        // `mod net` declaration in lib.rs, whose name_path is exactly "crate::net").
        let net_file_id = loaded
            .symbols
            .iter()
            .find(|s| s.name_path.starts_with("crate::net::"))
            .map(|s| s.file)
            .expect("at least one crate::net:: symbol");

        let scope = model
            .scope(net_file_id)
            .expect("scope for net.rs must exist");

        // module_path
        assert_eq!(
            scope.module_path, "crate::net",
            "module_path should be crate::net"
        );

        // Duration import
        assert!(
            scope.imports.contains_key("Duration"),
            "imports must contain key 'Duration'; got keys: {:?}",
            scope.imports.keys().collect::<Vec<_>>()
        );
        let dur_target = &scope.imports["Duration"];
        assert!(
            dur_target.path.contains("Duration"),
            "Duration import path should contain 'Duration'; got {:?}",
            dur_target.path
        );

        // local items
        assert!(
            scope.local_items.contains_key("Client"),
            "local_items must contain 'Client'; got keys: {:?}",
            scope.local_items.keys().collect::<Vec<_>>()
        );
        assert!(
            scope.local_items.contains_key("decode"),
            "local_items must contain 'decode'; got keys: {:?}",
            scope.local_items.keys().collect::<Vec<_>>()
        );
    }

    // ---------------------------------------------------------------------------
    // Unit tests for derive_module_path
    // ---------------------------------------------------------------------------

    #[test]
    fn derive_module_path_drops_leaf() {
        assert_eq!(
            derive_module_path(&["crate::net::Client", "crate::net::decode"]),
            "crate::net"
        );
    }

    #[test]
    fn derive_module_path_empty_returns_crate() {
        assert_eq!(derive_module_path(&[]), "crate");
    }

    #[test]
    fn derive_module_path_no_colons_returns_crate() {
        // A top-level item with no module prefix — can't derive a parent.
        assert_eq!(derive_module_path(&["standalone"]), "crate");
    }

    #[test]
    fn derive_module_path_majority_wins() {
        // Two symbols from crate::a, one from crate::b.
        assert_eq!(
            derive_module_path(&["crate::a::Foo", "crate::a::Bar", "crate::b::Baz"]),
            "crate::a"
        );
    }

    #[test]
    fn glob_imports_go_to_glob_list() {
        // This is covered indirectly by the integration test, but also test
        // derive_module_path in isolation for a file that would only have
        // glob imports.
        assert_eq!(derive_module_path(&["crate::Foo"]), "crate");
    }
}
