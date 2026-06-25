//! Query result types with serde-driven JSON serialization.

use codedb_resolve::Confidence;
use codedb_store::Hash;
use serde::Serialize;

// ---------------------------------------------------------------------------
// Scope
// ---------------------------------------------------------------------------

/// Narrows a query to a subset of the repository.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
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
#[derive(Clone, Debug, Serialize)]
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
}

// ---------------------------------------------------------------------------
// QueryResult
// ---------------------------------------------------------------------------

/// A typed query result: a list of items plus metadata.
#[derive(Clone, Debug, Serialize)]
pub struct QueryResult<T> {
    /// The matched items, up to `meta.total_before_limit` truncated by limit.
    pub items: Vec<T>,
    /// Metadata describing provenance, scope, and timing.
    pub meta: QueryMeta,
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
        };
        let json = serde_json::to_string(&meta).expect("serialize");
        assert!(json.contains("\"confidence_floor\":null"));
    }
}
