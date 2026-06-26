//! Write-barrier for CodeDB v2.
//!
//! Enforces freshness before a write reaches the store: a write is blocked
//! when the [`codedb_context::packet::ContextPacket`] used to produce the
//! write contains facts that are no longer fresh against the current
//! [`codedb_view::effective::EffectiveView`].
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod barrier;
pub mod packet_view;
pub mod stale;
