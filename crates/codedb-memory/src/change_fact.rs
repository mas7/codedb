//! Immutable, content-addressed change-fact types.
//!
//! A [`ChangeFact`] records the full provenance of one commit or editor edit:
//! which files changed, which symbols were touched, a blob of the raw diff, and
//! an optional agent-supplied [`Reason`].
//!
//! # Content addressing
//!
//! `change_id = blake3(canonical(mechanical core + parents))`.  The canonical
//! form sorts `parents`, `files` (by path), and `symbols` (by symbol hash) so
//! the id is stable under input-vec reordering.  `reason`, `seq`, and `at` are
//! excluded, making re-ingestion of the same commit idempotent regardless of
//! narration.

use codedb_store::{FactKind, Hash, RawFact, StoreError};
use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// ChangeId
// ---------------------------------------------------------------------------

/// Content-addressed identity of a [`ChangeFact`].
///
/// Computed from the mechanical core (diff, files, symbols, parents, commit,
/// input_version) — excludes `reason`, `seq`, and `at`.
pub type ChangeId = Hash;

// ---------------------------------------------------------------------------
// FileOp
// ---------------------------------------------------------------------------

/// The operation performed on a file in a change.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum FileOp {
    /// File was newly created.
    Added,
    /// File already existed and its content changed.
    Modified,
    /// File was removed.
    Deleted,
    /// File was moved/renamed; `from` is the old path.
    Renamed {
        /// The old repo-relative path before the rename.
        from: String,
    },
}

// ---------------------------------------------------------------------------
// Hunk
// ---------------------------------------------------------------------------

/// A single `@@ -a,b +c,d @@` hunk from a unified diff.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Hunk {
    /// 1-based start line on the old (parent) side.
    pub old_start: u32,
    /// Number of old-side lines removed/changed (0 = pure addition).
    pub old_count: u32,
    /// 1-based start line on the new (child) side.
    pub new_start: u32,
    /// Number of new-side lines added/changed (0 = pure deletion).
    pub new_count: u32,
}

// ---------------------------------------------------------------------------
// FileChange
// ---------------------------------------------------------------------------

/// Records how one file changed in a commit.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct FileChange {
    /// Logical file id: `parent_ix.path_to_file[path]`, or `Hash::of(path)` for new files.
    pub file: Hash,
    /// Repo-relative path of the file.
    pub path: String,
    /// The type of change (added, modified, deleted, renamed).
    pub op: FileOp,
    /// All hunks for this file.
    pub hunks: Vec<Hunk>,
    /// Total churn: `Σ (old_count + new_count)` over all hunks.
    pub churn: u32,
}

// ---------------------------------------------------------------------------
// SymbolChangeKind
// ---------------------------------------------------------------------------

/// How a symbol was affected by the change.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum SymbolChangeKind {
    /// Symbol was newly introduced in this change.
    Added,
    /// Symbol was completely removed.
    Removed,
    /// Only the body of the symbol changed (signature unchanged).
    BodyModified,
    /// The name or type signature of the symbol changed.
    SignatureModified,
    /// The symbol was moved to a different location (e.g. by rename).
    Moved,
}

// ---------------------------------------------------------------------------
// SymbolChange
// ---------------------------------------------------------------------------

/// Records how one symbol was affected by a change.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct SymbolChange {
    /// Logical symbol id (`SymbolFact::id`).
    pub symbol: Hash,
    /// Fully-qualified name path (e.g. `crate::net::Client::connect`).
    pub name_path: String,
    /// How the symbol was affected.
    pub kind: SymbolChangeKind,
    /// Confidence of the attribution.
    pub confidence: codedb_resolve::Confidence,
}

// ---------------------------------------------------------------------------
// Constraint / Reason / Verification / Provenance
// ---------------------------------------------------------------------------

/// A reference to either a file or a symbol.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum FileOrSymbol {
    /// A file, identified by its logical id.
    File(Hash),
    /// A symbol, identified by its logical id.
    Symbol(Hash),
}

/// A constraint declared by the agent as part of the reason.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum Constraint {
    /// A property that must hold, with an optional guard test.
    Invariant {
        /// Human-readable statement of the invariant.
        statement: String,
        /// Hash of the test that guards this invariant, if any.
        guard_test: Option<Hash>,
    },
    /// This change couples with another file/symbol.
    CouplesWith {
        /// The other entity.
        other: FileOrSymbol,
        /// Why this coupling exists.
        why: String,
    },
    /// A coding convention followed (or violated) by this change.
    Convention {
        /// Human-readable description.
        statement: String,
    },
}

