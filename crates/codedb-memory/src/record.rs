//! Orchestrating write paths: agent-narrated and git-replay.
//!
//! # `record_change_rich`
//!
//! The full, barrier-guarded, reason-annotated write path for agent interactions:
//!
//! 1. **Barrier gate** (fail-closed): `check_freshness_before_write` on the agent's
//!    context packet.  If [`WriteDecision::Block`], returns [`MemoryError::Blocked`].
//! 2. **Reason guard**: structural quality checks on the supplied reason.  Failure
//!    **downgrades** to `reason = None` — it never blocks the change.
//! 3. **Store diff**: put raw diff bytes into the object store → `diff_blob`.
//! 4. **Content-address**: `compute_change_id(parents, commit, input_version, files, symbols, diff_blob)`.
//! 5. **Append** (idempotent): write to the append-only change log.
//!
//! # `ingest_observed_change`
//!
//! The lightweight git-replay path (no barrier, no reason):
//!
//! 1. Store diff → `diff_blob`.
//! 2. Content-address.
//! 3. Append (idempotent).
//!
//! # `barrier_gate`
//!
//! A thin wrapper around
//! [`codedb_barrier::barrier::check_freshness_before_write`].

use std::path::Path;

use codedb_barrier::barrier::{check_freshness_before_write, WriteDecision, WriteIntent};
use codedb_context::packet::ContextPacket;
use codedb_freshness::{lineage::Lineage, vector::VersionCoord};
use codedb_store::{Hash, ObjectStore};
use codedb_view::effective::EffectiveView;

use crate::change_fact::{ChangeFact, ChangeId, Provenance, Reason};
use crate::mechanical::Mechanical;
use crate::reason_guard::guard_reason;
use crate::store_log::{append_change, load_change, read_change_log, MemoryError};

// ---------------------------------------------------------------------------
// barrier_gate
// ---------------------------------------------------------------------------

/// Run the v2 freshness barrier and return the write decision.
///
/// This is a thin, named wrapper around
/// [`check_freshness_before_write`][codedb_barrier::barrier::check_freshness_before_write]
/// so that callers in this crate can import a single symbol.
pub fn barrier_gate(
    packet: &ContextPacket,
    intent: &WriteIntent,
    current_view: &EffectiveView,
    lin: &mut Lineage,
    ext_coord: VersionCoord,
    res_coord: VersionCoord,
) -> WriteDecision {
    check_freshness_before_write(packet, intent, current_view, lin, ext_coord, res_coord)
}

// ---------------------------------------------------------------------------
// record_change_rich
// ---------------------------------------------------------------------------

