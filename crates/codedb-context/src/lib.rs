//! CodeDB `context_for_task`: structural-only context packets (seed → typed expansion → rank → pack).
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod advisory;
pub mod beliefs;
pub mod context;
pub mod contracts;
pub mod expand;
pub mod frontier;
pub mod pack;
pub mod packet;
pub mod rank;

pub use codedb_locate::extract_identifiers;
