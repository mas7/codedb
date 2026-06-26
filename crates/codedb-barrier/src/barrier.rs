//! Write-gate types: `WriteIntent`, `WriteDecision`, `WriteBlock`, `BlockCode`,
//! `RemedyAction`, and `BarrierError`.

use codedb_freshness::vector::{InputId, VersionCoord};
use codedb_store::Hash;
use codedb_view::{stamp::ViewStamp, version::RepoPath};
use serde::{Deserialize, Serialize};
use std::fmt;

use crate::stale::{StaleEntry, StaleScope};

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

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_store::Hash;
    use codedb_view::version::RepoPath;
    use std::collections::BTreeMap;

    fn dummy_stamp() -> ViewStamp {
        ViewStamp::of(&BTreeMap::new())
    }

    /// Every type must serialize and deserialize cleanly.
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
            view: dummy_stamp(),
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
            dummy_stamp(),
            dummy_stamp(),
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
            RemedyAction::RebuildPacketUnderView(dummy_stamp()),
            RemedyAction::ResolveConflict(Hash::of(b"conflict")),
            RemedyAction::DeclareView(dummy_stamp()),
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
}
