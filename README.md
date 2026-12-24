# CodeDB

[![CI](https://github.com/mas7/codedb/actions/workflows/ci.yml/badge.svg)](https://github.com/mas7/codedb/actions/workflows/ci.yml)

A code database for AI coding agents, written in Rust. It reads a Rust repository, records its
symbols and how they relate (calls, imports, trait impls, test coverage), and answers "what does an
agent need to see for this task?" with a small packet of code instead of whole files.

This is a research project, so the results that went against CodeDB are listed next to the ones that
went for it.

## Results

**Finding the right files.** 10 open-source Rust repos (anyhow, serde_json, ripgrep, clap, tokio and
others), 25 to 80 real commits each. The commit message is the query; the files the commit changed
are the answer. No AI model is involved.

| Compared with | CodeDB finds | Repos won |
|---|---|---|
| grep, then read the files | 3.24x as many of the changed files (median) | 10 of 10 |
| grep, then read only the matching functions | 3.07x as many (median) | 10 of 10 |

It used 0.47x to 0.94x the tokens. How many of the changed files it finds varies
a lot by repo, from 20% on tokio to 85% on httparse. [Report](docs/superpowers/results/2026-07-06-locate-cross-architecture.md)

**Refusing edits based on old code.** In 200 generated edit steps, 80 were based on code that had
since changed. The write barrier blocked all 80 and none of the other 120. The check takes about
2 µs (p95). [Report](docs/superpowers/results/v2-freshness-gate-report.md)

**Remembering why code is the way it is.** On one small test project, gpt-4o was asked to rewrite a
function in a way that broke an earlier rule. It broke the rule 3 times out of 3 without the recorded
reason and 0 out of 3 with it. [Report](docs/superpowers/results/v3-storyline-b-report.md)

### What didn't work

- **One-shot edits got worse.** With CodeDB's compressed context, gpt-4o fixed 1 of 12 tasks; with
  whole files it fixed 3. When the model could read files and retry, CodeDB tied the best
  alternative at 3 of 6. [One-shot](docs/superpowers/results/v1-gate-report-model-bound.md),
  [multi-step](docs/superpowers/results/v1-gate-report-agentic.md)
- **The graph isn't why it finds more files.** That comes from how it picks starting points and packs
  code. Following relationships added no files in the test that checked this.
- **It didn't help a model understand code better.** Models answering questions about function
  signatures did better with grep's output.
  [Report](docs/superpowers/results/2026-07-07-understand-stage0-1-and-axis-correction.md)
- **The "what will this change break?" benchmark was invalid,** so there is no result for it.
  [Why](docs/superpowers/results/2026-07-08-impact-sweep-ground-truth-invalid.md)

The model tests are small (3 to 12 tasks, one run each), so read them as signs, not proof.

## Try it

Needs a stable Rust toolchain and git. It reads Rust code only.

```bash
git clone https://github.com/mas7/codedb.git && cd codedb
cargo build --release
alias codedb="$PWD/target/release/codedb"

codedb init /tmp/store
codedb extract /tmp/store --repo . --commit HEAD   # read the code
codedb resolve /tmp/store                          # link calls, imports and tests

# the code an agent needs for a task, within a token budget
codedb context /tmp/store --task "fix stale write barrier check" --budget 1500

# what relies on a function
codedb context /tmp/store --task "change publish" --symbol crate::commit::publish --frontier
codedb query callers /tmp/store --symbol crate::commit::publish
```

`codedb --help` lists the rest, including change history and the benchmarks.

## How it's built

| Crate | What it does |
|---|---|
| `codedb-store` | Stores facts by content hash, with snapshots and cleanup |
| `codedb-extract` | Reads Rust code with tree-sitter |
| `codedb-resolve` | Links calls, imports, trait impls and tests, each with a confidence level |
| `codedb-query` | Callers, callees, references, imports, tests for a symbol |
| `codedb-locate` | Picks where to start for a task |
| `codedb-context` | Follows links from there, ranks and packs the result into a token budget |
| `codedb-view`, `codedb-overlay` | Show unsaved edits on top of a snapshot |
| `codedb-freshness`, `codedb-barrier` | Detect facts that are out of date and block writes based on them |
| `codedb-memory` | Records changes, their reasons, and files that change together |
| `codedb-bench`, `codedb-freshsim` | The benchmarks above |
| `codedb` | The command line |

918 tests, including property tests. Run every check with `just check`. The design plans are in
[`docs/superpowers/plans`](docs/superpowers/plans).

## License

[MIT](LICENSE-MIT) or [Apache 2.0](LICENSE-APACHE), whichever you prefer.
