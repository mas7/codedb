# IMPACT Contract Gate on REAL Repos (Plan + Feasibility Read, 2026-07-08)

**Status: PLAN ONLY. No production code written.** This document extends the
already-passing *seeded* contract-frontier gate
(`codedb-bench/src/contract_gate.rs`) to run on **real git commits, one repo at a
time**, and gives an **honest, adversarial feasibility read** of the two hard
parts: (1) constructing a broken child state so real breaks manifest, and (2)
which repos' `cargo test` suites actually run and in what order.

The seeded gate is the direct precedent. It already:
build a 2-commit git repo whose edit kinds are known by construction → serve the
preserved/renegotiated frontier at the parent → run `cargo test` once at the
child → grade with `score_frontier` → apply the frozen `evaluate_frontier_gate`.
The **only** thing seeded-vs-real changes is **where the `ChangeKind` per edit
site comes from** (seeded constant vs derived from the real diff) and **how the
broken test state is produced** (the child already compiles+passes on a real
commit, so 0 breaks — we must break it deliberately).

---

## The claim under test (unchanged from the seeded gate)

For an interface change to symbol `X`, codedb's contract frontier classifies each
test-guarded caller of `X` as **Preserved** (firewall — safe to skip) or
**Renegotiated** (real blast — must re-check). The gate asserts, against a
`cargo test` oracle at a deliberately-broken child:

- **preserved_precision = 1.0** (fail-closed): no contract served as Preserved may
  actually break.
- **renegotiated_recall ≥ 0.90**: of the callers that actually break, ≥ 90% were
  served as Renegotiated.
- **≥ 1 actual break** for the run to be admissible (else Inconclusive).

On seeded fixtures this passes. **The open question this plan answers: does it
produce *interpretable* numbers on real repos, or does almost every real commit
collapse to Inconclusive?** (Prediction in the final section: mostly
Inconclusive; a minority of commits are measurable; that minority is the run.)

---

## Deliverable 1 — Exact reusable API surface (file:symbol) + the `compute_mechanical` glue question

### Reused verbatim from the seeded gate — `codedb-bench/src/contract_gate.rs`

- `SeededChange { parent_files, child_files, edit_sites: Vec<(String, ChangeKind)> }`
  (`contract_gate.rs:25`) — the seeded-only input type. **Not reused for real
  repos** (we do not synthesise files); its role is replaced by a real
  `(repo, child_sha)`. Kept as the mock/fixture harness (see Deliverable 4 test).
- `build_seeded_repo(scenario) -> (TempDir, PathBuf, parent_sha)`
  (`contract_gate.rs:94`) — **seeded-only** (writes synthetic files). The real
  path uses the caller's real `repo` + `child_sha` directly; no synthesis.
- `short_seg(name) -> &str` (`contract_gate.rs:146`) — reused as-is (last `::`
  segment; matches guard-test name paths to libtest paths).
- `parse_test_results(out) -> BTreeMap<String, bool>` (`contract_gate.rs:151`) —
  reused **as-is**. Parses `test <path> ... ok|FAILED`. A compile failure yields
  no `test ... ok` lines ⇒ empty map ⇒ every guard resolves to `None` (fail-closed).
- `run_suite_at_child(repo) -> BTreeMap<String, bool>` (`contract_gate.rs:174`) —
  reused, with **one change**: it must accept a `Duration` timeout and honor the
  caller's `CARGO_NET_OFFLINE`. Currently hardcodes `CARGO_NET_OFFLINE=true` and
  no timeout (`contract_gate.rs:175-180`). The real path keeps `--offline`
  semantics but needs a wall-clock cap (real suites can hang). Refactor to
  `run_suite_at(repo: &Path, timeout: Duration) -> Result<BTreeMap<String,bool>, BenchError>`
  and have the seeded caller pass a large default.
- `run_seeded_case(scenario) -> SeededOutcome` (`contract_gate.rs:192`) — the
  orchestration template `run_real_case` mirrors: build parent snapshot → build
  `EditSite`s → `context_for_task` with a `ProposedChange` → run child suite →
  build the guard-test `Hash → passed` oracle → `score_frontier`.
- `FrontierGateConfig { preserved_precision_min=1.0, renegotiated_recall_min=0.90, min_actual_breaks=1 }`
  (`contract_gate.rs:240`, `Default` at `:249`) — reused unchanged (the frozen
  thresholds).
- `FrontierVerdict { Continue, OfflineOnly, Inconclusive }` (`contract_gate.rs:261`).
- `evaluate_frontier_gate(&FrontierScore, &FrontierGateConfig) -> (FrontierVerdict, Vec<String>)`
  (`contract_gate.rs:276`) — reused unchanged. Fail-closed precedence: preserved
  violation ⇒ `OfflineOnly`; then `< min_actual_breaks` ⇒ `Inconclusive`; then
  recall `< min` ⇒ `OfflineOnly`; else `Continue`.

### Reused from `codedb-bench/src/metrics.rs`

- `FrontierScore { preserved_safe, preserved_violations, renegotiated_caught, actual_breaks }`
  (`metrics.rs:293`) with `preserved_precision()` (`:310`) and
  `renegotiated_recall()` (`:323`).
- `score_frontier(contracts: &[EdgeContract], passed: &dyn Fn(&Hash) -> Option<bool>) -> FrontierScore`
  (`metrics.rs:338`) — reused **verbatim**. Filters to `Upstream` + `Tier::T1`
  contracts with a runnable guard; `None` guard result ⇒ skipped.

### Reused from `codedb-context/src/contracts.rs`

- `ChangeKind { BodyModified, SignatureModified, Removed, Added, Moved }`
  (`contracts.rs:26`) — the input to the frontier.
- `ContractStatus { Preserved, Renegotiated }` (`contracts.rs:41`);
  `upstream_status(ChangeKind) -> ContractStatus` (`contracts.rs:107`): Signature
  | Removed | Moved ⇒ Renegotiated; Body | Added ⇒ Preserved.
