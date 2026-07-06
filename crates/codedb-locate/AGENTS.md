# codedb-locate — Charter

## Purpose

The validated LOCATE retrieval core: `seed` (discover entry symbols) → `rank` (score candidates) →
`pack` (fit within the token budget) over a store snapshot, producing a serializable
[`LocatePacket`]. This crate is the foundation the structural-graph, freshness, and memory layers
depend on — those layers compose on top of this core, never the other way around.

## Public API contract

- `locate::locate_core(os, root, &LocateRequest) -> Result<LocatePacket, StoreError>` — the top-level
  entry: build indexes → seed (incl. content-grep) → rank (structural, seed-only, no expansion) → pack.
  This is the validated pipeline; its recall/token behavior is pinned by `tests/locate_gate.rs` and the
  external 10-repo bench in `docs/superpowers/results/2026-07-06-locate-cross-architecture.md`.
- `packet` — the layer-free vocabulary: `LocateRequest`, `LocatePacket`, `SeedTrace`, `SeedSource`,
  `PackedItem`, `SliceMode`, `EdgeStep`, `ContextFlag`, `FlagKind`, and `Candidate` (the expand↔rank
  interface type, so consumers that expand can feed `rank`).
- `seed` — `seed` / `seed_with_content` (five passes: explicit, cursor, lexical, name sub-word, and
  content-grep) + `extract_identifiers` (re-exported at crate root).
- `rank` — `rank` (structural scoring + `sort_scored`), plus `Scored`, `GAMMA`, `edge_weight`,
  `confidence_mult` for consumers that add their own candidates (e.g. graph expansion) before ranking.
- `pack` — `pack` (`-> PackedCore`) + `est_tokens` (the single authoritative token counter, re-exported
  workspace-wide via `codedb-context`).

Advisory ranking, memory-fragment packing, graph expansion, frontier, and contracts are **NOT** here —
they are layers owned by `codedb-context` / `codedb-memory` that compose on top of this core.

## Allowed dependencies

`codedb-store`, `codedb-extract`, `codedb-resolve`, `codedb-query`, `serde`, `serde_json`.
No `codedb-memory`, no `codedb-view`, no `codedb-context` — the core must not depend on its
consumers. No async, no network, no GPU. Dev: `tempfile`.

## Lint policy

`#![forbid(unsafe_code)]`; `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`; every `pub` item
documented; clippy `-D warnings` must pass.
