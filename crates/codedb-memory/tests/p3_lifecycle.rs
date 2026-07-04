//! P3 kill-metric: after an intervening code change, a belief on an UNCHANGED
//! anchor is SERVED (served-not-re-derived) and a belief on a CHANGED anchor is
//! WITHHELD (stale→silent), then re-earned. Deterministic (content-hash freshness).

use codedb_extract::extract_commit;
use codedb_freshness::classify::Freshness;
use codedb_freshness::vector::VersionCoord;
use codedb_memory::belief::Tier;
use codedb_memory::change_fact::{AnchorStamp, SuiteStatus, Verification};
use codedb_memory::gate::evaluate::{evaluate_p3_gate, P3GateConfig, P3GateInputs, P3Verdict};
use codedb_memory::gate::metrics_v3::stale_action_rate;
use codedb_memory::lifecycle::{
    belief_freshness, serve_decision, view_from_indexes, ServeDecision,
};
use codedb_query::index::Indexes;
use codedb_resolve::{resolve_snapshot, ResolveOpts};
use codedb_store::{read_current, Hash, ObjectStore};

fn tool() -> VersionCoord {
    VersionCoord::Tool {
        semver: "1.0.0".into(),
        commit: "c".into(),
    }
}

/// Extract+resolve a 2-file repo at its FINAL (post-intervening-change) state.
fn final_indexes() -> (tempfile::TempDir, Indexes) {
    let tmp = tempfile::tempdir().expect("tmp");
    let repo = tmp.path().join("repo");
    std::fs::create_dir_all(repo.join("src")).expect("mkdir");
    // record.rs is the UNCHANGED anchor; sql_keys.rs is the intervening change.
    std::fs::write(
        repo.join("src/lib.rs"),
        b"pub mod record;\npub mod sql_keys;\n",
    )
    .expect("w1");
    std::fs::write(repo.join("src/record.rs"), b"pub fn record() {}\n").expect("w2");
    std::fs::write(
        repo.join("src/sql_keys.rs"),
        b"pub fn sql_keys() -> Vec<String> { vec![\"CHANGED\".into()] }\n",
    )
    .expect("w3");
    for a in [
        &["init", "-q"][..],
        &["config", "user.email", "t@e.com"],
        &["config", "user.name", "t"],
        &["add", "-A"],
        &["commit", "-q", "-m", "i"],
    ] {
        assert!(std::process::Command::new("git")
            .arg("-C")
            .arg(&repo)
            .args(a)
            .status()
            .expect("git")
            .success());
    }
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
    (tmp, Indexes::build(&os, root).expect("ix"))
}

#[test]
fn fresh_belief_served_stale_belief_silenced_then_gate_passes() {
    let (_tmp, ix) = final_indexes();
    let view = view_from_indexes(&ix);

    let record_id = *ix.path_to_file.get("src/record.rs").expect("record id");
    let record_blob = ix.files.get(&record_id).expect("ff").blob;

    // Belief A (T1 = TestVerified): anchored to the UNCHANGED file, stamped with
    // the current blob → fresh.
    let a = Verification {
        tests_passed: vec![Hash::of(b"guard")],
        suite_status: SuiteStatus::AllGreen,
        anchors_at_verify: vec![AnchorStamp {
            path: "src/record.rs".into(),
            content_hash: record_blob,
        }],
    };
    // Belief B (T3 = LlmAsserted): anchored to the CHANGED file, stamped with a
    // PRE-change blob → stale.
    let b = Verification {
        tests_passed: vec![],
        suite_status: SuiteStatus::NotRun,
        anchors_at_verify: vec![AnchorStamp {
            path: "src/sql_keys.rs".into(),
            content_hash: Hash::of(b"sql-keys-BEFORE-the-intervening-change"),
        }],
    };

    // Ground truth for this scenario: exactly ONE belief (A) should be served.
    let expected_fresh: u32 = 1;
    let beliefs: [(Tier, &Verification); 2] = [(Tier::TestVerified, &a), (Tier::LlmAsserted, &b)];

    // SERVE: derive the metric from the real serve decisions (not literals).
    let mut served_fresh: Vec<Freshness> = Vec::new();
    let mut served_count: u32 = 0;
    for (tier, v) in beliefs {
        let f = belief_freshness(v, &view, tool(), tool());
        match serve_decision(tier, f) {
            ServeDecision::Withheld => { /* stale→silent: never counted as served */ }
            ServeDecision::Authority | ServeDecision::Hint => {
                served_fresh.push(f);
                served_count += 1;
            }
        }
    }
    assert_eq!(
        served_count, 1,
        "only the unchanged-anchor belief is served"
    );
    assert_eq!(
        stale_action_rate(&served_fresh),
        0.0,
        "no stale belief was ever served"
    );

    // Gate inputs computed from the serve outcome + the cold-arm baseline
    // (no belief store → 0).
    let served_not_rederived = f64::from(served_count) / f64::from(expected_fresh);
    let control_recall = 0.0_f64;
    let (verdict, reasons) = evaluate_p3_gate(
        &P3GateInputs {
            served_not_rederived,
            control_recall,
            stale_action_rate: stale_action_rate(&served_fresh),
        },
        &P3GateConfig::default(),
    );
    assert_eq!(
        verdict,
        P3Verdict::Pass,
        "P3 kill-metric must pass: {reasons:?}"
    );
}

#[test]
fn stale_belief_re_earned_after_restamp() {
    // Re-derive + re-stamp B against the current tree → fresh again (re-earned).
    let (_tmp, ix) = final_indexes();
    let view = view_from_indexes(&ix);
    let sql_id = *ix.path_to_file.get("src/sql_keys.rs").expect("sql id");
    let sql_blob_now = ix.files.get(&sql_id).expect("ff").blob;
    let re = Verification {
        tests_passed: vec![],
        suite_status: SuiteStatus::NotRun,
        anchors_at_verify: vec![AnchorStamp {
            path: "src/sql_keys.rs".into(),
            content_hash: sql_blob_now,
        }],
    };
    assert_eq!(
        belief_freshness(&re, &view, tool(), tool()),
        Freshness::Current,
        "a re-stamped belief on the current tree is fresh (re-earned)"
    );
}
