# `codedb-memory` — Charter

## Purpose

The single disciplined write path through which all provenance enters CodeDB.
Implements v3 `record_change`: the engine computes the mechanical fields (files,
hunks, symbols touched) from the diff ⋈ the v1 graph; the agent supplies only
the REASON (intent + constraints), grounded by verification.  Produces the
immutable, content-addressed `ChangeFact`, the two ingestion paths (**rich** =
agent narration, **observed** = git replay with `reason = None`), and wires
the write through v2's fail-closed barrier.

## Public API

- `change_fact::{ChangeFact, ChangeId, FileChange, FileOp, Hunk, SymbolChange, SymbolChangeKind, FileOrSymbol, Constraint, SuiteStatus, Verification, Reason, Provenance}` — the immutable content-addressed provenance record.
- `diff::{UnifiedDiff, DiffFile, parse_unified_diff}` — unified-diff parser (.rs files only).
- `mechanical::{Mechanical, compute_mechanical}` — derive files/hunks/symbols from diff ⋈ v1 graph.
- `reason_guard::{RejectReason, guard_reason, RESTATE_THRESHOLD}` — structural reason-quality guard.
- `store_log::{LogEntry, MemoryError, append_change, read_change_log, load_change, next_seq}` — append-only change-log persistence.
- `record::{RecordOutcome, record_change_rich, ingest_observed_change}` — the two ingestion paths through the v2 barrier.

## Allowed dependencies

`codedb-store`, `codedb-extract`, `codedb-query`, `codedb-resolve`, `codedb-view`,
`codedb-freshness`, `codedb-barrier`, `codedb-context`, `serde`, `postcard`,
`serde_json`, `thiserror`.
Dev: `tempfile`, `proptest`.

## Lint policy

`#![forbid(unsafe_code)]`; `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`;
every `pub` item and field documented; clippy `-D warnings` must pass.

## TDD

Tests are written before implementation — each test must fail for the right reason
before implementation is written.

## Invariants

- `change_id` excludes `reason`, `seq`, `at` — ingesting the same commit is
  idempotent regardless of narration.
- `compute_mechanical` takes no `Reason` argument — reason cannot influence
  derived fields.
- Rejection by `guard_reason` NEVER blocks a change — it downgrades to `reason = None`.
- The v2 barrier is fail-closed: stale input ⇒ `Block`, no fact appended.
- No wall-clock in any identity/serialization path (`at` is read from git `%ct`).