- `EditSite { symbol: Hash, kind: ChangeKind }` (`contracts.rs:59`);
  `ProposedChange { edit_sites }` (`contracts.rs:68`).
- `guard_test_for(ix, sym) -> Option<(Hash, String)>` (`contracts.rs:126`).
- `contract_frontier(ix, &ProposedChange, MAX_CONTRACT_DEPTH, floor) -> Vec<EdgeContract>`
  (`contracts.rs:167`), `MAX_CONTRACT_DEPTH = 2` (`:151`). **KEY: consumes
  `ChangeKind` as a KNOWN INPUT per edit site; it does NOT derive it from a diff.**
  Real repos must supply that `ChangeKind` — that is exactly what
  `compute_mechanical` yields (below).
- `EdgeContract` (`contracts.rs:74`): `{ relier, relier_name_path, relied_on,
  relied_on_name_path, edge_confidence, hops, direction, status, tier, guard_test,
  guard_test_name_path }`.

### Serving path — `codedb-context/src/context.rs`

- `context_for_task(os, root, &TaskRequest) -> Result<ContextPacket, StoreError>`.
  When `req.proposed_change = Some(change)`, it calls
  `contract_frontier(&ix, change, MAX_CONTRACT_DEPTH, req.confidence_floor)`
  (`context.rs:272-278`) and stores it in `packet.contracts` (`context.rs:304`).
  `run_seeded_case` uses `confidence_floor: Confidence::Textual`
  (`contract_gate.rs:214`); `run_real_case` uses the SAME floor for parity.

### Git-replay / snapshot machinery — `codedb-bench`

- `snapshot::build_parent_snapshot(repo, parent_sha) -> Result<ParentSnapshot, BenchError>`
  (`snapshot.rs:89`): extract→resolve→`Indexes::build` at `parent_sha`. Yields
  `ParentSnapshot { _tmp, os, root, ix }` (`snapshot.rs:53`). **As-of guard: only
  parent content is indexed.**
- `replay::build_task(repo, sha) -> Result<Option<ReplayTask>, BenchError>`
  (`replay.rs:233`): resolves `parent = sha^`, applies `is_in_scope`
  (`replay.rs:189`: must touch a `.rs` file; not Cargo-only; not rename-only; not
  formatting-only), fills `gt_files`. `ReplayTask { id, parent, task_text,
  gt_files, gt_symbols, test_signal, class, leakage_flag }`.
- `replay::selected_commits(repo, max) -> Vec<String>` (`replay.rs:64`):
  `git log --no-merges --format=%H`, newest-first, capped at `max`.
- `replay::BenchError` (`replay.rs:19`): `Io | Git | Utf8 | Gate`. `From<Extract |
  Resolve | Store Error>` conversions live in `snapshot.rs:26-42`.
- `ground_truth::ground_truth(repo, &task, &snap) -> GroundTruth { files, symbols }`
  (`ground_truth.rs:211`) — maps each changed parent-side line to its innermost
  symbol via `symbol_at`. **`GroundTruth.symbols` is exactly the set of seed
  symbol name-paths for the real change** (parent-side, modified/deleted only;
  pure additions credited to files only, correctly excluded since additions have
  no prior callers).

### THE GLUE QUESTION: does `compute_mechanical` yield a real-diff `ChangeKind` that feeds `contract_frontier`?

**Yes — with a trivial 1:1 enum translation. This is the load-bearing finding.**

- `codedb_memory::mechanical::compute_mechanical(diff: &UnifiedDiff, parent_ix: &Indexes, parent_bytes: &dyn Fn(&str)->Option<Vec<u8>>, diff_text: &str) -> Mechanical`
  (`codedb-memory/src/mechanical.rs:72`). `Mechanical { files: Vec<FileChange>,
  symbols: Vec<SymbolChange>, diff_text }` (`mechanical.rs:24`).
- `SymbolChange { symbol: Hash, name_path: String, kind: SymbolChangeKind, confidence }`
  (`codedb-memory/src/change_fact.rs:108`).
- `SymbolChangeKind { Added, Removed, BodyModified, SignatureModified, Moved }`
  (`change_fact.rs:89`) — **variant-for-variant identical to
  `codedb_context::contracts::ChangeKind`** (`contracts.rs:26`, whose doc-comment
  literally says "plain copy of `codedb_memory::SymbolChangeKind`"). Translation is
  a total `match` with no fallible arm.
- **How the kind is derived (real, from the diff — not seeded)**
  (`mechanical.rs:161-258`): for each `Modified`/`Deleted` file, each hunk's
  old-side LINE range → BYTE span via `build_line_starts` + `line_to_byte`; every
  `RangeEntry` in `parent_ix.ranges_by_file[file]` overlapping that span is a
  changed symbol. Deletion ⇒ `Removed`. Otherwise the hunk byte span is compared
  to the symbol's **signature region** `[re.start, re.start + sf.signature.len())`
  (`mechanical.rs:239`): overlap ⇒ `SignatureModified`, else `BodyModified`.
  Rename ⇒ `Moved`. Added file ⇒ no parent symbols (`mechanical.rs:133-138`).
- **Confidence** = `Exact` when one symbol overlaps at the innermost depth, else
  `Syntactic` (`mechanical.rs:210`). We keep only `Exact`/`Syntactic` sites (both
  ≥ `Textual` floor, so they survive `contract_frontier`).

**Glue needed** (thin, all in the new `run_real_case`):

1. Get the real diff: `git diff --unified=0 <parent> <child>` (the exact form
   `IngestCommits` uses, `codedb/src/main.rs:1278`).
2. `parse_unified_diff(&diff_text)` → `UnifiedDiff` (`codedb_memory::diff`).
3. `parent_bytes` closure = `git show <parent>:<path>` (the `IngestCommits`
   closure, `main.rs:1289-1299`), OR `snap.os.get(file_id)` (the `RecordChange`
   closure, `main.rs:1068-1073`). Use the object-store form — no extra git call.
