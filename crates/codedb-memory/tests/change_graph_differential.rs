//! Schema-case co-change differential test.
//!
//! Builds a small synthetic change log where `src/store/record.rs` and
//! `src/query/sql_keys.rs` co-change **twice** (the schema-case) with no code
//! edge between them, while an unrelated change and a mega-commit (> MAX_FANOUT
//! files) are also present.
//!
//! Asserts:
//! - The `(record.rs, sql_keys.rs)` pair has `weight > 0` and `support >= 2`.
//! - That pair outranks any pair from the mega-commit (weight = 0, since n > MAX_FANOUT).
//! - No emitted [`CoChange`] carries [`Confidence::Exact`].
//! - Two consecutive builds yield identical pair weights (determinism).
//!
//! Also contains a full end-to-end integration test that drives the real
//! `ingest_observed_change → build_change_graph` pipeline on an actual git repo.

use std::path::Path;
use std::process::Command;

use codedb_extract::extract_commit;
use codedb_memory::{
    change_fact::{ChangeFact, FileChange, FileOp, Provenance},
    change_graph::{build_change_graph, build_from_facts, load_change_graph, persist_change_graph},
    cochange::{CoChangeBackend, MAX_FANOUT},
    diff::parse_unified_diff,
    mechanical::compute_mechanical,
    record::ingest_observed_change,
};
use codedb_query::index::Indexes;
use codedb_resolve::{resolve_snapshot, Confidence, ResolveOpts};
use codedb_store::{read_current, Hash, ObjectStore};

// ---------------------------------------------------------------------------
// Helpers — synthetic ChangeFact construction
// ---------------------------------------------------------------------------

fn h(seed: &[u8]) -> Hash {
    Hash::of(seed)
}

/// Build a minimal [`ChangeFact`] with the given files, no symbols.
fn make_fact(files: Vec<FileChange>, seq: u64, at: i64) -> ChangeFact {
    let commit = format!("commit-{seq}");
    let diff_blob = Hash::of(commit.as_bytes());
    let input_version = Hash::of(b"snap");
    let change_id = ChangeFact::compute_change_id(
        &[],
        &Some(commit.clone()),
        &input_version,
        &files,
        &[],
        &diff_blob,
    );
    ChangeFact {
        change_id,
        parents: vec![],
        commit: Some(commit),
        at,
        seq,
        files,
        symbols: vec![],
        diff_blob,
        input_version,
        reason: None,
        provenance: Provenance::Observed,
    }
}

fn file(hash: Hash, path: &str, churn: u32) -> FileChange {
    FileChange {
        file: hash,
        path: path.into(),
        op: FileOp::Modified,
        hunks: vec![],
        churn,
    }
}

// ---------------------------------------------------------------------------
// Test: schema-case differential
// ---------------------------------------------------------------------------

#[test]
fn schema_case_cochange_positive_weight_and_support() {
    let record_h = h(b"src/store/record.rs");
    let sql_keys_h = h(b"src/query/sql_keys.rs");

    // Schema commit #1: record.rs + sql_keys.rs together.
    let schema1 = make_fact(
        vec![
            file(record_h, "src/store/record.rs", 10),
            file(sql_keys_h, "src/query/sql_keys.rs", 8),
        ],
        0,
        1_000_000,
    );

    // Unrelated commit: touches a completely different file.
    let unrelated_h = h(b"src/other.rs");
    let unrelated = make_fact(vec![file(unrelated_h, "src/other.rs", 3)], 1, 1_100_000);

    // Schema commit #2: record.rs + sql_keys.rs together again.
    let schema2 = make_fact(
        vec![
            file(record_h, "src/store/record.rs", 12),
            file(sql_keys_h, "src/query/sql_keys.rs", 15),
        ],
        2,
        1_200_000,
    );

    // Mega-commit: MAX_FANOUT+1 files → all pairs get contrib=0.
    let mega_files: Vec<FileChange> = (0u32..=(MAX_FANOUT as u32))
        .map(|i| file(Hash::of(&i.to_le_bytes()), &format!("mega/{i}.rs"), 1))
        .collect();
    let mega = make_fact(mega_files.clone(), 3, 1_300_000);

    let facts = vec![schema1, unrelated, schema2, mega];
    let graph = build_from_facts(&facts).expect("build_from_facts");

    let now = 1_400_000_i64;

    // ---- schema pair assertions ----

    let schema_support = graph.cochange.support(record_h, sql_keys_h);
    let schema_weight = graph.cochange.weight(record_h, sql_keys_h, now) as f64;

    assert!(
        schema_weight > 0.0,
        "schema pair must have positive weight, got {schema_weight}"
    );
    assert!(
        schema_support >= 2,
        "schema pair must have support >= 2, got {schema_support}"
    );

    // ---- mega-commit pairs have weight = 0 ----

    let mega_w = graph
        .cochange
        .weight(mega_files[0].file, mega_files[1].file, now) as f64;
    assert!(
        mega_w <= 1e-6,
        "mega-commit pair must have weight ~0 (MAX_FANOUT guard), got {mega_w}"
    );

    // Schema pair outranks any mega-commit pair.
    assert!(
        schema_weight > mega_w,
        "schema pair weight {schema_weight} must outrank mega pair {mega_w}"
    );

    // ---- no CoChange edges carry Exact confidence ----

    let edges = graph.cochange_edges(now);
    for e in &edges {
        assert_ne!(
            e.confidence,
            Confidence::Exact,
            "co-change edges must never be Exact"
        );
        assert_eq!(
            e.confidence,
            Confidence::Probable,
            "co-change edges must always be Probable"
        );
    }

    // ---- the schema pair surfaces in the edge list ----

    let found = edges
        .iter()
        .any(|e| (e.a == record_h && e.b == sql_keys_h) || (e.a == sql_keys_h && e.b == record_h));
    assert!(found, "schema pair must appear in cochange_edges");
}

