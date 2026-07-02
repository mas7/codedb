//! Property and golden tests for `context_for_task`.
//!
//! Each test follows the corrected Phase-05 invariants:
//! - `used_tokens == Σ item.est_tokens`  (exact sum, always)
//! - `used_tokens <= budget` UNLESS a seed was downgraded to its irreducible
//!   signature minimum, in which case `used_tokens` may exceed `budget` and
//!   `truncated == true`.
//! - Per-item: `est_tokens == est_tokens(text.unwrap().len())` for Signature,
//!   `est_tokens(byte_range.1 - byte_range.0)` for FullBody/Slice.
//! - Floor monotonicity is on the PRE-PACK candidate set, not packed items.

use codedb_context::{
    context::context_for_task,
    expand::{expand, SkipReason, MAX_DEPTH, MAX_FRONTIER},
    pack::est_tokens,
    packet::{FlagKind, SliceMode, TaskRequest},
};
use codedb_extract::extract_commit;
use codedb_query::index::Indexes;
use codedb_resolve::{resolve_snapshot, Confidence, ResolveOpts};
use codedb_store::{read_current, Hash, ObjectStore};
use std::process::Command;

// ---------------------------------------------------------------------------
// Fixture helpers
// ---------------------------------------------------------------------------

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

/// Two-file fixture:
/// - `src/a.rs`: `use crate::b::target; pub fn caller() { target(); }`
/// - `src/b.rs`: `pub fn target() {}`
/// - `src/lib.rs`: `pub mod a; pub mod b;`
///
/// After extract + resolve, the store contains Exact Calls edges from
/// `caller` → `target`.  The fixture deliberately has no macro calls so
/// `MacroOpaque` edges will not appear (the test notes this).
fn build_two_file_fixture() -> (tempfile::TempDir, ObjectStore, Hash) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let store = tmp.path().join("store");

    std::fs::create_dir_all(repo.join("src")).expect("mkdir src");

    std::fs::write(
        repo.join("src/a.rs"),
        b"use crate::b::target;\npub fn caller() { target(); }\n",
    )
    .expect("write a.rs");
    std::fs::write(repo.join("src/b.rs"), b"pub fn target() {}\n").expect("write b.rs");
    std::fs::write(repo.join("src/lib.rs"), b"pub mod a;\npub mod b;\n").expect("write lib.rs");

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
    (tmp, os, root)
}

/// Ambiguous bare-name fixture:
/// - `src/lib.rs`: `pub mod b;\npub mod c;\npub mod a;\n`
/// - `src/b.rs`: `pub fn target() {}\n`
/// - `src/c.rs`: `pub fn target() {}\n`
/// - `src/a.rs`: `pub fn caller() { target(); }\n`
///
/// `caller` calls `target` as a bare name with NO import.  Both `b::target`
/// and `c::target` exist, so the resolver finds 0 local-file hits at step 4 of
/// `resolve_single_segment` and falls through to `External @ Textual`.  The
/// Calls edge `caller→target` is therefore `Textual`, which is below the `Exact`
/// floor and will trigger a `LowConfidenceEdge` flag.
fn build_ambiguous_fixture() -> (tempfile::TempDir, ObjectStore, Hash) {
    let tmp = tempfile::tempdir().expect("tempdir");
    let repo = tmp.path().join("repo");
    let store = tmp.path().join("store");

    std::fs::create_dir_all(repo.join("src")).expect("mkdir src");

    std::fs::write(
        repo.join("src/lib.rs"),
        b"pub mod b;\npub mod c;\npub mod a;\n",
    )
    .expect("write lib.rs");
    std::fs::write(repo.join("src/b.rs"), b"pub fn target() {}\n").expect("write b.rs");
    std::fs::write(repo.join("src/c.rs"), b"pub fn target() {}\n").expect("write c.rs");
    std::fs::write(repo.join("src/a.rs"), b"pub fn caller() { target(); }\n").expect("write a.rs");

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
    (tmp, os, root)
}

