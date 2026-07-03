//! Deposit a verified belief from a finished task: stamp its anchors and write
//! it through the barrier-guarded [`record_change_rich`] path.

use std::path::Path;

use codedb_barrier::barrier::WriteIntent;
use codedb_context::packet::ContextPacket;
use codedb_freshness::{lineage::Lineage, vector::VersionCoord};
use codedb_query::index::Indexes;
use codedb_store::ObjectStore;
use codedb_view::effective::EffectiveView;

use crate::belief::Tier;
use crate::change_fact::{AnchorStamp, ChangeFact, ChangeId, FileChange, Reason};
use crate::mechanical::Mechanical;
use crate::record::record_change_rich;
use crate::store_log::MemoryError;

/// Capture the CURRENT (verification-time) content hash of each changed file as
/// a freshness stamp. Falls back to `FileChange.file` when a path is unknown to
/// the snapshot (e.g. a just-added file not yet indexed).
#[must_use]
pub fn stamp_anchors(ix: &Indexes, files: &[FileChange]) -> Vec<AnchorStamp> {
    files
        .iter()
        .map(|fc| {
            let content_hash = ix
                .path_to_file
                .get(fc.path.as_str())
                .and_then(|id| ix.files.get(id))
                .map(|ff| ff.blob)
                .unwrap_or(fc.file);
            AnchorStamp {
                path: fc.path.clone(),
                content_hash,
            }
        })
        .collect()
}

/// The tier a freshly-deposited belief is HINTED at: [`Tier::TestVerified`] (T1)
/// when a passing test covers the anchor, else [`Tier::LlmAsserted`] (T3).
///
/// Promotion to [`Tier::Corroborated`] (T2) is earned later by
/// [`crate::lifecycle::effective_tier`]; the tier is never stored, only derived.
#[must_use]
pub fn deposit_tier_hint(has_passing_test: bool) -> Tier {
    if has_passing_test {
        Tier::TestVerified
    } else {
        Tier::LlmAsserted
    }
}

