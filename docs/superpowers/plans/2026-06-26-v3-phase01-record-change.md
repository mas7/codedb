# CodeDB v3 — Phase 01: record_change (the disciplined write path) — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Checkbox steps, TDD. New crate `codedb-memory` (+ a 3-line additive change to `codedb-store`). Git: `git -C /path/to/codedb` + ABSOLUTE paths in `git add`; inline `-m`. AGENTS.md per new crate if the hook requires. Lints: `#![forbid(unsafe_code)]`, `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`, doc pub items (`missing_docs` warns workspace-wide), clippy `-D warnings`, fmt. NO wall-clock in any identity/determinism path — `at` is read from git (`%ct`), never `SystemTime::now()`.

**Goal:** Deliver the single disciplined write path through which all provenance enters CodeDB. The **engine computes the mechanical fields** (files, hunks, symbols touched) from the **diff ⋈ the v1 graph**; the **agent supplies only the REASON** (intent + constraints), grounded by verification (which tests passed). The diff is the ground truth — a reason can never alter what the engine derived, and a "reason" that merely restates the diff is rejected. Produces the immutable, content-addressed `ChangeFact`, the two ingestion paths (**rich** = agent narration, **observed** = git replay with `reason = None`), and wires the write through v2's fail-closed barrier.

**Architecture:** New crate `codedb-memory` depending on v1 (`codedb-store`, `codedb-extract`, `codedb-query`, `codedb-resolve`) + v2 (`codedb-view`, `codedb-freshness`, `codedb-barrier`, `codedb-context`). Change-facts are real `FactKind::Change = 7` facts, postcard-encoded, stored as `ObjectStore::put` blobs, indexed by an append-only newline-delimited `<store>/changes` log (one `<change_id> <blob_hash>` line per commit, in seq order). `change_id = blake3(canonical(mechanical core + parents))` — excludes `reason`/`seq`/`at`, so re-ingesting the same commit is idempotent regardless of narration.

**Spec (authoritative — READ it):** `~/Herd/lini/docs/superpowers/specs/2026-06-24-codedb-standalone/v3-why-memory/phase-01-record-change.md` + `v3-overview.md` + `../00-foundations.md`.

**Scope guard (DEFERRED):** `SupersededBy`/`ChangedBy`/`CoChange` edges → phase-02; any query over change-facts → phase-03; reason injection into context → phase-04; semantic reason scoring → v4. Multi-language → v6+ (reuse v1 Rust extractor).

## File structure
```
~/Herd/codedb/crates/codedb-store/src/fact.rs           # + Change = 7 (enum + from_u8 + test array)
~/Herd/codedb/crates/codedb-memory/{Cargo.toml, AGENTS.md, LIMITATIONS.md,
    src/{lib.rs, change_fact.rs, diff.rs, mechanical.rs, reason_guard.rs, store_log.rs, record.rs},
    tests/{differential.rs}}
~/Herd/codedb/crates/codedb/src/main.rs                 # + `record-change` / `ingest-commits` subcommands
~/Herd/codedb/Cargo.toml                                # + member
```

---

## Task 0: Add `FactKind::Change = 7` to codedb-store — TDD

**Files:** Modify `crates/codedb-store/src/fact.rs`.

- [ ] **Step 1 — failing test.** In `fact.rs` tests, extend the exhaustive-variant test array to include `FactKind::Change`, and add:
```rust
#[test]
fn change_kind_roundtrips_through_u8() {
    assert_eq!(FactKind::from_u8(7), Some(FactKind::Change));
    assert_eq!(FactKind::Change as u8, 7);
}
```
Run `cargo test -p codedb-store change_kind` → FAIL (no `Change` variant).
- [ ] **Step 2 — implement.** Add `Change = 7,` as the last variant of `FactKind` (after `RefOccurrence = 6`). Add `7 => Some(Self::Change),` to the `from_u8` match (before the catch-all `_ => None`). Add `FactKind::Change` to the test's exhaustive variant array.
- [ ] **Step 3 — green + whole-store check.** `cargo test -p codedb-store` green; `cargo clippy -p codedb-store --all-targets -- -D warnings` clean. Confirm NO existing match elsewhere broke (the agent map confirms `scan_kind` callers filter by individual kinds and are non-exhaustive). Commit `feat(store): add FactKind::Change = 7 (additive; for v3 change-facts)`.

