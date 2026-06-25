//! CodeDB v1 git-replay benchmark instrument (harness + gate evaluator).
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod baseline;
pub mod ground_truth;
pub mod replay;
pub mod snapshot;
pub mod tokens;
pub mod types;
