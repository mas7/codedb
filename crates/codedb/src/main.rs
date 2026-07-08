//! CodeDB command-line interface.
#![cfg_attr(not(test), deny(clippy::unwrap_used))]
#![forbid(unsafe_code)]
mod feedback;
mod storyline_b;
mod understand_run;
use anyhow::Context;
use clap::{Parser, Subcommand, ValueEnum};
use codedb_barrier::barrier::{WriteDecision, WriteIntent};
use codedb_barrier::stale::StaleScope;
use codedb_bench::{
    edit_stage::{EditorModel, MockEditor},
    gate::{assert_preregistration_immutable, assert_split_honored, evaluate, GateConfig, Outcome},
    run::{repo_head_sha, run_benchmark, RunConfig},
    snapshot::build_parent_snapshot,
};
use codedb_context::context::context_for_task;
use codedb_context::packet::{
    ContextPacket, EdgeStep, PackedItem, SeedSource, SeedTrace, SliceMode, TaskRequest,
};
use codedb_freshness::{lineage::Lineage, vector::VersionCoord};
use codedb_freshsim::{
    gate::{evaluate_gate, render_report, GateConfig as FreshsimGateConfig},
    metrics::aggregate,
    sim::{Edit, SimKnobs, SimStep},
};
use codedb_memory::{
    belief_context::context_for_task_with_beliefs,
    belief_log::load_beliefs,
    change_fact::{Constraint, Reason, SuiteStatus, Verification},
    change_graph::{build_change_graph, persist_change_graph},
    cochange::CoChangeBackend,
    context_memory::context_for_task_with_memory,
    diff::parse_unified_diff,
    edges::Target,
    freshness_bridge::reason_still_applies,
    gate::{
        evaluate::{
            evaluate_v3_gate, GateConfig as V3GateConfig, GateInputs as V3GateInputs, V3Verdict,
        },
        longitudinal::{
            replay_storyline, replay_storyline_with_view, ReplayOutcome, ReplayTask,
            StorylineCommit,
        },
        metrics_v3::{
            freshness_distribution, schema_recall_lift as v3_schema_recall_lift, FreshnessDist,
        },
    },
    mechanical::compute_mechanical,
    queries::{
        changed_by::changed_by,
        co_changed_with::co_changed_with,
        lineage::lineage,
        untraced::{trace_rate, untraced_changes, Scope as MemScope},
    },
    record::{barrier_gate, ingest_observed_change, record_change_rich},
    store_log::read_change_log,
    view::load_memory_view,
};
use codedb_query::{
    index::Indexes,
    query::{callees, callers, imports, references, symbol_at, tests_for},
    result::{QueryOpts, Scope, SymbolRef},
};
use codedb_resolve::{resolve_snapshot, Confidence, EdgeKind, ResolveOpts};
use codedb_store::{gc, read_current, Hash, Manifest, ObjectStore, Snapshot};
use codedb_view::{
    effective::resolve as view_resolve,
    header::header_for,
    layer::{DurableSnapshot, EditorOverlay, WorktreeOverlay},
    version::RepoPath,
};
use std::path::PathBuf;
use std::process::Command as SysCommand;
use std::time::Duration;

#[derive(Parser)]
#[command(name = "codedb", version)]
struct Cli {
    #[command(subcommand)]
    cmd: Cmd,
}

