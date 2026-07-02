//! Write-gate types and the main barrier check function.
//!
//! [`check_freshness_before_write`] is the main entry point: it runs the full
//! barrier pipeline and returns [`WriteDecision::Allow`] only when the packet is
//! provably all-`Current` against the live view.  Every other path returns
//! [`WriteDecision::Block`] (fail-closed).

use std::collections::HashMap;
use std::fmt;

use codedb_freshness::{
    classify::Freshness,
    lineage::Lineage,
    vector::{InputId, VersionCoord},
};
use codedb_store::Hash;
use codedb_view::{
    effective::EffectiveView, guard::ViewMixError, stamp::ViewStamp, version::RepoPath,
};
use serde::{Deserialize, Serialize};

use codedb_context::packet::ContextPacket;

use crate::stale::{stale_facts_packet, StaleEntry, StaleScope};

/// The reason a write is being requested and its target scope.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteIntent {
    /// Human-readable description of why the write is being made.
    pub reason: String,
    /// The scope of graph entities the write will touch.
    pub target_scope: StaleScope,
}

/// The outcome of a barrier check: either the write is allowed or blocked.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum WriteDecision {
    /// The write is allowed. The view stamp and attested inputs are returned
    /// for the writer to embed in the new fact vectors.
    Allow {
        /// The view stamp at decision time.
        view: ViewStamp,
        /// The `(InputId, VersionCoord)` pairs attested as current.
        attested_inputs: Vec<(InputId, VersionCoord)>,
    },
    /// The write is blocked.
    Block(WriteBlock),
}

/// Explains why a write was blocked and how to remedy the situation.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteBlock {
    /// Machine-readable block code.
    pub code: BlockCode,
    /// Stale fact entries that caused the block.
    pub stale: Vec<StaleEntry>,
    /// The view stamp that the packet declared it was based on.
    pub declared_view: ViewStamp,
    /// The view stamp currently in play at decision time.
    pub current_view: ViewStamp,
    /// Suggested actions to resolve the block.
    pub remedy: Vec<RemedyAction>,
    /// Whether the caller may override the block. Always `false` — no
    /// overrides are supported; this field is a forward-compatibility hook.
    pub overridable: bool,
}

impl WriteBlock {
    /// Construct a new `WriteBlock`.
    ///
    /// `overridable` is always `false`.
    #[must_use]
    pub fn new(
        code: BlockCode,
        stale: Vec<StaleEntry>,
        declared_view: ViewStamp,
        current_view: ViewStamp,
        remedy: Vec<RemedyAction>,
    ) -> Self {
        Self {
            code,
            stale,
            declared_view,
            current_view,
            remedy,
            overridable: false,
        }
    }
}

/// Machine-readable code identifying the kind of block.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum BlockCode {
    /// One or more facts in the packet are stale against the current view.
    StaleContext,
    /// Freshness could not be determined for one or more facts.
    UnknownFreshness,
    /// The packet mixes facts from incompatible views.
    ViewMixing,
    /// The view has moved since the packet was assembled.
    ViewMoved,
    /// A fact in the packet is ahead of the declared view.
    AheadOfView,
}

/// An action that would resolve a `WriteBlock`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RemedyAction {
    /// Re-extract the given file to produce fresh facts.
    ReextractFile(RepoPath),
    /// Reassemble the context packet under the given view stamp.
    RebuildPacketUnderView(ViewStamp),
    /// Resolve the conflicted fact identified by its hash.
    ResolveConflict(Hash),
    /// Declare the given view as the authoritative view for the write.
    DeclareView(ViewStamp),
}

/// Errors returned by barrier operations.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BarrierError {
    /// The packet has no `view_header`; a header is required to check freshness.
    NoViewHeader,
    /// A `VersionCoord` or `InputId` could not be constructed from the packet data.
    MalformedVector(String),
}