4. `compute_mechanical(&diff, &snap.ix, &pb, &diff_text)` → `Mechanical`.
5. `edit_sites: Vec<EditSite> = mech.symbols.iter().map(|sc| EditSite { symbol:
   sc.symbol, kind: to_change_kind(sc.kind) }).collect()` — the 1:1 translation.
   `sc.symbol` is already the parent index symbol Hash, so **no name resolution is
   needed** (unlike the seeded path which does `ix.by_name.get(name)`).

**One subtlety worth stating honestly:** `compute_mechanical`'s single-line
function classification (`mechanical.rs:238` note) marks a whole-line change as
`SignatureModified` even when only the body value changed on that line. On real
Rust this over-reports Signature for one-liner fns. That biases the frontier
toward Renegotiated (more callers flagged) — which is **safe for
preserved_precision** (fail-closed) but **inflates the actual-break denominator
weakly**; it does not break the gate, and it is the same classifier the whole
memory subsystem already trusts. We do not "improve" it here (out of scope; it is
the frozen mechanical fact).

---

## Deliverable 2 — The isolation design (making real breaks manifest)

### The problem, precisely

On a real commit, the child tree already contains the caller fixes. `cargo test`
at the child passes ⇒ `actual_breaks = 0` ⇒ `renegotiated_recall` is vacuously
1.0 and the gate returns `Inconclusive` (`< min_actual_breaks`). We must construct
a state where the seed symbol has its **new interface** but the callers are **not
yet updated**, so the un-updated callers break under `cargo test`. The failing
tests are the real renegotiated set; grading them against the served frontier is
the measurement.

### Chosen mechanism: **Option A (half-apply)** — start at parent, apply only the seed-def hunks

**Verdict: A is strictly more tractable than B.** Reasoning:

- **A** needs to identify the seed-def hunks (hunks inside the changed symbol's
  parent-side definition range) and apply ONLY those to the parent tree. The
  symbol range is already computed by the parent index (`ranges_by_file`), and the
  exact same byte-overlap test `compute_mechanical` uses. **A is a filter over the
  same hunk→symbol attribution we already run.**
- **B** (reverse-revert: start at child, revert caller-side hunks) needs the
  **complement** — "everything that is NOT the seed def" — which requires
  correctly identifying every caller hunk. On a real commit, caller edits can be
  arbitrary (imports, call-site rewrites, new tests). Reverting a superset breaks
  compilation; reverting a subset leaves callers "already fixed" (no break). B's
  error mode is **silent under-measurement**, worse than A's.
