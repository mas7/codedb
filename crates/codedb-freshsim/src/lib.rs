//! Freshness simulator for CodeDB v2.
//!
//! Integrates all v2 crates to measure catch-rate, latency, and equivalence.
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod gate;
pub mod ground_truth;
pub mod latency;
pub mod metrics;
pub mod sim;
