//! Concurrent-edit simulator for CodeDB v2 freshness.
//!
//! [`run_sim`] interleaves packet-builds with buffer edits and write attempts,
//! recording whether the barrier's decision matches the engine-independent
//! byte-diff ground truth.

use std::collections::HashMap;
use std::time::Instant;

use codedb_barrier::barrier::{check_freshness_before_write, WriteDecision, WriteIntent};
use codedb_barrier::stale::StaleScope;
use codedb_context::packet::{
    ContextPacket, EdgeStep, PackedItem, SeedSource, SeedTrace, SliceMode,
};
use codedb_extract::extract_commit;
use codedb_freshness::lineage::Lineage;
use codedb_freshness::vector::VersionCoord;
use codedb_overlay::{
    delta::{BufferInput, OverlayDelta},
    extract::extract_into_overlay,
    shadow::ShadowFact,
};
use codedb_query::index::Indexes;
use codedb_resolve::{resolve_snapshot, Confidence, EdgeKind, ResolveOpts};
use codedb_store::{read_current, Hash, ObjectStore};
use codedb_view::{
    effective::resolve as view_resolve,
    header::header_for,
    layer::{DurableSnapshot, EditorOverlay, OverlaySource, WorktreeOverlay},
    stamp::ViewStamp,
    version::{FileState, RepoPath},
};

use crate::ground_truth::{is_genuinely_stale, WriteAttempt};
use crate::latency::LatencySample;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// One file edit to apply in a simulation step.
#[derive(Debug, Clone)]
pub struct Edit {
    /// The repo-relative path of the file to edit.
    pub path: String,
    /// The new content, or `None` to tombstone (delete) the file.
    pub new_content: Option<String>,
}

/// Configuration knobs for the simulator.
///
/// Kept minimal for Tasks 0–1; latency/metrics knobs are added in Tasks 2–3.
#[derive(Debug, Clone)]
pub struct SimKnobs {
    /// When `true`, include a no-edit control step before each editable step.
    ///
    /// A no-edit control step builds a packet and immediately attempts the
    /// write without applying any edit — it must always be labelled fresh
    /// and allowed.
    pub include_no_edit_control: bool,
    /// Seed for any deterministic random choices (reserved for future use).
    pub seed: u64,
}

impl Default for SimKnobs {
    fn default() -> Self {
        Self {
            include_no_edit_control: false,
            seed: 42,
        }
    }
}

/// One simulation step: which files the packet reads, and an optional edit.
#[derive(Debug, Clone)]
pub struct SimStep {
    /// The repo-relative paths the packet declares as inputs.
    ///
    /// The packet's `view_header` will record the current content hash for
    /// each of these paths at build time (T0).
    pub packet_input_paths: Vec<String>,
    /// An edit applied AFTER the packet is built (T1) but BEFORE the write
    /// attempt (T2). `None` means no edit (a no-edit control step).
    pub edit: Option<Edit>,
}

/// The outcome of one simulation step.
#[derive(Debug, Clone)]
pub struct SimEvent {
    /// The step index (0-based).
    pub step: usize,
    /// The barrier's write decision.
    pub decision: WriteDecision,
    /// The engine-independent ground-truth staleness label.
    pub label_stale: bool,
    /// `true` iff the decision was `Block`.
    pub blocked: bool,
    /// `true` iff the decision was `Allow`.
    pub allowed: bool,
    /// Cold-path latency sample (first call, lineage memo cold).
    pub latency_cold: LatencySample,
    /// Warm-path latency sample (second call, lineage memo warm).
    pub latency_warm: LatencySample,
    /// `true` iff the incremental overlay matches the full rebuild (equivalence check).
    pub eq_ok: bool,
}

// ---------------------------------------------------------------------------
// sim helper: build_indexes_from_files
// ---------------------------------------------------------------------------