---

## Task 1: Scaffold `codedb-memory` + the change-fact types (`change_fact.rs`) — TDD

**Files:** Create `crates/codedb-memory/{Cargo.toml, AGENTS.md, src/lib.rs, src/change_fact.rs}`; modify root `Cargo.toml` (add member).

- [ ] **Step 1 — scaffold.** Add `"crates/codedb-memory"` to workspace members. `Cargo.toml` deps: `codedb-store`, `codedb-extract`, `codedb-query`, `codedb-resolve`, `codedb-view`, `codedb-freshness`, `codedb-barrier`, `codedb-context` (all `{ path = "..." }`), `serde = { workspace = true }`, `postcard = { workspace = true }`, `serde_json = { workspace = true }`; dev-deps `tempfile`, `proptest` (workspace). `[lints] workspace = true`. AGENTS.md (charter: purpose = the disciplined provenance write path; public API; allowed deps; lint policy; TDD note) — author it FIRST if the create-first hook requires.
- [ ] **Step 2 — `lib.rs`:** `#![forbid(unsafe_code)]`, `#![cfg_attr(not(test), deny(clippy::unwrap_used))]`, module decls (`change_fact`, `diff`, `mechanical`, `reason_guard`, `store_log`, `record`), `//!` crate doc.
- [ ] **Step 3 — types in `change_fact.rs`** (all `Serialize, Deserialize, Clone, Debug, PartialEq, Eq`; use `codedb_store::Hash`):
```rust
pub type ChangeId = Hash;

pub enum FileOp { Added, Modified, Deleted, Renamed { from: String } }
pub struct Hunk { pub old_start: u32, pub old_count: u32, pub new_start: u32, pub new_count: u32 }
pub struct FileChange { pub file: Hash /* FileId; Hash::of(path) when absent from graph */, pub path: String, pub op: FileOp, pub hunks: Vec<Hunk>, pub churn: u32 }
pub enum SymbolChangeKind { Added, Removed, BodyModified, SignatureModified, Moved }
pub struct SymbolChange { pub symbol: Hash, pub name_path: String, pub kind: SymbolChangeKind, pub confidence: codedb_resolve::Confidence }

pub enum FileOrSymbol { File(Hash), Symbol(Hash) }
pub enum Constraint {
    Invariant { statement: String, guard_test: Option<Hash> },
    CouplesWith { other: FileOrSymbol, why: String },
    Convention { statement: String },
}
pub enum SuiteStatus { AllGreen, PartialGreen { failed: Vec<Hash> }, NotRun }
pub struct Verification { pub tests_passed: Vec<Hash>, pub suite_status: SuiteStatus }
pub struct Reason { pub intent: String, pub constraints: Vec<Constraint>, pub verification: Verification }
pub enum Provenance { Rich { agent: String, session: String }, Observed }

pub struct ChangeFact {
    pub change_id: ChangeId,
    pub parents: Vec<ChangeId>,
    pub commit: Option<String>,    // git oid hex
    pub at: i64,                   // commit time (unix secs, from git %ct); 0 if unknown
    pub seq: u64,                  // assigned at append; NOT part of change_id
    pub files: Vec<FileChange>,
    pub symbols: Vec<SymbolChange>,
    pub diff_blob: Hash,           // os.put(full unified diff bytes)
    pub input_version: Hash,       // pre-change snapshot root
    pub reason: Option<Reason>,
    pub provenance: Provenance,
}
```
- [ ] **Step 4 — content address + raw frame.** Implement:
```rust
impl ChangeFact {
    /// change_id = blake3 over the canonical mechanical core (sorted), excluding reason/seq/at.
    pub fn compute_change_id(parents: &[ChangeId], commit: &Option<String>, input_version: &Hash,
                             files: &[FileChange], symbols: &[SymbolChange], diff_blob: &Hash) -> ChangeId { /* see below */ }
    pub fn to_raw(&self) -> Result<codedb_store::RawFact, codedb_store::StoreError>;   // FactKind::Change, postcard
    pub fn from_raw(raw: &codedb_store::RawFact) -> Result<Self, codedb_store::StoreError>;
}
```
`compute_change_id`: build a `#[derive(Serialize)] struct Core{ parents: Vec<ChangeId> (sorted), commit, input_version, files: Vec<FileChange> (sorted by path), symbols: Vec<SymbolChange> (sorted by symbol Hash) }`, then `Hash::of(&postcard::to_stdvec(&core)?)`. Sorting makes the id stable under input-vec reordering.
- [ ] **Step 5 — tests:** (a) `to_raw`/`from_raw` round-trips a full `ChangeFact` (kind == Change); `from_raw` on a wrong-kind RawFact errors. (b) `compute_change_id` is stable under reordering `files`/`symbols`/`parents`. (c) `compute_change_id` is INDEPENDENT of `reason`, `seq`, `at` (two ChangeFacts differing only in those fields share a change_id). Commit `chore+feat(memory): scaffold codedb-memory + immutable content-addressed ChangeFact/Reason types`.

