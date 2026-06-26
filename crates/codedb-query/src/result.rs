//! Query result types with serde-driven JSON serialization.

use codedb_resolve::Confidence;
use codedb_store::Hash;
use codedb_view::header::ResultViewHeader;
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// Scope
// ---------------------------------------------------------------------------

/// Narrows a query to a subset of the repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Scope {
    /// Query runs over the whole repository.
    WholeRepo,
    /// Query is restricted to one Cargo crate.
    Crate(String),
    /// Query is restricted to one source file (repo-relative path).
    File(String),
    /// Query is restricted to one symbol (by fully-qualified name or id).
    Symbol(String),
}

// ---------------------------------------------------------------------------
// QueryMeta
// ---------------------------------------------------------------------------

/// Metadata attached to every query response.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueryMeta {
    /// The manifest-root hash (hex) the query ran against.
    pub snapshot: String,
    /// The git commit SHA (40-hex) the query ran against.
    pub git_commit: String,
    /// The scope the query was evaluated within.
    pub scope: Scope,
    /// Whether the result was truncated because it exceeded `limit`.
    pub truncated: bool,
    /// How many items matched before the limit was applied.
    pub total_before_limit: u32,
    /// The lowest confidence included in the result, if applicable.
    pub confidence_floor: Option<Confidence>,
    /// Wall-clock time to evaluate the query, in microseconds.
    pub elapsed_micros: u64,
    /// Optional view-header: snapshot provenance + per-file layer info.
    ///
    /// `None` (the default) produces no `view_header` key in JSON output,
    /// preserving backward compatibility with existing consumers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_header: Option<ResultViewHeader>,
}

// ---------------------------------------------------------------------------
// QueryResult
// ---------------------------------------------------------------------------

/// A typed query result: a list of items plus metadata.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueryResult<T> {
    /// The matched items, up to `meta.total_before_limit` truncated by limit.
    pub items: Vec<T>,
    /// Metadata describing provenance, scope, and timing.
    pub meta: QueryMeta,
}

impl<T> QueryResult<T> {
    /// Attach an optional [`ResultViewHeader`] to this result.
    ///
    /// Calling this with `None` is a no-op (the field stays `None`).
    /// Existing callers that don't call this method get `view_header = None`
    /// and produce byte-identical JSON to the pre-header output.
    #[must_use]
    pub fn with_view_header(mut self, header: Option<ResultViewHeader>) -> Self {
        self.meta.view_header = header;
        self
    }
}

// ---------------------------------------------------------------------------
// SymbolRef
// ---------------------------------------------------------------------------

/// A flexible reference to a symbol: either by name-path or by content-addressed id.
#[derive(Clone, Debug)]
pub enum SymbolRef {
    /// Look up by fully-qualified name path (e.g. `"crate::net::Client::connect"`).
    NamePath(String),
    /// Look up by content-addressed logical id.
    Id(Hash),
}

// ---------------------------------------------------------------------------
// QueryOpts
// ---------------------------------------------------------------------------

/// Options shared by all query entry points.
#[derive(Clone, Debug)]
pub struct QueryOpts {
    /// Exclude edges (or symbols) with confidence strictly below this level.
    pub confidence_floor: Confidence,
    /// Maximum number of items to return.
    pub limit: usize,
    /// Restrict the query to this scope.
    pub scope: Scope,
}

