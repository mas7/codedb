//! Locked LOCATE regression gate.
//!
//! This integration test pins the *validated* behavior of the LOCATE core
//! (`codedb_locate::locate_core`) so any future change that regresses seeding or
//! packing fails CI. It is a deterministic, in-repo miniature of the external
//! validation — the full evidence is the 10-repo cross-architecture benchmark in
//! `docs/superpowers/results/2026-07-06-locate-cross-architecture.md`
//! (reproduce a single repo with:
//! `CODEDB_NO_GREP_SEED=1 codedb bench run --repo <repo> --tasks 60 --editor mock --budget 8000`).
//!
//! The assertions below are the LOCKED contract. Two properties are pinned:
//!
//! - RECALL_FLOOR — every ground-truth file for the task must be surfaced
//!   (recall == 1.0 over `gt = {src/session.rs, src/storage.rs}`).
//! - TOKEN_CEILING — the packet must never exceed the requested token budget.
//!
//! Plus a NEGATIVE lock: a distractor file carrying none of the task tokens must
//! not be surfaced, proving the core packs only *seeded* symbols and does no
//! blast-radius expansion of its own (expansion is a layer above this core).

use std::collections::BTreeSet;

use codedb_extract::extract_commit;
use codedb_locate::locate_core;
use codedb_resolve::{resolve_snapshot, Confidence, ResolveOpts};
use codedb_store::{read_current, ObjectStore};
use std::process::Command;

use codedb_locate::packet::LocateRequest;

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

/// Build the deterministic gate fixture: three real files carrying the task
/// tokens (`session`, `storage`) plus one distractor (`format.rs`) that carries
/// neither. Extract + resolve it and open the store. Returns the store and the
/// current snapshot root.
fn build_gate_fixture() -> (tempfile::TempDir, ObjectStore, codedb_store::Hash) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let store = tmp.path().join("store");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir src");

    std::fs::write(
        repo.join("src/lib.rs"),
        b"pub mod session;\npub mod storage;\npub mod format;\n",
    )
    .expect("write lib.rs");
    std::fs::write(
        repo.join("src/session.rs"),
        b"//! session token lifecycle\npub fn create_session() {}\npub fn validate_token() {}\n",
    )
    .expect("write session.rs");
    std::fs::write(
        repo.join("src/storage.rs"),
        b"//! session storage backend\npub fn persist_session() {}\n",
    )
    .expect("write storage.rs");
    // Distractor: contains none of the task tokens ("session"/"storage").
    std::fs::write(repo.join("src/format.rs"), b"pub fn pretty_print() {}\n")
        .expect("write format.rs");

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

    let root = read_current(&store).expect("read_current");
    let os = ObjectStore::open(&store).expect("open store");
    (tmp, os, root)
}

#[test]
fn locked_locate_gate_recall_floor_and_token_ceiling() {
    let (_tmp, os, root) = build_gate_fixture();

    let req = LocateRequest {
        text: "session storage".to_owned(),
        cursor: None,
        explicit_symbols: vec![],
        token_budget: 4096,
        confidence_floor: Confidence::Unknown,
    };
    let packet = locate_core(&os, root, &req).expect("locate_core");

    let surfaced: BTreeSet<&str> = packet.items.iter().map(|i| i.file.as_str()).collect();

    // RECALL_FLOOR: recall over gt = {src/session.rs, src/storage.rs} must be 1.0.
    // content-grep on "session" must reach session.rs (comment + create_session).
    assert!(
        surfaced.contains("src/session.rs"),
        "RECALL_FLOOR: content-grep on 'session' must surface src/session.rs; surfaced: {surfaced:?}"
    );
    // "session"/"storage" must reach storage.rs (comment "session storage backend").
    assert!(
        surfaced.contains("src/storage.rs"),
        "RECALL_FLOOR: 'session'/'storage' must surface src/storage.rs; surfaced: {surfaced:?}"
    );

    // NEGATIVE lock: the distractor carries no task token and the core does no
    // expansion, so it must never enter the packet. This pins that the core
    // packs ONLY seeded symbols, not the whole snapshot.
    assert!(
        !surfaced.contains("src/format.rs"),
        "the distractor (no task tokens, no expansion in the core) must NOT be surfaced; \
         surfaced: {surfaced:?}"
    );

    // TOKEN_CEILING: used must not exceed the requested budget.
    assert!(
        packet.used_tokens <= req.token_budget,
        "TOKEN_CEILING: used ({}) must not exceed budget ({})",
        packet.used_tokens,
        req.token_budget
    );

    // A packet that surfaced anything must have been grown from real seeds.
    assert!(
        !packet.seeds.is_empty(),
        "locked gate expects a non-empty seed set for 'session storage'"
    );
}
