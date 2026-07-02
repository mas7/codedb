//! Derives per-item `VersionVector`s from a [`ContextPacket`].
//!
//! A [`ContextPacket`] carries a [`ResultViewHeader`] that lists, for each
//! touched path, the `(RepoPath, content_hash, LayerKind)` triple that was
//! live when the packet was assembled.  [`packet_input_vectors`] uses that
//! information to reconstruct a [`VersionVector`] for each packed item, so
//! the barrier can classify each item's freshness against the current view.
//!
//! # Completeness
//!
//! Each item's vector is keyed on the item's own file (a `File(path)` entry)
//! plus the `Extractor` and `Resolver` tool coords.  Cross-file edge inputs
//! from the `why` chain are acknowledged but not resolved here, since the
//! `why` chain carries fact hashes rather than file paths.  Missing inputs
//! yield `Unknown` (fail-closed).

use std::collections::HashMap;

use codedb_context::packet::ContextPacket;
use codedb_freshness::vector::{InputId, VersionCoord, VersionVector};
use codedb_resolve::EdgeKind;
use codedb_store::Hash;
use codedb_view::version::RepoPath;

use crate::barrier::BarrierError;

/// Derive a `(fact_hash, VersionVector)` pair for each packed item in `packet`.
///
/// Returns `Err(BarrierError::NoViewHeader)` when `packet.view_header` is `None`.
///
/// For each [`PackedItem`]:
/// - The item's own file is always added as `File(path) → Content(hash)`, using
///   the `content_hash` from the `ResultViewHeader.inputs` for that path.
/// - Items whose file is absent from the header's `inputs` list receive a
///   synthetic `Content(Hash::of(file_str.as_bytes()))` coord, which will
///   classify as `Unknown` (fail-closed behaviour).
/// - `Extractor` → `ext` and `Resolver` → `res` are always added.
pub fn packet_input_vectors(
    packet: &ContextPacket,
    ext: VersionCoord,
    res: VersionCoord,
) -> Result<Vec<(Hash, VersionVector)>, BarrierError> {
    let header = packet
        .view_header
        .as_ref()
        .ok_or(BarrierError::NoViewHeader)?;

    // Build an index from file path string → content_hash from the header inputs.
    let path_to_hash: HashMap<String, Hash> = header
        .inputs
        .iter()
        .map(|(path, hash, _layer)| (path.as_str().to_owned(), *hash))
        .collect();

    let mut result = Vec::with_capacity(packet.items.len());

    for item in &packet.items {
        let item_path = RepoPath::new(&item.file);
        let own_coord = content_coord_for_path(&item.file, &path_to_hash);

        let vv = VersionVector::empty()
            .with(InputId::Extractor, ext.clone())
            .with(InputId::Resolver, res.clone())
            .with(InputId::File(item_path), own_coord);

        result.push((item.symbol, vv));
    }

    Ok(result)
}

/// Look up the content hash for `file_str` in the header index.
///
/// Returns `Content(hash)` when found; otherwise returns a synthetic coord
/// derived from the path bytes, which will classify as `Unknown` (fail-closed).
///
/// # Safety argument for the synthetic-coord fallback
///
/// An item whose file is absent from the header can never classify `Current`:
/// its synthetic `Content(Hash::of(path))` coord is in neither the view vector
/// nor the lineage, so the freshness classifier yields `Unknown`, which the
/// barrier maps to `Block(UnknownFreshness)`.  This is why a partially-
/// vectorizable packet (e.g. a packet built over files that were later removed
/// from the repository) still fails closed and never leaks `Allow`.
fn content_coord_for_path(file_str: &str, path_to_hash: &HashMap<String, Hash>) -> VersionCoord {
    match path_to_hash.get(file_str) {
        Some(&h) => VersionCoord::Content(h),
        None => VersionCoord::Content(Hash::of(file_str.as_bytes())),
    }
}

/// Returns `true` for edge kinds that span multiple files.
///
/// Currently unused in vector construction because the `why` chain carries
/// fact hashes rather than file paths, making cross-file resolution
/// impossible without an additional lookup.  Reserved for future use.
#[allow(dead_code)]
fn is_cross_file_edge(kind: &EdgeKind) -> bool {
    matches!(
        kind,
        EdgeKind::Calls | EdgeKind::References | EdgeKind::ImplementsTrait
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_context::packet::{
        ContextPacket, EdgeStep, PackedItem, SeedSource, SeedTrace, SliceMode,
    };
    use codedb_resolve::{Confidence, EdgeKind};
    use codedb_store::Hash;
    use codedb_view::{
        effective::resolve,
        header::header_for,
        layer::{DurableSnapshot, EditorOverlay, WorktreeOverlay},
        version::RepoPath,
    };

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

    fn make_packet(file: &str, content: &[u8]) -> ContextPacket {
        let sym = h(file.as_bytes());
        let view = make_view(&[(file, content)]);
        let header = header_for(&view, &[p(file)]);

        ContextPacket {
            task: "test".into(),
            snapshot: "snap".into(),
            git_commit: "abc".into(),
            budget: 4096,
            used_tokens: 10,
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
                est_tokens: 5,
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

    #[test]
    fn no_view_header_returns_error() {
        let mut packet = make_packet("src/lib.rs", b"content");
        packet.view_header = None;

        let err = packet_input_vectors(&packet, tool_coord("1.0.0"), tool_coord("1.0.0"))
            .expect_err("must return Err when view_header is None");
        assert_eq!(err, BarrierError::NoViewHeader);
    }

    #[test]
    fn packet_with_header_produces_vectors_with_file_entry() {
        let file = "src/lib.rs";
        let content = b"pub fn foo() {}";
        let packet = make_packet(file, content);
        let ext = tool_coord("1.0.0");
        let res = tool_coord("1.0.0");

        let pairs = packet_input_vectors(&packet, ext.clone(), res.clone()).expect("must succeed");
        assert_eq!(pairs.len(), 1);

        let (sym, vv) = &pairs[0];
        assert_eq!(*sym, Hash::of(file.as_bytes()));

        let file_id = InputId::File(p(file));
        assert!(
            vv.entries.contains_key(&file_id),
            "vector must contain the item's own file as File(path)"
        );
        assert!(
            vv.entries.contains_key(&InputId::Extractor),
            "vector must contain Extractor"
        );
        assert!(
            vv.entries.contains_key(&InputId::Resolver),
            "vector must contain Resolver"
        );

        // The file coord must match the header's content hash.
        let expected_coord = VersionCoord::Content(h(content));
        assert_eq!(vv.entries.get(&file_id), Some(&expected_coord));
    }
}
