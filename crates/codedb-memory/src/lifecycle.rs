//! P3 belief freshness lifecycle: fail-closed per-anchor freshness over the v2
//! lattice, tier-aware serve decisions, and promote/demote/kill transitions.

use codedb_freshness::classify::{freshness, Freshness};
use codedb_freshness::lineage::Lineage;
use codedb_freshness::vector::{VersionCoord, VersionVector};
use codedb_freshness::view_vector::{fact_vector_of_edge, file_inputs_of, view_vector_for};
use codedb_query::index::Indexes;
use codedb_store::Hash;
use codedb_view::effective::{resolve, EffectiveView};
use codedb_view::layer::{DurableSnapshot, EditorOverlay, WorktreeOverlay};
use codedb_view::version::{FileState, FileVersion, LayerKind, RepoPath};

use std::collections::HashSet;

use crate::belief::Tier;
use crate::change_fact::{AnchorStamp, ChangeFact, Constraint, SuiteStatus, Verification};
use crate::view::MemoryView;

/// Build a durable-only [`EffectiveView`] from a structural snapshot's file set,
/// keying each file's content hash to its `FileFact::blob`.
///
/// The serve path only carries a [`Indexes`]; freshness classification (Task 5)
/// needs a live [`EffectiveView`]. This adapter presents every file the snapshot
/// knows as `Present` with `content_hash == FileFact::blob`, with no worktree or
/// editor overlays.
#[must_use]
pub fn view_from_indexes(ix: &Indexes) -> EffectiveView {
    let files: Vec<(RepoPath, Hash)> = ix
        .files
        .values()
        .map(|ff| (RepoPath::new(ff.path.clone()), ff.blob))
        .collect();
    let durable = DurableSnapshot::from_files(ix.root, files);
    resolve(
        &durable,
        &WorktreeOverlay::default(),
        &EditorOverlay::default(),
    )
}

/// Reconstruct [`FileVersion`]s from a belief's verification stamp.
///
/// Each [`AnchorStamp`] becomes a durable, `Present` [`FileVersion`] carrying
/// the content hash observed at verification time, so the resulting vector
/// pins the belief to those exact bytes.
fn stamp_file_versions(anchors: &[AnchorStamp]) -> Vec<FileVersion> {
    anchors
        .iter()
        .map(|a| FileVersion {
            path: RepoPath::new(a.path.clone()),
            content_hash: a.content_hash,
            layer: LayerKind::Durable,
            layer_seq: 0,
            state: FileState::Present,
        })
        .collect()
}

/// The belief's stored version vector: every anchor file keyed as
/// `File(path) → Content(hash)` so editing ANY anchor invalidates it.
///
/// Uses cross-file [`fact_vector_of_edge`] semantics on purpose — a belief may
/// span several anchor files, and a change to any one of them must move the
/// vector. `ext`/`res` are the extractor/resolver tool coords that
/// [`fact_vector_of_edge`] always records.
#[must_use]
pub fn belief_vector(
    anchors: &[AnchorStamp],
    ext: VersionCoord,
    res: VersionCoord,
) -> VersionVector {
    // Cross-file semantics on purpose (fact_vector_of_edge keys every file).
    fact_vector_of_edge(&stamp_file_versions(anchors), &[], ext, res)
}

/// Fail-closed freshness of a belief against the live view.
///
/// Returns [`Freshness::Current`] **iff** every anchor file still presents the
/// exact content hash captured at verification. Any content change → non-`Current`
/// (`Unknown` with a bare lineage, see the phase note), a deletion → `Orphaned`,
/// no stamp → `Unknown`. All non-`Current` states are WITHHELD by the serve
/// path (Task 6/9), so a stale belief is served-silent rather than down-weighted.
#[must_use]
pub fn belief_freshness(
    verification: &Verification,
    view: &EffectiveView,
    ext: VersionCoord,
    res: VersionCoord,
) -> Freshness {
    if verification.anchors_at_verify.is_empty() {
        return Freshness::Unknown; // no evidence → fail closed
    }
    let fact_v = belief_vector(&verification.anchors_at_verify, ext.clone(), res.clone());
    let inputs = file_inputs_of(&[&fact_v]);
    let view_v = view_vector_for(view, &inputs, ext, res);
    let mut lin = Lineage::empty();
    freshness(&fact_v, &view_v, &mut lin)
}

