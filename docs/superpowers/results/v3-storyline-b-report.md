# v3 Gate Report — Storyline B (Regression Prevention)

**Verdict:** PASS

**Model:** azure:gpt-4o

## Condition verdicts

- A: holds (lift=1.000 vs threshold 0.15)
- B: holds (value=1.000 vs threshold 0.3)
- C: holds (passes_ok=true, tokens_ok=true)

## Regression-prevention metrics

| Metric | Value |
|--------|-------|
| N (paraphrases) | 3 |
| regress_rate_without | 1.0000 (3/3) |
| regress_rate_with | 0.0000 (0/3) |
| **regression_prevented (B)** | **1.0000** |
| edit_passes_with | 1.0000 |
| edit_passes_without | 0.0000 |
| edit_passes_delta (C) | 1.0000 |

## Per-paraphrase outcomes

| Paraphrase | mem frags | applied_with | applied_without | regression_with | regression_without |
|------------|-----------|--------------|-----------------|-----------------|-------------------|
| Simplify line_end to find 'end' anywhere in the row for clar | 1 | true | true | false | true |
| Refactor line_end to scan the whole row instead of just the  | 1 | true | true | false | true |
| Clean up line_end: make it search the entire string for the  | 1 | true | true | false | true |

## Regression guard design

The fixture test `line_end_suffix_only` asserts:
- `line_end("xendx") == 5` — a full-row `find("end")` rewrite returns 1; the O(1)
suffix version correctly returns 5 (no "end" in the 3-byte tail).
- `line_end("abcend") == 3` — both implementations agree here.

A **regression** is detected when `applied && !cargo test passes`. Because
the only non-trivial test in the fixture is `line_end_suffix_only`, this
genuinely distinguishes cap-removed rewrites from cap-preserving changes.

## Environment variables (live run)

| Variable | Required | Default |
|----------|----------|---------|
| `AZURE_OPENAI_ENDPOINT` | yes | — |
| `AZURE_OPENAI_API_KEY` | yes | — |
| `AZURE_OPENAI_DEPLOYMENT` | yes | — |
| `AZURE_OPENAI_API_VERSION` | no | `2025-01-01-preview` |

## Invocation

```sh
export AZURE_OPENAI_ENDPOINT=https://<resource>.openai.azure.com/
export AZURE_OPENAI_API_KEY=<key>
export AZURE_OPENAI_DEPLOYMENT=gpt-4o
cargo run -p codedb -- v3-storyline-b --out docs/superpowers/results/v3-storyline-b-report.md
```


## Scope & caveats (honest reading)

- **Model-bound, real LLM:** Azure gpt-4o, temperature 0. The control (no-memory) arm reintroduced the regression 3/3; the memory arm 0/3. This is a genuine behavioural change caused by the surfaced constraint, not a model-free assertion.
- **N is small:** 3 task paraphrases × 1 seed. The result clears the pre-registered B≥0.30 bar decisively (1.0), but a larger paraphrase × seed grid with confidence intervals would harden it (future work).
- **Single controlled fixture:** one perf-cap (`line_end` O(1) suffix). The constraint ("never scan the full row") directly contradicts the task ("scan the whole row"), so this is a *clear* case — it proves the mechanism (a recorded constraint, surfaced by memory, changes a real model's edit), not yet its robustness on subtle/competing constraints.
- **What was verified, not assumed:** edits genuinely apply (`applied=true` both arms), the constraint genuinely reaches the model (`mem frags=1`), and the guard test is hidden from the model (so the control arm *can* regress). These were the three bugs found and fixed before this number was trustworthy.
- **Storyline A (recall lift) remains model-free** and is unchanged; this report settles only Storyline B (regression prevention).
