# `codedb-context` — Charter

## Purpose

Assembles a structural context packet for a given task request. Owns the four-stage pipeline:
`seed` (discover entry symbols) → `expand` (walk the edge graph) → `rank` (score candidates) →
`pack` (fit within the token budget). The output is a serializable [`ContextPacket`] ready to be
sent to an LLM.

## Public API contract

- `packet` — all core data types: `TaskRequest`, `ContextPacket`, `PackedItem`, `SeedTrace`,
  `EdgeStep`, `ContextFlag`, `SliceMode`, `SeedSource`, `FlagKind`.
- `seed` — derives the initial seed set from a `TaskRequest`.
- `expand` — walks the `codedb-resolve` edge graph from seeds.
- `rank` — scores and orders candidate items.
- `pack` — packs ranked items into the token budget.
- `context` — top-level orchestrator that drives the full pipeline.

## Allowed dependencies

`codedb-store`, `codedb-extract`, `codedb-resolve`, `codedb-query`, `serde`, `serde_json`.
No async, no network, no GPU. Dev: `tempfile`.

## v1 limitations (document for Phase 06 benchmark)

- **Structural-only**: no embeddings, no semantic similarity. Seeds are matched by name (explicit)
  or lexical token overlap (task text). Context relevance is purely graph-structural.
- **`self`-receiver calls resolve only to a Textual/External endpoint**: `self.method()` calls
  resolve to a `Textual` Calls edge pointing at an `External` endpoint, not an `Exact`/`Probable`
  edge to the local method definition. Dispatch to the concrete `impl` requires type inference
  (deferred to Phase 07).
- **Token estimator = chars/4**: `est_tokens(byte_len) = ceil(byte_len / 4)`. The Phase 06
  benchmark tokenizer MUST use the same formula (or record the delta) to make budgets comparable.
- **`advisory_seeds` is always `[]`**: this field is the v4 flowerRAG seam; it is reserved and
  intentionally empty in v1.
- **`MacroOpaque` flag requires a macro-call fixture**: the two-file and connect/disconnect
  fixtures do not produce Opaque endpoints. A `vec![]` or proc-macro fixture is needed to
  exercise this flag path. See `TODO(phase06-fixture)` in `tests/properties.rs`.

## Lint policy

`#![forbid(unsafe_code)]`; `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`; every `pub` item
documented; clippy `-D warnings` must pass.
