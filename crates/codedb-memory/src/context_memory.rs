//! Advisory-candidate and memory-fragment builders for phase-04.
//!
//! These functions bridge the memory layer (phase-02/03 provenance) into
//! the `context_for_task` pipeline (phase-05) without violating crate
//! layering: `codedb-context` remains free of any `codedb-memory` dependency.
//!
//! # Entry point
//!
//! [`context_for_task_with_memory`] — load advisory candidates + reason
//! fragments from the memory store, inject them into a cloned [`TaskRequest`],
//! and call `codedb_context::context::context_for_task`.

use std::collections::HashSet;

use codedb_context::advisory::{
    AdvisoryCandidate, AdvisorySource, FragKind, FreshnessTag, MemoryFragment,
};
use codedb_context::context::context_for_task;
use codedb_context::packet::{ContextPacket, TaskRequest};
use codedb_query::index::Indexes;
use codedb_store::{Hash, ObjectStore, StoreError};

use codedb_context::beliefs::Tier as BeliefTier;
use codedb_freshness::classify::Freshness;
use codedb_freshness::vector::VersionCoord;

use crate::belief::Tier;
use crate::change_fact::{Constraint, FileOrSymbol};
use crate::edges::Target;
use crate::freshness_bridge::ReasonFreshness;
use crate::lifecycle::{
    belief_freshness, effective_tier, is_killed, serve_decision, survived_changes,
    view_from_indexes, ServeDecision,
};
use crate::queries::co_changed_with::co_changed_with;
use crate::queries::lineage::lineage;
use crate::view::MemoryView;

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Find the representative symbol for a file hash.
///
/// Picks the symbol with the smallest `depth` in `ix.ranges_by_file`,
/// breaking ties by `name_path` ascending then `symbol` hash ascending.
/// Returns `None` if the file has no ranges or no matching symbol fact.
fn representative_symbol_for_file(ix: &Indexes, file_hash: Hash) -> Option<(Hash, String)> {
    let entries = ix.ranges_by_file.get(&file_hash)?;
    let best = entries.iter().min_by(|a, b| {
        a.depth
            .cmp(&b.depth)
            .then_with(|| {
                let na = ix
                    .symbols
                    .get(&a.symbol)
                    .map(|s| s.name_path.as_str())
                    .unwrap_or("");
                let nb = ix
                    .symbols
                    .get(&b.symbol)
                    .map(|s| s.name_path.as_str())
                    .unwrap_or("");
                na.cmp(nb)
            })
            .then_with(|| a.symbol.cmp(&b.symbol))
    })?;
    let sym = ix.symbols.get(&best.symbol)?;
    Some((best.symbol, sym.name_path.clone()))
}

// ---------------------------------------------------------------------------
// build_advisory_candidates
// ---------------------------------------------------------------------------

/// Build advisory candidates from co-change and exact-coupling signals.
///
/// For each seed file: query co-change neighbors and create
/// [`AdvisorySource::CoChange`] candidates.  For each `Applies`
/// `CouplesWith` constraint in the lineage of a seed symbol: create
/// [`AdvisorySource::ExactCoupling`] candidates.
///
/// `k_cc` — maximum co-change neighbours per seed file.
/// `now` — Unix timestamp (seconds); passed through, never called from wall clock.
#[must_use]
pub fn build_advisory_candidates(
    view: &MemoryView,
    ix: &Indexes,
    seed_files: &[Hash],
    seed_symbols: &[Hash],
    k_cc: usize,
    now: i64,
) -> Vec<AdvisoryCandidate> {
    let mut result: Vec<AdvisoryCandidate> = Vec::new();
    let mut seen: HashSet<Hash> = HashSet::new();

    // -- Co-change candidates --
    for &file_hash in seed_files {
        let hits = co_changed_with(view, file_hash, k_cc, now);
        for hit in hits {
            // Resolve the co-changed file to its representative symbol.
            // hit.other is a FILE hash; ix.symbols only contains SYMBOL hashes.
            let (sym_hash, sym_name_path) = match representative_symbol_for_file(ix, hit.other) {
                Some(pair) => pair,
                None => continue,
            };
            if seen.contains(&sym_hash) {
                continue;
            }
            seen.insert(sym_hash);
            let strength = hit.weight.clamp(0.0, 1.0);
            result.push(AdvisoryCandidate {
                symbol: sym_hash,
                name_path: sym_name_path,
                strength,
                source: AdvisorySource::CoChange,
            });
        }
    }

    // -- ExactCoupling candidates (from Applies CouplesWith constraints) --
    for &sym_hash in seed_symbols {
        let entries = lineage(view, sym_hash);
        for entry in entries {
            if entry.freshness != ReasonFreshness::Applies {
                continue;
            }
            let reason = match &entry.reason {
                Some(r) => r,
                None => continue,
            };
            for constraint in &reason.constraints {
                if let Constraint::CouplesWith { other, .. } = constraint {
                    // Resolve to a symbol hash — ix.symbols only contains symbol hashes.
                    let (final_hash, name_path) = match other {
                        FileOrSymbol::Symbol(h) => {
                            let np = ix
                                .symbols
                                .get(h)
                                .map(|s| s.name_path.clone())
                                .unwrap_or_else(|| h.to_string());
                            (*h, np)
                        }
                        FileOrSymbol::File(h) => match representative_symbol_for_file(ix, *h) {
                            Some(pair) => pair,
                            None => continue,
                        },
                    };
                    if seen.contains(&final_hash) {
                        continue;
                    }
                    seen.insert(final_hash);
                    result.push(AdvisoryCandidate {
                        symbol: final_hash,
                        name_path,
                        strength: 1.0,
                        source: AdvisorySource::ExactCoupling,
                    });
                }
            }
        }
    }

    result
}

