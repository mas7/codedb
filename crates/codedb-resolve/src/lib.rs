//! CodeDB relationship resolver: Phase-02 facts → typed, confidence-weighted edges.
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod diagnostics;
pub mod edge;
pub mod impls;
pub mod load;
pub mod resolve;
pub mod resolve_snapshot;
pub mod scope;
pub mod tests_cover;

pub use diagnostics::ResolveStats;
pub use edge::{Confidence, Edge, EdgeKind, Endpoint};
pub use impls::derive_implements_trait;
pub use load::{load_snapshot, Loaded};
pub use resolve::resolve_edges;
pub use resolve_snapshot::{resolve_snapshot, ResolveError, ResolveOpts};
pub use scope::{build_scopes, ImportTarget, ScopeModel, ScopeTable};
pub use tests_cover::derive_tests_covers;
