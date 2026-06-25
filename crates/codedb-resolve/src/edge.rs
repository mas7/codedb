//! Edge facts: Confidence ladder, EdgeKind, Endpoint, Edge (+ codec).

use codedb_store::{FactKind, Hash, RawFact, StoreError};
use serde::{Deserialize, Serialize};

/// Confidence ladder (higher = more certain).
///
/// The discriminant order is the total order: `Unknown < Textual < Syntactic < Probable < Exact`.
/// Deriving [`Ord`] on an enum uses declaration order, so variants must be listed weakest-first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub enum Confidence {
    /// Source not known or not analysed.
    Unknown,
    /// Determined by text search or heuristic string match.
    Textual,
    /// Determined by a syntax-level (AST) analysis without type resolution.
    Syntactic,
    /// High-likelihood inference without a definitive type-resolved proof.
    Probable,
    /// Fully type-resolved, definitive relationship.
    Exact,
}

impl Confidence {
    /// Return the weaker of two confidence values.
    ///
    /// Confidence only ever decreases along a transitive resolution path.
    #[must_use]
    pub fn min(self, other: Self) -> Self {
        core::cmp::min(self, other)
    }
}

/// The kind of directed relationship this edge represents.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum EdgeKind {
    /// A file or module defines a symbol.
    Defines,
    /// A module contains another module (nesting).
    ModuleContains,
    /// A file or module imports another.
    Imports,
    /// A symbol references another symbol at a use-site.
    References,
    /// A symbol calls another symbol (function/method call).
    Calls,
    /// A type implements a trait.
    ImplementsTrait,
    /// A test item covers a production symbol.
    TestsCovers,
}

/// An edge endpoint — the logical identity of a Phase-02 fact or a synthetic target.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Endpoint {
    /// A symbol fact identified by its logical id.
    Symbol(Hash),
    /// A file fact identified by its logical id.
    File(Hash),
    /// A reference-occurrence fact identified by its logical id.
    RefOccurrence(Hash),
    /// An external (out-of-repo) target that cannot be resolved to a local fact.
    External {
        /// Name of the external crate.
        krate: String,
        /// Path within the external crate (e.g. `"std::collections::HashMap"`).
        path: String,
    },
    /// A macro-generated or otherwise parse-opaque target that cannot be named.
    Opaque,
}

/// A typed, directed relationship edge with confidence and provenance metadata.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Edge {
    /// Content-derived logical id.  Computed from `(kind, src, dst, via)` only.
    pub id: Hash,
    /// The relationship kind.
    pub kind: EdgeKind,
    /// Source endpoint.
    pub src: Endpoint,
    /// Destination endpoint.
    pub dst: Endpoint,
    /// How certain we are that this edge is correct.
    pub confidence: Confidence,
    /// Human-readable explanation for why this edge is flagged for review
    /// (set when `confidence` is [`Confidence::Probable`] or weaker).
    pub review_reason: Option<String>,
    /// The [`Import`] or [`RefOccurrence`] fact that produced this edge (provenance link).
    ///
    /// [`Import`]: codedb_store::FactKind::Import
    /// [`RefOccurrence`]: codedb_store::FactKind::RefOccurrence
    pub via: Option<Hash>,
    /// The manifest root this edge was resolved against (honesty stamp).
    pub snapshot: Hash,
}

impl Edge {
    /// Construct an edge, computing [`id`] deterministically from the identity
    /// fields `(kind, src, dst, via)`.
    ///
    /// The non-identity fields (`confidence`, `review_reason`, `snapshot`) do not affect the id,
    /// so the same logical relationship always maps to the same id regardless of when or how
    /// confidently it was resolved.
    ///
    /// [`id`]: Edge::id
    #[must_use]
    pub fn new(
        kind: EdgeKind,
        src: Endpoint,
        dst: Endpoint,
        confidence: Confidence,
        review_reason: Option<String>,
        via: Option<Hash>,
        snapshot: Hash,
    ) -> Self {
        // Encode the identity tuple with postcard; fall back to an empty slice
        // if encoding somehow fails (which postcard won't for these types, but
        // we cannot call .unwrap() in production code per lint rules).
        let id_bytes = postcard::to_stdvec(&(&kind, &src, &dst, &via)).unwrap_or_default();
        let id = Hash::of(&id_bytes);
        Self {
            id,
            kind,
            src,
            dst,
            confidence,
            review_reason,
            via,
            snapshot,
        }
    }

    /// Serialize this edge into an opaque [`RawFact`] tagged with [`FactKind::Edge`].
    ///
    /// # Errors
    /// Returns [`StoreError::Decode`] if postcard serialization fails.
    pub fn to_raw(&self) -> Result<RawFact, StoreError> {
        let payload = postcard::to_stdvec(self).map_err(|e| StoreError::Decode(e.to_string()))?;
        Ok(RawFact {
            kind: FactKind::Edge,
            payload,
        })
    }

    /// Decode an [`Edge`] from a [`RawFact`].
    ///
    /// # Errors
    /// Returns [`StoreError::Decode`] if the kind tag is not [`FactKind::Edge`] or if the
    /// payload bytes cannot be deserialized.
    pub fn from_raw(raw: &RawFact) -> Result<Self, StoreError> {
        if raw.kind != FactKind::Edge {
            return Err(StoreError::Decode(format!(
                "expected FactKind::Edge, got {:?}",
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

    #[test]
    fn confidence_orders_and_mins() {
        assert!(Confidence::Exact > Confidence::Probable);
        assert!(Confidence::Probable > Confidence::Syntactic);
        assert!(Confidence::Syntactic > Confidence::Textual);
        assert!(Confidence::Textual > Confidence::Unknown);
        assert_eq!(
            Confidence::Exact.min(Confidence::Textual),
            Confidence::Textual
        );
        assert_eq!(
            Confidence::Probable.min(Confidence::Exact),
            Confidence::Probable
        );
    }

    #[test]
    fn edge_roundtrips_and_id_is_identity_only() {
        let s = Endpoint::Symbol(Hash::of(b"sym"));
        let d = Endpoint::Symbol(Hash::of(b"callee"));
        let snap = Hash::of(b"snap");
        let e = Edge::new(
            EdgeKind::Calls,
            s.clone(),
            d.clone(),
            Confidence::Exact,
            None,
            None,
            snap,
        );
        let raw = e.to_raw().unwrap();
        assert_eq!(raw.kind, FactKind::Edge);
        assert_eq!(Edge::from_raw(&raw).unwrap(), e);
        // id depends only on (kind, src, dst, via): changing confidence/snapshot keeps id
        let e2 = Edge::new(
            EdgeKind::Calls,
            s.clone(),
            d.clone(),
            Confidence::Probable,
            Some("x".into()),
            None,
            Hash::of(b"other"),
        );
        assert_eq!(e2.id, e.id);
        // changing dst changes id
        let e3 = Edge::new(
            EdgeKind::Calls,
            s,
            Endpoint::Opaque,
            Confidence::Exact,
            None,
            None,
            snap,
        );
        assert_ne!(e3.id, e.id);
    }

    #[test]
    fn from_raw_rejects_wrong_kind() {
        let e = Edge::new(
            EdgeKind::Defines,
            Endpoint::File(Hash::of(b"f")),
            Endpoint::Symbol(Hash::of(b"s")),
            Confidence::Exact,
            None,
            None,
            Hash::of(b"snap"),
        );
        let mut raw = e.to_raw().unwrap();
        raw.kind = FactKind::Symbol;
        assert!(Edge::from_raw(&raw).is_err());
    }
}
