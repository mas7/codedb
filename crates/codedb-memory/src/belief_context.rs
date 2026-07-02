//! Serve bridge: select stored beliefs for a task's seeds, re-derive their
//! freshness against the live snapshot, and carry them on the packet.
//!
//! Layer-clean: builds `codedb_context::beliefs::Belief` values (plain data) and
//! injects them through `TaskRequest::beliefs`, exactly as `context_memory.rs`
//! injects `MemoryFragment`s.
//!
//! # P0 freshness (presence-based)
//!
//! For `FreshnessSource::AnchorHash`, a belief is `Fresh` iff every anchored
//! symbol id is still present in the live `Indexes` (a moved/removed symbol gets a
//! new `SymbolFact::id`, so the old anchor id disappears ⇒ `Stale`, fail-closed).
//! `FreshnessSource::TestPass` trusts the stored status (test execution is P2/P3).
//! `Killed` is absorbing.

use std::collections::HashSet;

use codedb_context::context::context_for_task;
use codedb_context::packet::{ContextPacket, TaskRequest};
use codedb_query::index::Indexes;
use codedb_store::{Hash, ObjectStore, StoreError};

use crate::belief::{Belief, BeliefKind, BeliefStatus, FreshnessSource, Tier};

/// Re-derive a belief's freshness status against the live index (P0: presence-based).
#[must_use]
pub fn belief_live_status(belief: &Belief, ix: &Indexes) -> BeliefStatus {
    if belief.freshness.status == BeliefStatus::Killed {
        return BeliefStatus::Killed;
    }
    match belief.freshness.source {
        FreshnessSource::AnchorHash => {
            let all_present = !belief.anchor.symbols.is_empty()
                && belief
                    .anchor
                    .symbols
                    .iter()
                    .all(|h| ix.symbols.contains_key(h));
            if all_present {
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

/// Build a context packet that carries the beliefs anchored to the task's seeds.
///
/// Fail-closed: `Killed` beliefs are withheld entirely; every served belief's
/// status is re-derived against the live snapshot (never trusted from storage
/// for `AnchorHash` sources).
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

    let served: Vec<codedb_context::beliefs::Belief> =
        select_beliefs_for_seeds(beliefs, &seed_symbols)
            .into_iter()
            .filter_map(|b| {
                let status = belief_live_status(b, &ix);
                if status == BeliefStatus::Killed {
                    None
                } else {
                    Some(to_context_belief(b, status))
                }
            })
            .collect();

    let augmented_req = TaskRequest {
        beliefs: served,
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

    fn belief_on(sym: Hash, source: FreshnessSource, status: BeliefStatus) -> Belief {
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
                stamp: Hash::of(b"s"),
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
        let b = belief_on(record_sym, FreshnessSource::AnchorHash, BeliefStatus::Fresh);
        assert_eq!(belief_live_status(&b, &ix), BeliefStatus::Fresh);
    }

    #[test]
    fn live_status_stale_when_anchor_absent() {
        let (_tmp, ix) = build_ix();
        let b = belief_on(
            Hash::of(b"ghost"),
            FreshnessSource::AnchorHash,
            BeliefStatus::Fresh,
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
        let hit = belief_on(record_sym, FreshnessSource::AnchorHash, BeliefStatus::Fresh);
        let miss = belief_on(
            Hash::of(b"other"),
            FreshnessSource::AnchorHash,
            BeliefStatus::Fresh,
        );
        let beliefs = vec![hit.clone(), miss];
        let seeds: std::collections::HashSet<Hash> = std::iter::once(record_sym).collect();
        let sel = select_beliefs_for_seeds(&beliefs, &seeds);
        assert_eq!(sel.len(), 1);
        assert_eq!(sel[0].belief_id, hit.belief_id);
    }
}
