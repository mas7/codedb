//! P5 kill-metric: an R1 failure lesson is served as a warning at the hazard site,
//! stays live until the hazard is structurally gone, and R2 fumbles record nothing.

use codedb_context::packet::TaskRequest;
use codedb_memory::belief_context::context_for_task_with_beliefs;
use codedb_memory::failure::{deposit_failure_fact, distill_failure, TaskOutcome};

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

const CLAIM: &str = "off-by-one recurs at paginate; re-check the boundary before editing";

#[test]
fn failure_warns_until_hazard_gone_and_r2_fumbles_are_not_recorded() {
    // --- v1: the hazard `paginate` + its catching test exist. Deposit a lesson. ---
    let v1 = support::extract_repo(
        "pub fn paginate(n: usize) -> usize { n + 1 }\n\
         pub fn total() -> usize { 0 }\n\
         pub fn test_paginate() { let _ = 1; }\n",
    );
    let paginate = *v1
        .ix
        .by_name
        .get("paginate")
        .and_then(|v| v.first())
        .expect("paginate symbol");
    let test_paginate = *v1
        .ix
        .by_name
        .get("test_paginate")
        .and_then(|v| v.first())
        .expect("test_paginate symbol");

    // R1 distills (task passed, a test caught + recovered a regression at the site).
    let outcome = TaskOutcome {
        passed: true,
        tests_recovered: vec![test_paginate],
        edit_sites: vec![paginate],
    };
    let d = distill_failure(&outcome).expect("R1 mints a lesson");
    let belief = deposit_failure_fact(
        &v1.os,
        v1.root_path(),
        CLAIM,
        &d.hazard_symbols,
        Some(d.catching_test),
    )
    .expect("deposit");

    // WARM: serving at the hazard site surfaces the FailureFact warning.
    let warm = context_for_task_with_beliefs(
        &v1.os,
        v1.root,
        &req_for("paginate"),
        std::slice::from_ref(&belief),
    )
    .expect("warm serve");
    assert!(
        warm.beliefs.iter().any(|b| b.claim == CLAIM),
        "the failure warning must be served at the live hazard: {:?}",
        warm.beliefs.iter().map(|b| &b.claim).collect::<Vec<_>>()
    );

    // --- v2: the hazard `paginate` is structurally REMOVED (the catching test
    // stays, isolating that it is the hazard's absence that withholds). ---
    let v2 = support::extract_repo(
        "pub fn total() -> usize { 0 }\npub fn test_paginate() { let _ = 1; }\n",
    );
    let gone = context_for_task_with_beliefs(
        &v2.os,
        v2.root,
        &req_for("paginate"),
        std::slice::from_ref(&belief),
    )
    .expect("gone serve");
    assert!(
        !gone.beliefs.iter().any(|b| b.claim == CLAIM),
        "once the hazard symbol is gone the lesson is withheld (warn-until-hazard-gone)"
    );

    // R2 fumbles record nothing: a pass with no catching test yields no lesson.
    assert!(
        distill_failure(&TaskOutcome {
            passed: true,
            tests_recovered: vec![],
            edit_sites: vec![paginate],
        })
        .is_none(),
        "an R2 fumble (no catching test) must not mint a failure lesson"
    );
}

mod support {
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

    impl Repo {
        pub fn root_path(&self) -> &std::path::Path {
            &self.store
        }
    }

    /// Write `results_rs` as the sole module body, extract+resolve, return the index.
    pub fn extract_repo(results_rs: &str) -> Repo {
        let tmp = tempfile::tempdir().expect("tmp");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/lib.rs"), b"pub mod results;\n").expect("w");
        std::fs::write(repo.join("src/results.rs"), results_rs.as_bytes()).expect("w");
        let git = |args: &[&str]| {
            assert!(std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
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
        let ix = Indexes::build(&os, root).expect("index");
        Repo {
            _tmp: tmp,
            os,
            root,
            store,
            ix,
        }
    }
}
