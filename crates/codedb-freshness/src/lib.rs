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

/// Classifies a stored [`vector::VersionVector`] against the current view
/// into one of six freshness states.
pub mod classify;

/// Constructs the [`vector::VersionVector`] for a derived fact and the
/// [`classify::ViewVector`] for a live [`codedb_view::effective::EffectiveView`].
///
/// See [`view_vector::fact_vector_of`] for single-file (symbol/definition) facts
/// and [`view_vector::fact_vector_of_edge`] for cross-file edge facts (`Calls`,
/// `References`, `ImplementsTrait`, etc.).  Use [`view_vector::file_inputs_of`]
/// to derive the view-vector path set from the fact vectors so they stay aligned.
pub mod view_vector;
