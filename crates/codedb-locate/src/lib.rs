//! CodeDB `locate_core`: the validated LOCATE retrieval core — seed → rank → pack,
//! producing a `LocatePacket`. Structural graph expansion, freshness, and memory
//! are layers that live in other crates and compose on top of this core.
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod locate;
pub mod pack;
pub mod packet;
pub mod rank;
pub mod seed;

pub use locate::locate_core;
pub use pack::est_tokens;
pub use seed::extract_identifiers;
