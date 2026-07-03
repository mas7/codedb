//! The Belief record: an immutable, content-addressed, anchored+tiered+freshness-
//! tracked claim about the codebase (the atom of the engineering inner loop).
//!
//! # Content addressing
//!
//! `belief_id = blake3(canonical(kind, claim, anchor))`.  `tier`, `freshness`, and
//! `provenance` are EXCLUDED so a belief can be re-confirmed, promoted, or
//! demoted without changing identity (mirrors `ChangeFact::change_id`).

use codedb_store::{FactKind, Hash, RawFact, StoreError};
use serde::{Deserialize, Serialize};

/// Content-addressed identity of a [`Belief`] (excludes tier/freshness/provenance).
pub type BeliefId = Hash;

/// The kind of claim a belief records.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeliefKind {
    /// T0 syntactic structure fact (AST) — cannot be wrong.
    Structure,
    /// Task-intent → edited-symbol-set anchor (LOCATE recall).
    IntentAnchor,
    /// What/why a symbol does (UNDERSTAND).
    SymbolNote,
    /// A caller-relies-on / callee-promises edge contract (IMPACT).
    EdgeContract,
    /// A property/invariant the code must satisfy.
    Constraint,
    /// A failure class captured from a fixed bug, anchored to the catching test.
    FailureFact,
}

/// The trust tier — the authority/advisory line made granular.
///
/// `Structure`/`TestVerified` are AUTHORITY (served as fact; the executor skips
/// re-derivation); `Corroborated`/`LlmAsserted` are ADVISORY (served as a hint;
/// the executor re-verifies).
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Tier {
    /// T0 STRUCTURE: syntactic (AST) — cannot be wrong.
    Structure,
    /// T1 TEST-VERIFIED: a passing test executes the claim.
    TestVerified,
    /// T2 CORROBORATED: survived N changes unviolated.
    Corroborated,
    /// T3 LLM-ASSERTED: one model's guess, unverified.
    LlmAsserted,
}

impl Tier {
    /// `true` for the authority tiers `Structure`/`TestVerified` (T0/T1): served
    /// as fact, so the executor may skip re-derivation. `false` for the advisory
    /// tiers `Corroborated`/`LlmAsserted` (T2/T3): served as a hint to re-verify.
    ///
    /// The T1/T2 boundary IS the authority/advisory line; combined with the
    /// most-trusted-first `Ord` (`Structure < TestVerified < Corroborated <
    /// LlmAsserted`) this is the trust ladder the serve path folds over.
    #[must_use]
    pub fn is_authority(self) -> bool {
        matches!(self, Tier::Structure | Tier::TestVerified)
    }
}

/// What binds a belief to code: symbols and/or an edge, plus an optional test.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BeliefAnchor {
    /// Symbols the belief is about (`SymbolFact::id`s).
    pub symbols: Vec<Hash>,
    /// The edge the belief is about, for `EdgeContract` (`Edge::id`); `None` otherwise.
    pub edge: Option<Hash>,
    /// The test symbol whose pass verifies the belief (a `TestsCovers` anchor); `None` if untested.
    pub test: Option<Hash>,
}

/// What a belief's freshness is keyed on.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum FreshnessSource {
    /// Freshness tracked by the content hash / presence of the anchored symbol(s).
    AnchorHash,
    /// Freshness tracked by a passing test (the T1 source; real re-run is P3).
    TestPass,
}

/// The current freshness status of a belief.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeliefStatus {
    /// Anchor unchanged (or test passes) — servable as truth.
    Fresh,
    /// An anchor changed / the belief was superseded — withheld from the truth slice.
    Stale,
    /// A change violated the belief and a test caught it — permanently retired.
    Killed,
}

/// The freshness of a belief: what it is keyed on, the last-confirmed stamp, and status.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BeliefFreshness {
    /// What freshness is keyed on.
    pub source: FreshnessSource,
    /// The anchor fingerprint recorded at last-confirmed-fresh.
    pub stamp: Hash,
    /// The current status.
    pub status: BeliefStatus,
}

/// How a belief was deposited.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum BeliefMode {
    /// Written after a single successful task (scenario 1).
    OneShot,
    /// Promoted after surviving N changes (scenario 2 corroboration).
    AfterN,
    /// A correction of a previously-wrong belief (scenario 3).
    Correction,
}

/// Provenance of a belief.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct BeliefProvenance {
    /// The task that deposited (or last touched) this belief.
    pub task_id: String,
    /// How the belief was deposited.
    pub mode: BeliefMode,
    /// How many times this belief has been seen / re-confirmed.
    pub seen_count: u32,
}

/// An immutable, content-addressed belief record.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Belief {
    /// Content-addressed identity (excludes tier/freshness/provenance).
    pub belief_id: BeliefId,
    /// The kind of claim.
    pub kind: BeliefKind,
    /// The human-readable claim (LLM-written for advisory tiers).
    pub claim: String,
    /// What the belief is anchored to.
    pub anchor: BeliefAnchor,
    /// The trust tier.
    pub tier: Tier,
    /// The freshness (source + stamp + status).
    pub freshness: BeliefFreshness,
    /// The provenance.
    pub provenance: BeliefProvenance,
}

/// Canonical core for `belief_id`: kind + claim + sorted anchor. Excludes tier/freshness/provenance.
#[derive(Serialize)]
struct BeliefCore<'a> {
    kind: &'a BeliefKind,
    claim: &'a str,
    anchor_symbols: Vec<String>,
    anchor_edge: Option<String>,
    anchor_test: Option<String>,
}

