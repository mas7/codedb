//! CodeDB relationship resolver: Phase-02 facts → typed, confidence-weighted edges.
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod edge;
pub mod load;

pub use edge::{Confidence, Edge, EdgeKind, Endpoint};
pub use load::{load_snapshot, Loaded};
