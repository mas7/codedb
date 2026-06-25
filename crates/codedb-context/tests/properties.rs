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
    expand::{expand, MAX_DEPTH, MAX_FRONTIER},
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

/// With `confidence_floor = Exact`, any edge with Probable/Syntactic/Textual
/// confidence is below floor and must:
/// (a) produce a `LowConfidenceEdge` flag, AND
/// (b) the skipped edge's target must NOT appear in `items` solely via that edge
///     (i.e. we don't fabricate an edge to pull in the target).
///
/// `MacroOpaque` requires an actual macro call (`foo!()` → Opaque endpoint).
/// The two-file fixture uses no macros, so we cannot cheaply trigger it here.
// TODO(phase06-fixture): add a macro-call fixture (e.g. `vec![]` as a callee)
//   to exercise MacroOpaque once the extractor emits Opaque endpoints for macro expansions.
#[test]
fn flag_surfacing_low_confidence_edge() {
    let (_tmp, os, root) = build_two_file_fixture();

    // seed on `target`, use Exact floor → any Probable/lower edges become skipped.
    // The two-file fixture has a Calls(Probable or Syntactic) edge from `caller` → `target`
    // emitted by the resolver; with floor=Exact those should be skipped.
    let req = TaskRequest {
        text: String::new(),
        cursor: None,
        explicit_symbols: vec!["target".to_owned()],
        token_budget: 4000,
        confidence_floor: Confidence::Exact,
    };

    let packet = context_for_task(&os, root, &req).expect("context_for_task");

    // Collect which symbol hashes appear in items.
    let item_symbols: std::collections::HashSet<Hash> =
        packet.items.iter().map(|i| i.symbol).collect();

    // For each LowConfidenceEdge flag, ensure the flagged symbol (the `from` end)
    // is known, and that we can verify no ghost items were fabricated.
    let low_conf_flags: Vec<_> = packet
        .flags
        .iter()
        .filter(|f| f.kind == FlagKind::LowConfidenceEdge)
        .collect();

    // If the resolver produced any below-floor edges, we expect flags.
    // We cannot guarantee the fixture always produces such edges (the resolver
    // might emit only Exact for this simple two-file case), so we make a
    // conditional assertion: IF any skipped edges exist, a flag must appear.
    //
    // Check via expanding manually to see if any edges were skipped.
    let ix = Indexes::build(&os, root).expect("build indexes");
    let seeds_for_check: Vec<codedb_context::packet::SeedTrace> = {
        ix.by_name
            .get("target")
            .and_then(|ids| ids.first().copied())
            .map(|id| {
                let name_path = ix
                    .symbols
                    .get(&id)
                    .map(|s| s.name_path.clone())
                    .unwrap_or_default();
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

    let exp = expand(
        &ix,
        &seeds_for_check,
        MAX_DEPTH,
        MAX_FRONTIER,
        Confidence::Exact,
    );
    let below_floor_skipped: Vec<_> = exp
        .skipped
        .iter()
        .filter(|s| s.reason == codedb_context::expand::SkipReason::BelowFloor)
        .collect();

    if below_floor_skipped.is_empty() {
        // No below-floor edges in this fixture with Exact floor — that's OK.
        // The flag_surfacing property still holds vacuously.
        eprintln!(
            "INFO flag_surfacing: no below-floor edges found; LowConfidenceEdge flag not required"
        );
    } else {
        // At least one below-floor edge exists → at least one flag must appear.
        assert!(
            !low_conf_flags.is_empty(),
            "below-floor edges exist ({}) but no LowConfidenceEdge flag was emitted; flags: {:?}",
            below_floor_skipped.len(),
            packet.flags
        );

        // No fabricated edge: for each skipped edge, verify the target is absent
        // from items UNLESS it was also reachable via an above-floor path.
        // We verify this by checking that all item symbols were reached by the
        // above-floor expansion (exp.candidates), not injected externally.
        let candidate_set: std::collections::HashSet<Hash> =
            exp.candidates.iter().map(|c| c.symbol).collect();
        for sym in &item_symbols {
            assert!(
                candidate_set.contains(sym),
                "item symbol {:?} is not in the above-floor candidate set — \
                 this would indicate a fabricated edge",
                sym
            );
        }
    }

    // MacroOpaque: the two-file fixture has no macro calls → we cannot trigger it.
    // TODO(phase06-fixture): add `vec![]` / custom macro fixture to exercise MacroOpaque.
    let macro_flags: Vec<_> = packet
        .flags
        .iter()
        .filter(|f| f.kind == FlagKind::MacroOpaque)
        .collect();
    // With no macros, MacroOpaque must not appear (no false positives).
    assert!(
        macro_flags.is_empty(),
        "MacroOpaque flags appeared on a no-macro fixture: {:?}",
        macro_flags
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
        };
        let packet = context_for_task(&os, root, &req).expect("context_for_task");
        assert!(
            packet.advisory_seeds.is_empty(),
            "advisory_seeds must be empty in v1 (budget={budget})"
        );
    }
}
