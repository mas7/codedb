# `codedb-extract` — Charter

## Purpose

The CodeDB Rust extractor: parses Rust source files with tree-sitter and emits typed structural
facts (File, Range, Symbol, Import, RefOccurrence) for storage in `codedb-store`. No daemon, no
network code, no UI.

## Public API contract

- `coords` — canonical byte-offset coordinates and line/column derivation.
- `facts` — typed structural facts and their content-addressed logical ids.

## Allowed dependencies

`codedb-store` (path dep), `tree-sitter`, `tree-sitter-rust`, `serde`, `postcard`, `blake3`.
No async, no network, no GPU. Dev: `tempfile`.

## Lint policy

`#![forbid(unsafe_code)]`; `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`; every `pub` item
documented; clippy `-D warnings` must pass.