---

## Task 2: Unified-diff parser (`diff.rs`) — TDD

**Files:** Create `crates/codedb-memory/src/diff.rs`.

- [ ] **Step 1 — types + helpers.** Port the three private helpers from `codedb-bench/src/ground_truth.rs` (≈55 lines total): `build_line_starts(content: &[u8]) -> Vec<u32>`, `line_to_byte(line_starts: &[u32], line: u32) -> Option<u32>`, `parse_hunks(diff_text: &str) -> Vec<RawHunk>` where `RawHunk { old_start, old_count, new_start, new_count }` (parse `@@ -a,b +c,d @@`; `,b` absent ⇒ count 1; pure addition ⇒ old_count 0). Add doc comments crediting the source.
- [ ] **Step 2 — public diff model + parser:**
```rust
pub struct DiffFile { pub path: String, pub old_path: Option<String> /* Some on rename */, pub op: FileOp, pub hunks: Vec<Hunk> }
pub struct UnifiedDiff { pub files: Vec<DiffFile> }
pub fn parse_unified_diff(diff_text: &str) -> UnifiedDiff;
```
`parse_unified_diff`: split on `diff --git` records; per record read the `--- a/…` / `+++ b/…` headers (detect `/dev/null` ⇒ Added/Deleted; differing a/ and b/ paths ⇒ `Renamed`; else Modified), then `parse_hunks` the body into `Hunk{old_start,old_count,new_start,new_count}`. Only `.rs` files are retained (skip others). `churn` is computed in Task 3 from hunk counts.
- [ ] **Step 3 — tests:** fixture diffs (inline `const`): a single-hunk body edit → 1 `DiffFile{op:Modified}` with correct ranges; a new file (`--- /dev/null`) → `Added`; a deletion → `Deleted`; a rename (`rename from`/`rename to` or differing paths) → `Renamed{from}`; a multi-file diff → multiple `DiffFile`s; non-`.rs` files filtered out. Commit `feat(memory): unified-diff parser (file ops + hunks, .rs-only)`.

---

## Task 3: Engine-side mechanical extraction (`mechanical.rs`) — TDD

**Files:** Create `crates/codedb-memory/src/mechanical.rs`.