/// Build a real [`Indexes`] from a set of `(repo-relative path, content)` pairs.
///
/// Mirrors the helper in `codedb-overlay/tests/differential.rs`.
fn build_indexes_from_files(
    files: &[(impl AsRef<str>, impl AsRef<str>)],
) -> (tempfile::TempDir, ObjectStore, Indexes) {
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

    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let store = tmp.path().join("store");

    // Create parent directories for all files before writing.
    for (path, _) in files {
        let full = repo.join(path.as_ref());
        if let Some(parent) = full.parent() {
            std::fs::create_dir_all(parent).expect("mkdir");
        }
    }

    // Write each file.
    for (path, content) in files {
        std::fs::write(repo.join(path.as_ref()), content.as_ref().as_bytes()).expect("write file");
    }

    git(&repo, &["init", "-q"]);
    git(&repo, &["config", "user.email", "t@e.com"]);
    git(&repo, &["config", "user.name", "T"]);
    git(&repo, &["add", "-A"]);
    git(&repo, &["commit", "-q", "-m", "init"]);

    extract_commit(&repo, "HEAD", &store).expect("extract_commit");
    resolve_snapshot(
        &store,
        ResolveOpts {
            strict: false,
            test_depth: 2,
        },
    )
    .expect("resolve_snapshot");

    let root = read_current(&store).expect("read_current");
    let os = ObjectStore::open(&store).expect("ObjectStore::open");
    let ix = Indexes::build(&os, root).expect("Indexes::build");

    (tmp, os, ix)
}

// ---------------------------------------------------------------------------
// sim helper: build a minimal ContextPacket for a set of input paths
// ---------------------------------------------------------------------------

fn make_sim_packet(
    input_paths: &[RepoPath],
    durable: &DurableSnapshot,
    wt: &WorktreeOverlay,
    ed: &EditorOverlay,
) -> (ContextPacket, Vec<(RepoPath, Hash)>) {
    let view = view_resolve(durable, wt, ed);

    // Record packet_inputs: (path, current content_hash) for each input path present in view.
    let packet_inputs: Vec<(RepoPath, Hash)> = input_paths
        .iter()
        .filter_map(|p| view.resolved.get(p).map(|fv| (p.clone(), fv.content_hash)))
        .collect();

    let header = header_for(&view, input_paths);

    // Use the first input path as a stand-in symbol id for the packet.
    let sym = input_paths
        .first()
        .map(|p| Hash::of(p.as_str().as_bytes()))
        .unwrap_or_else(|| Hash::of(b"empty"));

    let packet = ContextPacket {
        task: "sim".into(),
        snapshot: "sim-snap".into(),
        git_commit: "sim-commit".into(),
        budget: 65536,
        used_tokens: 0,
        truncated: false,
        dropped_count: 0,
        seeds: input_paths
            .iter()
            .map(|p| SeedTrace {
                symbol: Hash::of(p.as_str().as_bytes()),
                name_path: p.as_str().to_string(),
                source: SeedSource::Explicit,
                strength: 1.0,
            })
            .collect(),
        items: input_paths
            .iter()
            .map(|p| {
                let content_len = view.resolved.get(p).map(|_| 1u32).unwrap_or(0);
                PackedItem {
                    symbol: Hash::of(p.as_str().as_bytes()),
                    name_path: p.as_str().to_string(),
                    file: p.as_str().to_string(),
                    byte_range: (0, content_len),
                    mode: SliceMode::FullBody,
                    score: 1.0,
                    why: vec![EdgeStep {
                        from: sym,
                        kind: EdgeKind::Defines,
                        confidence: Confidence::Exact,
                    }],
                    est_tokens: 10,
                    text: None,
                }
            })
            .collect(),
        flags: vec![],
        advisory_seeds: vec![],
        view_header: Some(header),
        memory: vec![],
        mem_used_tokens: 0,
        beliefs: vec![],
        frontier: vec![],
        contracts: vec![],
    };

    (packet, packet_inputs)
}

// ---------------------------------------------------------------------------
// sim helper: a constant tool VersionCoord for the simulator
// ---------------------------------------------------------------------------

fn sim_version_coord() -> VersionCoord {
    VersionCoord::Tool {
        semver: "1.0.0".into(),
        commit: "sim".into(),
    }
}

// ---------------------------------------------------------------------------
// sim helper: fold shadows from a delta into the running lineage
// ---------------------------------------------------------------------------

fn fold_shadows_into_lineage(shadows: &[ShadowFact], lineage: &mut Lineage) {
    for shadow in shadows {
        match shadow {
            ShadowFact::SupersededBy { old, new, .. } => {
                lineage.add_edge(VersionCoord::Content(*old), VersionCoord::Content(*new));
            }
            ShadowFact::MovedSource { old, new, .. } => {
                lineage.add_edge(VersionCoord::Content(*old), VersionCoord::Content(*new));
            }
            ShadowFact::InvalidatedBy { .. } => {
                // No successor — intentionally ignored (same as Lineage::from_shadows).
            }
        }
    }
}

// ---------------------------------------------------------------------------
// sim helper: check equivalence of incremental vs. full rebuild
// ---------------------------------------------------------------------------

