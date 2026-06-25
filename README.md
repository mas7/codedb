# CodeDB

Standalone, content-addressed, code-native database. v1 = structural core
(does structural context beat reading files?). See the plan + spec under
`docs/superpowers/`.

Run checks: `just check` (or `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`).

## Crates

| Crate | Role | Status |
|---|---|---|
| `codedb-store` | Content-addressed fact store (segments, manifests, GC) | v1 merged |
| `codedb-extract` | Rust AST extractor via tree-sitter | v1 merged |
| `codedb-resolve` | Relationship resolver (calls, imports, trait impls, test coverage) | v1 merged |
| `codedb-query` | Index builder + query API (callers, callees, symbol-at, imports) | v1 merged |
| `codedb-context` | Context assembler and token packer (Phase 05) | v1 merged |
| `codedb-bench` | Git-replay benchmark instrument + gate evaluator (Phase 06) | instrument code-complete; **gate run pending** (needs pinned repo + real EditorModel) |
| `codedb` | CLI binary wiring all crates | v1 merged |
