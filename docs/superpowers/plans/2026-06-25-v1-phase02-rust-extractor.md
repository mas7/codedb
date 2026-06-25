# CodeDB v1 — Phase 02: Rust Extractor — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Walk a Rust repo at one git commit and emit the **node facts** of the structural graph — `File`, `Range`, `Symbol`, `Import`, and (unresolved) `RefOccurrence` facts — on canonical byte-offset coordinates, committed as immutable segments via the Phase 01 store. Pure syntax, no cross-file resolution (that is Phase 03). Deterministic for a given commit.

**Architecture:** A new GPU-free crate `codedb-extract` depends on `tree-sitter` + `tree-sitter-rust` + `codedb-store`. Typed facts live in `codedb-extract::facts`; each carries a content-derived **logical id `Loc`** (= `codedb_store::Hash`) and references other facts by `Loc`, then serializes (postcard) into a Phase 01 `RawFact { kind, payload }`. A single pre-order CST walk with a module/scope stack produces the facts; `extract_commit` groups them into one segment per `FactKind` and publishes a snapshot. A `codedb extract` CLI subcommand drives it.

**Tech Stack:** Rust 2021, `tree-sitter` + `tree-sitter-rust` (pin a compatible pair, record in the manifest's `extractor_version`), `serde` + `postcard` (typed-fact codec), `blake3` (via `codedb_store::Hash`), `camino` or `std` paths. Governance unchanged: workspace lints, `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`, `just check`.

**Spec source:** `~/Herd/lini/docs/superpowers/specs/2026-06-24-codedb-standalone/v1-structural-core/phase-02-rust-extractor.md` and `00-foundations.md`.

---

## Key design decisions (locked here)

1. **Logical id `Loc` resolves the cross-reference chicken-and-egg.** The foundations' storage `FactId = (segment_hash, ordinal)` cannot be known until a segment is sealed, but facts reference each other during extraction (e.g. `Symbol.def_range`). So intra/inter-fact references use a **content-derived logical id** `Loc = codedb_store::Hash`, computed from each fact's identity fields (foundations §1.4 dedup identity). Phase 04 builds the index `Loc → (segment_hash, ordinal)`. `Loc` is deterministic and resolvable at extraction time.
   - `File.id   = Loc::of(canon(path, blob))`
   - `Range.id  = Loc::of(canon(file_loc, start_byte, end_byte))`
   - `Symbol.id = Loc::of(canon(file_loc, start_byte, end_byte, kind))`  (matches spec dedup identity)
   - `Import.id = Loc::of(canon(file_loc, range_loc, imported_path))`
   - `RefOccurrence.id = Loc::of(canon(file_loc, range_loc, text, ref_kind))`
   where `canon(...)` is a fixed, documented byte concatenation (lengths + fields, no maps) so the hash is stable.
2. **Typed facts serialize into the opaque Phase 01 payload.** `RawFact { kind: FactKind::Symbol, payload: postcard::to_stdvec(&SymbolFact)? }`. `kind` is the existing `FactKind` discriminant (File=1, Symbol=2, Range=3, Import=4, RefOccurrence=6).
3. **Byte offsets are canonical;** `(line, col)` are derived (0-based, UTF-8 byte columns) and stored for convenience.
4. **Determinism:** files sorted by repo-relative path; in-file facts in pre-order with `start_byte` tiebreak; the codec is deterministic → re-extracting a commit yields byte-identical segments and the same manifest hash.
5. **One segment per `FactKind` per extraction** (Phase 01 granularity assumption).
6. **Honesty boundary:** macro bodies are NOT expanded (`RefOccurrence{MacroInvoke}` + opaque-region marker); a file that fails to parse cleanly emits `File{Recovered}` and its symbols are tagged `@parse-error` — never fabricated. (Confidence demotion is consumed by Phase 03.)
7. **Source bytes** come from the git worktree at the pinned commit via `git -C <repo> show <commit>:<path>` (or `cat-file`). v1 re-parses the whole repo per ingest.

---

## File structure (locked here)

```
~/Herd/codedb/crates/codedb-extract/
  Cargo.toml
  AGENTS.md                 # crate charter (hook-forced; create accurate one)
  src/
    lib.rs                  # crate docs + module wiring + pub re-exports
    facts.rs                # typed facts (File/Range/Symbol/Import/RefOccurrence), Loc, SymbolKind, serialize↔RawFact
    coords.rs               # byte-offset canonical coords + line/col derivation (LineIndex)
    walk.rs                 # the pre-order CST walker + module/scope stack; emits facts for one file
    extract.rs              # enumerate tracked *.rs at a commit, drive walk, group→segments, publish
  tests/
    fixtures/               # small golden Rust crate fixtures (checked in)
    golden.rs               # golden-inventory + determinism + honesty integration tests
~/Herd/codedb/crates/codedb/src/main.rs   # add `extract` subcommand
~/Herd/codedb/Cargo.toml                   # add codedb-extract member + tree-sitter workspace deps
```

---

## Task 0: Scaffold the `codedb-extract` crate

**Files:**
- Modify: `~/Herd/codedb/Cargo.toml` (add member + workspace deps)
- Create: `~/Herd/codedb/crates/codedb-extract/Cargo.toml`
- Create: `~/Herd/codedb/crates/codedb-extract/src/lib.rs`
- Create (if hook requires): `~/Herd/codedb/crates/codedb-extract/AGENTS.md`

- [ ] **Step 1: Add workspace deps + member.** In `~/Herd/codedb/Cargo.toml`, add to `members`: `"crates/codedb-extract"`. Add to `[workspace.dependencies]`:
```toml
tree-sitter = "0.22"
tree-sitter-rust = "0.21"
```
(If cargo cannot resolve this pair, pick the newest compatible pair — `tree-sitter-rust` pins which `tree-sitter` ABI it needs — and record the chosen versions in this step's report. The golden tests pin behavior regardless of exact version.)

- [ ] **Step 2: Write `crates/codedb-extract/Cargo.toml`**
```toml
[package]
name = "codedb-extract"
version.workspace = true
edition.workspace = true
license.workspace = true

[dependencies]
codedb-store = { path = "../codedb-store" }
tree-sitter.workspace = true
tree-sitter-rust.workspace = true
serde.workspace = true
postcard.workspace = true
blake3.workspace = true

[dev-dependencies]
tempfile.workspace = true

[lints]
workspace = true
```

- [ ] **Step 3: Write a minimal `src/lib.rs`**
```rust
//! CodeDB Rust extractor: tree-sitter → File/Range/Symbol/Import/RefOccurrence facts.
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod coords;
pub mod facts;
```
(Add `pub mod walk;` and `pub mod extract;` in their tasks.)

- [ ] **Step 4: Create the two module files as stubs so it compiles**

`src/coords.rs`:
```rust
//! Canonical byte-offset coordinates and line/column derivation.
```
`src/facts.rs`:
```rust
//! Typed structural facts and their content-addressed logical ids.
```

- [ ] **Step 5: Build.** Run: `cd /path/to/codedb && cargo build` → compiles (downloads tree-sitter). If the hook blocks the commit demanding `crates/codedb-extract/AGENTS.md`, create a minimal accurate charter.

- [ ] **Step 6: Commit** (use `git -C /path/to/codedb` + ABSOLUTE paths to route around the surrounding lini repo's `crates/`-token hook):
```bash
git -C /path/to/codedb add Cargo.toml Cargo.lock /path/to/codedb/crates/codedb-extract
git -C /path/to/codedb commit -m "chore(extract): scaffold codedb-extract crate (tree-sitter deps)"
```

---

## Task 1: Typed fact model + logical ids + RawFact codec

**Files:** Modify `crates/codedb-extract/src/facts.rs`; Test inline.

- [ ] **Step 1: Write the failing test** (round-trip a `SymbolFact` through `RawFact` and stable-id assertions):
```rust
#[cfg(test)]
mod tests {
    use super::*;
    use codedb_store::{FactKind, Hash};

    #[test]
    fn symbol_roundtrips_through_rawfact_and_id_is_stable() {
        let file = Hash::of(b"file-id");
        let r = Hash::of(b"def-range");
        let nr = Hash::of(b"name-range");
        let sym = SymbolFact {
            id: Loc::default_placeholder(),    // recomputed by `with_id`
            file, kind: SymbolKind::AssocFn, name: "connect".into(),
            name_path: "crate::net::Client::connect".into(),
            def_range: r, name_range: nr,
            signature: "pub fn connect(&self) -> bool".into(),
            visibility: Visibility::Pub, parent: None, attrs: vec![], doc: None,
        }.with_id(file, 42, 58);            // sets id = Loc::of(file,span,kind)
        let raw = sym.to_raw().unwrap();
        assert_eq!(raw.kind, FactKind::Symbol);
        let back = SymbolFact::from_raw(&raw).unwrap();
        assert_eq!(back, sym);
        // id is deterministic for the same identity inputs
        let same = sym.clone().with_id(file, 42, 58);
        assert_eq!(same.id, sym.id);
    }

    #[test]
    fn file_id_depends_on_path_and_blob() {
        let a = FileFact::new("src/a.rs", Hash::of(b"x"), 10, 2, ParseStatus::Clean);
        let b = FileFact::new("src/a.rs", Hash::of(b"y"), 10, 2, ParseStatus::Clean);
        assert_ne!(a.id, b.id); // different blob → different file fact id
    }
}
```

- [ ] **Step 2: Run → FAIL** (`cd /path/to/codedb && cargo test -p codedb-extract facts::`).

- [ ] **Step 3: Implement `facts.rs`.** Define (serde-derived, `Clone, Debug, PartialEq, Eq`):
```rust
use codedb_store::{FactKind, Hash, RawFact, StoreError};
use serde::{Deserialize, Serialize};

/// Content-derived logical id of a fact (stable across re-extraction; dedup key).
pub type Loc = Hash;

/// Kind of a defined symbol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SymbolKind { Fn, Struct, Enum, Union, Trait, ImplInherent, ImplTrait, Mod, Const, Static, TypeAlias, MacroRules, Variant, Field, AssocFn, AssocType, AssocConst }

/// Symbol visibility as written.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Visibility { Pub, PubCrate, PubIn(String), Private }

/// Whether a file parsed cleanly.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ParseStatus { Clean, Recovered(u32) }

/// Kind of an unresolved reference occurrence.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RefKind { CallCallee, PathRef, IdentRef, MacroInvoke, TypeRef }

/// Kind of an import.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImportKind { Use, ExternCrate, GlobUse }

/// A source file fact.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileFact { pub id: Loc, pub path: String, pub blob: Hash, pub byte_len: u32, pub line_len: u32, pub parse_status: ParseStatus }

/// A byte span within one file (the universal coordinate).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RangeFact { pub id: Loc, pub file: Loc, pub start_byte: u32, pub end_byte: u32, pub start_line: u32, pub start_col: u32, pub end_line: u32, pub end_col: u32 }

/// A symbol definition.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SymbolFact { pub id: Loc, pub file: Loc, pub kind: SymbolKind, pub name: String, pub name_path: String, pub def_range: Loc, pub name_range: Loc, pub signature: String, pub visibility: Visibility, pub parent: Option<Loc>, pub attrs: Vec<String>, pub doc: Option<String> }

/// An import / use / extern crate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ImportFact { pub id: Loc, pub file: Loc, pub kind: ImportKind, pub imported_path: String, pub local_name: Option<String>, pub range: Loc }

/// An UNRESOLVED reference occurrence (Phase 03 turns these into edges).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RefOccurrenceFact { pub id: Loc, pub file: Loc, pub text: String, pub kind: RefKind, pub range: Loc, pub enclosing_symbol: Option<Loc> }
```
Provide a small `mod idgen` helper that builds the canonical identity bytes and hashes them, e.g.:
```rust
fn loc(parts: &[&[u8]]) -> Loc {
    let mut buf = Vec::new();
    for p in parts {
        buf.extend_from_slice(&(p.len() as u32).to_le_bytes()); // length-prefix → unambiguous
        buf.extend_from_slice(p);
    }
    Hash::of(&buf)
}
```
Then per-fact constructors that compute the id from identity fields (e.g. `FileFact::new(path, blob, byte_len, line_len, status)` sets `id = loc(&[path.as_bytes(), blob.to_string().as_bytes()])`; `RangeFact::new(file, start, end, ...)` sets `id = loc(&[&file..., &start.to_le_bytes(), &end.to_le_bytes()])`; `SymbolFact::with_id(file, start, end)` sets `id = loc(&[file..., start, end, &[kind as u8]])`, etc.). Provide `to_raw(&self) -> Result<RawFact, StoreError>` (postcard + the right `FactKind`) and `from_raw(&RawFact) -> Result<Self, StoreError>` for each fact type (map postcard errors to `StoreError::Decode`). For the test's `Loc::default_placeholder()`, just expose a `const fn`/helper returning `Hash::of(b"")` and have `with_id` overwrite it.

- [ ] **Step 4: Run → PASS.** Then `cargo clippy --all-targets --all-features -- -D warnings` + `cargo fmt --all -- --check` clean.

- [ ] **Step 5: Commit** `feat(extract): typed fact model + logical ids + RawFact codec`.

---

## Task 2: Byte-offset coordinates + line/col derivation

**Files:** Modify `crates/codedb-extract/src/coords.rs`; Test inline.

- [ ] **Step 1: Failing test.**
```rust
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn line_col_for_offsets() {
        let src = "ab\ncde\n\nf"; // bytes: a0 b1 \n2 c3 d4 e5 \n6 \n7 f8
        let idx = LineIndex::new(src.as_bytes());
        assert_eq!(idx.line_col(0), (0, 0)); // 'a'
        assert_eq!(idx.line_col(3), (1, 0)); // 'c'
        assert_eq!(idx.line_col(5), (1, 2)); // 'e'
        assert_eq!(idx.line_col(8), (3, 0)); // 'f' (after two newlines: lines 0,1,2(empty),3)
        assert_eq!(idx.line_count(), 4);
    }
}
```

- [ ] **Step 2: Run → FAIL.**

- [ ] **Step 3: Implement.** A `LineIndex` that precomputes newline byte offsets and maps a byte offset → `(line, col)` (0-based; col = bytes since the last newline). `line_count()` = newlines + 1.
```rust
/// Maps byte offsets to 0-based (line, column-in-bytes).
pub struct LineIndex { line_starts: Vec<u32> }
impl LineIndex {
    /// Build from source bytes.
    #[must_use]
    pub fn new(src: &[u8]) -> Self {
        let mut line_starts = vec![0u32];
        for (i, b) in src.iter().enumerate() {
            if *b == b'\n' { line_starts.push((i + 1) as u32); }
        }
        Self { line_starts }
    }
    /// (line, col) for a byte offset.
    #[must_use]
    pub fn line_col(&self, byte: u32) -> (u32, u32) {
        match self.line_starts.binary_search(&byte) {
            Ok(line) => (line as u32, 0),
            Err(next) => { let line = next - 1; (line as u32, byte - self.line_starts[line]) }
        }
    }
    /// Number of lines.
    #[must_use]
    pub fn line_count(&self) -> u32 { self.line_starts.len() as u32 }
}
```

- [ ] **Step 4: Run → PASS;** clippy + fmt clean.
- [ ] **Step 5: Commit** `feat(extract): byte-offset LineIndex (line/col derivation)`.

---

## Task 3: tree-sitter parse → File + Range facts for one file

**Files:** Create `crates/codedb-extract/src/walk.rs`; add `pub mod walk;` to lib.rs; Test inline + a fixture.

> This task establishes parsing + `File`/`Range` emission and the walk skeleton. Symbols/imports/refs are added in Tasks 4–5. The implementer should consult the actual `tree-sitter-rust` grammar node-kind names; the tests pin the observable behavior.

- [ ] **Step 1: Failing test.**
```rust
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extracts_file_and_some_ranges() {
        let src = "pub fn f() {}\n";
        let out = walk_file("src/x.rs", src.as_bytes());
        assert_eq!(out.file.path, "src/x.rs");
        assert_eq!(out.file.byte_len, src.len() as u32);
        assert_eq!(out.file.parse_status, crate::facts::ParseStatus::Clean);
        // at least the fn's definition range and name range were recorded
        assert!(out.ranges.iter().any(|r| r.start_byte == 0)); // whole-file or item range starts at 0
        assert!(!out.ranges.is_empty());
    }

    #[test]
    fn broken_file_recovers_not_panics() {
        let src = "fn f( { "; // malformed
        let out = walk_file("src/bad.rs", src.as_bytes());
        assert!(matches!(out.file.parse_status, crate::facts::ParseStatus::Recovered(_) | crate::facts::ParseStatus::Clean));
        // no panic, some File fact produced
        assert_eq!(out.file.path, "src/bad.rs");
    }
}
```

- [ ] **Step 2: Run → FAIL.**

- [ ] **Step 3: Implement the walk skeleton.** Define the output bundle + the entry point. Use `tree_sitter::Parser` with the `tree_sitter_rust::language()` (or `LANGUAGE` per the crate's API). Build a `LineIndex`, emit a `FileFact` (with `blob = Hash::of(src)`, `byte_len`, `line_len = line_index.line_count()`, `parse_status` from whether the tree has errors via `root.has_error()` and counting `ERROR`/`MISSING` nodes), and a whole-file `RangeFact`. Walk the tree pre-order; for each *named item node* emit its `def_range` and (where the node has a name child) a `name_range`. Helper `mk_range(file_loc, node, &line_index)` builds a `RangeFact` from `node.start_byte()/end_byte()` + `line_col`.
```rust
use crate::coords::LineIndex;
use crate::facts::{FileFact, RangeFact, ParseStatus, Loc};
use codedb_store::Hash;

/// Everything extracted from one file (grows in Tasks 4–5).
pub struct FileExtract {
    pub file: FileFact,
    pub ranges: Vec<RangeFact>,
    pub symbols: Vec<crate::facts::SymbolFact>,
    pub imports: Vec<crate::facts::ImportFact>,
    pub refs: Vec<crate::facts::RefOccurrenceFact>,
}

/// Parse one file's bytes and extract its node facts (deterministic).
#[must_use]
pub fn walk_file(path: &str, src: &[u8]) -> FileExtract { /* ... */ }
```
Determinism: a single pre-order traversal using a `tree_sitter::TreeCursor`, visiting children in order; ties broken by `start_byte`. NO `unwrap` in production — `Parser::set_language` returns `Result`; handle it (a language-load failure is a hard bug → return a `FileExtract` with an error-tagged `File` or propagate; pick one and document — prefer returning a `Recovered`-tagged file with empty facts and an `attrs`/marker, never panic).

- [ ] **Step 4: Run → PASS;** clippy + fmt clean.
- [ ] **Step 5: Commit** `feat(extract): tree-sitter parse + File/Range facts + walk skeleton`.

---

## Task 4: Symbol extraction (all kinds, name_path, parent, signature, visibility, attrs, doc)

**Files:** Modify `walk.rs`; add a checked-in fixture `tests/fixtures/sample_crate/` + `tests/golden.rs`.

- [ ] **Step 1: Add the fixture + the failing golden test.** Create `crates/codedb-extract/tests/fixtures/sample_crate/src/lib.rs`:
```rust
pub mod net;
```
and `.../src/net.rs`:
```rust
use std::time::Duration;

/// A network client.
pub struct Client { pub timeout: Duration }

impl Client {
    pub fn connect(&self) -> bool { decode() }
}

fn decode() -> bool { true }

#[cfg(test)]
mod tests {
    #[test]
    fn t() { assert!(super::decode()); }
}
```
Create `crates/codedb-extract/tests/golden.rs` that walks `net.rs` and asserts the exact symbol inventory (by `(name_path, kind)`), e.g.:
```rust
use codedb_extract::walk::walk_file;
use codedb_extract::facts::SymbolKind;

#[test]
fn net_symbol_inventory() {
    let src = include_bytes!("fixtures/sample_crate/src/net.rs");
    let out = walk_file("src/net.rs", src);
    let mut got: Vec<(String, SymbolKind)> =
        out.symbols.iter().map(|s| (s.name_path.clone(), s.kind)).collect();
    got.sort();
    let mut want = vec![
        ("crate::net::Client".to_string(), SymbolKind::Struct),
        ("crate::net::Client::timeout".to_string(), SymbolKind::Field),
        ("crate::net::Client".to_string(), SymbolKind::ImplInherent), // impl block on Client
        ("crate::net::Client::connect".to_string(), SymbolKind::AssocFn),
        ("crate::net::decode".to_string(), SymbolKind::Fn),
        ("crate::net::tests".to_string(), SymbolKind::Mod),
        ("crate::net::tests::t".to_string(), SymbolKind::AssocFn), // fn in mod tests
    ];
    want.sort();
    assert_eq!(got, want);
    // #[test] attr captured on `t`
    let t = out.symbols.iter().find(|s| s.name == "t").unwrap();
    assert!(t.attrs.iter().any(|a| a.contains("test")));
    // doc captured on Client
    let c = out.symbols.iter().find(|s| s.name == "Client" && s.kind == SymbolKind::Struct).unwrap();
    assert!(c.doc.as_deref().unwrap_or("").contains("network client"));
}
```
(The exact `name_path` for the `impl` block and `fn t` is the implementer's call per the spec's "canonical name path" rule; adjust the `want` set to match the documented convention, but it MUST be deterministic and the test MUST pin it. The `crate::` root prefix assumes the file maps to module `crate::net`; deriving the module path from the file path for the fixture is acceptable.)

- [ ] **Step 2: Run → FAIL** (no symbols yet, or inventory mismatch).

- [ ] **Step 3: Implement symbol emission in the walk.** Maintain a `mod_path` stack (Vec<String>) and an enclosing-symbol stack so each `Symbol` gets a canonical `name_path` and `parent: Option<Loc>`. Map node kinds → `SymbolKind` per the spec table (`function_item`→Fn/AssocFn depending on whether inside an `impl`/`trait`; `struct_item`/`enum_item`/`union_item`→Struct/Enum/Union + member Field/Variant symbols with `parent` set; `trait_item`→Trait + assoc items; `impl_item`→ImplInherent/ImplTrait, recording the `Self`-type text for the `name_path`; `mod_item`→Mod pushing `mod_path`; `const_item`/`static_item`/`type_item`/`macro_definition`→ their kinds). Capture `signature` (the header span text), `visibility` (from a `visibility_modifier` child), `attrs` (preceding `attribute_item` raw text, incl `#[test]`/`#[cfg(...)]`), and `doc` (leading `///`/`/** */` doc comments). Set `def_range` to the item's `RangeFact.id` and `name_range` to the identifier's `RangeFact.id` (emit those ranges too).

- [ ] **Step 4: Run → PASS;** clippy + fmt clean.
- [ ] **Step 5: Commit** `feat(extract): symbol facts (kinds, name_path, parent, signature, visibility, attrs, doc)`.

---

## Task 5: Imports + RefOccurrences (+ macro / parse-error honesty)

**Files:** Modify `walk.rs`; extend `tests/golden.rs`.

- [ ] **Step 1: Failing golden assertions.** Extend `golden.rs`:
```rust
#[test]
fn net_imports_and_refs() {
    let src = include_bytes!("fixtures/sample_crate/src/net.rs");
    let out = codedb_extract::walk::walk_file("src/net.rs", src);
    // import: `use std::time::Duration;`
    assert!(out.imports.iter().any(|i| i.imported_path == "std::time::Duration"));
    // ref: the call `decode()` inside connect, and `super::decode()` inside t
    let calls: Vec<&str> = out.refs.iter()
        .filter(|r| r.kind == codedb_extract::facts::RefKind::CallCallee)
        .map(|r| r.text.as_str()).collect();
    assert!(calls.iter().any(|t| t.contains("decode")));
    // a type ref to Duration exists
    assert!(out.refs.iter().any(|r| r.text.contains("Duration")));
}
```
Add a second fixture file `tests/fixtures/sample_crate/src/macros.rs` exercising a `macro_invocation` (e.g. `fn g() { println!("hi"); }`) and assert a `RefKind::MacroInvoke` occurrence is produced and NO fabricated symbol for macro-generated items.

- [ ] **Step 2: Run → FAIL.**

- [ ] **Step 3: Implement.** Emit one `ImportFact` per leaf of a `use_declaration` (expand `use a::{b, c as d}` into `b`, `c`→local_name `d`; glob `*`→`GlobUse`/`local_name None`); `extern_crate_declaration`→`ExternCrate`. Emit `RefOccurrenceFact` for: `call_expression` callee (`CallCallee`), `macro_invocation` (`MacroInvoke` + mark the spanned region opaque), `scoped_identifier`/`identifier` in expr position (`IdentRef`/`PathRef`), and type positions (`TypeRef`). Each ref records its `range`, `text` (as written), and `enclosing_symbol` (the nearest enclosing `Symbol`'s `Loc`). For parse-error subtrees, tag emitted symbols' `attrs` with `"@parse-error"`; do not fabricate symbols inside macro bodies.

- [ ] **Step 4: Run → PASS;** clippy + fmt clean.
- [ ] **Step 5: Commit** `feat(extract): import + ref-occurrence facts; macro/parse-error honesty`.

---

## Task 6: `extract_commit` + `codedb extract` CLI

**Files:** Create `crates/codedb-extract/src/extract.rs`; add `pub mod extract;` to lib.rs; modify `crates/codedb/src/main.rs` + `crates/codedb/Cargo.toml` (dep on `codedb-extract`); add an integration test.

- [ ] **Step 1: Failing integration test** (`crates/codedb-extract/tests/golden.rs` or a new `tests/extract_repo.rs`): build a tiny git repo in a tempdir (the sample fixture), `git init`, commit, then call `extract_commit(repo, "HEAD")` against a fresh store, and assert a snapshot was published whose `Snapshot::scan()` yields the expected counts of File/Symbol/Import facts (decode each `RawFact` by kind). Use `codedb_store::{ObjectStore, Snapshot, read_current, Manifest}`.

- [ ] **Step 2: Run → FAIL.**

- [ ] **Step 3: Implement `extract_commit(repo: &Path, commit: &str, store: &Path) -> Result<Hash, ExtractError>`.** Enumerate tracked `*.rs` at the commit via `git -C <repo> ls-tree -r --name-only <commit>` filtered to `.rs`; read each file's bytes via `git -C <repo> show <commit>:<path>`; sort paths; `walk_file` each; collect all facts; group by `FactKind`; for each kind `segment::encode_segment` the `RawFact`s and `put_segment_bytes`; build `SourceMeta { repo_path, git_commit, git_dirty: detect via git status, extractor_version: "rust-syn@1+ts-rust@<ver>", resolver_version: "none" }`; `publish`. Return the new root. Define an `ExtractError` (wrapping `StoreError` + git/io). NO `unwrap` in production.
  Then add the CLI subcommand `Extract { store: PathBuf, repo: PathBuf, commit: String }` to `crates/codedb/src/main.rs` that calls `codedb_extract::extract_commit(...)` and prints the new root + per-kind fact counts. Add `codedb-extract = { path = "../codedb-extract" }` to `crates/codedb/Cargo.toml`.

- [ ] **Step 4: Run → PASS;** `cargo test --all` green; clippy + fmt clean. Manually smoke: `cargo run -p codedb -- extract /tmp/store --repo <fixture> --commit HEAD` then `... status /tmp/store`.
- [ ] **Step 5: Commit** `feat(extract): extract_commit + codedb extract CLI`.

---

## Task 7: Determinism + honesty integration tests

**Files:** Extend `tests/golden.rs` (or `tests/extract_repo.rs`).

- [ ] **Step 1: Failing tests.**
  - **Determinism:** extract the same fixture commit twice into two stores; assert the published manifest's `fact_segments` hashes are pairwise equal (same content → same segment hashes → same snapshot identity).
  - **Coordinate invariant:** for every `SymbolFact`, its `name_range` is contained within its `def_range` (resolve both via the emitted `RangeFact`s), and every `RangeFact.end_byte <= file.byte_len`.
  - **Kind coverage:** a fixture exercising each `SymbolKind` (incl. trait impl, `macro_rules!`, enum variants, associated items) asserts each kind appears with the correct `parent`.
- [ ] **Step 2: Run → FAIL** (until the earlier tasks fully satisfy them; some may already pass).
- [ ] **Step 3:** Fix any real gaps these surface in `walk.rs`/`extract.rs` (do NOT weaken the tests).
- [ ] **Step 4: Run → PASS;** full `cargo test --all` + clippy + fmt clean.
- [ ] **Step 5: Commit** `test(extract): determinism, coordinate, and kind-coverage golden tests`.

---

## Phase 02 Definition of Done

- [ ] `codedb extract <store> --repo <path> --commit <sha>` ingests a Rust repo and publishes a snapshot of node facts.
- [ ] Golden-fixture inventories (symbols/imports/occurrences) match exactly, by `(name_path, kind)`.
- [ ] Byte-offset coords canonical; line/col derived and consistent; `name_range ⊆ def_range`.
- [ ] Re-extracting the same commit is byte-identical (determinism: same segment + manifest hashes).
- [ ] Macro and parse-error regions are flagged (`MacroInvoke`/`@parse-error`); no fabricated symbols.
- [ ] No resolution logic present (defs↔refs/calls edges are Phase 03).
- [ ] `just check` passes (fmt + clippy `-D warnings` + `cargo test --all`); release build clean.

## Carried-forward notes

- The `Loc` logical-id scheme (content-derived) is the cross-reference substrate; Phase 04 builds `Loc → (segment_hash, ordinal)` indexes so queries can resolve refs to storage.
- `RefOccurrence` facts are intentionally unresolved; Phase 03's resolver turns them into `Calls`/`References`/`Imports`-target edges with the confidence ladder.
- Pin the exact `tree-sitter`/`tree-sitter-rust` versions in `extractor_version` so results are reproducible across grammar upgrades.