// ---------------------------------------------------------------------------
// select_memory_fragments
// ---------------------------------------------------------------------------

/// Select and render reason fragments from lineage for the given seed symbols.
///
/// Scoring: `relevance(reason.intent, task_text) × fresh_weight × kind_weight`.
/// - `relevance` = lexical token Jaccard (lowercased, len ≥ 3).
/// - `fresh_weight`: Applies → 1.0, Stale/Unknown → 0.3.
/// - `kind_weight`: Invariant → 1.0, Coupling → 0.7, Intent → 0.4.
///
/// `mem_budget` — token sub-budget for fragments (greedy by score).
/// `now` — Unix timestamp, never wall-clock.
#[must_use]
pub fn select_memory_fragments(
    view: &MemoryView,
    seed_symbols: &[Hash],
    task_text: &str,
    mem_budget: u32,
    _now: i64,
) -> Vec<MemoryFragment> {
    let task_tokens: HashSet<String> = tokenize_lower(task_text).into_iter().collect();

    // Collect candidate fragments with scores.
    let mut candidates: Vec<(f32, MemoryFragment)> = Vec::new();

    for &sym_hash in seed_symbols {
        let entries = lineage(view, sym_hash);
        for entry in entries {
            let reason = match &entry.reason {
                Some(r) => r,
                None => continue,
            };

            let freshness_tag = match entry.freshness {
                ReasonFreshness::Applies => FreshnessTag::Applies,
                ReasonFreshness::Stale => FreshnessTag::Stale,
                ReasonFreshness::Unknown => FreshnessTag::Unknown,
                ReasonFreshness::NoReason => continue,
            };

            let fresh_weight: f32 = if freshness_tag == FreshnessTag::Applies {
                1.0
            } else {
                0.3
            };

            // Helper closure to emit one fragment.
            let change_id_str = entry.change.to_string();
            let mut emit = |text: String, kind: FragKind| {
                let kind_weight: f32 = match kind {
                    FragKind::Invariant => 1.0,
                    FragKind::Coupling => 0.7,
                    FragKind::Intent => 0.4,
                };
                let frag_tokens: HashSet<String> = tokenize_lower(&text).into_iter().collect();
                let relevance = jaccard(&task_tokens, &frag_tokens);
                let score = relevance * fresh_weight * kind_weight;
                let est = (text.len() as u32).div_ceil(4);
                let frag = MemoryFragment {
                    text,
                    source_change: change_id_str.clone(),
                    freshness: freshness_tag.clone(),
                    kind,
                    confidence: codedb_resolve::Confidence::Exact,
                    est_tokens: est,
                    tier: None,
                };
                candidates.push((score, frag));
            };

            // Render intent as a standalone fragment when no constraints exist.
            if reason.constraints.is_empty() {
                let intent_text = if freshness_tag == FreshnessTag::Applies {
                    format!("INTENT: {}", reason.intent)
                } else {
                    format!("(historical, may be outdated) {}", reason.intent)
                };
                emit(intent_text, FragKind::Intent);
            }

            // Render each constraint.
            for constraint in &reason.constraints {
                match constraint {
                    Constraint::Invariant {
                        statement,
                        guard_test,
                    } => {
                        let guard = guard_test
                            .map(|h| format!("; guard: {h}"))
                            .unwrap_or_default();
                        let text = if freshness_tag == FreshnessTag::Applies {
                            format!(
                                "CONSTRAINT (still applies{guard}): {}. {}",
                                reason.intent, statement
                            )
                        } else {
                            format!(
                                "(historical, may be outdated) {}. {statement}",
                                reason.intent
                            )
                        };
                        emit(text, FragKind::Invariant);
                    }
                    Constraint::CouplesWith { other: _, why } => {
                        let text = if freshness_tag == FreshnessTag::Applies {
                            format!("COUPLING (still applies): {}. {why}", reason.intent)
                        } else {
                            format!("(historical, may be outdated) {}. {why}", reason.intent)
                        };
                        emit(text, FragKind::Coupling);
                    }
                    Constraint::Convention { statement } => {
                        let text = if freshness_tag == FreshnessTag::Applies {
                            format!("CONVENTION: {statement}")
                        } else {
                            format!("(historical, may be outdated) {statement}")
                        };
                        emit(text, FragKind::Intent);
                    }
                }
            }
        }
    }

    // Sort by score descending.
    candidates.sort_by(|(sa, _), (sb, _)| sb.partial_cmp(sa).unwrap_or(std::cmp::Ordering::Equal));

    // Greedy fill into mem_budget.
    let mut used: u32 = 0;
    let mut result: Vec<MemoryFragment> = Vec::new();
    for (_, frag) in candidates {
        if used + frag.est_tokens <= mem_budget {
            used += frag.est_tokens;
            result.push(frag);
        }
    }

    result
}

// ---------------------------------------------------------------------------
// select_belief_fragments (fresh-or-silent)
// ---------------------------------------------------------------------------

