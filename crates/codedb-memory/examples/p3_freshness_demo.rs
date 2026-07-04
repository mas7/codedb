//! Live P3 demo: stamp a belief against real code, change that code, and watch
//! codedb WITHHOLD the now-stale belief instead of serving a lie — then re-earn it.
//!
//! Run:  cargo run --example p3_freshness_demo -p codedb-memory
//!
//! This exercises the P3 KEYSTONE freshness (`belief_freshness` — the content-hash
//! verdict the T11 kill-metric proves), which detects an actual code edit: a belief
//! is anchored to `src/record.rs`'s content at v1; after v1 is edited, serving the
//! same belief against v2 yields a non-`Current` verdict, so `serve_decision`
//! WITHHOLDS it (fail-closed — silent, not a lie). Re-stamping against v2 re-earns it.
//!
//! (The shipping `context --beliefs` CLI serve now uses the same content-hash idea:
//! `belief_live_status` compares the anchor's current file fingerprint to the stamp,
//! so it catches body edits too, and serves fresh-or-silent — Stale/Killed withheld.)

use codedb_extract::extract_commit;
use codedb_freshness::vector::VersionCoord;
use codedb_memory::belief::Tier;
use codedb_memory::change_fact::{AnchorStamp, SuiteStatus, Verification};
use codedb_memory::lifecycle::{
    belief_freshness, serve_decision, view_from_indexes, ServeDecision,
};
use codedb_query::index::Indexes;
use codedb_resolve::{resolve_snapshot, ResolveOpts};
use codedb_store::{read_current, Hash, ObjectStore};
use std::path::Path;

fn tool() -> VersionCoord {
    VersionCoord::Tool {
        semver: "1.0.0".into(),
        commit: "c".into(),
    }
}

/// A belief stamped against a file's content hash at verification time.
fn stamped(path: &str, content_hash: Hash) -> Verification {
    Verification {
        tests_passed: vec![],
        suite_status: SuiteStatus::NotRun,
        anchors_at_verify: vec![AnchorStamp {
            path: path.to_owned(),
            content_hash,
        }],
    }
}

fn git(repo: &Path, args: &[&str]) {
    assert!(std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .status()
        .expect("git")
        .success());
}

/// Extract + resolve the repo's HEAD into a fresh store and return its index.
fn build_index(repo: &Path, store: &Path) -> Indexes {
    extract_commit(repo, "HEAD", store).expect("extract");
    resolve_snapshot(
        store,
        ResolveOpts {
            strict: false,
            test_depth: 2,
        },
    )
    .expect("resolve");
    let os = ObjectStore::open(store).expect("open");
    let root = read_current(store).expect("root");
    Indexes::build(&os, root).expect("index")
}

/// Current content hash of `path` in the snapshot.
fn file_hash(ix: &Indexes, path: &str) -> Hash {
    let id = *ix.path_to_file.get(path).expect("file present");
    ix.files.get(&id).expect("file fact").blob
}

/// Serve one belief against `ix`: compute freshness, then the serve decision.
fn serve(claim: &str, tier: Tier, v: &Verification, ix: &Indexes) {
    let view = view_from_indexes(ix);
    let fresh = belief_freshness(v, &view, tool(), tool());
    let verdict = match serve_decision(tier, fresh) {
        ServeDecision::Authority => "SERVED (authority)",
        ServeDecision::Hint => "SERVED (hint)     ",
        ServeDecision::Withheld => "WITHHELD          ",
    };
    println!("    [{verdict}] \"{claim}\"   (freshness: {fresh:?})");
}

fn main() {
    let claim = "record() is append-only; callers must not mutate a row in place";
    let tmp = tempfile::tempdir().expect("tmp");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir");
    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "d@e.com"]);
    git(&repo, &["config", "user.name", "demo"]);
    std::fs::write(repo.join("src/lib.rs"), b"pub mod record;\n").expect("w");

    // --- v1 ----------------------------------------------------------------
    std::fs::write(
        repo.join("src/record.rs"),
        b"pub fn record(row: &str) {\n    // append-only\n    let _ = row;\n}\n",
    )
    .expect("w");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "v1"]);
    let store1 = tmp.path().join("store1");
    let ix1 = build_index(&repo, &store1);

    // Stamp the belief against record.rs @ v1 and serve it against v1.
    let v1 = stamped("src/record.rs", file_hash(&ix1, "src/record.rs"));
    println!("STEP 1 — stamp a belief against src/record.rs @ v1, serve it against v1:");
    serve(claim, Tier::TestVerified, &v1, &ix1);
    println!("  → SERVED: the file content matches the stamp.\n");

    // --- v2: someone edits record() ----------------------------------------
    std::fs::write(
        repo.join("src/record.rs"),
        b"pub fn record(row: &str, ts: u64) {\n    // now takes a timestamp and rewrites in place\n    let _ = (row, ts);\n}\n",
    )
    .expect("w");
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "v2: edit record()"]);
    let store2 = tmp.path().join("store2");
    let ix2 = build_index(&repo, &store2);

    println!("STEP 2 — someone EDITED record(). Serve the SAME (v1-stamped) belief against v2:");
    serve(claim, Tier::TestVerified, &v1, &ix2);
    println!(
        "  → WITHHELD: the file changed, so the stamp no longer matches → non-Current →\n    fail-closed. codedb stays SILENT rather than serving a stale claim.\n"
    );

    // --- re-earn: re-stamp against v2 --------------------------------------
    let v2 = stamped("src/record.rs", file_hash(&ix2, "src/record.rs"));
    println!("STEP 3 — re-derive + re-stamp the belief against v2, serve once more:");
    println!("  old (v1 stamp):");
    serve(claim, Tier::TestVerified, &v1, &ix2);
    println!("  re-stamped (v2):");
    serve(
        "record() rewrites in place as of v2",
        Tier::TestVerified,
        &v2,
        &ix2,
    );
    println!(
        "  → the stale v1 belief stays WITHHELD; the re-stamped one is SERVED again (re-earned)."
    );
}
