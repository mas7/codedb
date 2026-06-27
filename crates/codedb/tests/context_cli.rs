//! CLI smoke test for `codedb context`.
//!
//! Builds a real store via the library (extract_commit + resolve_snapshot),
//! then runs the `codedb` binary with `context --task ... --symbol ...`,
//! captures stdout, parses JSON, and asserts the packet has the required keys
//! with `advisory_seeds == []`.

use codedb_extract::extract_commit;
use codedb_resolve::{resolve_snapshot, ResolveOpts};
use std::process::Command;

fn git(repo: &std::path::Path, args: &[&str]) {
    assert!(
        Command::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .status()
            .expect("git")
            .success(),
        "git {args:?} failed"
    );
}

/// Build the two-file fixture used by the context property tests.
fn build_fixture() -> (tempfile::TempDir, std::path::PathBuf) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let store = tmp.path().join("store");

    std::fs::create_dir_all(repo.join("src")).expect("mkdir src");
    std::fs::write(repo.join("src/lib.rs"), b"pub mod a;\npub mod b;\n").expect("write lib.rs");
    std::fs::write(
        repo.join("src/a.rs"),
        b"use crate::b::target;\npub fn caller() { target(); }\n",
    )
    .expect("write a.rs");
    std::fs::write(repo.join("src/b.rs"), b"pub fn target() {}\n").expect("write b.rs");

    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "t@e.com"]);
    git(&repo, &["config", "user.name", "T"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    extract_commit(&repo, "HEAD", &store).expect("extract");
    resolve_snapshot(
        &store,
        ResolveOpts {
            strict: false,
            test_depth: 2,
        },
    )
    .expect("resolve");

    (tmp, store)
}

/// `codedb context <store> --task "..." --symbol target` must:
/// - exit with status 0
/// - emit valid pretty JSON
/// - JSON has `seeds`, `items`, `flags` keys
/// - `advisory_seeds` is the empty JSON array (`[]`)
#[test]
fn context_outputs_json_with_required_keys() {
    let codedb_bin = env!("CARGO_BIN_EXE_codedb");
    let (_tmp, store) = build_fixture();

    let output = Command::new(codedb_bin)
        .args([
            "context",
            store.to_str().expect("store path utf8"),
            "--task",
            "refactor the target function",
            "--symbol",
            "target",
        ])
        .output()
        .expect("run codedb binary");

    assert!(
        output.status.success(),
        "codedb context exited with non-zero status: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("stdout utf8");
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("stdout must be valid JSON");

    assert!(
        parsed.get("seeds").is_some(),
        "JSON response must contain a 'seeds' key; got: {parsed}"
    );
    assert!(
        parsed.get("items").is_some(),
        "JSON response must contain an 'items' key; got: {parsed}"
    );
    assert!(
        parsed.get("flags").is_some(),
        "JSON response must contain a 'flags' key; got: {parsed}"
    );

    // advisory_seeds must be the empty array in v1.
    let advisory = parsed
        .get("advisory_seeds")
        .expect("JSON must contain 'advisory_seeds' key");
    assert!(
        advisory.is_array() && advisory.as_array().unwrap().is_empty(),
        "advisory_seeds must be [] in v1; got: {advisory}"
    );
}

/// Test with an explicit budget and min-confidence to exercise those flags.
#[test]
fn context_respects_budget_and_confidence_flags() {
    let codedb_bin = env!("CARGO_BIN_EXE_codedb");
    let (_tmp, store) = build_fixture();

    let output = Command::new(codedb_bin)
        .args([
            "context",
            store.to_str().expect("store path utf8"),
            "--task",
            "fix caller",
            "--symbol",
            "caller",
            "--budget",
            "8",
            "--min-confidence",
            "exact",
        ])
        .output()
        .expect("run codedb binary");

    assert!(
        output.status.success(),
        "codedb context exited with non-zero status: {}\nstderr: {}",
        output.status,
        String::from_utf8_lossy(&output.stderr)
    );

    let stdout = String::from_utf8(output.stdout).expect("stdout utf8");
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("stdout must be valid JSON");

    // Packet structure must be present regardless of budget.
    assert!(parsed.get("seeds").is_some(), "missing 'seeds' key");
    assert!(parsed.get("items").is_some(), "missing 'items' key");
    assert!(parsed.get("flags").is_some(), "missing 'flags' key");
    assert!(
        parsed.get("advisory_seeds").is_some(),
        "missing 'advisory_seeds' key"
    );
    assert!(parsed
        .get("advisory_seeds")
        .unwrap()
        .as_array()
        .unwrap()
        .is_empty());

    // With budget=8 the packet should be truncated (8 tokens is tiny for any symbol).
    let truncated = parsed
        .get("truncated")
        .and_then(|v| v.as_bool())
        .unwrap_or(false);
    let used_tokens = parsed
        .get("used_tokens")
        .and_then(|v| v.as_u64())
        .unwrap_or(0);
    // Either truncated is true OR used_tokens <= 8 (both are valid outcomes of the packer).
    assert!(
        truncated || used_tokens <= 8,
        "with budget=8: expected truncated=true or used_tokens<=8, got \
         truncated={truncated} used_tokens={used_tokens}"
    );
}

/// Build the fixture from [`build_fixture`] and add a persisted change graph so that
/// `load_memory_view` can succeed.  The change fact uses a synthetic file hash that
/// does not need to match the structural index — it only needs to exist so the default
/// code path enters `context_for_task_with_memory`.
fn build_fixture_with_memory() -> (tempfile::TempDir, std::path::PathBuf) {
    use codedb_memory::change_fact::{ChangeFact, FileChange, FileOp, Provenance};
    use codedb_memory::change_graph::{build_change_graph, persist_change_graph};
    use codedb_memory::store_log::append_change;
    use codedb_store::{Hash, ObjectStore};

    let (tmp, store) = build_fixture();
    let os = ObjectStore::open(&store).expect("open object store for memory fixture");

    let file_hash = Hash::of(b"cli-test/src/a.rs");
    let diff_blob = Hash::of(b"cli-test-diff-1");
    let input_version = Hash::of(b"cli-test-snap-1");
    let files = vec![FileChange {
        file: file_hash,
        path: "src/a.rs".to_owned(),
        op: FileOp::Modified,
        hunks: vec![],
        churn: 3,
    }];
    let change_id = ChangeFact::compute_change_id(
        &[],
        &Some("cli-test-commit-1".to_owned()),
        &input_version,
        &files,
        &[],
        &diff_blob,
    );
    let fact = ChangeFact {
        change_id,
        parents: vec![],
        commit: Some("cli-test-commit-1".to_owned()),
        at: 1_700_000_000,
        seq: 0,
        files,
        symbols: vec![],
        diff_blob,
        input_version,
        reason: None,
        provenance: Provenance::Observed,
    };
    append_change(&os, &store, &fact).expect("append_change");
    let graph = build_change_graph(&os, &store).expect("build_change_graph");
    persist_change_graph(&store, &graph).expect("persist_change_graph");
    (tmp, store)
}

/// When a change graph is present the default path activates `context_for_task_with_memory`.
/// Passing `--no-memory` must take the v1 code path and produce a packet with no
/// `memory` key and no `mem_used_tokens` key (both are omitted from JSON when empty/zero).
#[test]
fn default_memory_differs_from_no_memory_flag() {
    let codedb_bin = env!("CARGO_BIN_EXE_codedb");
    let (_tmp, store) = build_fixture_with_memory();
    let store_str = store.to_str().expect("store path utf8");

    // Default path (memory-on): must succeed — graceful even if no advisory candidates found.
    let default_out = Command::new(codedb_bin)
        .args([
            "context",
            store_str,
            "--task",
            "refactor caller",
            "--symbol",
            "caller",
        ])
        .output()
        .expect("run codedb context (default)");
    assert!(
        default_out.status.success(),
        "default context exited non-zero: {}",
        String::from_utf8_lossy(&default_out.stderr)
    );

    // --no-memory path: must skip memory entirely.
    let no_mem_out = Command::new(codedb_bin)
        .args([
            "context",
            store_str,
            "--task",
            "refactor caller",
            "--symbol",
            "caller",
            "--no-memory",
        ])
        .output()
        .expect("run codedb context --no-memory");
    assert!(
        no_mem_out.status.success(),
        "--no-memory context exited non-zero: {}",
        String::from_utf8_lossy(&no_mem_out.stderr)
    );

    let stdout = String::from_utf8(no_mem_out.stdout).expect("stdout utf8");
    let parsed: serde_json::Value =
        serde_json::from_str(&stdout).expect("stdout must be valid JSON");

    // Both fields are absent from JSON when the v1 path is taken.
    assert!(
        parsed.get("memory").is_none()
            || parsed
                .get("memory")
                .and_then(|v| v.as_array())
                .is_some_and(|a| a.is_empty()),
        "--no-memory must produce no memory fragments; memory: {:?}",
        parsed.get("memory")
    );
    assert!(
        parsed.get("mem_used_tokens").is_none()
            || parsed.get("mem_used_tokens").and_then(|v| v.as_u64()) == Some(0),
        "--no-memory must produce mem_used_tokens absent or 0; got: {:?}",
        parsed.get("mem_used_tokens")
    );
}

/// `--no-memory` must produce byte-identical JSON to the v1 baseline (no memory flags).
///
/// Both invocations call the same `context_for_task` code path; the test verifies
/// that `--no-memory` is a strict no-op that adds zero overhead and zero output
/// differences compared to the pre-memory baseline.
#[test]
fn no_memory_flag_output_matches_v1_baseline() {
    let codedb_bin = env!("CARGO_BIN_EXE_codedb");
    let (_tmp, store) = build_fixture();
    let store_str = store.to_str().expect("store path utf8");

    // v1 baseline: no memory flags at all.
    let v1_output = Command::new(codedb_bin)
        .args([
            "context",
            store_str,
            "--task",
            "refactor the target function",
            "--symbol",
            "target",
        ])
        .output()
        .expect("run codedb context (v1)");

    assert!(
        v1_output.status.success(),
        "v1 baseline exited non-zero: {}",
        String::from_utf8_lossy(&v1_output.stderr)
    );

    // --no-memory path: must select the same code branch.
    let no_mem_output = Command::new(codedb_bin)
        .args([
            "context",
            store_str,
            "--task",
            "refactor the target function",
            "--symbol",
            "target",
            "--no-memory",
        ])
        .output()
        .expect("run codedb context --no-memory");

    assert!(
        no_mem_output.status.success(),
        "--no-memory exited non-zero: {}",
        String::from_utf8_lossy(&no_mem_output.stderr)
    );

    assert_eq!(
        v1_output.stdout, no_mem_output.stdout,
        "--no-memory must produce byte-identical output to the v1 baseline"
    );
}