/// Project a derived trust [`Tier`] into the layer-clean serve-wire copy.
fn to_belief_tier(t: Tier) -> BeliefTier {
    match t {
        Tier::Structure => BeliefTier::Structure,
        Tier::TestVerified => BeliefTier::TestVerified,
        Tier::Corroborated => BeliefTier::Corroborated,
        Tier::LlmAsserted => BeliefTier::LlmAsserted,
    }
}

/// Select belief fragments FRESH-OR-SILENT.
///
/// For each rich change touching a seed symbol (reached via `changed_by`, not the
/// supersession-only `lineage`), re-derive the belief's freshness against the live
/// view and its lifecycle tier, then:
/// - WITHHOLD anything killed or not [`Freshness::Current`] (fail-closed — a stale
///   belief is served silent, never down-weighted);
/// - serve the rest as a [`MemoryFragment`] carrying the derived [`BeliefTier`].
///
/// `ext`/`res` are the extractor/resolver tool coordinates used to build the
/// freshness vectors. `mem_budget` is the token sub-budget (greedy by score, with
/// a deterministic `source_change` tie-break so seed order never leaks).
/// `_now` is carried for signature parity; freshness is content-hash driven, never
/// wall-clock.
#[must_use]
#[allow(clippy::too_many_arguments)]
pub fn select_belief_fragments(
    view: &MemoryView,
    ix: &Indexes,
    seed_symbols: &[Hash],
    task_text: &str,
    ext: VersionCoord,
    res: VersionCoord,
    mem_budget: u32,
    _now: i64,
) -> Vec<MemoryFragment> {
    let live = view_from_indexes(ix);
    let task_tokens: HashSet<String> = tokenize_lower(task_text).into_iter().collect();
    let mut scored: Vec<(f32, MemoryFragment)> = Vec::new();

    for &sym in seed_symbols {
        for owner in view.changes_for_target(&Target::Symbol(sym)) {
            let reason = match &owner.reason {
                Some(r) => r,
                None => continue,
            };
            // Fail-closed gates.
            if is_killed(view, owner) {
                continue;
            }
            let fresh = belief_freshness(&reason.verification, &live, ext.clone(), res.clone());
            let has_test = matches!(
                reason.verification.suite_status,
                crate::change_fact::SuiteStatus::AllGreen
            ) && !reason.verification.tests_passed.is_empty();
            let tier = effective_tier(
                if has_test {
                    Tier::TestVerified
                } else {
                    Tier::LlmAsserted
                },
                survived_changes(view, owner),
                has_test,
            );
            if serve_decision(tier, fresh) == ServeDecision::Withheld {
                continue; // WITHHELD — never served as truth
            }
            debug_assert_eq!(fresh, Freshness::Current);

            let text = format!("BELIEF ({tier:?}): {}", reason.intent);
            let frag_tokens: HashSet<String> = tokenize_lower(&text).into_iter().collect();
            let est = (text.len() as u32).div_ceil(4);
            scored.push((
                jaccard(&task_tokens, &frag_tokens),
                MemoryFragment {
                    text,
                    source_change: owner.change_id.to_string(),
                    freshness: FreshnessTag::Applies, // only Current beliefs reach here
                    kind: FragKind::Intent,
                    confidence: codedb_resolve::Confidence::Exact,
                    est_tokens: est,
                    tier: Some(to_belief_tier(tier)),
                },
            ));
        }
    }

    // Score descending, deterministic `source_change` tie-break (no seed-order leak).
    scored.sort_by(|(a_s, a_f), (b_s, b_f)| {
        b_s.partial_cmp(a_s)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a_f.source_change.cmp(&b_f.source_change))
    });
    let mut used = 0u32;
    let mut out = Vec::new();
    for (_, f) in scored {
        if used + f.est_tokens <= mem_budget {
            used += f.est_tokens;
            out.push(f);
        }
    }
    out
}

// ---------------------------------------------------------------------------
// context_for_task_with_memory
// ---------------------------------------------------------------------------

/// Build a context packet with memory augmentation.
///
/// Resolves seed symbols → files, builds advisory candidates and memory fragments
/// from the memory store, then calls [`context_for_task`] with the augmented
/// request.
///
/// `now` — Unix timestamp (seconds), never wall-clock.
///
/// # Errors
///
/// Returns [`StoreError`] if the structural store cannot be read.
pub fn context_for_task_with_memory(
    os: &ObjectStore,
    root: Hash,
    base_req: &TaskRequest,
    view: &MemoryView,
    mem_budget: u32,
    k_cc: usize,
    now: i64,
) -> Result<ContextPacket, StoreError> {
    let ix = Indexes::build(os, root)?;
    let (seed_symbols, seed_files) = resolve_seeds(&ix, base_req);

    let advisory = build_advisory_candidates(view, &ix, &seed_files, &seed_symbols, k_cc, now);
    let fragments = select_memory_fragments(view, &seed_symbols, &base_req.text, mem_budget, now);

    // Clone and augment the request.
    let augmented_req = TaskRequest {
        text: base_req.text.clone(),
        cursor: base_req.cursor.clone(),
        explicit_symbols: base_req.explicit_symbols.clone(),
        token_budget: base_req.token_budget,
        confidence_floor: base_req.confidence_floor,
        memory_budget: Some(mem_budget),
        advisory_candidates: advisory,
        memory_fragments: fragments,
        reclaim_mem: base_req.reclaim_mem,
        want_frontier: base_req.want_frontier,
        beliefs: base_req.beliefs.clone(),
        proposed_change: base_req.proposed_change.clone(),
    };

    context_for_task(os, root, &augmented_req)
}

