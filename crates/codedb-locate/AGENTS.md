# codedb-locate — Charter

## Purpose

The validated LOCATE retrieval core: `seed` (discover entry symbols) → `rank` (score candidates) →
`pack` (fit within the token budget) over a store snapshot, producing a serializable
[`LocatePacket`]. This crate is the foundation the structural-graph, freshness, and memory layers
depend on — those layers compose on top of this core, never the other way around.

## Public API contract

Empty now (scaffold only). As tasks land, this crate will expose:

- `packet` — the core data types, including `LocatePacket`.
- `seed` — derives the initial seed set from a request.
- `rank` — scores and orders candidate items.
- `pack` — packs ranked items into the token budget.
- `locate` — top-level orchestrator that drives the seed → rank → pack pipeline.

## Allowed dependencies

`codedb-store`, `codedb-extract`, `codedb-resolve`, `codedb-query`, `serde`, `serde_json`.
No `codedb-memory`, no `codedb-view`, no `codedb-context` — the core must not depend on its
consumers. No async, no network, no GPU. Dev: `tempfile`.

## Lint policy

`#![forbid(unsafe_code)]`; `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`; every `pub` item
documented; clippy `-D warnings` must pass.
