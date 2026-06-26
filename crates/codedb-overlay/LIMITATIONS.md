# codedb-overlay — Known Limitations

This document records the current limitations of the incremental overlay
implementation.  Each entry is a falsifiable claim: the spec section or test
that exercises the boundary is cited where applicable.

---

## 1. `resolve_incident` re-resolves the full effective set

**What it does.**  `incident::resolve_incident` feeds the complete merged fact
set (durable facts minus shadows, plus new delta facts) to the full resolver
pipeline (`resolve_edges` → `derive_implements_trait` → `derive_tests_covers`)
and treats its output as the new ground truth.

**Why it is correct.**  The merged effective-facts set is bit-for-bit equivalent
to what a full rebuild would produce; the resolver is deterministic; therefore
the output edges are correct.  This is verified by the `incremental_eq_full`
differential tests and the multi-step property in `tests/property.rs`.

**Why it is not minimal.**  The resolver reconsiders *every* edge in the
snapshot, not only those whose source or destination was touched by the changed
file.  For large snapshots this is O(all edges), not O(incident edges).

**Planned fix.**  Phase-05 will introduce a minimal incident-subset resolver
that restricts re-resolution to the closure of `file_owned(P) ∪ incident(P)`.
The spec flags this explicitly.  The output delta IS already minimal (bounded to
`file_owned ∪ incident`); the re-resolution pass is the only non-minimal part.

---

## 2. Rename detection is conservative (exact symbol-set diffing)

**What it does.**  A "rename" is detected as: old `name_path` absent from the
new extraction AND a new `name_path` present.  The extractor emits
`ShadowFact::InvalidatedBy` for the old name and adds the new symbol as a fresh
fact.  No attempt is made to identify the old/new symbols as the same logical
entity by heuristics (e.g. body-diff similarity).

**Why this is safe.**  Every fact is derived from its identity fields; a
different `name_path` produces a different id.  Treating a rename as
delete-then-add is always correct; it may produce more shadows than strictly
necessary (extra `InvalidatedBy` + new fact instead of one `SupersededBy`), but
never produces incorrect edges.

**Consequence.**  Cross-file callers that referenced the old name will see their
`References`/`Calls` edges to the old symbol shadow and a fresh resolution
against the new name (if any caller already uses the new name).  If callers
still use the old spelling, those refs become `Opaque` (unresolved) in the
merged fact set until the caller files are also updated.

---

## 3. `non_incremental` over-flags conservatively (macro/codegen)

**What it does.**  `extract_into_overlay` sets `delta.non_incremental = true`
whenever the freshly-extracted content contains:

- A `SymbolKind::MacroRules` symbol (a `macro_rules!` definition), OR
- A `RefKind::MacroInvoke` ref occurrence (any macro invocation), OR
- The old index had at least one ref for this file that resolved to an
  `Endpoint::Opaque` endpoint (indicating the prior snapshot already couldn't
  see through the macro expansion).

**Why this is safe.**  `non_incremental = true` is a signal to the caller to
fall back to a full rebuild.  Over-flagging (false positives) is conservative;
under-flagging (false negatives) would silently re-use stale macro-generated
facts, which is unsound.

**Consequence.**  Any file that uses even one standard-library macro (e.g.
`println!`, `vec!`, `assert!`) will set `non_incremental = true`.  In practice,
almost all Rust files invoke at least one macro, so the flag will fire
frequently.  A future phase may refine the heuristic to distinguish macros whose
expansion is syntactically visible to tree-sitter (declarative, hygiene-safe)
from those whose expansion is opaque (proc-macros, build-script codegen).

---

## 4. In-memory overlays; no persistence

**What it does.**  `OverlayDelta` is an in-memory value type.  It is not
serialised to the object store.  Multiple deltas are not composed; each delta is
computed independently against the same durable `Indexes` baseline.

**Consequence.**  Composing two deltas (e.g. edit A then edit B) requires
either: (a) rebuilding the durable baseline after each change, or (b) re-running
`extract_into_overlay` against the post-A effective-facts manually assembled from
A's delta.  Neither is done automatically.  The differential tests exercise case
(a) by calling `build_indexes` at each step.

---

## 5. Equivalence depends on v1 resolver determinism

**What it does.**  The `incremental_eq_full` invariant is stated as semantic
edge equality (same `(kind, src_name_path, dst_name_path, confidence)` tuples).
It relies on the v1 resolver (`resolve_edges` + `derive_implements_trait` +
`derive_tests_covers`) being deterministic: identical fact sets always produce
identical edge sets.

**Consequence.**  If the resolver is ever made non-deterministic (e.g. parallel
resolution with unordered output), the differential tests may produce spurious
failures not caused by the overlay logic.  The current resolver is single-threaded
and deterministic by construction; this limitation is moot for v1.

---

## 6. Single-overlay-on-durable scope (no delta chaining)

**What it does.**  Each `OverlayDelta` is computed against the durable
`Indexes` baseline — NOT against a prior delta.  The overlay system is
**single-overlay-on-durable**: one in-flight delta per session, rebased on
the same durable snapshot.

**What is NOT supported.**  Chaining two deltas: materialising delta₁ →
pseudo-Indexes, then computing delta₂ against that pseudo-Indexes, is not
implemented.  The differential tests exercise case (a) — rebuilding the
durable baseline after each step — which is correct but performs a full
re-extract per step.

**Independence of `effective_facts(durable, &empty_delta)`.**  An empty
delta applied to the durable indexes is the identity: the resulting `Loaded`
contains exactly the same facts as the durable snapshot.  This is verified
by `immutability_durable_set_unchanged_after_overlay` and
`effective_facts_empty_delta_is_identity`.

---

## 7. Minimal-ripple property test is a derivation-consistency tripwire

**What it does.**  The `minimal_ripple_*` tests in `tests/property.rs` assert
that every id in `delta.shadows` is a member of `file_owned(P) ∪ incident(P)`.
This verifies that the implementation does NOT shadow facts it was not supposed
to touch.

**What it does NOT prove.**  This test is a derivation-consistency tripwire,
not an independent minimality proof.  It checks that shadows are bounded by
the theoretical closure, but does not verify that the closure itself is
minimal.  Real minimality (the increment only re-resolves the smallest
necessary subset of edges) is a Phase-05 concern.
