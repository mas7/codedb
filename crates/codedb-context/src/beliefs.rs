//! Plain-data belief types carried on the packet for phase-P0.
//!
//! `codedb-context` has no dependency on `codedb-memory`; these are pure serde
//! copies of `codedb_memory::belief::{Belief, BeliefKind, Tier, BeliefStatus}`
//! that `codedb-memory` builds and passes in via [`crate::packet::TaskRequest`].

use codedb_store::Hash;
use serde::{Deserialize, Serialize};

/// Serve-shaped copy of `codedb_memory::belief::BeliefKind`.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeliefKind {
    /// Syntactic structure fact (T0).
    Structure,
    /// Task-intent → edited-symbol-set anchor.
    IntentAnchor,
    /// What/why a symbol does.
    SymbolNote,
    /// A caller-relies-on / callee-promises edge contract.
    EdgeContract,
    /// A property/invariant.
    Constraint,
    /// A failure class anchored to its catching test.
    FailureFact,
}

/// Serve-shaped copy of the trust tier (`T0`..`T3`).
///
/// Ordered most-trusted-first (`Structure < TestVerified < Corroborated <
/// LlmAsserted`) so a packet consumer can rank served beliefs by trust.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// T0 STRUCTURE — served as fact.
    Structure,
    /// T1 TEST-VERIFIED — served as fact.
    TestVerified,
    /// T2 CORROBORATED — served as hint.
    Corroborated,
    /// T3 LLM-ASSERTED — served as hint.
    LlmAsserted,
}

impl Tier {
    /// `true` for the authority tiers `Structure`/`TestVerified` (T0/T1): the
    /// served belief may be treated as fact. `false` for the advisory tiers
    /// `Corroborated`/`LlmAsserted` (T2/T3): treat the served belief as a hint
    /// to re-verify. Mirrors `codedb_memory::belief::Tier::is_authority`.
    #[must_use]
    pub fn is_authority(self) -> bool {
        matches!(self, Tier::Structure | Tier::TestVerified)
    }
}

/// Serve-shaped copy of the freshness status.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeliefStatus {
    /// Servable as truth.
    Fresh,
    /// Withheld from the truth slice.
    Stale,
    /// Permanently retired.
    Killed,
}

/// A belief carried on the [`crate::packet::ContextPacket`].
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Belief {
    /// The kind of claim.
    pub kind: BeliefKind,
    /// The human-readable claim.
    pub claim: String,
    /// Anchored symbol ids.
    pub anchor_symbols: Vec<Hash>,
    /// The trust tier.
    pub tier: Tier,
    /// The freshness status re-derived at serve time.
    pub status: BeliefStatus,
    /// Estimated token cost of the rendered claim (`claim.len().div_ceil(4)`); carried for later phases.
    pub est_tokens: u32,
}

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_store::Hash;

    #[test]
    fn belief_round_trips_serde() {
        let b = Belief {
            kind: BeliefKind::EdgeContract,
            claim: "record() is the only writer of ChangeFacts".into(),
            anchor_symbols: vec![Hash::of(b"record")],
            tier: Tier::TestVerified,
            status: BeliefStatus::Fresh,
            est_tokens: 12,
        };
        let json = serde_json::to_string(&b).expect("serialize");
        let back: Belief = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, b);
        // Tier/status serialize by variant name (matches FreshnessTag precedent).
        assert!(json.contains("TestVerified"));
        assert!(json.contains("Fresh"));
    }

    #[test]
    fn tier_authority_split_and_ord() {
        // The trust ladder is actionable on the served fragment: T0/T1 authority,
        // T2/T3 advisory, ordered most-trusted-first (`T0 < T1 < T2 < T3`).
        assert!(Tier::Structure.is_authority());
        assert!(Tier::TestVerified.is_authority());
        assert!(!Tier::Corroborated.is_authority());
        assert!(!Tier::LlmAsserted.is_authority());
        assert!(Tier::Structure < Tier::TestVerified);
        assert!(Tier::TestVerified < Tier::Corroborated);
        assert!(Tier::Corroborated < Tier::LlmAsserted);
    }
}
