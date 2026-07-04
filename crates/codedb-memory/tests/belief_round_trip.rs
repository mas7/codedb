//! P0 KILL-METRIC: a belief round-trips write → anchor → serve with the correct
//! tier + freshness, and a co-anchored Killed belief is withheld (fail-closed).

use codedb_context::beliefs::{BeliefStatus as CStatus, Tier as CTier};
use codedb_context::packet::TaskRequest;
use codedb_extract::extract_commit;
use codedb_memory::belief::{
    Belief, BeliefAnchor, BeliefFreshness, BeliefKind, BeliefMode, BeliefProvenance, BeliefStatus,
    FreshnessSource, Tier,
};
use codedb_memory::belief_context::{anchor_content_hash, context_for_task_with_beliefs};
use codedb_memory::belief_log::{append_belief, load_beliefs};
use codedb_query::index::Indexes;
use codedb_resolve::{resolve_snapshot, Confidence, ResolveOpts};
use codedb_store::{read_current, Hash, ObjectStore};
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

#[test]
fn belief_round_trips_write_anchor_serve_with_correct_tier_and_freshness() {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let store = tmp.path().join("store");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir");
    std::fs::write(repo.join("src/record.rs"), b"pub fn record() {}\n").expect("w");
    std::fs::write(repo.join("src/lib.rs"), b"pub mod record;\n").expect("w");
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
    let os = ObjectStore::open(&store).expect("open");
    let root = read_current(&store).expect("read_current");
    let ix = Indexes::build(&os, root).expect("build ix");

    let record_sym = *ix
        .by_name
        .get("record")
        .and_then(|v| v.first())
        .expect("record symbol");

    // -- WRITE + ANCHOR: a T1 belief anchored to `record`, and a Killed belief on the same anchor.
    // NOTE: tier ⟂ freshness-source. A T1 (TestVerified) belief may legitimately carry an
    // AnchorHash freshness source in P0 (real test re-run is P3); presence re-derivation is correct.
    let anchor = BeliefAnchor {
        symbols: vec![record_sym],
        edge: None,
        test: Some(Hash::of(b"guard")),
    };
    let claim = "record() writes exactly one ChangeFact per commit";
    let fresh = Belief {
        belief_id: Belief::compute_belief_id(&BeliefKind::SymbolNote, claim, &anchor),
        kind: BeliefKind::SymbolNote,
        claim: claim.into(),
        anchor: anchor.clone(),
        tier: Tier::TestVerified,
        freshness: BeliefFreshness {
            source: FreshnessSource::AnchorHash,
            stamp: anchor_content_hash(&ix, &[record_sym]),
            status: BeliefStatus::Fresh,
        },
        provenance: BeliefProvenance {
            task_id: "task-1".into(),
            mode: BeliefMode::OneShot,
            seen_count: 1,
        },
    };
    let killed_claim = "record() panics on empty diff"; // a retired belief
    let killed_anchor = BeliefAnchor {
        symbols: vec![record_sym],
        edge: None,
        test: None,
    };
    let killed = Belief {
        belief_id: Belief::compute_belief_id(
            &BeliefKind::FailureFact,
            killed_claim,
            &killed_anchor,
        ),
        kind: BeliefKind::FailureFact,
        claim: killed_claim.into(),
        anchor: killed_anchor,
        tier: Tier::LlmAsserted,
        freshness: BeliefFreshness {
            source: FreshnessSource::AnchorHash,
            stamp: record_sym,
            status: BeliefStatus::Killed,
        },
        provenance: BeliefProvenance {
            task_id: "task-0".into(),
            mode: BeliefMode::Correction,
            seen_count: 0,
        },
    };
    append_belief(&os, &store, &fresh)
        .expect("append fresh")
        .expect("first append");
    append_belief(&os, &store, &killed)
        .expect("append killed")
        .expect("first append");

    // -- LOAD (from the log) + SERVE.
    let beliefs = load_beliefs(&os, &store).expect("load_beliefs");
    assert_eq!(beliefs.len(), 2, "both beliefs must be in the log");

    let base_req = TaskRequest {
        text: "update record serialization".into(),
        cursor: None,
        explicit_symbols: vec!["record".into()],
        token_budget: 4000,
        confidence_floor: Confidence::Unknown,
        memory_budget: None,
        advisory_candidates: vec![],
        memory_fragments: vec![],
        reclaim_mem: false,
        want_frontier: false,
        beliefs: vec![],
        proposed_change: None,
    };

    let packet = context_for_task_with_beliefs(&os, root, &base_req, &beliefs).expect("serve");

    // -- KILL ASSERTIONS: exactly one served (Killed withheld); correct tier + freshness.
    assert_eq!(
        packet.beliefs.len(),
        1,
        "the Killed belief must be withheld; only the Fresh belief is served"
    );
    let served = &packet.beliefs[0];
    assert_eq!(served.claim, claim);
    assert_eq!(
        served.tier,
        CTier::TestVerified,
        "tier must round-trip as T1"
    );
    assert_eq!(
        served.status,
        CStatus::Fresh,
        "freshness must be re-derived as Fresh (anchor present)"
    );
    assert!(
        served.anchor_symbols.contains(&record_sym),
        "served belief must carry the record anchor"
    );

    // Determinism: a second serve is byte-identical.
    let p2 = context_for_task_with_beliefs(&os, root, &base_req, &beliefs).expect("serve 2");
    assert_eq!(
        serde_json::to_string(&packet).expect("serialize packet"),
        serde_json::to_string(&p2).expect("serialize packet 2"),
        "belief-carrying serve must be deterministic"
    );
}