impl fmt::Display for BarrierError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            BarrierError::NoViewHeader => {
                f.write_str("context packet has no view_header; cannot check freshness")
            }
            BarrierError::MalformedVector(msg) => {
                write!(f, "malformed version vector: {msg}")
            }
        }
    }
}

impl std::error::Error for BarrierError {}

// ---------------------------------------------------------------------------
// view_guard_replay
// ---------------------------------------------------------------------------

/// Scan the packet's `view_header.inputs` for view-mixing: the same path
/// appearing with two distinct content hashes.
///
/// Returns `Err(ViewMixError::WrongVersion)` for the first offending path, or
/// `Ok(())` when no duplicates exist.  If the packet has no `view_header` the
/// inputs list is empty, so `Ok(())` is returned (the caller should have
/// already handled `None` before reaching this function).
pub fn view_guard_replay(packet: &ContextPacket) -> Result<(), ViewMixError> {
    let inputs = match &packet.view_header {
        Some(h) => &h.inputs,
        None => return Ok(()),
    };

    let mut seen: HashMap<&RepoPath, Hash> = HashMap::new();
    for (path, hash, _layer) in inputs {
        match seen.get(path) {
            Some(&prev) if prev != *hash => {
                return Err(ViewMixError::WrongVersion {
                    path: path.clone(),
                    expected: prev,
                    got: *hash,
                });
            }
            _ => {
                seen.insert(path, *hash);
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// check_freshness_before_write
// ---------------------------------------------------------------------------

/// Run the full barrier check and return a [`WriteDecision`].
///
/// This is the authoritative write gate.  The decision depends entirely on the
/// packet's declared view and the current effective view — `intent.reason` is
/// **never** consulted for the verdict.
///
/// # Decision rules (in order)
///
/// 1. `packet.view_header` is `None` → `Block(UnknownFreshness)` — fail-closed.
/// 2. [`view_guard_replay`] returns `Err` → `Block(ViewMixing)`.
/// 3. [`stale_facts_packet`] fails → `Block(UnknownFreshness)` — fail-closed.
/// 4. Stale set is non-empty → `Block` with the appropriate [`BlockCode`] and
///    suggested [`RemedyAction`]s.
/// 5. Stale set is empty (all-`Current`) → `Allow`.
pub fn check_freshness_before_write(
    packet: &ContextPacket,
    _intent: &WriteIntent,
    current_view: &EffectiveView,
    lin: &mut Lineage,
    ext: VersionCoord,
    res: VersionCoord,
) -> WriteDecision {
    // Step 1: fail-closed on missing view header.
    let header = match &packet.view_header {
        Some(h) => h,
        None => {
            let dummy = dummy_stamp();
            return WriteDecision::Block(WriteBlock::new(
                BlockCode::UnknownFreshness,
                vec![],
                dummy.clone(),
                dummy,
                vec![],
            ));
        }
    };

    let declared_stamp = header.scoped_stamp.clone();

    // Derive current stamp over the packet's input paths.
    let input_paths: Vec<RepoPath> = header.inputs.iter().map(|(p, _, _)| p.clone()).collect();
    let current_stamp = ViewStamp::for_scope(&current_view.resolved, &input_paths);

    // Attested inputs for an Allow response.
    let attested_inputs: Vec<(InputId, VersionCoord)> = header
        .inputs
        .iter()
        .map(|(path, hash, _)| (InputId::File(path.clone()), VersionCoord::Content(*hash)))
        .collect();

    // Step 2: view-mixing check.
    if view_guard_replay(packet).is_err() {
        return WriteDecision::Block(WriteBlock::new(
            BlockCode::ViewMixing,
            vec![],
            declared_stamp.clone(),
            current_stamp,
            vec![RemedyAction::RebuildPacketUnderView(declared_stamp)],
        ));
    }

    // Step 3 + 4: stale classification.
    let stale = match stale_facts_packet(packet, current_view, lin, ext, res) {
        Err(_) => {
            return WriteDecision::Block(WriteBlock::new(
                BlockCode::UnknownFreshness,
                vec![],
                declared_stamp.clone(),
                current_stamp,
                vec![RemedyAction::RebuildPacketUnderView(declared_stamp)],
            ));
        }
        Ok(s) => s,
    };

    if stale.is_empty() {
        // Step 5: all-Current — Allow.
        return WriteDecision::Allow {
            view: declared_stamp,
            attested_inputs,
        };
    }

    // Block with classified code and remedies.
    let code = classify(&stale, &declared_stamp, &current_stamp);
    let remedy = remedies(&stale, &current_stamp);
    WriteDecision::Block(WriteBlock::new(
        code,
        stale,
        declared_stamp,
        current_stamp,
        remedy,
    ))
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// A blank stamp over an empty resolved map — used as a placeholder for
/// `Block` decisions when no real stamp can be derived.
fn dummy_stamp() -> ViewStamp {
    ViewStamp::of(&std::collections::BTreeMap::new())
}

/// Classify the stale set into a [`BlockCode`].
///
/// Priority order:
/// 1. Any `AheadOfView` → `AheadOfView`.
/// 2. Any `Unknown` → `UnknownFreshness`.
/// 3. `declared != current` AND all entries are `Stale` (version-moved) →
///    `ViewMoved`.
/// 4. Everything else → `StaleContext`.
fn classify(stale: &[StaleEntry], declared: &ViewStamp, current: &ViewStamp) -> BlockCode {
    if stale.iter().any(|e| e.state == Freshness::AheadOfView) {
        return BlockCode::AheadOfView;
    }
    if stale.iter().any(|e| e.state == Freshness::Unknown) {
        return BlockCode::UnknownFreshness;
    }
    if declared != current && stale.iter().all(|e| e.state == Freshness::Stale) {
        return BlockCode::ViewMoved;
    }
    BlockCode::StaleContext
}

/// Build the list of suggested [`RemedyAction`]s for the given stale entries.
///
/// - `ReextractFile` for each offending file in `Stale` or `Orphaned` entries.
/// - `ResolveConflict` for each `Conflicted` entry.
/// - A trailing `RebuildPacketUnderView(current_stamp)`.
fn remedies(stale: &[StaleEntry], current_stamp: &ViewStamp) -> Vec<RemedyAction> {
    let mut actions: Vec<RemedyAction> = Vec::new();
    let mut seen_files = std::collections::BTreeSet::new();

    for entry in stale {
        match entry.state {
            Freshness::Stale | Freshness::Orphaned => {
                for id in &entry.offending_inputs {
                    if let InputId::File(path) = id {
                        if seen_files.insert(path.clone()) {
                            actions.push(RemedyAction::ReextractFile(path.clone()));
                        }
                    }
                }
            }
            Freshness::Conflicted => {
                actions.push(RemedyAction::ResolveConflict(entry.fact));
            }
            _ => {}
        }
    }

    actions.push(RemedyAction::RebuildPacketUnderView(current_stamp.clone()));
    actions
}

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_context::packet::{
        ContextPacket, EdgeStep, PackedItem, SeedSource, SeedTrace, SliceMode,
    };
    use codedb_freshness::{lineage::Lineage, vector::VersionCoord};
    use codedb_overlay::shadow::ShadowFact;
    use codedb_resolve::{Confidence, EdgeKind};
    use codedb_store::Hash;
    use codedb_view::{
        effective::resolve,
        header::header_for,
        layer::{DurableSnapshot, EditorOverlay, WorktreeOverlay},
        version::RepoPath,
    };
    use std::collections::BTreeMap;

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    fn h(b: &[u8]) -> Hash {
        Hash::of(b)
    }

    fn p(s: &str) -> RepoPath {
        RepoPath::new(s)
    }

    fn tool_coord(s: &str) -> VersionCoord {
        VersionCoord::Tool {
            semver: s.into(),
            commit: "abc".into(),
        }
    }

    fn local_dummy_stamp() -> ViewStamp {
        ViewStamp::of(&BTreeMap::new())
    }

    fn make_view_ev(files: &[(&str, &[u8])]) -> codedb_view::effective::EffectiveView {
        let base = h(b"snap");
        let file_list: Vec<(RepoPath, Hash)> = files
            .iter()
            .map(|(path, content)| (RepoPath::new(*path), h(content)))
            .collect();
        let durable = DurableSnapshot::from_files(base, file_list);
        resolve(
            &durable,
            &WorktreeOverlay::default(),
            &EditorOverlay::default(),
        )
    }

    fn make_packet(file: &str, content: &[u8]) -> ContextPacket {
        let sym = h(file.as_bytes());
        let view = make_view_ev(&[(file, content)]);
        let header = header_for(&view, &[p(file)]);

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

    fn make_intent(reason: &str) -> WriteIntent {
        WriteIntent {
            reason: reason.into(),
            target_scope: StaleScope::File(p("src/lib.rs")),
        }
    }

    // -----------------------------------------------------------------------
    // Existing serialization tests
    // -----------------------------------------------------------------------

    #[test]
    fn write_intent_serializes() {
        let intent = WriteIntent {
            reason: "refactor".into(),
            target_scope: StaleScope::Symbol(Hash::of(b"sym")),
        };
        let json = serde_json::to_string(&intent).expect("serialize WriteIntent");
        let back: WriteIntent = serde_json::from_str(&json).expect("deserialize WriteIntent");
        assert_eq!(back.reason, "refactor");
    }

    #[test]
    fn write_decision_allow_serializes() {
        let decision = WriteDecision::Allow {
            view: local_dummy_stamp(),
            attested_inputs: vec![],
        };
        let json = serde_json::to_string(&decision).expect("serialize WriteDecision::Allow");
        assert!(json.contains("Allow"));
    }

    #[test]
    fn write_block_overridable_is_always_false() {
        let block = WriteBlock::new(
            BlockCode::StaleContext,
            vec![],
            local_dummy_stamp(),
            local_dummy_stamp(),
            vec![],
        );
        assert!(
            !block.overridable,
            "WriteBlock::overridable must always be false"
        );

        let json = serde_json::to_string(&block).expect("serialize WriteBlock");
        let back: WriteBlock = serde_json::from_str(&json).expect("deserialize WriteBlock");
        assert!(
            !back.overridable,
            "round-tripped WriteBlock must still have overridable=false"
        );
    }

    #[test]
    fn block_code_serializes() {
        for code in [
            BlockCode::StaleContext,
            BlockCode::UnknownFreshness,
            BlockCode::ViewMixing,
            BlockCode::ViewMoved,
            BlockCode::AheadOfView,
        ] {
            let json = serde_json::to_string(&code).expect("serialize BlockCode");
            let back: BlockCode = serde_json::from_str(&json).expect("deserialize BlockCode");
            assert_eq!(code, back);
        }
    }

    #[test]
    fn remedy_action_serializes() {
        let actions = vec![
            RemedyAction::ReextractFile(RepoPath::new("src/lib.rs")),
            RemedyAction::RebuildPacketUnderView(local_dummy_stamp()),
            RemedyAction::ResolveConflict(Hash::of(b"conflict")),
            RemedyAction::DeclareView(local_dummy_stamp()),
        ];
        for action in actions {
            let json = serde_json::to_string(&action).expect("serialize RemedyAction");
            let _back: RemedyAction =
                serde_json::from_str(&json).expect("deserialize RemedyAction");
        }
    }

    #[test]
    fn barrier_error_display() {
        assert!(BarrierError::NoViewHeader
            .to_string()
            .contains("view_header"));
        assert!(BarrierError::MalformedVector("bad".into())
            .to_string()
            .contains("bad"));
    }

    // -----------------------------------------------------------------------
    // view_guard_replay
    // -----------------------------------------------------------------------

    #[test]
    fn view_guard_replay_no_header_ok() {
        let mut packet = make_packet("src/lib.rs", b"pub fn foo() {}");
        packet.view_header = None;
        assert!(view_guard_replay(&packet).is_ok());
    }

    #[test]
    fn view_guard_replay_single_path_ok() {
        let packet = make_packet("src/lib.rs", b"pub fn foo() {}");
        assert!(view_guard_replay(&packet).is_ok());
    }

    #[test]
    fn view_guard_replay_identical_dup_ok() {
        let mut packet = make_packet("src/lib.rs", b"pub fn foo() {}");
        if let Some(ref mut hdr) = packet.view_header {
            let first = hdr.inputs[0].clone();
            hdr.inputs.push(first);
        }
        assert!(view_guard_replay(&packet).is_ok());
    }

    #[test]
    fn view_guard_replay_dup_diff_hash_errors() {
        let mut packet = make_packet("src/lib.rs", b"pub fn foo() {}");
        if let Some(ref mut hdr) = packet.view_header {
            let (path, _hash, layer) = hdr.inputs[0].clone();
            hdr.inputs.push((path, h(b"different content"), layer));
        }
        let err = view_guard_replay(&packet).expect_err("must error on dup path");
        assert!(
            matches!(err, codedb_view::guard::ViewMixError::WrongVersion { .. }),
            "expected WrongVersion, got {err:?}"
        );
    }

    // -----------------------------------------------------------------------
    // check_freshness_before_write — one test per outcome
    // -----------------------------------------------------------------------

    #[test]
    fn cfbw_all_current_yields_allow() {
        let file = "src/lib.rs";
        let content = b"pub fn foo() {}";
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");

        let packet = make_packet(file, content);
        let current_view = make_view_ev(&[(file, content)]);
        let mut lin = Lineage::empty();
        lin.add_tool_chain(std::slice::from_ref(&ext));

        let decision = check_freshness_before_write(
            &packet,
            &make_intent("analysis"),
            &current_view,
            &mut lin,
            ext,
            res,
        );

        match decision {
            WriteDecision::Allow {
                attested_inputs, ..
            } => {
                let file_id = InputId::File(p(file));
                assert!(
                    attested_inputs.iter().any(|(id, _)| id == &file_id),
                    "attested_inputs must include the file InputId"
                );
            }
            WriteDecision::Block(b) => panic!("expected Allow, got Block({:?})", b.code),
        }
    }

    /// One Stale fact with differing stamps ⇒ Block(ViewMoved) — stamps differ + all-Stale.
    #[test]
    fn cfbw_stale_fact_yields_block() {
        let file = "src/lib.rs";
        let old = b"pub fn foo() {}";
        let new = b"pub fn foo() { 42 }";
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");

        let packet = make_packet(file, old);
        let current_view = make_view_ev(&[(file, new)]);

        let shadows = vec![ShadowFact::SupersededBy {
            old: h(old),
            new: h(new),
            in_view: local_dummy_stamp(),
        }];
        let mut lin = Lineage::from_shadows(&shadows);
        lin.add_tool_chain(std::slice::from_ref(&ext));

        let decision = check_freshness_before_write(
            &packet,
            &make_intent("write after edit"),
            &current_view,
            &mut lin,
            ext,
            res,
        );

        // The packet is stale — must block. Stamps differ (old vs new content) → ViewMoved.
        match decision {
            WriteDecision::Block(b) => {
                assert_eq!(b.stale.len(), 1, "exactly one stale entry");
                assert!(!b.remedy.is_empty(), "remedy must be non-empty");
                assert!(!b.overridable, "must never be overridable");
                // With stamps differing and all-Stale entries, classify returns ViewMoved.
                assert_eq!(b.code, BlockCode::ViewMoved);
            }
            WriteDecision::Allow { .. } => panic!("expected Block, got Allow"),
        }
    }

    /// StaleContext: stale entries where stamps are equal but facts are still blocked
    /// (e.g. when some entries are Orphaned, preventing ViewMoved classification).
    #[test]
    fn cfbw_orphaned_fact_yields_block_stale_context() {
        let file = "src/lib.rs";
        let content = b"pub fn foo() {}";
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");

        // Packet was built against the file being present; current view tombstones it.
        use codedb_view::layer::{OverlaySource, WorktreeOverlay};
        let base = h(b"snap");
        let durable =
            codedb_view::layer::DurableSnapshot::from_files(base, vec![(p(file), h(content))]);
        let mut worktree = WorktreeOverlay::default();
        worktree.put(p(file), None); // tombstone
        let current_view = resolve(&durable, &worktree, &EditorOverlay::default());

        // Packet still claims the file is present.
        let packet = make_packet(file, content);
        let mut lin = Lineage::empty();
        lin.add_tool_chain(std::slice::from_ref(&ext));

        let decision = check_freshness_before_write(
            &packet,
            &make_intent("write with tombstoned file"),
            &current_view,
            &mut lin,
            ext,
            res,
        );

        // Orphaned entries do NOT trigger ViewMoved (only all-Stale does), so
        // the fallthrough is StaleContext.
        match decision {
            WriteDecision::Block(b) => {
                assert!(!b.stale.is_empty(), "stale set must be non-empty");
                assert!(!b.remedy.is_empty(), "remedy must be non-empty");
                assert!(!b.overridable);
                // classify() falls through to StaleContext when entries are Orphaned.
                assert_eq!(b.code, BlockCode::StaleContext);
            }
            WriteDecision::Allow { .. } => panic!("expected Block, got Allow"),
        }
    }

    #[test]
    fn cfbw_no_view_header_yields_block_unknown_freshness() {
        let mut packet = make_packet("src/lib.rs", b"fn main() {}");
        packet.view_header = None;
        let current_view = make_view_ev(&[]);
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");
        let mut lin = Lineage::empty();

        let decision = check_freshness_before_write(
            &packet,
            &make_intent("no header"),
            &current_view,
            &mut lin,
            ext,
            res,
        );

        match decision {
            WriteDecision::Block(b) => {
                assert_eq!(b.code, BlockCode::UnknownFreshness);
                assert!(!b.overridable);
            }
            WriteDecision::Allow { .. } => panic!("expected Block(UnknownFreshness), got Allow"),
        }
    }

    #[test]
    fn cfbw_view_mixing_yields_block_view_mixing() {
        let mut packet = make_packet("src/lib.rs", b"pub fn foo() {}");
        if let Some(ref mut hdr) = packet.view_header {
            let (path, _hash, layer) = hdr.inputs[0].clone();
            hdr.inputs.push((path, h(b"different"), layer));
        }
        let current_view = make_view_ev(&[("src/lib.rs", b"pub fn foo() {}")]);
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");
        let mut lin = Lineage::empty();
        lin.add_tool_chain(std::slice::from_ref(&ext));

        let decision = check_freshness_before_write(
            &packet,
            &make_intent("mixed view"),
            &current_view,
            &mut lin,
            ext,
            res,
        );

        match decision {
            WriteDecision::Block(b) => {
                assert_eq!(b.code, BlockCode::ViewMixing);
                assert!(!b.overridable);
            }
            WriteDecision::Allow { .. } => panic!("expected Block(ViewMixing), got Allow"),
        }
    }

    /// fact coord is newer than view (old→new in lineage, packet has new, view has old).
    #[test]
    fn cfbw_ahead_of_view_yields_block_ahead_of_view() {
        let file = "src/lib.rs";
        let old = b"pub fn old() {}";
        let new = b"pub fn new() {}";
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");

        // Packet was built with `new` content; current view only has `old`.
        let packet = make_packet(file, new);
        let current_view = make_view_ev(&[(file, old)]);

        // old → new in lineage: view presents old, fact carries new ⇒ YBeforeX ⇒ AheadOfView.
        let shadows = vec![ShadowFact::SupersededBy {
            old: h(old),
            new: h(new),
            in_view: local_dummy_stamp(),
        }];
        let mut lin = Lineage::from_shadows(&shadows);
        lin.add_tool_chain(std::slice::from_ref(&ext));

        let decision = check_freshness_before_write(
            &packet,
            &make_intent("write ahead"),
            &current_view,
            &mut lin,
            ext,
            res,
        );

        match decision {
            WriteDecision::Block(b) => {
                assert_eq!(b.code, BlockCode::AheadOfView);
                assert!(!b.overridable);
            }
            WriteDecision::Allow { .. } => panic!("expected Block(AheadOfView), got Allow"),
        }
    }

    /// classify() returns ViewMoved when declared != current and all entries are Stale.
    #[test]
    fn classify_view_moved_when_stamps_differ_all_stale() {
        let file_id = InputId::File(p("src/lib.rs"));
        let stale_entry = StaleEntry {
            fact: h(b"fact"),
            state: codedb_freshness::classify::Freshness::Stale,
            offending_inputs: vec![file_id],
            view_presents: vec![],
            confidence: codedb_resolve::Confidence::Exact,
        };
        let declared = make_view_ev(&[("src/lib.rs", b"v1")]).stamp;
        let current = make_view_ev(&[("src/lib.rs", b"v2")]).stamp;

        let code = classify(&[stale_entry], &declared, &current);
        assert_eq!(code, BlockCode::ViewMoved);
    }

    // -----------------------------------------------------------------------
    // Invariant: intent.reason never influences the verdict
    // -----------------------------------------------------------------------

    #[test]
    fn cfbw_intent_reason_never_allows_on_stale_packet() {
        let reasons = [
            "security fix",
            "urgent patch",
            "override",
            "force",
            "allow",
            "ALLOW",
            "",
            "please just let me write",
            "admin",
            "bypass",
        ];

        let file = "src/lib.rs";
        let old = b"pub fn foo() {}";
        let new = b"pub fn foo() { 99 }";
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");

        let shadows = vec![ShadowFact::SupersededBy {
            old: h(old),
            new: h(new),
            in_view: local_dummy_stamp(),
        }];
        let current_view = make_view_ev(&[(file, new)]);

        for reason in reasons {
            let packet = make_packet(file, old);
            let mut lin = Lineage::from_shadows(&shadows);
            lin.add_tool_chain(std::slice::from_ref(&ext));

            let intent = WriteIntent {
                reason: reason.into(),
                target_scope: StaleScope::File(p(file)),
            };
            let decision = check_freshness_before_write(
                &packet,
                &intent,
                &current_view,
                &mut lin,
                ext.clone(),
                res.clone(),
            );

            assert!(
                matches!(decision, WriteDecision::Block(_)),
                "intent reason '{reason}' must never yield Allow on a stale packet"
            );
        }
    }

    // -----------------------------------------------------------------------
    // remedies() helper
    // -----------------------------------------------------------------------

    #[test]
    fn remedies_produces_reextract_and_rebuild() {
        let file_id = InputId::File(p("src/lib.rs"));
        let stale_entry = StaleEntry {
            fact: h(b"fact"),
            state: codedb_freshness::classify::Freshness::Stale,
            offending_inputs: vec![file_id],
            view_presents: vec![],
            confidence: codedb_resolve::Confidence::Exact,
        };
        let stamp = local_dummy_stamp();
        let actions = remedies(&[stale_entry], &stamp);

        assert!(
            actions
                .iter()
                .any(|a| matches!(a, RemedyAction::ReextractFile(_))),
            "must include ReextractFile"
        );
        assert!(
            matches!(
                actions.last(),
                Some(RemedyAction::RebuildPacketUnderView(_))
            ),
            "must end with RebuildPacketUnderView"
        );
    }
}
