# `codedb-context` — Charter

## Purpose

Assembles a structural context packet for a given task request. Owns the four-stage pipeline:
`seed` (discover entry symbols) → `expand` (walk the edge graph) → `rank` (score candidates) →
`pack` (fit within the token budget). The output is a serializable [`ContextPacket`] ready to be
sent to an LLM.

## Public API contract

- `packet` — all core data types: `TaskRequest`, `ContextPacket`, `PackedItem`, `SeedTrace`,
  `EdgeStep`, `ContextFlag`, `SliceMode`, `SeedSource`, `FlagKind`.
- `seed` — derives the initial seed set from a `TaskRequest`.
- `expand` — walks the `codedb-resolve` edge graph from seeds.
- `rank` — scores and orders candidate items.
- `pack` — packs ranked items into the token budget.
- `context` — top-level orchestrator that drives the full pipeline.

## Allowed dependencies

`codedb-store`, `codedb-extract`, `codedb-resolve`, `codedb-query`, `serde`, `serde_json`.
No async, no network, no GPU. Dev: `tempfile`.

## Lint policy

`#![forbid(unsafe_code)]`; `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`; every `pub` item
documented; clippy `-D warnings` must pass.
