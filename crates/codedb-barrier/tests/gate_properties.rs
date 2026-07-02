//! Task 3 gate-property tests for `check_freshness_before_write`.
//!
//! Tests:
//! 1. **100%-catch (proptest):** any edit to a packet-input file ⇒ always `Block`.
//! 2. **No-override:** a stale packet × any `WriteIntent` ⇒ always `Block`.
//! 3. **Fail-closed:** `view_header = None` ⇒ `Block(UnknownFreshness)`.
//! 4. **Integration:** edit a packet-input file ⇒ `Block`; perform the remedy ⇒ `Allow`.
//!
//! These tests use hand-constructed packets and views rather than `extract_into_overlay`
//! (which requires a real git repo + tree-sitter extraction pass), which is architecturally
//! equivalent and keeps the suite fast.

use codedb_barrier::barrier::{
    check_freshness_before_write, BlockCode, WriteDecision, WriteIntent,
};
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
    stamp::ViewStamp,
    version::RepoPath,
};
use proptest::prelude::*;
use std::collections::BTreeMap;

use codedb_barrier::stale::StaleScope;

// ---------------------------------------------------------------------------
// Shared helpers
// ---------------------------------------------------------------------------

fn h(b: &[u8]) -> Hash {
    Hash::of(b)
}

fn p(s: &str) -> RepoPath {
    RepoPath::new(s)
}

fn tool_coord() -> VersionCoord {
    VersionCoord::Tool {
        semver: "1.0.0".into(),
        commit: "abc123".into(),
    }
}

fn empty_stamp() -> ViewStamp {
    ViewStamp::of(&BTreeMap::new())
}

/// Build an `EffectiveView` from `(path, content)` pairs (all Durable layer).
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