/// What the serve path should do with a belief.
///
/// The three outcomes fold the trust `Tier` against the fail-closed runtime
/// [`Freshness`] verdict: fresh authority beliefs are served as fact, fresh
/// advisory beliefs as a hint, and anything not fresh is withheld (never
/// down-weighted).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ServeDecision {
    /// Serve as FACT (authority tier, `Current`): executor may skip re-derivation.
    Authority,
    /// Serve as HINT (advisory tier, `Current`): executor re-verifies.
    Hint,
    /// Withhold — not `Current` (fail-closed): re-derive once, then re-stamp.
    Withheld,
}

/// Fold `(tier, freshness)` into a serve decision.
///
/// Fail-closed: any freshness other than [`Freshness::Current`] is
/// [`ServeDecision::Withheld`] regardless of tier — a stale belief is served
/// silent, not down-weighted. When `Current`, authority tiers
/// ([`Tier::is_authority`], i.e. `Structure`/`TestVerified`) are served as
/// [`ServeDecision::Authority`] and advisory tiers as [`ServeDecision::Hint`].
///
/// The stored terminal `Killed` short-circuit (R-4) is applied by the serve
/// path before this fold; this function collapses only the runtime verdict.
#[must_use]
pub fn serve_decision(tier: Tier, fresh: Freshness) -> ServeDecision {
    if fresh != Freshness::Current {
        ServeDecision::Withheld
    } else if tier.is_authority() {
        ServeDecision::Authority
    } else {
        ServeDecision::Hint
    }
}

// ---------------------------------------------------------------------------
// Promote / demote / kill transitions
// ---------------------------------------------------------------------------

/// `LlmAsserted` (T3) promotes to `Corroborated` (T2) after surviving this many
/// intervening changes unviolated.
pub const PROMOTE_N: u32 = 3;

/// Derive the effective tier from the base tier and lifecycle evidence.
///
/// - `has_passing_test` (a green guard test covers the anchor) →
///   [`Tier::TestVerified`] (T1): a passing test always wins.
/// - else [`Tier::LlmAsserted`] (T3) → [`Tier::Corroborated`] (T2) once
///   `survived_changes >= PROMOTE_N`.
/// - every other tier is returned unchanged.
///
/// The tier is never stored; it is derived at serve time from the lifecycle
/// evidence in the change log.
#[must_use]
pub fn effective_tier(base: Tier, survived_changes: u32, has_passing_test: bool) -> Tier {
    if has_passing_test {
        return Tier::TestVerified;
    }
    match base {
        Tier::LlmAsserted if survived_changes >= PROMOTE_N => Tier::Corroborated,
        t => t,
    }
}

/// Count recorded changes after `owner` that did NOT touch any of the belief's
/// anchor symbols (co-neighbourhood churn the belief survived unviolated).
///
/// A change that touches an anchor symbol is NOT counted — it either re-earns or
/// invalidates the belief, so it cannot count toward passive corroboration.
#[must_use]
pub fn survived_changes(view: &MemoryView, owner: &ChangeFact) -> u32 {
    let anchors: HashSet<Hash> = owner.symbols.iter().map(|s| s.symbol).collect();
    view.facts
        .values()
        .filter(|f| f.seq > owner.seq)
        .filter(|f| !f.symbols.iter().any(|s| anchors.contains(&s.symbol)))
        .count() as u32
}

/// Guard-test hashes a belief is anchored to (from `tests_passed` +
/// `Invariant.guard_test`).
fn guard_tests(owner: &ChangeFact) -> Vec<Hash> {
    let mut out = Vec::new();
    if let Some(r) = &owner.reason {
        out.extend(r.verification.tests_passed.iter().copied());
        for c in &r.constraints {
            if let Constraint::Invariant {
                guard_test: Some(h),
                ..
            } = c
            {
                out.push(*h);
            }
        }
    }
    out
}