- [ ] **Step 1 — signature:**
```rust
pub struct Mechanical { pub files: Vec<FileChange>, pub symbols: Vec<SymbolChange>, pub diff_text: String }
/// Derive files/hunks/symbols from a diff joined with the PRE-change v1 graph.
/// `parent_ix` is the Indexes built at `input_version` (the parent snapshot).
/// `parent_bytes(path) -> Option<Vec<u8>>` yields the PARENT-side content of a file
/// (the caller fetches it via `git show <parent>:<path>`); needed to convert hunk
/// LINE ranges to BYTE offsets (`build_line_starts` + `line_to_byte`) before the
/// `ranges_by_file` overlap lookup. A file whose parent bytes are unavailable
/// (an Added file) contributes no parent-derived symbols.
pub fn compute_mechanical(
    diff: &UnifiedDiff,
    parent_ix: &Indexes,
    parent_bytes: &dyn Fn(&str) -> Option<Vec<u8>>,
    diff_text: &str,
) -> Mechanical;
```
- [ ] **Step 2 — algorithm.** For each `DiffFile`:
  - `file` id = `parent_ix.path_to_file.get(path).copied().unwrap_or_else(|| Hash::of(path.as_bytes()))` (added files aren't in the parent graph → synthetic id).
  - `churn = Σ (old_count + new_count)` over hunks.
  - `FileChange { file, path, op, hunks, churn }`.
  - Symbols: for each hunk, take the OLD-side byte span `[line_to_byte(old_start) , line_to_byte(old_start+old_count))` (use the parent file content via the caller-supplied ranges; for phase-01 derive the span from `parent_ix.ranges_by_file` overlap directly). Collect every `RangeEntry` in `parent_ix.ranges_by_file[file]` that **overlaps** the hunk's old byte span; map `entry.symbol` → `SymbolChange`. For added files (no parent ranges), symbols are derived from a fresh extraction of the new content (DEFERRED to keep phase-01 bounded: added-file symbols use `SymbolChangeKind::Added` with `confidence = Syntactic` and an empty/`Hash::of(name)` id — documented in LIMITATIONS).
  - `kind`: `SignatureModified` if the hunk's old span intersects the symbol's name/signature head (use `def_range` start region), else `BodyModified`; `Removed` if the symbol's whole span is deleted; `Moved` for rename ops. `confidence = Exact` when exactly one symbol overlaps the hunk at the innermost depth, else `Syntactic` (record all overlappers).
  - Dedup `SymbolChange` by `symbol` id (keep the strongest kind: Signature > Body).
- [ ] **Step 3 — tests:** on a hand-built `(UnifiedDiff, Indexes)` fixture (build the Indexes from a 2-file repo via the differential helper from Task 7, or a minimal inline `Indexes`): a body-only hunk → `BodyModified` on the right symbol; a hunk over the fn signature line → `SignatureModified`; a hunk spanning two adjacent fns → both symbols, `Syntactic`. **Property (the core guarantee):** `compute_mechanical` output is byte-identical for any `Reason` — i.e. it takes no reason input (enforced by signature; assert by constructing two reasons and confirming the same `Mechanical`). Commit `feat(memory): compute_mechanical (diff ⋈ graph → files/hunks/symbols; reason cannot influence it)`.

---

## Task 4: Reason-quality guard (`reason_guard.rs`) — TDD

**Files:** Create `crates/codedb-memory/src/reason_guard.rs`.

- [ ] **Step 1 — types + tokenizer:**
```rust
pub enum RejectReason { EmptyIntent, DiffRestatement, UngroundedInvariant }
pub const RESTATE_THRESHOLD: f64 = 0.8;
fn surface_tokens(s: &str) -> std::collections::HashSet<String>;   // lowercase ascii-alnum words, len>=3
fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f64;
pub fn guard_reason(reason: &Reason, mech: &Mechanical) -> Result<(), RejectReason>;
```
- [ ] **Step 2 — algorithm** (structural, NO LLM): `if reason.intent.trim().is_empty() => Err(EmptyIntent)`. `let overlap = jaccard(surface_tokens(&reason.intent), surface_tokens(&mech.diff_text)); if overlap > RESTATE_THRESHOLD && reason.constraints.is_empty() => Err(DiffRestatement)`. `if matches!(reason.verification.suite_status, SuiteStatus::NotRun) && reason.constraints.iter().any(|c| matches!(c, Constraint::Invariant{..})) => Err(UngroundedInvariant)`. Else `Ok(())`.
- [ ] **Step 3 — tests:** empty intent → `EmptyIntent`; an intent that is ~the diff's surface tokens with no constraints → `DiffRestatement`; the same high-overlap intent WITH a `CouplesWith` constraint → `Ok` (constraints rescue it); an `Invariant` with `suite_status = NotRun` → `UngroundedInvariant`; a genuine reason (distinct intent + `CouplesWith` + `AllGreen`) → `Ok`. Commit `feat(memory): structural reason-quality guard (rejects diff-restatement + ungrounded invariants)`.

---

## Task 5: Append-only change-log persistence (`store_log.rs`) — TDD

**Files:** Create `crates/codedb-memory/src/store_log.rs`.

- [ ] **Step 1 — API:**
```rust
pub struct LogEntry { pub seq: u64, pub change_id: ChangeId, pub blob: Hash }
/// Idempotent append. Computes presence by change_id against <store>/changes.
/// Returns the change_id (existing or newly appended).
pub fn append_change(os: &ObjectStore, store_root: &Path, fact: &ChangeFact) -> Result<ChangeId, MemoryError>;
pub fn read_change_log(store_root: &Path) -> Result<Vec<LogEntry>, MemoryError>;
pub fn load_change(os: &ObjectStore, store_root: &Path, id: ChangeId) -> Result<Option<ChangeFact>, MemoryError>;
pub fn next_seq(store_root: &Path) -> Result<u64, MemoryError>;   // = current log length
```
`MemoryError` (thiserror): `Io(std::io::Error)`, `Store(codedb_store::StoreError)`, `Decode(String)`.
- [ ] **Step 2 — implement.** Log file `<store_root>/changes`, lines `<seq> <change_id_hex> <blob_hex>`. `append_change`: read existing log; if `fact.change_id` already present → return it (no-op, no new blob). Else: `let seq = log.len() as u64;` re-stamp a copy of the fact with this `seq` (the caller passes `seq` unset/0; OR `append_change` sets it before encoding); `blob = os.put(&fact_with_seq.to_raw()?.payload)?`; append line; atomic write (`changes.tmp` + rename, mirroring the `current` pointer pattern in `commit.rs`). `read_change_log`/`load_change` parse the log and `os.get` + `ChangeFact::from_raw`. NOTE: the stored blob is the postcard payload (no kind byte needed since we know it's a ChangeFact); store `to_raw()?.payload`.
- [ ] **Step 3 — tests (tempdir + a real ObjectStore):** append one fact → `read_change_log` returns 1 entry, `load_change` round-trips it; appending the SAME fact again → no-op (log length unchanged, same id); two distinct facts → seq 0,1 in order; `load_change` of an unknown id → `Ok(None)`. Commit `feat(memory): append-only change-log persistence (idempotent on change_id, atomic)`.

---

## Task 6: The barrier gate + the two ingestion paths (`record.rs`) — TDD

**Files:** Create `crates/codedb-memory/src/record.rs`.

- [ ] **Step 1 — barrier gate.** Reuse the proven v2 barrier. Build a minimal `ContextPacket` over the change's touched symbols (mirror `codedb-freshsim::sim::make_sim_packet`: a `view_header` via `codedb_view::header::header_for(&input_view, &input_paths)`, one `PackedItem` per touched symbol, `EdgeStep` why with `EdgeKind::Defines`/`Confidence::Exact`), then call:
```rust
fn barrier_gate(
    mech: &Mechanical,
    input_view: &EffectiveView,     // the view at input_version
    current_view: &EffectiveView,   // the view at write time (== input_view in the controlled observed path)
    lineage: &mut Lineage,
) -> Result<(), WriteBlock>;
```
implemented as: build packet under `input_view`; `match check_freshness_before_write(&packet, &intent, current_view, lineage, ext, res) { Allow{..} => Ok(()), Block(b) => Err(b) }`. `ext`/`res` = a fixed tool `VersionCoord::Tool{semver,commit}` (as in freshsim). In the controlled ingestion state `current_view == input_view` ⇒ all `Current` ⇒ `Allow`.
- [ ] **Step 2 — ingestion paths:**
```rust
pub struct RecordOutcome { pub change_id: ChangeId, pub downgraded: bool /* reason rejected → observed */ }
pub fn record_change_rich(os, store_root, diff_text: &str, parent_ix: &Indexes,
    input_view: &EffectiveView, current_view: &EffectiveView, lineage: &mut Lineage,
    parents: Vec<ChangeId>, commit: Option<String>, at: i64,
    reason: Reason, agent: String, session: String) -> Result<RecordOutcome, MemoryError>;
pub fn ingest_observed_change(os, store_root, repo: &Path, sha: &str,
    parent_ix: &Indexes, input_view: &EffectiveView, current_view: &EffectiveView,
    lineage: &mut Lineage, parents: Vec<ChangeId>) -> Result<ChangeId, MemoryError>;
```
  - Both paths take a `parent_bytes: &dyn Fn(&str) -> Option<Vec<u8>>` (observed: `git show <sha>^:<path>`; rich: read the parent/durable content the diff was computed against) and forward it to `compute_mechanical`.
  - `record_change_rich`: `barrier_gate(...)?` (fail-closed → `Err(WriteBlocked)`); `let diff = parse_unified_diff(diff_text); let mech = compute_mechanical(&diff, parent_ix, parent_bytes, diff_text);` `let diff_blob = os.put(diff_text.as_bytes())?;` build provisional `ChangeFact` (provenance `Rich{agent,session}`); `match guard_reason(&reason, &mech) { Ok(()) => fact.reason = Some(reason), Err(_) => { fact.reason = None; downgraded = true } }` (rejection NEVER blocks the change — it downgrades to the observed shape); `let change_id = append_change(os, store_root, &fact)?;` return `{change_id, downgraded}`.
  - `ingest_observed_change`: read the commit's diff via git (`git diff --unified=0 <sha>^ <sha>`), `at` via `git show -s --format=%ct <sha>`, `commit = Some(sha)`; same mechanical pipeline; `reason = None`, provenance `Observed`; `barrier_gate(...)?`; `append_change`.
  - Add `MemoryError::WriteBlocked(Box<WriteBlock>)`.
- [ ] **Step 3 — tests** (build a 2-file repo + indexes + a durable `EffectiveView` via the Task 7 helper):
  - Rich happy path: a real diff + a genuine reason → fact stored with `reason = Some`, `downgraded == false`; `load_change` confirms the reason.
  - Observed path: `ingest_observed_change` over a commit → `reason == None`, `provenance == Observed`.
  - Guard downgrade: a diff-restatement reason → `downgraded == true`, stored `reason == None`, **change still landed** (never blocked).
  - **Barrier fail-closed:** construct `current_view` that supersedes a touched input file (build the `Lineage` so the input's content hash is dominated) → `record_change_rich` returns `Err(WriteBlocked)`, and NO change-fact is appended.
  - Idempotence: ingesting the same commit twice → same `change_id`, log length unchanged.
  Commit `feat(memory): record_change_rich + ingest_observed_change through the v2 barrier (fail-closed; guard downgrades, never blocks)`.

---

## Task 7: CLI + the differential test + whole-crate check — TDD

**Files:** Modify `crates/codedb/src/main.rs`; create `crates/codedb-memory/tests/differential.rs`; create `crates/codedb-memory/LIMITATIONS.md`.

- [ ] **Step 1 — differential test helper + test.** In `tests/differential.rs`, a helper `build_repo_with_history(commits: &[&[(path, content)]]) -> (TempDir, repo_path)` that creates a git repo and commits each snapshot. Then: build the parent `Indexes` + durable `EffectiveView` at each parent, run `ingest_observed_change` for every commit, and assert: (a) exactly **one** change-fact per commit (`read_change_log().len() == commits.len()-1`); (b) each change-fact's touched-symbol set equals the symbols a from-scratch v1 extraction reports as changed between that commit and its parent (compare `name_path` sets); (c) re-running the whole ingest is idempotent (log length unchanged).
- [ ] **Step 2 — CLI.** Add to `Cmd`:
```rust
RecordChange { store: PathBuf, #[arg(long)] diff: PathBuf, #[arg(long)] intent: String,
    #[arg(long="constraint")] constraints: Vec<String>, #[arg(long)] agent: String, #[arg(long)] session: String },
IngestCommits { store: PathBuf, #[arg(long)] repo: PathBuf, #[arg(long)] rev_range: String },
```
`RecordChange`: read the diff file, build a `Reason` (intent + `Convention` constraints from `--constraint`, `Verification{tests_passed:[], suite_status: NotRun}` for the CLI MVP), build `parent_ix`/views from the store's current snapshot, call `record_change_rich`, print the `change_id` + whether it downgraded. `IngestCommits`: resolve `git rev-list <rev_range>` in `repo`, call `ingest_observed_change` per commit (parent = `<sha>^`), print a one-line-per-commit summary + total. Reuse `codedb_bench::snapshot::build_parent_snapshot` for the per-commit parent Indexes where convenient.
- [ ] **Step 3 — `LIMITATIONS.md` + whole-workspace gate.** Document: added-file symbols are `Syntactic`/synthetic-id in phase-01 (full new-content extraction deferred); rich-after-observed on the same commit is a no-op (reason update is a phase-02/03 corrective fact); the barrier gate builds a minimal Defines-only packet (sufficient for input-freshness; richer packet provenance is the v3 `record_change` ↔ barrier contract maturing in later phases); `RESTATE_THRESHOLD = 0.8` is provisional (tuned in phase-05's experiment log). Run `cargo test --all` + `cargo clippy --all --all-targets -- -D warnings` + `cargo fmt --all --check` — all clean. Commit `feat(memory): codedb record-change + ingest-commits CLI + differential (one fact/commit, symbols match v1) + limitations`.

---

## Phase 01 Definition of Done
- [ ] `FactKind::Change = 7` added (additive; store tests green).
- [ ] `ChangeFact`/`Reason` immutable, content-addressed (`change_id` excludes reason/seq/at), idempotent, `to_raw`/`from_raw`.
- [ ] `compute_mechanical` derives files/hunks/symbols from diff ⋈ v1 graph; reason cannot influence it (property green).
- [ ] Reason-quality guard rejects diff-restatements + ungrounded invariants; rejection downgrades to observed, never blocks the change.
- [ ] `record_change_rich` + `ingest_observed_change` both land facts **through the v2 barrier**; staled input ⇒ fail-closed `Block`, no fact appended.
- [ ] Append-only `<store>/changes` log: one fact per commit, idempotent, atomic.
- [ ] `codedb ingest-commits` backfills a repo to one observed change-fact per commit; differential vs from-scratch v1 extraction green.
- [ ] `cargo test --all` + clippy `-D warnings` + fmt clean; ≥90% coverage per workspace rule.

## Carried-forward notes
- The barrier gate makes `record_change` v2's **first live barrier consumer** — wiring proven here; the full IDE pipeline (extract→view→query-with-header→barrier-on-write) is v6+.
- `Allow.attested_inputs` from the barrier becomes provenance for phase-02 `ChangedBy`; surfaced here, consumed there.
- `SignatureModified` vs `BodyModified` is what makes phase-02 `SupersededBy` interesting (the contract changed) — get the classification right.