/// Build a packet with a `view_header` over `files`, using the first file's
/// hash as the item symbol.
fn make_packet(files: &[(&str, &[u8])]) -> ContextPacket {
    assert!(!files.is_empty(), "make_packet: need at least one file");
    let view = make_view(files);
    let touched: Vec<RepoPath> = files.iter().map(|(f, _)| p(f)).collect();
    let header = header_for(&view, &touched);

    // One item per file so the packet covers all inputs.
    let items: Vec<PackedItem> = files
        .iter()
        .map(|(file, content)| {
            let sym = h(file.as_bytes());
            PackedItem {
                symbol: sym,
                name_path: format!("test::{}", file.replace('/', "_")),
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
            }
        })
        .collect();

    let seeds: Vec<SeedTrace> = files
        .iter()
        .map(|(file, _)| {
            let sym = h(file.as_bytes());
            SeedTrace {
                symbol: sym,
                name_path: format!("test::{}", file.replace('/', "_")),
                source: SeedSource::Explicit,
                strength: 1.0,
            }
        })
        .collect();

    ContextPacket {
        task: "test".into(),
        snapshot: "snap".into(),
        git_commit: "abc".into(),
        budget: 65536,
        used_tokens: 100,
        truncated: false,
        dropped_count: 0,
        seeds,
        items,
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

/// Build a `Lineage` that records `old_hash → new_hash` for a content transition.
fn lineage_with_edit(old_hash: Hash, new_hash: Hash, tc: VersionCoord) -> Lineage {
    let shadows = vec![ShadowFact::SupersededBy {
        old: old_hash,
        new: new_hash,
        in_view: empty_stamp(),
    }];
    let mut lin = Lineage::from_shadows(&shadows);
    lin.add_tool_chain(&[tc]);
    lin
}

fn make_intent(reason: &str) -> WriteIntent {
    WriteIntent {
        reason: reason.into(),
        target_scope: StaleScope::File(p("src/lib.rs")),
    }
}

// ---------------------------------------------------------------------------
// 1. 100%-catch property (proptest)
//
// For any packet over N files: edit exactly ONE packet-input file →
// `check_freshness_before_write` MUST return `Block`, never `Allow`.
//
// Negative control: editing a file that is NOT a packet input → `Allow`.
// ---------------------------------------------------------------------------

proptest! {
    #![proptest_config(ProptestConfig::with_cases(64))]

    /// Editing any single packet-input file always yields `Block`.
    #[test]
    fn prop_edit_packet_input_always_blocks(
        // 1–3 files in the packet (short paths to keep things manageable).
        n_files in 1usize..=3usize,
        // Which file gets edited (index into n_files).
        edit_idx in 0usize..3usize,
        // New content tag (0–7, mapped to distinct byte content).
        new_tag in 0u8..8u8,
    ) {
        let n = n_files;
        let edit_idx = edit_idx % n; // clamp to valid range

        // Build n files with distinct original content.
        let paths: Vec<String> = (0..n).map(|i| format!("src/file{i}.rs")).collect();
        let original_contents: Vec<Vec<u8>> = (0..n)
            .map(|i| format!("pub fn f{i}() {{ 0 }}").into_bytes())
            .collect();

        let files: Vec<(&str, &[u8])> = paths
            .iter()
            .zip(original_contents.iter())
            .map(|(p, c)| (p.as_str(), c.as_slice()))
            .collect();

        let packet = make_packet(&files);

        // Simulate an edit to `files[edit_idx]`: new content must be different.
        let new_content = format!("pub fn f{edit_idx}() {{ {} }}", new_tag).into_bytes();
        // Make sure the new content's hash differs from the original.
        prop_assume!(h(&new_content) != h(&original_contents[edit_idx]));

        // Build the current view: replace edited file with new content.
        let mut updated_files: Vec<(&str, Vec<u8>)> = paths
            .iter()
            .zip(original_contents.iter())
            .map(|(p, c)| (p.as_str(), c.clone()))
            .collect();
        updated_files[edit_idx].1 = new_content.clone();

        let updated_refs: Vec<(&str, &[u8])> = updated_files
            .iter()
            .map(|(p, c)| (*p, c.as_slice()))
            .collect();
        let current_view = make_view(&updated_refs);

        let old_hash = h(&original_contents[edit_idx]);
        let new_hash = h(&new_content);
        let tc = tool_coord();
        let mut lin = lineage_with_edit(old_hash, new_hash, tc.clone());

        let intent = make_intent("write after edit");
        let decision = check_freshness_before_write(
            &packet,
            &intent,
            &current_view,
            &mut lin,
            tc.clone(),
            tc,
        );

        let block = match decision {
            WriteDecision::Block(b) => b,
            WriteDecision::Allow { .. } => {
                return Err(proptest::test_runner::TestCaseError::fail(
                    "editing a packet-input file must always yield Block, got Allow",
                ));
            }
        };
        prop_assert_ne!(
            block.code,
            BlockCode::UnknownFreshness,
            "block must be for the right reason (Stale/ViewMoved), not UnknownFreshness — \
             which would mask a lineage-threading regression behind the fail-closed fallback"
        );
    }

    /// Editing a file NOT in the packet yields Allow (negative control).
    #[test]
    fn prop_edit_non_packet_file_allows(
        // New content tag for the non-packet file.
        new_tag in 0u8..8u8,
    ) {
        // Packet covers only "src/a.rs".
        let packet_file = "src/a.rs";
        let packet_content = b"pub fn a() {}";
        let packet = make_packet(&[(packet_file, packet_content)]);

        // Non-packet file "src/b.rs" gets edited.
        let b_original = b"pub fn b() {}";
        let b_new = format!("pub fn b() {{ {} }}", new_tag).into_bytes();

        // Current view: a.rs unchanged, b.rs edited.
        let current_view = make_view(&[(packet_file, packet_content), ("src/b.rs", &b_new)]);

        let old_hash = h(b_original);
        let new_hash = h(&b_new);
        prop_assume!(old_hash != new_hash);

        let tc = tool_coord();
        let mut lin = lineage_with_edit(old_hash, new_hash, tc.clone());

        let intent = make_intent("write while non-packet file changed");
        let decision = check_freshness_before_write(
            &packet,
            &intent,
            &current_view,
            &mut lin,
            tc.clone(),
            tc,
        );

        prop_assert!(
            matches!(decision, WriteDecision::Allow { .. }),
            "editing a non-packet file must yield Allow (negative control)"
        );
    }
}

// ---------------------------------------------------------------------------
// 2. No-override property
//
// A stale packet × any WriteIntent ⇒ always `Block`.
// ---------------------------------------------------------------------------

#[test]
fn no_override_stale_packet_always_blocks_regardless_of_intent() {
    let file = "src/lib.rs";
    let old = b"pub fn foo() {}";
    let new = b"pub fn foo() { 99 }";

    let packet = make_packet(&[(file, old)]);
    let current_view = make_view(&[(file, new)]);

    let old_hash = h(old);
    let new_hash = h(new);
    let tc = tool_coord();
    let shadows = vec![ShadowFact::SupersededBy {
        old: old_hash,
        new: new_hash,
        in_view: empty_stamp(),
    }];

    let intents = [
        "admin override",
        "force write",
        "security patch",
        "ALLOW",
        "bypass",
        "",
        "please",
        "urgent fix",
        "trusted caller",
        "skip check",
    ];

    for reason in intents {
        let mut lin = Lineage::from_shadows(&shadows);
        lin.add_tool_chain(std::slice::from_ref(&tc));

        let intent = WriteIntent {
            reason: reason.into(),
            target_scope: StaleScope::File(p(file)),
        };
        let decision = check_freshness_before_write(
            &packet,
            &intent,
            &current_view,
            &mut lin,
            tc.clone(),
            tc.clone(),
        );

        assert!(
            matches!(decision, WriteDecision::Block(_)),
            "intent '{reason}' must not override the block on a stale packet"
        );
    }
}

// ---------------------------------------------------------------------------
// 3. Fail-closed property
//
// A packet with `view_header = None` ⇒ Block(UnknownFreshness), never Allow.
// ---------------------------------------------------------------------------

#[test]
fn fail_closed_no_view_header_always_blocks_unknown_freshness() {
    // Build a valid packet then strip the header.
    let mut packet = make_packet(&[("src/lib.rs", b"pub fn foo() {}")]);
    packet.view_header = None;

    let current_view = make_view(&[("src/lib.rs", b"pub fn foo() {}")]);
    let tc = tool_coord();
    let mut lin = Lineage::empty();
    lin.add_tool_chain(std::slice::from_ref(&tc));

    let intent = make_intent("write without header");
    let decision =
        check_freshness_before_write(&packet, &intent, &current_view, &mut lin, tc.clone(), tc);

    match decision {
        WriteDecision::Block(b) => {
            assert_eq!(
                b.code,
                BlockCode::UnknownFreshness,
                "missing view_header must yield UnknownFreshness"
            );
            assert!(!b.overridable, "must not be overridable");
        }
        WriteDecision::Allow { .. } => {
            panic!("view_header=None must never yield Allow")
        }
    }
}

// ---------------------------------------------------------------------------
// 4. Integration: edit → Block → remedy → Allow
//
// Builds a packet on a 2-file fixture; edits one packet-input file;
// asserts Block; then re-builds the packet's view_header under the current
// view (the remedy) and asserts Allow.
// ---------------------------------------------------------------------------

#[test]
fn integration_edit_block_remedy_allow() {
    let file_a = "src/a.rs";
    let file_b = "src/b.rs";
    let content_a_v1 = b"pub fn a_v1() {}";
    let content_b = b"pub fn b() {}";

    // ---- Step 1: build packet over [a.rs=v1, b.rs] ----
    let packet = make_packet(&[(file_a, content_a_v1), (file_b, content_b)]);

    // ---- Step 2: "edit" a.rs (simulate extract_into_overlay result) ----
    let content_a_v2 = b"pub fn a_v2() {}";
    let old_hash_a = h(content_a_v1);
    let new_hash_a = h(content_a_v2);

    // Current view: a.rs=v2, b.rs unchanged.
    let current_view = make_view(&[(file_a, content_a_v2), (file_b, content_b)]);

    let tc = tool_coord();
    let shadows = vec![ShadowFact::SupersededBy {
        old: old_hash_a,
        new: new_hash_a,
        in_view: empty_stamp(),
    }];

    // ---- Step 3: barrier check on stale packet ⇒ Block ----
    let intent = make_intent("write after edit");
    let mut lin_step3 = Lineage::from_shadows(&shadows);
    lin_step3.add_tool_chain(std::slice::from_ref(&tc));
    let decision = check_freshness_before_write(
        &packet,
        &intent,
        &current_view,
        &mut lin_step3,
        tc.clone(),
        tc.clone(),
    );

    match &decision {
        WriteDecision::Block(b) => {
            assert!(
                !b.stale.is_empty(),
                "must have stale entries after editing a packet-input file"
            );
            assert!(!b.overridable, "must not be overridable");
        }
        WriteDecision::Allow { .. } => {
            panic!("stale packet must Block, got Allow")
        }
    }

    // ---- Step 4: perform the remedy — rebuild the packet's view_header ----
    // Re-build the packet with a fresh view_header that matches the current view.
    let remedied_header = header_for(&current_view, &[p(file_a), p(file_b)]);
    let mut remedied_packet = packet.clone();
    remedied_packet.view_header = Some(remedied_header);

    // Re-run the barrier with a fresh lineage on the remedied packet.
    let mut lin_step4 = Lineage::from_shadows(&shadows);
    lin_step4.add_tool_chain(std::slice::from_ref(&tc));

    let remedied_decision = check_freshness_before_write(
        &remedied_packet,
        &make_intent("write after remedy"),
        &current_view,
        &mut lin_step4,
        tc.clone(),
        tc,
    );

    match remedied_decision {
        WriteDecision::Allow {
            attested_inputs, ..
        } => {
            // Must attest both packet inputs.
            let ids: Vec<_> = attested_inputs.iter().map(|(id, _)| id.clone()).collect();
            use codedb_freshness::vector::InputId;
            assert!(
                ids.contains(&InputId::File(p(file_a))),
                "attested_inputs must include a.rs"
            );
            assert!(
                ids.contains(&InputId::File(p(file_b))),
                "attested_inputs must include b.rs"
            );
        }
        WriteDecision::Block(b) => {
            panic!(
                "remedied packet must Allow, got Block({:?}): {:?}",
                b.code, b.stale
            )
        }
    }
}
