//! Serve bridge: select stored beliefs for a task's seeds, re-derive their
//! freshness against the live snapshot, and carry them on the packet.
//!
//! Layer-clean: builds `codedb_context::beliefs::Belief` values (plain data) and
//! injects them through `TaskRequest::beliefs`, exactly as `context_memory.rs`
//! injects `MemoryFragment`s.
//!
//! # Freshness (content-hash)
//!
//! For `FreshnessSource::AnchorHash`, a belief is `Fresh` iff every anchored
//! symbol id is still present in the live `Indexes` AND the anchor's current
//! content fingerprint ([`anchor_content_hash`]) still matches the stored stamp.
//! So a rename/move/delete (the old `SymbolFact::id` disappears) OR a body edit
//! (the anchored file's blob changes) both ⇒ `Stale`, fail-closed.
//! `FreshnessSource::TestPass` trusts the stored status (test execution is P2/P3).
//! `Killed` is absorbing.

use std::collections::HashSet;

use codedb_context::context::context_for_task;
use codedb_context::packet::{ContextPacket, TaskRequest};
use codedb_query::index::Indexes;
use codedb_store::{Hash, ObjectStore, StoreError};

use crate::belief::{Belief, BeliefKind, BeliefStatus, FreshnessSource, Tier};

/// Deterministic content fingerprint of an anchor: the anchored symbols' files'
/// current blob hashes, sorted and hashed together.
///
/// Two snapshots agree iff none of the anchored symbols' files changed — so this
/// changes on a body edit (the file blob changes), not only on a rename/delete.
/// An empty or all-absent anchor yields a fixed sentinel that never equals a real
/// stamp (so it fail-closes to `Stale`).
#[must_use]
pub fn anchor_content_hash(ix: &Indexes, symbols: &[Hash]) -> Hash {
    let mut blobs: Vec<String> = symbols
        .iter()
        .filter_map(|h| ix.symbols.get(h))
        .filter_map(|s| ix.files.get(&s.file))
        .map(|f| f.blob.to_string())
        .collect();
    blobs.sort_unstable();
    Hash::of(blobs.join(",").as_bytes())
}

/// Re-derive a belief's freshness against the live index.
///
/// Fail-closed. For [`FreshnessSource::AnchorHash`], the belief is `Fresh` only
/// when every anchored symbol is still present AND the anchor's current content
/// fingerprint ([`anchor_content_hash`]) still matches the stored stamp — so a
/// rename/move/delete (id gone) OR a body edit (file blob changed) both yield
/// `Stale`. [`FreshnessSource::TestPass`] trusts the stored status; `Killed` is
/// absorbing.
#[must_use]
pub fn belief_live_status(belief: &Belief, ix: &Indexes) -> BeliefStatus {
    if belief.freshness.status == BeliefStatus::Killed {
        return BeliefStatus::Killed;
    }
    // FailureFact: warn-until-hazard-gone (§4a R-5). Presence-driven, NOT
    // content/pass-fail — the pitfall stays live while the hazard site (and its
    // catching test, if any) exist; a body edit does not clear it, only
    // structural removal does.
    if belief.kind == BeliefKind::FailureFact {
        let hazard_present = !belief.anchor.symbols.is_empty()
            && belief
                .anchor
                .symbols
                .iter()
                .all(|h| ix.symbols.contains_key(h));
        let test_present = belief
            .anchor
            .test
            .is_none_or(|t| ix.symbols.contains_key(&t));
        return if hazard_present && test_present {
            BeliefStatus::Fresh
        } else {
            BeliefStatus::Stale
        };
    }
    match belief.freshness.source {
        FreshnessSource::AnchorHash => {
            let all_present = !belief.anchor.symbols.is_empty()
                && belief
                    .anchor
                    .symbols
                    .iter()
                    .all(|h| ix.symbols.contains_key(h));
            if all_present
                && anchor_content_hash(ix, &belief.anchor.symbols) == belief.freshness.stamp
            {
                BeliefStatus::Fresh
            } else {
                BeliefStatus::Stale
            }
        }
        FreshnessSource::TestPass => belief.freshness.status,
    }
}

/// Select beliefs whose anchor intersects the seed-symbol set. Deterministic
/// order (sorted by `belief_id`).
#[must_use]
pub fn select_beliefs_for_seeds<'a>(
    beliefs: &'a [Belief],
    seeds: &HashSet<Hash>,
) -> Vec<&'a Belief> {
    let mut sel: Vec<&Belief> = beliefs
        .iter()
        .filter(|b| b.anchor.symbols.iter().any(|h| seeds.contains(h)))
        .collect();
    sel.sort_by_key(|a| a.belief_id);
    sel
}

