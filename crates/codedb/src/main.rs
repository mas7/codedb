//! CodeDB command-line interface.
#![cfg_attr(not(test), deny(clippy::unwrap_used))]
#![forbid(unsafe_code)]
use anyhow::Context;
use clap::{Parser, Subcommand, ValueEnum};
use codedb_bench::{
    edit_stage::MockEditor,
    gate::{assert_preregistration_immutable, assert_split_honored, evaluate, GateConfig, Outcome},
    run::{repo_head_sha, run_benchmark, RunConfig},
};
use codedb_context::context::context_for_task;
use codedb_context::packet::TaskRequest;
use codedb_freshsim::{
    gate::{evaluate_gate, render_report, GateConfig as FreshsimGateConfig},
    metrics::aggregate,
    sim::{Edit, SimKnobs, SimStep},
};
use codedb_query::{
    index::Indexes,
    query::{callees, callers, imports, references, symbol_at, tests_for},
    result::{QueryOpts, Scope, SymbolRef},
};
use codedb_resolve::{resolve_snapshot, Confidence, ResolveOpts};
use codedb_store::{gc, read_current, Manifest, ObjectStore, Snapshot};
use std::path::PathBuf;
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

fn main() -> anyhow::Result<()> {
    match Cli::parse().cmd {
        Cmd::Init { store } => {
            ObjectStore::open(&store).with_context(|| format!("init {}", store.display()))?;
            println!("initialized codedb store at {}", store.display());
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
            } => {
                // Parse --tasks: "all" → 10_000, otherwise parse as usize.
                let max_tasks: usize = if tasks.eq_ignore_ascii_case("all") {
                    10_000
                } else {
                    tasks.parse::<usize>().with_context(|| {
                        format!("--tasks must be a number or 'all', got '{tasks}'")
                    })?
                };

                // Resolve editor model.
                let mock_editor;
                let editor_dyn: &dyn codedb_bench::edit_stage::EditorModel = match editor.as_str() {
                    "mock" => {
                        mock_editor = MockEditor::returning("");
                        &mock_editor
                    }
                    other => {
                        anyhow::bail!("unknown --editor '{}' (supported: mock)", other);
                    }
                };

                let cfg = RunConfig {
                    repo: repo.clone(),
                    max_tasks,
                    budget,
                    seeds,
                    test_timeout: Duration::from_secs(test_timeout_secs),
                };

                let report = run_benchmark(&cfg, editor_dyn, &out)
                    .with_context(|| format!("bench run failed for repo {}", repo.display()))?;

                // Print run pins.
                let head = repo_head_sha(&repo);
                println!(
                    "repo HEAD:  {}",
                    if head.is_empty() { "(unknown)" } else { &head }
                );
                println!("budget:     {budget}");
                println!("max_tasks:  {max_tasks}");
                println!("seeds:      {seeds}");
                println!("editor:     {}", editor_dyn.id());
                println!();

                // Print the table.
                println!("{}", codedb_bench::report::render_table(&report));
                println!("report written to: {}", out.display());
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
        Cmd::Context {
            store,
            task,
            symbols,
            cursor,
            budget,
            min_confidence,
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

            let req = TaskRequest {
                text: task,
                cursor: cursor_parsed,
                explicit_symbols: symbols,
                token_budget: budget,
                confidence_floor: min_confidence.into(),
            };

            let packet =
                context_for_task(&os, root, &req).with_context(|| "context_for_task failed")?;
            println!("{}", serde_json::to_string_pretty(&packet)?);
        }
    }
    Ok(())
}

/// Parse a `--symbol` CLI argument into a [`SymbolRef::NamePath`].
fn symbol_ref_from_arg(symbol: &Option<String>) -> anyhow::Result<SymbolRef> {
    let s = symbol
        .as_deref()
        .ok_or_else(|| anyhow::anyhow!("--symbol is required for this query kind"))?;
    Ok(SymbolRef::NamePath(s.to_owned()))
}
