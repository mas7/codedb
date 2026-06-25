//! CodeDB command-line interface.
#![cfg_attr(not(test), deny(clippy::unwrap_used))]
#![forbid(unsafe_code)]
use anyhow::Context;
use clap::{Parser, Subcommand};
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
    }
    Ok(())
}
