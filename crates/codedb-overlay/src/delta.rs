//! Delta types: `BufferInput`, `OverlayFact`, and `OverlayDelta`.
//!
//! These are the core output types of a single-file incremental re-extraction.
//! An [`OverlayDelta`] carries the new facts emitted for one changed file, the
//! [`ShadowFact`]s that invalidate the corresponding stale facts in the
//! existing snapshot, and the [`FileVersion`] that triggered the delta.
//!
//! [`ShadowFact`]: crate::shadow::ShadowFact

use codedb_extract::facts::{FileFact, ImportFact, RangeFact, RefOccurrenceFact, SymbolFact};
use codedb_resolve::Edge;
use codedb_store::Hash;
use codedb_view::version::FileVersion;
use serde::{Deserialize, Serialize};

use crate::shadow::ShadowFact;

// ---------------------------------------------------------------------------
// BufferInput
// ---------------------------------------------------------------------------

/// The input content for a single-file overlay re-extraction.
///
/// A [`Bytes`] variant carries the live file bytes; a [`Tombstone`] variant
/// signals that the file was deleted and all its facts should be shadowed.
///
/// [`Bytes`]: BufferInput::Bytes
/// [`Tombstone`]: BufferInput::Tombstone
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum BufferInput {
    /// Live file bytes to extract.
    Bytes(Vec<u8>),
    /// The file was deleted; shadow all facts derived from it.
    Tombstone,
}

// ---------------------------------------------------------------------------
// OverlayFact
// ---------------------------------------------------------------------------

/// A single fact produced by an incremental re-extraction.
///
/// Wraps every v1 fact kind plus [`Edge`] in a uniform sum type so that the
/// delta collector can hold them in a single `Vec` without erasing type
/// information.
///
/// All variants derive [`Clone`], [`Serialize`], and [`Deserialize`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum OverlayFact {
    /// A file existence + metadata fact.
    File(FileFact),
    /// A named symbol definition fact.
    Symbol(SymbolFact),
    /// A byte-offset span fact.
    Range(RangeFact),
    /// An import statement fact.
    Import(ImportFact),
    /// An unresolved reference occurrence fact.
    Ref(RefOccurrenceFact),
    /// A typed, directed relationship edge.
    Edge(Edge),
}

impl OverlayFact {
    /// Return the content-derived logical id of this fact.
    ///
    /// Each variant delegates to its inner type's `id` field (for v1 facts)
    /// or `id` field (for [`Edge`]).
    #[must_use]
    pub fn id(&self) -> Hash {
        match self {
            OverlayFact::File(f) => f.id,
            OverlayFact::Symbol(s) => s.id,
            OverlayFact::Range(r) => r.id,
            OverlayFact::Import(i) => i.id,
            OverlayFact::Ref(r) => r.id,
            OverlayFact::Edge(e) => e.id,
        }
    }
}

// ---------------------------------------------------------------------------
// OverlayDelta
// ---------------------------------------------------------------------------

/// The output of a single-file incremental re-extraction.
///
/// Carries the set of new facts emitted for the changed file together with
/// the shadow records that cancel the corresponding stale facts in the
/// existing snapshot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayDelta {
    /// All new facts produced for the changed file.
    pub new_facts: Vec<OverlayFact>,
    /// Stale facts from the previous snapshot that must be hidden.
    pub shadows: Vec<ShadowFact>,
    /// The `FileVersion` whose content triggered this delta.
    pub file_version: FileVersion,
    /// When `true`, the extractor fell back to a full rebuild (e.g. because
    /// a macro expansion or codegen path made incremental unsafe).
    ///
    /// This flag is always `false` for the initial implementation; it exists
    /// as a fail-closed escape hatch for future phases.
    pub non_incremental: bool,
}

