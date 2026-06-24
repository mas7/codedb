# CodeDB v1 — Phase 01: Project Scaffold + Storage Core — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Stand up the standalone `codedb` Rust project and deliver a single-process, append-only, content-addressed object store with immutable fact segments, an atomically-published manifest (snapshot), crash-safe commit, a read-only snapshot view, mark-from-roots GC, and a `codedb init|status|gc` CLI.

**Architecture:** A Cargo workspace at `~/Herd/codedb`. A GPU-free library crate `codedb-store` owns all storage (hashing, object store, segments, manifest, commit protocol, snapshot reader, gc). A thin binary crate `codedb` exposes the CLI. Everything except the `current` root pointer is immutable and content-addressed (filename = BLAKE3 of bytes); commits publish a new manifest via `temp → fsync → rename → fsync(dir)` so exactly one complete snapshot is valid at every instant.

**Tech Stack:** Rust (edition 2021), `blake3` (hashing), `serde` + `postcard` (deterministic codec), `thiserror` (lib errors), `clap` (CLI), `anyhow` (bin), `proptest` + `tempfile` (tests). Governance equivalent to the lini constitution via workspace lints (`clippy::unwrap_used = deny`, `missing_docs = warn`) and a `just check` recipe.

**Spec source:** `~/Herd/lini/docs/superpowers/specs/2026-06-24-codedb-standalone/` — `00-foundations.md` (fact model), `v1-structural-core/v1-overview.md`, `phase-01-storage-core.md`. This plan implements Phase 01 only.

**Scope-fix recorded:** the spec's `Manifest.created_unix_ms` conflicts with the "same fact set → same manifest hash" determinism requirement. **Resolution (this plan):** the content-addressed manifest contains **no wall-clock field**; all manifest fields are identity-bearing. (If a commit time is ever needed it goes in a side, non-addressed log — out of scope for Phase 01.)

---

## File structure (locked here)

```
~/Herd/codedb/
  Cargo.toml                      # workspace + shared lints + shared deps
  rust-toolchain.toml             # pin toolchain
  .gitignore
  justfile                        # `just check` = fmt + clippy -D warnings + test
  README.md
  crates/
    codedb-store/
      Cargo.toml
      src/
        lib.rs                    # crate docs + module wiring + pub re-exports
        error.rs                  # StoreError (thiserror)
        hash.rs                   # Hash (BLAKE3-256), hex render/parse
        fact.rs                   # FactKind, RawFact (opaque framed record; typed facts arrive in Phase 02)
        object.rs                 # content-addressed blob store
        segment.rs                # SegmentHeader/Record/SegmentFooter read+write
        manifest.rs               # Manifest type, canonical (de)serialize, snapshot identity
        commit.rs                 # begin_commit/put_segment/put_index/publish + crash-safe protocol
        snapshot.rs               # Snapshot read view, scan, read_fact, verify_object
        gc.rs                     # mark-from-roots sweep, GcStats
      tests/
        crash_safety.rs           # interrupt-publish-at-each-step differential test
    codedb/
      Cargo.toml
      src/
        main.rs                   # clap CLI: init | status | gc
```

Future crates (`codedb-extract`, `codedb-resolve`, `codedb-query`, `codedb-context`, `codedb-bench`) are added by later phase plans; do **not** create them now.

---

## Task 0: Scaffold the standalone workspace

**Files:**
- Create: `~/Herd/codedb/Cargo.toml`
- Create: `~/Herd/codedb/rust-toolchain.toml`
- Create: `~/Herd/codedb/.gitignore`
- Create: `~/Herd/codedb/justfile`
- Create: `~/Herd/codedb/README.md`
- Create: `~/Herd/codedb/crates/codedb-store/Cargo.toml`
- Create: `~/Herd/codedb/crates/codedb-store/src/lib.rs`
- Create: `~/Herd/codedb/crates/codedb/Cargo.toml`
- Create: `~/Herd/codedb/crates/codedb/src/main.rs`

- [ ] **Step 1: Create the directory and init git**

```bash
mkdir -p ~/Herd/codedb/crates/codedb-store/src ~/Herd/codedb/crates/codedb-store/tests ~/Herd/codedb/crates/codedb/src
cd ~/Herd/codedb && git init -b main
```

- [ ] **Step 2: Write the workspace `Cargo.toml`** (`~/Herd/codedb/Cargo.toml`)

```toml
[workspace]
resolver = "2"
members = ["crates/codedb-store", "crates/codedb"]

[workspace.package]
version = "0.1.0"
edition = "2021"
license = "MIT OR Apache-2.0"
repository = "local"

[workspace.dependencies]
blake3 = "1"
serde = { version = "1", features = ["derive"] }
postcard = { version = "1", features = ["use-std"] }
thiserror = "1"
clap = { version = "4", features = ["derive"] }
anyhow = "1"
proptest = "1"
tempfile = "3"

[workspace.lints.rust]
missing_docs = "warn"
```

> **Lint policy (lini-equivalent governance):** `unwrap_used` is **not** set as a
> workspace lint, because that would also flag `.unwrap()` in tests. Instead each
> library/binary crate root denies it for production code only via
> `#![cfg_attr(not(test), deny(clippy::unwrap_used))]` (Steps 5 & 6). `expect` is
> *allowed* — invariant-documenting `.expect("…")` is acceptable. Production code uses
> `?`/`expect`, never `.unwrap()`; tests may use `.unwrap()`/`.expect()` freely.
> `missing_docs = "warn"` + `clippy -D warnings` means **every `pub` item needs a doc
> comment**.

- [ ] **Step 3: Write `rust-toolchain.toml`, `.gitignore`, `justfile`, `README.md`**

`rust-toolchain.toml`:
```toml
[toolchain]
channel = "stable"
components = ["rustfmt", "clippy"]
```

`.gitignore`:
```gitignore
/target
**/*.rs.bk
.DS_Store
```

`justfile`:
```just
# Standalone equivalent of `cargo xtask check`.
check:
    cargo fmt --all -- --check
    cargo clippy --all-targets --all-features -- -D warnings
    cargo test --all
```

`README.md`:
```markdown
# CodeDB

Standalone, content-addressed, code-native database. v1 = structural core
(does structural context beat reading files?). See the plan + spec under
`docs/superpowers/`.

Run checks: `just check` (or `cargo fmt --check && cargo clippy --all-targets -- -D warnings && cargo test`).
```

- [ ] **Step 4: Write `crates/codedb-store/Cargo.toml`**

```toml
[package]
name = "codedb-store"
version.workspace = true
edition.workspace = true
license.workspace = true

[dependencies]
blake3.workspace = true
serde.workspace = true
postcard.workspace = true
thiserror.workspace = true

[dev-dependencies]
proptest.workspace = true
tempfile.workspace = true

[lints]
workspace = true
```

- [ ] **Step 5: Write a minimal `crates/codedb-store/src/lib.rs`**

```rust
//! CodeDB storage core: content-addressed, append-only object store with
//! immutable fact segments and an atomically published manifest (snapshot).
#![forbid(unsafe_code)]
#![cfg_attr(not(test), deny(clippy::unwrap_used))]

pub mod error;
pub mod hash;

pub use error::StoreError;
pub use hash::Hash;
```