/// Returns `true` iff the incremental overlay result for the edited file matches
/// a single-file full extraction.
///
/// Comparison is scoped to the edited file only: we compare the symbol name_paths
/// that the incremental overlay produces for `edit_path` against those produced by
/// a standalone extraction of just that file.  This avoids false failures caused by
/// prior steps' accumulated base-index drift.
fn check_eq_ok(
    base_ix: &Indexes,
    os: &ObjectStore,
    delta: &OverlayDelta,
    edit_path: &str,
    edit_content: Option<&str>,
) -> bool {
    use codedb_overlay::delta::OverlayFact;

    // Incremental path: symbols from the overlay's new_facts for the edited file.
    let inc_names: Vec<&str> = delta
        .new_facts
        .iter()
        .filter_map(|f| match f {
            OverlayFact::Symbol(s) => Some(s.name_path.as_str()),
            _ => None,
        })
        .collect();

    // Full path: extract just the edited file and collect its symbols.
    // Tombstone (None content) → empty symbol set.
    let full_names: Vec<String> = if let Some(content) = edit_content {
        // Build a tiny single-file repo to extract from.
        let (_tmp, _os2, full_ix) = build_indexes_from_files(&[(edit_path, content)]);
        full_ix
            .symbols
            .values()
            .map(|s| s.name_path.clone())
            .collect()
    } else {
        vec![]
    };

    // Compare sorted sets.
    let mut inc_sorted = inc_names.clone();
    inc_sorted.sort_unstable();

    let mut full_sorted: Vec<&str> = full_names.iter().map(|s| s.as_str()).collect();
    full_sorted.sort_unstable();

    // Suppress false positive: when base_ix already has facts for the file
    // (from prior steps) the overlay correctly shadows them and replaces with
    // new_facts — so inc_sorted should match full_sorted.
    // If they differ, the overlay machinery is buggy.
    let _ = (base_ix, os); // consumed by the caller for effective_facts path; unused here
    inc_sorted == full_sorted
}

// ---------------------------------------------------------------------------
// sim helper: time one check_freshness_before_write call
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn timed_check(
    packet: &ContextPacket,
    intent: &WriteIntent,
    new_view: &codedb_view::effective::EffectiveView,
    lineage: &mut Lineage,
    ext: VersionCoord,
    res: VersionCoord,
    packet_inputs: &[(RepoPath, Hash)],
    input_paths: &[RepoPath],
) -> (WriteDecision, LatencySample) {
    // Stamp proxy timing.
    let t_stamp0 = Instant::now();
    let _stamp = ViewStamp::for_scope(&new_view.resolved, input_paths);
    let stamp_ns = t_stamp0.elapsed().as_nanos() as u64;

    // Classify proxy: iterate packet_inputs checking hash equality (mirrors classify loop cost).
    let t_classify0 = Instant::now();
    let _any_changed: bool = packet_inputs.iter().any(|(p, h)| {
        new_view
            .resolved
            .get(p)
            .map(|fv| fv.content_hash != *h)
            .unwrap_or(true)
    });
    let classify_ns = t_classify0.elapsed().as_nanos() as u64;

    // Gated timing: the real call.
    let t0 = Instant::now();
    let decision = check_freshness_before_write(packet, intent, new_view, lineage, ext, res);
    let total_ns = t0.elapsed().as_nanos() as u64;

    let barrier_ns = total_ns.saturating_sub(stamp_ns + classify_ns);

    (
        decision,
        LatencySample {
            total_ns,
            stamp_ns,
            classify_ns,
            barrier_ns,
        },
    )
}

// ---------------------------------------------------------------------------
// sim helper: run one simulation step
// ---------------------------------------------------------------------------

