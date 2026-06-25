//! Core packet types: the data model that flows through seed → expand → rank → pack.

use codedb_resolve::{Confidence, EdgeKind};
use codedb_store::Hash;
use serde::Serialize;

/// An incoming request from the editor / caller describing the task and constraints.
///
/// `TaskRequest` is an input type; it is intentionally not `Serialize` — callers own it and
/// only the resulting [`ContextPacket`] is sent over the wire.
pub struct TaskRequest {
    /// Free-text description of the task the LLM will perform.
    pub text: String,
    /// Optional cursor position as `(file_path, byte_offset)`.
    pub cursor: Option<(String, u32)>,
    /// Explicit symbol paths that must be included as seeds.
    pub explicit_symbols: Vec<String>,
    /// Maximum token budget for the packed context.
    pub token_budget: u32,
    /// Minimum confidence an edge must have to be traversed.
    pub confidence_floor: Confidence,
}

/// How much of a symbol's source body to include in a [`PackedItem`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum SliceMode {
    /// Include the entire function / impl body.
    FullBody,
    /// Include only the signature (no body).
    Signature,
    /// Include a contiguous byte-range slice of the body.
    Slice,
}

/// How a seed was discovered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum SeedSource {
    /// Named by the caller in [`TaskRequest::explicit_symbols`].
    Explicit,
    /// Inferred from the editor cursor position.
    Cursor,
    /// Discovered by a lexical / text-search heuristic.
    Lexical,
}

/// Traces one symbol back to its seed origin, with a strength score.
#[derive(Clone, Debug, Serialize)]
pub struct SeedTrace {
    /// Content-addressed identity of the symbol.
    pub symbol: Hash,
    /// Fully-qualified name path (e.g. `"crate::module::Foo"`).
    pub name_path: String,
    /// How this seed was discovered.
    pub source: SeedSource,
    /// Seed strength in `[0.0, 1.0]`; higher means more influential during expansion.
    pub strength: f32,
}

/// One hop in the edge-graph path from a seed to a packed item.
#[derive(Clone, Debug, Serialize)]
pub struct EdgeStep {
    /// The symbol at the start of this edge.
    pub from: Hash,
    /// The relationship kind.
    pub kind: EdgeKind,
    /// The confidence of this edge.
    pub confidence: Confidence,
}

/// A single symbol selected for inclusion in the context packet.
#[derive(Clone, Debug, Serialize)]
pub struct PackedItem {
    /// Content-addressed identity of the symbol.
    pub symbol: Hash,
    /// Fully-qualified name path.
    pub name_path: String,
    /// File path relative to the workspace root.
    pub file: String,
    /// Byte range `(start, end)` of the full definition span within `file`.
    ///
    /// Always refers to the full def span regardless of `mode`, so callers can
    /// locate the symbol.  For `FullBody` items this is also the authoritative
    /// content range.  For `Signature` items use `text` instead.
    pub byte_range: (u32, u32),
    /// How much source to include.
    pub mode: SliceMode,
    /// Final ranking score (higher = more relevant).
    pub score: f32,
    /// Graph path from the nearest seed that justified including this item.
    pub why: Vec<EdgeStep>,
    /// Estimated token cost for the included slice.
    ///
    /// Equals `est_tokens(text.len())` for `Signature` items and
    /// `est_tokens(byte_range.1 - byte_range.0)` for `FullBody` items.
    pub est_tokens: u32,
    /// The exact content spent for `Signature` items.
    ///
    /// `None` for `FullBody` items, where `byte_range` over the snapshot file
    /// is authoritative.  For `Signature` items this contains the signature
    /// string whose byte length drives `est_tokens`.
    pub text: Option<String>,
}

/// A diagnostic flag attached to the packet.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize)]
pub enum FlagKind {
    /// A macro-generated region could not be expanded structurally.
    MacroOpaque,
    /// An edge with confidence below the floor was traversed anyway (budget pressure).
    LowConfidenceEdge,
    /// A symbol name resolved to more than one candidate; the strongest was chosen.
    AmbiguousResolution,
    /// The token budget was exhausted; some items were dropped.
    BudgetTruncated,
}

/// One diagnostic flag attached to a [`ContextPacket`].
#[derive(Clone, Debug, Serialize)]
pub struct ContextFlag {
    /// The kind of flag.
    pub kind: FlagKind,
    /// Human-readable detail message.
    pub detail: String,
    /// Optional symbol this flag is about.
    pub related: Option<Hash>,
}

/// The fully assembled context packet returned to the caller.
#[derive(Clone, Debug, Serialize)]
pub struct ContextPacket {
    /// The original task text from [`TaskRequest::text`].
    pub task: String,
    /// Hex-encoded hash of the snapshot this context was computed against.
    pub snapshot: String,
    /// Git commit SHA at the time of construction (may be empty if not available).
    pub git_commit: String,
    /// Token budget supplied by the caller.
    pub budget: u32,
    /// Total estimated tokens actually used by all included items.
    pub used_tokens: u32,
    /// `true` when the budget was exhausted and items were dropped.
    pub truncated: bool,
    /// Number of candidate items that were ranked but not packed due to budget.
    pub dropped_count: u32,
    /// Seed traces, in descending strength order.
    pub seeds: Vec<SeedTrace>,
    /// Items packed into this context, in descending score order.
    pub items: Vec<PackedItem>,
    /// Diagnostic flags raised during construction.
    pub flags: Vec<ContextFlag>,
    /// RESERVED for v4 flowerRAG advisory seeds; always empty in v1.
    pub advisory_seeds: Vec<serde_json::Value>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_store::Hash;

    /// Construct a minimal [`ContextPacket`] and verify its JSON shape.
    #[test]
    fn context_packet_serializes_required_fields() {
        let sym = Hash::of(b"my_function");
        let packet = ContextPacket {
            task: "refactor the parser".into(),
            snapshot: "abcd1234".into(),
            git_commit: "deadbeef".into(),
            budget: 4096,
            used_tokens: 512,
            truncated: false,
            dropped_count: 0,
            seeds: vec![SeedTrace {
                symbol: sym,
                name_path: "crate::parser::parse".into(),
                source: SeedSource::Explicit,
                strength: 1.0,
            }],
            items: vec![PackedItem {
                symbol: sym,
                name_path: "crate::parser::parse".into(),
                file: "src/parser.rs".into(),
                byte_range: (0, 256),
                mode: SliceMode::FullBody,
                score: 0.9,
                why: vec![EdgeStep {
                    from: sym,
                    kind: EdgeKind::Defines,
                    confidence: Confidence::Exact,
                }],
                est_tokens: 512,
                text: None,
            }],
            flags: vec![],
            advisory_seeds: vec![],
        };

        let json = serde_json::to_string(&packet).expect("ContextPacket must be serializable");

        // Required top-level keys must be present.
        assert!(json.contains(r#""seeds""#), "missing 'seeds' key");
        assert!(json.contains(r#""items""#), "missing 'items' key");
        assert!(json.contains(r#""flags""#), "missing 'flags' key");
        assert!(
            json.contains(r#""advisory_seeds""#),
            "missing 'advisory_seeds' key"
        );

        // advisory_seeds must be the empty JSON array in v1.
        assert!(
            json.contains(r#""advisory_seeds":[]"#),
            "advisory_seeds must be empty in v1"
        );

        // Spot-check a few values to make sure the structure round-trips correctly.
        assert!(json.contains("refactor the parser"));
        assert!(json.contains("Explicit"));
        assert!(json.contains("FullBody"));
    }
}