/// Status of the test suite after applying the change.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum SuiteStatus {
    /// All tests passed.
    AllGreen,
    /// Some tests passed and some failed.
    PartialGreen {
        /// Hashes of the test symbols that failed.
        failed: Vec<Hash>,
    },
    /// Tests were not run.
    NotRun,
}

/// A single anchor file's observed content hash when a belief was verified.
///
/// Recorded on [`Verification`] so a later freshness check can detect whether
/// the anchor changed since the belief last held. Because it lives inside
/// `reason` (excluded from `change_id`), it never affects idempotent
/// re-ingestion.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct AnchorStamp {
    /// Repo-relative path of the anchor file.
    pub path: String,
    /// BLAKE3 content hash of the anchor file at verification time.
    pub content_hash: Hash,
}

/// Verification evidence attached to a reason.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Verification {
    /// Hashes of test symbols that were confirmed to pass.
    pub tests_passed: Vec<Hash>,
    /// Overall test-suite status at the time of the change.
    pub suite_status: SuiteStatus,
    /// Content hashes of the belief's anchor files at verification time.
    /// Empty for observed / non-belief changes. `serde(default)` keeps the
    /// JSON/serde path forward-compatible.
    #[serde(default)]
    pub anchors_at_verify: Vec<AnchorStamp>,
}

/// The agent-supplied reason for a change.
///
/// A reason is structural, NO LLM is called to validate it.  The
/// [`crate::reason_guard`] module performs quality checks on the reason.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct Reason {
    /// Human-readable statement of why the change was made.
    pub intent: String,
    /// Declared constraints that this change must satisfy.
    pub constraints: Vec<Constraint>,
    /// Evidence that the change was verified.
    pub verification: Verification,
}

/// How the change-fact was produced.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub enum Provenance {
    /// The agent narrated this change with an explicit reason.
    Rich {
        /// Agent identifier.
        agent: String,
        /// Session identifier.
        session: String,
    },
    /// The change was observed from git history (no narration).
    Observed,
}

// ---------------------------------------------------------------------------
// ChangeFact
// ---------------------------------------------------------------------------

/// An immutable, content-addressed provenance record for one commit or edit.
///
/// The [`change_id`][ChangeFact::change_id] is computed from the *mechanical core*
/// (diff, files, symbols, parents, commit, input_version) and explicitly excludes
/// `reason`, `seq`, and `at`, making re-ingestion idempotent regardless of
/// narration.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Eq)]
pub struct ChangeFact {
    /// Content-addressed identity of this fact (excludes reason/seq/at).
    pub change_id: ChangeId,
    /// Parent change-ids in provenance order (empty for the first change).
    pub parents: Vec<ChangeId>,
    /// Git commit OID hex, if the change originated from a commit.
    pub commit: Option<String>,
    /// Unix timestamp (seconds) from `git show -s --format=%ct`; 0 if unknown.
    pub at: i64,
    /// Sequence number assigned at append time (not part of change_id).
    pub seq: u64,
    /// Files touched by this change.
    pub files: Vec<FileChange>,
    /// Symbols touched by this change.
    pub symbols: Vec<SymbolChange>,
    /// Hash of the raw unified-diff bytes stored in the object store.
    pub diff_blob: Hash,
    /// Snapshot root hash of the pre-change state (input to the diff).
    pub input_version: Hash,
    /// Agent-supplied reason, or `None` for observed/downgraded changes.
    pub reason: Option<Reason>,
    /// How this fact was produced.
    pub provenance: Provenance,
}

// ---------------------------------------------------------------------------
// Content-addressing helpers
// ---------------------------------------------------------------------------

/// Canonical core struct for `change_id` computation.
///
/// Excludes `reason`, `seq`, and `at`.  Fields are sorted for stability.
#[derive(Serialize)]
struct ChangeCore<'a> {
    parents: Vec<String>,
    commit: &'a Option<String>,
    input_version: String,
    file_paths: Vec<String>,
    symbol_hashes: Vec<String>,
    diff_blob: String,
}