#[allow(clippy::too_many_arguments)]
fn run_step(
    step_idx: usize,
    step: &SimStep,
    durable: &DurableSnapshot,
    wt: &mut WorktreeOverlay,
    ed: &mut EditorOverlay,
    ix: &Indexes,
    os: &ObjectStore,
    lineage: &mut Lineage,
    current_files: &[(String, String)],
) -> SimEvent {
    let input_paths: Vec<RepoPath> = step.packet_input_paths.iter().map(RepoPath::new).collect();

    // T0: Build packet at the current effective view.
    let (packet, packet_inputs) = make_sim_packet(&input_paths, durable, wt, ed);

    // T1: Apply edit (if any) and capture the overlay delta for eq_ok check.
    // Also build the post-edit file state for the equivalence check.
    let delta_opt: Option<(OverlayDelta, Vec<(String, String)>)> = if let Some(edit) = &step.edit {
        let edit_path = RepoPath::new(&edit.path);
        match &edit.new_content {
            Some(content) => ed.put(edit_path.clone(), Some(content.as_bytes())),
            None => ed.put(edit_path.clone(), None),
        }

        // Re-extract the edited file into the overlay and fold shadows into lineage.
        let current_view = view_resolve(durable, wt, ed);
        let input = match &edit.new_content {
            Some(content) => BufferInput::Bytes(content.as_bytes().to_vec()),
            None => BufferInput::Tombstone,
        };
        let delta = extract_into_overlay(edit_path, input, &current_view, ix, Some((os, ix.root)));

        // Fold the delta's shadows into the running lineage.
        fold_shadows_into_lineage(&delta.shadows, lineage);

        // Build the post-edit file state for check_eq_ok (incremental must match this).
        let post_edit_files: Vec<(String, String)> = {
            let mut map: HashMap<String, String> = current_files
                .iter()
                .map(|(p, c)| (p.clone(), c.clone()))
                .collect();
            match &edit.new_content {
                Some(content) => {
                    map.insert(edit.path.clone(), content.clone());
                }
                None => {
                    map.remove(&edit.path);
                }
            }
            map.into_iter().collect()
        };

        Some((delta, post_edit_files))
    } else {
        None
    };

    // T2: Build the write-attempt view and ground-truth label.
    let new_view = view_resolve(durable, wt, ed);

    let view_at_attempt: Vec<(RepoPath, Hash, bool)> = packet_inputs
        .iter()
        .map(|(path, _)| {
            match new_view.resolved.get(path) {
                None => (path.clone(), Hash::of(b""), true), // absent = treat as tombstone
                Some(fv) => (
                    path.clone(),
                    fv.content_hash,
                    fv.state == FileState::Tombstone,
                ),
            }
        })
        .collect();

    let label_stale = is_genuinely_stale(&WriteAttempt {
        packet_inputs: packet_inputs.clone(),
        view_at_attempt,
    });

    let ext = sim_version_coord();
    let res = sim_version_coord();

    let first_input_path = input_paths
        .first()
        .cloned()
        .unwrap_or_else(|| RepoPath::new("src/lib.rs"));

    let intent = WriteIntent {
        reason: "sim".into(),
        target_scope: StaleScope::File(first_input_path),
    };

    // Cold run: lineage memo is cold.
    let (decision, latency_cold) = timed_check(
        &packet,
        &intent,
        &new_view,
        lineage,
        ext.clone(),
        res.clone(),
        &packet_inputs,
        &input_paths,
    );

    // Warm run: lineage memo is now warm from the cold call.
    let (_, latency_warm) = timed_check(
        &packet,
        &intent,
        &new_view,
        lineage,
        ext,
        res,
        &packet_inputs,
        &input_paths,
    );

    let blocked = matches!(decision, WriteDecision::Block(_));
    let allowed = matches!(decision, WriteDecision::Allow { .. });

    // Equivalence check: compare incremental overlay symbols for the edited file
    // against a standalone full extraction of that file.
    let eq_ok = if let Some((delta, _post_edit_files)) = &delta_opt {
        if let Some(edit) = &step.edit {
            check_eq_ok(ix, os, delta, &edit.path, edit.new_content.as_deref())
        } else {
            true
        }
    } else {
        true // no-edit: no structural change, trivially equal
    };

    SimEvent {
        step: step_idx,
        decision,
        label_stale,
        blocked,
        allowed,
        latency_cold,
        latency_warm,
        eq_ok,
    }
}

// ---------------------------------------------------------------------------
// Public: run_sim
// ---------------------------------------------------------------------------

