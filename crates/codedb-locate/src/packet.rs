//! Core (layer-free) data types for the LOCATE pipeline.
//!
//! These are the packet and seed types that flow through seed → rank → pack.
//! They reference only `codedb_store::Hash` and `codedb_resolve::{EdgeKind,
//! Confidence}` — no graph-expansion / freshness / memory layer types — so this
//! module is the shared, layer-free vocabulary the LOCATE core is built from.

use codedb_resolve::{Confidence, EdgeKind};
use codedb_store::Hash;
use serde::{Deserialize, Serialize};

/// How much of a symbol's source body to include in a [`PackedItem`].
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SliceMode {
    /// Include the entire function / impl body.
    FullBody,
    /// Include only the signature (no body).
    Signature,
    /// Include a contiguous byte-range slice of the body.
    Slice,
}

/// How a seed was discovered.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum SeedSource {
    /// Named by the caller in [`LocateRequest::explicit_symbols`].
    Explicit,
    /// Inferred from the editor cursor position.
    Cursor,
    /// Discovered by a lexical / text-search heuristic.
    Lexical,
    /// Discovered by matching a task *content token* against a *sub-word* of a
    /// (multi-word) symbol name — a widening beyond the whole-name Lexical match,
    /// to close symbol-name starvation (e.g. "backtrace" → `backtrace_capture`).
    Content,
}

/// Traces one symbol back to its seed origin, with a strength score.
#[derive(Clone, Debug, Serialize, Deserialize)]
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
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EdgeStep {
    /// The symbol at the start of this edge.
    pub from: Hash,
    /// The relationship kind.
    pub kind: EdgeKind,
    /// The confidence of this edge.
    pub confidence: Confidence,
}

/// A candidate symbol reached during graph expansion (the expand↔rank interface).
#[derive(Clone, Debug)]
pub struct Candidate {
    /// Content-addressed identity of the candidate symbol.
    pub symbol: Hash,
    /// Hops from the nearest seed (0 = a seed itself).
    pub depth: u32,
    /// The edge path from the nearest seed.
    pub why: Vec<EdgeStep>,
    /// Accumulated path weight (drives the base score).
    pub path_weight: f32,
}

/// A single symbol selected for inclusion in the context packet.
#[derive(Clone, Debug, Serialize, Deserialize)]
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
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum FlagKind {
    /// A macro-generated region could not be expanded structurally.
    MacroOpaque,
    /// An edge with confidence below the floor was traversed anyway (budget pressure).
    LowConfidenceEdge,
    /// A symbol name resolved to more than one candidate; the strongest was chosen.
    AmbiguousResolution,
    /// The token budget was exhausted; some items were dropped.
    BudgetTruncated,
    /// The blast-radius frontier hit its global item cap; some symbols suppressed.
    FrontierTruncated,
}

/// One diagnostic flag attached to a [`LocatePacket`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContextFlag {
    /// The kind of flag.
    pub kind: FlagKind,
    /// Human-readable detail message.
    pub detail: String,
    /// Optional symbol this flag is about.
    pub related: Option<Hash>,
}

/// The layer-free input to the LOCATE core: what to find and the token budget.
#[derive(Clone, Debug)]
pub struct LocateRequest {
    /// Free-text task/query description.
    pub text: String,
    /// Optional editor cursor `(repo-relative path, byte offset)` to seed from.
    pub cursor: Option<(String, u32)>,
    /// Symbols named explicitly by the caller (by name or name-path).
    pub explicit_symbols: Vec<String>,
    /// Token budget for the packed result.
    pub token_budget: u32,
    /// Minimum edge confidence considered during ranking/packing.
    pub confidence_floor: Confidence,
}

/// The LOCATE core result: seeds + packed items within the token budget. This is
/// the validated, layer-free packet; graph-expansion / freshness / memory layers
/// enrich a fuller packet on top of it in other crates.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LocatePacket {
    /// Task id / description echoed back.
    pub task: String,
    /// Snapshot id the packet was built from.
    pub snapshot: String,
    /// Git commit of the snapshot.
    pub git_commit: String,
    /// Token budget requested.
    pub budget: u32,
    /// Tokens actually used by `items`.
    pub used_tokens: u32,
    /// Whether packing hit the budget and dropped items.
    pub truncated: bool,
    /// Number of ranked items dropped for budget.
    pub dropped_count: u32,
    /// The seed traces the packet was grown from.
    pub seeds: Vec<SeedTrace>,
    /// The packed items.
    pub items: Vec<PackedItem>,
    /// Diagnostic flags.
    pub flags: Vec<ContextFlag>,
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A `LocatePacket` with a signature item and a flag round-trips through JSON.
    ///
    /// The copied item/seed/flag types are verbatim from `codedb-context` and do
    /// NOT derive `PartialEq`, so we assert on individual fields after the round
    /// trip rather than comparing whole values.
    #[test]
    fn locate_packet_serde_roundtrip() {
        let sym = Hash::of(b"x");
        let packet = LocatePacket {
            task: "find the parser".into(),
            snapshot: "snap01".into(),
            git_commit: "deadbeef".into(),
            budget: 4096,
            used_tokens: 128,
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
                byte_range: (0, 64),
                mode: SliceMode::Signature,
                score: 0.9,
                why: vec![EdgeStep {
                    from: sym,
                    kind: EdgeKind::Defines,
                    confidence: Confidence::Exact,
                }],
                est_tokens: 16,
                text: Some("fn parse(&self) -> Ast".into()),
            }],
            flags: vec![ContextFlag {
                kind: FlagKind::BudgetTruncated,
                detail: "budget hit".into(),
                related: Some(sym),
            }],
        };

        let json = serde_json::to_string(&packet).expect("LocatePacket must serialize");
        let back: LocatePacket =
            serde_json::from_str(&json).expect("LocatePacket must deserialize");

        assert_eq!(back.task, "find the parser");
        assert_eq!(back.snapshot, "snap01");
        assert_eq!(back.git_commit, "deadbeef");
        assert_eq!(back.budget, 4096);
        assert_eq!(back.used_tokens, 128);
        assert!(!back.truncated);
        assert_eq!(back.dropped_count, 0);

        assert_eq!(back.seeds.len(), 1);
        assert_eq!(back.seeds[0].symbol, sym);
        assert_eq!(back.seeds[0].name_path, "crate::parser::parse");
        assert_eq!(back.seeds[0].source, SeedSource::Explicit);

        assert_eq!(back.items.len(), 1);
        assert_eq!(back.items[0].symbol, sym);
        assert_eq!(back.items[0].name_path, "crate::parser::parse");
        assert_eq!(back.items[0].file, "src/parser.rs");
        assert_eq!(back.items[0].byte_range, (0, 64));
        assert_eq!(back.items[0].mode, SliceMode::Signature);
        assert_eq!(back.items[0].est_tokens, 16);
        assert_eq!(
            back.items[0].text.as_deref(),
            Some("fn parse(&self) -> Ast")
        );
        assert_eq!(back.items[0].why.len(), 1);
        assert_eq!(back.items[0].why[0].from, sym);
        assert_eq!(back.items[0].why[0].kind, EdgeKind::Defines);
        assert_eq!(back.items[0].why[0].confidence, Confidence::Exact);

        assert_eq!(back.flags.len(), 1);
        assert_eq!(back.flags[0].kind, FlagKind::BudgetTruncated);
        assert_eq!(back.flags[0].detail, "budget hit");
        assert_eq!(back.flags[0].related, Some(sym));
    }
}