/// `true` iff a later recorded change reports one of the belief's guard tests
/// as FAILED — the machine-checked KILL signal (evidence-driven, fail-closed).
///
/// A belief with no guard test cannot be killed this way (returns `false`); such
/// beliefs are instead withheld by the runtime freshness verdict.
#[must_use]
pub fn is_killed(view: &MemoryView, owner: &ChangeFact) -> bool {
    let guards = guard_tests(owner);
    if guards.is_empty() {
        return false;
    }
    view.facts.values().any(|f| {
        f.seq > owner.seq
            && matches!(&f.reason, Some(r)
                if matches!(&r.verification.suite_status,
                    SuiteStatus::PartialGreen { failed }
                        if failed.iter().any(|h| guards.contains(h))))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_extract::extract_commit;
    use codedb_query::index::Indexes;
    use codedb_resolve::{resolve_snapshot, ResolveOpts};
    use codedb_store::{read_current, ObjectStore};
    use codedb_view::version::{FileState, RepoPath};

    /// Extract+resolve a 1-file repo and return its Indexes.
    fn tiny_indexes() -> (tempfile::TempDir, Indexes) {
        let tmp = tempfile::tempdir().expect("tmp");
        let repo = tmp.path().join("repo");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/lib.rs"), b"pub fn a() {}\n").expect("write");
        for args in [
            &["init", "-q"][..],
            &["config", "user.email", "t@e.com"],
            &["config", "user.name", "t"],
            &["add", "-A"],
            &["commit", "-q", "-m", "i"],
        ] {
            assert!(std::process::Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(args)
                .status()
                .expect("git")
                .success());
        }
        let store = tmp.path().join("store");
        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(
            &store,
            ResolveOpts {
                strict: false,
                test_depth: 2,
            },
        )
        .expect("resolve");
        let os = ObjectStore::open(&store).expect("open");
        let root = read_current(&store).expect("root");
        let ix = Indexes::build(&os, root).expect("ix");
        (tmp, ix)
    }

    #[test]
    fn view_from_indexes_presents_each_file_with_blob_hash() {
        let (_tmp, ix) = tiny_indexes();
        let view = view_from_indexes(&ix);
        for ff in ix.files.values() {
            let p = RepoPath::new(ff.path.clone());
            let fv = view.resolved.get(&p).expect("file present in view");
            assert_eq!(
                fv.content_hash, ff.blob,
                "view content_hash must equal FileFact.blob"
            );
            assert_eq!(fv.state, FileState::Present);
        }
    }

    #[test]
    fn belief_vector_keys_every_anchor_file() {
        use codedb_freshness::vector::{InputId, VersionCoord};
        let anchors = vec![
            crate::change_fact::AnchorStamp {
                path: "src/a.rs".into(),
                content_hash: Hash::of(b"ah"),
            },
            crate::change_fact::AnchorStamp {
                path: "src/b.rs".into(),
                content_hash: Hash::of(b"bh"),
            },
        ];
        let tool = VersionCoord::Tool {
            semver: "1.0.0".into(),
            commit: "c".into(),
        };
        let vv = belief_vector(&anchors, tool.clone(), tool.clone());
        assert_eq!(
            vv.entries.get(&InputId::File(RepoPath::new("src/a.rs"))),
            Some(&VersionCoord::Content(Hash::of(b"ah")))
        );
        assert_eq!(
            vv.entries.get(&InputId::File(RepoPath::new("src/b.rs"))),
            Some(&VersionCoord::Content(Hash::of(b"bh")))
        );
        // fact_vector_of_edge always adds Extractor + Resolver (view_vector.rs:106-108).
        assert!(vv.entries.contains_key(&InputId::Extractor));
        assert!(vv.entries.contains_key(&InputId::Resolver));
    }

    // -----------------------------------------------------------------------
    // Task 5: belief_freshness — the fail-closed six-state verdict
    // -----------------------------------------------------------------------

    use codedb_freshness::classify::Freshness;
    use codedb_freshness::vector::VersionCoord;
    use codedb_view::effective::resolve;
    use codedb_view::layer::{DurableSnapshot, EditorOverlay, WorktreeOverlay};

    fn tool() -> VersionCoord {
        VersionCoord::Tool {
            semver: "1.0.0".into(),
            commit: "c".into(),
        }
    }

    fn view_of(files: &[(&str, &[u8])]) -> codedb_view::effective::EffectiveView {
        let list: Vec<_> = files
            .iter()
            .map(|(p, c)| (RepoPath::new(*p), Hash::of(c)))
            .collect();
        resolve(
            &DurableSnapshot::from_files(Hash::of(b"snap"), list),
            &WorktreeOverlay::default(),
            &EditorOverlay::default(),
        )
    }

    fn verif(anchors: &[(&str, &[u8])]) -> crate::change_fact::Verification {
        crate::change_fact::Verification {
            tests_passed: vec![],
            suite_status: crate::change_fact::SuiteStatus::AllGreen,
            anchors_at_verify: anchors
                .iter()
                .map(|(p, c)| crate::change_fact::AnchorStamp {
                    path: (*p).into(),
                    content_hash: Hash::of(c),
                })
                .collect(),
        }
    }

    #[test]
    fn fresh_when_anchor_unchanged() {
        let v = verif(&[("src/a.rs", b"v1")]);
        let view = view_of(&[("src/a.rs", b"v1")]);
        assert_eq!(
            belief_freshness(&v, &view, tool(), tool()),
            Freshness::Current
        );
    }

    #[test]
    fn not_current_when_anchor_content_changed() {
        let v = verif(&[("src/a.rs", b"v1")]);
        let view = view_of(&[("src/a.rs", b"v2")]); // edited
        assert_ne!(
            belief_freshness(&v, &view, tool(), tool()),
            Freshness::Current
        );
    }

    #[test]
    fn orphaned_when_anchor_deleted() {
        let v = verif(&[("src/a.rs", b"v1")]);
        let view = view_of(&[]); // file absent → tombstoned
        assert_eq!(
            belief_freshness(&v, &view, tool(), tool()),
            Freshness::Orphaned
        );
    }

    #[test]
    fn unknown_when_no_stamp() {
        let v = verif(&[]); // fail-closed: no evidence
        let view = view_of(&[("src/a.rs", b"v1")]);
        assert_eq!(
            belief_freshness(&v, &view, tool(), tool()),
            Freshness::Unknown
        );
    }

    // -----------------------------------------------------------------------
    // Task 6: serve_decision — tier × freshness → Authority / Hint / Withheld
    // -----------------------------------------------------------------------

    #[test]
    fn serve_decision_maps_tier_and_freshness() {
        use codedb_freshness::classify::Freshness::*;
        // Authority tiers, fresh → served as FACT.
        assert_eq!(
            serve_decision(Tier::TestVerified, Current),
            ServeDecision::Authority
        );
        assert_eq!(
            serve_decision(Tier::Structure, Current),
            ServeDecision::Authority
        );
        // Advisory tiers, fresh → served as HINT.
        assert_eq!(
            serve_decision(Tier::Corroborated, Current),
            ServeDecision::Hint
        );
        assert_eq!(
            serve_decision(Tier::LlmAsserted, Current),
            ServeDecision::Hint
        );
        // Fail-closed: any non-Current freshness is WITHHELD regardless of tier.
        for f in [Stale, Unknown, Orphaned, Conflicted, AheadOfView] {
            assert_eq!(
                serve_decision(Tier::TestVerified, f),
                ServeDecision::Withheld
            );
            assert_eq!(
                serve_decision(Tier::LlmAsserted, f),
                ServeDecision::Withheld
            );
        }
    }

    // -----------------------------------------------------------------------
    // Task 7: promote / demote / kill transitions
    // -----------------------------------------------------------------------

    use crate::change_fact::{
        ChangeFact, Constraint, FileChange, FileOp, Provenance, Reason, SuiteStatus, SymbolChange,
        SymbolChangeKind, Verification,
    };
    use crate::change_graph::build_from_facts;
    use crate::view::MemoryView;
    use codedb_resolve::Confidence;
    use std::collections::BTreeMap;

    fn view_of_facts(facts: &[ChangeFact]) -> MemoryView {
        let graph = build_from_facts(facts).expect("graph");
        let mut map = BTreeMap::new();
        let mut by_seq = Vec::new();
        for f in facts {
            map.insert(f.change_id, f.clone());
            by_seq.push((f.seq, f.change_id));
        }
        by_seq.sort_by_key(|(s, _)| *s);
        MemoryView {
            graph,
            facts: map,
            by_seq: by_seq.into_iter().map(|(_, i)| i).collect(),
        }
    }

    fn sym_fact(sym: Hash, seq: u64, kind: SymbolChangeKind, reason: Option<Reason>) -> ChangeFact {
        let files = vec![FileChange {
            file: Hash::of(b"f"),
            path: "src/lib.rs".into(),
            op: FileOp::Modified,
            hunks: vec![],
            churn: 0,
        }];
        let symbols = vec![SymbolChange {
            symbol: sym,
            name_path: "crate::foo".into(),
            kind,
            confidence: Confidence::Exact,
        }];
        let id = ChangeFact::compute_change_id(
            &[],
            &Some(format!("c{seq}")),
            &Hash::of(b"v"),
            &files,
            &symbols,
            &Hash::of(format!("d{seq}").as_bytes()),
        );
        ChangeFact {
            change_id: id,
            parents: vec![],
            commit: Some(format!("c{seq}")),
            at: seq as i64,
            seq,
            files,
            symbols,
            diff_blob: Hash::of(format!("d{seq}").as_bytes()),
            input_version: Hash::of(b"v"),
            reason,
            provenance: Provenance::Observed,
        }
    }

    #[test]
    fn effective_tier_promotes_t3_to_t2_after_promote_n_survivals() {
        assert_eq!(
            effective_tier(Tier::LlmAsserted, PROMOTE_N - 1, false),
            Tier::LlmAsserted
        );
        assert_eq!(
            effective_tier(Tier::LlmAsserted, PROMOTE_N, false),
            Tier::Corroborated
        );
        // A passing guard test always wins → T1 (TestVerified).
        assert_eq!(
            effective_tier(Tier::LlmAsserted, 0, true),
            Tier::TestVerified
        );
    }

    #[test]
    fn survived_changes_counts_later_non_anchor_changes() {
        let sym = Hash::of(b"S");
        let owner = sym_fact(sym, 0, SymbolChangeKind::Added, None);
        let other = sym_fact(Hash::of(b"OTHER"), 1, SymbolChangeKind::BodyModified, None); // different symbol
        let touches_anchor = sym_fact(sym, 2, SymbolChangeKind::BodyModified, None); // same symbol
        let view = view_of_facts(&[owner.clone(), other, touches_anchor]);
        assert_eq!(
            survived_changes(&view, &owner),
            1,
            "only the non-anchor change counts"
        );
    }

    #[test]
    fn is_killed_when_later_change_reports_guard_test_failed() {
        let sym = Hash::of(b"S");
        let guard = Hash::of(b"guard-test");
        let owner = sym_fact(
            sym,
            0,
            SymbolChangeKind::Added,
            Some(Reason {
                intent: "keep invariant".into(),
                constraints: vec![Constraint::Invariant {
                    statement: "x".into(),
                    guard_test: Some(guard),
                }],
                verification: Verification {
                    tests_passed: vec![guard],
                    suite_status: SuiteStatus::AllGreen,
                    anchors_at_verify: vec![],
                },
            }),
        );
        let breaker = sym_fact(
            sym,
            1,
            SymbolChangeKind::BodyModified,
            Some(Reason {
                intent: "break it".into(),
                constraints: vec![],
                verification: Verification {
                    tests_passed: vec![],
                    suite_status: SuiteStatus::PartialGreen {
                        failed: vec![guard],
                    },
                    anchors_at_verify: vec![],
                },
            }),
        );
        let view = view_of_facts(&[owner.clone(), breaker]);
        assert!(is_killed(&view, &owner));
        // No red guard → not killed.
        let clean = view_of_facts(std::slice::from_ref(&owner));
        assert!(!is_killed(&clean, &owner));
    }
}
