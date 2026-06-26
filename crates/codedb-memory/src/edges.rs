//! Provenance edge shapes: [`ChangedBy`], [`SupersededBy`], [`MovedSource`], [`CoChange`].
//!
//! Edge identities are content-addressed via [`postcard`] serialization + BLAKE3.
//! [`CoChange`] is always [`codedb_resolve::Confidence::Probable`] — it is a
//! statistical signal, never an authority claim.

use std::collections::HashSet;

use codedb_resolve::Confidence;
use codedb_store::Hash;
use serde::{Deserialize, Serialize};

use crate::change_fact::{ChangeFact, ChangeId, SymbolChangeKind};

// ---------------------------------------------------------------------------
// Target
// ---------------------------------------------------------------------------

/// A target entity: either a symbol or a file.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum Target {
    /// A symbol identified by its logical id.
    Symbol(Hash),
    /// A file identified by its logical id.
    File(Hash),
}

// ---------------------------------------------------------------------------
// ChangedBy
// ---------------------------------------------------------------------------

/// Records that a target (symbol or file) was touched by a change.
///
/// Confidence is inherited from the symbol attribution for symbol targets,
/// and is always [`Confidence::Exact`] for file targets.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ChangedBy {
    /// The entity that was changed.
    pub target: Target,
    /// The change that touched this target.
    pub change: ChangeId,
    /// Confidence of the attribution.
    pub confidence: Confidence,
}

impl ChangedBy {
    /// Compute the content-addressed identity of this edge.
    ///
    /// `blake3(postcard(self))`.
    #[must_use]
    pub fn id(&self) -> Hash {
        let bytes = postcard::to_stdvec(self)
            .expect("ChangedBy serialization is infallible for known types");
        Hash::of(&bytes)
    }
}

// ---------------------------------------------------------------------------
// SupersededBy
// ---------------------------------------------------------------------------

/// Records that a change superseded (replaced the contract of) a prior change.
///
/// Only emitted for symbol change kinds that alter the public contract
/// (`SignatureModified`, `Removed`, `Moved`, `Added`).
/// `BodyModified` changes never emit a supersession.
///
/// Confidence is always [`Confidence::Exact`] — contract supersession is a
/// definite relationship.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SupersededBy {
    /// The prior change whose contract was replaced.
    pub old_change: ChangeId,
    /// The new change that replaces the contract.
    pub new_change: ChangeId,
    /// The target symbol whose contract changed.
    pub target: Target,
    /// How the symbol was affected.
    pub kind: SymbolChangeKind,
    /// Always [`Confidence::Exact`].
    pub confidence: Confidence,
}

impl SupersededBy {
    /// Compute the content-addressed identity of this edge.
    ///
    /// `blake3(postcard(self))`.
    #[must_use]
    pub fn id(&self) -> Hash {
        let bytes = postcard::to_stdvec(self)
            .expect("SupersededBy serialization is infallible for known types");
        Hash::of(&bytes)
    }
}

// ---------------------------------------------------------------------------
// MovedSource
// ---------------------------------------------------------------------------

/// Records a file identity change: a symbol moved from `old_path` to `new_path`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MovedSource {
    /// The old repo-relative path before the rename.
    pub old_path: String,
    /// The new repo-relative path after the rename.
    pub new_path: String,
    /// The change that performed the move.
    pub change: ChangeId,
}

// ---------------------------------------------------------------------------
// CoChange
// ---------------------------------------------------------------------------

/// A co-change advisory edge: files `a` and `b` historically move together.
///
/// Always [`Confidence::Probable`] — co-change is a statistical signal,
/// never an authority claim.  `a < b` canonically (see [`CoChange::pair_key`]).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CoChange {
    /// First file hash (canonical: `a <= b`).
    pub a: Hash,
    /// Second file hash (canonical: `a <= b`).
    pub b: Hash,
    /// Decayed co-change weight at the time of materialization.
    pub weight: f32,
    /// Number of changes where both files appeared together.
    pub support: u32,
    /// Unix timestamp of the most-recent co-change.
    pub last_seen: i64,
    /// Always [`Confidence::Probable`].
    pub confidence: Confidence,
}

