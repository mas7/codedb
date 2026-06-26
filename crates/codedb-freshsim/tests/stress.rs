//! Scale stress test for CodeDB v2 freshness machinery.
//!
//! Measures correctness and latency on up to 150 real Rust files from the
//! lini repo — vs the tiny 4-file fixture used in gate.rs.
//!
//! Run with:
//!   cargo test -p codedb-freshsim --release --test stress -- --ignored --nocapture

#![allow(clippy::unwrap_used)]

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;
use std::time::Instant;

use codedb_extract::extract_commit;
use codedb_freshsim::{
    latency::percentiles,
    metrics::aggregate,
    sim::{run_sim, Edit, SimKnobs, SimStep},
};
use codedb_overlay::{delta::BufferInput, extract::extract_into_overlay};
use codedb_query::index::Indexes;
use codedb_resolve::{resolve_snapshot, ResolveOpts};
use codedb_store::{read_current, Hash, ObjectStore};
use codedb_view::{
    effective::resolve as view_resolve,
    layer::{DurableSnapshot, EditorOverlay, WorktreeOverlay},
    version::RepoPath,
};

// ---------------------------------------------------------------------------
// File collection
// ---------------------------------------------------------------------------

/// Walk `root` recursively for `*.rs` files, skipping `target/` directories.
/// Returns `(relative_path, content)` pairs sorted by path, capped at `cap`.
fn collect_rs_files(walk_root: &Path, repo_root: &Path, cap: usize) -> Vec<(String, String)> {
    let mut entries: Vec<String> = Vec::new();

    fn walk(dir: &Path, repo_root: &Path, out: &mut Vec<String>) {
        let rd = match std::fs::read_dir(dir) {
            Ok(r) => r,
            Err(_) => return,
        };
        for entry in rd.flatten() {
            let path = entry.path();
            if path.is_dir() {
                if path.file_name().and_then(|n| n.to_str()) == Some("target") {
                    continue;
                }
                walk(&path, repo_root, out);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs") {
                if let Ok(rel) = path.strip_prefix(repo_root) {
                    if let Some(s) = rel.to_str() {
                        out.push(s.to_string());
                    }
                }
            }
        }
    }

    walk(walk_root, repo_root, &mut entries);
    entries.sort_unstable();
    entries.truncate(cap);

    let mut result = Vec::with_capacity(entries.len());
    let mut skipped = 0usize;
    for rel in entries {
        let full = repo_root.join(&rel);
        let bytes = match std::fs::read(&full) {
            Ok(b) => b,
            Err(_) => {
                skipped += 1;
                continue;
            }
        };
        match String::from_utf8(bytes) {
            Ok(s) => result.push((rel, s)),
            Err(_) => {
                skipped += 1;
            }
        }
    }
    if skipped > 0 {
        println!("  (skipped {skipped} non-UTF8 / unreadable files)");
    }
    result
}

// ---------------------------------------------------------------------------
// Deterministic LCG
// ---------------------------------------------------------------------------

struct Lcg(u64);

impl Lcg {
    fn new(seed: u64) -> Self {
        Self(seed)
    }
    fn next(&mut self) -> u64 {
        // Knuth multiplicative LCG
        self.0 = self
            .0
            .wrapping_mul(6_364_136_223_846_793_005)
            .wrapping_add(1_442_695_040_888_963_407);
        self.0
    }
    fn next_usize(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
}

/// Pick `k` distinct indices from `[0, n)` using the LCG.
fn pick_distinct(rng: &mut Lcg, n: usize, k: usize) -> Vec<usize> {
    let k = k.min(n);
    let mut pool: Vec<usize> = (0..n).collect();
    let mut result = Vec::with_capacity(k);
    let mut remaining = n;
    for _ in 0..k {
        let i = rng.next_usize(remaining);
        result.push(pool[i]);
        pool.swap(i, remaining - 1);
        remaining -= 1;
    }
    result
}

// ---------------------------------------------------------------------------
// Index build (mirrors sim.rs build_indexes_from_files)
// ---------------------------------------------------------------------------

fn git(repo: &Path, args: &[&str]) {
    let status = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .status()
        .expect("git");
    assert!(status.success(), "git {args:?} failed");
}

fn build_ingestion_indexes(
    files: &[(String, String)],
) -> (tempfile::TempDir, ObjectStore, Indexes) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let store = tmp.path().join("store");

