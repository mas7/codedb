# `codedb-view` — v2 Phase-01 Limitations & Deferrals

This file records what is intentionally out of scope for the Phase-01 overlay-views
milestone. Refer here before filing bugs or adding Phase-02+ behaviour to this crate.

## In-memory only — no persistence across restarts

All overlays (`WorktreeOverlay`, `EditorOverlay`) live exclusively in process memory.
On restart, callers must fall back to the durable snapshot (re-seeded from the on-disk
store) and re-ingest live worktree / editor state. No overlay serialization, WAL, or
checkpoint file is written. This is by design — the durable snapshot is the persistence
layer; overlays are ephemeral accelerators on top of it.

## No fact↔FileVersion linkage (Phase 02)

`ViewGuard` is implemented and property-tested as a standalone concurrency mechanism.
It is not yet wired to real assembly output or fact records. The connection between a
`FileVersion` seqno and the facts extracted from that version is deferred to Phase 02,
where the ingestion pipeline will stamp each fact with the `FileVersion` that produced
it.

## No dominance / freshness math (Phase 03)

`LayerKind` encodes the three priority tiers (Durable < Worktree < Editor) but the
crate does not yet implement dominance resolution across overlapping facts, nor does it
compute per-fact freshness scores. That logic is scoped to Phase 03.

## No stale-query detection or write barrier (Phase 04)

There is no mechanism to reject or warn on queries that read from a `ViewStamp` that
has since been superseded by new overlay writes. Write barriers and stale-read fences
are Phase 04 concerns.

## `ViewStamp::of` is O(files)

`ViewStamp::of` walks every file in the overlay to compute a whole-repo stamp.
Per-query callers **must** use `ViewStamp::for_scope` (scoped to the files relevant
to a single query) to stay within the <25 ms freshness budget that Phase 05's
`context_for_task` will enforce. Whole-repo stamps are intended only for snapshot
anchoring, not hot-path use.

## `ResultViewHeader` is opt-in

`ResultViewHeader` is attached to `QueryResult` only when the caller explicitly
supplies an `EffectiveView`. Pure-v1 callers that do not construct an `EffectiveView`
receive unchanged output with no `view_header` field. This preserves backward
compatibility with all existing v1 query clients.