- Both share the same primitive (split the diff by symbol range); A's residual set
  is well-defined (the seed's own def hunks) whereas B's residual set (all caller
  hunks) is open-ended. **We pick A.**

### The exact algorithm for `apply_seed_def_hunks`

Given `repo`, `parent_sha`, `child_sha`, the parent `ParentSnapshot` (`snap.ix`),
and the seed symbols (from `mech.symbols`, restricted to those whose
`upstream_status(kind) == Renegotiated`, i.e. Signature/Removed/Moved — a
`BodyModified`-only commit has no interface break to isolate and is skipped as
Inconclusive up front):

1. **Compute the seed symbols' parent-side def byte ranges.** For each seed
   `SymbolChange sc`, look up `snap.ix.symbols[sc.symbol].file` → `file_id`, then
   scan `snap.ix.ranges_by_file[file_id]` for the `RangeEntry` whose `.symbol ==
   sc.symbol`; take `(re.start, re.end)` — the exclusive byte span of the full
   definition (`index.rs:16-25`). Group by parent path
   (`snap.ix.files[file_id].path`).
2. **Parse the full commit diff** with `parse_unified_diff(git diff --unified=0
   <parent> <child>)`. Each `DiffFile` has `hunks: Vec<Hunk>` with both old- and
   new-side ranges (`change_fact::Hunk`, `codedb_memory::diff` fills both sides).
3. **Classify each hunk as seed-def or not.** For a hunk in file `f` with
   `old_count > 0`: map its old-side line span to bytes via
   `build_line_starts(parent_bytes(f))` + `line_to_byte(old_start)` /
   `line_to_byte(old_start + old_count)` (the `ground_truth.rs`/`mechanical.rs`
   helpers). A hunk is **seed-def** iff its old-side byte span overlaps the
   `[re.start, re.end)` of a seed symbol *in that same file* (`re.start < span_end
   && re.end > span_start`, the `mechanical.rs:200` test). A pure-addition hunk
   (`old_count == 0`, no parent bytes) is seed-def iff its new-side sits inside the
   seed's span *after remapping* — but since additions have no parent anchor we
   treat pure-addition hunks as **NOT seed-def** (they are new code, most often a
   caller/test add). This is the same conservative rule ground-truth uses.
4. **Materialise the broken tree.** Check out `parent_sha` into a scratch worktree
   (`git worktree add --detach <scratch> <parent_sha>`, or a fresh clone `git
   clone --no-hardlinks --shared` + `git checkout <parent_sha>`; worktree is
   cheaper and does not touch the caller's repo state). Then apply **only the
   seed-def hunks**: build a filtered unified-diff text containing exactly those
   hunks (one `diff --git` record per file, only the kept `@@` hunks) and
   `git apply --unidiff-zero <filtered.patch>` inside the scratch tree. `git diff
   --unified=0` + `git apply --unidiff-zero` is the round-trip that guarantees the
   hunks reapply at the recorded offsets (0 context lines ⇒ no fuzz).
5. **Run the suite** at the scratch tree: `run_suite_at(scratch, timeout)`. The
   seed now has its new signature; callers are at parent (un-updated) ⇒ the
   test-guarded callers that truly depend on the interface **fail to compile or
   fail at runtime** ⇒ their guard tests are `FAILED` (or absent from the parse ⇒
   `None`). Callers whose reliance was genuinely preserved still pass.
6. **Serve the frontier at the parent** (unchanged from seeded: `context_for_task`
   with the `ProposedChange` built from ALL `mech.symbols`, floor `Textual`), and
   **grade** the parent-served contracts against the broken-tree oracle with
   `score_frontier`. `evaluate_frontier_gate` gives the verdict.

**Critical correctness point:** the frontier is served at the **parent** (as-of
guarantee holds — we never index the broken tree). Only the *oracle* (`cargo
test` pass/fail) comes from the broken tree. This preserves the seeded gate's
exact grading contract; we only swapped how the oracle's breaks are induced.

### Honest feasibility fraction (what fraction of real commits yields a clean, measurable break)

This is the crux. I decompose the funnel using anyhow's real history (762
non-merge commits; sampled subjects: "Eliminate pointer->reference->pointer
during downcast", "Add regression test for issue 451", "Update actions/checkout",
"Raise minimum tested compiler", "Remove backtrace dependency", "Simplify
backtrace conditional code"). Each stage multiplies:

| Stage | Filter | Rough survival (small clean crate like anyhow) | Why |
|---|---|---|---|
| 0 | non-merge commits | 100% (762) | baseline |
| 1 | `is_in_scope` (touches `.rs`, not Cargo/rename/fmt-only) | ~55-70% | many commits are CI/docs/`Cargo.toml`/version bumps ("Update actions", "Release 1.0.103") |
| 2 | has ≥1 seed symbol with `upstream_status == Renegotiated` (Signature/Removed/Moved) | ~20-35% of stage-1 | **most edits are `BodyModified`** (bugfix inside a fn) or pure additions; only a minority change a public signature |
| 3 | that seed symbol has ≥1 **T1** contract (a test-guarded caller) at the parent | ~40-60% of stage-2 | needs a `TestsCovers` edge into a caller; internal helpers with no covering test drop out |
| 4 | the broken tree **compiles far enough to emit per-test lines** AND ≥1 guard test actually flips to FAILED | ~40-60% of stage-3 | a signature change on a widely-used symbol often **fails the whole crate to compile** ⇒ empty parse ⇒ all guards `None` ⇒ still Inconclusive (fail-closed, but not *measurable*) |

**Compounded: ~4-9% of non-merge commits yield a measurable break** on a small
clean crate. On anyhow's 762 commits that is **roughly 30-70 measurable commits**
— enough to compute a real precision/recall with a non-trivial `actual_breaks`
denominator, but only after enumerating the full history. On macro-heavy or
workspace crates (syn, tokio) the compile-fail rate at stage 4 is **higher** (a
signature change ripples into proc-macro output or across many workspace members),
so the measurable fraction is **lower**, maybe 2-5%.

**Edge cases that shrink the fraction (called out honestly):**

- **Whole-crate compile failure (the dominant failure of measurability).** A
  breaking signature change on a hot symbol means the *whole* `cargo test` fails to
  build ⇒ zero `test ... ok|FAILED` lines ⇒ `parse_test_results` returns empty ⇒
  every guard is `None` ⇒ skipped ⇒ `actual_breaks = 0` ⇒ **Inconclusive**. This is
  fail-closed and safe, but it is the single biggest reason real commits are not
  measurable. Per-test granularity requires the un-updated callers to be in
  *separate test binaries* from the crate that fails to build — true for
  integration tests under `tests/`, often false for `#[cfg(test)] mod tests`
  inside the same crate. **This alone caps the yield.**
- **Multi-file seed.** A symbol whose def spans, or whose change spans, multiple
  files (rare for a single fn; common for a moved item). Handled: step 1 groups
  ranges by file; step 3 tests overlap per file. A `Moved` seed (def in file A at
  parent, in file B at child) is `upstream_status == Renegotiated` but its
  parent-side range is only in A — half-applying "the move" is ill-defined (you
  cannot apply the new location without the caller import fixes). **Recommendation:
  skip `Moved` seeds for the isolation (treat as Inconclusive), keep them only for
  the parent-served frontier tally.** Signature/Removed are the clean cases.
- **Macro-generated callers.** If the real caller of `X` is generated by a macro
  (`syn`, derive-heavy crates), the parent index has no `Calls` edge to it (the
  extractor sees the macro invocation, not its expansion) ⇒ no contract served ⇒
  the break, if any, is uncredited. This **depresses recall** (a real break not
  served as Renegotiated) — it is an honest limitation of structural resolution,
  and it is *why syn is a hostile repo* for this axis.
- **Non-hunk-clean seed def.** If the seed's signature change and a caller fix are
  interleaved in **one** `@@` hunk (git coalesces adjacent edits), the hunk is
  classified seed-def (it overlaps the seed range) and applying it drags the
  caller fix along ⇒ that caller no longer breaks (under-measurement). `--unified=0`
  minimises coalescing (0 context) but cannot split a hunk whose added/removed
  lines are physically adjacent across the symbol boundary. **Detectable:** after
  applying seed-def hunks, `git diff <scratch> <parent> -- <caller_files>` should
  be empty; if not, the split leaked — flag the commit as `SplitLeaked` and treat
  as Inconclusive rather than trust a contaminated oracle.

**Bottom line for Deliverable 2:** A is implementable with machinery that already
exists and is tested; the algorithm is a filter over the same hunk→symbol
attribution `compute_mechanical` performs. But the **measurable fraction is
single-digit percent of commits**, dominated by whole-crate compile-fail
collapsing to Inconclusive. The run is therefore "enumerate the whole history,
harvest the measurable minority." That minority exists and is real; it is not a
per-commit gate, it is an **aggregate over the harvested breaks per repo.**

---

## Deliverable 3 — Repo ordering for the sequential run

*Grounded on the on-disk assessment (rustc 1.96.0; cargo cache populated with 1697
`.crate` files; every repo has a committed `Cargo.lock`; NO repo uses `vendor/` or
an offline-pinning `.cargo/config.toml`). All 10 paths exist and are git repos.*

Ranking principle: **fast + clean offline compile + integration tests in separate
binaries (per-test granularity survives a broken seed) + NO network + NO
version-brittle UI snapshots → slow / fragile / macro-heavy / workspace / networked
(whole-crate compile-fail or offline-fail dominates).**

| # | Repo | Path | Commits | Layout | tests/*.rs | tests (#[test]/#[tokio::test]) | Offline? | Notes |
|---|---|---|---|---|---|---|---|---|
| 1 | **httparse** | /tmp/bench-httparse | 233 | single | 1 | 64 / 0 | ✅ clean | zero real deps, no build.rs, cleanest of all |
| 2 | **bytes** | /tmp/bench-bytes | 459 | single | 12 | 206 / 0 | ✅ clean | no build.rs; serde optional (cached) |
| 3 | **itertools** | /tmp/bench-itertools | 400 | single | 13 | 154 / 0 | ✅ clean | quickcheck+criterion dev-deps (cached) |
| 4 | **hashbrown** | /tmp/bench-hashbrown | 865 | single | 6 | 172 / 0 | ✅ clean | edition 2024 (needs ≥1.85; 1.96 OK) |
| 5 | **anyhow** | /path/to/anyhow | 762 | single | 24 | 74 / 0 | ⚠ | trybuild UI tests (version-brittle `.stderr`); `rust-toolchain.toml` wants `rust-src` component |
| 6 | **serde_json** | /tmp/bench-serde_json | 810 | single | 32 | 151 / 0 | ⚠ | offline-safe build.rs; trybuild UI tests (brittle) |
| 7 | **ripgrep** | /tmp/bench-ripgrep | 400 | **workspace (9)** | 10 | 452 / 0 | ✅ builds | ~52k LOC; build.rs; benign `.cargo/config.toml` |
| 8 | **clap** | /tmp/bench-clap | 1026 | **workspace (7)** | 114 | 1583 / 0 | ⚠ | edition 2024; **1583 tests dominated by trybuild UI** (slow + snapshot-brittle on 1.96) |
| 9 | **syn** | /tmp/bench-syn | 452 | **workspace (10)** | 41 | 186 / 0 | ❌ 3 tests | proc-macro; **`reqwest` downloads rustc tarball at test time** (no cache) |
| 10 | **tokio** | /tmp/bench-tokio | 1715 | **workspace (10)** | 0 root | 1043 / **795** | ⚠ slow | ~177k LOC; 795 async tests; timing/IO flakiness |

**The four cleanest offline picks are httparse, bytes, itertools, hashbrown** (all
cache-clean, no network, no UI-snapshot brittleness) — start with these; their
pooled break-set is the trustworthy core result.

**Skip / special-case flags (finalised against the assessment):**

- **syn — SKIP the network tests, do NOT run the full suite offline.**
  `tests/repo/mod.rs` uses blocking `reqwest` to download the rust-lang source
  tarball at test time; no tarball is cached. Under the harness's
  `CARGO_NET_OFFLINE=true`, `test_precedence.rs`, `test_round_trip.rs`,
  `test_unparenthesize.rs` **fail or hang**. If syn is kept, the `run_suite_at`
  call must pass a `--test <name>` allowlist that excludes those three (or the
  whole repo is skipped). Separately, syn is macro-heavy so callers are often
  macro-generated ⇒ under-served frontier; expect mostly Inconclusive regardless.
- **anyhow / serde_json / clap — trybuild UI-snapshot brittleness.** Their `.stderr`
  snapshots are compiler-version-specific; on rustc 1.96 some UI tests may FAIL for
  reasons unrelated to the seed change. **This corrupts the oracle** (a UI test
  failing at the broken tree is not a real renegotiated break). Mitigation:
  `run_suite_at` should exclude trybuild UI harnesses (they surface as a single
  `compile_fail`/`ui` test binary) from the oracle, or filter guard-test matches to
  exclude `ui`/`compiletest` name paths. Flag any UI-test failure as
  non-attributable rather than a break.
- **anyhow** additionally needs the `rust-src` rustup component present (check
  before running; `rust-toolchain.toml` requests it).
- **clap / tokio / ripgrep** — large; gate behind a longer `--test-timeout-secs`
  and run **only after** the four clean single-crate repos have produced a
  non-trivial `actual_breaks` (proves the pipeline before spending hours). clap's
  1583-test surface and tokio's 795 async tests will be slow and partly flaky.
- **tokio** — expect timing/IO test non-determinism; a flaky failure at the broken
  tree is indistinguishable from a real break unless the SAME test also passes at
  the un-broken parent. **Add a parent-tree control run** for tokio (and any flaky
  repo): only count a guard test as a real break if it PASSES at the un-modified
  parent tree and FAILS at the broken tree (the `silent_regression` shape,
  `metrics.rs:515`). This control run is cheap insurance against flakiness
  poisoning `actual_breaks`; recommend it for all repos as a general anti-flake
  guard (see Task 5 note).

**Workspace note:** for the 4 workspaces (ripgrep, syn, clap, tokio),
`build_parent_snapshot` + `run_suite_at` operate at the repo root, so
`cargo test` runs the whole workspace. A seed in member A that breaks member A's
own tests is measurable; a break that fails member A to *build* fails every
downstream member's test binary ⇒ empty parse ⇒ Inconclusive. Workspaces therefore
have a **higher Inconclusive rate** than single crates — another reason to lead
with the four clean single-crate repos.

---

## Deliverable 4 — Grounded build plan (TDD, exact paths, complete code)

New module: `codedb-bench/src/contract_gate_real.rs` (keeps the seeded gate
untouched; re-exports the shared helpers it needs). New CLI arm:
`Cmd::Bench { BenchCmd::ImpactContracts { .. } }` in `codedb/src/main.rs`.

**Cargo deps:** `codedb-bench` already depends on `codedb-context`,
`codedb-query`, `codedb-store`, `codedb-resolve`, `tempfile`, `serde`. It must add
a dep on **`codedb-memory`** (for `compute_mechanical`, `parse_unified_diff`,
`SymbolChange`, `SymbolChangeKind`). Verify no layering cycle:
`codedb-memory` depends on `codedb-query`/`codedb-resolve`/`codedb-store` (lower);
`codedb-bench` is top-of-stack (it is a bin/bench crate), so adding
`codedb-memory` is a downward edge — **allowed**. Confirm in
`codedb-bench/Cargo.toml` there is no existing rule forbidding it (there is not; it
already imports `codedb-context`, a peer of `codedb-memory`).

### Task 0 — refactor `run_suite_at_child` to accept a timeout (RED→GREEN)

**Test (add to `contract_gate.rs` tests):** `run_suite_at_timeout_is_honored` — a
scratch repo whose test sleeps longer than a 1s timeout returns an empty map (or a
`BenchError::Git("timeout")`), and the seeded fixture still passes under a large
timeout.

**Change:** extract
```rust
pub(crate) fn run_suite_at(repo: &Path, timeout: Duration) -> Result<BTreeMap<String, bool>, BenchError>
```
using `wait-timeout`-style polling (or spawn + `try_wait` loop; the crate already
shells out with `std::process::Command`). Keep `CARGO_NET_OFFLINE=true`. Have the
existing `run_seeded_case` call it with `Duration::from_secs(600)`.

### Task 1 — `to_change_kind` translation (pure, RED→GREEN)

**Test:** `symbolchangekind_maps_one_to_one` — every `SymbolChangeKind` variant
maps to the corresponding `ChangeKind` variant; exhaustive `match` (compile-checked
by the absence of a wildcard).

```rust
use codedb_context::contracts::ChangeKind;
use codedb_memory::change_fact::SymbolChangeKind;

/// Translate the mechanical symbol-change kind into the contract change kind.
/// Variant-for-variant identical (contracts::ChangeKind is a documented plain
/// copy of SymbolChangeKind); total, infallible.
fn to_change_kind(k: &SymbolChangeKind) -> ChangeKind {
    match k {
        SymbolChangeKind::Added => ChangeKind::Added,
        SymbolChangeKind::Removed => ChangeKind::Removed,
        SymbolChangeKind::BodyModified => ChangeKind::BodyModified,
        SymbolChangeKind::SignatureModified => ChangeKind::SignatureModified,
        SymbolChangeKind::Moved => ChangeKind::Moved,
    }
}
```

### Task 2 — derive `ProposedChange` from a real diff (RED→GREEN)

**Test:** `real_diff_yields_signature_edit_site` — build a 2-commit temp repo
(parent: `pub fn x(a: u32) -> u32 { a }` + a covered caller; child: `pub fn x(a:
u32, b: u32) -> u32 { a + b }`), run the derivation, assert the returned
`edit_sites` contains the `x` symbol with `ChangeKind::SignatureModified`, and that
`contract_frontier` over it serves ≥1 `Upstream` `Renegotiated` contract.

```rust
use codedb_context::contracts::{EditSite, ProposedChange};
use codedb_memory::diff::parse_unified_diff;
use codedb_memory::mechanical::compute_mechanical;
use crate::snapshot::ParentSnapshot;
use crate::replay::BenchError;

/// Build the proposed change (edit sites + kinds) for a real commit by joining
/// the unified diff with the parent index via `compute_mechanical`. No name
/// resolution needed — `SymbolChange.symbol` is already the parent index Hash.
fn proposed_change_for_commit(
    repo: &std::path::Path,
    parent_sha: &str,
    child_sha: &str,
    snap: &ParentSnapshot,
) -> Result<(ProposedChange, Vec<codedb_memory::change_fact::SymbolChange>), BenchError> {
    let diff_text = git_str(repo, &["diff", "--unified=0", parent_sha, child_sha])?;
    let diff = parse_unified_diff(&diff_text);
    // Parent bytes from the object store (no extra git call): file_id -> blob.
    let pb = |path: &str| -> Option<Vec<u8>> {
        snap.ix.path_to_file.get(path).and_then(|&fid| snap.os.get(fid).ok())
    };
    let mech = compute_mechanical(&diff, &snap.ix, &pb, &diff_text);
    let edit_sites: Vec<EditSite> = mech
        .symbols
        .iter()
        .map(|sc| EditSite { symbol: sc.symbol, kind: to_change_kind(&sc.kind) })
        .collect();
    Ok((ProposedChange { edit_sites }, mech.symbols.clone()))
}
```
*(`git_str` = the trimmed-UTF8 git helper already in `ground_truth.rs:73`; lift a
`pub(crate)` copy or duplicate the 4-line helper in the new module.)*

### Task 3 — seed-def hunk split + broken-tree materialisation (RED→GREEN)

**Test:** `half_apply_breaks_uncalled_caller` — the Task-2 repo, but the child ALSO
updates the caller to pass `b`. After half-apply (seed-def hunks only), the scratch
tree has the 2-arg `x` but the 1-arg caller ⇒ `cargo test` at the scratch tree
FAILS the caller's guard test; a `git diff <scratch> <parent> -- <caller_file>`
is empty (proving the split did not leak the caller fix).

```rust
use codedb_memory::diff::{parse_unified_diff, DiffFile};
use codedb_memory::change_fact::{Hunk, SymbolChange};

/// The parent-side byte span of a seed symbol's full definition, per file path.
fn seed_def_spans(
    snap: &ParentSnapshot,
    seeds: &[SymbolChange],
) -> std::collections::HashMap<String, Vec<(u32, u32)>> {
    let mut spans: std::collections::HashMap<String, Vec<(u32, u32)>> = Default::default();
    for sc in seeds {
        let Some(sym) = snap.ix.symbols.get(&sc.symbol) else { continue };
        let Some(file) = snap.ix.files.get(&sym.file) else { continue };
        if let Some(ranges) = snap.ix.ranges_by_file.get(&sym.file) {
            for re in ranges {
                if re.symbol == sc.symbol {
                    spans.entry(file.path.clone()).or_default().push((re.start, re.end));
                }
            }
        }
    }
    spans
}

/// Keep only the hunks that overlap a seed def span (the interface change),
/// dropping caller/test hunks. Returns a filtered unified-diff string that
/// `git apply --unidiff-zero` reapplies at recorded offsets.
fn filter_seed_def_diff(
    diff_text: &str,
    snap: &ParentSnapshot,
    spans: &std::collections::HashMap<String, Vec<(u32, u32)>>,
) -> String {
    // Parse per-file records; for each Modified/Deleted file with a seed span,
    // map each hunk's old-side line range to bytes (build_line_starts + line_to_byte
    // over parent bytes) and keep the hunk iff it overlaps a seed span
    // (re.start < span_end && re.end > span_start). Re-emit `diff --git`/`---`/`+++`
    // headers + the kept `@@` hunks verbatim from the original text.
    // (Full body per the algorithm in Deliverable 2 step 3; uses the private
    //  build_line_starts/line_to_byte helpers duplicated from ground_truth.rs.)
    unimplemented!("see Deliverable 2, step 3")
}

/// Materialise the broken tree in a scratch worktree at `parent_sha`, apply the
/// filtered seed-def diff, and return the scratch path (kept alive by TempDir).
fn build_broken_tree(
    repo: &std::path::Path,
    parent_sha: &str,
    filtered_diff: &str,
) -> Result<(tempfile::TempDir, std::path::PathBuf), BenchError> {
    // git worktree add --detach <scratch> <parent_sha>
    // write filtered_diff to <scratch>/.seed.patch
    // git -C <scratch> apply --unidiff-zero .seed.patch
    // (on apply failure -> BenchError::Git; caller treats as SplitLeaked/Inconclusive)
    unimplemented!("see Deliverable 2, step 4")
}
```

### Task 4 — `run_real_case` orchestration (RED→GREEN, mirrors `run_seeded_case`)

**Test (mock/fixture, network-free):** `real_case_signature_break_is_caught` —
reuse the seeded `two_case_fixture` **as a real 2-commit repo** (it already builds
one via `build_seeded_repo`), but drive it through `run_real_case` (deriving the
edit sites from the diff instead of the seeded `edit_sites` list) and assert
`preserved_violations == 0`, `renegotiated_caught >= 1`, verdict `Continue`. This
is the fixture test that proves the real pipeline end-to-end without any external
repo. *(The seeded fixture is behaviour-only so it always compiles; to exercise the
break path, add a second fixture `signature_break_fixture()` whose child changes a
signature and whose caller is left un-updated — the half-apply is a no-op there
because parent==broken, so the test asserts the derive+serve+grade path directly.)*

```rust
/// One real replay case: derive the change from the diff, serve the contract
/// frontier at the parent, induce the break via half-apply, grade the frontier.
pub fn run_real_case(
    repo: &std::path::Path,
    parent_sha: &str,
    child_sha: &str,
    timeout: std::time::Duration,
) -> Result<RealOutcome, BenchError> {
    use codedb_context::context::context_for_task;
    use codedb_context::contracts::upstream_status;
    use codedb_context::packet::TaskRequest;
    use codedb_resolve::Confidence;
    use codedb_store::Hash;
    use crate::metrics::score_frontier;

    let snap = build_parent_snapshot(repo, parent_sha)?;
    let (change, seeds) = proposed_change_for_commit(repo, parent_sha, child_sha, &snap)?;

    // Skip commits with no interface-breaking seed (BodyModified/Added only, or
    // Moved) -> Inconclusive up front (no measurable break to induce).
    let renegotiating: Vec<_> = seeds.iter()
        .filter(|sc| matches!(
            to_change_kind(&sc.kind),
            ChangeKind::SignatureModified | ChangeKind::Removed))
        .cloned().collect();
    if renegotiating.is_empty() {
        return Ok(RealOutcome::inconclusive("no signature/removed seed"));
    }

    // Serve the frontier at the PARENT (as-of guard holds).
    let req = TaskRequest {
        text: String::new(), cursor: None, explicit_symbols: vec![],
        token_budget: 8192, confidence_floor: Confidence::Textual,
        memory_budget: None, advisory_candidates: vec![], memory_fragments: vec![],
        reclaim_mem: false, want_frontier: false, beliefs: vec![],
        proposed_change: Some(change),
    };
    let packet = context_for_task(&snap.os, snap.root, &req)?;

    // Induce the break: half-apply seed-def hunks onto the parent tree.
    let diff_text = git_str(repo, &["diff", "--unified=0", parent_sha, child_sha])?;
    let spans = seed_def_spans(&snap, &renegotiating);
    let filtered = filter_seed_def_diff(&diff_text, &snap, &spans);
    let (_scratch_tmp, scratch) = build_broken_tree(repo, parent_sha, &filtered)?;

    // Optional integrity check: caller files must be untouched vs parent.
    // (git diff <scratch> <parent> -- <caller files> empty; else SplitLeaked.)

    let results = run_suite_at(&scratch, timeout)?;

    // Build the guard-test oracle keyed by Hash (identical to run_seeded_case).
    let mut oracle: std::collections::HashMap<Hash, bool> = Default::default();
    for c in &packet.contracts {
        if let (Some(g), Some(name)) = (c.guard_test, c.guard_test_name_path.as_ref()) {
            let key = short_seg(name);
            if let Some((_, passed)) = results.iter().find(|(p, _)| short_seg(p) == key) {
                oracle.insert(g, *passed);
            }
        }
    }
    let score = score_frontier(&packet.contracts, &|g: &Hash| oracle.get(g).copied());
    let (verdict, reasons) = evaluate_frontier_gate(&score, &FrontierGateConfig::default());
    Ok(RealOutcome { score, verdict, reasons })
}
```

### Task 5 — repo-level driver + aggregate (RED→GREEN)

`run_real_repo(repo, max_tasks, timeout) -> RealRepoReport` enumerates
`selected_commits(repo, max_tasks)`, calls `build_task` to filter to in-scope
commits, resolves the full child SHA (`git rev-parse <id>^{commit}`, as
`ground_truth.rs:219`), runs `run_real_case`, and **aggregates the per-commit
`FrontierScore`s into one repo-level `FrontierScore`** (sum the four counters
across commits — this is the correct aggregation because precision/recall are
ratios over pooled contracts). Applies `evaluate_frontier_gate` to the pooled
score once at the end. Records per-commit verdicts (how many Inconclusive vs
measurable) for the interpretability read.

**Test:** `repo_driver_pools_scores` — a 3-commit temp repo (one body-only, one
signature break, one docs-only) yields exactly one measurable commit; the pooled
score has `actual_breaks >= 1` and the driver reports 1 measurable / 2
Inconclusive.

### Task 6 — CLI subcommand `bench impact-contracts` (RED→GREEN)

Add to `BenchCmd` (`codedb/src/main.rs:384`):
```rust
/// Run the IMPACT contract gate against ONE real repo (half-apply isolation).
ImpactContracts {
    #[arg(long)] repo: PathBuf,
    #[arg(long, default_value = "all")] tasks: String,
    #[arg(long, default_value_t = 600)] test_timeout_secs: u64,
},
```
Handler (mirrors `BenchCmd::Impact`, `main.rs:810`): parse `--tasks` (`all` →
10_000), call `codedb_bench::contract_gate_real::run_real_repo(&repo, max_tasks,
Duration::from_secs(test_timeout_secs))`, then print:
```
repo HEAD:  <sha>
measurable: <n>/<total> commits (rest Inconclusive: body-only/compile-fail/no-break)
preserved_precision: <p>  (safe=<s> violations=<v>)
renegotiated_recall: <r>  (caught=<c>/<breaks>)
n_breaks:           <actual_breaks>
verdict:            <FrontierVerdict>
```
Exit non-zero on `OfflineOnly` (fail), `3` on `Inconclusive` (underpowered), `0` on
`Continue` — CI-usable, matching the `EvalP6` exit convention (`main.rs:991`).

**Smoke test** (`codedb-bench/tests/`): run `impact-contracts` logic on a
constructed temp repo (no external repo) and assert the printed verdict line shape.

### `use`-statement audit (for `verify_brief_api.py`)

Every `use codedb_...` in this plan resolves to a real module:
`codedb_context::contracts`, `codedb_context::context`, `codedb_context::packet`,
`codedb_memory::change_fact`, `codedb_memory::diff`, `codedb_memory::mechanical`,
`codedb_resolve` (crate-root `Confidence`), `codedb_store` (crate-root `Hash`).
No `codedb_bench::` external `use` (in-crate `crate::`). Run:
`python3 docs/superpowers/tools/verify_brief_api.py
docs/superpowers/plans/2026-07-08-impact-contracts-real-repo.md` and fix any FLAG.

---

## Deliverable 5 — Honest overall read: will the numbers be interpretable?

**Prediction: the parent-served frontier + `score_frontier` grading is sound and
will run; but on real repos the run is dominated by Inconclusive commits, and the
interpretable signal is an *aggregate over a single-digit-percent minority* of
commits, not a per-commit gate. Concretely:**

1. **preserved_precision will be measurable and near-1.0.** Every commit with a
   served Preserved contract whose guard test we can run contributes to the
   denominator, and the fail-closed classifier (`upstream_status`) plus
   `compute_mechanical`'s Signature-biased one-liner rule both push *toward*
   Renegotiated, so genuine Preserved contracts are conservative and rarely break.
   The risk to precision is a real body-only change that nonetheless breaks a
   caller at runtime (a semantic contract the structure can't see) — rare, and
   exactly the fail-closed signal the gate exists to catch. **Precision is the
   number I trust most.**

2. **renegotiated_recall is the fragile one.** It needs `actual_breaks ≥ 1`, which
   needs (a) a signature/removed seed, (b) a test-guarded caller, and (c) the
   broken tree to compile far enough to emit per-test lines with that caller's
   test FAILING. Stage (c) is where most candidates die: a breaking signature
   change usually **fails the whole crate to compile**, zeroing the parse and
   collapsing to Inconclusive. Recall is only computed on the survivors, so its
   denominator per repo is small (tens, not hundreds) — the number will have wide
   error bars. Report it with the break count, never alone.

3. **The dominant outcome is Inconclusive, for three distinct reasons, and the
   report MUST separate them** (else "Inconclusive" looks like a bug):
   - *body-only / no interface change* (~65-80% of in-scope commits) — the honest
     "nothing to measure here" case;
   - *whole-crate compile-fail* after half-apply — measurable in principle,
     unmeasurable in practice because tests share the failing binary;
   - *no test-guarded caller* — the interface broke but no `TestsCovers` edge
     exists, so there is no oracle.
   These are **not** failures of codedb's classification; they are the base rate of
   real Rust commits. A repo report that says "8 measurable / 140 in-scope, of the
   132 Inconclusive: 96 body-only, 24 compile-fail, 12 unguarded" is the honest,
   interpretable output — and it is *itself* a finding about how often
   interface-break impact is even test-observable.

4. **Cross-repo, the interpretable comparison is the harvested-break pool.** Pool
   the measurable breaks across the clean repos (anyhow, httparse, bytes,
   itertools, serde_json) into one `FrontierScore` and read precision/recall off
   that pool. syn/tokio/ripgrep will contribute mostly Inconclusive and should be
   reported separately as "structural resolution does not reach macro-generated /
   cross-workspace callers" — a *scope* statement, not a gate failure.

**One-line verdict:** the gate machinery transfers cleanly and the isolation
(Option A half-apply) is implementable with existing, tested attribution
machinery; but expect **most real commits to be Inconclusive**, a **single-digit%
minority to be measurable**, **preserved_precision to be the robust ~1.0 number**,
and **renegotiated_recall to be a small-denominator estimate** best pooled across
the clean repos. The run's real product is two things: (a) a pooled
precision/recall on the harvested breaks, and (b) the honest base-rate breakdown of
*why* interface-break impact is rarely test-observable in real history — which is a
finding in its own right.
