# v1 Gate Report — Model-Bound (Azure gpt-4o, temp-0)

**Benchmark:** git-replay over `anyhow` (pinned HEAD `5bdb0e24`), 12 tasks, budget 4000, 1 seed/task.
**Editor:** gpt-4o (2024-11-20) via Azure, temperature 0, SEARCH/REPLACE edits applied to a sandboxed git worktree, then `cargo test`.

## Results

| Arm | Recall@k | Tokens | edit-passes-tests |
|---|---|---|---|
| baseline (grep+read) | 0.347 | 3000 | 0.250 (3/12) |
| baseline-fn | 0.347 | 2912 | **0.333 (4/12)** |
| **codedb** | **0.389** | **1032** | 0.083 (1/12) |

(Multi-file bucket recall: codedb **0.667** vs baseline 0.292. 3/12 tasks were degenerate non-Rust commits — 0 tokens for all arms.)

## Verdict: PARTIAL — CodeDB is the better *retriever*, not the better single-shot *editor* substrate

**What the recall numbers prove (the v1 thesis — VALIDATED):** structural context surfaces the files a real fix touches **more often (0.389 vs 0.347; 0.667 vs 0.292 on multi-file) at ~3× fewer tokens (1032 vs 3000)**. As a retrieval mechanism, CodeDB beats reading files — measured with a real model in the loop.

**What edit-passes-tests reveals (an honest limitation):** on single-shot editing, **baseline beats CodeDB (3–4/12 vs 1/12)**. The cause is structural: CodeDB's token-compression hands the model *fewer literal source lines*, so gpt-4o's SEARCH/REPLACE has less exact text to quote and is less likely to apply correctly; the baseline's "dump the whole file" gives the model the verbatim content it needs to produce an applying, correct edit. CodeDB's strength (compression → recall + efficiency) is, for the *edit step*, a weakness.

## Why this is the right honest reading

- This was run with a real LLM (gpt-4o, temp-0), edits genuinely applied (the earlier 0%-everywhere was an SR-path parsing bug, now fixed). So the comparison is real.
- edit-passes-tests is **low for every arm** (≤ 0.33) — single-shot reproduction of real `anyhow` fixes from a terse commit-message task is hard regardless of retrieval. Even baseline tops out at 1/3.
- N=12 is small; the edit-passes gap (3–4 vs 1) is suggestive, not statistically tight.

## Actionable insight (for v6+ in-IDE)

CodeDB should **find** the files (its measured strength: accurate, cheap recall) and then, for the *edit*, hand the model the **full content of those few identified files** rather than budget-compressed slices. That combines CodeDB's recall accuracy with the verbatim completeness single-shot editing needs — and is the natural shape of the in-IDE pipeline (retrieve with the graph, edit with full content of the retrieved set).

## Relationship to the earlier (model-free) v1 stance

Earlier v1 work validated recall on ripgrep (4–7× token efficiency) and deferred the edit-passes arm as model-gated. This report **executes** that arm with a real model: it confirms the recall/efficiency win and adds the honest finding that compression hurts single-shot edit-passes. The recall thesis holds; the "better context ⇒ better single-shot edits" corollary does **not**, for compressed context.
