//! Integration test for the C1 connection-surfaced wiring fix.
//!
//! ## What this tests
//!
//! * A two-file synthetic repo where `src/a.rs` contains `caller` and
//!   `src/b.rs` contains `target`.
//! * A task text that mentions only `caller`-related terms, so the whole-file
//!   baseline greps into `src/a.rs` only and does NOT surface `src/b.rs`.
//! * A synthetic [`ContextPacket`] simulating what the codedb arm would produce:
//!   an item in `src/b.rs` reached via a cross-file `Calls` edge from `src/a.rs`.
//! * Asserts that the **new** wiring — passing `bl.surfaced_files` as
//!   `baseline_read_files` — yields `connection_surfaced == true`.
//! * Asserts that the **old** wiring — passing codedb's own `surfaced_files`
//!   (which contains `src/b.rs`) — yields `connection_surfaced == false`,
//!   demonstrating why the gate could never PASS before the fix.

use std::collections::BTreeSet;
use std::process::Command as Cmd;

use codedb_bench::{
    baseline::baseline,
    metrics::connection_surfaced,
    snapshot::build_parent_snapshot,
    types::{ReplayTask, TaskClass, TestSignal},
};
use codedb_context::packet::{ContextPacket, EdgeStep, PackedItem, SliceMode};
use codedb_resolve::{Confidence, EdgeKind};
use codedb_store::Hash;
use tempfile::TempDir;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

fn make_repo() -> (TempDir, std::path::PathBuf) {
    let dir = TempDir::new().expect("tempdir");
    let path = dir.path().to_path_buf();
    let run = |args: &[&str]| {
        assert!(
            Cmd::new("git")
                .arg("-C")
                .arg(&path)
                .args(args)
                .status()
                .expect("git")
                .success(),
            "git {args:?} failed"
        );
    };
    run(&["init", "-b", "main"]);
    run(&["config", "user.email", "test@example.com"]);
    run(&["config", "user.name", "Test"]);
    (dir, path)
}

fn write_commit(repo: &std::path::Path, files: &[(&str, &str)], message: &str) -> String {
    for (name, content) in files {
        if let Some(parent) = std::path::Path::new(name).parent() {
            std::fs::create_dir_all(repo.join(parent)).expect("mkdir");
        }
        std::fs::write(repo.join(name), content).expect("write");
    }
    let out = |args: &[&str]| {
        Cmd::new("git")
            .arg("-C")
            .arg(repo)
            .args(args)
            .output()
            .expect("git")
    };
    assert!(out(&["add", "."]).status.success());
    let commit = out(&["commit", "-m", message]);
    assert!(
        commit.status.success(),
        "commit failed: {}",
        String::from_utf8_lossy(&commit.stderr)
    );
    let sha = out(&["rev-parse", "HEAD"]);
    String::from_utf8(sha.stdout)
        .expect("utf8")
        .trim()
        .to_owned()
}

// ---------------------------------------------------------------------------
// Test
// ---------------------------------------------------------------------------

