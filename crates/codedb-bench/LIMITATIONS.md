# `codedb-bench` — v1 Instrument Limitations & Assumptions

This file records deliberate scope decisions, approximations, and deferred concerns
for the v1 git-replay benchmark instrument. It is not a defect log; every item here
was a conscious design choice.

## Gate run is deferred

The instrument is code-complete and all 106 unit + integration tests pass. Executing
the real gate requires two external inputs that are not yet pinned:

1. **Benchmark Rust repository + commit window.** Methodology §3 leaves this as
   parameter `R`. Until a specific repo and SHA range are chosen and recorded, the
   gate run produces no reproducible result.

2. **A real `EditorModel` implementation.** The `EditorModel` trait (in
   `edit_stage.rs`) currently has only `MockEditor`, which returns a fixed patch
   without calling any language model. A real run requires an implementation that
   calls the target editor (or a local proxy) and can be held constant across arms.

Until both inputs are pinned, the gate evaluation must not be run for official
purposes; informal smoke runs against `MockEditor` are fine for harness validation.

## Tokenizer is `chars / 4` (approximation)

`tokens::count_tokens` re-exports `codedb_context::pack::est_tokens`, which uses
`ceil(bytes / 4)` as a fast token estimate. This approximation is applied
**identically** to both the baseline arm and the codedb arm, so any systematic
error cancels in the relative comparison. Fairness — not accuracy — is what matters
for the gate.

For a real gate run, the token estimator must either:
- Match the editor model's actual tokenizer (ideal), or
- Remain chars/4 for both arms (acceptable, since the ratio is what the gate tests).

Switching estimators between arms mid-run would invalidate the gate.

## Single-shot edit (no agentic iteration)

v1 models one round of context assembly followed by one edit attempt. The gate
measures recall and token efficiency for that single shot. Iterative / multi-round
agentic flows (where the model can request more context) are a v2+ concern.

## Symbol-recall ground truth: existing symbols only

The oracle (`ground_truth.rs`) builds symbol ground-truth from parent-tree symbols
that were **modified or deleted** by the commit under replay. Symbols that are
purely **added** (new definitions with no prior existence in the parent tree) are
credited to files only — they appear in `gt_files` but not `gt_symbols`. This is a
deliberate v1 simplification: added symbols have no parent-tree body to surface, so
requiring them in the context would be unfair.

File recall is unaffected; the file containing an addition is still in `gt_files`
and must be surfaced for full file recall credit.

## Baseline content is parent-tree bytes only

The baseline arm reads file content via `git show <parent>:<path>` (no worktree
checkout). Both arms therefore see identical parent-tree bytes, eliminating any
working-tree contamination. UTF-8-lossy decoding is applied uniformly.

## Commit classifier is heuristic

`replay::classify` uses message text, touched-file extensions, and leakage flags to
label tasks as `Clear`, `Vague`, or `Untyped`. The classifier is intentionally
conservative (unrecognised patterns become `Untyped`) to avoid over-filtering.
False negatives (clear commits labelled Vague) increase noise but do not bias the
gate direction.

## No network, no GPU, no async

The instrument is fully synchronous and offline. It calls into the local `codedb-*`
stack directly; no HTTP calls are made by the benchmark harness itself. The
`EditorModel` trait is the single integration point where a real implementation may
introduce network I/O.