- [ ] **Step 6: Write `crates/codedb/Cargo.toml` and a placeholder `main.rs`**

`crates/codedb/Cargo.toml`:
```toml
[package]
name = "codedb"
version.workspace = true
edition.workspace = true
license.workspace = true

[[bin]]
name = "codedb"
path = "src/main.rs"

[dependencies]
codedb-store = { path = "../codedb-store" }
clap.workspace = true
anyhow.workspace = true

[lints]
workspace = true
```

`crates/codedb/src/main.rs`:
```rust
//! CodeDB command-line interface.
#![cfg_attr(not(test), deny(clippy::unwrap_used))]
fn main() -> anyhow::Result<()> {
    println!("codedb v{}", env!("CARGO_PKG_VERSION"));
    Ok(())
}
```

- [ ] **Step 7: Create `error.rs` and `hash.rs` stubs so the crate compiles**

`crates/codedb-store/src/error.rs`:
```rust
//! Error type for the storage core.
use std::path::PathBuf;

/// Errors returned by the storage core.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// An I/O operation failed.
    #[error("io error at {path:?}: {source}")]
    Io {
        /// Path involved, if known.
        path: PathBuf,
        /// Underlying error.
        source: std::io::Error,
    },
    /// Stored bytes did not match their expected content hash.
    #[error("integrity error: expected {expected}, got {actual}")]
    Integrity {
        /// Expected hash (hex).
        expected: String,
        /// Actual hash (hex).
        actual: String,
    },
    /// A serialized structure could not be decoded.
    #[error("decode error: {0}")]
    Decode(String),
    /// A referenced object/segment/manifest was not found.
    #[error("not found: {0}")]
    NotFound(String),
}
```

`crates/codedb-store/src/hash.rs`:
```rust
//! Content hashing (BLAKE3-256) and hex rendering.

/// A 256-bit BLAKE3 content hash, rendered/parsed as lowercase hex.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Hash([u8; 32]);

impl Hash {
    /// Hash arbitrary bytes.
    #[must_use]
    pub fn of(bytes: &[u8]) -> Self {
        Self(*blake3::hash(bytes).as_bytes())
    }
    /// Raw 32 bytes.
    #[must_use]
    pub fn as_bytes(&self) -> &[u8; 32] {
        &self.0
    }
}

impl std::fmt::Display for Hash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        for b in &self.0 {
            write!(f, "{b:02x}")?;
        }
        Ok(())
    }
}

impl std::fmt::Debug for Hash {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Hash({self})")
    }
}
```

- [ ] **Step 8: Build to verify the workspace compiles**

Run: `cd ~/Herd/codedb && cargo build`
Expected: compiles clean (two crates).

- [ ] **Step 9: Commit**

```bash
cd ~/Herd/codedb
git add -A
git commit -m "chore: scaffold codedb workspace (store lib + cli, lints, justfile)"
```

---

## Task 1: Hash hex parsing + sharded path helper

**Files:**
- Modify: `crates/codedb-store/src/hash.rs`
- Test: `crates/codedb-store/src/hash.rs` (inline `#[cfg(test)]`)

- [ ] **Step 1: Write the failing test**

Add to `hash.rs`:
```rust
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hex_roundtrips_and_is_stable() {
        let h = Hash::of(b"hello codedb");
        let s = h.to_string();
        assert_eq!(s.len(), 64);
        let parsed = Hash::from_hex(&s).expect("valid hex");
        assert_eq!(h, parsed);
        // stable across calls
        assert_eq!(Hash::of(b"hello codedb"), h);
    }

    #[test]
    fn shard_prefix_is_first_two_hex_chars() {
        let h = Hash::of(b"x");
        let (shard, rest) = h.shard();
        assert_eq!(shard.len(), 2);
        assert!(h.to_string().starts_with(&shard));
        assert!(h.to_string().ends_with(&rest));
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p codedb-store hash::`
Expected: FAIL — `from_hex` and `shard` not found.

- [ ] **Step 3: Write minimal implementation**

Add to `impl Hash`:
```rust
    /// Parse a 64-char lowercase hex string into a hash.
    pub fn from_hex(s: &str) -> Result<Self, crate::StoreError> {
        if s.len() != 64 {
            return Err(crate::StoreError::Decode(format!("hash hex len {} != 64", s.len())));
        }
        let mut out = [0u8; 32];
        for (i, byte) in out.iter_mut().enumerate() {
            let hi = s.as_bytes()[i * 2];
            let lo = s.as_bytes()[i * 2 + 1];
            *byte = (nib(hi)? << 4) | nib(lo)?;
        }
        Ok(Self(out))
    }

    /// Return `(shard, rest)` where `shard` is the first two hex chars.
    #[must_use]
    pub fn shard(&self) -> (String, String) {
        let s = self.to_string();
        (s[..2].to_string(), s[2..].to_string())
    }
```