    for (path, _) in files {
        let full = repo.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
    }
    for (path, content) in files {
        std::fs::write(repo.join(path), content.as_bytes()).expect("write");
    }

    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "stress@test.com"]);
    git(&repo, &["config", "user.name", "Stress"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "stress-init"]);

    extract_commit(&repo, "HEAD", &store).expect("extract_commit");
    resolve_snapshot(
        &store,
        ResolveOpts {
            strict: false,
            test_depth: 2,
        },
    )
    .expect("resolve_snapshot");

    let root = read_current(&store).expect("read_current");
    let os = ObjectStore::open(&store).expect("ObjectStore::open");
    let ix = Indexes::build(&os, root).expect("Indexes::build");

    (tmp, os, ix)
}

// ---------------------------------------------------------------------------
// Main stress test
// ---------------------------------------------------------------------------

#[test]
#[ignore]
fn v2_scale_stress() {
    // Target repo is configurable via CODEDB_STRESS_REPO; defaults to a local
    // checkout of lini. The test is `#[ignore]` (run explicitly), and skips
    // gracefully when the repo is absent so it is portable across machines.
    let repo_env =
        std::env::var("CODEDB_STRESS_REPO").unwrap_or_else(|_| "/path/to/lini".into());
    let stress_repo = Path::new(&repo_env);

    println!("\n=== V2 SCALE STRESS ({repo_env}) ===\n");
    if !stress_repo.exists() {
        println!(
            "  stress repo not found at {repo_env}; set CODEDB_STRESS_REPO to a Rust checkout. Skipping."
        );
        return;
    }

    // -----------------------------------------------------------------------
    // 1. Collect files
    // -----------------------------------------------------------------------
    println!("[1/4] Collecting .rs files ...");

    let crates_dir = stress_repo.join("crates");
    let mut initial_files = if crates_dir.is_dir() {
        collect_rs_files(&crates_dir, stress_repo, 150)
    } else {
        Vec::new()
    };
    if initial_files.len() < 50 {
        println!("  Fewer than 50 in crates/, falling back to a full repo walk ...");
        initial_files = collect_rs_files(stress_repo, stress_repo, 150);
    }
    if initial_files.len() < 4 {
        println!("  Not enough .rs files to stress; skipping.");
        return;
    }

    let n_files = initial_files.len();
    let total_bytes: usize = initial_files.iter().map(|(_, c)| c.len()).sum();
    println!("  Files collected: {n_files}");
    println!("  Total bytes:     {total_bytes}");
    println!();

    assert!(
        n_files >= 4,
        "need at least 4 files for a meaningful stress run"
    );

    // -----------------------------------------------------------------------
    // 2. Generate ~40 SimSteps with deterministic LCG
    // -----------------------------------------------------------------------
    println!("[2/4] Generating 40 SimSteps ...");

    let mut rng = Lcg::new(42);
    let scope_sizes: &[usize] = &[1, 4, 16, 48];
    let n_steps = 40;
    let mut steps: Vec<SimStep> = Vec::with_capacity(n_steps);

    // We'll track which step had which scope size for per-bucket reporting.
    let mut step_scopes: Vec<usize> = Vec::with_capacity(n_steps);
    // And track what the "stale" category is for reporting.
    let mut step_edit_class: Vec<&str> = Vec::with_capacity(n_steps);

    for i in 0..n_steps {
        let scope_size = scope_sizes[i % scope_sizes.len()].min(n_files);
        step_scopes.push(scope_size);

        // Pick `scope_size` distinct file indices for packet_input_paths.
        let packet_indices = pick_distinct(&mut rng, n_files, scope_size);
        let packet_paths: Vec<String> = packet_indices
            .iter()
            .map(|&idx| initial_files[idx].0.clone())
            .collect();

        // Categorise: 0..4 → 40% stale, 4..8 → 40% fresh-off-input, 8..10 → 20% no-edit
        let category = rng.next_usize(10);
        let step = if category < 4 {
            // 40% stale: edit one of the packet's own input paths
            step_edit_class.push("stale");
            let victim_rel = rng.next_usize(scope_size);
            let victim_path = packet_paths[victim_rel].clone();
            let orig_content = &initial_files[packet_indices[victim_rel]].1;
            let new_content = format!("{orig_content}\npub fn _stress_v{i}() -> u32 {{ {i} }}\n");
            SimStep {
                packet_input_paths: packet_paths,
                edit: Some(Edit {
                    path: victim_path,
                    new_content: Some(new_content),
                }),
            }
        } else if category < 8 {
            // 40% fresh-off-input: edit a path NOT in the packet
            step_edit_class.push("fresh-off");
            // Pick a path outside the packet set.
            let packet_set: std::collections::HashSet<usize> =
                packet_indices.iter().cloned().collect();
            let outside: Vec<usize> = (0..n_files)
                .filter(|idx| !packet_set.contains(idx))
                .collect();
            let step = if outside.is_empty() {
                // All files are in the packet — degrade to no-edit.
                step_edit_class.pop();
                step_edit_class.push("no-edit");
                SimStep {
                    packet_input_paths: packet_paths,
                    edit: None,
                }
            } else {
                let outside_idx = rng.next_usize(outside.len());
                let outside_file = outside[outside_idx];
                let outside_path = initial_files[outside_file].0.clone();
                let orig = &initial_files[outside_file].1;
                let new_content = format!("{orig}\npub fn _stress_off{i}() -> u32 {{ {i} }}\n");
                SimStep {
                    packet_input_paths: packet_paths,
                    edit: Some(Edit {
                        path: outside_path,
                        new_content: Some(new_content),
                    }),
                }
            };
            step
        } else {
            // 20% no-edit control
            step_edit_class.push("no-edit");
            SimStep {
                packet_input_paths: packet_paths,
                edit: None,
            }
        };

        steps.push(step);
    }

    let n_stale_steps = step_edit_class.iter().filter(|&&s| s == "stale").count();
    let n_fresh_off = step_edit_class
        .iter()
        .filter(|&&s| s == "fresh-off")
        .count();
    let n_no_edit = step_edit_class.iter().filter(|&&s| s == "no-edit").count();
    println!(
        "  Steps: {n_steps}  stale={n_stale_steps}  fresh-off={n_fresh_off}  no-edit={n_no_edit}"
    );
    println!();

    // -----------------------------------------------------------------------
    // 3. Run the simulator
    // -----------------------------------------------------------------------
    println!("[3/4] Running run_sim (this may take several minutes) ...");
    let t_sim_start = Instant::now();

    let knobs = SimKnobs {
        include_no_edit_control: false,
        seed: 42,
    };
    let events = run_sim(&initial_files, &steps, &knobs);

    let sim_elapsed = t_sim_start.elapsed();
    println!("  run_sim completed in {:.1}s", sim_elapsed.as_secs_f64());
    println!();

    // -----------------------------------------------------------------------
    // 3a. Aggregate and print correctness + latency report
    // -----------------------------------------------------------------------
    let m = aggregate(&events);

    // Per-scope warm latency buckets.
    let mut scope_warm_ns: HashMap<usize, Vec<u64>> = HashMap::new();
    for (i, ev) in events.iter().enumerate() {
        scope_warm_ns
            .entry(step_scopes[i])
            .or_default()
            .push(ev.latency_warm.total_ns);
    }

    let warm_total_ns: Vec<u64> = events.iter().map(|e| e.latency_warm.total_ns).collect();
    let cold_total_ns: Vec<u64> = events.iter().map(|e| e.latency_cold.total_ns).collect();
    let warm_pcts = percentiles(&warm_total_ns);
    let cold_pcts = percentiles(&cold_total_ns);

    println!("--- Correctness ---");
    println!("  n_attempts:       {}", m.n_attempts);
    println!("  n_genuinely_stale:{}", m.n_genuinely_stale);
    println!("  n_blocked:        {}", m.n_blocked);
    println!("  false_negatives:  {}", m.false_negatives);
    println!("  over_blocks:      {}", m.over_blocks);
    println!("  catch_rate:       {:.4}", m.catch_rate);
    println!("  over_block_rate:  {:.4}", m.over_block_rate);
    println!("  eq_rate:          {:.4}", m.eq_rate);
    println!();

    println!("--- Gated-check latency (warm path, ns / ms) ---");
    println!(
        "  p50  = {:>10} ns  ({:.3} ms)",
        warm_pcts.p50,
        warm_pcts.p50 as f64 / 1_000_000.0
    );
    println!(
        "  p95  = {:>10} ns  ({:.3} ms)",
        warm_pcts.p95,
        warm_pcts.p95 as f64 / 1_000_000.0
    );
    println!(
        "  p99  = {:>10} ns  ({:.3} ms)",
        warm_pcts.p99,
        warm_pcts.p99 as f64 / 1_000_000.0
    );
    println!();

    println!("--- Gated-check latency (cold path, ns / ms) ---");
    println!(
        "  p50  = {:>10} ns  ({:.3} ms)",
        cold_pcts.p50,
        cold_pcts.p50 as f64 / 1_000_000.0
    );
    println!(
        "  p95  = {:>10} ns  ({:.3} ms)",
        cold_pcts.p95,
        cold_pcts.p95 as f64 / 1_000_000.0
    );
    println!(
        "  p99  = {:>10} ns  ({:.3} ms)",
        cold_pcts.p99,
        cold_pcts.p99 as f64 / 1_000_000.0
    );
    println!();

    println!("--- Warm latency by scope size ---");
    let mut scope_keys: Vec<usize> = scope_warm_ns.keys().cloned().collect();
    scope_keys.sort_unstable();
    for scope in &scope_keys {
        let samples = &scope_warm_ns[scope];
        let pcts = percentiles(samples);
        println!(
            "  scope={:>3}  n={:>2}  p50={:>8} ns ({:.3} ms)  p95={:>8} ns ({:.3} ms)",
            scope,
            samples.len(),
            pcts.p50,
            pcts.p50 as f64 / 1_000_000.0,
            pcts.p95,
            pcts.p95 as f64 / 1_000_000.0
        );
    }
    println!();

    // -----------------------------------------------------------------------
    // 4. Ingestion timing
    // -----------------------------------------------------------------------
    println!("[4/4] Building durable indexes for ingestion timing ...");
    let t_idx_start = Instant::now();
    let (_tmp, os, ix) = build_ingestion_indexes(&initial_files);
    let idx_elapsed = t_idx_start.elapsed();
    println!("  Index build: {:.2}s", idx_elapsed.as_secs_f64());

    // Build DurableSnapshot and effective view.
    let durable_files: Vec<(RepoPath, Hash)> = initial_files
        .iter()
        .map(|(path, content)| (RepoPath::new(path), Hash::of(content.as_bytes())))
        .collect();
    let snap_id = ix.root;
    let durable = DurableSnapshot::from_files(snap_id, durable_files);
    let wt = WorktreeOverlay::default();
    let ed = EditorOverlay::default();
    let view = view_resolve(&durable, &wt, &ed);

    // Identify HUB file (highest total edges_in fan-in) and LEAF file (lowest).
    // We sum over each file's symbols' incoming edge counts.
    let mut file_fanin: HashMap<String, usize> = HashMap::new();
    for (path, _) in &initial_files {
        file_fanin.insert(path.clone(), 0);
    }
    // ix.symbols maps Hash -> SymbolFact; we need to find which file each symbol belongs to.
    // ix.path_to_file maps path -> file Hash; ix.edges_in maps symbol Hash -> Vec<EdgeRef>.
    // Accumulate fan-in per file by walking path_to_file → symbols → edges_in.
    for (path, &file_hash) in &ix.path_to_file {
        let fanin: usize = ix
            .symbols
            .iter()
            .filter(|(_, sf)| sf.file == file_hash)
            .map(|(sym_hash, _)| ix.edges_in.get(sym_hash).map_or(0, |v| v.len()))
            .sum();
        file_fanin.insert(path.clone(), fanin);
    }

    let hub_path = file_fanin
        .iter()
        .max_by_key(|(_, &v)| v)
        .map(|(p, _)| p.clone())
        .unwrap_or_else(|| initial_files[0].0.clone());
    let hub_fanin = file_fanin[&hub_path];

    let leaf_path = file_fanin
        .iter()
        .min_by_key(|(_, &v)| v)
        .map(|(p, _)| p.clone())
        .unwrap_or_else(|| initial_files[initial_files.len() - 1].0.clone());
    let leaf_fanin = file_fanin[&leaf_path];

    println!();
    println!("--- HUB / LEAF identification ---");
    println!("  HUB:  {hub_path}  (fan-in={hub_fanin})");
    println!("  LEAF: {leaf_path}  (fan-in={leaf_fanin})");

    // Helper to find original content of a file by path.
    let orig_content = |path: &str| -> String {
        initial_files
            .iter()
            .find(|(p, _)| p == path)
            .map(|(_, c)| c.clone())
            .unwrap_or_default()
    };

    // Time extract_into_overlay for LEAF (3 runs).
    let leaf_times_ns: Vec<u64> = (0..3)
        .map(|run| {
            let content = format!(
                "{}\npub fn _stress_leaf_r{run}() -> u32 {{ {run} }}\n",
                orig_content(&leaf_path)
            );
            let input = BufferInput::Bytes(content.into_bytes());
            let t = Instant::now();
            let _delta = extract_into_overlay(
                RepoPath::new(&leaf_path),
                input,
                &view,
                &ix,
                Some((&os, ix.root)),
            );
            t.elapsed().as_nanos() as u64
        })
        .collect();

    let mut leaf_sorted = leaf_times_ns.clone();
    leaf_sorted.sort_unstable();
    let leaf_min_ms = leaf_sorted[0] as f64 / 1_000_000.0;
    let leaf_med_ms = leaf_sorted[1] as f64 / 1_000_000.0;

    // Time extract_into_overlay for HUB (3 runs).
    let hub_times_ns: Vec<u64> = (0..3)
        .map(|run| {
            let content = format!(
                "{}\npub fn _stress_hub_r{run}() -> u32 {{ {run} }}\n",
                orig_content(&hub_path)
            );
            let input = BufferInput::Bytes(content.into_bytes());
            let t = Instant::now();
            let _delta = extract_into_overlay(
                RepoPath::new(&hub_path),
                input,
                &view,
                &ix,
                Some((&os, ix.root)),
            );
            t.elapsed().as_nanos() as u64
        })
        .collect();

    let mut hub_sorted = hub_times_ns.clone();
    hub_sorted.sort_unstable();
    let hub_min_ms = hub_sorted[0] as f64 / 1_000_000.0;
    let hub_med_ms = hub_sorted[1] as f64 / 1_000_000.0;

    println!();
    println!("--- extract_into_overlay timing (3 runs each) ---");
    println!("  LEAF ({leaf_path}):  min={leaf_min_ms:.2} ms  median={leaf_med_ms:.2} ms");
    println!("  HUB  ({hub_path}):  min={hub_min_ms:.2} ms  median={hub_med_ms:.2} ms");
    println!();

    // -----------------------------------------------------------------------
    // VERDICT
    // -----------------------------------------------------------------------
    let correctness_ok =
        m.false_negatives == 0 && m.over_blocks == 0 && (m.eq_rate - 1.0).abs() < 1e-9;
    let latency_budget_ns = 25_000_000u64; // 25 ms
    let latency_ok = warm_pcts.p95 < latency_budget_ns;
    let hub_concern = hub_med_ms > 500.0;

    println!("=== VERDICT ===");
    println!(
        "  Correctness: {}  (FN={}, over_blocks={}, eq_rate={:.4})",
        if correctness_ok { "PASS" } else { "FAIL" },
        m.false_negatives,
        m.over_blocks,
        m.eq_rate
    );
    println!(
        "  Gated-check p95: {:.3} ms vs 25 ms budget → {}",
        warm_pcts.p95 as f64 / 1_000_000.0,
        if latency_ok { "PASS" } else { "EXCEEDS BUDGET" }
    );
    println!(
        "  Hub-file ingestion median: {hub_med_ms:.2} ms — {}",
        if hub_concern {
            "CONCERN (>500ms)"
        } else {
            "acceptable"
        }
    );
    println!("=== END V2 SCALE STRESS ===\n");

    // Assertions: correctness must hold at scale (latency is advisory here).
    assert_eq!(
        m.false_negatives, 0,
        "false negatives detected at scale — barrier is not catching stale writes"
    );
    assert_eq!(
        m.over_blocks, 0,
        "over-blocks detected at scale — barrier is too conservative"
    );
    assert!(
        (m.eq_rate - 1.0).abs() < 1e-9,
        "eq_rate < 1.0 at scale — incremental overlay diverges from full rebuild"
    );
}