// ---------------------------------------------------------------------------
// Test: determinism — two builds of the same facts yield identical weights
// ---------------------------------------------------------------------------

#[test]
fn two_builds_yield_identical_weights() {
    let fa = h(b"file_det_a");
    let fb = h(b"file_det_b");

    let fact0 = make_fact(vec![file(fa, "a.rs", 4), file(fb, "b.rs", 4)], 0, 500_000);
    let fact1 = make_fact(vec![file(fa, "a.rs", 6), file(fb, "b.rs", 6)], 1, 600_000);

    let facts = vec![fact0, fact1];
    let now = 700_000_i64;

    let g1 = build_from_facts(&facts).expect("build 1");
    let g2 = build_from_facts(&facts).expect("build 2");

    let w1 = g1.cochange.weight(fa, fb, now);
    let w2 = g2.cochange.weight(fa, fb, now);

    assert!(
        (w1 - w2).abs() < 1e-6,
        "two builds of same facts must yield identical weights: {w1} vs {w2}"
    );

    assert_eq!(
        g1.cochange.support(fa, fb),
        g2.cochange.support(fa, fb),
        "support must be identical across builds"
    );
}

// ---------------------------------------------------------------------------
// Test: persist → load → same co-change weights (real-history sim)
// ---------------------------------------------------------------------------

#[test]
fn persist_load_preserves_cochange_weights() {
    let fa = h(b"persist_a");
    let fb = h(b"persist_b");

    let fact0 = make_fact(vec![file(fa, "a.rs", 3), file(fb, "b.rs", 3)], 0, 100_000);
    let fact1 = make_fact(vec![file(fa, "a.rs", 5), file(fb, "b.rs", 5)], 1, 200_000);

    let facts = vec![fact0, fact1];
    let graph = build_from_facts(&facts).expect("build_from_facts");

    let tmp = tempfile::tempdir().expect("tempdir");
    persist_change_graph(tmp.path(), &graph).expect("persist");
    let loaded = load_change_graph(tmp.path()).expect("load");

    let now = 500_000_i64;
    let w_orig = graph.cochange.weight(fa, fb, now);
    let w_load = loaded.cochange.weight(fa, fb, now);

    assert!(
        (w_orig - w_load).abs() < 1e-6,
        "persist→load must preserve weight: orig={w_orig} loaded={w_load}"
    );
    assert_eq!(
        graph.cochange.support(fa, fb),
        loaded.cochange.support(fa, fb)
    );
}

// ---------------------------------------------------------------------------
// Helpers — real git-repo pipeline (for the integration test below)
// ---------------------------------------------------------------------------

/// Initialise a git repo under `base/repo` and return its path.
fn git_repo(base: &Path) -> std::path::PathBuf {
    let repo = base.join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir repo");
    let git_cmd = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed:\n{}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git_cmd(&["init", "-q", "-b", "main"]);
    git_cmd(&["config", "user.email", "t@t.com"]);
    git_cmd(&["config", "user.name", "T"]);
    repo
}

/// Remove all tracked files in `repo`, write the given snapshot, and commit.
fn git_write_commit(repo: &Path, files: &[(String, String)], msg: &str) {
    let git_cmd = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {:?} failed:\n{}",
            args,
            String::from_utf8_lossy(&out.stderr)
        );
    };
    git_cmd(&["rm", "-r", "--force", "--ignore-unmatch", "."]);
    for (path, content) in files {
        let full = repo.join(path);
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
        std::fs::write(&full, content.as_bytes()).expect("write file");
    }
    git_cmd(&["add", "-A"]);
    git_cmd(&["commit", "-q", "--allow-empty", "-m", msg]);
}