/// Agent-narrated, barrier-guarded write path.
///
/// # Arguments
///
/// - `agent_packet` — the agent's fresh context packet (must have a `view_header`).
/// - `intent` — `WriteIntent` for the barrier gate.
/// - `reason` — agent-supplied reason, validated structurally by the reason guard.
/// - `mech` — already-computed [`Mechanical`] (caller ran [`crate::mechanical::compute_mechanical`]).
/// - `parents` — parent change-ids in provenance order.
/// - `commit` — git commit OID hex if applicable.
/// - `at` — Unix timestamp from `git show -s --format=%ct`; 0 if unknown.
/// - `input_version` — snapshot root hash at the time of the change.
/// - `current_view` — the current live effective view (for the barrier).
/// - `lin` — freshness lineage (mutably borrowed for the barrier).
/// - `ext_coord`, `res_coord` — tool [`VersionCoord`]s for extract/resolve.
/// - `store` — object store for blobs.
/// - `store_root` — root directory of the change log.
/// - `agent` — agent identifier string.
/// - `session` — session identifier string.
///
/// # Errors
///
/// - [`MemoryError::Blocked`] if the barrier blocks (fail-closed; stale context).
/// - [`MemoryError::Store`] on I/O failures.
/// - [`MemoryError::Corrupt`] if the change log is malformed.
#[allow(clippy::too_many_arguments)]
pub fn record_change_rich(
    agent_packet: &ContextPacket,
    intent: WriteIntent,
    reason: Reason,
    mech: Mechanical,
    parents: Vec<ChangeId>,
    commit: Option<String>,
    at: i64,
    input_version: Hash,
    current_view: &EffectiveView,
    lin: &mut Lineage,
    ext_coord: VersionCoord,
    res_coord: VersionCoord,
    store: &ObjectStore,
    store_root: &Path,
    agent: String,
    session: String,
) -> Result<ChangeFact, MemoryError> {
    // Step 1: Barrier gate — fail-closed.
    match barrier_gate(
        agent_packet,
        &intent,
        current_view,
        lin,
        ext_coord,
        res_coord,
    ) {
        WriteDecision::Allow { .. } => { /* proceed */ }
        WriteDecision::Block(block) => return Err(MemoryError::Blocked(block)),
    }

    // Step 2: Reason guard — downgrade to None on failure, never block.
    let validated_reason = match guard_reason(&reason, &mech) {
        Ok(()) => Some(reason),
        Err(_reject) => None,
    };

    // Step 3: Put diff bytes in object store.
    let diff_blob = store.put(mech.diff_text.as_bytes())?;

    // Step 4: Content-address the change.
    let change_id = ChangeFact::compute_change_id(
        &parents,
        &commit,
        &input_version,
        &mech.files,
        &mech.symbols,
        &diff_blob,
    );

    // Build the fact (seq=0 placeholder; updated by append_change).
    let mut fact = ChangeFact {
        change_id,
        parents,
        commit,
        at,
        seq: 0,
        files: mech.files,
        symbols: mech.symbols,
        diff_blob,
        input_version,
        reason: validated_reason,
        provenance: Provenance::Rich { agent, session },
    };

    // Step 5: Append (idempotent) — updates seq.
    match append_change(store, store_root, &fact)? {
        Some(seq) => {
            fact.seq = seq;
            Ok(fact)
        }
        None => {
            // Already present — load the existing fact to return correct seq.
            let entries = read_change_log(store_root)?;
            let entry = entries
                .iter()
                .find(|e| e.change_id == fact.change_id)
                .ok_or_else(|| {
                    MemoryError::Store(codedb_store::StoreError::NotFound(
                        fact.change_id.to_string(),
                    ))
                })?;
            let existing = load_change(store, entry)?;
            Ok(existing)
        }
    }
}

// ---------------------------------------------------------------------------
// ingest_observed_change
// ---------------------------------------------------------------------------