impl ChangeFact {
    /// Compute the content-addressed `change_id` from the mechanical core.
    ///
    /// Sorts `parents`, `files` (by path), and `symbols` (by symbol hash) for
    /// stability under input-vec reordering.  Excludes `reason`, `seq`, and `at`.
    #[must_use]
    pub fn compute_change_id(
        parents: &[ChangeId],
        commit: &Option<String>,
        input_version: &Hash,
        files: &[FileChange],
        symbols: &[SymbolChange],
        diff_blob: &Hash,
    ) -> ChangeId {
        let mut sorted_parents: Vec<String> = parents.iter().map(|h| h.to_string()).collect();
        sorted_parents.sort_unstable();

        let mut sorted_file_paths: Vec<String> = files.iter().map(|f| f.path.clone()).collect();
        sorted_file_paths.sort_unstable();

        let mut sorted_symbol_hashes: Vec<String> =
            symbols.iter().map(|s| s.symbol.to_string()).collect();
        sorted_symbol_hashes.sort_unstable();

        let core = ChangeCore {
            parents: sorted_parents,
            commit,
            input_version: input_version.to_string(),
            file_paths: sorted_file_paths,
            symbol_hashes: sorted_symbol_hashes,
            diff_blob: diff_blob.to_string(),
        };

        let bytes = postcard::to_stdvec(&core)
            .expect("ChangeCore serialization is infallible for known types");
        Hash::of(&bytes)
    }

