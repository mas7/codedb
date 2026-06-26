# `codedb-freshness` — Charter

## Purpose

This crate implements **v2 freshness predicates** via lattice dominance.  A derived
fact is *fresh* if and only if the `VersionVector` that produced it is dominated
(≤) by the current state of all its inputs in the join-semilattice.

Key concepts:

- `VersionVector` — a `BTreeMap<InputId, VersionCoord>` recording, for each input
  to a derivation, which version of that input was used.
- `Lineage` — a partial order on `VersionCoord` values inferred from `ShadowFact`
  supersession edges; supports BFS-memoized reachability.
- `join` / `leq` — the semilattice operations; `join` is partial (returns
  `Err(Conflict)` for incomparable same-id coords, which means a true fork).
- `classify` — given a stored `VersionVector` and the current head vector, classifies
  a fact as Fresh / Stale / Conflicted / Unknown.
- `view_vector` — constructs the "current head" `VersionVector` from a live
  `OverlayDelta` + store state, as the source of truth for comparing.

## References

Denning, A Lattice Model of Secure Information Flow (CACM 1976);
Lamport, Time, Clocks, and the Ordering of Events (CACM 1978);
Mattern, Virtual Time and Global States (1988);
Fidge, Timestamps in Message-Passing Systems (1988).

## Public API contract

- `vector::{InputId, VersionCoord, VersionVector}` — the core lattice element.
- `lattice::{leq, join, bottom, Conflict}` — the semilattice operations.
- `lineage::{Lineage, Cmp}` — coordinate partial order from supersession edges.
- `classify` — (stub, Phase 4).
- `view_vector` — (stub, Phase 4).

## Allowed dependencies

`codedb-view` (`RepoPath`), `codedb-overlay` (`ShadowFact`), `codedb-store`
(`Hash`), `serde`, `serde_json`.
Dev: `proptest`, `tempfile`.

## Lint policy

`#![forbid(unsafe_code)]`; `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`;
every `pub` item and field documented; clippy `-D warnings` must pass.

## TDD

Tests are written before implementation — watch each test fail for the right reason,
then write minimal code to make it pass.
