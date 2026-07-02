//! Stale-fact types and detection functions.
//!
//! [`StaleEntry`] represents a single fact that is no longer current against
//! the live view.  [`stale_facts`] scans a slice of `(Hash, VersionVector)`
//! pairs and returns one entry per non-`Current` fact.  [`stale_facts_packet`]
//! is the high-level entry point that drives the full pipeline from a
//! [`codedb_context::packet::ContextPacket`] to a list of stale entries.

use codedb_context::packet::ContextPacket;
use codedb_freshness::{
    classify::{freshness, Freshness, ViewVector},
    lineage::Lineage,
    vector::{InputId, VersionCoord, VersionVector},
    view_vector::{file_inputs_of, view_vector_for},
};
use codedb_resolve::Confidence;
use codedb_store::Hash;
use codedb_view::{effective::EffectiveView, version::RepoPath};
use serde::{Deserialize, Serialize};

use crate::barrier::BarrierError;
use crate::packet_view::packet_input_vectors;

/// The scope of graph entities a write will touch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum StaleScope {
    /// A single symbol fact identified by its hash.
    Symbol(Hash),
    /// All facts whose source file matches this path.
    File(RepoPath),
    /// All facts in a named module.
    Module(String),
    /// An explicit subgraph of fact hashes.
    Subgraph(Vec<Hash>),
}

/// One stale fact entry returned by the barrier check.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StaleEntry {
    /// The content-addressed identity of the stale fact.
    pub fact: Hash,
    /// The freshness state of the fact (never `Current`).
    pub state: Freshness,
    /// The `InputId`s whose version in the fact vector no longer matches the view.
    pub offending_inputs: Vec<InputId>,
    /// The `(InputId, VersionCoord)` pairs as presented by the *current* view for
    /// the offending inputs.
    pub view_presents: Vec<(InputId, VersionCoord)>,
    /// Confidence of the staleness determination.
    ///
    /// Currently always `Confidence::Exact` (the barrier has full vector
    /// information).  Reserved for future use when partial vector information
    /// may cause the determination to be probabilistic.
    pub confidence: Confidence,
}

// ---------------------------------------------------------------------------
// stale_facts
// ---------------------------------------------------------------------------

/// Classify a slice of `(fact_hash, VersionVector)` pairs against the current
/// `ViewVector` and return one [`StaleEntry`] per non-`Current` fact.
///
/// For each fact that is not `Current`:
/// - `offending_inputs`: the `InputId`s in the fact's vector whose view coord
///   differs from (or is absent from) the view vector's `coords`.
/// - `view_presents`: the `(InputId, current_coord)` pair for each offending input
///   that the view does have (absent inputs are listed without a coord pair;
///   callers can distinguish tombstones via `state == Orphaned`).
/// - `confidence`: always `Confidence::Exact` (full vector information available).
pub fn stale_facts(
    facts: &[(Hash, VersionVector)],
    current: &ViewVector,
    lin: &mut Lineage,
) -> Vec<StaleEntry> {
    let mut result = Vec::new();

    for (hash, vv) in facts {
        let state = freshness(vv, current, lin);
        if state == Freshness::Current {
            continue;
        }

        let mut offending_inputs = Vec::new();
        let mut view_presents = Vec::new();

        for (id, fact_coord) in &vv.entries {
            match current.coords.get(id) {
                Some(view_coord) if view_coord == fact_coord => {
                    // Matches — not offending.
                }
                Some(view_coord) => {
                    // Present but different version.
                    offending_inputs.push(id.clone());
                    view_presents.push((id.clone(), view_coord.clone()));
                }
                None => {
                    // Tombstoned or absent from view — offending; no view coord to present.
                    offending_inputs.push(id.clone());
                }
            }
        }

        result.push(StaleEntry {
            fact: *hash,
            state,
            offending_inputs,
            view_presents,
            confidence: Confidence::Exact,
        });
    }

    result
}

// ---------------------------------------------------------------------------
// stale_facts_packet
// ---------------------------------------------------------------------------

