# `codedb-resolve` — Charter

## Purpose

The CodeDB relationship resolver: reads Phase-02 structural facts from `codedb-store`, decodes
them via `codedb-extract::facts`, and emits typed, confidence-weighted edges (call graph,
import graph, type-hierarchy) into a relationship graph. No daemon, no network code, no UI.

## Public API contract

- `edge` — confidence ladder, EdgeKind, Endpoint, Edge, and their postcard codec.

## Allowed dependencies

`codedb-store` (path dep), `codedb-extract` (path dep), `serde`, `postcard`, `blake3`,
`thiserror`. No async, no network, no GPU. Dev: `tempfile`.

## Lint policy

`#![forbid(unsafe_code)]`; `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`; every `pub` item
documented; clippy `-D warnings` must pass.
