# Stage-0 UNDERSTAND-axis coverage gate

Model-free structural kill-gate. Each arm's served context is checked for **physical containment** of the coupling-neighborhood definitions N(task) the changed code depends on, stratified by locality, swept over token budgets. Ground truth = an independent rust-analyzer LSIF oracle.

Coverage = covered facts / total facts (micro-averaged across tasks). Mean tokens = mean per-task served size for that arm at that budget.

## anyhow  (N=6 tasks)

Tasks: `6e8c000` Eliminate pointer->reference->pointer during downcast, `7fe62b5` Further simply backtrace conditional compilation, `efdb11a` Simplify `std_backtrace` conditional code, `a42fc2c` Remove `feature = "backtrace"` conditional code, `148c7ac` Resolve ptr_cast_constness pedantic clippy lint, `a14e2ca` Resolve manual_let_else pedantic clippy lint

N(task) fact locality mix (union over tasks): same_file=96 (32%), cross_file_same_crate=60 (20%), cross_crate=140 (47%)  | total facts=296

### same_file  (facts=96)

| budget | codedb | whole-file-grep | function-grep | seed-only |
|---|---|---|---|---|
| 1000 |  61.5% |  89.6% |  14.6% |  52.1% |
| 2000 |  76.0% |  89.6% |  21.9% |  52.1% |
| 4000 |  78.1% |  89.6% |  30.2% |  52.1% |
| 8000 |  78.1% |  89.6% |  30.2% |  52.1% |

### cross_file_same_crate  (facts=60)

| budget | codedb | whole-file-grep | function-grep | seed-only |
|---|---|---|---|---|
| 1000 |  13.3% |   1.7% |   0.0% |   1.7% |
| 2000 |  26.7% |   1.7% |   0.0% |   1.7% |
| 4000 |  26.7% |   1.7% |   5.0% |   1.7% |
| 8000 |  26.7% |   1.7% |   5.0% |   1.7% |

### cross_crate  (facts=140)

| budget | codedb | whole-file-grep | function-grep | seed-only |
|---|---|---|---|---|
| 1000 |   5.7% |   0.0% |   0.0% |   0.0% |
| 2000 |  10.7% |   0.0% |   0.0% |   0.0% |
| 4000 |  10.7% |   0.0% |   0.0% |   0.0% |
| 8000 |  10.7% |   0.0% |   0.0% |   0.0% |

### mean served tokens per arm

| budget | codedb | whole-file-grep | function-grep | seed-only |
|---|---|---|---|---|
| 1000 | 999 | 9098 | 1114 | 0 |
| 2000 | 1793 | 9098 | 1862 | 0 |
| 4000 | 2458 | 9098 | 3201 | 0 |
| 8000 | 3447 | 9980 | 3949 | 0 |

## ripgrep  (N=6 tasks)