// ---------------------------------------------------------------------------
// Unit tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_extract::facts::{FileFact, ParseStatus, SymbolFact, SymbolKind, Visibility};
    use codedb_resolve::{Confidence, EdgeKind, Endpoint};
    use codedb_store::Hash;
    use codedb_view::version::{FileState, FileVersion, LayerKind, RepoPath};

    use crate::shadow::ShadowFact;
    use codedb_view::stamp::ViewStamp;
    use std::collections::BTreeMap;

    // -----------------------------------------------------------------------
    // Helper constructors
    // -----------------------------------------------------------------------

    fn dummy_file_fact() -> FileFact {
        FileFact::new(
            "src/lib.rs",
            Hash::of(b"content"),
            10,
            2,
            ParseStatus::Clean,
        )
    }

    fn dummy_symbol_fact() -> SymbolFact {
        let file = Hash::of(b"f");
        let dr = Hash::of(b"dr");
        let nr = Hash::of(b"nr");
        SymbolFact::new(
            file,
            SymbolKind::Fn,
            "foo",
            "crate::foo",
            dr,
            nr,
            "fn foo()",
            Visibility::Private,
            None,
            vec![],
            None,
            0,
            10,
        )
    }

    fn dummy_edge() -> Edge {
        Edge::new(
            EdgeKind::Calls,
            Endpoint::Symbol(Hash::of(b"src")),
            Endpoint::Symbol(Hash::of(b"dst")),
            Confidence::Syntactic,
            None,
            None,
            Hash::of(b"snap"),
        )
    }

    fn dummy_file_version() -> FileVersion {
        FileVersion {
            path: RepoPath::new("src/lib.rs"),
            content_hash: Hash::of(b"content"),
            layer: LayerKind::Durable,
            layer_seq: 0,
            state: FileState::Present,
        }
    }

    fn dummy_viewstamp() -> ViewStamp {
        let map = BTreeMap::new();
        ViewStamp::of(&map)
    }

    // -----------------------------------------------------------------------
    // OverlayFact::id delegates to the inner fact's id field
    // -----------------------------------------------------------------------

    #[test]
    fn overlay_fact_id_matches_inner_file_fact() {
        let ff = dummy_file_fact();
        let expected = ff.id;
        assert_eq!(OverlayFact::File(ff).id(), expected);
    }

    #[test]
    fn overlay_fact_id_matches_inner_symbol_fact() {
        let sf = dummy_symbol_fact();
        let expected = sf.id;
        assert_eq!(OverlayFact::Symbol(sf).id(), expected);
    }

    #[test]
    fn overlay_fact_id_matches_inner_edge() {
        let e = dummy_edge();
        let expected = e.id;
        assert_eq!(OverlayFact::Edge(e).id(), expected);
    }

    // -----------------------------------------------------------------------
    // OverlayDelta round-trips through serde_json
    // -----------------------------------------------------------------------

    #[test]
    fn overlay_delta_roundtrips_serde_json() {
        let old = Hash::of(b"old");
        let new = Hash::of(b"new");

        let delta = OverlayDelta {
            new_facts: vec![
                OverlayFact::File(dummy_file_fact()),
                OverlayFact::Symbol(dummy_symbol_fact()),
                OverlayFact::Edge(dummy_edge()),
            ],
            shadows: vec![ShadowFact::SupersededBy {
                old,
                new,
                in_view: dummy_viewstamp(),
            }],
            file_version: dummy_file_version(),
            non_incremental: false,
        };

        let json = serde_json::to_string(&delta).expect("serialize");
        let back: OverlayDelta = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(
            delta, back,
            "OverlayDelta must round-trip through serde_json"
        );
    }

    // -----------------------------------------------------------------------
    // BufferInput variants
    // -----------------------------------------------------------------------

    #[test]
    fn buffer_input_bytes_roundtrips_serde_json() {
        let b = BufferInput::Bytes(b"hello world".to_vec());
        let json = serde_json::to_string(&b).expect("serialize");
        let back: BufferInput = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(b, back);
    }

    #[test]
    fn buffer_input_tombstone_roundtrips_serde_json() {
        let t = BufferInput::Tombstone;
        let json = serde_json::to_string(&t).expect("serialize");
        let back: BufferInput = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(t, back);
    }
}