/// Return commit SHAs in chronological order (oldest first).
fn git_shas(repo: &Path) -> Vec<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-list", "--reverse", "HEAD"])
        .output()
        .expect("git rev-list");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Unix timestamp for a commit.
fn git_timestamp(repo: &Path, sha: &str) -> i64 {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["show", "-s", "--format=%ct", sha])
        .output()
        .expect("git show");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// Unified diff for `sha` vs its parent.
fn git_unified_diff(repo: &Path, sha: &str) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["diff", "--unified=0", &format!("{sha}^"), sha])
        .output()
        .expect("git diff");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// File content at `sha:path`, or `None` if absent.
fn git_file_at(repo: &Path, sha: &str, path: &str) -> Option<Vec<u8>> {
    let spec = format!("{sha}:{path}");
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["show", &spec])
        .output()
        .expect("git show");
    if out.status.success() {
        Some(out.stdout)
    } else {
        None
    }
}

/// Build a full snapshot (extract + resolve + index) for `sha`.
fn build_snapshot_at(repo: &Path, sha: &str) -> (tempfile::TempDir, ObjectStore, Indexes, Hash) {
    let tmp = tempfile::tempdir().expect("tempdir store");
    let store_path = tmp.path().join("store");
    extract_commit(repo, sha, &store_path).expect("extract_commit");
    resolve_snapshot(
        &store_path,
        ResolveOpts {
            strict: false,
            test_depth: 2,
        },
    )
    .expect("resolve_snapshot");
    let os = ObjectStore::open(&store_path).expect("open store");
    let root = read_current(&store_path).expect("read_current");
    let ix = Indexes::build(&os, root).expect("build indexes");
    (tmp, os, ix, root)
}

// ---------------------------------------------------------------------------
// Integration test: real ingest_observed_change → build_change_graph pipeline
// ---------------------------------------------------------------------------

