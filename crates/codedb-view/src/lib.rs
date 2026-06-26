//! Overlay-view substrate for CodeDB v2 freshness.
//!
//! Provides pure in-memory data structures for layering live code state across
//! three priority tiers: Durable (committed), Worktree (on-disk edits), and
//! Editor (in-memory buffer). No I/O, no async.
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod effective;
pub mod guard;
pub mod header;
pub mod layer;
pub mod stamp;
pub mod version;
