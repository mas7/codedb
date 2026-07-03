//! Plain-data advisory and memory types for phase-04.
//!
//! `codedb-context` has no dependency on `codedb-memory`; these are pure data
//! types that `codedb-memory` builds and passes in via [`crate::packet::TaskRequest`].

use codedb_resolve::Confidence;
use codedb_store::Hash;
use serde::{Deserialize, Serialize};

/// Origin of an advisory candidate.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum AdvisorySource {
    /// Statistical co-change signal; advisory only — never reorders structural candidates.
    CoChange,
    /// Agent-authored exact coupling; injected at authority (structural) strength.
    ExactCoupling,
}

/// An advisory candidate injected by the memory layer before ranking.
///
/// `CoChange` candidates score in `[-1.0, -0.5)`, strictly below every structural
/// candidate (structural scores are always `≥ 0`).  `ExactCoupling` candidates
/// are injected at authority strength and may rank among structural candidates.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AdvisoryCandidate {
    /// Content-addressed identity of the symbol.
    pub symbol: Hash,
    /// Fully-qualified name path.
    pub name_path: String,
    /// Coupling strength in `[0.0, 1.0]`.
    pub strength: f32,
    /// Where this advisory signal came from.
    pub source: AdvisorySource,
}

/// Freshness of a memory fragment (plain copy of `codedb-memory::ReasonFreshness`).
///
/// Defined here so `codedb-context` stays free of any `codedb-memory` dependency.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FreshnessTag {
    /// Reason is still current — no later supersession.
    #[default]
    Applies,
    /// Reason has been superseded by a later change.
    Stale,
    /// Cannot determine freshness (fail-closed).
    Unknown,
}

/// Kind of information carried by a [`MemoryFragment`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum FragKind {
    /// An invariant or contract property that must hold.
    #[default]
    Invariant,
    /// A coupling constraint between two entities.
    Coupling,
    /// An intent statement (why a change was made).
    Intent,
}

/// A reason fragment selected from the memory layer and packed into the context.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MemoryFragment {
    /// Rendered text of the fragment.
    pub text: String,
    /// Hex `change_id` of the source change.
    pub source_change: String,
    /// Whether this fragment is still current.
    pub freshness: FreshnessTag,
    /// What kind of information this fragment carries.
    pub kind: FragKind,
    /// Confidence level (always `Exact` for agent-authored reasons).
    pub confidence: Confidence,
    /// Estimated token cost (`chars.div_ceil(4)`).
    pub est_tokens: u32,
    /// Trust tier when this fragment is a served belief (fresh-or-silent path);
    /// `None` for legacy co-change / reason fragments.
    ///
    /// `skip_serializing_if` keeps an absent-by-default tier byte-identical with
    /// pre-belief fragments (a `None` tier emits no JSON key).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tier: Option<crate::beliefs::Tier>,
}