#[derive(Subcommand)]
enum Cmd {
    /// Initialize an empty store directory.
    Init { store: PathBuf },
    /// Print the current root, commit, and segment/record counts.
    Status { store: PathBuf },
    /// Sweep objects not reachable from the current root.
    Gc { store: PathBuf },
    /// Extract a Rust repo at a commit into the store and publish a snapshot.
    Extract {
        /// The store directory.
        store: PathBuf,
        /// The repository to extract.
        #[arg(long)]
        repo: PathBuf,
        /// The git commit/ref to extract (e.g. `HEAD` or a SHA).
        #[arg(long)]
        commit: String,
    },
    /// Resolve edges from the current Phase-02 snapshot and publish a self-contained Phase-03 snapshot.
    Resolve {
        /// The store directory.
        store: PathBuf,
        /// Discard edges with confidence below Probable.
        #[arg(long)]
        strict: bool,
        /// Depth for TestsCovers transitive derivation.
        #[arg(long, default_value_t = 2)]
        test_depth: usize,
    },
    /// Query the current snapshot.
    Query {
        /// The kind of query to run.
        kind: QueryKind,
        /// The store directory.
        store: PathBuf,
        /// Source file path (used by symbol-at and imports).
        #[arg(long)]
        file: Option<String>,
        /// Byte offset within the file (used by symbol-at).
        #[arg(long)]
        byte: Option<u32>,
        /// Fully-qualified symbol name path (used by references, callers, callees, tests-for).
        #[arg(long)]
        symbol: Option<String>,
        /// Minimum confidence level to include in results.
        #[arg(long, default_value = "textual")]
        min_confidence: ConfidenceArg,
        /// Maximum number of results to return.
        #[arg(long, default_value_t = 1000)]
        limit: usize,
    },
    /// Build a context packet for a task (seed → expand → rank → pack).
    Context {
        /// The store directory.
        store: PathBuf,
        /// Free-text task description.
        #[arg(long)]
        task: String,
        /// Explicit symbol name paths to seed from (repeatable).
        #[arg(long = "symbol")]
        symbols: Vec<String>,
        /// Cursor position as `<file>:<byte>` (e.g. `src/lib.rs:42`).
        #[arg(long)]
        cursor: Option<String>,
        /// Maximum token budget for the packed context.
        #[arg(long, default_value_t = 4000)]
        budget: u32,
        /// Minimum edge confidence to traverse.
        #[arg(long, default_value = "probable")]
        min_confidence: ConfidenceArg,
        /// Disable memory augmentation; output is byte-identical to the v1 baseline.
        #[arg(long)]
        no_memory: bool,
        /// Serve beliefs from `<store>/beliefs` alongside the structural packet.
        #[arg(long)]
        beliefs: bool,
        /// Print the blast-radius frontier (inbound callers + outbound deps) for
        /// the seed symbol(s) as a readable report instead of the JSON packet.
        #[arg(long)]
        frontier: bool,
        /// Token sub-budget reserved for memory fragments (activates memory augmentation).
        /// If omitted and --no-memory is not set, falls back to the v1 path.
        #[arg(long)]
        mem_budget: Option<u32>,
        /// Maximum co-change neighbours per seed file (only used with --mem-budget).
        #[arg(long, default_value_t = 10)]
        cc_k: usize,
        /// Unix timestamp (seconds) for co-change decay evaluation.
        /// Never reads the wall clock; pass a real timestamp for non-zero decay.
        #[arg(long, default_value_t = 0)]
        now: i64,
    },
    /// Run or evaluate the Phase 06 git-replay benchmark.
    Bench {
        #[command(subcommand)]
        bench_cmd: BenchCmd,
    },
    /// Phase 07 gate evaluator: apply a frozen decision rule to a benchmark report.
    Gate {
        #[command(subcommand)]
        gate_cmd: GateCmd,
    },
    /// Run the v2 freshness simulator and evaluate the mechanical gate.
    Freshsim {
        /// Number of synthetic edit steps to generate.
        #[arg(long, default_value_t = 200)]
        steps: usize,
        /// Warm p95 latency budget in milliseconds.
        #[arg(long, default_value_t = 25.0)]
        budget_ms: f64,
        /// Write the Markdown gate report to this path (stdout if omitted).
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
    /// Record a change with agent narration (v3 write path through the v2 barrier).
    RecordChange {
        /// The store directory (must have a current Phase-03 snapshot).
        store: PathBuf,
        /// Path to the unified-diff file to record.
        #[arg(long)]
        diff: PathBuf,
        /// Human-readable description of why the change was made.
        #[arg(long)]
        intent: String,
        /// Zero or more convention constraints (repeatable: --constraint "no unwrap").
        #[arg(long = "constraint")]
        constraints: Vec<String>,
        /// Agent identifier string.
        #[arg(long)]
        agent: String,
        /// Session identifier string.
        #[arg(long)]
        session: String,
    },
    /// Ingest all commits in a git rev-range as observed change-facts (no barrier, no narration).
    IngestCommits {
        /// The store directory for the change log and blobs.
        store: PathBuf,
        /// The git repository to replay.
        #[arg(long)]
        repo: PathBuf,
        /// Git rev range to replay (e.g. `HEAD~5..HEAD`).
        #[arg(long)]
        rev_range: String,
    },
    /// Build the provenance change graph (ChangedBy/SupersededBy/CoChange) from the change log.
    BuildChangeGraph {
        /// The store directory containing the change log.
        store: PathBuf,
        /// Unix timestamp (seconds) used for decayed-weight evaluation and top-N ranking.
        #[arg(long)]
        now: i64,
    },

    // -----------------------------------------------------------------------
    // Phase-03 query commands (require a persisted change_graph.bin)
    // -----------------------------------------------------------------------
    /// Print the supersession chain for a symbol (newest→oldest, with reason freshness).
    ///
    /// Lineage is symbol-scoped in v3.  File-level lineage is deferred; see
    /// `codedb-memory/LIMITATIONS.md`.
    Lineage {
        /// The store directory (must have a persisted change_graph.bin).
        store: PathBuf,
        /// Symbol hash hex.
        #[arg(long)]
        symbol: String,
    },

    /// Print all changes that touched a symbol or file (newest first).
    ChangedBy {
        /// The store directory (must have a persisted change_graph.bin).
        store: PathBuf,
        /// Symbol hash hex (mutually exclusive with --file).
        #[arg(long, group = "target")]
        symbol: Option<String>,
        /// File hash hex (mutually exclusive with --symbol).
        #[arg(long, group = "target")]
        file: Option<String>,
    },

    /// Print co-change neighbors of a file, top-k decayed (advisory, Probable).
    CoChanged {
        /// The store directory (must have a persisted change_graph.bin).
        store: PathBuf,
        /// File hash hex.
        #[arg(long)]
        file: String,
        /// Maximum number of neighbors to return.
        #[arg(short, long, default_value_t = 10)]
        k: usize,
        /// Unix timestamp (seconds) for decay evaluation.
        #[arg(long)]
        now: i64,
    },

    /// Print observed changes without a recorded reason (untraced coverage).
    Untraced {
        /// The store directory (must have a persisted change_graph.bin).
        store: PathBuf,
        /// Limit to a specific file hash hex.
        #[arg(long, group = "scope")]
        file: Option<String>,
        /// Limit to a specific symbol hash hex.
        #[arg(long, group = "scope")]
        symbol: Option<String>,
        /// Print the trace rate summary.
        #[arg(long)]
        rate: bool,
    },

    /// Print whether the reason on a change is still current.
    ReasonApplies {
        /// The store directory (must have a persisted change_graph.bin).
        store: PathBuf,
        /// Change id hex (64-char BLAKE3).
        #[arg(long)]
        change: String,
    },
    /// Run the v3 longitudinal gate on Storyline A and emit a Markdown report.
    V3Gate {
        /// Write the Markdown gate report to this path (stdout if omitted).
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
    /// Run the v3 Storyline B regression-prevention experiment with Azure gpt-4o.
    ///
    /// Requires the environment variables:
    ///   AZURE_OPENAI_ENDPOINT, AZURE_OPENAI_API_KEY, AZURE_OPENAI_DEPLOYMENT
    V3StorylineB {
        /// schema_recall_lift from Storyline A (default: 1.0 from the merged gate).
        #[arg(long, default_value_t = 1.0)]
        schema_recall_lift: f64,
        /// cargo test timeout in seconds per arm per paraphrase.
        #[arg(long, default_value_t = 120)]
        timeout_secs: u64,
        /// Write the Markdown report to this path (stdout if omitted).
        #[arg(long)]
        out: Option<std::path::PathBuf>,
    },
    /// Demonstrate the closed inner loop: an R1 task deposits a `FailureFact`
    /// that warns a later task at the same site (deterministic, no model needed).
    DemoFeedback,
    /// Run the UNDERSTAND (b) served-vs-cold experiment (seeded mechanism demo).
    ///
    /// Runs the agentic editor twice per scenario — SERVED (structural SymbolNote
    /// for the edit's dependency in context) vs COLD (identical context, note
    /// withheld) — and produces a real UnderstandVerdict. `--editor azure` spends $.
    UnderstandServedVsCold {
        /// `mock` (deterministic wiring, no network) or `azure` (real run, spends $).
        #[arg(long, default_value = "mock")]
        editor: String,
        /// Agentic turn ceiling per arm (only used with `--editor azure`).
        #[arg(long, default_value_t = 6)]
        turns: u32,
        /// Number of gate scenarios to run (small by design — controls $).
        #[arg(long, default_value_t = 1)]
        gate_scenarios: usize,
        /// `cargo test` timeout in seconds per arm turn.
        #[arg(long, default_value_t = 180)]
        timeout_secs: u64,
        /// Path to the pre-registered `understand-gate-config.json`.
        #[arg(long)]
        gate_config: PathBuf,
        /// Write the Markdown report to this path (stdout if omitted).
        #[arg(long)]
        out: Option<PathBuf>,
    },
}

/// Phase 07 gate sub-commands.
#[derive(Subcommand)]
enum GateCmd {
    /// Evaluate a benchmark report against a pre-registered gate config.
    ///
    /// Runs the anti-gaming asserts first (split honoring + preregistration
    /// immutability).  Prints outcome and per-criterion reasons.
    /// Exits 0 for Pass, non-zero for Fail or Inconclusive (CI-usable).
    Eval {
        /// Path to the gate config JSON file.
        #[arg(long)]
        config: std::path::PathBuf,
        /// Path to the benchmark report JSON file.
        #[arg(long)]
        report: std::path::PathBuf,
    },
    /// Evaluate a P6 longitudinal report against a pre-registered P6 gate config.
    EvalP6 {
        /// Path to the P6 gate config JSON.
        #[arg(long)]
        config: std::path::PathBuf,
        /// Path to the `longitudinal_report.json`.
        #[arg(long)]
        report: std::path::PathBuf,
    },
}

/// Phase 06 benchmark sub-commands.
#[derive(Subcommand)]
enum BenchCmd {
    /// Run the benchmark against a repository and write results to --out.
    Run {
        /// The git repository to benchmark.
        #[arg(long)]
        repo: PathBuf,
        /// Maximum number of replay tasks to evaluate (`all` = no limit, capped at 10 000).
        #[arg(long, default_value = "20")]
        tasks: String,
        /// Token budget for the context arm and baseline arms.
        #[arg(long, default_value_t = 4000)]
        budget: u32,
        /// Editor model to use (`mock` = no-op patch, for smoke testing).
        #[arg(long, default_value = "mock")]
        editor: String,
        /// Output directory for `report.json` and `per_task.json`.
        #[arg(long, default_value = "bench-out")]
        out: PathBuf,
        /// Number of edit-stage seeds per (task, arm) pair (majority vote).
        #[arg(long, default_value_t = 1)]
        seeds: u32,
        /// `cargo test` timeout in seconds per seed.
        #[arg(long, default_value_t = 120)]
        test_timeout_secs: u64,
        /// Multi-step agentic editor turn ceiling (0 = single-shot). A SAFETY
        /// ceiling, not a fixed count: the loop ends early once tests pass or the
        /// model stalls, so the model decides when it is finished. Only effective
        /// with `--editor azure`.
        #[arg(long, default_value_t = 0)]
        agentic: u32,
        /// Path to a pre-registered `v1-gate-config.json`. When set, its BLAKE3
        /// hash is stamped into the report so `gate eval` admits it, and the run's
        /// `--budget` must match the config's `token_budget` (guards divergence).
        #[arg(long)]
        gate_config: Option<PathBuf>,
    },
    /// Run the model-free IMPACT-axis sweep (blast-radius frontier vs name-grep
    /// caller baseline) and write `impact_report.json` + a Markdown table.
    ///
    /// 100% model-free: structural graph + `git grep`, zero LLM, no editor. The
    /// depth lever (`--depths`) is a code lever exercised by the IMPACT arm, not
    /// an env var. Reuses the SAME git-replay task enumeration as `bench run`.
    Impact {
        /// The git repository to sweep.
        #[arg(long)]
        repo: PathBuf,
        /// Maximum number of replay tasks (`all` = no limit, capped at 10 000).
        #[arg(long, default_value = "20")]
        tasks: String,
        /// Comma-separated frontier depths to sweep (the code lever).
        #[arg(long, default_value = "0,1,2")]
        depths: String,
        /// Output directory for `impact_report.json` + `impact_table.md`.
        #[arg(long, default_value = "impact-out")]
        out: PathBuf,
    },
    /// Run the IMPACT contract gate against ONE real repo (half-apply isolation).
    ///
    /// Enumerates non-merge commits, derives edit-site `ChangeKind`s from the
    /// real unified diff via `compute_mechanical`, induces the break by
    /// half-applying only the seed-def hunks onto a scratch worktree, and grades
    /// the parent-served contract frontier against the broken-tree `cargo test`
    /// oracle.  Completely model-free.
    ImpactContracts {
        /// The git repository to evaluate.
        #[arg(long)]
        repo: PathBuf,
        /// Maximum number of non-merge commits to evaluate (`all` = no limit,
        /// capped at 10 000).
        #[arg(long, default_value = "all")]
        tasks: String,
        /// Per-commit `cargo test` wall-clock timeout in seconds.
        #[arg(long, default_value_t = 600)]
        test_timeout_secs: u64,
    },
    /// Run the P6 longitudinal served-vs-cold experiment and write results.
    Longitudinal {
        /// The git repository to replay.
        #[arg(long)]
        repo: PathBuf,
        /// Maximum touched-area windows.
        #[arg(long, default_value_t = 12)]
        max_windows: usize,
        /// Minimum positions per window.
        #[arg(long, default_value_t = 3)]
        min_window_len: usize,
        /// Token budget per arm per position.
        #[arg(long, default_value_t = 4000)]
        budget: u32,
        /// Belief sub-budget for the served arm (default: 15% of budget).
        #[arg(long)]
        mem_budget: Option<u32>,
        /// Edit-stage seeds per (position, arm).
        #[arg(long, default_value_t = 1)]
        seeds: u32,
        /// `cargo test` timeout in seconds.
        #[arg(long, default_value_t = 120)]
        test_timeout_secs: u64,
        /// Output directory for `longitudinal_report.json`.
        #[arg(long, default_value = "bench-out-p6")]
        out: PathBuf,
        /// Path to a pre-registered `p6-gate-config.json` (stamps its hash).
        #[arg(long)]
        gate_config: Option<PathBuf>,
    },
}

/// The kind of query to run.
#[derive(Clone, Debug, ValueEnum)]
enum QueryKind {
    /// Find the innermost symbol at a byte offset in a file.
    SymbolAt,
    /// Find all references to a symbol.
    References,
    /// Find all callers of a symbol.
    Callers,
    /// Find all callees of a symbol.
    Callees,
    /// Find all imports in a file.
    Imports,
    /// Find all tests covering a symbol.
    TestsFor,
}

/// Confidence level for CLI argument parsing.
#[derive(Clone, Debug, ValueEnum)]
enum ConfidenceArg {
    /// Only exact (fully resolved) matches.
    Exact,
    /// Probable and above.
    Probable,
    /// Syntactic and above.
    Syntactic,
    /// All matches including textual.
    Textual,
    /// Include unknown-confidence edges.
    Unknown,
}

impl From<ConfidenceArg> for Confidence {
    fn from(c: ConfidenceArg) -> Confidence {
        match c {
            ConfidenceArg::Exact => Confidence::Exact,
            ConfidenceArg::Probable => Confidence::Probable,
            ConfidenceArg::Syntactic => Confidence::Syntactic,
            ConfidenceArg::Textual => Confidence::Textual,
            ConfidenceArg::Unknown => Confidence::Unknown,
        }
    }
}

/// Generate a deterministic synthetic edit stream using a simple LCG.
///
/// Step pattern (by index mod 5):
/// - 0, 1 → edit a packet-input file (src/a.rs, src/b.rs, or src/c.rs)
/// - 2, 3 → edit a non-input file (src/lib.rs)
/// - 4    → no-edit control (edit = None)
fn gen_steps(n: usize, seed: u64) -> Vec<SimStep> {
    let input_files = ["src/a.rs", "src/b.rs", "src/c.rs"];
    let mut steps = Vec::with_capacity(n);
    let mut rng = seed;
    for i in 0..n {
        // LCG with Knuth constants.
        rng = rng
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);

        let kind = i % 5;
        let packet_file = input_files[((rng >> 33) as usize) % input_files.len()];

        let edit = match kind {
            0 | 1 => Some(Edit {
                path: packet_file.to_owned(),
                new_content: Some(format!("pub fn alpha_v{i}() -> u32 {{ {i} }}\n")),
            }),
            2 | 3 => Some(Edit {
                path: "src/lib.rs".to_owned(),
                new_content: Some(format!("pub mod a;\npub mod b;\npub mod c;\n// v{i}\n")),
            }),
            _ => None,
        };

        steps.push(SimStep {
            packet_input_paths: vec![packet_file.to_owned()],
            edit,
        });
    }
    steps
}

/// Resolve a `--symbol <hex>` or `--file <hex>` CLI argument pair into a [`Target`].
///
/// Exactly one of the two must be `Some`; the other must be `None`.  Returns an
/// error if neither or both are provided (clap enforces this via an arg group,
/// but we handle it defensively here too).
fn parse_target(symbol: Option<&str>, file: Option<&str>) -> anyhow::Result<Target> {
    match (symbol, file) {
        (Some(s), None) => {
            let h = Hash::from_hex(s).with_context(|| format!("invalid --symbol hex: {s}"))?;
            Ok(Target::Symbol(h))
        }
        (None, Some(f)) => {
            let h = Hash::from_hex(f).with_context(|| format!("invalid --file hex: {f}"))?;
            Ok(Target::File(h))
        }
        _ => anyhow::bail!("exactly one of --symbol or --file must be provided"),
    }
}

fn main() -> anyhow::Result<()> {
    match Cli::parse().cmd {
        Cmd::Init { store } => {
            ObjectStore::open(&store).with_context(|| format!("init {}", store.display()))?;
            println!("initialized codedb store at {}", store.display());
        }
        Cmd::DemoFeedback => {
            feedback::run_demo()?;
        }
        Cmd::Status { store } => {
            let os = ObjectStore::open(&store)?;
            match read_current(&store) {
                Err(_) => println!("no snapshot yet (empty store at {})", store.display()),
                Ok(root) => {
                    let man = Manifest::decode(&os.get(root)?)?;
                    let snap = Snapshot::new(&os, man.clone());
                    println!("root:    {root}");
                    println!(
                        "commit:  {} (dirty={})",
                        man.source.git_commit, man.source.git_dirty
                    );
                    println!(
                        "segments:{} records:{}",
                        man.fact_segments.len(),
                        snap.record_count()
                    );
                }
            }
        }
        Cmd::Gc { store } => {
            let os = ObjectStore::open(&store)?;
            let roots = read_current(&store).map(|r| vec![r]).unwrap_or_default();
            let stats = gc(&os, &store, &roots)?;
            println!("gc: kept {} swept {}", stats.kept, stats.swept);
        }
        Cmd::Extract {
            store,
            repo,
            commit,
        } => {
            let (root, stats) = codedb_extract::extract_commit(&repo, &commit, &store)
                .with_context(|| format!("extract {} @ {}", repo.display(), commit))?;
            println!("extracted snapshot {root}");
            println!(
                "files:{} symbols:{} ranges:{} imports:{} refs:{}",
                stats.files, stats.symbols, stats.ranges, stats.imports, stats.refs
            );
        }
        Cmd::Resolve {
            store,
            strict,
            test_depth,
        } => {
            let (root, stats) = resolve_snapshot(&store, ResolveOpts { strict, test_depth })
                .with_context(|| format!("resolve {}", store.display()))?;
            println!("resolved snapshot {root}");
            for line in stats.summary_lines() {
                println!("{line}");
            }
        }
        Cmd::Query {
            kind,
            store,
            file,
            byte,
            symbol,
            min_confidence,
            limit,
        } => {
            let os = ObjectStore::open(&store)
                .with_context(|| format!("open store {}", store.display()))?;
            let root = read_current(&store)
                .with_context(|| format!("read current snapshot in {}", store.display()))?;
            let ix = Indexes::build(&os, root).with_context(|| "build indexes")?;

            let opts = QueryOpts {
                confidence_floor: min_confidence.into(),
                limit,
                scope: Scope::WholeRepo,
            };

            let json = match kind {
                QueryKind::SymbolAt => {
                    let f = file
                        .as_deref()
                        .ok_or_else(|| anyhow::anyhow!("--file is required for symbol-at"))?;
                    let b =
                        byte.ok_or_else(|| anyhow::anyhow!("--byte is required for symbol-at"))?;
                    let result = symbol_at(&ix, f, b);
                    serde_json::to_string_pretty(&result)?
                }
                QueryKind::References => {
                    let sym = symbol_ref_from_arg(&symbol)?;
                    let result = references(&ix, &sym, &opts);
                    serde_json::to_string_pretty(&result)?
                }
                QueryKind::Callers => {
                    let sym = symbol_ref_from_arg(&symbol)?;
                    let result = callers(&ix, &sym, &opts);
                    serde_json::to_string_pretty(&result)?
                }
                QueryKind::Callees => {
                    let sym = symbol_ref_from_arg(&symbol)?;
                    let result = callees(&ix, &sym, &opts);
                    serde_json::to_string_pretty(&result)?
                }
                QueryKind::Imports => {
                    let f = file
                        .as_deref()
                        .ok_or_else(|| anyhow::anyhow!("--file is required for imports"))?;
                    let result = imports(&ix, f, &opts);
                    serde_json::to_string_pretty(&result)?
                }
                QueryKind::TestsFor => {
                    let sym = symbol_ref_from_arg(&symbol)?;
                    let result = tests_for(&ix, &sym, &opts);
                    serde_json::to_string_pretty(&result)?
                }
            };

            println!("{json}");
        }
        Cmd::Bench { bench_cmd } => match bench_cmd {
            BenchCmd::Run {
                repo,
                tasks,
                budget,
                editor,
                out,
                seeds,
                test_timeout_secs,
                agentic,
                gate_config,
            } => {
                // Parse --tasks: "all" → 10_000, otherwise parse as usize.
                let max_tasks: usize = if tasks.eq_ignore_ascii_case("all") {
                    10_000
                } else {
                    tasks.parse::<usize>().with_context(|| {
                        format!("--tasks must be a number or 'all', got '{tasks}'")
                    })?
                };

                // Pre-registration: if a gate config is given, load it, enforce the
                // held-out/gate split, and stamp its hash into the report so the run
                // is admissible to `gate eval`. The run budget must match the pinned
                // token_budget so the report can't diverge from what was registered.
                #[allow(clippy::type_complexity)]
                let (gate_config_hash, gate_task_ids): (
                    Option<String>,
                    Option<std::collections::BTreeSet<String>>,
                ) = match &gate_config {
                    None => (None, None),
                    Some(path) => {
                        let bytes = std::fs::read(path)
                            .with_context(|| format!("reading --gate-config {}", path.display()))?;
                        let gc: GateConfig = serde_json::from_slice(&bytes)
                            .with_context(|| format!("parsing --gate-config {}", path.display()))?;
                        assert_split_honored(&gc)
                            .map_err(|e| anyhow::anyhow!("--gate-config split invalid: {e}"))?;
                        if gc.token_budget != budget {
                            anyhow::bail!(
                                "--budget {budget} does not match gate config token_budget {}",
                                gc.token_budget
                            );
                        }
                        (
                            Some(codedb_bench::gate::config_hash(&gc).to_string()),
                            Some(gc.gate_task_ids.clone()),
                        )
                    }
                };

                let cfg = RunConfig {
                    repo: repo.clone(),
                    max_tasks,
                    budget,
                    seeds,
                    test_timeout: Duration::from_secs(test_timeout_secs),
                    gate_config_hash,
                    gate_task_ids,
                };

                // Resolve editor + run. `&azure_editor` is borrowed only inside the
                // arm that initialises it (keeps the borrow checker happy); the
                // agentic loop is engaged only for `--editor azure --agentic N`.
                use codedb_bench::edit_stage::EditorModel as _;
                let mock_editor;
                let azure_editor;
                let (report, editor_id) = match editor.as_str() {
                    "mock" => {
                        mock_editor = MockEditor::returning("");
                        if agentic > 0 {
                            eprintln!("note: --agentic is ignored for --editor mock");
                        }
                        let r =
                            run_benchmark(&cfg, &mock_editor, None, &out).with_context(|| {
                                format!("bench run failed for repo {}", repo.display())
                            })?;
                        (r, mock_editor.id())
                    }
                    "azure" => {
                        azure_editor = codedb_bench::azure_editor::AzureOpenAiEditor::from_env()
                            .map_err(|e| anyhow::anyhow!("--editor azure: {e}"))?;
                        let ag = if agentic > 0 {
                            Some((&azure_editor, agentic))
                        } else {
                            None
                        };
                        let r =
                            run_benchmark(&cfg, &azure_editor, ag, &out).with_context(|| {
                                format!("bench run failed for repo {}", repo.display())
                            })?;
                        (r, azure_editor.id())
                    }
                    other => {
                        anyhow::bail!("unknown --editor '{}' (supported: mock, azure)", other);
                    }
                };

                // Print run pins.
                let head = repo_head_sha(&repo);
                println!(
                    "repo HEAD:  {}",
                    if head.is_empty() { "(unknown)" } else { &head }
                );
                println!("budget:     {budget}");
                println!("max_tasks:  {max_tasks}");
                println!("seeds:      {seeds}");
                println!("editor:     {editor_id}");
                println!();

                // Print the table.
                println!("{}", codedb_bench::report::render_table(&report));
                println!("report written to: {}", out.display());
            }
            BenchCmd::Impact {
                repo,
                tasks,
                depths,
                out,
            } => {
                use codedb_bench::impact_report::write_impact_json;
                use codedb_bench::sweep_impact::{
                    render_impact_table, run_impact_sweep, ImpactSweepConfig,
                };

                // Parse --tasks: "all" → 10_000, otherwise a usize.
                let max_tasks: usize = if tasks.eq_ignore_ascii_case("all") {
                    10_000
                } else {
                    tasks.parse::<usize>().with_context(|| {
                        format!("--tasks must be a number or 'all', got '{tasks}'")
                    })?
                };

                // Parse --depths: comma-separated u32 list.
                let depths: Vec<u32> = depths
                    .split(',')
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(|s| {
                        s.parse::<u32>()
                            .with_context(|| format!("--depths entry '{s}' is not a u32"))
                    })
                    .collect::<anyhow::Result<Vec<u32>>>()?;
                anyhow::ensure!(!depths.is_empty(), "--depths must list at least one depth");

                let cfg = ImpactSweepConfig::new(repo.clone(), max_tasks, depths);
                let result = run_impact_sweep(&cfg)
                    .with_context(|| format!("impact sweep failed for {}", repo.display()))?;

                // Persist impact_report.json (+ impact_per_task.json) and the table.
                write_impact_json(&result.report, &out)
                    .with_context(|| format!("write impact report to {}", out.display()))?;
                let table = render_impact_table(std::slice::from_ref(&result));
                std::fs::create_dir_all(&out)
                    .with_context(|| format!("create out dir {}", out.display()))?;
                std::fs::write(out.join("impact_table.md"), &table)
                    .with_context(|| format!("write impact_table.md to {}", out.display()))?;

                let head = repo_head_sha(&repo);
                println!(
                    "repo HEAD:  {}",
                    if head.is_empty() { "(unknown)" } else { &head }
                );
                println!("max_tasks:  {max_tasks}");
                println!("depths:     {:?}", cfg.depths);
                println!(
                    "scored:     {}/{} tasks had a non-empty ripple",
                    result.n_scored, result.n_total
                );
                println!();
                print!("{table}");
                println!("report written to: {}", out.display());
            }
            BenchCmd::ImpactContracts {
                repo,
                tasks,
                test_timeout_secs,
            } => {
                use std::time::Duration;

                use codedb_bench::contract_gate::FrontierVerdict;
                use codedb_bench::contract_gate_real::run_real_repo;

                // Parse --tasks: "all" → 10_000, otherwise a usize.
                let max_tasks: usize = if tasks.eq_ignore_ascii_case("all") {
                    10_000
                } else {
                    tasks.parse::<usize>().with_context(|| {
                        format!("--tasks must be a number or 'all', got '{tasks}'")
                    })?
                };

                let timeout = Duration::from_secs(test_timeout_secs);
                let report = run_real_repo(&repo, max_tasks, timeout).with_context(|| {
                    format!("impact-contracts run failed for {}", repo.display())
                })?;

                // Compute pooled precision/recall for the summary line.
                let precision = report.pooled_score.preserved_precision();
                let recall = report.pooled_score.renegotiated_recall();

                println!("repo HEAD:  {}", repo_head_sha(&repo));
                println!(
                    "measurable: {}/{} commits (rest Inconclusive: body-only/compile-fail/no-break)",
                    report.measurable, report.total_commits,
                );
                println!(
                    "preserved_precision: {:.4}  (safe={} violations={})",
                    precision,
                    report.pooled_score.preserved_safe,
                    report.pooled_score.preserved_violations,
                );
                println!(
                    "renegotiated_recall: {:.4}  (caught={}/{})",
                    recall,
                    report.pooled_score.renegotiated_caught,
                    report.pooled_score.actual_breaks,
                );
                println!("n_breaks:           {}", report.pooled_score.actual_breaks,);
                println!("verdict:            {:?}", report.verdict);

                // Exit codes: 0 = Continue, 1 = OfflineOnly (fail), 3 = Inconclusive.
                match report.verdict {
                    FrontierVerdict::Continue => {}
                    FrontierVerdict::Inconclusive => std::process::exit(3),
                    FrontierVerdict::OfflineOnly => std::process::exit(1),
                }
            }
            BenchCmd::Longitudinal {
                repo,
                max_windows,
                min_window_len,
                budget,
                mem_budget,
                seeds,
                test_timeout_secs,
                out,
                gate_config,
            } => {
                use codedb_bench::gate_p6::{
                    assert_p6_split_honored, p6_config_hash, P6GateConfig,
                };
                use codedb_bench::longitudinal::{
                    render_longitudinal_table, run_longitudinal, LongitudinalConfig,
                };

                let (gate_config_hash, gate_window_ids): (
                    Option<String>,
                    Option<std::collections::BTreeSet<String>>,
                ) = match &gate_config {
                    None => (None, None),
                    Some(path) => {
                        let bytes = std::fs::read(path)
                            .with_context(|| format!("reading --gate-config {}", path.display()))?;
                        let gc: P6GateConfig = serde_json::from_slice(&bytes)
                            .with_context(|| format!("parsing --gate-config {}", path.display()))?;
                        assert_p6_split_honored(&gc)
                            .map_err(|e| anyhow::anyhow!("--gate-config split invalid: {e}"))?;
                        if gc.token_budget != budget {
                            anyhow::bail!(
                                "--budget {budget} != gate config token_budget {}",
                                gc.token_budget
                            );
                        }
                        (
                            Some(p6_config_hash(&gc).to_string()),
                            Some(gc.gate_window_ids.clone()),
                        )
                    }
                };

                let cfg = LongitudinalConfig {
                    repo: repo.clone(),
                    max_windows,
                    min_window_len,
                    budget,
                    mem_budget: mem_budget.or(Some(budget.saturating_mul(15) / 100)),
                    seeds,
                    test_timeout: Duration::from_secs(test_timeout_secs),
                    gate_config_hash,
                    gate_window_ids,
                };

                let mock = MockEditor::returning("");
                let report = run_longitudinal(&cfg, &mock, &out)
                    .with_context(|| format!("bench longitudinal failed for {}", repo.display()))?;
                println!("{}", render_longitudinal_table(&report));
                println!("longitudinal report written to: {}", out.display());
            }
        },
        Cmd::Gate { gate_cmd } => match gate_cmd {
            GateCmd::Eval { config, report } => {
                let config_bytes = std::fs::read(&config)
                    .with_context(|| format!("read gate config {}", config.display()))?;
                let gate_config: GateConfig = serde_json::from_slice(&config_bytes)
                    .with_context(|| "parse gate config JSON")?;

                let report_bytes = std::fs::read(&report)
                    .with_context(|| format!("read report {}", report.display()))?;
                let bench_report: codedb_bench::report::Report =
                    serde_json::from_slice(&report_bytes).with_context(|| "parse report JSON")?;

                // Anti-gaming asserts — a failure voids the run.
                if let Err(e) = assert_split_honored(&gate_config) {
                    eprintln!("VOIDED RUN: split check failed: {e}");
                    std::process::exit(2);
                }
                if let Err(e) = assert_preregistration_immutable(&gate_config, &bench_report) {
                    eprintln!("VOIDED RUN: preregistration immutability check failed: {e}");
                    std::process::exit(2);
                }

                let decision = evaluate(&gate_config, &bench_report);
                println!("Outcome: {:?}", decision.outcome);
                for reason in &decision.reasons {
                    println!("  {reason}");
                }

                match decision.outcome {
                    Outcome::Pass => std::process::exit(0),
                    _ => std::process::exit(1),
                }
            }
            GateCmd::EvalP6 { config, report } => {
                use codedb_bench::gate_p6::{
                    assert_p6_preregistration_immutable, assert_p6_split_honored, evaluate_p6,
                    P6GateConfig, P6Verdict,
                };
                let cfg: P6GateConfig = serde_json::from_slice(
                    &std::fs::read(&config)
                        .with_context(|| format!("read {}", config.display()))?,
                )
                .with_context(|| "parse P6 gate config JSON")?;
                let rep: codedb_bench::longitudinal::LongitudinalReport = serde_json::from_slice(
                    &std::fs::read(&report)
                        .with_context(|| format!("read {}", report.display()))?,
                )
                .with_context(|| "parse longitudinal report JSON")?;

                if let Err(e) = assert_p6_split_honored(&cfg) {
                    eprintln!("VOIDED RUN: split check failed: {e}");
                    std::process::exit(2);
                }
                if let Err(e) = assert_p6_preregistration_immutable(&cfg, &rep) {
                    eprintln!("VOIDED RUN: preregistration immutability check failed: {e}");
                    std::process::exit(2);
                }
                let verdict = evaluate_p6(&cfg, &rep);
                println!("P6 Verdict: {verdict:?}");
                match verdict {
                    P6Verdict::Pass => std::process::exit(0),
                    P6Verdict::PendingModel(_) => std::process::exit(3),
                    P6Verdict::Fail(_) | P6Verdict::Inconclusive(_) => std::process::exit(1),
                }
            }
        },
        Cmd::Freshsim {
            steps,
            budget_ms,
            out,
        } => {
            let initial_files = vec![
                (
                    "src/lib.rs".to_owned(),
                    "pub mod a;\npub mod b;\npub mod c;\n".to_owned(),
                ),
                (
                    "src/a.rs".to_owned(),
                    "pub fn alpha() -> u32 { 1 }\n".to_owned(),
                ),
                (
                    "src/b.rs".to_owned(),
                    "pub fn beta() -> u32 { 2 }\n".to_owned(),
                ),
                (
                    "src/c.rs".to_owned(),
                    "pub fn gamma() -> u32 { 3 }\n".to_owned(),
                ),
            ];

            let sim_steps = gen_steps(steps, 42);
            let knobs = SimKnobs {
                seed: 42,
                ..SimKnobs::default()
            };
            let events = codedb_freshsim::sim::run_sim(&initial_files, &sim_steps, &knobs);
            let metrics = aggregate(&events);
            let cfg = FreshsimGateConfig {
                p95_budget_ms: budget_ms,
            };
            let (verdict, reasons) = evaluate_gate(&metrics, &cfg);
            let report = render_report(&metrics, &verdict, &reasons);

            match &out {
                Some(path) => {
                    std::fs::write(path, &report)
                        .with_context(|| format!("write report to {}", path.display()))?;
                    eprintln!("report written to {}", path.display());
                }
                None => print!("{report}"),
            }

            // Exit non-zero on gate failure so CI can catch it.
            if verdict != codedb_freshsim::gate::GateVerdict::Continue {
                std::process::exit(1);
            }
        }
        Cmd::RecordChange {
            store,
            diff,
            intent,
            constraints,
            agent,
            session,
        } => {
            let diff_text = std::fs::read_to_string(&diff)
                .with_context(|| format!("read diff file {}", diff.display()))?;

            let os = ObjectStore::open(&store)
                .with_context(|| format!("open store {}", store.display()))?;
            let root = read_current(&store)
                .with_context(|| format!("read current snapshot in {}", store.display()))?;
            let parent_ix = Indexes::build(&os, root).with_context(|| "build indexes")?;

            // Build the mechanical description (parent bytes from the object store).
            let diff_parsed = parse_unified_diff(&diff_text);
            let pb = |path: &str| -> Option<Vec<u8>> {
                parent_ix
                    .path_to_file
                    .get(path)
                    .and_then(|&fid| os.get(fid).ok())
            };
            let mech = compute_mechanical(&diff_parsed, &parent_ix, &pb, &diff_text);

            // Build minimal EffectiveView from the current snapshot.
            let file_list: Vec<(RepoPath, Hash)> = parent_ix
                .files
                .values()
                .map(|ff| (RepoPath::new(&ff.path), ff.id))
                .collect();
            let durable = DurableSnapshot::from_files(root, file_list);
            let current_view = view_resolve(
                &durable,
                &WorktreeOverlay::default(),
                &EditorOverlay::default(),
            );

            // Build a minimal ContextPacket for the barrier covering the diff's files.
            let touched_paths: Vec<RepoPath> =
                mech.files.iter().map(|f| RepoPath::new(&f.path)).collect();
            let header = header_for(&current_view, &touched_paths);

            let sym = touched_paths
                .first()
                .map(|p| Hash::of(p.as_str().as_bytes()))
                .unwrap_or_else(|| Hash::of(b"empty"));

            let packet = ContextPacket {
                task: "record-change".into(),
                snapshot: root.to_string(),
                git_commit: parent_ix.git_commit.clone(),
                budget: 65536,
                used_tokens: 0,
                truncated: false,
                dropped_count: 0,
                seeds: touched_paths
                    .iter()
                    .map(|p| SeedTrace {
                        symbol: Hash::of(p.as_str().as_bytes()),
                        name_path: p.as_str().to_string(),
                        source: SeedSource::Explicit,
                        strength: 1.0,
                    })
                    .collect(),
                items: touched_paths
                    .iter()
                    .map(|p| PackedItem {
                        symbol: Hash::of(p.as_str().as_bytes()),
                        name_path: p.as_str().to_string(),
                        file: p.as_str().to_string(),
                        byte_range: (0, 1),
                        mode: SliceMode::FullBody,
                        score: 1.0,
                        why: vec![EdgeStep {
                            from: sym,
                            kind: EdgeKind::Defines,
                            confidence: Confidence::Exact,
                        }],
                        est_tokens: 10,
                        text: None,
                    })
                    .collect(),
                flags: vec![],
                advisory_seeds: vec![],
                view_header: Some(header),
                memory: vec![],
                mem_used_tokens: 0,
                beliefs: vec![],
                frontier: vec![],
                contracts: vec![],
            };

            // Minimal lineage: just the tool chain.
            let tool_coord = VersionCoord::Tool {
                semver: env!("CARGO_PKG_VERSION").into(),
                commit: "cli".into(),
            };
            let mut lin = Lineage::empty();
            lin.add_tool_chain(std::slice::from_ref(&tool_coord));

            // Build reason from CLI args.
            let reason = Reason {
                intent: intent.clone(),
                constraints: constraints
                    .iter()
                    .map(|s| Constraint::Convention {
                        statement: s.clone(),
                    })
                    .collect(),
                verification: Verification {
                    tests_passed: vec![],
                    suite_status: SuiteStatus::NotRun,
                    anchors_at_verify: vec![],
                },
            };

            let write_intent = WriteIntent {
                reason: intent.clone(),
                target_scope: StaleScope::Subgraph(mech.files.iter().map(|f| f.file).collect()),
            };

            // Check barrier first; fail-closed.
            match barrier_gate(
                &packet,
                &write_intent,
                &current_view,
                &mut lin,
                tool_coord.clone(),
                tool_coord.clone(),
            ) {
                WriteDecision::Block(b) => {
                    anyhow::bail!("write blocked by freshness barrier: {:?}", b.code);
                }
                WriteDecision::Allow { .. } => {}
            }

            let fact = record_change_rich(
                &packet,
                write_intent,
                reason,
                mech,
                vec![],
                None,
                0,
                root,
                &current_view,
                &mut lin,
                tool_coord.clone(),
                tool_coord,
                &os,
                &store,
                agent,
                session,
            )
            .with_context(|| "record_change_rich failed")?;

            println!("change_id: {}", fact.change_id);
            println!("downgraded: {}", fact.reason.is_none());
            println!("seq:        {}", fact.seq);
        }
        Cmd::IngestCommits {
            store,
            repo,
            rev_range,
        } => {
            let os = ObjectStore::open(&store)
                .with_context(|| format!("open store {}", store.display()))?;

            // List commits in chronological order.
            let rev_list_out = SysCommand::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["rev-list", "--reverse", &rev_range])
                .output()
                .with_context(|| "git rev-list")?;
            anyhow::ensure!(rev_list_out.status.success(), "git rev-list failed");

            let shas: Vec<String> = String::from_utf8_lossy(&rev_list_out.stdout)
                .lines()
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect();

            anyhow::ensure!(!shas.is_empty(), "no commits found in range '{rev_range}'");

            let mut parents: Vec<codedb_memory::change_fact::ChangeId> = vec![];
            let mut ingested = 0usize;
            let mut skipped = 0usize;

            for (i, sha) in shas.iter().enumerate() {
                // Detect initial commit (no parent).
                let parent_sha_out = SysCommand::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(["rev-parse", "--verify", &format!("{sha}^")])
                    .output()
                    .with_context(|| "git rev-parse")?;

                if !parent_sha_out.status.success() {
                    // Initial commit: skip.
                    skipped += 1;
                    eprintln!("[{i}] {sha:.12} (initial, skipped)");
                    continue;
                }

                let parent_sha = String::from_utf8_lossy(&parent_sha_out.stdout)
                    .trim()
                    .to_owned();

                // Get at.
                let at_out = SysCommand::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(["show", "-s", "--format=%ct", sha])
                    .output()
                    .with_context(|| "git show")?;
                let at: i64 = String::from_utf8_lossy(&at_out.stdout)
                    .lines()
                    .next()
                    .and_then(|s| s.trim().parse().ok())
                    .unwrap_or(0);

                // Get diff.
                let diff_out = SysCommand::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(["diff", "--unified=0", &parent_sha, sha])
                    .output()
                    .with_context(|| "git diff")?;
                let diff_text = String::from_utf8_lossy(&diff_out.stdout).into_owned();

                // Build parent snapshot (extract + resolve + indexes).
                let parent_snap = build_parent_snapshot(&repo, &parent_sha)
                    .with_context(|| format!("build_parent_snapshot for {parent_sha:.12}"))?;
                let input_version = parent_snap.root;

                // parent_bytes: git show <parent_sha>:<path>.
                let pb = |path: &str| -> Option<Vec<u8>> {
                    let spec = format!("{parent_sha}:{path}");
                    SysCommand::new("git")
                        .arg("-C")
                        .arg(&repo)
                        .args(["show", &spec])
                        .output()
                        .ok()
                        .filter(|o| o.status.success())
                        .map(|o| o.stdout)
                };

                let diff_parsed = parse_unified_diff(&diff_text);
                let mech = compute_mechanical(&diff_parsed, &parent_snap.ix, &pb, &diff_text);

                let fact = ingest_observed_change(
                    mech,
                    parents.clone(),
                    Some(sha.clone()),
                    at,
                    input_version,
                    &os,
                    &store,
                )
                .with_context(|| format!("ingest_observed_change for {sha:.12}"))?;

                parents = vec![fact.change_id];
                ingested += 1;
                eprintln!(
                    "[{i}] {sha:.12} → {} (seq={})",
                    &fact.change_id.to_string()[..12],
                    fact.seq
                );
            }

            let log = read_change_log(&store).with_context(|| "read_change_log")?;
            println!(
                "ingested: {ingested}  skipped: {skipped}  total_log: {}",
                log.len()
            );
        }
        Cmd::BuildChangeGraph { store, now } => {
            let os = ObjectStore::open(&store)
                .with_context(|| format!("open store {}", store.display()))?;
            let graph =
                build_change_graph(&os, &store).with_context(|| "build_change_graph failed")?;

            persist_change_graph(&store, &graph).with_context(|| "persist_change_graph failed")?;

            let n_pairs = graph.cochange_pair_count();
            println!("changed_by:    {}", graph.changed_by.len());
            println!("superseded_by: {}", graph.superseded_by.len());
            println!("cochange_pairs:{n_pairs}");

            // Top-5 pairs by decayed weight at `now`.
            let mut pairs_with_weight: Vec<((codedb_store::Hash, codedb_store::Hash), f32)> = graph
                .cochange
                .pairs()
                .into_iter()
                .map(|(a, b)| {
                    let w = graph.cochange.weight(a, b, now);
                    ((a, b), w)
                })
                .collect();
            pairs_with_weight.sort_by(|x, y| {
                // Primary: descending weight; secondary: ascending (a, b) to break ties.
                y.1.partial_cmp(&x.1)
                    .unwrap_or(std::cmp::Ordering::Equal)
                    .then_with(|| x.0.cmp(&y.0))
            });

            println!("top-5 pairs by weight(now={now}):");
            for ((a, b), w) in pairs_with_weight.iter().take(5) {
                let s = graph.cochange.support(*a, *b);
                println!("  {} {} weight={:.4} support={}", a, b, w, s);
            }
        }
        // -----------------------------------------------------------------------
        // Phase-03 query commands
        // -----------------------------------------------------------------------
        Cmd::Lineage { store, symbol } => {
            let os = ObjectStore::open(&store)?;
            let view = load_memory_view(&os, &store)
                .with_context(|| format!("load_memory_view from {}", store.display()))?;
            let symbol_hash = Hash::from_hex(&symbol)
                .with_context(|| format!("invalid --symbol hex: {symbol}"))?;
            let result = lineage(&view, symbol_hash);
            println!("{}", serde_json::to_string_pretty(&result)?);
        }

        Cmd::ChangedBy {
            store,
            symbol,
            file,
        } => {
            let os = ObjectStore::open(&store)?;
            let view = load_memory_view(&os, &store)
                .with_context(|| format!("load_memory_view from {}", store.display()))?;
            let target = parse_target(symbol.as_deref(), file.as_deref())?;
            let result = changed_by(&view, &target);
            println!("{}", serde_json::to_string_pretty(&result)?);
        }

        Cmd::CoChanged {
            store,
            file,
            k,
            now,
        } => {
            let os = ObjectStore::open(&store)?;
            let view = load_memory_view(&os, &store)
                .with_context(|| format!("load_memory_view from {}", store.display()))?;
            let file_hash =
                Hash::from_hex(&file).with_context(|| format!("invalid --file hex: {file}"))?;
            let result = co_changed_with(&view, file_hash, k, now);
            println!("{}", serde_json::to_string_pretty(&result)?);
        }

        Cmd::Untraced {
            store,
            file,
            symbol,
            rate,
        } => {
            let os = ObjectStore::open(&store)?;
            let view = load_memory_view(&os, &store)
                .with_context(|| format!("load_memory_view from {}", store.display()))?;
            let scope = match (file.as_deref(), symbol.as_deref()) {
                (Some(f), None) => {
                    let h =
                        Hash::from_hex(f).with_context(|| format!("invalid --file hex: {f}"))?;
                    MemScope::File(h)
                }
                (None, Some(s)) => {
                    let h =
                        Hash::from_hex(s).with_context(|| format!("invalid --symbol hex: {s}"))?;
                    MemScope::Symbol(h)
                }
                _ => MemScope::All,
            };
            let result = untraced_changes(&view, &scope);
            println!("{}", serde_json::to_string_pretty(&result)?);
            if rate {
                println!("trace_rate: {:.4}", trace_rate(&view));
            }
        }

        Cmd::ReasonApplies { store, change } => {
            let os = ObjectStore::open(&store)?;
            let view = load_memory_view(&os, &store)
                .with_context(|| format!("load_memory_view from {}", store.display()))?;
            let change_id = Hash::from_hex(&change)
                .with_context(|| format!("invalid --change hex: {change}"))?;
            let fact = view
                .fact(&change_id)
                .ok_or_else(|| anyhow::anyhow!("change {} not found in store", change))?;
            let freshness = reason_still_applies(&view, fact);
            println!("{freshness}");
        }

        Cmd::V3Gate { out } => {
            let commits = build_storyline_a_commits();
            let task = build_storyline_a_task();

            // Full memory arm — also retain the MemoryView for freshness/trace analysis.
            let (outcome, view) = replay_storyline_with_view(&commits, &task, 4000, 400, 10)
                .with_context(|| "replay_storyline (Storyline A, full) failed")?;

            // Ablation: co-change OFF (k_cc = 0).
            let cc_off = replay_storyline(&commits, &task, 4000, 400, 0)
                .with_context(|| "replay_storyline (co-change OFF) failed")?;

            // Ablation: reasons OFF (mem_budget = 0).
            let reasons_off = replay_storyline(&commits, &task, 4000, 0, 10)
                .with_context(|| "replay_storyline (reasons OFF) failed")?;

            // Freshness distribution and trace-rate over the fixture history.
            let freshness = freshness_distribution(&view);
            let rate = trace_rate(&view);

            let lift = v3_schema_recall_lift(
                outcome.with_memory.recall_at_k,
                outcome.without_memory.recall_at_k,
            );
            let inputs = V3GateInputs {
                schema_recall_lift: lift,
                regression_prevented: None,
                edit_passes_delta: None,
                tokens_delta_on_no_help: None,
            };
            let (verdict, reasons) = evaluate_v3_gate(&inputs, &V3GateConfig::default());
            let report = render_v3_gate_report(
                &outcome,
                lift,
                &verdict,
                &reasons,
                &cc_off,
                &reasons_off,
                &freshness,
                rate,
            );

            match &out {
                Some(path) => {
                    if let Some(parent) = path.parent() {
                        std::fs::create_dir_all(parent)
                            .with_context(|| format!("create dir {}", parent.display()))?;
                    }
                    std::fs::write(path, &report)
                        .with_context(|| format!("write report to {}", path.display()))?;
                    eprintln!("v3-gate report written to {}", path.display());
                }
                None => print!("{report}"),
            }
        }
        Cmd::V3StorylineB {
            schema_recall_lift,
            timeout_secs,
            out,
        } => {
            let azure_editor = codedb_bench::azure_editor::AzureOpenAiEditor::from_env()
                .map_err(|e| anyhow::anyhow!("Azure editor setup failed: {e}"))?;

            let timeout = Duration::from_secs(timeout_secs);
            eprintln!("Running v3 Storyline B with editor: {}", azure_editor.id());
            eprintln!("  schema_recall_lift (from Storyline A): {schema_recall_lift}");
            eprintln!("  timeout per arm: {timeout_secs}s");
            eprintln!("  paraphrases: {}", storyline_b::PARAPHRASES.len());
            eprintln!();

            let report = storyline_b::run_storyline_b(&azure_editor, schema_recall_lift, timeout)
                .with_context(|| "v3-storyline-b run failed")?;

            let md = storyline_b::render_storyline_b_report(&report);

            match &out {
                Some(path) => {
                    if let Some(parent) = path.parent() {
                        std::fs::create_dir_all(parent)
                            .with_context(|| format!("create dir {}", parent.display()))?;
                    }
                    std::fs::write(path, &md)
                        .with_context(|| format!("write report to {}", path.display()))?;
                    eprintln!("v3-storyline-b report written to {}", path.display());
                }
                None => print!("{md}"),
            }

            // Echo final verdict to stderr so CI can see it.
            let (verdict, reasons) = &report.verdict;
            eprintln!("Verdict: {:?}", verdict);
            for r in reasons {
                eprintln!("  {r}");
            }
        }
        Cmd::Context {
            store,
            task,
            symbols,
            cursor,
            budget,
            min_confidence,
            no_memory,
            beliefs,
            frontier,
            mem_budget,
            cc_k,
            now,
        } => {
            let os = ObjectStore::open(&store)
                .with_context(|| format!("open store {}", store.display()))?;
            let root = read_current(&store)
                .with_context(|| format!("read current snapshot in {}", store.display()))?;

            // Parse optional cursor as "file:byte".
            let cursor_parsed = cursor
                .as_deref()
                .map(|s| {
                    let (file, byte_str) = s.rsplit_once(':').ok_or_else(|| {
                        anyhow::anyhow!("--cursor must be <file>:<byte>, got '{s}'")
                    })?;
                    let byte: u32 = byte_str.parse().with_context(|| {
                        format!("--cursor byte '{byte_str}' is not a valid u32")
                    })?;
                    Ok::<_, anyhow::Error>((file.to_owned(), byte))
                })
                .transpose()?;

            // Base request — memory_budget/candidates/fragments filled in below if needed.
            let base_req = TaskRequest {
                text: task,
                cursor: cursor_parsed,
                explicit_symbols: symbols,
                token_budget: budget,
                confidence_floor: min_confidence.into(),
                memory_budget: None,
                advisory_candidates: vec![],
                memory_fragments: vec![],
                reclaim_mem: false,
                want_frontier: frontier,
                beliefs: vec![],
                proposed_change: None,
            };

            let packet = if beliefs {
                let loaded = load_beliefs(&os, &store)
                    .with_context(|| format!("load beliefs from {}", store.display()))?;
                context_for_task_with_beliefs(&os, root, &base_req, &loaded)
                    .with_context(|| "context_for_task_with_beliefs failed")?
            } else if no_memory {
                context_for_task(&os, root, &base_req).with_context(|| "context_for_task failed")?
            } else {
                // Default: 15% of token budget for memory; caller may override with --mem-budget.
                let effective_mb = mem_budget.unwrap_or(budget * 15 / 100);
                match load_memory_view(&os, &store) {
                    Ok(mem_view) => context_for_task_with_memory(
                        &os,
                        root,
                        &base_req,
                        &mem_view,
                        effective_mb,
                        cc_k,
                        now,
                    )
                    .with_context(|| "context_for_task_with_memory failed")?,
                    Err(_) => context_for_task(&os, root, &base_req)
                        .with_context(|| "context_for_task failed")?,
                }
            };

            if frontier {
                print!("{}", render_blast_radius(&packet));
            } else {
                println!("{}", serde_json::to_string_pretty(&packet)?);
            }
        }
        Cmd::UnderstandServedVsCold {
            editor,
            turns,
            gate_scenarios,
            timeout_secs,
            gate_config,
            out,
        } => {
            use codedb_bench::edit_stage::MockEditor;
            use codedb_bench::understand_gate::UnderstandGateConfig;
            use understand_run::{render_report, run_understand, ArmEditor};

            let cfg: UnderstandGateConfig = serde_json::from_slice(
                &std::fs::read(&gate_config)
                    .with_context(|| format!("read {}", gate_config.display()))?,
            )
            .with_context(|| "parse understand-gate-config JSON")?;
            let timeout = Duration::from_secs(timeout_secs);

            // Borrow-checker dance mirrors BenchCmd::Run: init the chosen editor once.
            let mock_editor;
            let azure_editor;
            let run = match editor.as_str() {
                "mock" => {
                    mock_editor = MockEditor::returning("");
                    let arm = ArmEditor::Mock(&mock_editor);
                    run_understand(&cfg, &arm, &arm, "mock", gate_scenarios, timeout)?
                }
                "azure" => {
                    azure_editor = codedb_bench::azure_editor::AzureOpenAiEditor::from_env()
                        .map_err(|e| anyhow::anyhow!("--editor azure: {e}"))?;
                    let id = azure_editor.id();
                    let served = ArmEditor::Azure(&azure_editor, turns);
                    let cold = ArmEditor::Azure(&azure_editor, turns);
                    run_understand(&cfg, &served, &cold, &id, gate_scenarios, timeout)?
                }
                other => anyhow::bail!("unknown --editor '{other}' (supported: mock, azure)"),
            };

            let md = render_report(&run, &cfg);
            match &out {
                Some(path) => {
                    if let Some(p) = path.parent() {
                        std::fs::create_dir_all(p).ok();
                    }
                    std::fs::write(path, &md)
                        .with_context(|| format!("write {}", path.display()))?;
                    eprintln!("understand report written to {}", path.display());
                }
                None => print!("{md}"),
            }
            eprintln!("Verdict: {:?}", run.verdict);
            // CI-usable exit: 0 Pass, 3 PendingModel, 1 Fail/Inconclusive.
            use codedb_bench::understand_gate::UnderstandVerdict;
            match run.verdict {
                UnderstandVerdict::Pass => {}
                UnderstandVerdict::PendingModel(_) => std::process::exit(3),
                UnderstandVerdict::Fail(_) | UnderstandVerdict::Inconclusive(_) => {
                    std::process::exit(1)
                }
            }
        }
    }
    Ok(())
}

