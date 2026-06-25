# `codedb-query` — Charter

## Purpose

CodeDB read-side: in-memory indexes built from snapshot facts and the six
code-native queries (`symbol_at`, `references`, `callers`, `callees`,
`imports`, `tests_for`). No write path, no store mutations.

## Public API contract (planned)

- `index` — in-memory indexes keyed by symbol/span/kind built from `Snapshot`.
- `query` — the six query entry-points returning typed `result` values.
- `result` — serialisable result types (`serde` + `serde_json` JSON output).

## Allowed dependencies

`codedb-store`, `codedb-extract`, `codedb-resolve`, `serde`, `serde_json`.
No async, no network, no GPU. Dev: `tempfile`.

## Lint policy

`#![forbid(unsafe_code)]`; `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`;
every `pub` item documented; clippy `-D warnings` must pass.
