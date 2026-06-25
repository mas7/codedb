# `codedb-bench` — Charter

## Purpose

The CodeDB v1 git-replay benchmark instrument: harness + gate evaluator. Measures
context-surfacing quality against ground-truth labels (Phase 06). No production
logic lives here; this crate is a pure measurement and reporting tool.

## Public API contract

- `tokens::count_tokens` — re-export of `codedb_context::pack::est_tokens`; the SINGLE shared
  chars/4 (div_ceil) token estimator for all benchmark arms and Phase 05's packer.
- `tokens::account` — merge overlapping intervals per file, sum byte-lengths, return token count.
- `types::SurfacedItem` — one context item with file, byte range, and estimated tokens.
- `types::ContextResult` — one benchmark arm result: items, totals, surfaced file/symbol sets.
- `types::TaskClass` — Clear / Vague / Untyped classification of a replay task.
- `types::TestSignal` — CommitTests or RepoDefault signal for test discovery.
- `types::ReplayTask` — ground-truth labelled task entry for replay evaluation.
- `types::SizeBucket` — Small / Medium / Large bucket for gt_file_count stratification.

## Allowed dependencies

`codedb-store`, `codedb-extract`, `codedb-resolve`, `codedb-query`, `codedb-context`,
`serde`, `serde_json`. Dev: `tempfile`. No async, no network, no GPU.

## Lint policy

`#![forbid(unsafe_code)]`; `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`; every `pub` item
documented; clippy `-D warnings` must pass.
