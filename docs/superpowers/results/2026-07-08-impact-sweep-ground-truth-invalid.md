# IMPACT-axis sweep — the whole-commit-ripple ground truth is invalid (2026-07-08)

## What was run
A model-free, LOCATE-style IMPACT sweep (`codedb bench impact`, branch
`feat/impact-axis-validation`): seed the blast-radius frontier from a commit's
changed symbols (`gt_symbols`), predict the OTHER changed files (the "ripple" =
`gt_files \ seed_files`), compare **codedb upstream frontier** vs a
**grep-for-symbol-name** baseline via `blast_recall`, swept over 10 repos and
frontier depths {0,1,2}. Zero LLM.

## Result (and why it is NOT a verdict)

| repo | grep | codedb d0/d1/d2 | scored |
|---|---|---|---|
| anyhow | 0.14 | 0/0/0 | 59/80 |
| bytes | 0.36 | 0/0/0 | 34/60 |
| serde_json | 0.02 | 0/0/0 | 39/60 |
| itertools | 0.18 | 0/0/0 | 31/60 |
| hashbrown | 0.30 | 0/0/0 | 25/60 |
| httparse | 0.06 | 0/0/0 | 18/60 |
| syn | 0.10 | 0/0/0 | 41/60 |
| ripgrep | 0.19 | 0/0/0 | 21/40 |
| clap | 0.14 | 0/0/0 | 21/40 |
| tokio | 0.28 | 0/0.025/0.025 | 20/25 |

codedb is ~0.0 everywhere. **A dedicated root-cause (debugger) proved this is
NOT a harness bug** — it is a broken ground truth:

- **Path format is identical.** frontier `FileFact.path`, `seed_files`,
  `gt_files` (git diff), and grep are all byte-identical repo-relative paths
  (verified on a single-crate repo and a workspace). Seed-exclusion is correct.
- **codedb's 0.0 is correct by construction.** In every scored task the ripple
  (other changed files) is a `tests/*.rs` integration test or `build.rs` — code
  that reaches the library via **subprocess CLI invocation** or is a
  **compile-time script**, so there is genuinely **no Rust-level edge** from the
  rippled file into the changed symbol. A structural resolver correctly does not
  surface it. Loosening to depth 2 + Textual floor still yields 0 ripple-hits.
- **grep's >0 is a false positive.** Example (ripgrep task `b610d1cb`): changed
  symbol `WalkBuilder::build`, ripple = `tests/regression.rs`. grep matched the
  substring `build` inside string literals like `dir.create_dir("some_dir/build")`
  — 10 matches, none referencing `WalkBuilder::build`. grep credits the file on a
  bare-name collision, not on any dependency.

**Conclusion:** the whole-commit changed-file set is the wrong ground truth for
IMPACT. It structurally **penalizes** codedb (correct 0 on non-edges) and
**rewards** grep (substring collisions on common names). Both numbers are
artifacts; the sweep neither validates nor falsifies codedb's blast radius. This
is the IMPACT analogue of the UNDERSTAND strawman — the eval doesn't measure the
axis.

## The fair test (not yet built)
A ground truth that captures genuine structural dependency:

1. **Compiler-as-oracle (recommended).** Mutate the changed symbol's signature →
   `cargo build` → files that fail to compile = the *true* structural blast
   radius. Does codedb's upstream frontier predict them? Self-checking, model-free,
   scoped exactly to the compile-time edges the resolver models; integration-via-CLI
   tests correctly fall out of scope; grep's substring false-positives get exposed
   (a name-collision file won't compile-break). Bigger build (mutation + compile +
   error parse, slow per repo).
2. **Patch the current sweep (cheaper).** Restrict the ripple to source files
   (drop `tests/**` + `build.rs`) and change the grep baseline to match qualified
   references (not bare-name substrings). Faster, but still carries bundled-change
   noise.

## Status
The IMPACT eval CODE (blast_recall/ripple_files/frontier_files/impact_frontier/
namegrep baseline/contracts/aggregator/`bench impact`) is built, tested, and green
on `feat/impact-axis-validation` — it works; the *ground truth* fed to it was the
problem. Sweep outputs at `/tmp/impact-out/<repo>/`. No verdict issued on the IMPACT
axis pending a fair ground truth.