/// Render a [`ContextPacket`]'s blast-radius frontier as a human-readable report.
///
/// Prints Upstream first (who relies on the seed symbols — the blast direction:
/// changing a seed can break these) then Downstream (what the seeds depend on),
/// each line showing hop depth, the weakest edge confidence along the path, the
/// symbol's name path and file, and the exact edge-kind chain from the seed.
fn render_blast_radius(packet: &ContextPacket) -> String {
    use codedb_context::frontier::FrontierDirection;
    use std::fmt::Write as _;

    let render = |out: &mut String, item: &codedb_context::frontier::FrontierItem| {
        let chain: Vec<String> = item.why.iter().map(|s| format!("{:?}", s.kind)).collect();
        let _ = writeln!(
            out,
            "    [d{} {:?}] {}  ({})  via {}",
            item.depth,
            item.min_confidence,
            item.name_path,
            item.file,
            if chain.is_empty() {
                "—".to_owned()
            } else {
                chain.join("→")
            },
        );
    };

    let mut out = String::new();
    let _ = writeln!(
        out,
        "BLAST RADIUS  ({} frontier symbols)\n",
        packet.frontier.len()
    );
    let _ = writeln!(
        out,
        "  UPSTREAM — who relies on the seed(s) (changing a seed can break these):"
    );
    let mut any_up = false;
    for item in &packet.frontier {
        if matches!(item.direction, FrontierDirection::Upstream) {
            render(&mut out, item);
            any_up = true;
        }
    }
    if !any_up {
        let _ = writeln!(out, "    (none)");
    }
    let _ = writeln!(out, "\n  DOWNSTREAM — what the seed(s) depend on:");
    let mut any_down = false;
    for item in &packet.frontier {
        if matches!(item.direction, FrontierDirection::Downstream) {
            render(&mut out, item);
            any_down = true;
        }
    }
    if !any_down {
        let _ = writeln!(out, "    (none)");
    }
    out
}