And a free helper in `hash.rs`:
```rust
fn nib(c: u8) -> Result<u8, crate::StoreError> {
    match c {
        b'0'..=b'9' => Ok(c - b'0'),
        b'a'..=b'f' => Ok(c - b'a' + 10),
        _ => Err(crate::StoreError::Decode(format!("bad hex nibble {c:#x}"))),
    }
}
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p codedb-store hash::`
Expected: PASS (2 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/codedb-store/src/hash.rs
git commit -m "feat(store): hash hex parse + sharded path helper"
```

---

## Task 2: Content-addressed object store

**Files:**
- Create: `crates/codedb-store/src/object.rs`
- Modify: `crates/codedb-store/src/lib.rs` (add `pub mod object;`)
- Test: inline in `object.rs`

- [ ] **Step 1: Write the failing test**

`crates/codedb-store/src/object.rs`:
```rust
//! Content-addressed blob store: `objects/<aa>/<hash>`.
use crate::{Hash, StoreError};
use std::path::{Path, PathBuf};

/// A content-addressed blob store rooted at a `objects/` directory.
pub struct ObjectStore {
    root: PathBuf, // the store root; objects live under root/objects/
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn put_is_idempotent_and_get_roundtrips() {
        let dir = tempfile::tempdir().unwrap();
        let os = ObjectStore::open(dir.path()).unwrap();
        let h1 = os.put(b"alpha").unwrap();
        let h2 = os.put(b"alpha").unwrap(); // idempotent
        assert_eq!(h1, h2);
        assert_eq!(os.get(h1).unwrap(), b"alpha");
        assert!(os.contains(h1));
        os.verify(h1).unwrap();
    }

    #[test]
    fn get_missing_is_not_found() {
        let dir = tempfile::tempdir().unwrap();
        let os = ObjectStore::open(dir.path()).unwrap();
        let missing = Hash::of(b"never written");
        assert!(matches!(os.get(missing), Err(StoreError::NotFound(_))));
    }
}
```
(Tests use `.unwrap()` freely — per the Task 0 lint policy, `unwrap_used` is denied only in non-test production code via the crate attribute, never in tests.)

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p codedb-store object::`
Expected: FAIL — `ObjectStore::open/put/get/contains/verify` not found.

- [ ] **Step 3: Write minimal implementation**

Add to `object.rs`:
```rust
impl ObjectStore {
    /// Open (creating `objects/` if needed) a store rooted at `root`.
    pub fn open(root: &Path) -> Result<Self, StoreError> {
        let objects = root.join("objects");
        std::fs::create_dir_all(&objects).map_err(|e| StoreError::Io { path: objects, source: e })?;
        Ok(Self { root: root.to_path_buf() })
    }

    fn path_for(&self, h: Hash) -> PathBuf {
        let (shard, rest) = h.shard();
        self.root.join("objects").join(shard).join(rest)
    }

    /// True if the object exists.
    #[must_use]
    pub fn contains(&self, h: Hash) -> bool {
        self.path_for(h).exists()
    }

    /// Store bytes; returns their content hash. Idempotent.
    pub fn put(&self, bytes: &[u8]) -> Result<Hash, StoreError> {
        let h = Hash::of(bytes);
        let dest = self.path_for(h);
        if dest.exists() {
            return Ok(h);
        }
        let parent = dest.parent().expect("object path has parent").to_path_buf();
        std::fs::create_dir_all(&parent).map_err(|e| StoreError::Io { path: parent, source: e })?;
        crate::commit::atomic_write(&dest, bytes)?; // shared fsync+rename helper (Task 6 defines it; stub now)
        Ok(h)
    }

    /// Load an object by hash.
    pub fn get(&self, h: Hash) -> Result<Vec<u8>, StoreError> {
        let p = self.path_for(h);
        match std::fs::read(&p) {
            Ok(b) => Ok(b),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                Err(StoreError::NotFound(h.to_string()))
            }
            Err(e) => Err(StoreError::Io { path: p, source: e }),
        }
    }

    /// Re-hash an object and confirm it matches its address.
    pub fn verify(&self, h: Hash) -> Result<(), StoreError> {
        let bytes = self.get(h)?;
        let actual = Hash::of(&bytes);
        if actual == h {
            Ok(())
        } else {
            Err(StoreError::Integrity { expected: h.to_string(), actual: actual.to_string() })
        }
    }
}
```

NOTE: `put` calls `crate::commit::atomic_write`. To keep this task self-contained, add a temporary direct write here and replace with the shared helper in Task 6. For now, inline:
```rust
        // TEMP until Task 6: write directly (replaced by atomic_write).
        std::fs::write(&dest, bytes).map_err(|e| StoreError::Io { path: dest.clone(), source: e })?;
```
(Delete the `crate::commit::atomic_write(&dest, bytes)?;` line; the TEMP line above replaces it. Task 6 swaps in the crash-safe helper.)

Add `pub mod object;` and `pub use object::ObjectStore;` to `lib.rs`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p codedb-store object::`
Expected: PASS (2 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/codedb-store/src/object.rs crates/codedb-store/src/lib.rs
git commit -m "feat(store): content-addressed object store (idempotent put/get/verify)"
```

---

## Task 3: Fact framing types (`FactKind`, `RawFact`)

**Files:**
- Create: `crates/codedb-store/src/fact.rs`
- Modify: `crates/codedb-store/src/lib.rs`
- Test: inline

> Phase 01 stores **opaque framed records** (`kind` byte + payload bytes). The *typed* fact model (the foundations `Envelope`/`Predicate`) serializes into `payload` in Phase 02. This keeps the storage substrate decoupled from the fact schema.

- [ ] **Step 1: Write the failing test**

`crates/codedb-store/src/fact.rs`:
```rust
//! Opaque fact framing for Phase 01. Typed facts (Phase 02) serialize into `payload`.

/// Discriminant for a framed record. Stable wire numbers; never renumber.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum FactKind {
    /// A source file fact (Phase 02).
    File = 1,
    /// A symbol definition fact (Phase 02).
    Symbol = 2,
    /// A byte-range fact (Phase 02).
    Range = 3,
    /// An import fact (Phase 02).
    Import = 4,
    /// A graph edge fact (Phase 03).
    Edge = 5,
    /// An unresolved reference occurrence (Phase 02).
    RefOccurrence = 6,
}

/// An opaque framed record: a kind tag plus already-serialized payload bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RawFact {
    /// The record kind.
    pub kind: FactKind,
    /// The serialized payload (typed-fact bytes in Phase 02+).
    pub payload: Vec<u8>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn factkind_roundtrips_through_u8() {
        for k in [FactKind::File, FactKind::Symbol, FactKind::Range, FactKind::Import, FactKind::Edge, FactKind::RefOccurrence] {
            let n = k as u8;
            assert_eq!(FactKind::from_u8(n), Some(k));
        }
        assert_eq!(FactKind::from_u8(0), None);
        assert_eq!(FactKind::from_u8(99), None);
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p codedb-store fact::`
Expected: FAIL — `from_u8` not found.

- [ ] **Step 3: Write minimal implementation**

Add to `fact.rs`:
```rust
impl FactKind {
    /// Parse a wire discriminant back into a `FactKind`.
    #[must_use]
    pub fn from_u8(n: u8) -> Option<Self> {
        match n {
            1 => Some(Self::File),
            2 => Some(Self::Symbol),
            3 => Some(Self::Range),
            4 => Some(Self::Import),
            5 => Some(Self::Edge),
            6 => Some(Self::RefOccurrence),
            _ => None,
        }
    }
}
```
Add `pub mod fact;` and `pub use fact::{FactKind, RawFact};` to `lib.rs`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p codedb-store fact::`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/codedb-store/src/fact.rs crates/codedb-store/src/lib.rs
git commit -m "feat(store): opaque fact framing (FactKind, RawFact)"
```

---

## Task 4: Fact segment format (write → seal → scan)

**Files:**
- Create: `crates/codedb-store/src/segment.rs`
- Modify: `crates/codedb-store/src/lib.rs`
- Test: inline (round-trip + determinism + truncation rejection)

- [ ] **Step 1: Write the failing test**

`crates/codedb-store/src/segment.rs`:
```rust
//! Immutable, length-prefixed, framed fact segments.
//!
//! Layout: `SegmentHeader` ++ [`Record`]* ++ `SegmentFooter`. Once sealed and
//! content-addressed, a segment is never mutated.
use crate::{FactKind, RawFact, StoreError};

const MAGIC: &[u8; 8] = b"CDB1SEG\0";
const FORMAT_VERSION: u16 = 1;

/// Serialize a set of facts into a sealed segment's bytes (deterministic).
pub fn encode_segment(fact_schema_version: u16, facts: &[RawFact]) -> Vec<u8> { unimplemented!() }

/// Decode and validate a sealed segment into its records.
pub fn decode_segment(bytes: &[u8]) -> Result<Vec<RawFact>, StoreError> { unimplemented!() }

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> Vec<RawFact> {
        vec![
            RawFact { kind: FactKind::File, payload: b"file-a".to_vec() },
            RawFact { kind: FactKind::Symbol, payload: b"sym-1".to_vec() },
        ]
    }

    #[test]
    fn segment_roundtrips() {
        let bytes = encode_segment(1, &sample());
        assert_eq!(decode_segment(&bytes).unwrap(), sample());
    }

    #[test]
    fn segment_encoding_is_deterministic() {
        assert_eq!(encode_segment(1, &sample()), encode_segment(1, &sample()));
    }

    #[test]
    fn truncated_segment_is_rejected() {
        let bytes = encode_segment(1, &sample());
        let truncated = &bytes[..bytes.len() - 4];
        assert!(decode_segment(truncated).is_err());
    }

    #[test]
    fn corrupt_body_fails_footer_integrity() {
        let mut bytes = encode_segment(1, &sample());
        let mid = bytes.len() / 2;
        bytes[mid] ^= 0xFF; // flip a byte in the body
        assert!(matches!(decode_segment(&bytes), Err(StoreError::Integrity { .. } | StoreError::Decode(_))));
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p codedb-store segment::`
Expected: FAIL — `unimplemented!()` panics.

- [ ] **Step 3: Write minimal implementation**

Replace the two `unimplemented!()` functions:
```rust
pub fn encode_segment(fact_schema_version: u16, facts: &[RawFact]) -> Vec<u8> {
    // Body first (records), so the footer can hash it.
    let mut body = Vec::new();
    for f in facts {
        let len = u32::try_from(f.payload.len()).expect("payload < 4GiB");
        body.extend_from_slice(&len.to_le_bytes());
        body.push(f.kind as u8);
        body.extend_from_slice(&f.payload);
    }
    let record_count = u32::try_from(facts.len()).expect("record_count < 4G");
    let body_len = body.len() as u64;
    let body_hash = crate::Hash::of(&body);

    let mut out = Vec::with_capacity(8 + 2 + 2 + 4 + 8 + body.len() + 32 + 4);
    out.extend_from_slice(MAGIC);
    out.extend_from_slice(&FORMAT_VERSION.to_le_bytes());
    out.extend_from_slice(&fact_schema_version.to_le_bytes());
    out.extend_from_slice(&record_count.to_le_bytes());
    out.extend_from_slice(&body_len.to_le_bytes());
    out.extend_from_slice(&body);
    out.extend_from_slice(body_hash.as_bytes());        // footer: body integrity
    out.extend_from_slice(&record_count.to_le_bytes()); // footer: repeated count (crash cross-check)
    out
}

pub fn decode_segment(bytes: &[u8]) -> Result<Vec<RawFact>, StoreError> {
    const HEADER: usize = 8 + 2 + 2 + 4 + 8;
    const FOOTER: usize = 32 + 4;
    if bytes.len() < HEADER + FOOTER {
        return Err(StoreError::Decode("segment shorter than header+footer".into()));
    }
    if &bytes[0..8] != MAGIC {
        return Err(StoreError::Decode("bad segment magic".into()));
    }
    let record_count = u32::from_le_bytes(bytes[12..16].try_into().expect("4 bytes"));
    let body_len = u64::from_le_bytes(bytes[16..24].try_into().expect("8 bytes")) as usize;
    let body_start = HEADER;
    let body_end = body_start.checked_add(body_len)
        .ok_or_else(|| StoreError::Decode("body_len overflow".into()))?;
    if body_end + FOOTER != bytes.len() {
        return Err(StoreError::Decode("segment length mismatch (truncation?)".into()));
    }
    let body = &bytes[body_start..body_end];

    // Footer integrity.
    let footer = &bytes[body_end..];
    let expected_hash = crate::Hash::of(body);
    if footer[..32] != *expected_hash.as_bytes() {
        return Err(StoreError::Integrity {
            expected: expected_hash.to_string(),
            actual: "footer-mismatch".into(),
        });
    }
    let footer_count = u32::from_le_bytes(footer[32..36].try_into().expect("4 bytes"));
    if footer_count != record_count {
        return Err(StoreError::Decode("header/footer record_count disagree".into()));
    }

    // Parse records.
    let mut out = Vec::with_capacity(record_count as usize);
    let mut p = 0usize;
    while p < body.len() {
        if p + 5 > body.len() {
            return Err(StoreError::Decode("record frame truncated".into()));
        }
        let len = u32::from_le_bytes(body[p..p + 4].try_into().expect("4 bytes")) as usize;
        let kind = FactKind::from_u8(body[p + 4])
            .ok_or_else(|| StoreError::Decode(format!("unknown fact kind {}", body[p + 4])))?;
        p += 5;
        let end = p.checked_add(len).ok_or_else(|| StoreError::Decode("payload len overflow".into()))?;
        if end > body.len() {
            return Err(StoreError::Decode("payload exceeds body".into()));
        }
        out.push(RawFact { kind, payload: body[p..end].to_vec() });
        p = end;
    }
    if out.len() as u32 != record_count {
        return Err(StoreError::Decode("parsed record count mismatch".into()));
    }
    Ok(out)
}
```
Add `pub mod segment;` to `lib.rs`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p codedb-store segment::`
Expected: PASS (4 tests).

- [ ] **Step 5: Add a proptest for round-trip determinism**

Append to `segment.rs` tests:
```rust
    use proptest::prelude::*;
    proptest! {
        #[test]
        fn any_facts_roundtrip(payloads in proptest::collection::vec(proptest::collection::vec(any::<u8>(), 0..64), 0..32)) {
            let facts: Vec<RawFact> = payloads.into_iter()
                .map(|p| RawFact { kind: FactKind::Symbol, payload: p }).collect();
            let bytes = encode_segment(7, &facts);
            prop_assert_eq!(decode_segment(&bytes).unwrap(), facts.clone());
            prop_assert_eq!(encode_segment(7, &facts), bytes); // deterministic
        }
    }
```
Run: `cargo test -p codedb-store segment::` → PASS.

- [ ] **Step 6: Commit**

```bash
git add crates/codedb-store/src/segment.rs crates/codedb-store/src/lib.rs
git commit -m "feat(store): immutable framed fact segments with footer integrity"
```

---

## Task 5: Manifest (snapshot identity)

**Files:**
- Create: `crates/codedb-store/src/manifest.rs`
- Modify: `crates/codedb-store/src/lib.rs`
- Test: inline (canonical encode determinism + roundtrip)

> Scope-fix applied here: **no wall-clock field**. All fields are identity-bearing; segments/indexes are stored sorted by hash so the manifest hash is canonical.

- [ ] **Step 1: Write the failing test**

`crates/codedb-store/src/manifest.rs`:
```rust
//! The manifest: the content-addressed description of one snapshot.
use crate::{Hash, StoreError};
use serde::{Deserialize, Serialize};

/// Source metadata recorded for a snapshot (identity-bearing).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceMeta {
    /// Absolute repo path ingested.
    pub repo_path: String,
    /// 40-hex commit SHA observed (snapshot identity).
    pub git_commit: String,
    /// Was the worktree dirty at ingest? (honesty stamp; identity-bearing).
    pub git_dirty: bool,
    /// Extractor semver (Phase 02).
    pub extractor_version: String,
    /// Resolver semver (Phase 03).
    pub resolver_version: String,
}