/// Build a two-file repo where:
/// - `src/a.rs` contains `caller` (grepped by the task text).
/// - `src/b.rs` contains only `target` (NOT grepped by the task text).
///
/// Verifies:
/// 1. Baseline does NOT surface `src/b.rs` (grep skips it).
/// 2. A synthetic codedb packet that surfaces `src/b.rs` via a Calls edge
///    from `src/a.rs` yields `connection_surfaced == true` with the CORRECT
///    new wiring (`bl.surfaced_files`).
/// 3. The same packet yields `connection_surfaced == false` with the OLD
///    (buggy) wiring (passing codedb's own surfaced_files, which contains
///    `src/b.rs`), demonstrating why the gate could never PASS before C1.
#[test]
fn baseline_skips_b_and_connection_surfaced_true_with_correct_wiring() {
    let (dir, repo) = make_repo();

    // Parent commit: a.rs mentions "caller", b.rs mentions only "target".
    // Task text will grep-match "caller" → a.rs only.
    let parent_sha = write_commit(
        &repo,
        &[
            (
                "src/a.rs",
                "use crate::b::target;\npub fn caller() { target(); }\n",
            ),
            ("src/b.rs", "pub fn target() {}\n"),
        ],
        "add caller in a and target in b",
    );

    // Child commit touches both files (both are gt_files for the task).
    write_commit(
        &repo,
        &[
            (
                "src/a.rs",
                "use crate::b::target;\npub fn caller() { target(); target(); }\n",
            ),
            ("src/b.rs", "pub fn target() { /* updated */ }\n"),
        ],
        "refactor caller and update target implementation",
    );

    let snap = build_parent_snapshot(&repo, &parent_sha).expect("build_parent_snapshot");

    // Task text mentions only "caller" — grep must find a.rs but NOT b.rs.
    // ("target" is intentionally absent from the task text.)
    let task = ReplayTask {
        id: "cross-file-task".to_owned(),
        parent: parent_sha.clone(),
        task_text: "refactor caller logic".to_owned(),
        gt_files: BTreeSet::from(["src/a.rs".to_owned(), "src/b.rs".to_owned()]),
        gt_symbols: BTreeSet::new(),
        test_signal: TestSignal::RepoDefault,
        class: TaskClass::Clear,
        leakage_flag: false,
    };

    // Run the whole-file baseline arm.
    let bl = baseline(&repo, &parent_sha, &task, 8192, &snap).expect("baseline must not error");

    // --- Assert 1: baseline does NOT surface src/b.rs ---
    assert!(
        !bl.surfaced_files.contains("src/b.rs"),
        "baseline must NOT surface src/b.rs for task text with no b.rs terms; \
         surfaced: {:?}",
        bl.surfaced_files
    );
    // Sanity: baseline DID surface src/a.rs (the task text contains "caller").
    assert!(
        bl.surfaced_files.contains("src/a.rs"),
        "baseline must surface src/a.rs; surfaced: {:?}",
        bl.surfaced_files
    );

    // --- Synthetic codedb packet: b.rs surfaced via Calls edge from a.rs ---
    //
    // In a real run, codedb_arm would parse the Calls edge from `caller` (a.rs)
    // to `target` (b.rs) and include b.rs in the packet.  We use a synthetic
    // packet here to isolate the wiring test from tree-sitter availability.
    let caller_sym = Hash::of(b"caller_in_a_rs");
    let target_sym = Hash::of(b"target_in_b_rs");
    let packet = ContextPacket {
        task: "cross-file-task".into(),
        snapshot: "snap".into(),
        git_commit: parent_sha.clone(),
        budget: 8192,
        used_tokens: 20,
        truncated: false,
        dropped_count: 0,
        seeds: vec![],
        items: vec![PackedItem {
            symbol: target_sym,
            name_path: "crate::b::target".into(),
            file: "src/b.rs".to_owned(),
            byte_range: (0, 20),
            mode: SliceMode::FullBody,
            score: 1.0,
            why: vec![EdgeStep {
                from: caller_sym, // caller lives in src/a.rs
                kind: EdgeKind::Calls,
                confidence: Confidence::Exact,
            }],
            est_tokens: 5,
            text: None,
        }],
        flags: vec![],
        advisory_seeds: vec![],
        view_header: None,
        memory: vec![],
        mem_used_tokens: 0,
        beliefs: vec![],
        frontier: vec![],
        contracts: vec![],
    };

    // file_of_symbol: caller_sym → "src/a.rs" (cross-file from b.rs item).
    let file_of = |h: &Hash| -> Option<String> {
        if *h == caller_sym {
            Some("src/a.rs".to_owned())
        } else {
            None
        }
    };

    let gt_files = &task.gt_files;

    // --- Assert 2: NEW wiring (bl.surfaced_files) → true ---
    // b.rs is in gt, NOT in bl.surfaced_files → all three conditions pass.
    assert!(
        connection_surfaced(&packet, &file_of, gt_files, &bl.surfaced_files),
        "NEW wiring (bl.surfaced_files) must yield connection_surfaced=true; \
         bl.surfaced_files={:?}",
        bl.surfaced_files
    );

    // --- Assert 3: OLD wiring (codedb's own surfaced_files) → false ---
    // The codedb arm would have b.rs in its surfaced_files (it surfaced it).
    // Passing that set as baseline_read_files means condition 2 skips the item.
    let codedb_own_files: BTreeSet<String> = ["src/b.rs".to_owned()].into_iter().collect();
    assert!(
        !connection_surfaced(&packet, &file_of, gt_files, &codedb_own_files),
        "OLD wiring (codedb's own surfaced_files contains b.rs) must yield false, \
         demonstrating the C1 gate-never-PASS bug"
    );

    drop(dir);
}
