//! Test-anchored edge contracts and the preserved/renegotiated change frontier.
//!
//! An [`EdgeContract`] is one `Calls` edge incident to an edit site, classified as
//! a firewall ([`ContractStatus::Preserved`]) or the real blast radius
//! ([`ContractStatus::Renegotiated`]) and tier-stamped by whether a covering test
//! guards its relier. All types are plain-data serde copies so `codedb-context`
//! gains no new crate dependency (the `advisory.rs` precedent).

use serde::{Deserialize, Serialize};

use codedb_resolve::Confidence;
use codedb_store::Hash;

/// Trust tier of a served contract (P2 uses only the structural/test-verified rung).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Tier {
    /// Structural (AST) fact: the `Calls` edge exists; behaviour is unverified.
    T0,
    /// Test-verified: a `TestsCovers` test guards the relier of this contract.
    T1,
}

/// How a symbol changes at an edit site (plain copy of
/// `codedb_memory::SymbolChangeKind`, kept here to avoid a `codedb-memory` dependency).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChangeKind {
    /// Only the body changed; the callable interface is byte-identical.
    BodyModified,
    /// The signature (interface) changed.
    SignatureModified,
    /// The symbol was removed.
    Removed,
    /// The symbol was added (no prior callers exist at the parent snapshot).
    Added,
    /// The symbol moved file/span without a signature change.
    Moved,
}

/// Preserved (firewall) vs Renegotiated (real blast) classification of a contract.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ContractStatus {
    /// The relier's reliance still holds after the change — its sub-chain is safe to skip.
    Preserved,
    /// The change alters the interface the relier depends on — the real blast radius.
    Renegotiated,
}

/// Direction of a contract relative to the edited symbol.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrontierDir {
    /// A caller UP-chain relies on the edited symbol (blast direction).
    Upstream,
    /// The edited symbol relies on a callee DOWN-chain (firewall).
    Downstream,
}

/// One edit site: the symbol being changed and how.
#[derive(Clone, Debug)]
pub struct EditSite {
    /// Content-addressed id of the symbol being edited.
    pub symbol: Hash,
    /// How the symbol changes.
    pub kind: ChangeKind,
}

/// The proposed change attached to a [`crate::packet::TaskRequest`].
#[derive(Clone, Debug, Default)]
pub struct ProposedChange {
    /// The symbols being edited and their change kinds.
    pub edit_sites: Vec<EditSite>,
}

/// A single test-anchored edge contract on the preserved/renegotiated frontier.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct EdgeContract {
    /// The party that RELIES-ON the other (source of the `Calls` edge).
    pub relier: Hash,
    /// Name path of the relier (empty if absent from the index).
    pub relier_name_path: String,
    /// The party RELIED-ON (destination of the `Calls` edge).
    pub relied_on: Hash,
    /// Name path of the relied-on symbol.
    pub relied_on_name_path: String,
    /// Confidence of the underlying `Calls` edge.
    pub edge_confidence: Confidence,
    /// Hops from the nearest edit site (1 = direct).
    pub hops: u32,
    /// Direction relative to the edited symbol.
    pub direction: FrontierDir,
    /// Preserved (firewall) vs Renegotiated (real blast).
    pub status: ContractStatus,
    /// Trust tier: `T1` when a test covers the relier, else `T0`.
    pub tier: Tier,
    /// The `TestsCovers` test symbol guarding this contract, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_test: Option<Hash>,
    /// Name path of the guarding test symbol.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub guard_test_name_path: Option<String>,
}

/// Map an edit-site change kind to its up-chain contract status.
///
/// A signature/removal/move renegotiates every caller's reliance; a body-only
/// change (or an addition, which has no prior callers) preserves it.
#[must_use]
pub fn upstream_status(kind: ChangeKind) -> ContractStatus {
    match kind {
        ChangeKind::SignatureModified | ChangeKind::Removed | ChangeKind::Moved => {
            ContractStatus::Renegotiated
        }
        ChangeKind::BodyModified | ChangeKind::Added => ContractStatus::Preserved,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_resolve::Confidence;
    use codedb_store::Hash;

    #[test]
    fn edge_contract_round_trips_serde() {
        let c = EdgeContract {
            relier: Hash::of(b"caller"),
            relier_name_path: "crate::a::caller".into(),
            relied_on: Hash::of(b"callee"),
            relied_on_name_path: "crate::b::target".into(),
            edge_confidence: Confidence::Exact,
            hops: 1,
            direction: FrontierDir::Upstream,
            status: ContractStatus::Renegotiated,
            tier: Tier::T1,
            guard_test: Some(Hash::of(b"test")),
            guard_test_name_path: Some("crate::b::tests::t".into()),
        };
        let json = serde_json::to_string(&c).expect("serialize");
        let back: EdgeContract = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(back, c);
    }

    #[test]
    fn unguarded_contract_omits_guard_keys() {
        let c = EdgeContract {
            relier: Hash::of(b"c"),
            relier_name_path: "c".into(),
            relied_on: Hash::of(b"d"),
            relied_on_name_path: "d".into(),
            edge_confidence: Confidence::Probable,
            hops: 1,
            direction: FrontierDir::Downstream,
            status: ContractStatus::Preserved,
            tier: Tier::T0,
            guard_test: None,
            guard_test_name_path: None,
        };
        let json = serde_json::to_string(&c).expect("serialize");
        assert!(!json.contains("guard_test"), "guard_test=None must be absent; got {json}");
    }

    #[test]
    fn upstream_status_maps_change_kind() {
        assert_eq!(upstream_status(ChangeKind::BodyModified), ContractStatus::Preserved);
        assert_eq!(upstream_status(ChangeKind::Added), ContractStatus::Preserved);
        assert_eq!(upstream_status(ChangeKind::SignatureModified), ContractStatus::Renegotiated);
        assert_eq!(upstream_status(ChangeKind::Removed), ContractStatus::Renegotiated);
        assert_eq!(upstream_status(ChangeKind::Moved), ContractStatus::Renegotiated);
    }
}
