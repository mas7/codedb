//! CodeDB read-side: in-memory indexes + the six code-native queries.
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod index;
pub mod query;
pub mod result;
