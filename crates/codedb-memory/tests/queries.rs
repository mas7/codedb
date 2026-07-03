//! Phase-03 integration tests: differential oracle, untraced honesty, freshness.
//!
//! # Test coverage
//!
//! 1. **Differential (`git log --follow` oracle)**: builds a real git repo,
//!    ingests all commits via `ingest_observed_change`, builds the change graph,
//!    and asserts `changed_by(file)` commit set matches `git log --follow
//!    --format=%H -- <file>`.  **Modulo**: the initial commit has no parent and
//!    is excluded from ingestion (no diff to process), so it is also removed
//!    from the oracle set before comparison.
//!
//! 2. **Untraced honesty**: ingests all commits as observed (untraced), then
//!    appends one Rich fact manually (traced), and asserts `untraced_changes`
//!    returns exactly the observed ones and `trace_rate` is correct.
//!    **Deviation**: a Rich fact is built manually via `append_change` to avoid
//!    the complex barrier + EffectiveView setup required by `record_change_rich`.
//!    This validly tests `untraced_changes` / `trace_rate` — what matters is the
//!    provenance field, not which code path set it.
//!
//! 3. **Freshness lineage**: a reason on a symbol later superseded shows
//!    `freshness == Stale` in the lineage entry; an un-superseded reason shows
//!    `Applies`.

use std::collections::HashSet;
use std::path::Path;
use std::process::Command;

use codedb_extract::extract_commit;
use codedb_memory::{
    change_fact::{
        ChangeFact, FileChange, FileOp, Provenance, Reason, SuiteStatus, SymbolChange,
        SymbolChangeKind, Verification,
    },
    change_graph::{build_change_graph, build_from_facts, persist_change_graph},
    diff::parse_unified_diff,
    edges::Target,
    freshness_bridge::ReasonFreshness,
    mechanical::compute_mechanical,
    queries::{
        changed_by::changed_by,
        lineage::lineage,
        registry::registry,
        untraced::{trace_rate, untraced_changes, Scope},
    },
    record::ingest_observed_change,
    store_log::append_change,
    view::load_memory_view,
};
use codedb_query::index::Indexes;
use codedb_resolve::{resolve_snapshot, ResolveOpts};
use codedb_store::{read_current, Hash, ObjectStore};

// ---------------------------------------------------------------------------
// Test helpers (shared with differential.rs)
// ---------------------------------------------------------------------------

fn git_cmd(repo: &Path, args: &[&str]) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .output()
        .expect("git command failed");
    assert!(
        out.status.success(),
        "git {args:?} failed:\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

/// Build a temporary git repo with one commit per file-snapshot.
fn build_repo(history: &[&[(&str, &str)]]) -> (tempfile::TempDir, std::path::PathBuf) {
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
            "git {args:?} failed:\n{}",
            String::from_utf8_lossy(&out.stderr)
        );
    };

    git(&["init", "-q", "-b", "main"]);
    git(&["config", "user.email", "t@t.com"]);
    git(&["config", "user.name", "T"]);

    for snapshot in history {
        git(&["rm", "-r", "--force", "--ignore-unmatch", "."]);
        for (path, content) in *snapshot {
            let full = repo.join(path);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).expect("mkdir");
            }
            std::fs::write(&full, content.as_bytes()).expect("write");
        }
        git(&["add", "-A"]);
        git(&["commit", "-q", "--allow-empty", "-m", "snapshot"]);
    }

    (tmp, repo)
}

fn get_commit_shas(repo: &Path) -> Vec<String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["rev-list", "--reverse", "HEAD"])
        .output()
        .expect("rev-list");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

fn get_commit_at(repo: &Path, sha: &str) -> i64 {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["show", "-s", "--format=%ct", sha])
        .output()
        .expect("show --format=%ct");
    assert!(out.status.success());
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .next()
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(0)
}

fn get_commit_diff(repo: &Path, sha: &str) -> String {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["diff", "--unified=0", &format!("{sha}^"), sha])
        .output()
        .expect("git diff");
    String::from_utf8_lossy(&out.stdout).into_owned()
}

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

