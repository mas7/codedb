//! P4 kill-metric: a similar past intent re-surfaces the repeat site, advisory-only,
//! and a cold run (no memory) does not.

use codedb_context::advisory::AdvisorySource;
use codedb_memory::belief::{
    Belief, BeliefAnchor, BeliefFreshness, BeliefKind, BeliefMode, BeliefProvenance, BeliefStatus,
    FreshnessSource, Tier,
};
use codedb_memory::intent::{locate_by_intent, INTENT_RECALL_FLOOR, INTENT_RECALL_K};
use codedb_store::Hash;

fn intent_anchor(intent: &str, sym: Hash) -> Belief {
    let anchor = BeliefAnchor {
        symbols: vec![sym],
        edge: None,
        test: None,
    };
    Belief {
        belief_id: Belief::compute_belief_id(&BeliefKind::IntentAnchor, intent, &anchor),
        kind: BeliefKind::IntentAnchor,
        claim: intent.to_owned(),
        anchor,
        tier: Tier::LlmAsserted,
        freshness: BeliefFreshness {
            source: FreshnessSource::AnchorHash,
            stamp: Hash::of(intent.as_bytes()),
            status: BeliefStatus::Fresh,
        },
        provenance: BeliefProvenance {
            task_id: String::new(),
            mode: BeliefMode::OneShot,
            seen_count: 1,
        },
    }
}

#[test]
fn similar_intent_locates_repeat_site_advisory_only_and_cold_does_not() {
    // A tiny real repo so the index carries a genuine `page` symbol + name_path.
    let (_tmp, ix) = support::pagination_index();
    let page = *ix
        .by_name
        .get("page")
        .and_then(|v| v.first())
        .expect("page symbol");

    // Task 1's intent fixed `page`.
    let beliefs = vec![intent_anchor(
        "fix pagination off-by-one in the results list",
        page,
    )];

    // WARM: a NEW, similar intent re-surfaces `page` — advisory only.
    let warm = locate_by_intent(
        &beliefs,
        &ix,
        "off-by-one bug in pagination results",
        INTENT_RECALL_K,
        INTENT_RECALL_FLOOR,
    );
    assert!(
        warm.iter().any(|c| c.symbol == page),
        "repeat site surfaced: {warm:?}"
    );
    for c in &warm {
        assert_eq!(
            c.source,
            AdvisorySource::CoChange,
            "advisory only — never authority"
        );
        assert!(c.strength >= INTENT_RECALL_FLOOR && c.strength <= 1.0);
    }

    // COLD: no memory → the site is NOT surfaced via intent.
    let cold = locate_by_intent(
        &[],
        &ix,
        "off-by-one bug in pagination results",
        INTENT_RECALL_K,
        INTENT_RECALL_FLOOR,
    );
    assert!(cold.is_empty(), "cold run surfaces nothing: {cold:?}");
}

mod support {
    use codedb_extract::extract_commit;
    use codedb_query::index::Indexes;
    use codedb_resolve::{resolve_snapshot, ResolveOpts};
    use codedb_store::{read_current, ObjectStore};

    /// A git repo with a `page` fn, extracted+resolved, returned as a built index.
    pub fn pagination_index() -> (tempfile::TempDir, Indexes) {
        let tmp = tempfile::tempdir().expect("tmp");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/lib.rs"), b"pub mod results;\n").expect("w");
        std::fs::write(
            repo.join("src/results.rs"),
            b"pub fn page(n: usize) -> usize { n + 1 }\npub fn total() -> usize { 0 }\n",
        )
        .expect("w");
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
        git(&["commit", "-q", "-m", "v1"]);
        let store_root = tmp.path().join("store");
        extract_commit(&repo, "HEAD", &store_root).expect("extract");
        resolve_snapshot(
            &store_root,
            ResolveOpts {
                strict: false,
                test_depth: 2,
            },
        )
        .expect("resolve");
        let os = ObjectStore::open(&store_root).expect("open");
        let root = read_current(&store_root).expect("root");
        let ix = Indexes::build(&os, root).expect("index");
        (tmp, ix)
    }
}
