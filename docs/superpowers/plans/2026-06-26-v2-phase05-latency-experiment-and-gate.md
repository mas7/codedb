# CodeDB v2 — Phase 05: Latency Experiment & Gate (settle with numbers) — Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: superpowers:subagent-driven-development. Checkbox steps, TDD. New crate `codedb-freshsim`. Git: `git -C /path/to/codedb` + ABSOLUTE paths in `git add`; inline `-m`. AGENTS.md per new crate if the hook requires. Lints: `#![forbid(unsafe_code)]`, no production `.unwrap()`, doc pub items, clippy `-D warnings`, fmt. NO `Instant::now()` is forbidden here (this crate MAY use wall-clock for latency measurement — it's the point; but keep the measured numbers out of any `FactId`/serialized-determinism path).

**Goal:** Decide the v2 bet with numbers. A **concurrent-edit simulator** interleaves buffer edits with packet-builds and write attempts; measure (1) **catch-rate** of `check_freshness_before_write` against an **engine-independent** byte-diff ground truth, (2) **freshness-path latency** (scoped-stamp + classify + barrier) at p50/p95/p99, (3) **incremental==full** equivalence across the stream. Apply the mechanical gate: **FN==0 (100% catch) AND p95<~25ms (warm) AND incremental_eq_full==100% → CONTINUE-to-v3, else OFFLINE-ONLY.** "Faster wrong answers are failed benchmarks": FN>0 is an automatic FAIL regardless of latency. Produce a numeric report + the single decision.

**Architecture:** New crate `codedb-freshsim` depending on all v2 crates (`codedb-view`, `codedb-overlay`, `codedb-freshness`, `codedb-barrier`) + `codedb-context`/`codedb-query`/`codedb-resolve`/`codedb-extract`/`codedb-store`. The gated latency is the **per-write-attempt check** (stamp+classify+barrier — cheap lattice ops over a packet's inputs), NOT the edit-ingestion (`extract_into_overlay`, which is phase-02's separate cost). The labeller is byte-diff based — it grades the engine against truth, never against `freshness`.

**Spec (authoritative — READ it):** `~/Herd/lini/.../v2-freshness-lattice/phase-05-latency-experiment-and-gate.md` + `00-benchmark-methodology.md` + phases 01–04.

**Scope guard (DEFERRED):** true multi-writer concurrency (v6+), real IDE keystroke streams (the simulator stands in), resolver/extractor speed tuning beyond clearing/missing the gate.

## File structure
```
~/Herd/codedb/crates/codedb-freshsim/{Cargo.toml, AGENTS.md, src/{lib.rs, ground_truth.rs, sim.rs, latency.rs, metrics.rs, gate.rs}, tests/gate.rs}
~/Herd/codedb/crates/codedb/src/main.rs   # + `codedb freshsim` subcommand (runs the gate, prints the report)
~/Herd/codedb/Cargo.toml                   # + member
docs/superpowers/results/v2-freshness-gate-report.md   # the numeric report (a RESULT artifact, written by the run)
```

---

## Task 0: Scaffold + the engine-independent ground-truth labeller (`ground_truth.rs`) — TDD
- [ ] Add member; deps (the v2 + v1 codedb crates + serde/serde_json); dev tempfile + proptest. `lib.rs` scaffolding. AGENTS.md if needed.
- [ ] `ground_truth.rs`: `pub struct WriteAttempt { pub packet_inputs: Vec<(RepoPath, Hash)> /* (path, content_hash) the packet used at build */, pub view_at_attempt: Vec<(RepoPath, Hash, /*tombstoned*/ bool)> /* the effective view's content per path at write time */ }`. `pub fn is_genuinely_stale(a: &WriteAttempt) -> bool`: TRUE iff some packet input `(p, h_built)` has, at attempt time, a DIFFERENT content hash than `h_built` for `p` in the view (or `p` is tombstoned). **Computed purely from recorded content hashes — never calls `freshness`/the engine.**
- [ ] Self-test (the grader must be proven before it grades): hand-built cases — input unchanged ⇒ fresh; input hash changed ⇒ stale; input tombstoned ⇒ stale; an edit to a NON-input path ⇒ fresh. Commit `chore+feat(freshsim): scaffold + engine-independent byte-diff ground-truth labeller (+ self-test)`.