/// Deposit a verified belief from a finished task.
///
/// Stamps `mech.files` against the post-change snapshot `ix`, attaches the stamp
/// to `reason.verification.anchors_at_verify`, and writes through the
/// barrier-guarded [`record_change_rich`] path (Scenario-1 one-shot success).
///
/// # Errors
/// Propagates [`MemoryError`] from the barrier / store.
#[allow(clippy::too_many_arguments)]
pub fn deposit_belief(
    ix: &Indexes,
    agent_packet: &ContextPacket,
    intent: WriteIntent,
    mut reason: Reason,
    mech: Mechanical,
    parents: Vec<ChangeId>,
    commit: Option<String>,
    at: i64,
    input_version: codedb_store::Hash,
    current_view: &EffectiveView,
    lin: &mut Lineage,
    ext: VersionCoord,
    res: VersionCoord,
    store: &ObjectStore,
    store_root: &Path,
    agent: String,
    session: String,
) -> Result<ChangeFact, MemoryError> {
    reason.verification.anchors_at_verify = stamp_anchors(ix, &mech.files);
    record_change_rich(
        agent_packet,
        intent,
        reason,
        mech,
        parents,
        commit,
        at,
        input_version,
        current_view,
        lin,
        ext,
        res,
        store,
        store_root,
        agent,
        session,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_barrier::barrier::WriteIntent;
    use codedb_barrier::stale::StaleScope;
    use codedb_context::packet::{
        ContextPacket, EdgeStep, PackedItem, SeedSource, SeedTrace, SliceMode,
    };
    use codedb_extract::extract_commit;
    use codedb_freshness::{lineage::Lineage, vector::VersionCoord};
    use codedb_query::index::Indexes;
    use codedb_resolve::{resolve_snapshot, Confidence, EdgeKind, ResolveOpts};
    use codedb_store::{read_current, Hash, ObjectStore};
    use codedb_view::{
        effective::resolve as view_resolve,
        header::header_for,
        layer::{DurableSnapshot, EditorOverlay, WorktreeOverlay},
        version::RepoPath,
    };

    use crate::change_fact::{Constraint, FileChange, FileOp, Reason, SuiteStatus, Verification};
    use crate::diff::parse_unified_diff;
    use crate::mechanical::compute_mechanical;

    fn p(s: &str) -> RepoPath {
        RepoPath::new(s)
    }

    fn tool_coord(s: &str) -> VersionCoord {
        VersionCoord::Tool {
            semver: s.into(),
            commit: "test".into(),
        }
    }

    /// Extract+resolve a 1-file repo and return its Indexes.
    fn one_file_ix() -> (tempfile::TempDir, Indexes) {
        let tmp = tempfile::tempdir().expect("tmp");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/lib.rs"), b"pub fn a() {}\n").expect("w");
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

    /// A durable-only [`EffectiveView`] over the given files.
    fn make_view(files: &[(&str, &[u8])]) -> codedb_view::effective::EffectiveView {
        let base = Hash::of(b"snap");
        let file_list: Vec<(RepoPath, Hash)> = files
            .iter()
            .map(|(path, content)| (p(path), Hash::of(content)))
            .collect();
        let durable = DurableSnapshot::from_files(base, file_list);
        view_resolve(
            &durable,
            &WorktreeOverlay::default(),
            &EditorOverlay::default(),
        )
    }

    /// A minimal [`ContextPacket`] carrying a `view_header` (the barrier requires it).
    fn make_packet(
        file: &str,
        content: &[u8],
        view: &codedb_view::effective::EffectiveView,
    ) -> ContextPacket {
        let sym = Hash::of(file.as_bytes());
        let header = header_for(view, &[p(file)]);

        ContextPacket {
            task: "test".into(),
            snapshot: "snap".into(),
            git_commit: "abc".into(),
            budget: 4096,
            used_tokens: 100,
            truncated: false,
            dropped_count: 0,
            seeds: vec![SeedTrace {
                symbol: sym,
                name_path: "test::sym".into(),
                source: SeedSource::Explicit,
                strength: 1.0,
            }],
            items: vec![PackedItem {
                symbol: sym,
                name_path: "test::sym".into(),
                file: file.to_string(),
                byte_range: (0, content.len() as u32),
                mode: SliceMode::FullBody,
                score: 1.0,
                why: vec![EdgeStep {
                    from: sym,
                    kind: EdgeKind::Defines,
                    confidence: Confidence::Exact,
                }],
                est_tokens: 10,
                text: None,
            }],
            flags: vec![],
            advisory_seeds: vec![],
            view_header: Some(header),
            memory: vec![],
            mem_used_tokens: 0,
            beliefs: vec![],
            frontier: vec![],
            contracts: vec![],
        }
    }

    /// A reason that passes the reason guard (distinct intent + a Convention).
    fn make_good_reason() -> Reason {
        Reason {
            intent: "improve reliability of the connection handler".into(),
            constraints: vec![Constraint::Convention {
                statement: "no unwrap".into(),
            }],
            verification: Verification {
                tests_passed: vec![],
                suite_status: SuiteStatus::AllGreen,
                anchors_at_verify: vec![],
            },
        }
    }

    #[test]
    fn stamp_anchors_records_current_blob_for_each_changed_file() {
        let (_tmp, ix) = one_file_ix();
        let path = "src/lib.rs";
        let file_id = *ix.path_to_file.get(path).expect("file id");
        let expected_blob = ix.files.get(&file_id).expect("filefact").blob;
        let changes = vec![FileChange {
            file: file_id,
            path: path.into(),
            op: FileOp::Modified,
            hunks: vec![],
            churn: 1,
        }];
        let stamp = stamp_anchors(&ix, &changes);
        assert_eq!(stamp.len(), 1);
        assert_eq!(stamp[0].path, path);
        assert_eq!(
            stamp[0].content_hash, expected_blob,
            "stamp must capture the CURRENT (post-change) blob, not the pre-change FileChange.file id"
        );
    }

    #[test]
    fn tier_hint_is_t1_with_passing_test_else_t3() {
        assert_eq!(deposit_tier_hint(true), crate::belief::Tier::TestVerified);
        assert_eq!(deposit_tier_hint(false), crate::belief::Tier::LlmAsserted);
        let _ = Confidence::Exact; // keep import used across cfgs
    }

    #[test]
    fn deposit_belief_writes_a_fact_carrying_the_anchor_stamp() {
        let (_tmp, ix) = one_file_ix();
        let content = b"pub fn a() {}\n";

        // Change-log store (separate from the extract store).
        let store_dir = tempfile::tempdir().expect("store dir");
        let obs = ObjectStore::open(store_dir.path()).expect("open");

        // A diff that modifies the anchor file.
        let diff_text = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1 +1 @@
-pub fn a() {}
+pub fn a() { let _ = 1; }";
        let diff = parse_unified_diff(diff_text);
        let pb: &dyn Fn(&str) -> Option<Vec<u8>> = &|_| Some(content.to_vec());
        let mech = compute_mechanical(&diff, &ix, pb, diff_text);
        let mech_files = mech.files.clone();
        assert!(!mech_files.is_empty(), "diff must touch a file");

        // Current view + packet (barrier ALLOW): built from the same content.
        let current_view = make_view(&[("src/lib.rs", content)]);
        let packet = make_packet("src/lib.rs", content, &current_view);

        let mut lin = Lineage::empty();
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");
        lin.add_tool_chain(std::slice::from_ref(&ext));

        let intent = WriteIntent {
            reason: "deposit a verified belief".into(),
            target_scope: StaleScope::File(p("src/lib.rs")),
        };

        let written = deposit_belief(
            &ix,
            &packet,
            intent,
            make_good_reason(),
            mech,
            vec![],
            None,
            0,
            ix.root,
            &current_view,
            &mut lin,
            ext,
            res,
            &obs,
            store_dir.path(),
            "agent".into(),
            "session".into(),
        )
        .expect("deposit");

        let r = written.reason.expect("reason kept");
        assert_eq!(
            r.verification.anchors_at_verify,
            stamp_anchors(&ix, &mech_files),
            "the written fact must carry the anchor stamp deposit computed"
        );
        assert!(
            !r.verification.anchors_at_verify.is_empty(),
            "stamp must be recorded for a change that touches a known file"
        );
    }
}
