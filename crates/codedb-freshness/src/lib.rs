//! Freshness predicates for CodeDB v2.
//!
//! A derived fact is *fresh* if and only if the [`VersionVector`] that produced
//! it is dominated (≤) by the current state of all its inputs in the
//! join-semilattice.
//!
//! # Lattice references
//!
//! Freshness = dominance in a version join-semilattice.
//!
//! Lineage: Denning, A Lattice Model of Secure Information Flow (CACM 1976);
//! Lamport, Time, Clocks, and the Ordering of Events in a Distributed System
//! (CACM 1978); Mattern, Virtual Time and Global States of Distributed Systems
//! (1988); Fidge, Timestamps in Message-Passing Systems that Preserve the
//! Partial Ordering (1988).
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod lattice;
pub mod lineage;
pub mod vector;

/// Stub: classifies a stored [`vector::VersionVector`] as Fresh / Stale /
/// Conflicted / Unknown against the current head vector.
///
/// Full implementation deferred to Phase 4.
pub mod classify {}

/// Stub: constructs the "current head" [`vector::VersionVector`] from a live
/// overlay delta and store state.
///
/// Full implementation deferred to Phase 4.
pub mod view_vector {}