impl Default for QueryOpts {
    fn default() -> Self {
        Self {
            confidence_floor: Confidence::Textual,
            limit: 1000,
            scope: Scope::WholeRepo,
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn query_result_serializes_to_json_with_meta_and_items() {
        let meta = QueryMeta {
            snapshot: "abc123".to_owned(),
            git_commit: "a".repeat(40),
            scope: Scope::WholeRepo,
            truncated: false,
            total_before_limit: 1,
            confidence_floor: Some(Confidence::Textual),
            elapsed_micros: 42,
            view_header: None,
        };
        let result = QueryResult {
            items: vec![1u32],
            meta,
        };
        let json = serde_json::to_string(&result).expect("serialize");
        assert!(json.contains("\"meta\""), "must contain 'meta' key");
        assert!(json.contains("\"items\""), "must contain 'items' key");
    }

    #[test]
    fn query_opts_default_confidence_floor_is_textual() {
        let opts = QueryOpts::default();
        assert_eq!(opts.confidence_floor, Confidence::Textual);
    }

    #[test]
    fn query_opts_default_limit_and_scope() {
        let opts = QueryOpts::default();
        assert_eq!(opts.limit, 1000);
        assert_eq!(opts.scope, Scope::WholeRepo);
    }

    #[test]
    fn scope_variants_serialize() {
        let cases: &[Scope] = &[
            Scope::WholeRepo,
            Scope::Crate("my_crate".to_owned()),
            Scope::File("src/lib.rs".to_owned()),
            Scope::Symbol("crate::foo".to_owned()),
        ];
        for s in cases {
            serde_json::to_string(s).expect("serialize scope");
        }
    }

    #[test]
    fn query_meta_confidence_floor_none_serializes() {
        let meta = QueryMeta {
            snapshot: "x".to_owned(),
            git_commit: "b".repeat(40),
            scope: Scope::File("src/main.rs".to_owned()),
            truncated: true,
            total_before_limit: 5000,
            confidence_floor: None,
            elapsed_micros: 1,
            view_header: None,
        };
        let json = serde_json::to_string(&meta).expect("serialize");
        assert!(json.contains("\"confidence_floor\":null"));
    }

    // -----------------------------------------------------------------------
    // Task 5 differential tests
    // -----------------------------------------------------------------------

    fn make_meta(view_header: Option<ResultViewHeader>) -> QueryMeta {
        QueryMeta {
            snapshot: "snap".to_owned(),
            git_commit: "c".repeat(40),
            scope: Scope::WholeRepo,
            truncated: false,
            total_before_limit: 0,
            confidence_floor: None,
            elapsed_micros: 0,
            view_header,
        }
    }

    fn make_durable_view(files: Vec<(&str, &[u8])>) -> codedb_view::effective::EffectiveView {
        use codedb_view::{
            effective::resolve,
            layer::{DurableSnapshot, EditorOverlay, WorktreeOverlay},
            version::RepoPath,
        };
        let base = codedb_store::Hash::of(b"base");
        let durable = DurableSnapshot::from_files(
            base,
            files
                .into_iter()
                .map(|(p, b)| (RepoPath::new(p), codedb_store::Hash::of(b)))
                .collect::<Vec<_>>(),
        );
        resolve(
            &durable,
            &WorktreeOverlay::default(),
            &EditorOverlay::default(),
        )
    }

    #[test]
    fn query_result_with_no_view_header_has_no_view_header_key_in_json() {
        // The canonical "backward-compatible" check: view_header=None → key absent.
        let meta = make_meta(None);
        let result = QueryResult {
            items: Vec::<u32>::new(),
            meta,
        };
        let json = serde_json::to_string(&result).expect("serialize");
        assert!(
            !json.contains("view_header"),
            "view_header=None must produce no 'view_header' key in JSON; got: {json}"
        );
    }

    #[test]
    fn query_result_with_some_view_header_gains_view_header_key_in_json() {
        use codedb_view::{header::header_for, version::RepoPath};
        let view = make_durable_view(vec![("a.rs", b"alpha")]);
        let header = header_for(&view, &[RepoPath::new("a.rs")]);
        let meta = make_meta(Some(header));
        let result = QueryResult {
            items: Vec::<u32>::new(),
            meta,
        };
        let json = serde_json::to_string(&result).expect("serialize");
        assert!(
            json.contains("view_header"),
            "view_header=Some(..) must produce 'view_header' key in JSON; got: {json}"
        );
    }

    #[test]
    fn with_view_header_none_does_not_change_json_vs_baseline() {
        // Building via with_view_header(None) must produce identical JSON to
        // constructing without calling with_view_header at all.
        let baseline = QueryResult {
            items: vec![42u32],
            meta: make_meta(None),
        };
        let built = QueryResult {
            items: vec![42u32],
            meta: make_meta(None),
        }
        .with_view_header(None);

        let json_baseline = serde_json::to_string(&baseline).expect("serialize");
        let json_built = serde_json::to_string(&built).expect("serialize");
        assert_eq!(
            json_baseline, json_built,
            "with_view_header(None) must be byte-identical to baseline"
        );
    }

    #[test]
    fn with_view_header_some_attaches_header_with_durable_inputs() {
        use codedb_view::{
            header::header_for,
            version::{LayerKind, RepoPath},
        };
        let view = make_durable_view(vec![("a.rs", b"a"), ("b.rs", b"b")]);
        let touched = [RepoPath::new("a.rs"), RepoPath::new("b.rs")];
        let header = header_for(&view, &touched);

        assert_eq!(header.layers_in_play, vec![LayerKind::Durable]);
        assert_eq!(header.inputs.len(), 2);

        let result = QueryResult {
            items: Vec::<u32>::new(),
            meta: make_meta(None),
        }
        .with_view_header(Some(header.clone()));

        assert_eq!(result.meta.view_header.as_ref(), Some(&header));
        let json = serde_json::to_string(&result).expect("serialize");
        assert!(
            json.contains("\"Durable\""),
            "JSON must contain Durable layer"
        );
    }
}
