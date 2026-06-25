//! CodeDB Rust extractor: tree-sitter → File/Range/Symbol/Import/RefOccurrence facts.
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod coords;
pub mod facts;
pub mod walk;