impl CoChange {
    /// Create a co-change edge, always with [`Confidence::Probable`].
    ///
    /// Canonicalises the pair so `a <= b`.
    #[must_use]
    pub fn new(a: Hash, b: Hash, weight: f32, support: u32, last_seen: i64) -> Self {
        let (a, b) = Self::pair_key(a, b);
        Self {
            a,
            b,
            weight,
            support,
            last_seen,
            confidence: Confidence::Probable,
        }
    }

    /// Return the canonical pair key `(min, max)` so `{x, y}` is unordered.
    ///
    /// `pair_key(x, y) == pair_key(y, x)` always holds.
    #[must_use]
    pub fn pair_key(x: Hash, y: Hash) -> (Hash, Hash) {
        if x <= y {
            (x, y)
        } else {
            (y, x)
        }
    }
}

// ---------------------------------------------------------------------------
// derive_changed_by (Task 1)
// ---------------------------------------------------------------------------

/// Derive all [`ChangedBy`] edges from a single [`ChangeFact`].
///
/// Produces one edge per [`crate::change_fact::SymbolChange`] (confidence
/// inherited from the symbol attribution) and one [`Confidence::Exact`] edge
/// per [`crate::change_fact::FileChange`].  Deduplicates by `(target, change)`.
pub fn derive_changed_by(change: &ChangeFact) -> Vec<ChangedBy> {
    let mut edges: Vec<ChangedBy> = Vec::new();
    let mut seen: HashSet<(Target, ChangeId)> = HashSet::new();

    for sc in &change.symbols {
        let target = Target::Symbol(sc.symbol);
        if seen.insert((target.clone(), change.change_id)) {
            edges.push(ChangedBy {
                target,
                change: change.change_id,
                confidence: sc.confidence,
            });
        }
    }

    for fc in &change.files {
        let target = Target::File(fc.file);
        if seen.insert((target.clone(), change.change_id)) {
            edges.push(ChangedBy {
                target,
                change: change.change_id,
                confidence: Confidence::Exact,
            });
        }
    }

    edges
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change_fact::{
        ChangeFact, FileChange, FileOp, Provenance, SymbolChange, SymbolChangeKind,
    };

    fn make_hash(seed: &[u8]) -> Hash {
        Hash::of(seed)
    }

    fn make_fact_with(symbols: Vec<SymbolChange>, files: Vec<FileChange>) -> ChangeFact {
        let diff_blob = Hash::of(b"diff");
        let input_version = Hash::of(b"snap");
        let change_id =
            ChangeFact::compute_change_id(&[], &None, &input_version, &files, &symbols, &diff_blob);
        ChangeFact {
            change_id,
            parents: vec![],
            commit: None,
            at: 1_000_000,
            seq: 0,
            files,
            symbols,
            diff_blob,
            input_version,
            reason: None,
            provenance: Provenance::Observed,
        }
    }

    // ---- Task 0: shape round-trips ----

    #[test]
    fn changed_by_roundtrips() {
        let cb = ChangedBy {
            target: Target::Symbol(make_hash(b"sym")),
            change: make_hash(b"chg"),
            confidence: Confidence::Syntactic,
        };
        let bytes = postcard::to_stdvec(&cb).unwrap();
        let back: ChangedBy = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(cb, back);
    }

    #[test]
    fn superseded_by_roundtrips() {
        let sb = SupersededBy {
            old_change: make_hash(b"old"),
            new_change: make_hash(b"new"),
            target: Target::File(make_hash(b"file")),
            kind: SymbolChangeKind::SignatureModified,
            confidence: Confidence::Exact,
        };
        let bytes = postcard::to_stdvec(&sb).unwrap();
        let back: SupersededBy = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(sb, back);
    }

    #[test]
    fn moved_source_roundtrips() {
        let ms = MovedSource {
            old_path: "src/old.rs".into(),
            new_path: "src/new.rs".into(),
            change: make_hash(b"chg"),
        };
        let bytes = postcard::to_stdvec(&ms).unwrap();
        let back: MovedSource = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(ms, back);
    }

    #[test]
    fn cochange_roundtrips() {
        let cc = CoChange::new(make_hash(b"a"), make_hash(b"b"), 0.5, 3, 999_999);
        let bytes = postcard::to_stdvec(&cc).unwrap();
        let back: CoChange = postcard::from_bytes(&bytes).unwrap();
        assert_eq!(cc.a, back.a);
        assert_eq!(cc.b, back.b);
        assert_eq!(cc.support, back.support);
        assert_eq!(cc.confidence, back.confidence);
    }

    #[test]
    fn pair_key_is_symmetric() {
        let x = make_hash(b"x");
        let y = make_hash(b"y");
        assert_eq!(CoChange::pair_key(x, y), CoChange::pair_key(y, x));
    }

    #[test]
    fn cochange_new_always_probable() {
        let cc = CoChange::new(make_hash(b"a"), make_hash(b"b"), 0.3, 1, 0);
        assert_eq!(cc.confidence, Confidence::Probable);
        assert_ne!(cc.confidence, Confidence::Exact);
    }

    // ---- Task 1: derive_changed_by ----

    #[test]
    fn two_symbols_one_file_yields_three_edges() {
        let sym_a = make_hash(b"sym_a");
        let sym_b = make_hash(b"sym_b");
        let file_h = make_hash(b"file");

        let symbols = vec![
            SymbolChange {
                symbol: sym_a,
                name_path: "crate::a".into(),
                kind: SymbolChangeKind::BodyModified,
                confidence: Confidence::Syntactic,
            },
            SymbolChange {
                symbol: sym_b,
                name_path: "crate::b".into(),
                kind: SymbolChangeKind::Added,
                confidence: Confidence::Exact,
            },
        ];
        let files = vec![FileChange {
            file: file_h,
            path: "src/lib.rs".into(),
            op: FileOp::Modified,
            hunks: vec![],
            churn: 0,
        }];

        let fact = make_fact_with(symbols, files);
        let edges = derive_changed_by(&fact);
        assert_eq!(edges.len(), 3);
    }

    #[test]
    fn syntactic_symbol_yields_syntactic_changed_by() {
        let sym = make_hash(b"sym");
        let symbols = vec![SymbolChange {
            symbol: sym,
            name_path: "crate::foo".into(),
            kind: SymbolChangeKind::BodyModified,
            confidence: Confidence::Syntactic,
        }];
        let fact = make_fact_with(symbols, vec![]);
        let edges = derive_changed_by(&fact);
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].confidence, Confidence::Syntactic);
        assert!(matches!(edges[0].target, Target::Symbol(_)));
    }

    #[test]
    fn file_edges_are_exact() {
        let file_h = make_hash(b"file");
        let files = vec![FileChange {
            file: file_h,
            path: "src/lib.rs".into(),
            op: FileOp::Modified,
            hunks: vec![],
            churn: 0,
        }];
        let fact = make_fact_with(vec![], files);
        let edges = derive_changed_by(&fact);
        assert_eq!(edges.len(), 1);
        assert_eq!(edges[0].confidence, Confidence::Exact);
        assert!(matches!(edges[0].target, Target::File(_)));
    }

    #[test]
    fn duplicate_symbol_deduped() {
        let sym = make_hash(b"sym");
        // Two SymbolChange entries for the same symbol hash — should deduplicate.
        let symbols = vec![
            SymbolChange {
                symbol: sym,
                name_path: "crate::foo".into(),
                kind: SymbolChangeKind::BodyModified,
                confidence: Confidence::Exact,
            },
            SymbolChange {
                symbol: sym,
                name_path: "crate::foo".into(),
                kind: SymbolChangeKind::BodyModified,
                confidence: Confidence::Exact,
            },
        ];
        let fact = make_fact_with(symbols, vec![]);
        let edges = derive_changed_by(&fact);
        assert_eq!(edges.len(), 1, "duplicate (target, change) must be deduped");
    }
}
