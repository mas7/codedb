# `codedb` — Charter

## Purpose

The CodeDB command-line interface. Exposes the `codedb-store` library as an end-user binary
with subcommands `init`, `status`, and `gc`. No library code lives here — all storage logic
belongs in `codedb-store`.

## Public API contract

This crate is a binary (`codedb`). It has no public Rust API. Its external contract is the CLI:

- `codedb init <store>` — initialize an empty store directory and print confirmation.
- `codedb status <store>` — print root hash, commit SHA, and segment/record counts for the
  current snapshot, or report "no snapshot yet" for an empty store.
- `codedb gc <store>` — sweep unreachable objects and print kept/swept counts.

## Allowed dependencies

`codedb-store` (workspace), `clap` (workspace, derive feature), `anyhow` (workspace).
Dev: `tempfile` (workspace). No async, no network, no GPU.

## Lint policy

`#![cfg_attr(not(test), deny(clippy::unwrap_used))]`; clippy `-D warnings` must pass.
All subcommands use `?`/`anyhow` for error propagation — no `.unwrap()` in production paths.