/// A reference to a fact segment within a snapshot.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SegmentRef {
    /// Content hash of the segment (hex).
    pub hash: String,
    /// Record count (denormalized for `status`).
    pub record_count: u32,
}

/// A reference to an index within a snapshot (filled in Phase 04).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct IndexRef {
    /// Index name (e.g. "symbol", "path").
    pub name: String,
    /// Content hash of the index object (hex).
    pub hash: String,
}

/// A snapshot description; its content hash is the snapshot identity.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Manifest {
    /// Manifest format version.
    pub format_version: u16,
    /// Fact schema version of the segments.
    pub fact_schema_version: u16,
    /// Source metadata.
    pub source: SourceMeta,
    /// Fact segments composing the snapshot (canonical order: sorted by hash).
    pub fact_segments: Vec<SegmentRef>,
    /// Indexes composing the snapshot (canonical order: sorted by name).
    pub indexes: Vec<IndexRef>,
    /// Previous snapshot's manifest hash (history chain; not freshness).
    pub parent_manifest: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn man(parent: Option<String>) -> Manifest {
        Manifest {
            format_version: 1,
            fact_schema_version: 1,
            source: SourceMeta {
                repo_path: "/x".into(), git_commit: "a".repeat(40), git_dirty: false,
                extractor_version: "0".into(), resolver_version: "0".into(),
            },
            fact_segments: vec![
                SegmentRef { hash: "bb".into(), record_count: 2 },
                SegmentRef { hash: "aa".into(), record_count: 1 },
            ],
            indexes: vec![],
            parent_manifest: parent,
        }
    }

    #[test]
    fn canonical_encode_is_deterministic_and_sorts() {
        let a = man(None).encode().unwrap();
        let b = man(None).encode().unwrap();
        assert_eq!(a, b);
        // decoded segments are sorted by hash (aa before bb)
        let decoded = Manifest::decode(&a).unwrap();
        assert_eq!(decoded.fact_segments[0].hash, "aa");
    }

    #[test]
    fn hash_changes_with_parent() {
        let h0 = Hash::of(&man(None).encode().unwrap());
        let h1 = Hash::of(&man(Some("zz".into())).encode().unwrap());
        assert_ne!(h0, h1);
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p codedb-store manifest::`
Expected: FAIL — `encode`/`decode` not found.

- [ ] **Step 3: Write minimal implementation**

Add to `manifest.rs`:
```rust
impl Manifest {
    /// Canonically serialize: sort segments by hash and indexes by name, then postcard.
    pub fn encode(&self) -> Result<Vec<u8>, StoreError> {
        let mut m = self.clone();
        m.fact_segments.sort_by(|a, b| a.hash.cmp(&b.hash));
        m.indexes.sort_by(|a, b| a.name.cmp(&b.name));
        postcard::to_stdvec(&m).map_err(|e| StoreError::Decode(format!("manifest encode: {e}")))
    }
    /// Decode a manifest from its canonical bytes.
    pub fn decode(bytes: &[u8]) -> Result<Self, StoreError> {
        postcard::from_bytes(bytes).map_err(|e| StoreError::Decode(format!("manifest decode: {e}")))
    }
}
```
Add `pub mod manifest;` and `pub use manifest::{Manifest, SegmentRef, IndexRef, SourceMeta};` to `lib.rs`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p codedb-store manifest::`
Expected: PASS (2 tests).

- [ ] **Step 5: Commit**

```bash
git add crates/codedb-store/src/manifest.rs crates/codedb-store/src/lib.rs
git commit -m "feat(store): content-addressed manifest (canonical, no wall-clock)"
```

---

## Task 6: Crash-safe atomic write + commit/publish

**Files:**
- Create: `crates/codedb-store/src/commit.rs`
- Modify: `crates/codedb-store/src/object.rs` (use `atomic_write`), `crates/codedb-store/src/lib.rs`
- Test: inline (publish then read `current`)

- [ ] **Step 1: Write the failing test**

`crates/codedb-store/src/commit.rs`:
```rust
//! Crash-safe writes and the commit/publish protocol.
//!
//! Publish sequence: write objects to `tmp/` → fsync → rename into place →
//! fsync(dir) → write manifest the same way → write `current.tmp` → fsync →
//! rename to `current` → fsync(store dir). At every crash point `current`
//! names exactly one complete manifest.
use crate::{Hash, IndexRef, Manifest, ObjectStore, RawFact, SegmentRef, SourceMeta, StoreError};
use std::path::{Path, PathBuf};

/// A staged commit accumulating segments + indexes to publish atomically.
pub struct Commit {
    source: SourceMeta,
    segments: Vec<SegmentRef>,
    indexes: Vec<IndexRef>,
    fact_schema_version: u16,
}

/// Crash-safe write of `bytes` to `dest` (same-filesystem temp+fsync+rename+dir-fsync).
pub fn atomic_write(dest: &Path, bytes: &[u8]) -> Result<(), StoreError> { unimplemented!() }

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn publish_flips_current_to_a_readable_manifest() {
        let dir = tempfile::tempdir().unwrap();
        let store_root = dir.path();
        let os = ObjectStore::open(store_root).unwrap();

        let src = SourceMeta {
            repo_path: "/x".into(), git_commit: "a".repeat(40), git_dirty: false,
            extractor_version: "0".into(), resolver_version: "0".into(),
        };
        let mut c = begin_commit(src, 1);
        let seg_bytes = crate::segment::encode_segment(1, &[
            RawFact { kind: crate::FactKind::File, payload: b"f".to_vec() },
        ]);
        put_segment_bytes(&mut c, &os, &seg_bytes, 1).unwrap();
        let root = publish(c, &os, store_root).unwrap();

        // `current` exists and points at our manifest.
        let current = std::fs::read_to_string(store_root.join("current")).unwrap();
        assert_eq!(current.trim(), root.to_string());
        // the manifest object is readable and lists one segment.
        let man = Manifest::decode(&os.get(root).unwrap()).unwrap();
        assert_eq!(man.fact_segments.len(), 1);
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p codedb-store commit::`
Expected: FAIL — `atomic_write`/`begin_commit`/`put_segment_bytes`/`publish` not found.

- [ ] **Step 3: Write minimal implementation**

Add to `commit.rs`:
```rust
/// Begin a commit for the given source + schema version.
#[must_use]
pub fn begin_commit(source: SourceMeta, fact_schema_version: u16) -> Commit {
    Commit { source, segments: Vec::new(), indexes: Vec::new(), fact_schema_version }
}

/// Store pre-encoded segment bytes and record the reference.
pub fn put_segment_bytes(c: &mut Commit, os: &ObjectStore, seg_bytes: &[u8], record_count: u32)
    -> Result<Hash, StoreError>
{
    let h = os.put(seg_bytes)?;
    c.segments.push(SegmentRef { hash: h.to_string(), record_count });
    Ok(h)
}

/// Store an index object and record the reference.
pub fn put_index_bytes(c: &mut Commit, os: &ObjectStore, name: &str, bytes: &[u8])
    -> Result<Hash, StoreError>
{
    let h = os.put(bytes)?;
    c.indexes.push(IndexRef { name: name.to_string(), hash: h.to_string() });
    Ok(h)
}

/// Publish the commit: build + store the manifest, then atomically flip `current`.
pub fn publish(c: Commit, os: &ObjectStore, store_root: &Path) -> Result<Hash, StoreError> {
    let parent = read_current(store_root).ok().map(|h| h.to_string());
    let mut manifest = Manifest {
        format_version: 1,
        fact_schema_version: c.fact_schema_version,
        source: c.source,
        fact_segments: c.segments,
        indexes: c.indexes,
        parent_manifest: parent,
    };
    manifest.fact_segments.sort_by(|a, b| a.hash.cmp(&b.hash));
    manifest.indexes.sort_by(|a, b| a.name.cmp(&b.name));
    let bytes = manifest.encode()?;
    let root = os.put(&bytes)?; // segments + manifest are all durably written by here

    // Flip the root pointer atomically.
    let tmp = store_root.join("current.tmp");
    atomic_write(&tmp, root.to_string().as_bytes())?;
    let current = store_root.join("current");
    std::fs::rename(&tmp, &current).map_err(|e| StoreError::Io { path: current, source: e })?;
    fsync_dir(store_root)?;
    Ok(root)
}

/// Read the current root pointer.
pub fn read_current(store_root: &Path) -> Result<Hash, StoreError> {
    let p = store_root.join("current");
    let s = std::fs::read_to_string(&p)
        .map_err(|e| if e.kind() == std::io::ErrorKind::NotFound {
            StoreError::NotFound("current".into())
        } else {
            StoreError::Io { path: p.clone(), source: e }
        })?;
    Hash::from_hex(s.trim())
}

fn fsync_dir(dir: &Path) -> Result<(), StoreError> {
    let f = std::fs::File::open(dir).map_err(|e| StoreError::Io { path: dir.to_path_buf(), source: e })?;
    f.sync_all().map_err(|e| StoreError::Io { path: dir.to_path_buf(), source: e })
}
```

Implement `atomic_write` (replace the `unimplemented!()`):
```rust
pub fn atomic_write(dest: &Path, bytes: &[u8]) -> Result<(), StoreError> {
    let parent = dest.parent().ok_or_else(|| StoreError::Decode("dest has no parent".into()))?;
    std::fs::create_dir_all(parent).map_err(|e| StoreError::Io { path: parent.to_path_buf(), source: e })?;
    // Unique temp name in the SAME directory (rename is atomic only within a filesystem).
    let mut tmp = PathBuf::from(parent);
    let stamp = dest.file_name().and_then(|s| s.to_str()).unwrap_or("obj");
    tmp.push(format!(".{stamp}.tmp.{}", std::process::id()));
    {
        let mut f = std::fs::File::create(&tmp).map_err(|e| StoreError::Io { path: tmp.clone(), source: e })?;
        use std::io::Write;
        f.write_all(bytes).map_err(|e| StoreError::Io { path: tmp.clone(), source: e })?;
        f.sync_all().map_err(|e| StoreError::Io { path: tmp.clone(), source: e })?;
    }
    std::fs::rename(&tmp, dest).map_err(|e| StoreError::Io { path: dest.to_path_buf(), source: e })?;
    fsync_dir(parent)?;
    Ok(())
}
```

Now switch `object.rs`'s `put` TEMP write to the crash-safe helper:
```rust
        // replaces the TEMP std::fs::write from Task 2:
        crate::commit::atomic_write(&dest, bytes)?;
```
Add `pub mod commit;` and `pub use commit::{begin_commit, publish, put_segment_bytes, put_index_bytes, read_current, Commit};` to `lib.rs`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p codedb-store commit::`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/codedb-store/src/commit.rs crates/codedb-store/src/object.rs crates/codedb-store/src/lib.rs
git commit -m "feat(store): crash-safe atomic_write + commit/publish protocol"
```

---

## Task 7: Snapshot read view

**Files:**
- Create: `crates/codedb-store/src/snapshot.rs`
- Modify: `crates/codedb-store/src/lib.rs`
- Test: inline (open store, publish, reopen via snapshot, scan facts)

- [ ] **Step 1: Write the failing test**

`crates/codedb-store/src/snapshot.rs`:
```rust
//! A frozen read view bound to one manifest.
use crate::{FactKind, Manifest, ObjectStore, RawFact, StoreError};

/// An immutable view of one snapshot (manifest + its segments).
pub struct Snapshot<'a> {
    os: &'a ObjectStore,
    manifest: Manifest,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{begin_commit, publish, put_segment_bytes, read_current, SourceMeta};

    #[test]
    fn scan_returns_published_facts() {
        let dir = tempfile::tempdir().unwrap();
        let root_dir = dir.path();
        let os = ObjectStore::open(root_dir).unwrap();
        let facts = vec![
            RawFact { kind: FactKind::File, payload: b"f".to_vec() },
            RawFact { kind: FactKind::Symbol, payload: b"s".to_vec() },
        ];
        let seg = crate::segment::encode_segment(1, &facts);
        let src = SourceMeta { repo_path: "/x".into(), git_commit: "a".repeat(40), git_dirty: false, extractor_version: "0".into(), resolver_version: "0".into() };
        let mut c = begin_commit(src, 1);
        put_segment_bytes(&mut c, &os, &seg, facts.len() as u32).unwrap();
        let root = publish(c, &os, root_dir).unwrap();

        let man = Manifest::decode(&os.get(root).unwrap()).unwrap();
        let snap = Snapshot::new(&os, man);
        let scanned: Vec<RawFact> = snap.scan().unwrap();
        assert_eq!(scanned, facts);
        // round-trips with the live root pointer
        assert_eq!(read_current(root_dir).unwrap(), root);
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p codedb-store snapshot::`
Expected: FAIL — `Snapshot::new`/`scan` not found.

- [ ] **Step 3: Write minimal implementation**

Add to `snapshot.rs`:
```rust
impl<'a> Snapshot<'a> {
    /// Bind a snapshot view to an object store + manifest.
    #[must_use]
    pub fn new(os: &'a ObjectStore, manifest: Manifest) -> Self {
        Self { os, manifest }
    }
    /// The manifest backing this snapshot.
    #[must_use]
    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }
    /// Total record count across all segments (for `status`).
    #[must_use]
    pub fn record_count(&self) -> u64 {
        self.manifest.fact_segments.iter().map(|s| u64::from(s.record_count)).sum()
    }
    /// Scan every fact in segment order.
    pub fn scan(&self) -> Result<Vec<RawFact>, StoreError> {
        let mut out = Vec::new();
        for seg in &self.manifest.fact_segments {
            let h = crate::Hash::from_hex(&seg.hash)?;
            let bytes = self.os.get(h)?;
            out.extend(crate::segment::decode_segment(&bytes)?);
        }
        Ok(out)
    }
    /// Scan facts of one kind only.
    pub fn scan_kind(&self, kind: FactKind) -> Result<Vec<RawFact>, StoreError> {
        Ok(self.scan()?.into_iter().filter(|f| f.kind == kind).collect())
    }
}
```
Add `pub mod snapshot;` and `pub use snapshot::Snapshot;` to `lib.rs`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p codedb-store snapshot::`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/codedb-store/src/snapshot.rs crates/codedb-store/src/lib.rs
git commit -m "feat(store): immutable Snapshot read view (scan / scan_kind)"
```

---

## Task 8: Mark-from-roots GC

**Files:**
- Create: `crates/codedb-store/src/gc.rs`
- Modify: `crates/codedb-store/src/lib.rs`
- Test: inline (orphan reclaimed, kept-root objects survive)

> GC keeps **exactly the manifests listed in `keep_roots`** plus every object reachable from each (the manifest object itself + its segment + index objects). Parent-chain manifests are NOT auto-kept (callers pass the roots they want to retain).

- [ ] **Step 1: Write the failing test**

`crates/codedb-store/src/gc.rs`:
```rust
//! Mark-from-roots garbage collection.
use crate::{Hash, Manifest, ObjectStore, StoreError};
use std::collections::HashSet;
use std::path::Path;

/// Result of a GC sweep.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct GcStats {
    /// Objects deleted.
    pub swept: u64,
    /// Objects retained.
    pub kept: u64,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{begin_commit, publish, put_segment_bytes, FactKind, RawFact, SourceMeta};

    fn ingest(os: &ObjectStore, root_dir: &Path, payload: &[u8]) -> Hash {
        let seg = crate::segment::encode_segment(1, &[RawFact { kind: FactKind::File, payload: payload.to_vec() }]);
        let src = SourceMeta { repo_path: "/x".into(), git_commit: "a".repeat(40), git_dirty: false, extractor_version: "0".into(), resolver_version: "0".into() };
        let mut c = begin_commit(src, 1);
        put_segment_bytes(&mut c, os, &seg, 1).unwrap();
        publish(c, os, root_dir).unwrap()
    }

    #[test]
    fn gc_keeps_reachable_sweeps_orphans() {
        let dir = tempfile::tempdir().unwrap();
        let root_dir = dir.path();
        let os = ObjectStore::open(root_dir).unwrap();
        let _r1 = ingest(&os, root_dir, b"old");
        let r2 = ingest(&os, root_dir, b"new");
        // also write a pure orphan object
        let orphan = os.put(b"orphan-blob").unwrap();

        let stats = gc(&os, root_dir, &[r2]).unwrap();
        assert!(stats.swept >= 1);
        // r2's manifest + its segment survive; orphan gone.
        assert!(os.contains(r2));
        assert!(!os.contains(orphan));
        let man = Manifest::decode(&os.get(r2).unwrap()).unwrap();
        let seg_hash = Hash::from_hex(&man.fact_segments[0].hash).unwrap();
        assert!(os.contains(seg_hash));
    }
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p codedb-store gc::`
Expected: FAIL — `gc` not found.

- [ ] **Step 3: Write minimal implementation**

Add to `gc.rs`:
```rust
/// Sweep all objects not reachable from `keep_roots`.
pub fn gc(os: &ObjectStore, store_root: &Path, keep_roots: &[Hash]) -> Result<GcStats, StoreError> {
    // 1. Compute the reachable set.
    let mut keep: HashSet<Hash> = HashSet::new();
    for root in keep_roots {
        keep.insert(*root);
        let man = Manifest::decode(&os.get(*root)?)?;
        for s in &man.fact_segments {
            keep.insert(Hash::from_hex(&s.hash)?);
        }
        for i in &man.indexes {
            keep.insert(Hash::from_hex(&i.hash)?);
        }
    }
    // 2. Sweep objects/ not in `keep`.
    let mut stats = GcStats::default();
    let objects = store_root.join("objects");
    if objects.exists() {
        for shard in read_dir(&objects)? {
            for entry in read_dir(&shard)? {
                let name = entry.file_name().and_then(|s| s.to_str()).unwrap_or_default().to_string();
                match Hash::from_hex(&name) {
                    Ok(h) if keep.contains(&h) => stats.kept += 1,
                    Ok(_) => {
                        std::fs::remove_file(&entry).map_err(|e| StoreError::Io { path: entry.clone(), source: e })?;
                        stats.swept += 1;
                    }
                    Err(_) => {} // ignore non-object files
                }
            }
        }
    }
    Ok(stats)
}

fn read_dir(p: &Path) -> Result<Vec<std::path::PathBuf>, StoreError> {
    let mut out = Vec::new();
    let rd = std::fs::read_dir(p).map_err(|e| StoreError::Io { path: p.to_path_buf(), source: e })?;
    for e in rd {
        let e = e.map_err(|e| StoreError::Io { path: p.to_path_buf(), source: e })?;
        out.push(e.path());
    }
    out.sort();
    Ok(out)
}
```
Add `pub mod gc;` and `pub use gc::{gc, GcStats};` to `lib.rs`.

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p codedb-store gc::`
Expected: PASS.

- [ ] **Step 5: Commit**

```bash
git add crates/codedb-store/src/gc.rs crates/codedb-store/src/lib.rs
git commit -m "feat(store): mark-from-roots GC"
```

---

## Task 9: Crash-safety differential test

**Files:**
- Create: `crates/codedb-store/tests/crash_safety.rs`

> This is the load-bearing correctness test for Phase 01. Because we cannot kill the process mid-`publish` in a unit test, we model the protocol's crash points by reproducing the exact filesystem state at each step and asserting recovery resolves to one complete snapshot.

- [ ] **Step 1: Write the test (it will compile-fail until helpers exist)**

`crates/codedb-store/tests/crash_safety.rs`:
```rust
//! Differential crash-safety: at any interrupted publish, `current` resolves to
//! exactly one COMPLETE manifest (old before the flip, new after), and every
//! segment it names verifies.
use codedb_store::{begin_commit, publish, put_segment_bytes, read_current, segment, FactKind, Manifest, ObjectStore, RawFact, SourceMeta};

fn src() -> SourceMeta {
    SourceMeta { repo_path: "/x".into(), git_commit: "a".repeat(40), git_dirty: false, extractor_version: "0".into(), resolver_version: "0".into() }
}

fn assert_complete_snapshot(os: &ObjectStore, root_dir: &std::path::Path) {
    let root = read_current(root_dir).expect("current resolves");
    let man = Manifest::decode(&os.get(root).expect("manifest object present")).expect("manifest decodes");
    for s in &man.fact_segments {
        let h = codedb_store::Hash::from_hex(&s.hash).expect("seg hash");
        os.verify(h).expect("segment verifies");
    }
}

#[test]
fn crash_before_flip_keeps_old_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let root_dir = dir.path();
    let os = ObjectStore::open(root_dir).unwrap();

    // First snapshot (the "old" complete state).
    let seg_old = segment::encode_segment(1, &[RawFact { kind: FactKind::File, payload: b"old".to_vec() }]);
    let mut c = begin_commit(src(), 1);
    put_segment_bytes(&mut c, &os, &seg_old, 1).unwrap();
    let old_root = publish(c, &os, root_dir).unwrap();

    // Simulate a second commit that wrote all new objects (segment + manifest)
    // but CRASHED before the `current` flip: store the new segment + manifest
    // object, but do NOT call publish's rename.
    let seg_new = segment::encode_segment(1, &[RawFact { kind: FactKind::File, payload: b"new".to_vec() }]);
    let _new_seg_hash = os.put(&seg_new).unwrap();
    // recovery: current still points at old_root and it is complete.
    assert_eq!(read_current(root_dir).unwrap(), old_root);
    assert_complete_snapshot(&os, root_dir);
}