## Task 1: The concurrent-edit simulator (`sim.rs`) — TDD
- [ ] `pub struct SimKnobs { pub edits_hit_packet_input_rate: f64, pub files_per_edit: usize, pub include_no_edit_control: bool, pub adversarial_tight_race: bool, pub seed: u64 }`. `pub struct SimEvent { pub decision: WriteDecision, pub label_stale: bool, pub latency: LatencySample, pub eq_ok: bool }`. `pub fn run_sim(initial_files: &[(String,String)], edit_stream: &[Edit], knobs: &SimKnobs) -> Vec<SimEvent>` (`Edit{ path, new_content: Option<String> /* None = delete */ }`):
  - Build the durable snapshot + `Indexes` (reuse the overlay/query helpers). For each step: (T0) build a context packet under the current effective view (via `context_for_task` or a hand-built packet carrying a `ResultViewHeader`); (T1) apply the step's edit(s) via `EditorOverlay.put` + `extract_into_overlay` → accumulate the overlay deltas + the `Lineage` from shadows + the new effective view; (T2) `check_freshness_before_write` on the OLD packet against the NEW view; record the decision, the **engine-independent** label (`is_genuinely_stale` from the recorded hashes), the latency sample (Task 2), and the equivalence flag (Task 3). A **no-edit control** step (no edit between T0 and T2) MUST always be labelled fresh.
  - Deterministic: a fixed `seed` + the LCG pattern (NO `Math.random`); same inputs → same event sequence (except the wall-clock latency numbers).
- [ ] Tests: a stream where an edit hits a packet input ⇒ that event's `label_stale == true` AND `decision` is `Block`; a no-edit control ⇒ `label_stale == false` AND `Allow`; an edit to a non-packet file ⇒ fresh + `Allow`. Commit `feat(freshsim): concurrent-edit simulator (build→edit→attempt, engine-independent labels)`.

## Task 2: Latency harness (`latency.rs`) — TDD
- [ ] `pub struct LatencySample { pub stamp_ns: u64, pub classify_ns: u64, pub barrier_ns: u64, pub total_ns: u64 }`. Instrument the per-write-attempt freshness path: time (a) scoped-`ViewStamp` compute over the packet inputs, (b) `freshness` classify over the packet facts (incl. lineage reachability), (c) barrier assembly — separately, summing to total. `pub fn percentiles(samples: &[u64]) -> Pcts { p50, p95, p99 }`. Support a **warm** pass (overlay/lineage memoized) and a **cold** pass; report both. A **scope-size sweep**: run with increasing packet-input counts (and a most-referenced "hub" file) and record p95 vs scope size.
- [ ] Tests: `percentiles` correct on a known sample set; a `LatencySample`'s `total_ns ≈ stamp+classify+barrier`; the harness produces non-zero decomposed timings on a real sim run. Commit `feat(freshsim): per-stage latency harness (stamp/classify/barrier, warm/cold, scope-size sweep)`.

## Task 3: Equivalence runner + metrics aggregation (`metrics.rs`) — TDD
- [ ] Equivalence: across the simulated edit stream, reuse Phase-02's `incremental_eq_full`-style check at every step — `eq_ok` per event; `incremental_eq_full_rate` = fraction true (gate wants 100%).
- [ ] `pub struct GateMetrics { pub n_attempts: usize, pub false_negatives: usize /* genuinely-stale got Allow */, pub over_blocks: usize /* genuinely-fresh got Block */, pub catch_rate: f64, pub over_block_rate: f64, pub latency_warm: Pcts, pub latency_cold: Pcts, pub eq_rate: f64, pub scope_sweep: Vec<(usize /*scope*/, u64 /*p95_ns*/)> }`. `pub fn aggregate(events: &[SimEvent]) -> GateMetrics`: `false_negatives` = count where `label_stale && decision==Allow`; `over_blocks` = `!label_stale && decision==Block`; percentiles from the latency samples; `eq_rate` from `eq_ok`.
- [ ] Tests: hand-built events → correct FN/over-block counts; a fabricated FN (stale+Allow) is counted. Commit `feat(freshsim): equivalence runner + gate metrics aggregation (FN/over-block/latency/eq)`.