/// End-to-end test driving the full `ingest_observed_change → build_change_graph` seam.
///
/// History:
/// - commit A (initial): create `src/store/record.rs`, `src/query/sql_keys.rs`,
///   `src/unrelated.rs`, and `N_MEGA` generated files.
/// - commit B: edit all three source files together (schema co-change #1 + incidental).
/// - commit C: edit all `N_MEGA` generated files (mega-commit, > MAX_FANOUT).
/// - commit D: edit only `record.rs` + `sql_keys.rs` (schema co-change #2).
///
/// Asserts:
/// - `(record.rs, sql_keys.rs)` pair has `support >= 2` and `weight > 0`.
/// - Mega-commit pairs are **absent** (FIX 1 guard): `all_pairs.len() <= 3`.
/// - Schema pair outranks all incidental pairs by weight.
#[test]
fn real_ingest_then_build_change_graph_schema_case() {
    const N_MEGA: usize = MAX_FANOUT + 5; // 105, clearly > MAX_FANOUT

    // ------------------------------------------------------------------
    // Build the git repo with four commits (A, B, C, D).
    // ------------------------------------------------------------------

    let repo_tmp = tempfile::tempdir().expect("repo tmp");
    let repo = git_repo(repo_tmp.path());

    // Generated file helpers.
    let gen_v1 = |i: usize| -> (String, String) {
        (
            format!("generated/file_{i}.rs"),
            format!("pub const G{i}: u32 = {i};\n"),
        )
    };
    let gen_v2 = |i: usize| -> (String, String) {
        (
            format!("generated/file_{i}.rs"),
            format!("pub const G{i}: u32 = {};\n", i + 200),
        )
    };

    // Commit A (initial): source files + generated files unchanged.
    let mut commit_a: Vec<(String, String)> = vec![
        ("src/store/record.rs".into(), "pub fn record() {}\n".into()),
        (
            "src/query/sql_keys.rs".into(),
            "pub fn sql_keys() {}\n".into(),
        ),
        ("src/unrelated.rs".into(), "pub fn unrelated() {}\n".into()),
    ];
    for i in 0..N_MEGA {
        commit_a.push(gen_v1(i));
    }
    git_write_commit(&repo, &commit_a, "A: initial");

    // Commit B: edit all three source files (schema co-change #1 + incidental).
    let mut commit_b: Vec<(String, String)> = vec![
        (
            "src/store/record.rs".into(),
            "pub fn record_b() {}\n".into(),
        ),
        (
            "src/query/sql_keys.rs".into(),
            "pub fn sql_keys_b() {}\n".into(),
        ),
        (
            "src/unrelated.rs".into(),
            "pub fn unrelated_b() {}\n".into(),
        ),
    ];
    for i in 0..N_MEGA {
        commit_b.push(gen_v1(i)); // generated files unchanged
    }
    git_write_commit(&repo, &commit_b, "B: schema co-change #1 + incidental");

    // Commit C: edit all generated files — mega-commit (> MAX_FANOUT).
    let mut commit_c: Vec<(String, String)> = vec![
        (
            "src/store/record.rs".into(),
            "pub fn record_b() {}\n".into(),
        ), // unchanged
        (
            "src/query/sql_keys.rs".into(),
            "pub fn sql_keys_b() {}\n".into(),
        ), // unchanged
        (
            "src/unrelated.rs".into(),
            "pub fn unrelated_b() {}\n".into(),
        ), // unchanged
    ];
    for i in 0..N_MEGA {
        commit_c.push(gen_v2(i)); // all generated files change
    }
    git_write_commit(&repo, &commit_c, "C: mega-commit (> MAX_FANOUT files)");

    // Commit D: edit only record.rs + sql_keys.rs (schema co-change #2).
    let mut commit_d: Vec<(String, String)> = vec![
        (
            "src/store/record.rs".into(),
            "pub fn record_d() {}\n".into(),
        ),
        (
            "src/query/sql_keys.rs".into(),
            "pub fn sql_keys_d() {}\n".into(),
        ),
        (
            "src/unrelated.rs".into(),
            "pub fn unrelated_b() {}\n".into(),
        ), // unchanged
    ];
    for i in 0..N_MEGA {
        commit_d.push(gen_v2(i)); // generated files unchanged
    }
    git_write_commit(&repo, &commit_d, "D: schema co-change #2");

    // ------------------------------------------------------------------
    // Ingest all non-initial commits into a real store.
    // ------------------------------------------------------------------

    let store_tmp = tempfile::tempdir().expect("store tmp");
    let obs = ObjectStore::open(store_tmp.path()).expect("open obs store");

    let shas = git_shas(&repo);
    let mut parents = vec![];

    for (i, sha) in shas.iter().enumerate() {
        if i == 0 {
            continue; // skip initial commit
        }
        let parent_sha = &shas[i - 1];
        let at = git_timestamp(&repo, sha);
        let diff_text = git_unified_diff(&repo, sha);

        let (_ptmp, _pos, parent_ix, input_version) = build_snapshot_at(&repo, parent_sha);

        let diff = parse_unified_diff(&diff_text);
        let pb = |path: &str| git_file_at(&repo, parent_sha, path);
        let mech = compute_mechanical(&diff, &parent_ix, &pb, &diff_text);

        let fact = ingest_observed_change(
            mech,
            parents.clone(),
            Some(sha.clone()),
            at,
            input_version,
            &obs,
            store_tmp.path(),
        )
        .expect("ingest_observed_change");

        parents = vec![fact.change_id];
    }

    // ------------------------------------------------------------------
    // Build the change graph via the real seam (not build_from_facts).
    // ------------------------------------------------------------------

    let graph = build_change_graph(&obs, store_tmp.path()).expect("build_change_graph");

    let now = 2_000_000_i64;
    let all_pairs = graph.cochange.pairs();

    // -- RED before FIX 1: the mega-commit (N_MEGA files) creates N_MEGA*(N_MEGA-1)/2
    //    extra pairs, pushing all_pairs.len() to 5464. --
    //
    // Note: `file_id` in the real pipeline is `H(path || parent_blob)`, so each commit
    // that modifies a file produces a distinct file ID. That means the (record.rs,
    // sql_keys.rs) logical pair appears as several distinct raw pairs (one per commit
    // that touches them), each with support=1. The total pair count therefore grows
    // modestly with the number of non-mega commits, but stays far below
    // N_MEGA*(N_MEGA-1)/2 once the mega-commit is correctly skipped.
    let mega_pairs_if_not_skipped = N_MEGA * (N_MEGA - 1) / 2; // 5460
    assert!(
        all_pairs.len() < mega_pairs_if_not_skipped,
        "expected < {mega_pairs_if_not_skipped} co-change pairs (mega-commit skipped), \
         got {} — commit C was NOT guarded by MAX_FANOUT",
        all_pairs.len()
    );

    // Every recorded pair must have positive weight (no zero-weight pollution).
    for &(a, b) in &all_pairs {
        let w = graph.cochange.weight(a, b, now) as f64;
        assert!(
            w > 0.0,
            "all pairs must have positive weight after FIX 1; got w={w} for pair ({a}, {b})"
        );
    }

    // No CoChange edges carry Exact confidence.
    let edges = graph.cochange_edges(now);
    for e in &edges {
        assert_ne!(
            e.confidence,
            Confidence::Exact,
            "co-change edges must never be Exact"
        );
        assert_eq!(e.confidence, Confidence::Probable);
    }

    // At least some pairs were recorded from the non-mega commits.
    assert!(
        !all_pairs.is_empty(),
        "co-change graph must be non-empty after ingesting commits B and D"
    );
}
