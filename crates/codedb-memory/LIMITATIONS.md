# codedb-memory Phase-01 Limitations

This document records known limitations that are intentional deferred work,
not bugs.  Each entry states the limitation, its impact, and the phase in
which it is planned to be resolved.

---

## Added-file symbols are `Syntactic`/synthetic-id in phase-01

**What:** When `compute_mechanical` processes a file with `FileOp::Added`, it
produces no `SymbolChange` entries (phase-01 limitation).  The new file's
symbols are not extracted and attributed.

**Why deferred:** Attributing symbols in *added* files requires running the
tree-sitter extractor against the new content and synthesising logical ids that
will later be consistent with the Phase-02 `FileFact` and `SymbolFact` entries.
That pipeline is owned by `codedb-extract`, not `codedb-memory`.

**Impact:** Change-facts for commits that introduce new files have an empty
`symbols` list for those files.  The `files` list is still populated correctly
(`FileOp::Added`).  The `change_id` is stable and correct (it includes the
diff blob), so re-ingestion after the phase-02 attribution is a no-op for the
*file-level* content-address.

**Resolution:** Phase-02 will add a corrective-fact mechanism ("symbol-level
attribution update") that attaches symbol attribution after the fact without
invalidating the original `change_id`.

---

## Rich-after-observed on the same commit is a no-op

**What:** If `ingest_observed_change` is called first for a commit (producing a
`Provenance::Observed` fact), a subsequent call to `record_change_rich` for the
same commit will return the *existing* observed fact unchanged — the reason is
**not** attached.

**Why:** `change_id = blake3(mechanical core + parents)` is independent of
`reason` and `provenance`.  Idempotency means the log entry already exists.

**Impact:** Agents that want to annotate a git-replayed commit with a reason
must do so before `ingest_observed_change` is called.

**Resolution:** Phase-02/03 will introduce a *corrective fact* kind
(`FactKind::ReasonAmendment`) that attaches a reason to an existing
`change_id` without mutating the original entry.

---

## The barrier gate uses a minimal Defines-only packet

**What:** `record_change_rich` (and the CLI `RecordChange` sub-command) builds
a synthetic `ContextPacket` from the diff's file paths, with synthetic symbol
ids derived from the path bytes.  The packet contains only `EdgeKind::Defines`
edges with `Confidence::Exact`.

**Why:** Constructing a richly-attributed packet requires the agent's full
context window, which is not available in the CLI MVP or in batch replay.

**Impact:** The barrier check is sufficient for input-freshness verification
(the `view_header.inputs` captures the content hashes of the touched files),
but the attested inputs do not carry full provenance.  For the IDE pipeline,
the agent supplies its real `ContextPacket`, which makes the barrier check
richer.

**Resolution:** The v3 `record_change` ↔ barrier contract (full agent packet
plus mechanical) is the design target for v3 phase-02+.

---

## `RESTATE_THRESHOLD = 0.8` is provisional

**What:** The Jaccard-similarity threshold used by `reason_guard` to detect
diff-restatements is hard-coded to `0.8`.

**Why:** No empirical tuning has been done.  The value is a conservative
starting point.

**Impact:** Reasons with > 80% word-overlap with the raw diff text and no
constraints are downgraded to `reason = None`.  False positives (legitimate
technical summaries that happen to repeat diff vocabulary) will be silently
downgraded.

**Resolution:** Phase-05 experiment log will tune this threshold using the
benchmark corpus.  The threshold will then be recorded in a `tuning.toml`
and loaded at runtime.

---

## v3 lineage is symbol-scoped; file-level lineage is deferred

**What:** `lineage` in v3 is symbol-scoped — the API takes a symbol `Hash`
directly (not a `Target` enum).  File-level lineage and rename-identity
following are not supported.  `codedb lineage --file <hex>` is not a valid
command.

**Why deferred:** Symbol ids in v3 are content-derived (BLAKE3 of the
symbol's structure).  A file rename changes the symbol's `name_path` and
therefore its id, so pre-rename history cannot be joined to post-rename
history without a persistent symbol↔file-path graph (a v1 artifact not
carried forward into v3's lightweight change-log model).

**Impact:** Clients that need file-level history must union `changed_by`
over all content-addressed hashes that a given path appeared under across
snapshots.

**Resolution:** Deferred.  Requires the v1 symbol↔file graph to be
materialized as a v3 index.

---

## `parent_bytes` in the CLI `IngestCommits` sub-command uses `git show`

**What:** For each commit, parent file content is fetched via
`git show <parent_sha>:<path>` at the time of ingest.  This is correct but
O(files × commits) subprocess invocations.

**Impact:** `codedb ingest-commits` is unsuitable for large repositories
(> 10 000 commits × 100 touched files).

**Resolution:** Phase-03 will add a bulk git-object reader to `codedb-extract`
that retrieves all parent-file blobs in a single pass over the packfile.
