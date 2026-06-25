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