#[test]
fn crash_after_flip_keeps_new_snapshot() {
    let dir = tempfile::tempdir().unwrap();
    let root_dir = dir.path();
    let os = ObjectStore::open(root_dir).unwrap();

    let seg = segment::encode_segment(1, &[RawFact { kind: FactKind::Symbol, payload: b"s".to_vec() }]);
    let mut c = begin_commit(src(), 1);
    put_segment_bytes(&mut c, &os, &seg, 1).unwrap();
    let new_root = publish(c, &os, root_dir).unwrap(); // includes the flip

    // After the flip (even if we "crash" immediately after), the new snapshot is complete.
    assert_eq!(read_current(root_dir).unwrap(), new_root);
    assert_complete_snapshot(&os, root_dir);
}

#[test]
fn torn_current_tmp_does_not_corrupt_live_root() {
    let dir = tempfile::tempdir().unwrap();
    let root_dir = dir.path();
    let os = ObjectStore::open(root_dir).unwrap();
    let seg = segment::encode_segment(1, &[RawFact { kind: FactKind::File, payload: b"x".to_vec() }]);
    let mut c = begin_commit(src(), 1);
    put_segment_bytes(&mut c, &os, &seg, 1).unwrap();
    let root = publish(c, &os, root_dir).unwrap();

    // Write a torn (partial/garbage) current.tmp — it must NOT affect `current`.
    std::fs::write(root_dir.join("current.tmp"), b"deadbe").unwrap();
    assert_eq!(read_current(root_dir).unwrap(), root); // live root intact
    assert_complete_snapshot(&os, root_dir);
}
```

- [ ] **Step 2: Run the test**

Run: `cargo test -p codedb-store --test crash_safety`
Expected: PASS (3 tests). If `read_current` rejects a malformed `current` (e.g. someone truncated the real `current`, not the tmp), confirm it returns `Err` rather than panicking; adjust `read_current` if a test surfaces a panic.

- [ ] **Step 3: Commit**

```bash
git add crates/codedb-store/tests/crash_safety.rs
git commit -m "test(store): crash-safety differential (old/new snapshot, torn current.tmp)"
```

---

## Task 10: CLI — `codedb init | status | gc`

**Files:**
- Modify: `crates/codedb/src/main.rs`
- Test: `crates/codedb/tests/cli.rs`

- [ ] **Step 1: Write the failing integration test**

`crates/codedb/tests/cli.rs`:
```rust
//! End-to-end CLI smoke test driving the real binary.
use std::process::Command;

