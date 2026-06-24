# `codedb-store` — Charter

## Purpose

The CodeDB storage core: content-addressed, append-only object store with immutable fact segments
and an atomically-published manifest (snapshot). Owns hashing, object store, segments, manifest,
commit protocol, snapshot reader, and GC. No network code, no daemon, no lock file.

## Public API contract

- `Hash` — BLAKE3-256 content hash; hex parse/render + sharded path helper.
- `StoreError` — library error type (thiserror).
- `ObjectStore` — content-addressed blob store (`put`, `get`, `contains`, `verify`).
- `FactKind` + `RawFact` — opaque framed record (kind byte + payload bytes).
- `segment::encode_segment` / `segment::decode_segment` — immutable length-prefixed segment codec.
- `Manifest` / `SourceMeta` / `SegmentRef` / `IndexRef` — canonical snapshot identity.
- `begin_commit` / `put_segment_bytes` / `put_index_bytes` / `publish` / `read_current` — crash-safe commit protocol.
- `Snapshot` — immutable read view (`scan`, `scan_kind`, `record_count`).
- `gc` / `GcStats` — mark-from-roots sweep.

## Allowed dependencies

`blake3`, `serde`, `postcard`, `thiserror`. No async, no network, no GPU. Dev: `proptest`, `tempfile`.

## Lint policy

`#![forbid(unsafe_code)]`; `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`; every `pub` item
documented; clippy `-D warnings` must pass.