/// Resolve `explicit_symbols` → (seed symbol hashes, seed file hashes).
///
/// Behaviour-identical to the inline block that previously lived in
/// [`context_for_task_with_memory`]; extracted so the fresh-or-silent belief
/// entry point resolves seeds the same way. Both output vectors are sorted so
/// the resolution is deterministic (no `HashSet` iteration order leaks).
fn resolve_seeds(ix: &Indexes, req: &TaskRequest) -> (Vec<Hash>, Vec<Hash>) {
    let mut seed_symbols: Vec<Hash> = req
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
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    seed_symbols.sort_unstable();

    let mut seed_files: Vec<Hash> = seed_symbols
        .iter()
        .filter_map(|sym| ix.symbols.get(sym).map(|s| s.file))
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    seed_files.sort_unstable();

    (seed_symbols, seed_files)
}

// ---------------------------------------------------------------------------
// context_for_task_with_belief_fragments (fresh-or-silent belief serving)
// ---------------------------------------------------------------------------

/// Like [`context_for_task_with_memory`] but ALSO injects fresh-or-silent belief
/// fragments derived from anchored change reasons ([`select_belief_fragments`]).
///
/// The legacy co-change / reason fragments are unchanged; belief fragments are
/// appended and WITHHELD when stale (fail-closed, never down-weighted). When the
/// view carries no rich belief facts this is byte-identical to
/// [`context_for_task_with_memory`].
///
/// `ext`/`res` are the extractor/resolver tool coordinates used to re-derive
/// freshness. `now` is a Unix timestamp (seconds), never wall-clock.
///
/// # Errors
/// Returns [`StoreError`] if the structural store cannot be read.
#[allow(clippy::too_many_arguments)]
pub fn context_for_task_with_belief_fragments(
    os: &ObjectStore,
    root: Hash,
    base_req: &TaskRequest,
    view: &MemoryView,
    mem_budget: u32,
    k_cc: usize,
    ext: VersionCoord,
    res: VersionCoord,
    now: i64,
) -> Result<ContextPacket, StoreError> {
    let ix = Indexes::build(os, root)?;
    let (seed_symbols, seed_files) = resolve_seeds(&ix, base_req);
    let advisory = build_advisory_candidates(view, &ix, &seed_files, &seed_symbols, k_cc, now);
    let mut fragments =
        select_memory_fragments(view, &seed_symbols, &base_req.text, mem_budget, now);
    fragments.extend(select_belief_fragments(
        view,
        &ix,
        &seed_symbols,
        &base_req.text,
        ext,
        res,
        mem_budget,
        now,
    ));

    let augmented_req = TaskRequest {
        memory_budget: Some(mem_budget),
        advisory_candidates: advisory,
        memory_fragments: fragments,
        ..base_req.clone()
    };
    context_for_task(os, root, &augmented_req)
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// Tokenize text into lowercased tokens of length ≥ 3.
fn tokenize_lower(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|t| t.len() >= 3)
        .map(|t| t.to_lowercase())
        .collect()
}

