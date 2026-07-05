//! Core packet types: the data model that flows through seed → expand → rank → pack.

use codedb_resolve::{Confidence, EdgeKind};
use codedb_store::Hash;
use codedb_view::header::ResultViewHeader;
use serde::{Deserialize, Serialize};

/// An incoming request from the editor / caller describing the task and constraints.
///
/// `TaskRequest` is an input type; it is intentionally not `Serialize` — callers own it and
/// only the resulting [`ContextPacket`] is sent over the wire.
#[derive(Clone)]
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
    /// Memory token sub-budget.
    ///
    /// `None` ⇒ pure v1 mode (no memory role, full `token_budget` for code).
    /// `Some(m)` ⇒ reserve `m` tokens for [`MemoryFragment`]s; code gets
    /// `token_budget.saturating_sub(m)`.
    pub memory_budget: Option<u32>,
    /// Advisory candidates injected by the memory layer (built by `codedb-memory`).
    pub advisory_candidates: Vec<crate::advisory::AdvisoryCandidate>,
    /// Memory fragments to pack into the reserved sub-budget.
    pub memory_fragments: Vec<crate::advisory::MemoryFragment>,
    /// When `true`, unused memory budget is reclaimed for code free-fill.
    pub reclaim_mem: bool,
    /// When `true`, `context_for_task` computes and attaches the blast-radius
    /// `frontier` section. `false` (the v1 default) leaves it empty and absent
    /// from JSON, preserving byte-identity.
    pub want_frontier: bool,
    /// Beliefs to carry on the resulting packet (built + freshness-stamped by
    /// `codedb-memory`).  Metadata-only in P0: they do not consume `token_budget`.
    pub beliefs: Vec<crate::beliefs::Belief>,
    /// Optional proposed change; when `Some`, the pipeline computes and serves the
    /// preserved/renegotiated contract frontier for its edit sites.
    pub proposed_change: Option<crate::contracts::ProposedChange>,
}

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
    /// Named by the caller in [`TaskRequest::explicit_symbols`].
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

/// One diagnostic flag attached to a [`ContextPacket`].
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ContextFlag {
    /// The kind of flag.
    pub kind: FlagKind,
    /// Human-readable detail message.
    pub detail: String,
    /// Optional symbol this flag is about.
    pub related: Option<Hash>,
}

/// The fully assembled context packet returned to the caller.
#[derive(Clone, Debug, Serialize, Deserialize)]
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
    /// Optional view-header: snapshot provenance + per-file layer info.
    ///
    /// `None` (the default) produces no `view_header` key in JSON output,
    /// preserving backward compatibility with existing consumers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_header: Option<ResultViewHeader>,
    /// Memory fragments packed into the reserved sub-budget.
    ///
    /// Empty when `memory_budget` was `None`; absent from JSON when empty.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub memory: Vec<crate::advisory::MemoryFragment>,
    /// Total estimated tokens used by memory fragments.
    ///
    /// Zero (and absent from JSON) when no memory was packed.
    #[serde(default, skip_serializing_if = "crate::packet::is_zero")]
    pub mem_used_tokens: u32,
    /// Beliefs carried with this packet, each with a re-derived tier + freshness.
    ///
    /// Empty (and absent from JSON) when no beliefs were served.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub beliefs: Vec<crate::beliefs::Belief>,
    /// Blast-radius frontier: transitive inbound callers (Upstream) and outbound
    /// dependencies (Downstream) of the edit-site seeds, with exact edges.
    ///
    /// Empty (and absent from JSON) unless [`TaskRequest::want_frontier`] was set.
    /// Frontier items are structural metadata and do NOT count toward
    /// `used_tokens` (like `seeds`/`flags`), so the `used <= budget` invariant is
    /// unaffected.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub frontier: Vec<crate::frontier::FrontierItem>,
    /// Preserved/renegotiated contract frontier for a proposed change.
    ///
    /// Empty (and absent from JSON) when `TaskRequest::proposed_change` was `None`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub contracts: Vec<crate::contracts::EdgeContract>,
}

impl ContextPacket {
    /// Attach an optional [`ResultViewHeader`] to this packet.
    ///
    /// `None` is a no-op (the field stays `None`).  Existing callers that
    /// never call this method produce byte-identical JSON to the pre-header
    /// output because `view_header` is absent from the JSON.
    #[must_use]
    pub fn with_view_header(mut self, header: Option<ResultViewHeader>) -> Self {
        self.view_header = header;
        self
    }
}