/// Build the two commits of Storyline A (record ↔ sql_keys co-change).
fn build_storyline_a_commits() -> Vec<StorylineCommit> {
    vec![
        StorylineCommit {
            files: vec![
                (
                    "src/lib.rs".into(),
                    "pub mod record;\npub mod sql_keys;\n".into(),
                ),
                ("src/record.rs".into(), "pub fn record() {}\n".into()),
                (
                    "src/sql_keys.rs".into(),
                    "pub fn sql_keys() -> Vec<String> { vec![] }\n".into(),
                ),
            ],
            reason: Some(Reason {
                intent: "record and sql_keys co-evolve: must be updated together".into(),
                constraints: vec![],
                verification: Verification {
                    tests_passed: vec![],
                    suite_status: SuiteStatus::NotRun,
                    anchors_at_verify: vec![],
                },
            }),
            at: 1_000,
        },
        StorylineCommit {
            files: vec![
                (
                    "src/record.rs".into(),
                    "pub fn record() { /* v2 */ }\n".into(),
                ),
                (
                    "src/sql_keys.rs".into(),
                    "pub fn sql_keys() -> Vec<String> { vec![\"v2\".to_string()] }\n".into(),
                ),
            ],
            reason: None,
            at: 2_000,
        },
    ]
}

/// Build the evaluation task for Storyline A.
fn build_storyline_a_task() -> ReplayTask {
    ReplayTask {
        task_text: "update record serialization".into(),
        seed_symbols: vec!["record".into()],
        seed_files: vec![],
        truth_files: vec!["src/sql_keys.rs".into()],
        at: 1_000_000,
    }
}