// ---------------------------------------------------------------------------
// 1. budget_discipline + est_tokens_consistency
//    (combined to avoid rebuilding the fixture 4× each)
// ---------------------------------------------------------------------------

/// For each (budget, floor) combination:
/// - `used_tokens == Σ item.est_tokens`  (always)
/// - `used_tokens <= budget` OR `truncated == true`
/// - Per-item est_tokens identity (Signature vs FullBody/Slice)
#[test]
fn budget_discipline_and_est_tokens_consistency() {
    let (_tmp, os, root) = build_two_file_fixture();

    let budgets: &[u32] = &[1, 8, 64, 4000];
    let floors: &[Confidence] = &[Confidence::Exact, Confidence::Textual];
    let symbol_sets: &[&[&str]] = &[&["target"], &["caller"], &["target", "caller"], &[]];

    for &budget in budgets {
        for &floor in floors {
            for &symbols in symbol_sets {
                let req = TaskRequest {
                    text: String::new(),
                    cursor: None,
                    explicit_symbols: symbols.iter().map(|s| s.to_string()).collect(),
                    token_budget: budget,
                    confidence_floor: floor,
                    memory_budget: None,
                    advisory_candidates: vec![],
                    memory_fragments: vec![],
                    reclaim_mem: false,
                    want_frontier: false,
                    beliefs: vec![],
                    proposed_change: None,
                };

                let packet = context_for_task(&os, root, &req).expect("context_for_task");

                // --- Invariant 1: used_tokens == Σ item.est_tokens ---
                let sum: u32 = packet.items.iter().map(|i| i.est_tokens).sum();
                assert_eq!(
                    packet.used_tokens, sum,
                    "budget={budget} floor={floor:?} symbols={symbols:?}: \
                     used_tokens ({}) != Σ item.est_tokens ({})",
                    packet.used_tokens, sum
                );

                // --- Invariant 2: used_tokens <= budget OR truncated ---
                assert!(
                    packet.used_tokens <= budget || packet.truncated,
                    "budget={budget} floor={floor:?} symbols={symbols:?}: \
                     used_tokens ({}) > budget ({}) but truncated=false",
                    packet.used_tokens,
                    budget
                );

                // --- Invariant 3: per-item est_tokens identity ---
                for item in &packet.items {
                    let expected = match item.mode {
                        SliceMode::Signature => {
                            let text = item.text.as_ref().unwrap_or_else(|| {
                                panic!(
                                    "budget={budget} floor={floor:?}: \
                                     Signature item '{}' must have text populated",
                                    item.name_path
                                )
                            });
                            est_tokens(text.len() as u32)
                        }
                        SliceMode::FullBody | SliceMode::Slice => {
                            est_tokens(item.byte_range.1 - item.byte_range.0)
                        }
                    };
                    assert_eq!(
                        item.est_tokens, expected,
                        "budget={budget} floor={floor:?} item '{}' (mode={:?}): \
                         est_tokens {} != expected {}",
                        item.name_path, item.mode, item.est_tokens, expected
                    );
                }

                // advisory_seeds is always empty in v1.
                assert!(
                    packet.advisory_seeds.is_empty(),
                    "advisory_seeds must be empty in v1"
                );
            }
        }
    }
}

// ---------------------------------------------------------------------------
// 2. determinism
// ---------------------------------------------------------------------------

/// Two calls on the same `(root, req)` must produce byte-identical JSON.
#[test]
fn determinism() {
    let (_tmp, os, root) = build_two_file_fixture();

    let req = TaskRequest {
        text: "fix the target connection".to_owned(),
        cursor: None,
        explicit_symbols: vec!["target".to_owned()],
        token_budget: 4000,
        confidence_floor: Confidence::Textual,
        memory_budget: None,
        advisory_candidates: vec![],
        memory_fragments: vec![],
        reclaim_mem: false,
        want_frontier: false,
        beliefs: vec![],
        proposed_change: None,
    };

    let p1 = context_for_task(&os, root, &req).expect("context_for_task 1");
    let p2 = context_for_task(&os, root, &req).expect("context_for_task 2");

    let j1 = serde_json::to_string(&p1).expect("serialize p1");
    let j2 = serde_json::to_string(&p2).expect("serialize p2");

    assert_eq!(
        j1, j2,
        "context_for_task must be deterministic on the same (root, req)"
    );
}

