//! CodeDB read-side: in-memory indexes + the six code-native queries.
//!
//! **v1 simplification:** indexes are built in-memory on each query run from
//! the caller-supplied `Snapshot`. Content-addressed index persistence into
//! `manifest.indexes` is deferred — it is a self-contained-snapshot
//! optimisation and is not required for the v1 correctness gate.
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod index;
pub mod query;
pub mod result;

pub use index::{EdgeRef, Indexes, RangeEntry};
pub use result::{QueryMeta, QueryOpts, QueryResult, Scope, SymbolRef};