/// Lexical token Jaccard similarity.
fn jaccard(a: &HashSet<String>, b: &HashSet<String>) -> f32 {
    if a.is_empty() && b.is_empty() {
        return 0.0;
    }
    let intersection = a.intersection(b).count();
    let union = a.union(b).count();
    if union == 0 {
        0.0
    } else {
        intersection as f32 / union as f32
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_context::advisory::FreshnessTag;
    use codedb_context::context::context_for_task;
    use codedb_context::packet::TaskRequest;
    use codedb_extract::extract_commit;
    use codedb_query::index::Indexes;
    use codedb_resolve::{resolve_snapshot, Confidence, ResolveOpts};
    use codedb_store::{read_current, ObjectStore};
    use std::path::Path;
    use std::process::Command;

    use crate::change_fact::{
        AnchorStamp, ChangeFact, Constraint, FileChange, FileOp, Provenance, Reason, SuiteStatus,
        SymbolChange, SymbolChangeKind, Verification,
    };
    use crate::change_graph::{build_change_graph, persist_change_graph};
    use crate::store_log::append_change;
    use crate::view::load_memory_view;

    fn git(repo: &std::path::Path, args: &[&str]) {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .status()
                .expect("git")
                .success(),
            "git {args:?} failed"
        );
    }

    /// Append a fact + rebuild and reload the memory view.
    fn append_and_reload(mem_store: &Path, os: &ObjectStore, fact: &ChangeFact) -> MemoryView {
        append_change(os, mem_store, fact).expect("append_change");
        let graph = build_change_graph(os, mem_store).expect("build_change_graph");
        persist_change_graph(mem_store, &graph).expect("persist_change_graph");
        load_memory_view(os, mem_store).expect("load_memory_view")
    }

    /// Two-file code fixture + a co-change memory event between the two files.
    ///
    /// `src/sql_keys.rs` and `src/record.rs` are recorded as co-changing.
    fn build_fixture() -> (
        tempfile::TempDir,
        ObjectStore,        // structural store
        Hash,               // snapshot root
        ObjectStore,        // memory store
        std::path::PathBuf, // mem_store_path
        MemoryView,
    ) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");
        let mem_store_path = tmp.path().join("mem_store");

        std::fs::create_dir_all(repo.join("src")).expect("mkdir src");

        std::fs::write(
            repo.join("src/sql_keys.rs"),
            b"pub fn sql_keys() -> Vec<String> { vec![] }\n",
        )
        .expect("write sql_keys.rs");

        std::fs::write(repo.join("src/record.rs"), b"pub fn record() {}\n")
            .expect("write record.rs");

        std::fs::write(
            repo.join("src/lib.rs"),
            b"pub mod sql_keys;\npub mod record;\n",
        )
        .expect("write lib.rs");

        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@e.com"]);
        git(&repo, &["config", "user.name", "T"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(
            &store,
            ResolveOpts {
                strict: false,
                test_depth: 2,
            },
        )
        .expect("resolve");

        let root = read_current(&store).expect("read_current");
        let os = ObjectStore::open(&store).expect("open store");

        let ix = Indexes::build(&os, root).expect("build indexes");

        let sql_keys_file_hash = ix
            .path_to_file
            .get("src/sql_keys.rs")
            .copied()
            .unwrap_or_else(|| Hash::of(b"src/sql_keys.rs"));
        let record_file_hash = ix
            .path_to_file
            .get("src/record.rs")
            .copied()
            .unwrap_or_else(|| Hash::of(b"src/record.rs"));

        let mem_os = ObjectStore::open(&mem_store_path).expect("open mem store");

        // Build a diff blob.
        let diff_blob_bytes = b"fake-diff-cochange";
        let diff_blob = mem_os.put(diff_blob_bytes).expect("put diff");

        let files = vec![
            FileChange {
                file: sql_keys_file_hash,
                path: "src/sql_keys.rs".into(),
                op: FileOp::Modified,
                hunks: vec![],
                churn: 1,
            },
            FileChange {
                file: record_file_hash,
                path: "src/record.rs".into(),
                op: FileOp::Modified,
                hunks: vec![],
                churn: 1,
            },
        ];

        let change_id = ChangeFact::compute_change_id(&[], &None, &root, &files, &[], &diff_blob);

        let fact = ChangeFact {
            change_id,
            parents: vec![],
            commit: None,
            at: 1000,
            seq: 0,
            files,
            symbols: vec![],
            diff_blob,
            input_version: root,
            reason: None,
            provenance: Provenance::Observed,
        };

        let view = append_and_reload(&mem_store_path, &mem_os, &fact);

        (tmp, os, root, mem_os, mem_store_path, view)
    }

    // -----------------------------------------------------------------------
    // Test 1: build_advisory_candidates includes co-changed file
    // -----------------------------------------------------------------------

    #[test]
    fn cochange_advisory_included_for_seed_file() {
        let (_tmp, os, root, _mem_os, _mem_store_path, view) = build_fixture();

        let ix = Indexes::build(&os, root).expect("build indexes");

        let sql_keys_hash = ix
            .path_to_file
            .get("src/sql_keys.rs")
            .copied()
            .unwrap_or_else(|| Hash::of(b"src/sql_keys.rs"));
        let record_file_hash = ix
            .path_to_file
            .get("src/record.rs")
            .copied()
            .unwrap_or_else(|| Hash::of(b"src/record.rs"));

        let advisory = build_advisory_candidates(&view, &ix, &[sql_keys_hash], &[], 10, 2000);

        // After fix: advisory.symbol is the representative SYMBOL hash for record.rs.
        // Check that a CoChange advisory resolves to a symbol whose file is record.rs.
        let has_record_sym = advisory.iter().any(|a| {
            a.source == AdvisorySource::CoChange
                && ix
                    .symbols
                    .get(&a.symbol)
                    .map(|s| s.file == record_file_hash)
                    .unwrap_or(false)
        });
        assert!(
            has_record_sym,
            "a symbol from record.rs must appear as CoChange advisory; got: {:?}",
            advisory.iter().map(|a| &a.name_path).collect::<Vec<_>>()
        );
    }

    // -----------------------------------------------------------------------
    // Test 2: empty seed files → no co-change advisory
    // -----------------------------------------------------------------------

    #[test]
    fn no_seed_files_produces_no_cochange_advisory() {
        let (_tmp, os, root, _mem_os, _mem_store_path, view) = build_fixture();

        let ix = Indexes::build(&os, root).expect("build indexes");
        let record_hash = ix
            .path_to_file
            .get("src/record.rs")
            .copied()
            .unwrap_or_else(|| Hash::of(b"src/record.rs"));

        // No seed files → no co-change candidates.
        let advisory = build_advisory_candidates(&view, &ix, &[], &[], 10, 2000);
        let has_record = advisory.iter().any(|a| a.symbol == record_hash);
        assert!(
            !has_record,
            "record.rs must NOT appear when no seed files provided; got: {:?}",
            advisory.iter().map(|a| &a.name_path).collect::<Vec<_>>()
        );
    }

    // -----------------------------------------------------------------------
    // Test 3: Stale fragments render as "(historical, may be outdated)"
    // -----------------------------------------------------------------------

    #[test]
    fn stale_freshness_renders_as_historical() {
        let tmp = tempfile::tempdir().expect("tempdir");
        let mem_store_path = tmp.path().join("mem_store");
        let mem_os = ObjectStore::open(&mem_store_path).expect("open mem store");

        let sym_hash = Hash::of(b"test-symbol");

        // fact_1: baseline Added (no reason) — creates the initial ChangedBy entry.
        let diff_1 = mem_os.put(b"diff-stale-1").expect("put diff 1");
        let symbols_1 = vec![SymbolChange {
            symbol: sym_hash,
            name_path: "test::symbol".into(),
            kind: SymbolChangeKind::Added,
            confidence: Confidence::Exact,
        }];
        let change_1 =
            ChangeFact::compute_change_id(&[], &None, &Hash::of(b"v0"), &[], &symbols_1, &diff_1);
        let fact_1 = ChangeFact {
            change_id: change_1,
            parents: vec![],
            commit: None,
            at: 100,
            seq: 0,
            files: vec![],
            symbols: symbols_1,
            diff_blob: diff_1,
            input_version: Hash::of(b"v0"),
            reason: None,
            provenance: Provenance::Observed,
        };
        append_change(&mem_os, &mem_store_path, &fact_1).expect("append_change 1");

        // fact_2: SignatureModified WITH Invariant reason — will become Stale once fact_3 supersedes it.
        let diff_2 = mem_os.put(b"diff-stale-2").expect("put diff 2");
        let symbols_2 = vec![SymbolChange {
            symbol: sym_hash,
            name_path: "test::symbol".into(),
            kind: SymbolChangeKind::SignatureModified,
            confidence: Confidence::Exact,
        }];
        let change_2 = ChangeFact::compute_change_id(
            &[change_1],
            &None,
            &Hash::of(b"v1"),
            &[],
            &symbols_2,
            &diff_2,
        );
        let fact_2 = ChangeFact {
            change_id: change_2,
            parents: vec![change_1],
            commit: None,
            at: 200,
            seq: 1,
            files: vec![],
            symbols: symbols_2,
            diff_blob: diff_2,
            input_version: Hash::of(b"v1"),
            reason: Some(Reason {
                intent: "original intent".into(),
                constraints: vec![Constraint::Invariant {
                    statement: "must be <= 64 KiB".into(),
                    guard_test: None,
                }],
                verification: Verification {
                    tests_passed: vec![],
                    suite_status: SuiteStatus::NotRun,
                    anchors_at_verify: vec![],
                },
            }),
            provenance: Provenance::Observed,
        };
        append_change(&mem_os, &mem_store_path, &fact_2).expect("append_change 2");

        // fact_3: SignatureModified, no reason — supersedes fact_2, making fact_2's reason Stale.
        let diff_3 = mem_os.put(b"diff-stale-3").expect("put diff 3");
        let symbols_3 = vec![SymbolChange {
            symbol: sym_hash,
            name_path: "test::symbol".into(),
            kind: SymbolChangeKind::SignatureModified,
            confidence: Confidence::Exact,
        }];
        let change_3 = ChangeFact::compute_change_id(
            &[change_2],
            &None,
            &Hash::of(b"v2"),
            &[],
            &symbols_3,
            &diff_3,
        );
        let fact_3 = ChangeFact {
            change_id: change_3,
            parents: vec![change_2],
            commit: None,
            at: 300,
            seq: 2,
            files: vec![],
            symbols: symbols_3,
            diff_blob: diff_3,
            input_version: Hash::of(b"v2"),
            reason: None,
            provenance: Provenance::Observed,
        };
        let view = append_and_reload(&mem_store_path, &mem_os, &fact_3);

        let frags = select_memory_fragments(&view, &[sym_hash], "invariant buffer", 10000, 400);

        // Non-vacuous assertion: at least one Stale fragment must exist.
        let stale_frag = frags.iter().find(|f| f.freshness == FreshnessTag::Stale);
        assert!(
            stale_frag.is_some(),
            "there must be a Stale fragment; got frags: {:?}",
            frags
                .iter()
                .map(|f| (f.freshness.clone(), f.text.as_str()))
                .collect::<Vec<_>>()
        );
        let frag = stale_frag.unwrap();
        assert!(
            frag.text.starts_with("(historical"),
            "stale fragment must start with '(historical': {}",
            frag.text
        );
    }

    // -----------------------------------------------------------------------
    // Test 4: e2e — co-change advisory reaches packet.items with memory path
    // -----------------------------------------------------------------------

    #[test]
    fn cochange_symbol_reaches_packet_with_memory_but_not_without() {
        let (_tmp, os, root, _mem_os, _mem_store_path, view) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");
        let sql_keys_file_hash = ix
            .path_to_file
            .get("src/sql_keys.rs")
            .copied()
            .unwrap_or_else(|| Hash::of(b"src/sql_keys.rs"));

        let req = TaskRequest {
            text: "update record serialization".into(),
            cursor: None,
            explicit_symbols: vec!["record".into()],
            token_budget: 4000,
            confidence_floor: Confidence::Unknown,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        };

        // v1 path: no advisory → sql_keys symbols not reachable from record.
        let v1_packet = context_for_task(&os, root, &req).expect("context_for_task");
        let v1_has_sql = v1_packet.items.iter().any(|item| {
            ix.symbols
                .get(&item.symbol)
                .map(|s| s.file == sql_keys_file_hash)
                .unwrap_or(false)
        });
        assert!(!v1_has_sql, "v1 path must NOT include any sql_keys symbol");

        // memory path: sql_keys reachable via CoChange advisory → representative symbol.
        let mem_packet = context_for_task_with_memory(&os, root, &req, &view, 200, 10, 2000)
            .expect("context_for_task_with_memory");
        let mem_has_sql = mem_packet.items.iter().any(|item| {
            ix.symbols
                .get(&item.symbol)
                .map(|s| s.file == sql_keys_file_hash)
                .unwrap_or(false)
        });
        assert!(
            mem_has_sql,
            "memory path must include a sql_keys symbol via CoChange advisory; items: {:?}",
            mem_packet
                .items
                .iter()
                .map(|i| i.name_path.as_str())
                .collect::<Vec<_>>()
        );
    }

    // -----------------------------------------------------------------------
    // Test 5: Applies Invariant with guard_test reaches packet.memory
    // -----------------------------------------------------------------------

    #[test]
    fn applies_invariant_perf_cap_reaches_packet_memory() {
        let (_tmp, os, root, mem_os, mem_store_path, _base_view) = build_fixture();

        let ix = Indexes::build(&os, root).expect("build indexes");
        let record_sym_hash = *ix
            .by_name
            .get("record")
            .and_then(|v| v.first())
            .expect("record must exist in structural index");

        let guard_hash = Hash::of(b"test-guard-record-invariant");

        // fact_1: record Added, no reason (creates prior for supersession chain).
        let diff_1 = mem_os.put(b"diff-perf-1").expect("put diff 1");
        let symbols_1 = vec![SymbolChange {
            symbol: record_sym_hash,
            name_path: "record".into(),
            kind: SymbolChangeKind::Added,
            confidence: Confidence::Exact,
        }];
        let change_1 = ChangeFact::compute_change_id(
            &[],
            &None,
            &Hash::of(b"v0-perf"),
            &[],
            &symbols_1,
            &diff_1,
        );
        let fact_1 = ChangeFact {
            change_id: change_1,
            parents: vec![],
            commit: None,
            at: 1000,
            seq: 0,
            files: vec![],
            symbols: symbols_1,
            diff_blob: diff_1,
            input_version: Hash::of(b"v0-perf"),
            reason: None,
            provenance: Provenance::Observed,
        };
        append_change(&mem_os, &mem_store_path, &fact_1).expect("append fact 1");

        // fact_2: record SignatureModified + guard_hash Added, Applies Invariant with guard_test.
        // Including guard_hash in symbols creates a ChangedBy entry so reason_still_applies
        // finds guard_hash's presence and returns Applies (not Unknown).
        let diff_2 = mem_os.put(b"diff-perf-2").expect("put diff 2");
        let symbols_2 = vec![
            SymbolChange {
                symbol: record_sym_hash,
                name_path: "record".into(),
                kind: SymbolChangeKind::SignatureModified,
                confidence: Confidence::Exact,
            },
            SymbolChange {
                symbol: guard_hash,
                name_path: "test_record_invariant".into(),
                kind: SymbolChangeKind::Added,
                confidence: Confidence::Exact,
            },
        ];
        let change_2 = ChangeFact::compute_change_id(
            &[change_1],
            &None,
            &Hash::of(b"v1-perf"),
            &[],
            &symbols_2,
            &diff_2,
        );
        let fact_2 = ChangeFact {
            change_id: change_2,
            parents: vec![change_1],
            commit: None,
            at: 2000,
            seq: 1,
            files: vec![],
            symbols: symbols_2,
            diff_blob: diff_2,
            input_version: Hash::of(b"v1-perf"),
            reason: Some(Reason {
                intent: "maintain record format".into(),
                constraints: vec![Constraint::Invariant {
                    statement: "size must be stable".into(),
                    guard_test: Some(guard_hash),
                }],
                verification: Verification {
                    tests_passed: vec![],
                    suite_status: SuiteStatus::NotRun,
                    anchors_at_verify: vec![],
                },
            }),
            provenance: Provenance::Observed,
        };
        let view = append_and_reload(&mem_store_path, &mem_os, &fact_2);

        let req = TaskRequest {
            text: "update record serialization".into(),
            cursor: None,
            explicit_symbols: vec!["record".into()],
            token_budget: 4000,
            confidence_floor: Confidence::Unknown,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        };

        let packet = context_for_task_with_memory(&os, root, &req, &view, 500, 10, 3000)
            .expect("context_for_task_with_memory");

        assert!(
            !packet.memory.is_empty(),
            "packet.memory must contain the Applies Invariant fragment"
        );
        let inv_frag = packet
            .memory
            .iter()
            .find(|f| f.text.contains("CONSTRAINT (still applies"));
        assert!(
            inv_frag.is_some(),
            "must find 'CONSTRAINT (still applies' fragment; got: {:?}",
            packet
                .memory
                .iter()
                .map(|f| f.text.as_str())
                .collect::<Vec<_>>()
        );
        let frag = inv_frag.unwrap();
        assert!(
            frag.text.contains(&guard_hash.to_string()),
            "fragment must reference guard_hash {}; got: {}",
            guard_hash,
            frag.text
        );
    }

    // -----------------------------------------------------------------------
    // Task 9: fresh-or-silent belief serving — WITHHOLD stale, tag tier
    // -----------------------------------------------------------------------

    fn tool_coord() -> VersionCoord {
        VersionCoord::Tool {
            semver: "1.0.0".into(),
            commit: "c".into(),
        }
    }

    /// Build a rich `ChangeFact` anchored to `sym` whose reason stamps
    /// `anchor_path` at `stamp` (so freshness re-derives against the live blob).
    fn belief_fact(
        sym: Hash,
        intent: &str,
        anchor_path: &str,
        stamp: Hash,
        commit: &str,
        seq: u64,
    ) -> ChangeFact {
        let diff_blob = Hash::of(commit.as_bytes());
        let files = vec![FileChange {
            file: Hash::of(anchor_path.as_bytes()),
            path: anchor_path.into(),
            op: FileOp::Modified,
            hunks: vec![],
            churn: 0,
        }];
        let symbols = vec![SymbolChange {
            symbol: sym,
            name_path: "crate::record".into(),
            kind: SymbolChangeKind::SignatureModified,
            confidence: Confidence::Exact,
        }];
        let change_id = ChangeFact::compute_change_id(
            &[],
            &Some(commit.to_owned()),
            &Hash::of(b"v"),
            &files,
            &symbols,
            &diff_blob,
        );
        ChangeFact {
            change_id,
            parents: vec![],
            commit: Some(commit.to_owned()),
            at: seq as i64,
            seq,
            files,
            symbols,
            diff_blob,
            input_version: Hash::of(b"v"),
            reason: Some(Reason {
                intent: intent.into(),
                constraints: vec![],
                verification: Verification {
                    tests_passed: vec![],
                    suite_status: SuiteStatus::AllGreen,
                    anchors_at_verify: vec![AnchorStamp {
                        path: anchor_path.into(),
                        content_hash: stamp,
                    }],
                },
            }),
            provenance: Provenance::Observed,
        }
    }

    #[test]
    fn fresh_belief_is_served_stale_belief_is_withheld() {
        let (_tmp, os, root, mem_os, mem_store_path, _base) = build_fixture();
        let ix = Indexes::build(&os, root).expect("ix");
        // Resolve UNAMBIGUOUSLY: `record` names BOTH `pub fn record()` (in
        // src/record.rs) and `pub mod record;` (in src/lib.rs), so
        // `by_name["record"]` holds two symbols in HashMap-unstable order.
        // Picking `.first()` is order-dependent and would sometimes bind the
        // module (whose file is src/lib.rs), making `fresh_blob` mismatch the
        // stamp keyed to "src/record.rs" and non-deterministically withhold the
        // fresh belief. Select the symbol that lives in src/record.rs so the
        // kill-metric is deterministic (no HashMap order leaking).
        let record_file = *ix
            .path_to_file
            .get("src/record.rs")
            .expect("src/record.rs file id");
        let record_sym = *ix
            .by_name
            .get("record")
            .expect("record sym")
            .iter()
            .find(|s| ix.symbols.get(s).map(|sf| sf.file) == Some(record_file))
            .expect("record sym in src/record.rs");
        let fresh_blob = ix.files.get(&record_file).expect("ff").blob;

        // FRESH belief: stamp == current blob of src/record.rs.
        let fresh = belief_fact(
            record_sym,
            "keep record stable",
            "src/record.rs",
            fresh_blob,
            "c-fresh",
            1,
        );
        // STALE belief: same anchor path, mismatching stamp → belief_freshness != Current.
        let stale = belief_fact(
            record_sym,
            "old record shape",
            "src/record.rs",
            Hash::of(b"OLD"),
            "c-stale",
            2,
        );

        // Two DISTINCT facts (distinct commit strings ⇒ distinct change_ids, since
        // change_id excludes reason). append_and_reload rebuilds the change graph so
        // changes_for_target(Symbol(record_sym)) reaches BOTH.
        append_and_reload(&mem_store_path, &mem_os, &fresh);
        let view = append_and_reload(&mem_store_path, &mem_os, &stale);

        let frags = select_belief_fragments(
            &view,
            &ix,
            &[record_sym],
            "update record serialization",
            tool_coord(),
            tool_coord(),
            4000,
            3000,
        );

        assert!(
            frags
                .iter()
                .any(|f| f.text.contains("keep record stable") && f.tier.is_some()),
            "fresh belief must be served with a tier; got {:?}",
            frags.iter().map(|f| f.text.as_str()).collect::<Vec<_>>()
        );
        assert!(
            !frags.iter().any(|f| f.text.contains("old record shape")),
            "STALE belief must be WITHHELD (not rendered as historical)"
        );
    }

    #[test]
    fn beliefs_entry_is_byte_identical_to_memory_entry_when_no_rich_facts() {
        // build_fixture's MemoryView carries only observed co-change facts
        // (reason = None), so select_belief_fragments yields nothing → the two
        // entry points must agree byte-for-byte.
        let (_tmp, os, root, _mem_os, _mem_store_path, base_view) = build_fixture();
        let req = TaskRequest {
            text: "record".into(),
            cursor: None,
            explicit_symbols: vec!["record".into()],
            token_budget: 4000,
            confidence_floor: Confidence::Unknown,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        };
        let a = context_for_task_with_memory(&os, root, &req, &base_view, 600, 8, 0).expect("mem");
        let b = context_for_task_with_belief_fragments(
            &os,
            root,
            &req,
            &base_view,
            600,
            8,
            tool_coord(),
            tool_coord(),
            0,
        )
        .expect("beliefs");
        assert_eq!(
            serde_json::to_string(&a).expect("a"),
            serde_json::to_string(&b).expect("b"),
            "with no rich belief facts, the beliefs entry must be byte-identical to the memory entry"
        );
    }
}