/// Run the concurrent-edit simulator over a sequence of steps.
///
/// For each [`SimStep`]:
/// - T0: builds a [`ContextPacket`] recording current content hashes for
///   `packet_input_paths`.
/// - T1: applies `edit` (if `Some`) via the editor overlay and folds the
///   resulting [`ShadowFact`]s into the running [`Lineage`].
/// - T2: computes the engine-independent [`is_genuinely_stale`] label and
///   runs [`check_freshness_before_write`] against the updated view.
///
/// Returns one [`SimEvent`] per step.
///
/// # Determinism
///
/// The simulation is deterministic given the same `initial_files` and `steps`.
/// The `seed` in `knobs` is reserved for future randomized step generation.
pub fn run_sim(
    initial_files: &[(String, String)],
    steps: &[SimStep],
    _knobs: &SimKnobs,
) -> Vec<SimEvent> {
    let file_refs: Vec<(&str, &str)> = initial_files
        .iter()
        .map(|(p, c)| (p.as_str(), c.as_str()))
        .collect();

    let (_tmp, os, ix) = build_indexes_from_files(&file_refs);

    // Build the durable snapshot directly from initial_files content hashes.
    // ix.files values carry FileFact ids (content-addressed from path+hash+metadata),
    // NOT Hash::of(content_bytes). We use Hash::of(content.as_bytes()) directly.
    let durable_files: Vec<(RepoPath, Hash)> = initial_files
        .iter()
        .map(|(path, content)| (RepoPath::new(path), Hash::of(content.as_bytes())))
        .collect();
    let snap_id = ix.root;
    let durable = DurableSnapshot::from_files(snap_id, durable_files);

    let mut wt = WorktreeOverlay::default();
    let mut ed = EditorOverlay::default();

    let ext = sim_version_coord();
    let mut lineage = Lineage::empty();
    lineage.add_tool_chain(std::slice::from_ref(&ext));

    // Track the mutable file state for eq_ok checks.
    let mut current_files: HashMap<String, String> = initial_files
        .iter()
        .map(|(p, c)| (p.clone(), c.clone()))
        .collect();

    let mut events = Vec::with_capacity(steps.len());

    for (idx, step) in steps.iter().enumerate() {
        // Snapshot current file state as a Vec for check_eq_ok (updated AFTER run_step).
        let current_files_vec: Vec<(String, String)> = current_files
            .iter()
            .map(|(p, c)| (p.clone(), c.clone()))
            .collect();

        let event = run_step(
            idx,
            step,
            &durable,
            &mut wt,
            &mut ed,
            &ix,
            &os,
            &mut lineage,
            &current_files_vec,
        );

        // Apply the edit to current_files tracking AFTER the step.
        if let Some(edit) = &step.edit {
            match &edit.new_content {
                Some(content) => {
                    current_files.insert(edit.path.clone(), content.clone());
                }
                None => {
                    current_files.remove(&edit.path);
                }
            }
        }

        events.push(event);
    }

    events
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn initial_files() -> Vec<(String, String)> {
        vec![
            ("src/a.rs".into(), "pub fn a() -> u32 { 1 }\n".into()),
            ("src/b.rs".into(), "pub fn b() -> u32 { 2 }\n".into()),
        ]
    }

    /// An edit that touches a packet-input file should be labelled stale AND blocked.
    #[test]
    fn edit_on_packet_input_is_stale_and_blocked() {
        let files = initial_files();
        let steps = vec![SimStep {
            packet_input_paths: vec!["src/a.rs".into()],
            edit: Some(Edit {
                path: "src/a.rs".into(),
                new_content: Some("pub fn a() -> u32 { 99 }\n".into()),
            }),
        }];
        let knobs = SimKnobs::default();
        let events = run_sim(&files, &steps, &knobs);

        assert_eq!(events.len(), 1);
        let ev = &events[0];
        assert!(ev.label_stale, "edit on input must be genuinely stale");
        assert!(ev.blocked, "stale write must be blocked by the barrier");
        assert!(!ev.allowed);
    }

    /// A no-edit control step (no edit applied) must be labelled fresh AND allowed.
    #[test]
    fn no_edit_control_is_fresh_and_allowed() {
        let files = initial_files();
        let steps = vec![SimStep {
            packet_input_paths: vec!["src/a.rs".into()],
            edit: None, // no edit
        }];
        let knobs = SimKnobs::default();
        let events = run_sim(&files, &steps, &knobs);

        assert_eq!(events.len(), 1);
        let ev = &events[0];
        assert!(!ev.label_stale, "no-edit control must be labelled fresh");
        assert!(ev.allowed, "fresh packet must be allowed");
        assert!(!ev.blocked);
    }

    /// An edit on a non-packet file must be labelled fresh AND allowed.
    #[test]
    fn edit_on_non_packet_file_is_fresh_and_allowed() {
        let files = initial_files();
        // Packet reads only src/a.rs; edit is on src/b.rs.
        let steps = vec![SimStep {
            packet_input_paths: vec!["src/a.rs".into()],
            edit: Some(Edit {
                path: "src/b.rs".into(),
                new_content: Some("pub fn b() -> u32 { 999 }\n".into()),
            }),
        }];
        let knobs = SimKnobs::default();
        let events = run_sim(&files, &steps, &knobs);

        assert_eq!(events.len(), 1);
        let ev = &events[0];
        assert!(
            !ev.label_stale,
            "edit on non-packet file must be labelled fresh"
        );
        assert!(ev.allowed, "fresh packet must be allowed");
        assert!(!ev.blocked);
    }
}
