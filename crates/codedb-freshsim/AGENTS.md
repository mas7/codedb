# `codedb-freshsim` — Charter

## Purpose

v2 Phase-05 gate simulator. Measures whether `check_freshness_before_write` catches 100% of genuinely-stale writes (FN==0), at what latency (p50/p95/p99), and whether the incremental pipeline matches full rebuild (eq==100%).

## Public API

- `ground_truth::{WriteAttempt, is_genuinely_stale}` — engine-independent byte-diff labeller.
- `sim::{Edit, SimKnobs, SimStep, SimEvent, run_sim}` — concurrent-edit simulator.

## Allowed dependencies

All v2 crates (`codedb-view`, `codedb-overlay`, `codedb-freshness`, `codedb-barrier`) + `codedb-context`/`codedb-query`/`codedb-resolve`/`codedb-extract`/`codedb-store`, `serde`, `serde_json`.
Dev: `proptest`, `tempfile`.

## Lint policy

`#![forbid(unsafe_code)]`; `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`; every `pub` item and field documented; clippy `-D warnings` must pass.

## TDD

Tests written before implementation. Each test must fail for the right reason before the code is written.
