//! Incremental extraction overlay for CodeDB v2.
//!
//! This crate re-extracts one changed file into an overlay that shadows stale
//! facts, providing a result proven bit-for-bit equal to a full rebuild without
//! rebuilding the entire store.
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod delta;
pub mod extract;
pub mod incident;
pub mod materialize;
pub mod shadow;
pub mod view_facts;