## Task 4: The mechanical gate + run + report (`gate.rs` + CLI + tests) — TDD
- [ ] `pub enum GateVerdict { Continue, OfflineOnly }`. `pub struct GateConfig { pub p95_budget_ms: f64 /* 25.0 */ }`. `pub fn evaluate_gate(m: &GateMetrics, cfg: &GateConfig) -> (GateVerdict, Vec<String> /*reasons*/)`: `Continue` IFF `m.false_negatives == 0 && m.latency_warm.p95 < budget && m.eq_rate == 1.0`; else `OfflineOnly` with the failing reason(s). **FN>0 ⇒ OfflineOnly regardless of latency** (assert this asymmetry in code + a test).
- [ ] Gate tests: a metrics set with FN==0, p95<25ms, eq==100% ⇒ `Continue`; FN==1 (even with great latency) ⇒ `OfflineOnly`; p95>25ms ⇒ `OfflineOnly`; eq<100% ⇒ `OfflineOnly`. **No-edit control test:** every no-edit attempt is `Allow`. **Catch-rate test:** over a fuzzed stream, `false_negatives == 0` (print the offending interleaving if not). **Adversarial TOCTOU:** the tight-race knob still yields FN==0.
- [ ] CLI `codedb freshsim [--repo <path>|--synthetic] [--steps N] [--budget-ms 25] [--out <report.md>]`: run the sim over a fixture (synthetic edit stream) OR a real repo's git-replay edit stream (reuse `codedb-bench` replay if available, else synthetic), aggregate, evaluate the gate, and WRITE the report doc (gate verdict + the three numbers + latency decomposition + scope sweep + over-block + adversarial).
- [ ] Commit `feat(freshsim): mechanical v2 gate + codedb freshsim CLI (CONTINUE|OFFLINE-ONLY) + gate property tests`.

## Task 5: whole-crate check + RUN the gate + the report
- [ ] `cargo test --all` + clippy `-D warnings` + fmt clean.
- [ ] **RUN it:** `codedb freshsim --synthetic --steps <enough> --out docs/superpowers/results/v2-freshness-gate-report.md` (and, if feasible, on a small real repo). The report records the actual numbers (FN, p95 warm, eq-rate, over-block, scope sweep) + the mechanical verdict (CONTINUE or OFFLINE-ONLY). Commit `docs(results): v2 freshness gate report + decision (run output)`.

---

## Phase 05 Definition of Done
- [ ] Concurrent-edit simulator runs over a fixture (and optionally a real repo's git-replay) with the documented knobs.
- [ ] Engine-independent byte-diff ground-truth labeller, self-tested.
- [ ] Latency measured with per-stage decomposition + scope-size sweep (warm + cold).
- [ ] `incremental_eq_full` evaluated across the full stream (every intermediate state).
- [ ] Report with the three gate numbers + over-block + adversarial results.
- [ ] Mechanical gate: CONTINUE iff (FN==0 AND p95<25ms AND eq==100%), else OFFLINE-ONLY — with the decision recorded in numbers.
- [ ] `just check`-equivalent clean.

## Carried-forward notes
- The gated latency is the per-write CHECK (stamp+classify+barrier); the edit-ingestion (`extract_into_overlay` full re-resolve) is a SEPARATE cost — if a hub-file edit's INGESTION is too slow it's a usability note, not a gate failure (the gate is the check + catch + equivalence). The minimal-ripple optimization (phase-02 deferral) improves ingestion, not the gated number.
- If the gate is OFFLINE-ONLY due to latency on hub files, the report must distinguish "exact-but-slow" from "exact-and-fast"; any mitigation must NEVER reduce catch-rate.
- This is v2's falsification test for the exact-branch claim. PASS → v3 (why-memory) is authorized.
