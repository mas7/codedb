# `codedb-view` — Charter

## Purpose

The overlay-view substrate for v2 freshness. Provides pure in-memory data structures for
layering live code state across three priority tiers: Durable (committed), Worktree
(on-disk edits), and Editor (in-memory buffer). No I/O, no async, no database access.

## Public API contract

- `RepoPath` — normalized repo-relative file path (newtype over String).
- `LayerKind` — enum `{ Durable = 0, Worktree = 1, Editor = 2 }` with numeric priority order.
- `FileState` — `Present` or `Tombstone`.
- `FileVersion` — snapshot of a file's content hash + layer provenance + monotonic seq.
- `TOMBSTONE_HASH` — all-zero sentinel hash used for tombstone records.
- `OverlaySource` — trait: `put`, `get`, `paths`, `kind`.
- `DurableSnapshot` — seeded from a set of `(RepoPath, Hash)` pairs at a given `SnapshotId`.
- `WorktreeOverlay` + `EditorOverlay` — in-memory mutable overlays.

## Allowed dependencies

`codedb-store` (for `Hash`), `serde`, `serde_json`. No I/O crates, no async, no tree-sitter.
Dev: `tempfile`.

## Lint policy

`#![forbid(unsafe_code)]`; `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`; every `pub`
item and field documented; clippy `-D warnings` must pass. TDD: tests are written before or
alongside implementation.