fn codedb() -> Command {
    Command::new(env!("CARGO_BIN_EXE_codedb"))
}

#[test]
fn init_then_status_reports_empty_store() {
    let dir = tempfile::tempdir().unwrap();
    let store = dir.path().join("store");

    let out = codedb().args(["init", store.to_str().unwrap()]).output().unwrap();
    assert!(out.status.success(), "init failed: {}", String::from_utf8_lossy(&out.stderr));
    assert!(store.join("objects").is_dir());

    let out = codedb().args(["status", store.to_str().unwrap()]).output().unwrap();
    assert!(out.status.success());
    let s = String::from_utf8_lossy(&out.stdout);
    assert!(s.contains("no snapshot") || s.contains("records"), "status output: {s}");
}
```

- [ ] **Step 2: Run test to verify it fails**

Run: `cargo test -p codedb --test cli`
Expected: FAIL — binary only prints version; `init`/`status` not implemented.

- [ ] **Step 3: Write minimal implementation**

Replace `crates/codedb/src/main.rs`:
```rust
//! CodeDB command-line interface.
#![cfg_attr(not(test), deny(clippy::unwrap_used))]
use anyhow::Context;
use clap::{Parser, Subcommand};
use codedb_store::{gc, read_current, Manifest, ObjectStore, Snapshot};
use std::path::PathBuf;

