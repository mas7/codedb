# UNDERSTAND axis — Stage 0/1 behavioral experiment + axis-mapping correction (2026-07-07)

## TL;DR

This session built a from-scratch evaluation for what it *called* the "UNDERSTAND (b)"
axis and ran it hard. The honest outcome has two layers:

1. **Empirically:** codedb **delivers** the coupling neighborhood better than grep
   (model-free), but that advantage **does not convert** into a model *comprehending*
   better on a signature-recall test — robustly, even with memorization removed.
2. **On review of the plan:** the test targeted the wrong axis. The built inner-loop
   plan defines **UNDERSTAND (b) = `SymbolNote` ("what/why a symbol does") — a reserved
   BeliefKind that is UNBUILT, with no phase and no gate.** Coupling / dependencies /
   contracts are **IMPACT (c)** (P1 blast-radius + P2 EdgeContracts, *built*). So the
   Stage-1 negative does **not** falsify the plan's UNDERSTAND axis; it falsifies a
   self-invented comprehension probe that maps to no axis.

## What was built (all under `tools/understand/`, pure-Python, model-free generation)

- `understand_oracle.py` — an **independent** semantic oracle: parses `rust-analyzer`
  LSIF to compute the true coupling neighborhood `N(S)` of a change's symbols (calls +
  types it depends on), with locality (same_file / cross_file_same_crate / cross_crate).
  Not codedb's own graph.
- `coverage_gate.py` — **Stage 0**: per git-replay task, does each arm's packet
  physically *contain* the definitions in `N(S)`? Arms: codedb, whole-file-grep,
  function-grep, seed-only. Budget-swept, locality-stratified.
- `behavioral_gate.py` — **Stage 1**: auto-generates signature-recall MC questions from
  `N(S)` (gold = the real signature; all four choices declare the same name so the
  answer needs the *contract*, not name-matching), plus **anonymization** (rewrite repo
  symbols to opaque `Sym_xxxxxx` → kills memorization) and **matched-budget truncation**
  (cap grep arms to codedb's footprint → kills volume wins). Sealed model test-takers
  answer from one arm's packet only.

## Results

**Stage 0 (delivery / coverage) — codedb wins, model-free.**
On `cross_file_same_crate`, codedb's packet contains the dependency's definition
~27–31% of the time vs grep's ~0–2% (Stage-0 metadata metric), at fewer tokens. codedb
walks reference edges into files the change never lexically touches; grep can't.

**Stage 1 (comprehension) — codedb loses, robustly.**
Sealed Sonnet test-takers, cross_file stratum:

| run | codedb | function_grep | whole_file_grep | seed_only | none |
|---|---|---|---|---|---|
| anyhow (raw) | 0.846 | 0.960 | 0.962 | — | 0.731 |
| ripgrep (anonymized, budget-matched) | 0.800 | 0.900 | 0.933 | 0.967 | 0.667 |

- Anonymization **worked** (the no-context floor dropped: same_file `none` 0.40), so this
  is **not** a memorization artifact — and codedb still sits below every grep arm.
- `seed_only` (the changed code alone, **zero** retrieved definitions) scores highest.

**Mechanism:** a signature *leaks from usage*. `pointer.by_ref()` at a call site reveals
that `by_ref` takes `&self`, no args, returns a `Ref` — the model reconstructs the
signature without ever seeing the definition. codedb's delivered definition is redundant
for this question type, and its compact packet sometimes contains *less* usage than grep.

## The correction (why Stage 1 was the wrong test)

Per `docs/superpowers/plans/2026-07-01-inner-loop-implementation-plan.md`:

- **a LOCATE** = IntentAnchor (P4) — built + gate.
- **b UNDERSTAND** = `SymbolNote`, *"what/why a symbol does"* — **reserved type only, no
  phase, no deposit, no serve, no gate. Unbuilt.**
- **c IMPACT** = blast-radius (P1) + EdgeContracts (P2) — built + surfacing metric.

Signature-recall comprehension is neither. It probes what the model can already compute
(signatures, from usage). The plan's UNDERSTAND targets what the model *cannot* compute
from usage — the body-level "what/why" (invariants, side effects, ordering, gotchas).

## Design implication for a real UNDERSTAND (`SymbolNote`)

The Stage-1 lesson is the design constraint: **UNDERSTAND must deliver body-level "why"
that is NOT visible at call sites** — because signatures leak from usage but semantics do
not. Its gate must be **served-vs-cold** (does serving the note cut tokens-to-correct-edit
/ rework-turns / wrong edits), **not** a comprehension MC.

## Standing status of the axes

- **LOCATE (a): validated** — 10-repo cross-architecture, model-free (median 3.24× recall
  vs grep at fewer tokens). codedb is the better **retriever**.
- **IMPACT (c): built** (P1/P2), model-free surfacing metric fires; the definitive
  served-vs-cold gate is PendingModel (needs the real editor).
- **UNDERSTAND (b): open** — `SymbolNote` unbuilt, never validated or falsified.

## Harness note (bug caught mid-session)

Reusing a Workflow `scriptPath` did not pick up a new `args.runPath`; the run silently
loaded a stale anyhow bundle (330 prompts = anyhow's 66×5, and the failed qids were
anyhow symbols absent from the ripgrep bundle). Fix: bake paths into the script and guard
on record count + repo. The corrected ripgrep run is the one reported above.