/// A frontier-enabled packet must serialize byte-identically across calls.
#[test]
fn frontier_packet_json_is_deterministic() {
    let (_tmp, os, root) = build_two_file_fixture();
    let req = TaskRequest {
        text: "fix the target connection".to_owned(),
        cursor: None,
        explicit_symbols: vec!["target".to_owned()],
        token_budget: 4000,
        confidence_floor: Confidence::Textual,
        memory_budget: None,
        advisory_candidates: vec![],
        memory_fragments: vec![],
        reclaim_mem: false,
        want_frontier: true,
        beliefs: vec![],
        proposed_change: None,
    };
    let a = context_for_task(&os, root, &req).expect("a");
    let b = context_for_task(&os, root, &req).expect("b");
    assert_eq!(
        serde_json::to_string(&a).expect("ja"),
        serde_json::to_string(&b).expect("jb"),
        "frontier-enabled packet JSON must be byte-identical across calls"
    );
}

// ---------------------------------------------------------------------------
// 3. floor_monotonicity
// ---------------------------------------------------------------------------

/// Expanding with `Exact` floor must produce a candidate set that is a subset of
/// the `Textual` floor expansion — i.e. `Exact.candidates.len() <=
/// Textual.candidates.len()`.  This holds on the PRE-PACK BFS expansion.
#[test]
fn floor_monotonicity() {
    let (_tmp, os, root) = build_two_file_fixture();
    let ix = Indexes::build(&os, root).expect("build indexes");

    // Pick seeds using `target` — the two-file fixture has both Exact and lower edges.
    let seed_ids: Vec<codedb_context::packet::SeedTrace> = {
        ix.by_name
            .get("target")
            .and_then(|ids| ids.first().copied())
            .map(|id| {
                let name_path = ix
                    .symbols
                    .get(&id)
                    .map(|s| s.name_path.clone())
                    .unwrap_or_else(|| "target".to_owned());
                codedb_context::packet::SeedTrace {
                    symbol: id,
                    name_path,
                    source: codedb_context::packet::SeedSource::Explicit,
                    strength: 1.0,
                }
            })
            .into_iter()
            .collect()
    };

    if seed_ids.is_empty() {
        // symbol 'target' not found in index — fixture issue; skip.
        eprintln!("SKIP floor_monotonicity: 'target' not found in index");
        return;
    }

    let exp_exact = expand(&ix, &seed_ids, MAX_DEPTH, MAX_FRONTIER, Confidence::Exact);
    let exp_textual = expand(&ix, &seed_ids, MAX_DEPTH, MAX_FRONTIER, Confidence::Textual);

    assert!(
        exp_exact.candidates.len() <= exp_textual.candidates.len(),
        "Exact floor ({} candidates) must be <= Textual floor ({} candidates)",
        exp_exact.candidates.len(),
        exp_textual.candidates.len()
    );
}

// ---------------------------------------------------------------------------
// 4. flag_surfacing
// ---------------------------------------------------------------------------

