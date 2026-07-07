//! UNDERSTAND (b) kill-metric: a panicking fn's structural note is deposited by
//! the driver, served at that symbol, and withheld after a body edit; a clean fn
//! mints nothing (no false positive).

use codedb_context::packet::TaskRequest;
use codedb_memory::belief_context::context_for_task_with_beliefs;

mod support {
    // Identical `extract_repo` helper as in symbol_note_serve.rs — Repo{_tmp, os, root, store, ix}
    // Copy it verbatim; it returns the store path so append_belief can write the log.
    use codedb_extract::extract_commit;
    use codedb_query::index::Indexes;
    use codedb_resolve::{resolve_snapshot, ResolveOpts};
    use codedb_store::{read_current, Hash, ObjectStore};
    use std::path::PathBuf;

    pub struct Repo {
        pub _tmp: tempfile::TempDir,
        pub os: ObjectStore,
        pub root: Hash,
        pub store: PathBuf,
        pub ix: Indexes,
    }

    pub fn extract_repo(results_rs: &str) -> Repo {
        let tmp = tempfile::tempdir().expect("tmp");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/lib.rs"), b"pub mod results;\n").expect("w");
        std::fs::write(repo.join("src/results.rs"), results_rs.as_bytes()).expect("w");
        let git = |a: &[&str]| {
            assert!(std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(a)
                .status()
                .expect("git")
                .success());
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "d@e.com"]);
        git(&["config", "user.name", "demo"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "v"]);
        let store = tmp.path().join("store");
        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(
            &store,
            ResolveOpts {
                strict: false,
                test_depth: 2,
            },
        )
        .expect("resolve");
        let os = ObjectStore::open(&store).expect("open");
        let root = read_current(&store).expect("root");
        let ix = Indexes::build(&os, root).expect("ix");
        Repo {
            _tmp: tmp,
            os,
            root,
            store,
            ix,
        }
    }
}

fn req_for(name: &str) -> TaskRequest {
    TaskRequest {
        text: format!("edit {name}"),
        cursor: None,
        explicit_symbols: vec![name.to_owned()],
        token_budget: 2000,
        confidence_floor: codedb_resolve::Confidence::Textual,
        memory_budget: None,
        advisory_candidates: vec![],
        memory_fragments: vec![],
        reclaim_mem: false,
        want_frontier: false,
        beliefs: vec![],
        proposed_change: None,
    }
}

#[test]
fn symbol_note_surfaces_at_hazard_and_is_withheld_after_body_edit() {
    // v1: `parse` panics; `total` is clean.
    let v1 = support::extract_repo(
        "pub fn parse(s: &str) -> u32 { s.parse().unwrap() }\npub fn total() -> usize { 0 }\n",
    );
    let total = *v1
        .ix
        .by_name
        .get("total")
        .and_then(|v| v.first())
        .expect("total");

    // Driver deposits structural notes over the whole snapshot.
    let notes =
        codedb_memory::symbol_note::deposit_symbol_notes_for_snapshot(&v1.os, &v1.store, &v1.ix)
            .expect("deposit");
    // No false positive: `total` (clean) minted nothing.
    assert!(!notes.iter().any(|b| b.anchor.symbols == vec![total]));

    // WARM: serving at `parse` surfaces the panics SymbolNote.
    let warm =
        context_for_task_with_beliefs(&v1.os, v1.root, &req_for("parse"), &notes).expect("warm");
    assert!(
        warm.beliefs.iter().any(
            |b| b.kind == codedb_context::beliefs::BeliefKind::SymbolNote
                && b.claim.contains("may panic")
        ),
        "the panics note must be served at the hazard: {:?}",
        warm.beliefs.iter().map(|b| &b.claim).collect::<Vec<_>>()
    );

    // BODY EDIT: re-extract with `parse` changed => the v1 note is withheld.
    let v2 = support::extract_repo(
        "pub fn parse(s: &str) -> u32 { s.parse().unwrap_or(0) }\npub fn total() -> usize { 0 }\n",
    );
    let after =
        context_for_task_with_beliefs(&v2.os, v2.root, &req_for("parse"), &notes).expect("v2");
    assert!(
        !after
            .beliefs
            .iter()
            .any(|b| b.kind == codedb_context::beliefs::BeliefKind::SymbolNote),
        "after the body edit the stale note is withheld (fresh-or-silent)"
    );
}