/// High-level pipeline: packet → fact vectors → current view vector → stale entries.
///
/// Returns `Err(BarrierError::NoViewHeader)` if `packet.view_header` is `None`.
///
/// # Pipeline
///
/// 1. [`packet_input_vectors`] — extract `(symbol_hash, VersionVector)` from each
///    packed item.
/// 2. [`file_inputs_of`] — derive the union of `File(_)` paths from those vectors.
/// 3. [`view_vector_for`] — build the current `ViewVector` for those paths.
/// 4. [`stale_facts`] — classify each vector and collect non-`Current` entries.
pub fn stale_facts_packet(
    packet: &ContextPacket,
    current_view: &EffectiveView,
    lin: &mut Lineage,
    ext: VersionCoord,
    res: VersionCoord,
) -> Result<Vec<StaleEntry>, BarrierError> {
    let pairs = packet_input_vectors(packet, ext.clone(), res.clone())?;
    let refs: Vec<&VersionVector> = pairs.iter().map(|(_, vv)| vv).collect();
    let file_inputs = file_inputs_of(&refs);
    let current = view_vector_for(current_view, &file_inputs, ext, res);
    Ok(stale_facts(&pairs, &current, lin))
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_context::packet::{
        ContextPacket, EdgeStep, PackedItem, SeedSource, SeedTrace, SliceMode,
    };
    use codedb_freshness::vector::VersionCoord;
    use codedb_overlay::shadow::ShadowFact;
    use codedb_resolve::{Confidence, EdgeKind};
    use codedb_store::Hash;
    use codedb_view::{
        effective::resolve,
        header::header_for,
        layer::{DurableSnapshot, EditorOverlay, OverlaySource, WorktreeOverlay},
        stamp::ViewStamp,
        version::RepoPath,
    };
    use std::collections::BTreeMap;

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

    fn empty_stamp() -> ViewStamp {
        ViewStamp::of(&BTreeMap::new())
    }

    fn make_view(files: &[(&str, &[u8])]) -> codedb_view::effective::EffectiveView {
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

    fn make_packet_with_header(
        file: &str,
        content: &[u8],
        ext: VersionCoord,
        res: VersionCoord,
    ) -> ContextPacket {
        let _ = (ext, res); // coords only used for the vector, not the packet itself
        let sym = Hash::of(file.as_bytes());
        let view = make_view(&[(file, content)]);
        let touched = [p(file)];
        let header = header_for(&view, &touched);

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

    // -----------------------------------------------------------------------
    // Test: packet whose inputs match current view ⇒ empty stale list
    // -----------------------------------------------------------------------

    #[test]
    fn packet_inputs_match_view_no_stale_entries() {
        let file = "src/lib.rs";
        let content = b"pub fn foo() {}";
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");

        let packet = make_packet_with_header(file, content, ext.clone(), res.clone());
        let current_view = make_view(&[(file, content)]);
        let mut lin = Lineage::empty();
        lin.add_tool_chain(std::slice::from_ref(&ext));

        let stale = stale_facts_packet(&packet, &current_view, &mut lin, ext, res)
            .expect("stale_facts_packet must succeed");
        assert!(
            stale.is_empty(),
            "no stale entries expected when view matches packet inputs"
        );
    }

    // -----------------------------------------------------------------------
    // Test: file has newer hash in current view ⇒ one StaleEntry{state:Stale}
    // -----------------------------------------------------------------------

    #[test]
    fn newer_file_hash_in_view_yields_stale_entry() {
        let file = "src/lib.rs";
        let old_content = b"pub fn foo() {}";
        let new_content = b"pub fn foo() { 42 }";
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");

        // Packet was built against old_content.
        let packet = make_packet_with_header(file, old_content, ext.clone(), res.clone());

        // Current view has new_content — the file moved forward.
        let current_view = make_view(&[(file, new_content)]);

        // Build lineage: old → new
        let old_hash = h(old_content);
        let new_hash = h(new_content);
        let shadows = vec![ShadowFact::SupersededBy {
            old: old_hash,
            new: new_hash,
            in_view: empty_stamp(),
        }];
        let mut lin = Lineage::from_shadows(&shadows);
        lin.add_tool_chain(std::slice::from_ref(&ext));

        let stale = stale_facts_packet(&packet, &current_view, &mut lin, ext, res)
            .expect("stale_facts_packet must succeed");

        assert_eq!(stale.len(), 1, "expected exactly one stale entry");
        assert_eq!(stale[0].state, Freshness::Stale, "state must be Stale");
        let file_id = InputId::File(p(file));
        assert!(
            stale[0].offending_inputs.contains(&file_id),
            "offending_inputs must include the file's InputId"
        );
    }

    // -----------------------------------------------------------------------
    // Test: current view tombstones the file ⇒ StaleEntry{state:Orphaned}
    // -----------------------------------------------------------------------

    #[test]
    fn tombstoned_file_yields_orphaned_entry() {
        let file = "src/gone.rs";
        let content = b"pub fn gone() {}";
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");

        // Packet was built against the file being present.
        let packet = make_packet_with_header(file, content, ext.clone(), res.clone());

        // Current view: file is tombstoned (deleted).
        let base = h(b"snap");
        let durable = DurableSnapshot::from_files(base, vec![(p(file), h(content))]);
        let mut worktree = WorktreeOverlay::default();
        worktree.put(p(file), None); // None = tombstone
        let current_view = resolve(&durable, &worktree, &EditorOverlay::default());

        let mut lin = Lineage::empty();
        lin.add_tool_chain(std::slice::from_ref(&ext));

        let stale = stale_facts_packet(&packet, &current_view, &mut lin, ext, res)
            .expect("stale_facts_packet must succeed");

        assert_eq!(stale.len(), 1, "expected exactly one stale entry");
        assert_eq!(
            stale[0].state,
            Freshness::Orphaned,
            "state must be Orphaned"
        );
    }

    // -----------------------------------------------------------------------
    // Test: view_header == None ⇒ Err(NoViewHeader)
    // -----------------------------------------------------------------------

    #[test]
    fn no_view_header_returns_error() {
        let sym = Hash::of(b"sym");
        let packet = ContextPacket {
            task: "test".into(),
            snapshot: "snap".into(),
            git_commit: "abc".into(),
            budget: 4096,
            used_tokens: 0,
            truncated: false,
            dropped_count: 0,
            seeds: vec![SeedTrace {
                symbol: sym,
                name_path: "test".into(),
                source: SeedSource::Explicit,
                strength: 1.0,
            }],
            items: vec![PackedItem {
                symbol: sym,
                name_path: "test".into(),
                file: "src/lib.rs".to_string(),
                byte_range: (0, 10),
                mode: SliceMode::FullBody,
                score: 1.0,
                why: vec![],
                est_tokens: 5,
                text: None,
            }],
            flags: vec![],
            advisory_seeds: vec![],
            view_header: None,
            memory: vec![],
            mem_used_tokens: 0,
            beliefs: vec![],
            frontier: vec![],
            contracts: vec![],
        };

        let current_view = make_view(&[]);
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");
        let mut lin = Lineage::empty();

        let err = stale_facts_packet(&packet, &current_view, &mut lin, ext, res)
            .expect_err("must return Err when view_header is None");
        assert_eq!(err, BarrierError::NoViewHeader);
    }

    // -----------------------------------------------------------------------
    // Serialization: StaleEntry serializes cleanly
    // -----------------------------------------------------------------------

    #[test]
    fn stale_entry_serializes() {
        let entry = StaleEntry {
            fact: h(b"fact"),
            state: Freshness::Stale,
            offending_inputs: vec![InputId::File(p("src/lib.rs"))],
            view_presents: vec![(
                InputId::File(p("src/lib.rs")),
                VersionCoord::Content(h(b"new")),
            )],
            confidence: Confidence::Exact,
        };
        let json = serde_json::to_string(&entry).expect("serialize StaleEntry");
        let _back: StaleEntry = serde_json::from_str(&json).expect("deserialize StaleEntry");
    }

    // -----------------------------------------------------------------------
    // StaleScope serializes cleanly
    // -----------------------------------------------------------------------

    #[test]
    fn stale_scope_variants_serialize() {
        let scopes: Vec<StaleScope> = vec![
            StaleScope::Symbol(h(b"sym")),
            StaleScope::File(p("src/lib.rs")),
            StaleScope::Module("crate::foo".into()),
            StaleScope::Subgraph(vec![h(b"a"), h(b"b")]),
        ];
        for scope in scopes {
            let json = serde_json::to_string(&scope).expect("serialize StaleScope");
            let _back: StaleScope = serde_json::from_str(&json).expect("deserialize StaleScope");
        }
    }
}
