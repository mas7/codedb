# `codedb-view` — Charter

## Purpose

This crate is the **v2 overlay/EffectiveView substrate**: it provides the layering
machinery (`DurableSnapshot`, `WorktreeOverlay`, `EditorOverlay`), the concurrency
guard (`ViewGuard`), freshness stamps (`ViewStamp`), and the result header
(`ResultViewHeader`) that attach view provenance to query output.

In concrete terms it provides pure in-memory data structures for layering live code
state across three priority tiers: Durable (committed), Worktree (on-disk edits), and
Editor (in-memory buffer). No I/O, no async, no database access.

See [`LIMITATIONS.md`](LIMITATIONS.md) for what is intentionally deferred to later
phases (Phase 02: fact↔FileVersion linkage; Phase 03: dominance/freshness math;
Phase 04: stale-query/write-barrier; Phase 05: scoped-stamp budget enforcement).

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
