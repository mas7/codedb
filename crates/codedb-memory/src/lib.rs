//! `codedb-memory` — the single disciplined write path for all provenance in CodeDB v3.
//!
//! This crate implements `record_change`: the engine computes the mechanical fields
//! (files, hunks, symbols touched) from the diff ⋈ the v1 graph; the agent supplies
//! only the REASON (intent + constraints), grounded by verification.
//!
//! # Key types
//!
//! - [`change_fact::ChangeFact`] — the immutable, content-addressed provenance record.
//! - [`record::record_change_rich`] — agent-narrated write path (through the v2 barrier).
//! - [`record::ingest_observed_change`] — git-replay write path (no narration required).
//! - [`store_log::append_change`] — idempotent, atomic append to the change log.
//! - [`edges`] — provenance edge shapes: `ChangedBy`, `SupersededBy`, `CoChange`.
//! - [`change_graph`] — build + persist the full provenance graph from the change log.
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod belief;
pub mod belief_context;
pub mod belief_log;
pub mod change_fact;
pub mod change_graph;
pub mod cochange;
pub mod context_memory;
pub mod deposit;
pub mod diff;
pub mod edges;
pub mod failure;
pub mod freshness_bridge;
pub mod gate;
pub mod intent;
pub mod lifecycle;
pub mod mechanical;
pub mod queries;
pub mod reason_guard;
pub mod record;
pub mod store_log;
pub mod supersede;
pub mod symbol_note;
pub mod view;
