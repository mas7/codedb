# `codedb-barrier` — Charter

## Purpose

v2 fail-closed write barrier. `stale_facts` / `check_freshness_before_write`
enforce write freshness before a write reaches the store: the barrier checks
whether the `ContextPacket` that the LLM used as context is still fresh against
the current `EffectiveView`. If any fact in the packet is stale, orphaned, or
otherwise non-`Current`, the write is blocked with a `WriteBlock` that explains
why and suggests remedies. When freshness cannot be determined (missing
`view_header`) the barrier fails closed with `Block(UnknownFreshness)`.

## Public API

- `stale::{StaleEntry, StaleScope, stale_facts, stale_facts_packet}` — compute stale entries from fact vectors or a full packet.
- `packet_view::packet_input_vectors` — derive `(Hash, VersionVector)` pairs from a `ContextPacket`.
- `barrier::{WriteIntent, WriteDecision, WriteBlock, BlockCode, RemedyAction, BarrierError}` — the write-gate types.

## Allowed dependencies

`codedb-freshness`, `codedb-view`, `codedb-context`, `codedb-overlay`, `codedb-resolve`, `codedb-store`, `serde`, `serde_json`.
Dev: `proptest`, `tempfile`.

## Lint policy

`#![forbid(unsafe_code)]`; `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`;
every `pub` item and field documented; clippy `-D warnings` must pass.

## TDD

Tests are written before implementation — each test must fail for the right reason before implementation is written.
