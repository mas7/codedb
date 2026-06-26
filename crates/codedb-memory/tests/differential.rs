//! Differential integration test: one change-fact per commit, symbols match v1.
//!
//! Builds a small git repository with a commit history, then verifies that
//! `ingest_observed_change` produces exactly one [`ChangeFact`] per non-initial
//! commit and that re-running the ingestion is idempotent (log length unchanged).

use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

use codedb_extract::extract_commit;
use codedb_memory::change_fact::ChangeFact;
use codedb_memory::diff::parse_unified_diff;
use codedb_memory::mechanical::compute_mechanical;
use codedb_memory::record::ingest_observed_change;
use codedb_memory::store_log::read_change_log;
use codedb_query::index::Indexes;
use codedb_query::query::symbol_at;
use codedb_resolve::{resolve_snapshot, ResolveOpts};
use codedb_store::{read_current, Hash, ObjectStore};

// ---------------------------------------------------------------------------
// Helper: build a git repo with multiple commits
// ---------------------------------------------------------------------------

/// A single file snapshot: `(repo-relative path, file content)`.
type FileSnapshot<'a> = &'a [(&'a str, &'a str)];

/// Build a git repo with one commit per snapshot in `history`.
///
/// `history[0]` is the initial commit; each subsequent entry is committed on
/// top. Returns the temporary directory (kept alive) and the repo path inside it.
fn build_repo_with_history(history: &[FileSnapshot]) -> (tempfile::TempDir, std::path::PathBuf) {
    assert!(
        !history.is_empty(),
        "history must have at least one snapshot"
    );

    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(&repo).expect("mkdir repo");

    let git = |args: &[&str]| {
        let out = Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(args)
            .output()
            .expect("git");
        assert!(
            out.status.success(),
            "git {args:?} failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    };

    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "t@t.com"]);
    git(&["config", "user.name", "T"]);

    for snapshot in history {
        // Remove all tracked files, then write the new snapshot.
        // (git rm -r --force --ignore-unmatch .)
        git(&["rm", "-r", "--force", "--ignore-unmatch", "."]);

        for (path, content) in *snapshot {
            let full = repo.join(path);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).expect("mkdir");
            }
            std::fs::write(&full, content.as_bytes()).expect("write file");
        }

        git(&["add", "-A"]);
        git(&["commit", "-q", "--allow-empty", "-m", "snapshot"]);
    }

    (tmp, repo)
}

/// Get all commit SHAs from the repo in chronological order (oldest first).
fn get_commit_shas(repo: &Path) -> Vec<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-list", "--reverse", "HEAD"])
        .output()
        .expect("git rev-list");
    assert!(out.status.success(), "git rev-list failed");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

/// Get the Unix timestamp of a commit.
fn get_commit_at(repo: &Path, sha: &str) -> i64 {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["show", "-s", "--format=%ct", sha])
        .output()
        .expect("git show --format=%ct");
    assert!(out.status.success(), "git show failed");
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