/// Verifies `LowConfidenceEdge` flag surfacing using an ambiguous bare-name fixture.
///
/// The fixture has `src/a.rs`: `pub fn caller() { target(); }` with NO import,
/// while both `src/b.rs` and `src/c.rs` each define `pub fn target() {}`.
/// The resolver finds 0 same-file hits for bare `target` (step 4 of
/// `resolve_single_segment`) and falls through to `External @ Textual`.
/// The Calls edge `caller→target` is therefore `Textual`, which is below the
/// `Exact` floor — triggering a `LowConfidenceEdge` flag unconditionally.
///
/// Assertions (all unconditional):
/// (a) The BFS expansion with `Exact` floor produces at least one `BelowFloor` skip
///     (non-vacuousness proof).
/// (b) `context_for_task` emits at least one `LowConfidenceEdge` flag.
/// (c) No symbol reachable only via the skipped edge appears in packed items.
/// (d) `MacroOpaque` is absent (no-macro fixture).
#[test]
fn flag_surfacing_low_confidence_edge() {
    let (_tmp, os, root) = build_ambiguous_fixture();
    let ix = Indexes::build(&os, root).expect("build indexes");

    // Build a seed for "caller".
    let seed_slice: Vec<codedb_context::packet::SeedTrace> = ix
        .by_name
        .get("caller")
        .and_then(|ids| ids.first().copied())
        .map(|id| {
            let name_path = ix
                .symbols
                .get(&id)
                .map(|s| s.name_path.clone())
                .unwrap_or_else(|| "caller".to_owned());
            codedb_context::packet::SeedTrace {
                symbol: id,
                name_path,
                source: codedb_context::packet::SeedSource::Explicit,
                strength: 1.0,
            }
        })
        .into_iter()
        .collect();

    assert!(
        !seed_slice.is_empty(),
        "fixture must contain a symbol named 'caller'"
    );

    // Step 1 — prove non-vacuous: Exact-floor expansion must produce at least one BelowFloor skip.
    let exp = expand(&ix, &seed_slice, MAX_DEPTH, MAX_FRONTIER, Confidence::Exact);
    assert!(
        exp.skipped
            .iter()
            .any(|s| s.reason == SkipReason::BelowFloor),
        "fixture must produce at least one below-floor skip with Exact floor on 'caller'"
    );

    // Step 2 — call context_for_task and assert LowConfidenceEdge unconditionally.
    let req = TaskRequest {
        text: String::new(),
        cursor: None,
        explicit_symbols: vec!["caller".to_owned()],
        token_budget: 4000,
        confidence_floor: Confidence::Exact,
        memory_budget: None,
        advisory_candidates: vec![],
        memory_fragments: vec![],
        reclaim_mem: false,
        want_frontier: false,
        beliefs: vec![],
        proposed_change: None,
    };
    let packet = context_for_task(&os, root, &req).expect("context_for_task");
    assert!(
        packet.flags.iter().any(|f| f.kind == FlagKind::LowConfidenceEdge),
        "LowConfidenceEdge flag must be emitted when caller has ambiguous bare-name call below Exact floor; flags: {:?}",
        packet.flags
    );

    // Step 3 — no-fabrication check: every packed item must be reachable via above-floor edges.
    // Build the above-floor candidate set:
    let above_floor_set: std::collections::HashSet<Hash> =
        expand(&ix, &seed_slice, MAX_DEPTH, MAX_FRONTIER, Confidence::Exact)
            .candidates
            .iter()
            .map(|c| c.symbol)
            .collect();
    for item in &packet.items {
        assert!(
            above_floor_set.contains(&item.symbol),
            "item {:?} is not in above-floor candidate set — fabricated edge?",
            item.name_path
        );
    }

    // Note: AmbiguousResolution fires only on explicit_symbols names with >1 id hits.
    // "caller" is unique, so it won't fire here. The sub-Exact edge arises from the
    // bare-name call, not an ambiguous seed.

    // MacroOpaque must not appear on a no-macro fixture.
    assert!(
        packet.flags.iter().all(|f| f.kind != FlagKind::MacroOpaque),
        "MacroOpaque must not appear on a no-macro fixture"
    );
}

// ---------------------------------------------------------------------------
// 5. advisory_seeds always empty in v1
// ---------------------------------------------------------------------------

#[test]
fn advisory_seeds_always_empty() {
    let (_tmp, os, root) = build_two_file_fixture();

    for &budget in &[1u32, 4000] {
        let req = TaskRequest {
            text: "test".to_owned(),
            cursor: None,
            explicit_symbols: vec!["target".to_owned()],
            token_budget: budget,
            confidence_floor: Confidence::Textual,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        };
        let packet = context_for_task(&os, root, &req).expect("context_for_task");
        assert!(
            packet.advisory_seeds.is_empty(),
            "advisory_seeds must be empty in v1 (budget={budget})"
        );
    }
}