/// Git-replay write path (no barrier, no reason).
///
/// Idempotent: re-ingesting the same commit produces the same `change_id`
/// and returns the existing fact without duplicating the log entry.
///
/// # Arguments
///
/// - `mech` — already-computed [`Mechanical`].
/// - `parents` — parent change-ids.
/// - `commit` — git commit OID hex.
/// - `at` — Unix timestamp from `git show -s --format=%ct`; 0 if unknown.
/// - `input_version` — snapshot root hash.
/// - `store` — object store for blobs.
/// - `store_root` — root directory of the change log.
///
/// # Errors
///
/// [`MemoryError::Store`] on I/O failures, [`MemoryError::Corrupt`] if the
/// change log is malformed.
pub fn ingest_observed_change(
    mech: Mechanical,
    parents: Vec<ChangeId>,
    commit: Option<String>,
    at: i64,
    input_version: Hash,
    store: &ObjectStore,
    store_root: &Path,
) -> Result<ChangeFact, MemoryError> {
    // Store diff.
    let diff_blob = store.put(mech.diff_text.as_bytes())?;

    // Content-address.
    let change_id = ChangeFact::compute_change_id(
        &parents,
        &commit,
        &input_version,
        &mech.files,
        &mech.symbols,
        &diff_blob,
    );

    let mut fact = ChangeFact {
        change_id,
        parents,
        commit,
        at,
        seq: 0,
        files: mech.files,
        symbols: mech.symbols,
        diff_blob,
        input_version,
        reason: None,
        provenance: Provenance::Observed,
    };

    match append_change(store, store_root, &fact)? {
        Some(seq) => {
            fact.seq = seq;
            Ok(fact)
        }
        None => {
            // Already present — return existing.
            let entries = read_change_log(store_root)?;
            let entry = entries
                .iter()
                .find(|e| e.change_id == fact.change_id)
                .ok_or_else(|| {
                    MemoryError::Store(codedb_store::StoreError::NotFound(
                        fact.change_id.to_string(),
                    ))
                })?;
            let existing = load_change(store, entry)?;
            Ok(existing)
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        change_fact::{Constraint, Reason, SuiteStatus, Verification},
        diff::parse_unified_diff,
        mechanical::compute_mechanical,
    };
    use codedb_barrier::barrier::{BlockCode, WriteIntent};
    use codedb_barrier::stale::StaleScope;
    use codedb_context::packet::{
        ContextPacket, EdgeStep, PackedItem, SeedSource, SeedTrace, SliceMode,
    };
    use codedb_extract::extract_commit;
    use codedb_freshness::{lineage::Lineage, vector::VersionCoord};
    use codedb_overlay::shadow::ShadowFact;
    use codedb_query::index::Indexes;
    use codedb_resolve::{resolve_snapshot, Confidence, EdgeKind, ResolveOpts};
    use codedb_store::{read_current, Hash, ObjectStore};
    use codedb_view::{
        effective::resolve as view_resolve,
        header::header_for,
        layer::{DurableSnapshot, EditorOverlay, WorktreeOverlay},
        version::RepoPath,
    };
    use std::process::Command;

    // -----------------------------------------------------------------------
    // Test helpers
    // -----------------------------------------------------------------------

    fn tool_coord(s: &str) -> VersionCoord {
        VersionCoord::Tool {
            semver: s.into(),
            commit: "test".into(),
        }
    }

    fn p(s: &str) -> RepoPath {
        RepoPath::new(s)
    }

    /// Build a git repo with content + extract + resolve + Indexes.
    fn build_indexes(files: &[(&str, &str)]) -> (tempfile::TempDir, ObjectStore, Indexes) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store_path = tmp.path().join("store");

        for (path, content) in files {
            let full = repo.join(path);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).expect("mkdir");
            }
            std::fs::write(&full, content.as_bytes()).expect("write");
        }

        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(args)
                    .status()
                    .expect("git")
                    .success(),
                "git {args:?} failed"
            );
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@t.com"]);
        git(&["config", "user.name", "T"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "init"]);

        extract_commit(&repo, "HEAD", &store_path).expect("extract_commit");
        resolve_snapshot(
            &store_path,
            ResolveOpts {
                strict: false,
                test_depth: 2,
            },
        )
        .expect("resolve_snapshot");

        let os = ObjectStore::open(&store_path).expect("open store");
        let root = read_current(&store_path).expect("read_current");
        let ix = Indexes::build(&os, root).expect("build indexes");

        (tmp, os, ix)
    }

    /// Build a minimal ContextPacket for a file.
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

    // -----------------------------------------------------------------------
    // ingest_observed_change: happy path
    // -----------------------------------------------------------------------

    #[test]
    fn ingest_observed_happy_path() {
        let content = "pub fn alpha() -> u32 { 1 }\n";
        let (_tmp, _store, parent_ix) = build_indexes(&[("src/lib.rs", content)]);

        let store_dir = tempfile::tempdir().expect("store dir");
        let obs = ObjectStore::open(store_dir.path()).expect("open");

        let diff_text = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1 +1 @@
-pub fn alpha() -> u32 { 1 }
+pub fn alpha() -> u32 { 99 }";

        let diff = parse_unified_diff(diff_text);
        let parent_content = content.as_bytes().to_vec();
        let pb: &dyn Fn(&str) -> Option<Vec<u8>> = &|path: &str| {
            if path == "src/lib.rs" {
                Some(parent_content.clone())
            } else {
                None
            }
        };
        let mech = compute_mechanical(&diff, &parent_ix, pb, diff_text);
        let input_version = parent_ix.root;

        let fact = ingest_observed_change(
            mech,
            vec![],
            Some("abc".repeat(10) + "abcd"),
            1_700_000_000,
            input_version,
            &obs,
            store_dir.path(),
        )
        .expect("ingest_observed_change");

        assert_eq!(fact.seq, 0);
        assert!(matches!(
            fact.provenance,
            crate::change_fact::Provenance::Observed
        ));
        assert!(fact.reason.is_none());
        assert!(!fact.files.is_empty());
    }

    // -----------------------------------------------------------------------
    // ingest_observed_change: idempotent
    // -----------------------------------------------------------------------

    #[test]
    fn ingest_observed_is_idempotent() {
        let content = "pub fn beta() -> u32 { 1 }\n";
        let (_tmp, _store, parent_ix) = build_indexes(&[("src/lib.rs", content)]);

        let store_dir = tempfile::tempdir().expect("store dir");
        let obs = ObjectStore::open(store_dir.path()).expect("open");

        let diff_text = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1 +1 @@
-pub fn beta() -> u32 { 1 }
+pub fn beta() -> u32 { 2 }";

        let mk_mech = || {
            let d = parse_unified_diff(diff_text);
            let pb: &dyn Fn(&str) -> Option<Vec<u8>> = &|_| Some(content.as_bytes().to_vec());
            compute_mechanical(&d, &parent_ix, pb, diff_text)
        };

        let iv = parent_ix.root;
        let commit = Some("deadbeefdeadbeefdeadbeefdeadbeefdeadbeefdeadbeef"[..40].to_string());

        let f1 = ingest_observed_change(
            mk_mech(),
            vec![],
            commit.clone(),
            0,
            iv,
            &obs,
            store_dir.path(),
        )
        .expect("first ingest");
        let f2 = ingest_observed_change(mk_mech(), vec![], commit, 0, iv, &obs, store_dir.path())
            .expect("second ingest");

        assert_eq!(f1.change_id, f2.change_id, "same change_id on re-ingest");
        assert_eq!(f1.seq, f2.seq, "same seq on re-ingest");

        let log = crate::store_log::read_change_log(store_dir.path()).expect("read log");
        assert_eq!(log.len(), 1, "exactly one log entry for idempotent ingest");
    }

    // -----------------------------------------------------------------------
    // record_change_rich: happy path (barrier allows, reason passes)
    // -----------------------------------------------------------------------

    #[test]
    fn record_rich_happy_path() {
        let content = "pub fn gamma() -> u32 { 1 }\n";
        let (_tmp, _store, parent_ix) = build_indexes(&[("src/lib.rs", content)]);

        let store_dir = tempfile::tempdir().expect("store dir");
        let obs = ObjectStore::open(store_dir.path()).expect("open");

        let diff_text = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1 +1 @@
-pub fn gamma() -> u32 { 1 }
+pub fn gamma() -> u32 { 42 }";

        let diff = parse_unified_diff(diff_text);
        let pb: &dyn Fn(&str) -> Option<Vec<u8>> = &|_| Some(content.as_bytes().to_vec());
        let mech = compute_mechanical(&diff, &parent_ix, pb, diff_text);

        // Build a current view that matches the packet content.
        let current_view = make_view(&[("src/lib.rs", content.as_bytes())]);
        let packet = make_packet("src/lib.rs", content.as_bytes(), &current_view);

        let mut lin = Lineage::empty();
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");
        lin.add_tool_chain(std::slice::from_ref(&ext));

        let intent = WriteIntent {
            reason: "test write".into(),
            target_scope: StaleScope::File(p("src/lib.rs")),
        };

        let fact = record_change_rich(
            &packet,
            intent,
            make_good_reason(),
            mech,
            vec![],
            Some("a".repeat(40)),
            0,
            parent_ix.root,
            &current_view,
            &mut lin,
            ext,
            res,
            &obs,
            store_dir.path(),
            "agent-test".into(),
            "session-42".into(),
        )
        .expect("record_change_rich");

        assert_eq!(fact.seq, 0);
        assert!(fact.reason.is_some(), "reason should be kept");
        assert!(matches!(
            fact.provenance,
            crate::change_fact::Provenance::Rich { .. }
        ));
    }

    // -----------------------------------------------------------------------
    // record_change_rich: barrier blocks on stale packet
    // -----------------------------------------------------------------------

    #[test]
    fn record_rich_barrier_blocks_stale() {
        let old_content = "pub fn delta() -> u32 { 1 }\n";
        let new_content = "pub fn delta() -> u32 { 99 }\n";
        let (_tmp, _store, parent_ix) = build_indexes(&[("src/lib.rs", old_content)]);

        let store_dir = tempfile::tempdir().expect("store dir");
        let obs = ObjectStore::open(store_dir.path()).expect("open");

        let diff_text = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1 +1 @@
-pub fn delta() -> u32 { 1 }
+pub fn delta() -> u32 { 99 }";

        let diff = parse_unified_diff(diff_text);
        let pb: &dyn Fn(&str) -> Option<Vec<u8>> = &|_| Some(old_content.as_bytes().to_vec());
        let mech = compute_mechanical(&diff, &parent_ix, pb, diff_text);

        // Packet built against OLD content; current view has NEW content → stale.
        let packet_view = make_view(&[("src/lib.rs", old_content.as_bytes())]);
        let packet = make_packet("src/lib.rs", old_content.as_bytes(), &packet_view);
        let current_view = make_view(&[("src/lib.rs", new_content.as_bytes())]);

        // Add lineage edge: old → new so barrier knows the difference.
        let old_hash = Hash::of(old_content.as_bytes());
        let new_hash = Hash::of(new_content.as_bytes());
        let shadows = vec![ShadowFact::SupersededBy {
            old: old_hash,
            new: new_hash,
            in_view: codedb_view::stamp::ViewStamp::of(&std::collections::BTreeMap::new()),
        }];
        let mut lin = Lineage::from_shadows(&shadows);
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");
        lin.add_tool_chain(std::slice::from_ref(&ext));

        let intent = WriteIntent {
            reason: "test stale".into(),
            target_scope: StaleScope::File(p("src/lib.rs")),
        };

        let result = record_change_rich(
            &packet,
            intent,
            make_good_reason(),
            mech,
            vec![],
            None,
            0,
            parent_ix.root,
            &current_view,
            &mut lin,
            ext,
            res,
            &obs,
            store_dir.path(),
            "agent".into(),
            "session".into(),
        );

        match result {
            Err(MemoryError::Blocked(block)) => {
                // The SupersededBy lineage edge produces Freshness::Stale for the
                // packet's inputs, and declared_view != current_view → ViewMoved.
                assert_eq!(
                    block.code,
                    BlockCode::ViewMoved,
                    "stale packet with SupersededBy lineage edge must produce ViewMoved block"
                );
            }
            other => panic!("stale packet must be Blocked, got {other:?}"),
        }
        // No fact must be appended after a block.
        let log =
            crate::store_log::read_change_log(store_dir.path()).expect("read log after block");
        assert!(
            log.is_empty(),
            "blocked write must not append to the change log"
        );
    }

    // -----------------------------------------------------------------------
    // record_change_rich: bad reason downgrades to None, does not block
    // -----------------------------------------------------------------------

    #[test]
    fn record_rich_bad_reason_downgrades_not_blocks() {
        let content = "pub fn epsilon() -> u32 { 1 }\n";
        let (_tmp, _store, parent_ix) = build_indexes(&[("src/lib.rs", content)]);

        let store_dir = tempfile::tempdir().expect("store dir");
        let obs = ObjectStore::open(store_dir.path()).expect("open");

        let diff_text = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1 +1 @@
-pub fn epsilon() -> u32 { 1 }
+pub fn epsilon() -> u32 { 7 }";

        let diff = parse_unified_diff(diff_text);
        let pb: &dyn Fn(&str) -> Option<Vec<u8>> = &|_| Some(content.as_bytes().to_vec());
        let mech = compute_mechanical(&diff, &parent_ix, pb, diff_text);

        let current_view = make_view(&[("src/lib.rs", content.as_bytes())]);
        let packet = make_packet("src/lib.rs", content.as_bytes(), &current_view);

        let mut lin = Lineage::empty();
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");
        lin.add_tool_chain(std::slice::from_ref(&ext));

        // Bad reason: empty intent → should downgrade to None, not block.
        let bad_reason = Reason {
            intent: "".into(), // empty — triggers EmptyIntent
            constraints: vec![],
            verification: Verification {
                tests_passed: vec![],
                suite_status: SuiteStatus::AllGreen,
                anchors_at_verify: vec![],
            },
        };

        let intent = WriteIntent {
            reason: "test".into(),
            target_scope: StaleScope::File(p("src/lib.rs")),
        };

        let fact = record_change_rich(
            &packet,
            intent,
            bad_reason,
            mech,
            vec![],
            None,
            0,
            parent_ix.root,
            &current_view,
            &mut lin,
            ext,
            res,
            &obs,
            store_dir.path(),
            "agent".into(),
            "session".into(),
        )
        .expect("should not block on bad reason — only downgrade");

        assert!(
            fact.reason.is_none(),
            "bad reason must downgrade to None: {fact:?}"
        );
    }
}