    /// Serialize this fact into an opaque [`RawFact`] payload.
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Decode`] if postcard serialization fails.
    pub fn to_raw(&self) -> Result<RawFact, StoreError> {
        let payload = postcard::to_stdvec(self).map_err(|e| StoreError::Decode(e.to_string()))?;
        Ok(RawFact {
            kind: FactKind::Change,
            payload,
        })
    }

    /// Deserialize a `ChangeFact` from an opaque [`RawFact`].
    ///
    /// # Errors
    ///
    /// Returns [`StoreError::Decode`] if the kind tag is wrong or the bytes
    /// cannot be decoded.
    pub fn from_raw(raw: &RawFact) -> Result<Self, StoreError> {
        if raw.kind != FactKind::Change {
            return Err(StoreError::Decode(format!(
                "expected FactKind::Change, got {:?}",
                raw.kind
            )));
        }
        postcard::from_bytes(&raw.payload).map_err(|e| StoreError::Decode(e.to_string()))
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_store::{FactKind, Hash};

    fn make_fact(reason: Option<Reason>, seq: u64, at: i64) -> ChangeFact {
        let parent_hash = Hash::of(b"parent");
        let input_version = Hash::of(b"snap");
        let diff_blob = Hash::of(b"diff");
        let file_hash = Hash::of(b"src/lib.rs");
        let sym_hash = Hash::of(b"sym");

        let files = vec![FileChange {
            file: file_hash,
            path: "src/lib.rs".into(),
            op: FileOp::Modified,
            hunks: vec![Hunk {
                old_start: 1,
                old_count: 1,
                new_start: 1,
                new_count: 1,
            }],
            churn: 2,
        }];
        let symbols = vec![SymbolChange {
            symbol: sym_hash,
            name_path: "crate::foo".into(),
            kind: SymbolChangeKind::BodyModified,
            confidence: codedb_resolve::Confidence::Exact,
        }];

        let parents = vec![parent_hash];
        let commit = Some("a".repeat(40));

        let change_id = ChangeFact::compute_change_id(
            &parents,
            &commit,
            &input_version,
            &files,
            &symbols,
            &diff_blob,
        );

        ChangeFact {
            change_id,
            parents,
            commit,
            at,
            seq,
            files,
            symbols,
            diff_blob,
            input_version,
            reason,
            provenance: Provenance::Observed,
        }
    }

    #[test]
    fn to_raw_from_raw_roundtrips() {
        let fact = make_fact(None, 0, 0);
        let raw = fact.to_raw().unwrap();
        assert_eq!(raw.kind, FactKind::Change);
        let back = ChangeFact::from_raw(&raw).unwrap();
        assert_eq!(back, fact);
    }

    #[test]
    fn to_raw_with_reason_roundtrips() {
        let reason = Reason {
            intent: "fix the bug".into(),
            constraints: vec![Constraint::Convention {
                statement: "no unwrap".into(),
            }],
            verification: Verification {
                tests_passed: vec![Hash::of(b"test1")],
                suite_status: SuiteStatus::AllGreen,
                anchors_at_verify: vec![],
            },
        };
        let fact = make_fact(Some(reason), 0, 0);
        let raw = fact.to_raw().unwrap();
        let back = ChangeFact::from_raw(&raw).unwrap();
        assert_eq!(back, fact);
    }

    #[test]
    fn verification_round_trips_with_anchor_stamp() {
        let v = Verification {
            tests_passed: vec![Hash::of(b"t")],
            suite_status: SuiteStatus::AllGreen,
            anchors_at_verify: vec![AnchorStamp {
                path: "src/lib.rs".into(),
                content_hash: Hash::of(b"blob-at-verify"),
            }],
        };
        let bytes = postcard::to_stdvec(&v).expect("encode");
        let back: Verification = postcard::from_bytes(&bytes).expect("decode");
        assert_eq!(v, back);
    }

    #[test]
    fn verification_json_without_stamp_deserializes_with_empty_stamp() {
        // A JSON Verification with no anchors_at_verify key must still decode
        // (serde default). NOTE: this covers the self-describing JSON path only.
        let legacy = r#"{"tests_passed":[],"suite_status":"NotRun"}"#;
        let v: Verification = serde_json::from_str(legacy).expect("json decode");
        assert!(v.anchors_at_verify.is_empty());
    }

    #[test]
    fn from_raw_wrong_kind_errors() {
        let fact = make_fact(None, 0, 0);
        let mut raw = fact.to_raw().unwrap();
        raw.kind = FactKind::File; // corrupt the kind tag
        assert!(ChangeFact::from_raw(&raw).is_err());
    }

    #[test]
    fn compute_change_id_stable_under_reordering_files() {
        let input_version = Hash::of(b"snap");
        let diff_blob = Hash::of(b"diff");
        let commit = Some("abc".repeat(13) + "a");

        let files_ab = vec![
            FileChange {
                file: Hash::of(b"a"),
                path: "src/a.rs".into(),
                op: FileOp::Modified,
                hunks: vec![],
                churn: 0,
            },
            FileChange {
                file: Hash::of(b"b"),
                path: "src/b.rs".into(),
                op: FileOp::Modified,
                hunks: vec![],
                churn: 0,
            },
        ];
        let files_ba = vec![files_ab[1].clone(), files_ab[0].clone()];

        let id1 =
            ChangeFact::compute_change_id(&[], &commit, &input_version, &files_ab, &[], &diff_blob);
        let id2 =
            ChangeFact::compute_change_id(&[], &commit, &input_version, &files_ba, &[], &diff_blob);
        assert_eq!(id1, id2, "change_id must be stable under file reordering");
    }

    #[test]
    fn compute_change_id_stable_under_reordering_parents() {
        let input_version = Hash::of(b"snap");
        let diff_blob = Hash::of(b"diff");
        let commit: Option<String> = None;

        let p1 = Hash::of(b"parent1");
        let p2 = Hash::of(b"parent2");

        let id1 =
            ChangeFact::compute_change_id(&[p1, p2], &commit, &input_version, &[], &[], &diff_blob);
        let id2 =
            ChangeFact::compute_change_id(&[p2, p1], &commit, &input_version, &[], &[], &diff_blob);
        assert_eq!(id1, id2, "change_id must be stable under parent reordering");
    }

    #[test]
    fn compute_change_id_independent_of_reason_seq_at() {
        let input_version = Hash::of(b"snap");
        let diff_blob = Hash::of(b"diff");
        let parents = vec![Hash::of(b"p")];
        let commit = Some("a".repeat(40));
        let files = vec![FileChange {
            file: Hash::of(b"f"),
            path: "src/lib.rs".into(),
            op: FileOp::Modified,
            hunks: vec![],
            churn: 0,
        }];

        let id = ChangeFact::compute_change_id(
            &parents,
            &commit,
            &input_version,
            &files,
            &[],
            &diff_blob,
        );

        // Build two facts differing only in reason/seq/at
        let mut fact1 = make_fact(None, 0, 0);
        fact1.change_id = id;
        fact1.parents = parents.clone();
        fact1.commit = commit.clone();
        fact1.input_version = input_version;
        fact1.files = files.clone();
        fact1.diff_blob = diff_blob;

        let mut fact2 = fact1.clone();
        fact2.seq = 99;
        fact2.at = 1_700_000_000;
        fact2.reason = Some(Reason {
            intent: "refactor".into(),
            constraints: vec![],
            verification: Verification {
                tests_passed: vec![],
                suite_status: SuiteStatus::AllGreen,
                anchors_at_verify: vec![],
            },
        });

        assert_eq!(
            fact1.change_id, fact2.change_id,
            "change_id must be independent of reason, seq, and at"
        );
    }
}
