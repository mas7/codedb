# LOCATE Axis — Cross-Architecture Validation (2026-07-06)

**Claim under test:** codedb's structural LOCATE (native content-grep seeding +
symbol-granular packing) finds the files a real change touches better than
grep+read, across real-world Rust architectures. **Model-free** (recall/tokens
computed from the context packet vs the commit's changed files) — **zero LLM,
zero quota.** Native seeding (`CODEDB_NO_GREP_SEED=1`, no benchmark git-grep
crutch), mock editor, budget 8000.

## Result — 10 repos, every architecture

| Repo | Architecture / domain | N | codedb | base | **cd/base** | **cd/fn** | tok |
|---|---|---|---|---|---|---|---|
| anyhow | lib · errors | 80 | 0.625 | 0.362 | 1.73× | 1.34× | 0.47× |
| bytes | lib · buffers | 60 | 0.794 | 0.296 | 2.68× | 2.33× | 0.56× |
| serde_json | lib · JSON | 60 | 0.418 | 0.123 | 3.40× | 3.23× | 0.60× |
| itertools | lib · iterators | 60 | 0.730 | 0.275 | 2.65× | 2.41× | 0.85× |
| hashbrown | lib · hashing | 60 | 0.732 | 0.208 | 3.51× | 3.19× | 0.74× |
| httparse | lib · HTTP | 60 | 0.846 | 0.275 | 3.07× | 1.72× | 0.53× |
| syn | lib · macros (133 files) | 60 | 0.273 | 0.075 | 3.63× | 2.96× | 0.69× |
| ripgrep | **workspace + binary** · search | 40 | 0.506 | 0.165 | 3.06× | 3.18× | 0.94× |
| clap | **workspace** · CLI | 40 | 0.337 | 0.030 | 11.3× | 11.4× | 0.76× |
| tokio | **workspace** · async (789 files) | 25 | 0.204 | 0.005 | 40.8× | 7.56× | 0.60× |

**codedb beats plain baseline 10/10 (1.73×–40.8×) and the stronger function-grep
baseline 10/10 (1.34×–11.4×). Median lift 3.24× (base), 3.07× (fn). Token ratio
0.47×–0.94× (fewer tokens everywhere).**

## Stress tests (each attacks a way the edge could be a mirage)

- **A1 · generalization — PASS.** Holds across 3 architectures (single-crate lib,
  multi-crate workspace, binary), 10 domains, 17→789 files.
- **C3 · not-a-dump — PASS.** On anyhow, codedb recall is flat at 0.625 from budget
  8000 down to **1024 tokens**; the edge *grows* under squeeze (1.73×→1.99×). It is
  packing efficiency, not volume.
- **D1 · leakage — PASS.** Stripping task tokens that appear in the changed files
  (severing commit-message→content leakage): the *edge* survives (1.73×→1.77× on
  anyhow), even though **absolute** recall collapses ~5× for *all* arms (so the
  benchmark's absolute numbers are leakage-inflated; the relative edge is not).
- **B1 · attribution — the edge is seeding + packing, NOT the graph.** Depth 0/1/2/3
  all give identical 0.625 recall on anyhow; structural expansion adds tokens
  (2009→3131) and connection-surfacing (0→35) but **zero** file recall.

## Boundaries & honest notes

- The multi-crate **zero on lini** was **commit style, not architecture**: lini uses
  conventional/chore commits whose terms are ubiquitous or absent from the changed
  files, so the commit-message-as-query starves *every* arm. Path handling is
  correct (`baseline.rs:133` strips the `<rev>:` prefix; ground truth is
  repo-relative). Descriptive-commit workspaces (ripgrep/clap/tokio) work.
- **The edge is largest where the query is worst** — terse commits / big async
  workspaces → grep collapses (clap 0.030, tokio 0.005) while codedb survives.
- **Absolute recall varies** (0.20 tokio → 0.85 httparse): codedb finds a minority
  of changed files on hard/large repos, most on easy ones — always far more than grep.
- **Scope:** this validates the **LOCATE (a)** axis only, model-free. Edit-correctness
  (e CHANGE) and whether the graph helps the *edit* are separate, open axes.

## Reproduce

```sh
# per repo (native seeding, model-free):
CODEDB_NO_GREP_SEED=1 codedb bench run --repo <repo> --tasks 60 --editor mock --budget 8000 --out <dir>
# stress knobs: CODEDB_MAX_DEPTH=<n> (expansion depth), CODEDB_DEGRADE_TASK=1 (strip leaked tokens),
#               CODEDB_NO_CONTENT_GREP=1 (disable content-grep pass), --budget <n> (squeeze).
```
