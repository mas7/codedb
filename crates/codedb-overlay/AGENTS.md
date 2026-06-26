# `codedb-overlay` — Charter

## Purpose

This crate implements **v2 incremental extraction**: it re-extracts one changed file
into an *overlay* and shadows stale facts, providing a proven bit-for-bit equivalence
to a full rebuild without rebuilding the whole store.

Key concepts:

- `BufferInput` — either live bytes or a Tombstone (file deleted).
- `OverlayFact` — a sum type wrapping every v1 fact kind plus `Edge`, with a uniform
  `id() -> Hash` accessor.
- `OverlayDelta` — the output of a single-file re-extraction: new facts + shadows +
  the `FileVersion` that triggered them.
- `ShadowFact` — records how a stale fact was superseded, invalidated, or had its
  source file moved.

Later modules (`view_facts`, `extract`, `incident`, `materialize`) build on these
primitives to produce and validate overlays.

## Public API contract

- `delta::BufferInput` — `Bytes(Vec<u8>)` or `Tombstone`.
- `delta::OverlayFact` — sum of `FileFact | SymbolFact | RangeFact | ImportFact |
  RefOccurrenceFact | Edge`; derives `Clone + Serialize + Deserialize`; exposes `id() -> Hash`.
- `delta::OverlayDelta` — `{ new_facts, shadows, file_version, non_incremental }`.
- `shadow::ShadowFact` — `SupersededBy | InvalidatedBy | MovedSource`, each carrying
  old/new hashes + a `ViewStamp`.

## Allowed dependencies

`codedb-store` (Hash), `codedb-extract` (fact types + `walk_file`), `codedb-resolve`
(`Edge`), `codedb-query` (`Indexes`), `codedb-view` (`FileVersion`, `RepoPath`,
`ViewStamp`), `serde`, `serde_json`.  No I/O in pure modules; `extract` module may do
file I/O.
Dev: `tempfile`.

## Lint policy

`#![forbid(unsafe_code)]`; `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`; every
`pub` item and field documented; clippy `-D warnings` must pass.

## TDD

Tests are written before implementation — watch each test fail for the right reason,
then write minimal code to make it pass.