#[derive(Parser)]
#[command(name = "codedb", version)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Initialize an empty store directory.
    Init { store: PathBuf },
    /// Print the current root, commit, and segment/record counts.
    Status { store: PathBuf },
    /// Sweep objects not reachable from the current root.
    Gc { store: PathBuf },
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().cmd {
        Cmd::Init { store } => {
            ObjectStore::open(&store).with_context(|| format!("init {}", store.display()))?;
            println!("initialized codedb store at {}", store.display());
        }
        Cmd::Status { store } => {
            let os = ObjectStore::open(&store)?;
            match read_current(&store) {
                Err(_) => println!("no snapshot yet (empty store at {})", store.display()),
                Ok(root) => {
                    let man = Manifest::decode(&os.get(root)?)?;
                    let snap = Snapshot::new(&os, man.clone());
                    println!("root:    {root}");
                    println!("commit:  {} (dirty={})", man.source.git_commit, man.source.git_dirty);
                    println!("segments:{} records:{}", man.fact_segments.len(), snap.record_count());
                }
            }
        }
        Cmd::Gc { store } => {
            let os = ObjectStore::open(&store)?;
            let roots = read_current(&store).map(|r| vec![r]).unwrap_or_default();
            let stats = gc(&os, &store, &roots)?;
            println!("gc: kept {} swept {}", stats.kept, stats.swept);
        }
    }
    Ok(())
}
```
Add a `tempfile` dev-dependency to `crates/codedb/Cargo.toml`:
```toml
[dev-dependencies]
tempfile.workspace = true
```

- [ ] **Step 4: Run test to verify it passes**

Run: `cargo test -p codedb --test cli`
Expected: PASS.

- [ ] **Step 5: Run the full check and commit**

Run: `just check` (or `cargo fmt --all -- --check && cargo clippy --all-targets -- -D warnings && cargo test --all`)
Expected: all green.

```bash
git add crates/codedb/src/main.rs crates/codedb/Cargo.toml crates/codedb/tests/cli.rs
git commit -m "feat(cli): codedb init | status | gc"
```

---

## Phase 01 Definition of Done

- [ ] `codedb init` creates the layout; `codedb status` prints root + commit + counts (or "no snapshot yet").
- [ ] A commit publishes a manifest atomically and `current` flips in one rename.
- [ ] Crash-safety differential tests pass: recovery resolves to exactly one complete snapshot; a torn `current.tmp` never corrupts the live root; every named segment verifies.
- [ ] Determinism: same fact set → same segment hash → same manifest hash (property tests green).
- [ ] `gc(keep_roots)` reclaims orphans and preserves everything reachable from kept roots.
- [ ] No daemon, no lock file, no network code (scope discipline).
- [ ] `just check` passes: fmt clean, clippy `-D warnings` clean (no `unwrap`/`expect` outside tests), all tests green.

## Carried-forward notes for later phases

- **macOS fsync caveat:** `File::sync_all` maps to `fsync`, which on APFS is weaker than `F_FULLFSYNC`. v1 accepts this (correctness-of-protocol over hardware durability); record as a known limitation; revisit if a benchmark machine needs the stronger barrier.
- **Codec:** `postcard` chosen for deterministic, compact encoding. If cross-schema debuggability becomes painful, the manifest/segment `format_version`/`fact_schema_version` fields allow migrating to canonical CBOR without breaking addressing.
- **`FactId = (segment_hash, ordinal)`** (foundations) is satisfied: a fact's address is its segment hash + its 0-based record index from `scan`. Typed `FactId` lands in Phase 02 when real facts are introduced.
- **Open input (Phases 06–07):** the concrete Rust test repo + commit window for git-replay is still unpinned. Decide before Phase 06; the obvious candidate is the lini repo itself (Rust, rich internal call graph, real test suite, clean history).
```