Tasks: `c10f151` ignore: always include depth in errors, `43e2f08` ignore: fix parent gitignore matching across multiple roots, `79a23e0` ignore: use named fields in `Ignore`, `cb66736` core: bleat a DEBUG message when RIPGREP_CONFIG_PATH is not set, `0a88ccc` Fix compression tests in QEMU cross-compilation environments (#3248), `cd1f981` fix: derive `Default` when possible

N(task) fact locality mix (union over tasks): same_file=93 (30%), cross_file_same_crate=61 (20%), cross_crate=156 (50%)  | total facts=310

### same_file  (facts=93)

| budget | codedb | whole-file-grep | function-grep | seed-only |
|---|---|---|---|---|
| 1000 |  19.4% |  63.4% |   6.5% |  68.8% |
| 2000 |  43.0% |  63.4% |   9.7% |  68.8% |
| 4000 |  48.4% |  63.4% |  14.0% |  68.8% |
| 8000 |  54.8% |  63.4% |  38.7% |  68.8% |

### cross_file_same_crate  (facts=61)

| budget | codedb | whole-file-grep | function-grep | seed-only |
|---|---|---|---|---|
| 1000 |   3.3% |   0.0% |   0.0% |   0.0% |
| 2000 |   9.8% |   0.0% |   0.0% |   0.0% |
| 4000 |  31.1% |   0.0% |   0.0% |   0.0% |
| 8000 |  31.1% |   0.0% |   0.0% |   0.0% |

### cross_crate  (facts=156)

| budget | codedb | whole-file-grep | function-grep | seed-only |
|---|---|---|---|---|
| 1000 |   3.8% |   0.0% |   0.0% |   0.0% |
| 2000 |  10.9% |   0.0% |   0.0% |   0.0% |
| 4000 |  12.8% |   0.0% |   0.0% |   0.0% |
| 8000 |  12.8% |   0.0% |   0.0% |   0.0% |

### mean served tokens per arm

| budget | codedb | whole-file-grep | function-grep | seed-only |
|---|---|---|---|---|
| 1000 | 1000 | 41918 | 1172 | 0 |
| 2000 | 1998 | 41918 | 2234 | 0 |
| 4000 | 3554 | 41918 | 4289 | 0 |
| 8000 | 5808 | 43506 | 8327 | 0 |

## Headline reads

### anyhow

**(a) cross_file_same_crate coverage-per-token (the axis verdict):**

| budget | codedb cov | codedb tok | grep-file cov | grep-file tok | fn-grep cov | fn-grep tok |
|---|---|---|---|---|---|---|
| 1000 |  13.3% | 999 |   1.7% | 9098 |   0.0% | 1114 |
| 2000 |  26.7% | 1793 |   1.7% | 9098 |   0.0% | 1862 |
| 4000 |  26.7% | 2458 |   1.7% | 9098 |   5.0% | 3201 |
| 8000 |  26.7% | 3447 |   1.7% | 9980 |   5.0% | 3949 |

**(b) how often is coupling cross-file at all:** same_file=96 (32%), cross_file_same_crate=60 (20%), cross_crate=140 (47%). A real share of coupling is CROSS-boundary -> the graph has something to resolve.

**(c) cross_crate coverage (expected ~0):** codedb  10.7% at B=8000 over 140 facts — codedb indexes only the repo, so stdlib/registry defs are structurally out of reach. A real, stated limitation.

### ripgrep

**(a) cross_file_same_crate coverage-per-token (the axis verdict):**

| budget | codedb cov | codedb tok | grep-file cov | grep-file tok | fn-grep cov | fn-grep tok |
|---|---|---|---|---|---|---|
| 1000 |   3.3% | 1000 |   0.0% | 41918 |   0.0% | 1172 |
| 2000 |   9.8% | 1998 |   0.0% | 41918 |   0.0% | 2234 |
| 4000 |  31.1% | 3554 |   0.0% | 41918 |   0.0% | 4289 |
| 8000 |  31.1% | 5808 |   0.0% | 43506 |   0.0% | 8327 |

**(b) how often is coupling cross-file at all:** same_file=93 (30%), cross_file_same_crate=61 (20%), cross_crate=156 (50%). A real share of coupling is CROSS-boundary -> the graph has something to resolve.

**(c) cross_crate coverage (expected ~0):** codedb  12.8% at B=8000 over 156 facts — codedb indexes only the repo, so stdlib/registry defs are structurally out of reach. A real, stated limitation.

## Caveats

- **Small N.** ~6 tasks/repo; single-budget-per-point, budgets swept.
- **Oracle macro noise.** rust-analyzer macro expansion can attribute coupling facts to generated spans; a source of both false + missed facts in N(task).
- **cross_crate is uncoverable by construction** for every repo-only arm (codedb + both greps index only the repo); reported, not scored against codedb.
- **same_file favors whole-file-grep** structurally (dumping the file trivially contains same-file defs).
- codedb seeds from the commit-subject text (its real native content-grep serve path), identical task input to the grep arms.
