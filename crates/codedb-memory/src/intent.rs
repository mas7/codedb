//! P4 — IntentAnchor recall for step-a LOCATE.
//!
//! An `IntentAnchor` remembers "a task with THIS intent fixed THESE symbols".
//! A later task with a similar intent re-surfaces those symbols as ADVISORY
//! seeds ([`AdvisorySource::CoChange`]) — below every structural candidate, so
//! they can surface a site to confirm but never outrank structure or assert.
//! Similarity is deterministic + model-free: token-set Jaccard.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use codedb_context::advisory::{AdvisoryCandidate, AdvisorySource};
use codedb_query::index::Indexes;
use codedb_store::{Hash, ObjectStore};

use crate::belief::{
    Belief, BeliefAnchor, BeliefFreshness, BeliefKind, BeliefMode, BeliefProvenance, BeliefStatus,
    FreshnessSource, Tier,
};
use crate::belief_log::append_belief;
use crate::store_log::MemoryError;

/// Max intent seeds surfaced per LOCATE.
pub const INTENT_RECALL_K: usize = 8;
/// Minimum token-set Jaccard for an intent to surface its anchor.
pub const INTENT_RECALL_FLOOR: f32 = 0.34;

/// Tokens ignored as intent noise (beyond the `len < 3` filter).
const STOPWORDS: &[&str] = &[
    "the", "are", "and", "for", "with", "that", "this", "was", "has", "its",
];

/// Normalise an intent string to a deterministic token set.
///
/// Lowercases, splits on any non-alphanumeric boundary, and drops tokens
/// shorter than 3 chars plus a small stopword set. A [`BTreeSet`] makes the
/// result order-independent and deduplicated (no `HashSet`-order leak).
#[must_use]
pub fn normalize_intent(text: &str) -> BTreeSet<String> {
    text.split(|c: char| !c.is_ascii_alphanumeric())
        .map(str::to_ascii_lowercase)
        .filter(|w| w.len() >= 3 && !STOPWORDS.contains(&w.as_str()))
        .collect()
}

/// Jaccard overlap of two token sets: `|∩| / |∪|`. Returns `0.0` if either is empty.
#[must_use]
pub fn jaccard(a: &BTreeSet<String>, b: &BTreeSet<String>) -> f32 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count();
    let union = a.union(b).count();
    inter as f32 / union as f32
}

