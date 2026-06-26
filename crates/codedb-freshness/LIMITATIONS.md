# `codedb-freshness` — Known Limitations

## 1. Soundness depends on `VersionVector` completeness

The freshness guarantee is only as strong as the `VersionVector` recorded at fact
derivation time.  A `VersionVector` **must** record every `InputId` the derived fact
depends on, including every file a cross-file edge spans.

If any input is omitted, a change to that input is invisible to the classifier.
The fact will be classified `Current` even though it is out-of-date — a false
negative that violates the fail-closed invariant.

**Phase-02 responsibility**: when a cross-file edge is carried forward (e.g. a
call-site that depends on both the caller and callee file), the recorded vector
must include `InputId`s for all participating files.  The classifier itself is
sound given complete vectors; completeness is an obligation of the fact-producer.

## 2. Lineage gaps produce `Unknown` or `Conflicted` (over-blocking)

When the `Lineage` graph does not contain an ordering between two `VersionCoord`
values — because the supersession edge was never recorded, or two branches diverged
irreconcilably — the classifier returns `Unknown` or `Conflicted` rather than
guessing.

This is an intentional **over-block** (false positive): the fact is treated as
non-fresh when it may in practice be up-to-date.

- **Zero false negatives** is the hard requirement for the gate: a stale fact must
  never be served as fresh.
- **Over-blocking is a usability cost**, not a correctness violation.  Its rate is
  measurable and will be evaluated in Phase 05.

## 3. Tool-chain upgrades must be recorded via `add_tool_chain`

The `VersionCoord::Tool` variant tracks which version of the extractor and resolver
produced a derived fact.  When the tool chain is upgraded, the new tool coordinates
must be registered by calling `Lineage::add_tool_chain` with the ordered sequence
`[old_tool_coord, …, new_tool_coord]`.

If this supersession event is omitted, every fact produced by the old tool will
appear `Unknown` or `Stale` to the new tool's view — effectively invalidating the
entire derived-fact cache on upgrade, rather than only the facts whose inputs also
changed.

## 4. `AheadOfView` is a view-construction error

`Freshness::AheadOfView` means a stored fact's `VersionCoord` is strictly newer
than the coordinate the current view exposes for the same `InputId`.  This cannot
happen under normal operation: a fact is derived from inputs that exist in the
view at derivation time, so the fact's coord can never be ahead of that view.

The most likely causes are:

- An overlay fact was compared against a view that does not include the overlay
  layer it came from.
- A `ViewVector` was constructed for the wrong view epoch.

`AheadOfView` is surfaced loudly (it is a distinct `Freshness` variant, not
collapsed into `Unknown`) precisely so that view-construction bugs are visible
rather than silently absorbed as normal staleness.

## 5. `compare` / `leq` / `join` mutate `Lineage` (reachability memoization)

`Lineage::compare`, `lattice::leq`, and `lattice::join` all take `&mut Lineage`
because they memoize BFS reachability results.  This means:

- They are not `&self` and cannot be called concurrently on a shared `Lineage`
  without external synchronization.
- Callers must hold a `&mut Lineage` for the duration of a classification pass;
  the memoized state is retained across calls within the same pass for efficiency.
- Serializing a `Lineage` mid-pass and deserializing it in another thread will
  transfer memoized state, which is correct but may include stale cached entries if
  the lineage graph has been extended since the cache was populated.
