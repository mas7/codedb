# codedb-resolve v1 Known Limitations

This document records the known-limitations table for the v1 syntactic resolver,
as required by the Phase 03 plan ("Phase 07" advisory hook).

## Confidence-rung ceiling table

| Situation | Max confidence | Reason |
|---|---|---|
| Structural edges (Defines, ModuleContains) | Exact | Containment is read directly from extractor facts — no ambiguity possible. |
| Unique local-symbol call or import | Exact | Single `name_path` hit in the snapshot index. |
| Unique trait impl (`impl Trait for Type`) | Exact | Trait name is parsed from the `ImplTrait` signature and resolves to exactly one local Trait symbol. |
| External / std target (`use std::…`, external call) | Textual | No local symbol for the path; emitted as `Endpoint::External` stub. |
| Macro invocation (`println!`, `vec!`, etc.) | Unknown | Tree-sitter cannot resolve the macro target; emitted as `Endpoint::Opaque`. |
| Ambiguous multi-segment path (>1 candidates) | Syntactic | Two or more symbols share the same module-qualified path segment — rare in valid Rust; each candidate gets its own Syntactic edge with `review_reason`. |
| Method call by name, no receiver type (`recv.method()`) | Probable | Single name-path match but receiver type unknown — cannot confirm the call is to the right impl. This rung is rare because the extractor emits a `CallCallee` ref whose text is the full `recv.method` form; if the name is ambiguous the resolver falls to Syntactic instead. |

## Method dispatch ceiling

`x.method()` expressions are extracted as a `CallCallee` reference whose text
is `x.method` (dot-separated, no `::`)  .  The resolver detects the dot and
classifies a unique name-path match as `Probable` ("method-by-name, no receiver
type").  Without receiver-type information (which requires rust-analyzer or full
type inference), the resolver cannot confirm which concrete `impl` block provides
the method.  Consequently:

- **Probable is rare**: it requires exactly one symbol in the entire snapshot
  whose `name_path` ends in `.method` (via the dot-path check).  In practice most
  methods are called from within an `impl` block where the **innermost def_range
  encloser** (falling back to `enclosing_symbol`) routes the resolution through
  the `Calls` edge at the call-site's own confidence level.
- **Method calls often reach Textual**: if `recv.method()` matches zero local
  symbols (external receiver type), the fallback is `External @ Textual`.

## Re-export chains

The resolver follows `use` imports only one hop.  A re-export chain such as
`pub use inner::Foo;` in `mid.rs` followed by `use crate::mid::Foo;` in
`lib.rs` is resolved only if `crate::inner::Foo` appears verbatim in the
snapshot's `name_path` index.  Re-exported paths that differ from the canonical
`name_path` are treated as external targets at `Textual`.

## Known structural-v1 simplifications

**(a) Direct recursion produces no Calls self-edge.** `fn f() { f(); }` does not emit a `Calls(f → f)` edge. The resolver guards against self-edges at `resolve.rs:170` (`if dst == Endpoint::Symbol(enc_id) { continue; }`).

**(b) Calls inside const/static/field initializers are attributed to the initializer symbol.** A call inside `const N: u32 = compute();` is attributed `Calls(N → compute)` because the encloser index includes all symbol kinds (functions, consts, statics, type aliases, fields). This is a structural-v1 simplification; a future version may restrict Calls attribution to function bodies only.

## Syntactic rung constructibility

The `Syntactic` rung is produced when two or more symbols share the same
module-qualified path.  In valid Rust this is impossible (duplicate definition
is a compile error), so a deterministic integration test for this rung cannot
be constructed from syntactically valid Rust source.  The rung is exercised only
by the resolver's internal unit tests (which inject synthetic `Loaded` state
directly) and by any future invalid-source recovery path.  See `tests/rungs.rs`
item 4 for the documented skip.

## Deferred: rust-analyzer differential

A differential comparison against rust-analyzer's type-resolved edges (advisory
gate: flag every edge where CodeDB says Exact but rust-analyzer disagrees) is
**deferred to Phase 07**.  It requires the rust-analyzer LSP toolchain to be
available at test time, which is outside the Phase 03 scope.  The current
`review_reason` field on sub-Exact edges is the honesty mechanism until Phase 07.