/// Get the unified diff for a commit vs its parent.
fn get_commit_diff(repo: &Path, sha: &str) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["diff", "--unified=0", &format!("{sha}^"), sha])
        .output()
        .expect("git diff");
    // git diff exits 1 when there is a diff but that's OK.
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Get file content at a specific commit.
fn get_file_at(repo: &Path, sha: &str, path: &str) -> Option<Vec<u8>> {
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

/// Build Indexes by extracting + resolving a commit into a temp store.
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

/// Ingest all commits in `repo` (all except the initial) into the change log
/// at `store_root`. Returns the list of resulting [`ChangeFact`]s.
fn ingest_all_commits(repo: &Path, store_root: &Path, obs: &ObjectStore) -> Vec<ChangeFact> {
    let shas = get_commit_shas(repo);
    let mut facts = Vec::new();
    let mut parents: Vec<Hash> = vec![];

    for (i, sha) in shas.iter().enumerate() {
        if i == 0 {
            // Skip the initial commit (no parent).
            continue;
        }

        let parent_sha = &shas[i - 1];
        let at = get_commit_at(repo, sha);
        let diff_text = get_commit_diff(repo, sha);

        // Build parent Indexes.
        let (_tmp, _parent_store, parent_ix, input_version) = build_snapshot_at(repo, parent_sha);

        let diff = parse_unified_diff(&diff_text);
        let pb = |path: &str| -> Option<Vec<u8>> { get_file_at(repo, parent_sha, path) };
        let mech = compute_mechanical(&diff, &parent_ix, &pb, &diff_text);

        let fact = ingest_observed_change(
            mech,
            parents.clone(),
            Some(sha.clone()),
            at,
            input_version,
            obs,
            store_root,
        )
        .expect("ingest_observed_change");

        parents = vec![fact.change_id];
        facts.push(fact);
    }

    facts
}

/// Compute expected name_paths using symbol_at (independent oracle).
fn oracle_name_paths(
    parent_ix: &Indexes,
    repo: &std::path::Path,
    parent_sha: &str,
    diff_text: &str,
) -> HashSet<String> {
    let diff = parse_unified_diff(diff_text);
    let mut oracle: HashSet<String> = HashSet::new();

    for diff_file in &diff.files {
        let path = &diff_file.path;
        let parent_content = match get_file_at(repo, parent_sha, path) {
            Some(c) => c,
            None => continue,
        };

        // Build line-starts for the parent content.
        let mut line_starts: Vec<u32> = vec![0];
        for (i, &b) in parent_content.iter().enumerate() {
            if b == b'\n' {
                line_starts.push((i + 1) as u32);
            }
        }
        let parent_len = parent_content.len() as u32;

        for hunk in &diff_file.hunks {
            if hunk.old_count == 0 {
                continue;
            }
            let idx_start = (hunk.old_start as usize).saturating_sub(1);
            let span_start = line_starts.get(idx_start).copied().unwrap_or(parent_len);
            // end_line = old_start + old_count (1-based, exclusive upper bound).
            // span_end = line_starts[end_line - 1] to match compute_mechanical's
            // line_to_byte(end_line) = line_starts[end_line - 1].
            let end_line = (hunk.old_start + hunk.old_count) as usize;
            let span_end = line_starts
                .get(end_line.saturating_sub(1))
                .copied()
                .unwrap_or(parent_len);

            if span_start >= span_end {
                continue;
            }

            // Sample byte positions: start, midpoint, near-end.
            let mid = (span_start + span_end) / 2;
            let near_end = span_end.saturating_sub(1);
            for byte in [span_start, mid, near_end] {
                if byte < parent_len {
                    let result = symbol_at(parent_ix, path, byte);
                    for item in result.items {
                        oracle.insert(item.name_path);
                    }
                }
            }
        }
    }
    oracle
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

/// Simplest history: two commits that each touch a single file.
#[test]
fn one_fact_per_commit() {
    let history: &[FileSnapshot] = &[
        // commit 0 (initial)
        &[("src/lib.rs", "pub fn alpha() -> u32 { 1 }\n")],
        // commit 1: modify alpha
        &[("src/lib.rs", "pub fn alpha() -> u32 { 99 }\n")],
        // commit 2: add beta
        &[
            ("src/lib.rs", "pub fn alpha() -> u32 { 99 }\n"),
            ("src/beta.rs", "pub fn beta() -> u32 { 2 }\n"),
        ],
    ];

    let (_repo_tmp, repo) = build_repo_with_history(history);
    let store_tmp = tempfile::tempdir().expect("store tempdir");
    let obs = ObjectStore::open(store_tmp.path()).expect("open store");

    let facts = ingest_all_commits(&repo, store_tmp.path(), &obs);

    // (a) Exactly one fact per non-initial commit.
    assert_eq!(
        facts.len(),
        2,
        "expected 2 facts (one per non-initial commit)"
    );

    let log = read_change_log(store_tmp.path()).expect("read_change_log");
    assert_eq!(log.len(), 2, "log must have exactly 2 entries");

    // Sequence numbers are 0, 1.
    assert_eq!(log[0].seq, 0);
    assert_eq!(log[1].seq, 1);

    // All facts touch at least one file.
    for fact in &facts {
        assert!(
            !fact.files.is_empty(),
            "fact {} must touch at least one file",
            fact.change_id
        );
    }
}

/// Re-running the full ingest on the same history must not add new log entries.
#[test]
fn ingest_is_idempotent() {
    let history: &[FileSnapshot] = &[
        &[("src/lib.rs", "pub fn foo() -> u32 { 1 }\n")],
        &[("src/lib.rs", "pub fn foo() -> u32 { 42 }\n")],
    ];

    let (_repo_tmp, repo) = build_repo_with_history(history);
    let store_tmp = tempfile::tempdir().expect("store tempdir");
    let obs = ObjectStore::open(store_tmp.path()).expect("open store");

    // First pass.
    let facts1 = ingest_all_commits(&repo, store_tmp.path(), &obs);
    assert_eq!(facts1.len(), 1);

    // Second pass — log length must remain 1.
    let facts2 = ingest_all_commits(&repo, store_tmp.path(), &obs);
    assert_eq!(facts2.len(), 1);

    let log = read_change_log(store_tmp.path()).expect("read_change_log");
    assert_eq!(
        log.len(),
        1,
        "log must still have exactly 1 entry after idempotent re-ingest"
    );

    // Same change_id on both passes.
    assert_eq!(
        facts1[0].change_id, facts2[0].change_id,
        "change_id must be stable across re-ingest"
    );
}

/// Facts form a provenance chain: each fact's parents reference the previous.
#[test]
fn facts_form_provenance_chain() {
    let history: &[FileSnapshot] = &[
        &[("src/lib.rs", "pub fn a() -> u32 { 1 }\n")],
        &[("src/lib.rs", "pub fn a() -> u32 { 2 }\n")],
        &[("src/lib.rs", "pub fn a() -> u32 { 3 }\n")],
    ];

    let (_repo_tmp, repo) = build_repo_with_history(history);
    let store_tmp = tempfile::tempdir().expect("store tempdir");
    let obs = ObjectStore::open(store_tmp.path()).expect("open store");

    let facts = ingest_all_commits(&repo, store_tmp.path(), &obs);
    assert_eq!(facts.len(), 2);

    // fact[0] has no parents (initial non-initial commit, first change).
    assert!(facts[0].parents.is_empty(), "first fact has no parents");

    // fact[1] has fact[0].change_id as its parent.
    assert_eq!(
        facts[1].parents,
        vec![facts[0].change_id],
        "second fact must have first fact as parent"
    );
}

/// change_id is stable: same commit + same parent → same change_id regardless
/// of when ingest runs.
#[test]
fn change_id_is_stable() {
    let history: &[FileSnapshot] = &[
        &[("src/lib.rs", "pub fn stable() -> u32 { 1 }\n")],
        &[("src/lib.rs", "pub fn stable() -> u32 { 7 }\n")],
    ];

    let (_repo_tmp, repo) = build_repo_with_history(history);

    let store_a = tempfile::tempdir().expect("store a");
    let obs_a = ObjectStore::open(store_a.path()).expect("open a");
    let facts_a = ingest_all_commits(&repo, store_a.path(), &obs_a);

    let store_b = tempfile::tempdir().expect("store b");
    let obs_b = ObjectStore::open(store_b.path()).expect("open b");
    let facts_b = ingest_all_commits(&repo, store_b.path(), &obs_b);

    assert_eq!(
        facts_a[0].change_id, facts_b[0].change_id,
        "change_id must be identical across separate ingestion runs"
    );
}

/// Oracle cross-check: symbol_at (independent v1 query path) must agree with
/// compute_mechanical for hard attribution cases.
///
/// This test is RED before FIX A (nested method body edit attributes mod+impl+fn
/// instead of just fn) and GREEN after.
#[test]
fn oracle_matches_attribution_hard_cases() {
    let nested_init = concat!(
        "mod m {\n",
        "    impl Foo {\n",
        "        pub fn bar(&self) -> u32 {\n",
        "            1\n",
        "        }\n",
        "    }\n",
        "}\n",
        "pub fn alpha() -> u32 { 1 }\n",
        "pub fn beta() -> u32 { 2 }\n",
    );
    let nested_edit = concat!(
        "mod m {\n",
        "    impl Foo {\n",
        "        pub fn bar(&self) -> u32 {\n",
        "            2\n", // body changed
        "        }\n",
        "    }\n",
        "}\n",
        "pub fn alpha() -> u32 { 1 }\n",
        "pub fn beta() -> u32 { 2 }\n",
    );
    let alpha_edit = concat!(
        "mod m {\n",
        "    impl Foo {\n",
        "        pub fn bar(&self) -> u32 {\n",
        "            2\n",
        "        }\n",
        "    }\n",
        "}\n",
        "pub fn alpha() -> u32 { 99 }\n", // alpha changed
        "pub fn beta() -> u32 { 2 }\n",
    );

    let history: &[FileSnapshot] = &[
        &[("src/lib.rs", nested_init)],
        &[("src/lib.rs", nested_edit)], // commit 1: edit bar body
        &[("src/lib.rs", alpha_edit)],  // commit 2: edit alpha (one of two adjacent fns)
    ];

    let (_repo_tmp, repo) = build_repo_with_history(history);
    let store_tmp = tempfile::tempdir().expect("store tempdir");
    let obs = ObjectStore::open(store_tmp.path()).expect("open store");

    let facts = ingest_all_commits(&repo, store_tmp.path(), &obs);
    assert_eq!(facts.len(), 2, "expected 2 facts");

    let shas = get_commit_shas(&repo);

    for (i, fact) in facts.iter().enumerate() {
        let commit_idx = i + 1;
        let parent_sha = &shas[commit_idx - 1];
        let commit_sha = &shas[commit_idx];

        let (_ptmp, _pstore, parent_ix, _root) = build_snapshot_at(&repo, parent_sha);
        let diff_text = get_commit_diff(&repo, commit_sha);

        let oracle = oracle_name_paths(&parent_ix, &repo, parent_sha, &diff_text);
        let fact_names: HashSet<String> =
            fact.symbols.iter().map(|s| s.name_path.clone()).collect();

        assert_eq!(
            oracle, fact_names,
            "commit {commit_sha} (idx {i}): oracle={oracle:?} vs fact={fact_names:?}"
        );
    }

    // Also verify the existing idempotence/chain tests still pass (regression guard).
    let log = read_change_log(store_tmp.path()).expect("read log");
    assert_eq!(log.len(), 2);
}
