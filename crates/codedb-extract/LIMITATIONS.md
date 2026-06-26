# `codedb-extract` — Known Limitations

## Module-path collisions in workspace crates (v1)

Module paths emitted by the extractor are crate-root-relative with a `crate::` prefix.
For example, `crates/ignore/src/walk.rs` produces `crate::walk::WalkBuilder`, not
`crate::crates::ignore::src::walk::WalkBuilder`.

**Consequence**: symbols sharing the same module path in *different* workspace crates
will have the same `name_path` (e.g. two crates each defining `crate::walk::WalkBuilder`).
Their content-hash `id`s remain unique, so storage and structural facts are unambiguous.
However, cross-crate *exact* name resolution may degrade to `Probable` confidence
because the resolver cannot distinguish which crate's symbol is intended.

**Acceptable for v1**: single-crate lookups and intra-crate edge resolution are
unaffected. Cross-crate disambiguation via crate-name qualification is a planned
future improvement.