/// Returns `true` if `v == 0`; used as `skip_serializing_if` predicate.
#[doc(hidden)]
pub fn is_zero(v: &u32) -> bool {
    *v == 0
}

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_store::Hash;

    fn minimal_packet() -> ContextPacket {
        let sym = Hash::of(b"my_function");
        ContextPacket {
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
            view_header: None,
            memory: vec![],
            mem_used_tokens: 0,
            beliefs: vec![],
            frontier: vec![],
            contracts: vec![],
        }
    }

    /// Construct a minimal [`ContextPacket`] and verify its JSON shape.
    #[test]
    fn context_packet_serializes_required_fields() {
        let packet = minimal_packet();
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

    // -----------------------------------------------------------------------
    // Task 0: no-memory byte identity + serde round-trips
    // -----------------------------------------------------------------------

    #[test]
    fn memory_none_packet_is_byte_identical_to_v1_baseline() {
        // A packet built with memory=None should produce identical JSON to one
        // built without the memory fields (the skip_serializing_if ensures keys absent).
        let p_with_none = ContextPacket {
            task: "t".into(),
            snapshot: "snap".into(),
            git_commit: "abc".into(),
            budget: 100,
            used_tokens: 0,
            truncated: false,
            dropped_count: 0,
            seeds: vec![],
            items: vec![],
            flags: vec![],
            advisory_seeds: vec![],
            view_header: None,
            memory: vec![],
            mem_used_tokens: 0,
            beliefs: vec![],
            frontier: vec![],
            contracts: vec![],
        };

        let json = serde_json::to_string_pretty(&p_with_none).expect("serialize");

        // The `memory` and `mem_used_tokens` keys must be ABSENT.
        assert!(
            !json.contains("\"memory\""),
            "memory=[] must produce no 'memory' key in JSON; got: {json}"
        );
        assert!(
            !json.contains("\"mem_used_tokens\""),
            "mem_used_tokens=0 must produce no 'mem_used_tokens' key in JSON; got: {json}"
        );
    }

    #[test]
    fn memory_fragment_round_trips_serde() {
        use crate::advisory::{FragKind, FreshnessTag, MemoryFragment};
        use codedb_resolve::Confidence;
        let frag = MemoryFragment {
            text: "CONSTRAINT (still applies): buffer must not exceed 64 KiB".into(),
            source_change: "deadbeef".into(),
            freshness: FreshnessTag::Applies,
            kind: FragKind::Invariant,
            confidence: Confidence::Exact,
            est_tokens: 12,
            tier: None,
        };
        let json = serde_json::to_string(&frag).expect("serialize");
        let back: MemoryFragment = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.text, frag.text);
        assert_eq!(back.freshness, frag.freshness);
        assert_eq!(back.kind, frag.kind);
        assert_eq!(back.est_tokens, frag.est_tokens);
    }

    #[test]
    fn advisory_candidate_round_trips_serde() {
        use crate::advisory::{AdvisoryCandidate, AdvisorySource};
        use codedb_store::Hash;
        let cand = AdvisoryCandidate {
            symbol: Hash::of(b"sym"),
            name_path: "crate::db::sql_keys".into(),
            strength: 0.7,
            source: AdvisorySource::CoChange,
        };
        let json = serde_json::to_string(&cand).expect("serialize");
        let back: AdvisoryCandidate = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back.symbol, cand.symbol);
        assert_eq!(back.name_path, cand.name_path);
        assert_eq!(back.source, cand.source);
    }

    // -----------------------------------------------------------------------
    // Task 5 differential tests
    // -----------------------------------------------------------------------

    fn make_durable_view(files: Vec<(&str, &[u8])>) -> codedb_view::effective::EffectiveView {
        use codedb_view::{
            effective::resolve,
            layer::{DurableSnapshot, EditorOverlay, WorktreeOverlay},
            version::RepoPath,
        };
        let base = codedb_store::Hash::of(b"base");
        let durable = DurableSnapshot::from_files(
            base,
            files
                .into_iter()
                .map(|(p, b)| (RepoPath::new(p), codedb_store::Hash::of(b)))
                .collect::<Vec<_>>(),
        );
        resolve(
            &durable,
            &WorktreeOverlay::default(),
            &EditorOverlay::default(),
        )
    }

    #[test]
    fn context_packet_with_no_view_header_has_no_view_header_key_in_json() {
        // Backward-compat: view_header=None → key absent.
        let packet = minimal_packet();
        let json = serde_json::to_string(&packet).expect("serialize");
        assert!(
            !json.contains("view_header"),
            "view_header=None must produce no 'view_header' key in JSON; got: {json}"
        );
    }

    #[test]
    fn context_packet_with_some_view_header_gains_view_header_key_in_json() {
        use codedb_view::{header::header_for, version::RepoPath};
        let view = make_durable_view(vec![("a.rs", b"alpha")]);
        let header = header_for(&view, &[RepoPath::new("a.rs")]);
        let packet = minimal_packet().with_view_header(Some(header));
        let json = serde_json::to_string(&packet).expect("serialize");
        assert!(
            json.contains("view_header"),
            "view_header=Some(..) must produce 'view_header' key in JSON; got: {json}"
        );
    }

    #[test]
    fn with_view_header_none_does_not_change_json_vs_baseline() {
        let baseline = minimal_packet();
        let built = minimal_packet().with_view_header(None);
        let json_baseline = serde_json::to_string(&baseline).expect("serialize");
        let json_built = serde_json::to_string(&built).expect("serialize");
        assert_eq!(
            json_baseline, json_built,
            "with_view_header(None) must be byte-identical to baseline"
        );
    }

    #[test]
    fn with_view_header_some_inputs_are_durable_for_durable_only_view() {
        use codedb_view::{
            header::header_for,
            version::{LayerKind, RepoPath},
        };
        let view = make_durable_view(vec![("a.rs", b"a"), ("b.rs", b"b")]);
        let touched = [RepoPath::new("a.rs"), RepoPath::new("b.rs")];
        let header = header_for(&view, &touched);

        assert_eq!(header.layers_in_play, vec![LayerKind::Durable]);

        let packet = minimal_packet().with_view_header(Some(header.clone()));
        assert_eq!(packet.view_header.as_ref(), Some(&header));
        let json = serde_json::to_string(&packet).expect("serialize");
        assert!(
            json.contains("\"Durable\""),
            "JSON must contain Durable layer"
        );
    }

    // -----------------------------------------------------------------------
    // Task 5: beliefs threaded through the packet (serde-optional, byte-identical)
    // -----------------------------------------------------------------------

    #[test]
    fn beliefs_empty_packet_has_no_beliefs_key() {
        // Reuse the existing minimal packet; beliefs default to empty ⇒ no JSON key.
        let json = serde_json::to_string(&minimal_packet()).expect("serialize");
        assert!(
            !json.contains("\"beliefs\""),
            "empty beliefs must produce no 'beliefs' key; got: {json}"
        );
    }

    #[test]
    fn packet_with_beliefs_gains_beliefs_key() {
        use crate::beliefs::{Belief, BeliefKind, BeliefStatus, Tier};
        let mut p = minimal_packet();
        p.beliefs = vec![Belief {
            kind: BeliefKind::SymbolNote,
            claim: "c".into(),
            anchor_symbols: vec![Hash::of(b"s")],
            tier: Tier::TestVerified,
            status: BeliefStatus::Fresh,
            est_tokens: 1,
        }];
        let json = serde_json::to_string(&p).expect("serialize");
        assert!(
            json.contains("\"beliefs\""),
            "Some(beliefs) must add the key"
        );
        assert!(json.contains("TestVerified"));
    }

    // -----------------------------------------------------------------------
    // Task 7: frontier section (serde-optional, byte-identical when empty)
    // -----------------------------------------------------------------------

    #[test]
    fn empty_frontier_produces_no_frontier_key() {
        let mut p = minimal_packet();
        p.frontier = vec![];
        let json = serde_json::to_string_pretty(&p).expect("serialize");
        assert!(
            !json.contains("\"frontier\""),
            "empty frontier must produce no 'frontier' key; got: {json}"
        );
    }

    // -----------------------------------------------------------------------
    // Task 2: contracts section (serde-optional, byte-identical when empty)
    // -----------------------------------------------------------------------

    #[test]
    fn no_contracts_packet_is_byte_identical_to_v1_baseline() {
        let mut p = minimal_packet();
        p.contracts = vec![];
        let json = serde_json::to_string_pretty(&p).expect("serialize");
        assert!(
            !json.contains("\"contracts\""),
            "contracts=[] must produce no 'contracts' key; got: {json}"
        );
    }

    #[test]
    fn some_contracts_gain_contracts_key() {
        use crate::contracts::{ContractStatus, EdgeContract, FrontierDir, Tier};
        let mut p = minimal_packet();
        p.contracts = vec![EdgeContract {
            relier: Hash::of(b"c"),
            relier_name_path: "crate::a::caller".into(),
            relied_on: Hash::of(b"t"),
            relied_on_name_path: "crate::b::target".into(),
            edge_confidence: Confidence::Exact,
            hops: 1,
            direction: FrontierDir::Upstream,
            status: ContractStatus::Renegotiated,
            tier: Tier::T1,
            guard_test: None,
            guard_test_name_path: None,
        }];
        let json = serde_json::to_string(&p).expect("serialize");
        assert!(
            json.contains("\"contracts\""),
            "contracts=[..] must produce key; got {json}"
        );
        assert!(json.contains("Renegotiated"));
    }
}