/// Record that a task with `intent` fixed `symbols`, as an advisory IntentAnchor.
///
/// The belief is content-addressed on `(IntentAnchor, intent, symbols)`; a repeat
/// deposit deduplicates (see [`append_belief`]). Tier is [`Tier::LlmAsserted`] —
/// advisory only; recall serves it through the advisory band, never as authority.
///
/// # Errors
/// Returns [`MemoryError`] if the belief log cannot be written.
pub fn deposit_intent_anchor(
    store: &ObjectStore,
    store_root: &Path,
    intent: &str,
    symbols: &[Hash],
) -> Result<Belief, MemoryError> {
    let anchor = BeliefAnchor {
        symbols: symbols.to_vec(),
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
    append_belief(store, store_root, &belief)?;
    Ok(belief)
}

/// Surface the anchored sites of past intents similar to `intent`, as advisory seeds.
///
/// For each stored [`BeliefKind::IntentAnchor`] whose `claim` has token-set Jaccard
/// ≥ `floor` with `intent`, emits an [`AdvisoryCandidate`] ([`AdvisorySource::CoChange`],
/// `strength = jaccard`) per anchored symbol **still present** in `ix`. Missing
/// (moved/deleted) symbols are skipped. Deduplicated by symbol keeping the max
/// strength; sorted `(strength desc, name_path asc)` for determinism; capped at `k`.
/// Never emits [`AdvisorySource::ExactCoupling`] — intent recall is advisory only.
#[must_use]
pub fn locate_by_intent(
    beliefs: &[Belief],
    ix: &Indexes,
    intent: &str,
    k: usize,
    floor: f32,
) -> Vec<AdvisoryCandidate> {
    let q = normalize_intent(intent);
    // symbol -> (max strength, name_path)
    let mut best: BTreeMap<Hash, (f32, String)> = BTreeMap::new();
    for b in beliefs
        .iter()
        .filter(|b| b.kind == BeliefKind::IntentAnchor)
    {
        let s = jaccard(&q, &normalize_intent(&b.claim));
        if s < floor {
            continue;
        }
        for sym in &b.anchor.symbols {
            let Some(fact) = ix.symbols.get(sym) else {
                continue; // anchor gone — never surface a name we cannot resolve
            };
            let entry = best.entry(*sym).or_insert((0.0, fact.name_path.clone()));
            if s > entry.0 {
                entry.0 = s;
            }
        }
    }
    let mut out: Vec<AdvisoryCandidate> = best
        .into_iter()
        .map(|(symbol, (strength, name_path))| AdvisoryCandidate {
            symbol,
            name_path,
            strength,
            source: AdvisorySource::CoChange,
        })
        .collect();
    out.sort_by(|a, b| {
        b.strength
            .partial_cmp(&a.strength)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name_path.cmp(&b.name_path))
    });
    out.truncate(k);
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_extract::extract_commit;
    use codedb_resolve::{resolve_snapshot, ResolveOpts};
    use codedb_store::read_current;
    use std::process::Command;

    #[test]
    fn normalize_lowercases_dedups_and_drops_short_and_stopwords() {
        let t = normalize_intent("Fix the Pagination pagination off-by-one IN results");
        assert!(t.contains("pagination"));
        assert!(t.contains("fix"));
        assert!(t.contains("off"));
        assert!(t.contains("one"));
        assert!(t.contains("results"));
        assert!(!t.contains("the"));
        assert!(!t.contains("in"));
        assert!(!t.contains("by"));
    }

    #[test]
    fn jaccard_identical_is_one_disjoint_is_zero_and_empty_is_zero() {
        let a = normalize_intent("pagination results off one");
        assert!((jaccard(&a, &a) - 1.0).abs() < 1e-6);
        let b = normalize_intent("database connection pool refactor");
        assert_eq!(jaccard(&a, &b), 0.0);
        let empty = normalize_intent("a is in of to");
        assert_eq!(jaccard(&empty, &a), 0.0);
        assert_eq!(jaccard(&empty, &empty), 0.0);
    }

    #[test]
    fn jaccard_known_partial_overlap() {
        let a = normalize_intent("fix pagination off-by-one in the results list");
        let b = normalize_intent("off-by-one bug in pagination results");
        // a = {fix, pagination, off, one, results, list}; b = {off, one, bug, pagination, results}
        // |∩| = 4 (off, one, pagination, results); |∪| = 7 → 0.5714…
        assert!((jaccard(&a, &b) - 4.0 / 7.0).abs() < 1e-6);
    }

    /// A tiny real repo with a `page` symbol, extracted+resolved into a store.
    fn page_ix() -> (tempfile::TempDir, ObjectStore, Hash, Indexes) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/lib.rs"), b"pub mod results;\n").expect("w");
        std::fs::write(
            repo.join("src/results.rs"),
            b"pub fn page(n: usize) -> usize { n + 1 }\npub fn total() -> usize { 0 }\n",
        )
        .expect("w");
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

    #[test]
    fn deposit_intent_anchor_is_loadable_and_content_addressed() {
        let (tmp, os, _root, _ix) = page_ix();
        let sym = Hash::of(b"results::page");

        let b1 = deposit_intent_anchor(&os, tmp.path(), "fix pagination off-by-one", &[sym])
            .expect("deposit");
        assert_eq!(b1.kind, BeliefKind::IntentAnchor);
        assert_eq!(b1.claim, "fix pagination off-by-one");
        assert_eq!(b1.anchor.symbols, vec![sym]);
        assert_eq!(b1.tier, Tier::LlmAsserted);

        let loaded = crate::belief_log::load_beliefs(&os, tmp.path()).expect("load");
        assert!(loaded.iter().any(|b| b.belief_id == b1.belief_id));

        // Content-addressed: a repeat deposit dedups (same id, one row).
        let b2 = deposit_intent_anchor(&os, tmp.path(), "fix pagination off-by-one", &[sym])
            .expect("deposit again");
        assert_eq!(b1.belief_id, b2.belief_id);
        let loaded2 = crate::belief_log::load_beliefs(&os, tmp.path()).expect("load2");
        assert_eq!(
            loaded2
                .iter()
                .filter(|b| b.belief_id == b1.belief_id)
                .count(),
            1
        );
    }

    /// Build (not persist) an IntentAnchor belief value for `intent`/`sym`.
    fn intent_anchor(intent: &str, sym: Hash) -> Belief {
        let anchor = BeliefAnchor {
            symbols: vec![sym],
            edge: None,
            test: None,
        };
        Belief {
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
        }
    }

    #[test]
    fn locate_surfaces_similar_present_symbol_as_cochange_and_skips_dissimilar_and_missing() {
        let (_tmp, _os, _root, ix) = page_ix();
        let page = *ix
            .by_name
            .get("page")
            .and_then(|v| v.first())
            .expect("page");
        let missing = Hash::of(b"missing::gone");

        let beliefs = vec![
            intent_anchor("fix pagination off-by-one in the results list", page), // similar → surfaced
            intent_anchor("refactor the database connection pool", page), // dissimilar → below floor
            intent_anchor("off-by-one bug in pagination results", missing), // similar but gone
        ];

        let out = locate_by_intent(
            &beliefs,
            &ix,
            "off-by-one bug in pagination results",
            INTENT_RECALL_K,
            INTENT_RECALL_FLOOR,
        );

        assert_eq!(
            out.len(),
            1,
            "only the present, above-floor anchor: {out:?}"
        );
        assert_eq!(out[0].symbol, page);
        assert!(
            out[0].name_path.contains("page"),
            "name_path resolved from the index: {}",
            out[0].name_path
        );
        assert_eq!(out[0].source, AdvisorySource::CoChange, "never authority");
        assert!(out[0].strength >= INTENT_RECALL_FLOOR && out[0].strength <= 1.0);

        // Cold: no beliefs → nothing surfaced.
        assert!(locate_by_intent(
            &[],
            &ix,
            "off-by-one bug in pagination results",
            INTENT_RECALL_K,
            INTENT_RECALL_FLOOR
        )
        .is_empty());
    }
}