fn map_kind(k: BeliefKind) -> codedb_context::beliefs::BeliefKind {
    use codedb_context::beliefs::BeliefKind as C;
    match k {
        BeliefKind::Structure => C::Structure,
        BeliefKind::IntentAnchor => C::IntentAnchor,
        BeliefKind::SymbolNote => C::SymbolNote,
        BeliefKind::EdgeContract => C::EdgeContract,
        BeliefKind::Constraint => C::Constraint,
        BeliefKind::FailureFact => C::FailureFact,
    }
}

fn map_tier(t: Tier) -> codedb_context::beliefs::Tier {
    use codedb_context::beliefs::Tier as C;
    match t {
        Tier::Structure => C::Structure,
        Tier::TestVerified => C::TestVerified,
        Tier::Corroborated => C::Corroborated,
        Tier::LlmAsserted => C::LlmAsserted,
    }
}

fn map_status(s: BeliefStatus) -> codedb_context::beliefs::BeliefStatus {
    use codedb_context::beliefs::BeliefStatus as C;
    match s {
        BeliefStatus::Fresh => C::Fresh,
        BeliefStatus::Stale => C::Stale,
        BeliefStatus::Killed => C::Killed,
    }
}

/// Project a stored belief + its live status into the serve-shaped carrier.
#[must_use]
pub fn to_context_belief(b: &Belief, status: BeliefStatus) -> codedb_context::beliefs::Belief {
    codedb_context::beliefs::Belief {
        kind: map_kind(b.kind),
        claim: b.claim.clone(),
        anchor_symbols: b.anchor.symbols.clone(),
        tier: map_tier(b.tier),
        status: map_status(status),
        est_tokens: (b.claim.len() as u32).div_ceil(4),
    }
}