/// Ingest all non-initial commits in `repo` into the change log at `store_root`.
fn ingest_all(repo: &Path, store_root: &Path, obs: &ObjectStore) -> Vec<ChangeFact> {
    let shas = get_commit_shas(repo);
    let mut facts = Vec::new();
    let mut parents: Vec<Hash> = vec![];

    for (i, sha) in shas.iter().enumerate() {
        if i == 0 {
            continue; // no parent → no diff → skip
        }
        let parent_sha = &shas[i - 1];
        let at = get_commit_at(repo, sha);
        let diff_text = get_commit_diff(repo, sha);

        let (_tmp, _pstore, parent_ix, input_version) = build_snapshot_at(repo, parent_sha);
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

// ---------------------------------------------------------------------------
// Task 4a: git-log differential oracle
// ---------------------------------------------------------------------------

/// `changed_by(file)` commit set must equal `git log --follow --format=%H -- <file>`
/// modulo the initial commit (which has no diff parent and is excluded from ingestion).
///
/// # File-hash semantics
///
/// File IDs are taken from the parent snapshot (`parent_ix.path_to_file[path]`),
/// meaning the same path has a different hash in each snapshot version.  This
/// is the correct content-addressed design — a file's identity changes when its
/// content changes.  To find ALL changes to a given PATH we union the
/// `changed_by` results across all hashes that path appeared under, which is
/// exactly what a lineage-aware client would do.
///
/// This test verifies that the union of `changed_by` over all per-snapshot
/// hashes for `src/lib.rs` matches the `git log --follow` oracle.
#[test]
fn differential_changed_by_matches_git_log_follow() {
    // Build a repo: 3 snapshots.
    // src/only_once.rs is Added in commit 1 with the same content in commit 2
    // (no diff entry for it in commit 2), making it a discriminating target:
    // a target-blind changed_by would include commit 2, but the real one must not.
    let history: Vec<&[(&str, &str)]> = vec![
        &[("src/lib.rs", "fn foo() {}")],
        &[
            ("src/lib.rs", "fn foo() { 1 }"),
            ("src/mod.rs", "mod a;"),
            ("src/only_once.rs", "fn only() {}"), // added only in this commit
        ],
        &[
            ("src/lib.rs", "fn foo() { 2 }"),
            ("src/mod.rs", "mod a; mod b;"),
            ("src/only_once.rs", "fn only() {}"), // same content — no diff entry in commit 2
        ],
    ];
    let (repo_tmp, repo) = build_repo(&history);

    let store_tmp = tempfile::tempdir().expect("store tempdir");
    let store_root = store_tmp.path().to_path_buf();
    std::fs::create_dir_all(store_root.join("objects")).expect("mkdir objects");
    let os = ObjectStore::open(&store_root).expect("open store");

    let facts = ingest_all(&repo, &store_root, &os);
    assert!(!facts.is_empty(), "must have ingested at least one change");

    // Build + persist change graph.
    let graph = build_change_graph(&os, &store_root).expect("build_change_graph");
    persist_change_graph(&store_root, &graph).expect("persist_change_graph");

    // Load MemoryView.
    let view = load_memory_view(&os, &store_root).expect("load_memory_view");

    // Collect ALL distinct file hashes for "src/lib.rs" across all facts.
    // Each snapshot version of the file has a different hash (content-addressed).
    let lib_rs_hashes: HashSet<Hash> = facts
        .iter()
        .flat_map(|f| f.files.iter())
        .filter(|fc| fc.path == "src/lib.rs")
        .map(|fc| fc.file)
        .collect();
    assert!(
        !lib_rs_hashes.is_empty(),
        "src/lib.rs must appear in ingested facts"
    );

    // Union changed_by results across all per-snapshot hashes for src/lib.rs.
    // This is the correct way to find all historical changes to a path given
    // the content-addressed file identity model.
    let graph_commits: HashSet<String> = lib_rs_hashes
        .iter()
        .flat_map(|&h| {
            changed_by(&view, &Target::File(h))
                .into_iter()
                .filter_map(|r| r.commit)
        })
        .collect();

    // Independent oracle: git log --follow --format=%H -- src/lib.rs
    // Modulo: the initial commit (no diff parent) is excluded from ingestion.
    let all_shas = get_commit_shas(&repo);
    let initial_sha = &all_shas[0];

    let git_log_output = git_cmd(
        &repo,
        &["log", "--follow", "--format=%H", "--", "src/lib.rs"],
    );
    let oracle_commits: HashSet<String> = git_log_output
        .lines()
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        // Exclude the initial commit (documented modulo).
        .filter(|sha| sha != initial_sha)
        .collect();

    assert_eq!(
        graph_commits, oracle_commits,
        "union of changed_by(src/lib.rs hashes) commit set must equal \
         git log --follow oracle (modulo initial commit).\n\
         Graph: {graph_commits:?}\nOracle: {oracle_commits:?}"
    );

    // --- Discriminating assertion: src/only_once.rs ---
    //
    // `only_once.rs` is Added in commit 1 and kept UNCHANGED (same content) in
    // commit 2.  Its diff entry appears only in facts[0].  A target-blind
    // `changed_by` (returning all commits for any target) would include commit 2
    // and fail this assertion.
    //
    // File hash for an added file in compute_mechanical:
    //   `parent_ix.path_to_file.get(path).unwrap_or_else(|| Hash::of(path.as_bytes()))`.
    // Since commit 0 (the parent of commit 1) has no `src/only_once.rs`, its
    // hash in facts[0] is `Hash::of("src/only_once.rs".as_bytes())`.
    let commit2_sha = facts[1]
        .commit
        .as_deref()
        .expect("fact 1 must have commit sha");

    let only_once_hashes: HashSet<Hash> = facts
        .iter()
        .flat_map(|f| f.files.iter())
        .filter(|fc| fc.path == "src/only_once.rs")
        .map(|fc| fc.file)
        .collect();
    assert!(
        !only_once_hashes.is_empty(),
        "src/only_once.rs must appear in at least one ingested fact"
    );

    let only_once_commits: HashSet<String> = only_once_hashes
        .iter()
        .flat_map(|&h| {
            changed_by(&view, &Target::File(h))
                .into_iter()
                .filter_map(|r| r.commit)
        })
        .collect();

    assert!(
        !only_once_commits.contains(commit2_sha),
        "changed_by(only_once.rs) must NOT include commit 2 which did not touch it \
         (target-blind implementations fail here)"
    );

    drop(repo_tmp); // keep alive until here
}

// ---------------------------------------------------------------------------
// Task 4b: untraced honesty
// ---------------------------------------------------------------------------

/// After all-observed ingest + one manually-appended Rich fact, `untraced_changes`
/// returns exactly the observed ones and `trace_rate` matches.
///
/// **Note**: The Rich fact is built directly (via `append_change`) rather than via
/// `record_change_rich` to avoid the complex barrier+EffectiveView setup.  This is
/// sufficient to test `untraced_changes` and `trace_rate`, which only inspect the
/// `provenance` field of the stored fact.
#[test]
fn untraced_honesty_observed_plus_rich() {
    let history: Vec<&[(&str, &str)]> = vec![
        &[("src/lib.rs", "fn a() {}")],
        &[("src/lib.rs", "fn a() { 1 }")],
        &[("src/lib.rs", "fn a() { 2 }")],
    ];
    let (repo_tmp, repo) = build_repo(&history);

    let store_tmp = tempfile::tempdir().expect("store tempdir");
    let store_root = store_tmp.path().to_path_buf();
    std::fs::create_dir_all(store_root.join("objects")).expect("mkdir objects");
    let os = ObjectStore::open(&store_root).expect("open store");

    // Ingest all commits as observed.
    let observed_facts = ingest_all(&repo, &store_root, &os);
    let n_observed = observed_facts.len();
    assert!(n_observed >= 2, "need at least 2 observed facts");

    // Append one Rich fact manually (simulates a narrated change).
    let diff_blob = Hash::of(b"rich-diff");
    let iv = Hash::of(b"snap-rich");
    let file_h = Hash::of(b"rich-file");
    let sym_h = Hash::of(b"rich-sym");
    let rich_files = vec![FileChange {
        file: file_h,
        path: "src/rich.rs".into(),
        op: FileOp::Added,
        hunks: vec![],
        churn: 3,
    }];
    let rich_syms = vec![SymbolChange {
        symbol: sym_h,
        name_path: "crate::rich_fn".into(),
        kind: SymbolChangeKind::Added,
        confidence: codedb_resolve::Confidence::Exact,
    }];
    let rich_reason = Reason {
        intent: "Add rich function".into(),
        constraints: vec![],
        verification: Verification {
            tests_passed: vec![],
            suite_status: SuiteStatus::AllGreen,
            anchors_at_verify: vec![],
        },
    };
    let rich_id =
        ChangeFact::compute_change_id(&[], &None, &iv, &rich_files, &rich_syms, &diff_blob);
    let mut rich_fact = ChangeFact {
        change_id: rich_id,
        parents: vec![],
        commit: None,
        at: 9_999_999,
        seq: 0, // will be updated by append_change
        files: rich_files,
        symbols: rich_syms,
        diff_blob,
        input_version: iv,
        reason: Some(rich_reason),
        provenance: Provenance::Rich {
            agent: "test-agent".into(),
            session: "test-session".into(),
        },
    };
    let seq = append_change(&os, &store_root, &rich_fact)
        .expect("append rich")
        .expect("should be new");
    rich_fact.seq = seq;

    // Build + persist graph, load view.
    let graph = build_change_graph(&os, &store_root).expect("build graph");
    persist_change_graph(&store_root, &graph).expect("persist graph");
    let view = load_memory_view(&os, &store_root).expect("load view");

    // untraced_changes(All) must return exactly the observed facts.
    let untraced = untraced_changes(&view, &Scope::All);
    assert_eq!(
        untraced.len(),
        n_observed,
        "untraced_changes must return exactly the {n_observed} observed facts, got {}",
        untraced.len()
    );

    // All returned change IDs must match the observed set.
    let untraced_ids: HashSet<Hash> = untraced.iter().map(|r| r.change).collect();
    let observed_ids: HashSet<Hash> = observed_facts.iter().map(|f| f.change_id).collect();
    assert_eq!(
        untraced_ids, observed_ids,
        "untraced change IDs must match the observed fact IDs"
    );

    // The Rich fact must NOT appear in untraced.
    assert!(
        !untraced_ids.contains(&rich_fact.change_id),
        "Rich fact must not appear in untraced_changes"
    );

    // trace_rate must equal 1/(n_observed+1).
    let total = n_observed + 1;
    let expected_rate = 1.0 / total as f64;
    let actual_rate = trace_rate(&view);
    assert!(
        (actual_rate - expected_rate).abs() < 1e-10,
        "trace_rate must be {expected_rate:.6}, got {actual_rate:.6}"
    );

    drop(repo_tmp);
}

// ---------------------------------------------------------------------------
// Task 4c: freshness lineage
// ---------------------------------------------------------------------------

/// A reason on a symbol that a LATER change supersedes must show
/// `freshness == Stale` in the lineage entry; an un-superseded reason shows
/// `Applies`.
#[test]
fn freshness_lineage_stale_and_applies() {
    use codedb_memory::view::MemoryView;
    use std::collections::BTreeMap;

    let sym = Hash::of(b"sym_fresh_int");
    let file = Hash::of(b"file_fresh_int");

    let make_reason_for = |intent: &str| -> Reason {
        Reason {
            intent: intent.into(),
            constraints: vec![],
            verification: Verification {
                tests_passed: vec![],
                suite_status: SuiteStatus::AllGreen,
                anchors_at_verify: vec![],
            },
        }
    };

    let make_sig_fact = |seq: u64, seed: &str, reason: Option<Reason>| -> ChangeFact {
        let kind = if seq == 0 {
            SymbolChangeKind::Added
        } else {
            SymbolChangeKind::SignatureModified
        };
        let diff_blob = Hash::of(seed.as_bytes());
        let iv = Hash::of(b"snap");
        let files = vec![FileChange {
            file,
            path: "src/lib.rs".into(),
            op: FileOp::Modified,
            hunks: vec![],
            churn: 0,
        }];
        let syms = vec![SymbolChange {
            symbol: sym,
            name_path: "crate::foo".into(),
            kind,
            confidence: codedb_resolve::Confidence::Exact,
        }];
        let change_id = ChangeFact::compute_change_id(
            &[],
            &Some(seed.to_owned()),
            &iv,
            &files,
            &syms,
            &diff_blob,
        );
        let prov = if reason.is_some() {
            Provenance::Rich {
                agent: "a".into(),
                session: "s".into(),
            }
        } else {
            Provenance::Observed
        };
        ChangeFact {
            change_id,
            parents: vec![],
            commit: Some(seed.to_owned()),
            at: seq as i64 * 1000,
            seq,
            files,
            symbols: syms,
            diff_blob,
            input_version: iv,
            reason,
            provenance: prov,
        }
    };

    // fact0: Added (no prior → no SupersededBy), reason=r0
    // fact1: Sig (supersedes fact0), reason=r1
    // fact2: Sig (supersedes fact1), reason=r2
    let fact0 = make_sig_fact(0, "fi-0", Some(make_reason_for("r0")));
    let fact1 = make_sig_fact(1, "fi-1", Some(make_reason_for("r1")));
    let fact2 = make_sig_fact(2, "fi-2", Some(make_reason_for("r2")));

    let graph =
        build_from_facts(&[fact0.clone(), fact1.clone(), fact2.clone()]).expect("build_from_facts");

    let mut facts_map = BTreeMap::new();
    for f in &[&fact0, &fact1, &fact2] {
        facts_map.insert(f.change_id, (*f).clone());
    }
    let view = MemoryView {
        graph,
        facts: facts_map,
        by_seq: vec![fact0.change_id, fact1.change_id, fact2.change_id],
    };

    let result = lineage(&view, sym);
    // SupersededBy edges: (fact0→fact1) and (fact1→fact2).
    assert_eq!(result.len(), 2, "lineage must have 2 entries");

    // Newest first: fact2 (seq=2) then fact1 (seq=1).
    let entry2 = result
        .iter()
        .find(|e| e.change == fact2.change_id)
        .expect("fact2 entry");
    let entry1 = result
        .iter()
        .find(|e| e.change == fact1.change_id)
        .expect("fact1 entry");

    // fact2: not superseded → Applies.
    assert_eq!(
        entry2.freshness,
        ReasonFreshness::Applies,
        "fact2 (un-superseded) must show Applies"
    );

    // fact1: superseded by fact2 → Stale.
    assert_eq!(
        entry1.freshness,
        ReasonFreshness::Stale,
        "fact1 (superseded by fact2) must show Stale"
    );
}

// ---------------------------------------------------------------------------
// Task 4d: no-SQL invariant via registry
// ---------------------------------------------------------------------------

/// The query registry must expose exactly the 5 registered names, and there
/// must be no SQL surface (no raw-query export).
#[test]
fn no_sql_surface_registry_exact_five() {
    let reg = registry();
    assert_eq!(reg.len(), 5, "registry must have exactly 5 entries");

    let names: HashSet<&str> = reg.iter().map(|q| q.name).collect();
    for required in &[
        "lineage",
        "changed_by",
        "co_changed_with",
        "untraced_changes",
        "reason_applies",
    ] {
        assert!(names.contains(required), "registry missing '{required}'");
    }

    // The registry must not contain any SQL-related names.
    for q in reg {
        assert!(
            !q.name.contains("sql") && !q.name.contains("raw"),
            "registry must not expose SQL or raw query: {}",
            q.name
        );
    }
}
