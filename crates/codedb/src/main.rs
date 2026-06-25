//! CodeDB command-line interface.
#![cfg_attr(not(test), deny(clippy::unwrap_used))]
#![forbid(unsafe_code)]
use anyhow::Context;
use clap::{Parser, Subcommand};
use codedb_resolve::{resolve_snapshot, ResolveOpts};
use codedb_store::{gc, read_current, Manifest, ObjectStore, Snapshot};
use std::path::PathBuf;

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
    }
    Ok(())
}