/// Build a context packet that carries the FRESH beliefs anchored to the task's seeds.
///
/// Fail-closed and fresh-or-silent: every belief's status is re-derived against
/// the live snapshot (never trusted from storage for `AnchorHash`), and only
/// `Fresh` beliefs are served — `Stale` (anchor moved/removed or file body
/// changed) and `Killed` are WITHHELD, never served as a possibly-outdated claim.
///
/// # Errors
/// Returns [`StoreError`] if the structural store cannot be read.
pub fn context_for_task_with_beliefs(
    os: &ObjectStore,
    root: Hash,
    base_req: &TaskRequest,
    beliefs: &[Belief],
) -> Result<ContextPacket, StoreError> {
    let ix = Indexes::build(os, root)?;

    // Resolve seed symbols exactly as context_for_task_with_memory does.
    let seed_symbols: HashSet<Hash> = base_req
        .explicit_symbols
        .iter()
        .flat_map(|name| {
            let by_path: &[Hash] = ix
                .by_name_path
                .get(name.as_str())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            let by_name: &[Hash] = ix
                .by_name
                .get(name.as_str())
                .map(Vec::as_slice)
                .unwrap_or(&[]);
            by_path.iter().chain(by_name.iter()).copied()
        })
        .collect();

    // Fresh-or-silent: serve ONLY beliefs whose live status re-derives to `Fresh`.
    // `Stale` (anchor moved/removed or file body changed) and `Killed` are WITHHELD
    // — never served as a possibly-outdated claim; a stale belief re-derives silently.
    let served: Vec<codedb_context::beliefs::Belief> =
        select_beliefs_for_seeds(beliefs, &seed_symbols)
            .into_iter()
            .filter_map(|b| {
                if belief_live_status(b, &ix) == BeliefStatus::Fresh {
                    Some(to_context_belief(b, BeliefStatus::Fresh))
                } else {
                    None
                }
            })
            .collect();

    // P4 — intent recall: surface anchored sites of similar past intents into the
    // advisory band (below all structural candidates; never authority). When no
    // IntentAnchor scores above the floor this is empty and `advisory` equals
    // `base_req.advisory_candidates` — byte-identical to the pre-P4 serve.
    let mut advisory = base_req.advisory_candidates.clone();
    advisory.extend(crate::intent::locate_by_intent(
        beliefs,
        &ix,
        &base_req.text,
        crate::intent::INTENT_RECALL_K,
        crate::intent::INTENT_RECALL_FLOOR,
    ));

    let augmented_req = TaskRequest {
        beliefs: served,
        advisory_candidates: advisory,
        ..base_req.clone()
    };
    context_for_task(os, root, &augmented_req)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::belief::{
        Belief, BeliefAnchor, BeliefFreshness, BeliefKind, BeliefMode, BeliefProvenance,
        BeliefStatus, FreshnessSource, Tier,
    };
    use codedb_extract::extract_commit;
    use codedb_query::index::Indexes;
    use codedb_resolve::{resolve_snapshot, ResolveOpts};
    use codedb_store::{read_current, Hash, ObjectStore};
    use std::process::Command;

    fn build_ix() -> (tempfile::TempDir, Indexes) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/record.rs"), b"pub fn record() {}\n").expect("w");
        std::fs::write(repo.join("src/lib.rs"), b"pub mod record;\n").expect("w");
        let git = |a: &[&str]| {
            assert!(Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(a)
                .status()
                .expect("git")
                .success());
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@e.com"]);
        git(&["config", "user.name", "T"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "init"]);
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
        let root = read_current(&store).expect("read_current");
        let ix = Indexes::build(&os, root).expect("build ix");
        (tmp, ix)
    }

    fn belief_on(sym: Hash, source: FreshnessSource, status: BeliefStatus, stamp: Hash) -> Belief {
        let anchor = BeliefAnchor {
            symbols: vec![sym],
            edge: None,
            test: None,
        };
        let belief_id = Belief::compute_belief_id(&BeliefKind::SymbolNote, "claim", &anchor);
        Belief {
            belief_id,
            kind: BeliefKind::SymbolNote,
            claim: "claim".into(),
            anchor,
            tier: Tier::TestVerified,
            freshness: BeliefFreshness {
                source,
                stamp,
                status,
            },
            provenance: BeliefProvenance {
                task_id: "t".into(),
                mode: BeliefMode::OneShot,
                seen_count: 1,
            },
        }
    }

    #[test]
    fn live_status_fresh_when_anchor_present() {
        let (_tmp, ix) = build_ix();
        let record_sym = *ix
            .by_name
            .get("record")
            .and_then(|v| v.first())
            .expect("record");
        // Stamp = the anchor's current content fingerprint → matches → Fresh.
        let stamp = anchor_content_hash(&ix, &[record_sym]);
        let b = belief_on(
            record_sym,
            FreshnessSource::AnchorHash,
            BeliefStatus::Fresh,
            stamp,
        );
        assert_eq!(belief_live_status(&b, &ix), BeliefStatus::Fresh);
    }

    #[test]
    fn live_status_stale_when_content_fingerprint_mismatches() {
        let (_tmp, ix) = build_ix();
        let record_sym = *ix
            .by_name
            .get("record")
            .and_then(|v| v.first())
            .expect("record");
        // Symbol still present, but the stored stamp does NOT match the current
        // file fingerprint — i.e. the anchored file's body changed since deposit.
        let b = belief_on(
            record_sym,
            FreshnessSource::AnchorHash,
            BeliefStatus::Fresh,
            Hash::of(b"stale-body-fingerprint"),
        );
        assert_eq!(
            belief_live_status(&b, &ix),
            BeliefStatus::Stale,
            "a body edit (stamp != current fingerprint) must fail-close to Stale"
        );
    }

    #[test]
    fn live_status_stale_when_anchor_absent() {
        let (_tmp, ix) = build_ix();
        let b = belief_on(
            Hash::of(b"ghost"),
            FreshnessSource::AnchorHash,
            BeliefStatus::Fresh,
            Hash::of(b"s"),
        );
        assert_eq!(
            belief_live_status(&b, &ix),
            BeliefStatus::Stale,
            "an absent anchor symbol must fail-close to Stale"
        );
    }

    #[test]
    fn killed_stays_killed() {
        let (_tmp, ix) = build_ix();
        let record_sym = *ix
            .by_name
            .get("record")
            .and_then(|v| v.first())
            .expect("record");
        let b = belief_on(
            record_sym,
            FreshnessSource::AnchorHash,
            BeliefStatus::Killed,
            Hash::of(b"s"),
        );
        assert_eq!(belief_live_status(&b, &ix), BeliefStatus::Killed);
    }

    #[test]
    fn select_filters_by_anchor_seed_intersection() {
        let (_tmp, ix) = build_ix();
        let record_sym = *ix
            .by_name
            .get("record")
            .and_then(|v| v.first())
            .expect("record");
        let hit = belief_on(
            record_sym,
            FreshnessSource::AnchorHash,
            BeliefStatus::Fresh,
            Hash::of(b"s"),
        );
        let miss = belief_on(
            Hash::of(b"other"),
            FreshnessSource::AnchorHash,
            BeliefStatus::Fresh,
            Hash::of(b"s"),
        );
        let beliefs = vec![hit.clone(), miss];
        let seeds: std::collections::HashSet<Hash> = std::iter::once(record_sym).collect();
        let sel = select_beliefs_for_seeds(&beliefs, &seeds);
        assert_eq!(sel.len(), 1);
        assert_eq!(sel[0].belief_id, hit.belief_id);
    }

    /// Like `build_ix` but also returns the store + root so the full serve path
    /// (`context_for_task_with_beliefs`) can be exercised.
    fn build_ix_full() -> (tempfile::TempDir, ObjectStore, Hash, Indexes) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/record.rs"), b"pub fn record() {}\n").expect("w");
        std::fs::write(repo.join("src/lib.rs"), b"pub mod record;\n").expect("w");
        let git = |a: &[&str]| {
            assert!(Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(a)
                .status()
                .expect("git")
                .success());
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@e.com"]);
        git(&["config", "user.name", "T"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "init"]);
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
        let root = read_current(&store).expect("read_current");
        let ix = Indexes::build(&os, root).expect("build ix");
        (tmp, os, root, ix)
    }

    fn intent_req(text: &str) -> TaskRequest {
        TaskRequest {
            text: text.to_owned(),
            cursor: None,
            explicit_symbols: vec![],
            token_budget: 2000,
            confidence_floor: codedb_resolve::Confidence::Textual,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        }
    }

    #[test]
    fn intent_recall_surfaces_symbol_via_advisory_when_warm_and_not_when_cold() {
        let (_tmp, os, root, ix) = build_ix_full();
        let record_sym = *ix
            .by_name
            .get("record")
            .and_then(|v| v.first())
            .expect("record");

        // An IntentAnchor for a PAST intent that fixed `record`. Its claim overlaps
        // the task text semantically but NOT lexically (no "record" token), so any
        // surfacing of `record` can only come through intent recall — not lexical seeding.
        let intent = "make the append only log persistent";
        let anchor = BeliefAnchor {
            symbols: vec![record_sym],
            edge: None,
            test: None,
        };
        let belief = Belief {
            belief_id: Belief::compute_belief_id(&BeliefKind::IntentAnchor, intent, &anchor),
            kind: BeliefKind::IntentAnchor,
            claim: intent.to_owned(),
            anchor,
            tier: Tier::LlmAsserted,
            freshness: BeliefFreshness {
                source: FreshnessSource::AnchorHash,
                stamp: Hash::of(intent.as_bytes()),
                status: BeliefStatus::Fresh,
            },
            provenance: BeliefProvenance {
                task_id: String::new(),
                mode: BeliefMode::OneShot,
                seen_count: 1,
            },
        };

        let req = intent_req("persistent append only logging");

        // WARM: the intent anchor surfaces `record` in the advisory band (score < 0).
        let warm = context_for_task_with_beliefs(&os, root, &req, &[belief]).expect("warm");
        let hit = warm.items.iter().find(|it| it.symbol == record_sym);
        assert!(
            hit.is_some(),
            "intent recall should surface `record`: {:?}",
            warm.items
                .iter()
                .map(|it| &it.name_path)
                .collect::<Vec<_>>()
        );
        assert!(
            hit.expect("hit").score < 0.0,
            "intent seed must land in the advisory band (< 0), never among structural"
        );

        // COLD: no beliefs → `record` is not surfaced (not lexically seeded either).
        let cold = context_for_task_with_beliefs(&os, root, &req, &[]).expect("cold");
        assert!(
            !cold.items.iter().any(|it| it.symbol == record_sym),
            "without memory the site stays hidden"
        );
    }

    fn failure_fact_on(sym: Hash, test: Option<Hash>, stamp: Hash) -> Belief {
        let anchor = BeliefAnchor {
            symbols: vec![sym],
            edge: None,
            test,
        };
        Belief {
            belief_id: Belief::compute_belief_id(&BeliefKind::FailureFact, "hazard", &anchor),
            kind: BeliefKind::FailureFact,
            claim: "hazard".into(),
            anchor,
            tier: Tier::TestVerified,
            freshness: BeliefFreshness {
                source: FreshnessSource::AnchorHash,
                stamp,
                status: BeliefStatus::Fresh,
            },
            provenance: BeliefProvenance {
                task_id: String::new(),
                mode: BeliefMode::AfterN,
                seen_count: 1,
            },
        }
    }

    #[test]
    fn failure_fact_fresh_while_hazard_present_regardless_of_body_edit() {
        let (_tmp, ix) = build_ix();
        let record_sym = *ix
            .by_name
            .get("record")
            .and_then(|v| v.first())
            .expect("record");
        // A STALE content stamp (as if the body changed) — a FailureFact stays Fresh:
        // warn-until-hazard-gone is presence-driven, not content-driven.
        let b = failure_fact_on(record_sym, None, Hash::of(b"stale-body"));
        assert_eq!(belief_live_status(&b, &ix), BeliefStatus::Fresh);
    }

    #[test]
    fn failure_fact_stale_when_hazard_symbol_gone() {
        let (_tmp, ix) = build_ix();
        let b = failure_fact_on(Hash::of(b"gone"), None, Hash::of(b"s"));
        assert_eq!(
            belief_live_status(&b, &ix),
            BeliefStatus::Stale,
            "hazard gone → withheld"
        );
    }
}
