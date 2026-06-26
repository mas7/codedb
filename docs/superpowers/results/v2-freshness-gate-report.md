# FreshSim Gate Report

## Gate Metrics

| Metric | Value |
|--------|-------|
| Attempts | 200 |
| Genuinely Stale | 80 |
| Blocked | 80 |
| False Negatives | 0 |
| Over-Blocks | 0 |
| Catch Rate | 1.0000 |
| Over-Block Rate | 0.0000 |
| Eq Rate | 1.0000 |

> Non-vacuous: the run exercised genuinely-stale attempts; every one was caught (FN=0).

## Latency (ns)

| Percentile | Warm | Cold |
|-----------|------|------|
| p50 | 1708 | 6083 |
| p95 | 2042 | 7292 |
| p99 | 7875 | 8542 |

## Verdict

**Continue**

### Reasons
- (none — all criteria pass)

---

## Interpretation (v2 binding go/no-go)

This is v2's falsification test for the **exact-branch** claim: that
version-lattice freshness + the fail-closed write barrier catch **every**
stale-context write, fast enough to run online, with the incremental overlay
staying byte-equivalent to a full rebuild.

The `--steps 200` synthetic stream (40% packet-input edits, 40% off-input
edits, 20% no-edit controls) produced **80 genuinely-stale attempts** — graded
by an **engine-independent byte-diff labeller** that never calls the freshness
engine. The barrier **blocked all 80** and allowed all 120 fresh attempts:

- **Catch-rate = 1.0 (0 false negatives over 80 real stale attempts).** The
  pass is non-vacuous — there were genuinely-stale writes to miss, and none
  were missed.
- **Over-block-rate = 0.0.** No genuinely-fresh attempt was blocked. (The gate
  does *not* require zero over-blocks — over-blocking is a usability cost, not a
  safety failure — but this run had none.)
- **Warm p95 = ~2 µs ≪ 25 ms budget** (cold p95 ~7 µs). The gated freshness
  check (scoped-stamp + classify + barrier) is ~four orders of magnitude under
  budget; it is not the bottleneck. (Edit *ingestion* — `extract_into_overlay`'s
  re-resolve — is a separate, ungated cost; see the phase-02 minimal-ripple
  note.)
- **Eq-rate = 1.0.** The incremental overlay matched a full single-file rebuild
  on every one of the 200 steps.

**Decision:** the exact-branch claim holds under this experiment. **v3
(why-memory) is authorized.**

### Honest limits of this result
- The edit stream is **synthetic**, not a real IDE keystroke trace nor a
  git-replay edit stream (deferred). The fixture is small (4 files); the gate
  measures *correctness + per-check latency*, not ingestion throughput at scale.
- "Catch every stale write" is proven over **this** interleaving distribution.
  The barrier is fail-closed by construction (only an empty stale set under a
  consistent view yields `Allow`, with no override path), so the property is
  structural, not merely sampled — but a real-trace run remains future work.
- The latency budget is generously slack; if a future hub-file scope pushes the
  check toward the budget, the report must distinguish *exact-but-slow* from
  *exact-and-fast*. It does not here.