/// Render a Markdown gate report from a completed replay outcome and verdict.
#[allow(clippy::too_many_arguments)]
fn render_v3_gate_report(
    outcome: &ReplayOutcome,
    lift: f64,
    verdict: &V3Verdict,
    reasons: &[String],
    cc_off: &ReplayOutcome,
    reasons_off: &ReplayOutcome,
    freshness: &FreshnessDist,
    rate: f64,
) -> String {
    let verdict_label = match verdict {
        V3Verdict::Pass => "PASS",
        V3Verdict::Partial { .. } => "PARTIAL",
        V3Verdict::Fail { .. } => "FAIL",
        V3Verdict::PendingB { .. } => "PENDING (model-gated)",
    };

    let lift_cc_off = v3_schema_recall_lift(
        cc_off.with_memory.recall_at_k,
        cc_off.without_memory.recall_at_k,
    );
    let lift_reasons_off = v3_schema_recall_lift(
        reasons_off.with_memory.recall_at_k,
        reasons_off.without_memory.recall_at_k,
    );

    let mut md = String::new();
    md.push_str("# v3 Gate Report — Storyline A\n\n");
    md.push_str(&format!("**Verdict:** {verdict_label}\n\n"));
    md.push_str("## Recall@k\n\n");
    md.push_str("| Arm | recall@k |\n");
    md.push_str("|-----|----------|\n");
    md.push_str(&format!(
        "| with-memory | {:.4} |\n",
        outcome.with_memory.recall_at_k
    ));
    md.push_str(&format!(
        "| without-memory | {:.4} |\n",
        outcome.without_memory.recall_at_k
    ));
    md.push_str(&format!("| schema_recall_lift (A) | {lift:.4} |\n\n"));
    md.push_str("## Condition verdicts\n\n");
    for r in reasons {
        md.push_str(&format!("- {r}\n"));
    }
    md.push('\n');
    if matches!(verdict, V3Verdict::PendingB { .. }) {
        md.push_str(
            "> **Note:** Condition B is model-gated and has not been run.\n\
             > The gate cannot issue a final Pass/Fail until the model-driven storyline B is executed.\n",
        );
    }

    // --- Ablation ---
    md.push_str("\n## Ablation\n\n");
    md.push_str(
        "Shows which component drives the lift. \
         Co-change OFF (k_cc=0) removes co-change neighbours while keeping reason fragments; \
         Reasons OFF (mem_budget=0) removes reason fragments while keeping co-change.\n\n",
    );
    md.push_str("| Configuration | with-memory recall@k | without-memory recall@k | lift |\n");
    md.push_str("|---------------|----------------------|-------------------------|------|\n");
    md.push_str(&format!(
        "| Full memory (baseline) | {:.4} | {:.4} | {lift:.4} |\n",
        outcome.with_memory.recall_at_k, outcome.without_memory.recall_at_k,
    ));
    md.push_str(&format!(
        "| Co-change OFF (k_cc=0) | {:.4} | {:.4} | {lift_cc_off:.4} |\n",
        cc_off.with_memory.recall_at_k, cc_off.without_memory.recall_at_k,
    ));
    md.push_str(&format!(
        "| Reasons OFF (mem_budget=0) | {:.4} | {:.4} | {lift_reasons_off:.4} |\n\n",
        reasons_off.with_memory.recall_at_k, reasons_off.without_memory.recall_at_k,
    ));
    md.push_str(
        "**Interpretation:** Disabling co-change (k_cc=0) collapses the lift to zero; \
         disabling reasons alone (mem_budget=0) leaves the lift intact. \
         The lift is therefore attributable to co-change signalling, not reason fragments.\n",
    );

    // --- Freshness & trace-rate ---
    md.push_str("\n## Freshness & trace-rate\n\n");
    md.push_str(
        "Freshness distribution across all change-facts in the fixture history \
         (evaluated via `reason_still_applies`):\n\n",
    );
    md.push_str("| Category | Count |\n");
    md.push_str("|----------|-------|\n");
    md.push_str(&format!("| Applies | {} |\n", freshness.applies));
    md.push_str(&format!("| Stale | {} |\n", freshness.stale));
    md.push_str(&format!("| Unknown | {} |\n", freshness.unknown));
    md.push_str(&format!(
        "| No reason recorded | {} |\n\n",
        freshness.no_reason
    ));
    md.push_str(&format!(
        "**Trace-rate:** {rate:.4} (fraction of facts with rich provenance or a reason)\n"
    ));

    // --- Scope & caveats ---
    md.push_str("\n## Scope & caveats\n\n");
    md.push_str(
        "- **MAX_DEPTH context:** The lift is measured under the shipped config with \
         `MAX_DEPTH = 2` (codedb-context BFS expand horizon). \
         `lift = 1.0` means co-change surfaces a coupling ~2 hops beyond the structural \
         BFS horizon — `record` and `sql_keys` are connected only by a length->=3 \
         `ModuleContains` path (lib.rs -> record.rs -> sql_keys.rs), plus the recorded \
         co-change edge. This does NOT mean the file is graph-unreachable. \
         If `MAX_DEPTH` were >=3 the structural arm could surface it independently and \
         the lift would shrink.\n",
    );
    md.push_str(
        "- **n=1 fixture:** The result is a single controlled coupling measured on a \
         synthetic fixture — real-history breadth and storyline B (regression prevention, \
         model-gated) remain to fully settle the bet.\n",
    );
    md.push_str(
        "- **Binary presence test:** recall@k here degenerates to a binary presence test \
         on a single file-pair (no relevance threshold). \
         `1.0` = \"the coupling surfaced,\" not graded precision over a ranked list.\n",
    );
    md
}

/// Parse a `--symbol` CLI argument into a [`SymbolRef::NamePath`].
fn symbol_ref_from_arg(symbol: &Option<String>) -> anyhow::Result<SymbolRef> {
    let s = symbol
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("--symbol is required for this query kind"))?;
    Ok(SymbolRef::NamePath(s.to_owned()))
}
