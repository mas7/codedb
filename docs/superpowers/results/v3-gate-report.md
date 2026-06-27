# v3 Gate Report — Storyline A

**Verdict:** PENDING (model-gated)

## Recall@k

| Arm | recall@k |
|-----|----------|
| with-memory | 1.0000 |
| without-memory | 0.0000 |
| schema_recall_lift (A) | 1.0000 |

## Condition verdicts

- A: holds (lift=1.000 vs threshold 0.15)
- B: model-gated (not run)
- C: unknown (B not run)

> **Note:** Condition B is model-gated and has not been run.
> The gate cannot issue a final Pass/Fail until the model-driven storyline B is executed.

## Ablation

Shows which component drives the lift. Co-change OFF (k_cc=0) removes co-change neighbours while keeping reason fragments; Reasons OFF (mem_budget=0) removes reason fragments while keeping co-change.

| Configuration | with-memory recall@k | without-memory recall@k | lift |
|---------------|----------------------|-------------------------|------|
| Full memory (baseline) | 1.0000 | 0.0000 | 1.0000 |
| Co-change OFF (k_cc=0) | 0.0000 | 0.0000 | 0.0000 |
| Reasons OFF (mem_budget=0) | 1.0000 | 0.0000 | 1.0000 |

**Interpretation:** Disabling co-change (k_cc=0) collapses the lift to zero; disabling reasons alone (mem_budget=0) leaves the lift intact. The lift is therefore attributable to co-change signalling, not reason fragments.

## Freshness & trace-rate

Freshness distribution across all change-facts in the fixture history (evaluated via `reason_still_applies`):

| Category | Count |
|----------|-------|
| Applies | 1 |
| Stale | 0 |
| Unknown | 0 |
| No reason recorded | 1 |

**Trace-rate:** 0.5000 (fraction of facts with rich provenance or a reason)

## Scope & caveats

- **MAX_DEPTH context:** The lift is measured under the shipped config with `MAX_DEPTH = 2` (codedb-context BFS expand horizon). `lift = 1.0` means co-change surfaces a coupling ~2 hops beyond the structural BFS horizon — `record` and `sql_keys` are connected only by a length->=3 `ModuleContains` path (lib.rs -> record.rs -> sql_keys.rs), plus the recorded co-change edge. This does NOT mean the file is graph-unreachable. If `MAX_DEPTH` were >=3 the structural arm could surface it independently and the lift would shrink.
- **n=1 fixture:** The result is a single controlled coupling measured on a synthetic fixture — real-history breadth and storyline B (regression prevention, model-gated) remain to fully settle the bet.
- **Binary presence test:** recall@k here degenerates to a binary presence test on a single file-pair (no relevance threshold). `1.0` = "the coupling surfaced," not graded precision over a ranked list.