impl Belief {
    /// Compute the content-addressed `belief_id` from kind + claim + anchor.
    ///
    /// Sorts `anchor.symbols` for stability under input reordering. Excludes
    /// `tier`, `freshness`, and `provenance`.
    #[must_use]
    pub fn compute_belief_id(kind: &BeliefKind, claim: &str, anchor: &BeliefAnchor) -> BeliefId {
        let mut anchor_symbols: Vec<String> =
            anchor.symbols.iter().map(|h| h.to_string()).collect();
        anchor_symbols.sort_unstable();
        let core = BeliefCore {
            kind,
            claim,
            anchor_symbols,
            anchor_edge: anchor.edge.map(|h| h.to_string()),
            anchor_test: anchor.test.map(|h| h.to_string()),
        };
        let bytes = postcard::to_stdvec(&core)
            .expect("BeliefCore serialization is infallible for known types");
        Hash::of(&bytes)
    }

    /// Serialize into an opaque [`RawFact`] tagged [`FactKind::Belief`].
    ///
    /// # Errors
    /// Returns [`StoreError::Decode`] if postcard serialization fails.
    pub fn to_raw(&self) -> Result<RawFact, StoreError> {
        let payload = postcard::to_stdvec(self).map_err(|e| StoreError::Decode(e.to_string()))?;
        Ok(RawFact {
            kind: FactKind::Belief,
            payload,
        })
    }

    /// Deserialize a `Belief` from an opaque [`RawFact`].
    ///
    /// # Errors
    /// Returns [`StoreError::Decode`] if the kind tag is wrong or bytes cannot be decoded.
    pub fn from_raw(raw: &RawFact) -> Result<Self, StoreError> {
        if raw.kind != FactKind::Belief {
            return Err(StoreError::Decode(format!(
                "expected FactKind::Belief, got {:?}",
                raw.kind
            )));
        }
        postcard::from_bytes(&raw.payload).map_err(|e| StoreError::Decode(e.to_string()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_store::{FactKind, Hash};

    fn anchor(syms: &[&[u8]]) -> BeliefAnchor {
        BeliefAnchor {
            symbols: syms.iter().map(|s| Hash::of(s)).collect(),
            edge: None,
            test: Some(Hash::of(b"guard_test")),
        }
    }

    fn make_belief(tier: Tier, status: BeliefStatus) -> Belief {
        let a = anchor(&[b"sym_a", b"sym_b"]);
        let id = Belief::compute_belief_id(&BeliefKind::SymbolNote, "record() writes one fact", &a);
        Belief {
            belief_id: id,
            kind: BeliefKind::SymbolNote,
            claim: "record() writes one fact".into(),
            anchor: a,
            tier,
            freshness: BeliefFreshness {
                source: FreshnessSource::AnchorHash,
                stamp: Hash::of(b"stamp"),
                status,
            },
            provenance: BeliefProvenance {
                task_id: "task-1".into(),
                mode: BeliefMode::OneShot,
                seen_count: 1,
            },
        }
    }

    #[test]
    fn to_raw_from_raw_roundtrips() {
        let b = make_belief(Tier::TestVerified, BeliefStatus::Fresh);
        let raw = b.to_raw().expect("to_raw");
        assert_eq!(raw.kind, FactKind::Belief);
        let back = Belief::from_raw(&raw).expect("from_raw");
        assert_eq!(back, b);
    }

    #[test]
    fn from_raw_wrong_kind_errors() {
        let b = make_belief(Tier::LlmAsserted, BeliefStatus::Fresh);
        let mut raw = b.to_raw().expect("to_raw");
        raw.kind = FactKind::Change;
        assert!(Belief::from_raw(&raw).is_err());
    }

    #[test]
    fn belief_id_stable_under_anchor_symbol_reordering() {
        let a1 = BeliefAnchor {
            symbols: vec![Hash::of(b"x"), Hash::of(b"y")],
            edge: None,
            test: None,
        };
        let a2 = BeliefAnchor {
            symbols: vec![Hash::of(b"y"), Hash::of(b"x")],
            edge: None,
            test: None,
        };
        let id1 = Belief::compute_belief_id(&BeliefKind::EdgeContract, "claim", &a1);
        let id2 = Belief::compute_belief_id(&BeliefKind::EdgeContract, "claim", &a2);
        assert_eq!(id1, id2, "belief_id must be stable under anchor reordering");
    }

    #[test]
    fn belief_id_excludes_tier_freshness_provenance() {
        // Same kind/claim/anchor but different tier+status+provenance ⇒ same id
        // (so a belief can be re-confirmed/promoted without changing identity).
        let b_t3 = make_belief(Tier::LlmAsserted, BeliefStatus::Stale);
        let b_t1 = make_belief(Tier::TestVerified, BeliefStatus::Fresh);
        assert_eq!(
            b_t3.belief_id, b_t1.belief_id,
            "belief_id must exclude tier/freshness/provenance"
        );
    }

    #[test]
    fn tier_structure_and_testverified_are_authority() {
        // T0/T1 are AUTHORITY (served as fact); T2/T3 are ADVISORY (served as hint).
        assert!(Tier::Structure.is_authority());
        assert!(Tier::TestVerified.is_authority());
        assert!(!Tier::Corroborated.is_authority());
        assert!(!Tier::LlmAsserted.is_authority());
    }

    #[test]
    fn tier_ord_is_most_trusted_first() {
        // `T0 < T1 < T2 < T3` (Structure most-trusted).
        assert!(Tier::Structure < Tier::TestVerified);
        assert!(Tier::TestVerified < Tier::Corroborated);
        assert!(Tier::Corroborated < Tier::LlmAsserted);
    }
}
