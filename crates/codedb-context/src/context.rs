//! Top-level orchestration: drives seed → expand → rank → pack for a [`TaskRequest`].
//!
//! The single public entry point [`context_for_task`] builds an [`Indexes`] view
//! over the requested snapshot, runs the full pipeline, assembles diagnostic
//! [`ContextFlag`]s, and returns a [`ContextPacket`] ready for the caller.

use std::collections::{HashMap, HashSet};

use codedb_query::index::Indexes;
use codedb_store::{Hash, ObjectStore, StoreError};

use crate::expand::{expand, Expansion, SkipReason, MAX_DEPTH, MAX_FRONTIER};
use crate::frontier::{frontier, Frontier, FRONTIER_MAX_DEPTH, FRONTIER_MAX_ITEMS};
use crate::pack::{pack, PackedWithMemory};
use crate::packet::{ContextFlag, ContextPacket, FlagKind, SeedTrace, TaskRequest};
use crate::rank::rank;

/// Maximum number of skipped-edge flags emitted before summarizing.
const MAX_SKIP_FLAGS: usize = 32;

/// Trace the seed→expand→pack→frontier pipeline to stderr (opt-in via
/// `CODEDB_CTX_DEBUG`). Lets a single task be debugged without a model or the
/// edit stage — shows which seeds were found, which edges the walk crossed
/// (and whether they are cross-file), what got packed, and the frontier.
fn debug_dump(
    ix: &Indexes,
    req: &TaskRequest,
    seeds: &[SeedTrace],
    exp: &Expansion,
    packed: &PackedWithMemory,
    front: &Frontier,
) {
    use std::collections::BTreeMap;
    let file_of = |h: &Hash| -> Option<String> {
        ix.symbols
            .get(h)
            .and_then(|s| ix.files.get(&s.file))
            .map(|f| f.path.clone())
    };
    eprintln!("\n═══ CTX DEBUG · task={:?}", req.text);
    eprintln!(
        "  explicit_symbols({}): {:?}",
        req.explicit_symbols.len(),
        req.explicit_symbols
    );
    eprintln!("  SEEDS({}):", seeds.len());
    for s in seeds {
        eprintln!("    [{:?} {:.2}] {}", s.source, s.strength, s.name_path);
    }
    let mut kinds: BTreeMap<String, usize> = BTreeMap::new();
    let mut cross_file = 0usize;
    for c in &exp.candidates {
        let to_file = file_of(&c.symbol);
        for e in &c.why {
            *kinds.entry(format!("{:?}", e.kind)).or_default() += 1;
            if let (Some(ff), Some(tf)) = (file_of(&e.from), to_file.as_ref()) {
                if &ff != tf {
                    cross_file += 1;
                }
            }
        }
    }
    eprintln!(
        "  EXPAND: {} candidates, {} skipped, edge-kinds={:?}, cross-file-edges={}",
        exp.candidates.len(),
        exp.skipped.len(),
        kinds,
        cross_file
    );
    eprintln!(
        "  PACKED({} items, truncated={}):",
        packed.items.len(),
        packed.truncated
    );
    for it in &packed.items {
        let why: Vec<String> = it
            .why
            .iter()
            .map(|e| {
                let x = file_of(&e.from).is_some_and(|ff| ff != it.file);
                format!("{:?}{}", e.kind, if x { "→Xfile" } else { "" })
            })
            .collect();
        eprintln!(
            "    score={:.2} {} [{}] why=[{}]",
            it.score,
            it.file,
            it.name_path,
            why.join(", ")
        );
    }
    eprintln!("  FRONTIER({} items):", front.items.len());
    for fi in &front.items {
        eprintln!(
            "    {:?} d{} {} ({})",
            fi.direction, fi.depth, fi.name_path, fi.file
        );
    }
    eprintln!("═══ /CTX DEBUG");
}

/// Build a [`ContextPacket`] for the given `req` over the snapshot rooted at `root`.
///
/// The pipeline is:
/// 1. Build in-memory indexes from the snapshot.
/// 2. Derive seed symbols from the request.
/// 3. BFS-expand the graph from those seeds.
/// 4. Score and rank the candidates.
/// 5. Pack items into the token budget using the four-reserve strategy.
/// 6. Assemble diagnostic flags.
///
/// # Errors
///
/// Returns [`StoreError`] if any segment or fact in the snapshot cannot be read
/// or decoded.
pub fn context_for_task(
    os: &ObjectStore,
    root: Hash,
    req: &TaskRequest,
) -> Result<ContextPacket, StoreError> {
    // ------------------------------------------------------------------
    // 1. Build indexes.
    // ------------------------------------------------------------------
    let ix = Indexes::build(os, root)?;

    // ------------------------------------------------------------------
    // 2. Seed.
    // ------------------------------------------------------------------
    // Prefetch file blobs (lowercased) so the seeder can grep file CONTENT, not
    // just symbol names. Files whose blob is absent (extracted before blob
    // storage) are skipped, so this degrades gracefully to name-only seeding.
    let blobs: HashMap<Hash, String> = ix
        .files
        .iter()
        .filter_map(|(fid, f)| {
            os.get(f.blob)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .map(|t| (*fid, t.to_lowercase()))
        })
        .collect();
    let locate_req = codedb_locate::packet::LocateRequest {
        text: req.text.clone(),
        cursor: req.cursor.clone(),
        explicit_symbols: req.explicit_symbols.clone(),
        token_budget: req.token_budget,
        confidence_floor: req.confidence_floor,
    };
    let seeds = codedb_locate::seed::seed_with_content(&ix, &locate_req, &blobs);

    // ------------------------------------------------------------------
    // 3. Expand.
    // ------------------------------------------------------------------
    // Expansion depth is `MAX_DEPTH` by default; `CODEDB_MAX_DEPTH` overrides it
    // (stress-test / ablation lever — depth 0 = seed-only, isolating how much
    // recall the structural expansion adds over content-grep seeding alone).
    let max_depth = std::env::var("CODEDB_MAX_DEPTH")
        .ok()
        .and_then(|v| v.parse::<u32>().ok())
        .unwrap_or(MAX_DEPTH);
    let exp = expand(&ix, &seeds, max_depth, MAX_FRONTIER, req.confidence_floor);

    // ------------------------------------------------------------------
    // 4. Rank.
    // ------------------------------------------------------------------
    let scored = rank(&ix, &seeds, &exp.candidates, req);

    // ------------------------------------------------------------------
    // 5. Pack.
    // ------------------------------------------------------------------
    let packed = pack(&ix, &scored, &seeds, req);

    // ------------------------------------------------------------------
    // 5b. Blast-radius frontier (opt-in, metadata-only — no token cost).
    // ------------------------------------------------------------------
    let front = if req.want_frontier {
        frontier(
            &ix,
            &seeds,
            FRONTIER_MAX_DEPTH,
            FRONTIER_MAX_ITEMS,
            req.confidence_floor,
        )
    } else {
        Frontier {
            items: Vec::new(),
            truncated: false,
        }
    };

    // Debug observability (opt-in via CODEDB_CTX_DEBUG) — dumps the whole
    // seed→expand→pack→frontier pipeline to stderr so a single task can be
    // traced without a model or the edit stage. Zero cost when the var is unset.
    if std::env::var_os("CODEDB_CTX_DEBUG").is_some() {
        debug_dump(&ix, req, &seeds, &exp, &packed, &front);
    }

    // ------------------------------------------------------------------
    // 6. Flags.
    // ------------------------------------------------------------------
    let mut flags: Vec<ContextFlag> = Vec::new();

    // Skipped-edge flags — deduplicated by (kind, from).
    let mut seen_skip: HashSet<(FlagKind, Hash)> = HashSet::new();

    for skipped in &exp.skipped {
        let flag_kind = match skipped.reason {
            SkipReason::Unknown => FlagKind::MacroOpaque,
            SkipReason::BelowFloor => FlagKind::LowConfidenceEdge,
        };
        let key = (flag_kind, skipped.from);
        if seen_skip.insert(key) && flags.len() < MAX_SKIP_FLAGS {
            let detail = format!(
                "edge {:?}({:?}) from {} skipped: {:?}",
                skipped.kind, skipped.confidence, skipped.from, skipped.reason,
            );
            flags.push(ContextFlag {
                kind: flag_kind,
                detail,
                related: Some(skipped.from),
            });
        }
    }

    // Budget / truncation flag.
    if exp.frontier_truncated || packed.truncated {
        flags.push(ContextFlag {
            kind: FlagKind::BudgetTruncated,
            detail: format!(
                "frontier_truncated={} packed.truncated={} dropped={}",
                exp.frontier_truncated, packed.truncated, packed.dropped,
            ),
            related: None,
        });
    }

    // Blast-radius frontier truncation flag (global item cap fired).
    if front.truncated {
        flags.push(ContextFlag {
            kind: FlagKind::FrontierTruncated,
            detail: format!("frontier truncated at {FRONTIER_MAX_ITEMS} items"),
            related: None,
        });
    }

    // AmbiguousResolution: any explicit symbol name that resolves to >1 id.
    let mut seen_ambiguous: HashSet<String> = HashSet::new();
    for name in &req.explicit_symbols {
        if seen_ambiguous.contains(name) {
            continue;
        }
        // Try by_name_path first (exact qualified match), then by_name.
        let count = ix
            .by_name_path
            .get(name)
            .map(|v| v.len())
            .unwrap_or(0)
            .max(ix.by_name.get(name).map(|v| v.len()).unwrap_or(0));
        if count > 1 {
            seen_ambiguous.insert(name.clone());
            flags.push(ContextFlag {
                kind: FlagKind::AmbiguousResolution,
                detail: format!("symbol name '{}' resolved to {} candidates", name, count),
                related: None,
            });
        }
    }

    // ------------------------------------------------------------------
    // 6b. Contract frontier (only when a proposed change is supplied).
    // ------------------------------------------------------------------
    let contracts = match &req.proposed_change {
        Some(change) => crate::contracts::contract_frontier(
            &ix,
            change,
            crate::contracts::MAX_CONTRACT_DEPTH,
            req.confidence_floor,
        ),
        None => Vec::new(),
    };

    // ------------------------------------------------------------------
    // 7. Assemble packet.
    // ------------------------------------------------------------------
    Ok(ContextPacket {
        task: req.text.clone(),
        snapshot: root.to_string(),
        git_commit: ix.git_commit.clone(),
        budget: req.token_budget,
        used_tokens: packed.used,
        truncated: packed.truncated,
        dropped_count: packed.dropped,
        seeds,
        items: packed.items,
        flags,
        advisory_seeds: vec![],
        view_header: None,
        memory: packed.memory,
        mem_used_tokens: packed.mem_used,
        beliefs: req.beliefs.clone(),
        frontier: front.items,
        // The preserved/renegotiated contract frontier for `req.proposed_change`.
        // Absent from JSON while empty (no proposed change).
        contracts,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_extract::extract_commit;
    use codedb_resolve::{resolve_snapshot, Confidence, ResolveOpts};
    use codedb_store::{read_current, ObjectStore};
    use std::process::Command;

    use crate::expand::{expand, MAX_DEPTH, MAX_FRONTIER};
    use crate::packet::{SliceMode, TaskRequest};
    use crate::rank::rank;
    use codedb_locate::seed::seed;

    /// Adapt a [`TaskRequest`] to the core [`codedb_locate::packet::LocateRequest`]
    /// for the layer-free `seed` entry point.
    fn to_locate(req: &TaskRequest) -> codedb_locate::packet::LocateRequest {
        codedb_locate::packet::LocateRequest {
            text: req.text.clone(),
            cursor: req.cursor.clone(),
            explicit_symbols: req.explicit_symbols.clone(),
            token_budget: req.token_budget,
            confidence_floor: req.confidence_floor,
        }
    }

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

    /// Build the two-file fixture: `src/a.rs` calls `target()` from `src/b.rs`.
    fn build_two_file_fixture() -> (tempfile::TempDir, ObjectStore, Hash) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");

        std::fs::create_dir_all(repo.join("src")).expect("mkdir src");

        // src/a.rs imports `target` from `src/b.rs` explicitly so the resolver
        // can produce an Exact Calls edge (single-segment ref resolved via import).
        std::fs::write(
            repo.join("src/a.rs"),
            b"use crate::b::target;\npub fn caller(){ target(); }\n",
        )
        .expect("write a.rs");

        std::fs::write(repo.join("src/b.rs"), b"pub fn target(){}\n").expect("write b.rs");

        // lib.rs: declare both modules so the resolver can traverse mod boundaries.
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

    fn base_req() -> TaskRequest {
        TaskRequest {
            text: String::new(),
            cursor: None,
            explicit_symbols: vec!["target".to_owned()],
            token_budget: 2000,
            confidence_floor: Confidence::Textual,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        }
    }

    /// want_frontier=false → no frontier section; want_frontier=true → populated.
    #[test]
    fn want_frontier_toggles_the_section() {
        let (_tmp, os, root) = build_two_file_fixture();

        let off = TaskRequest {
            want_frontier: false,
            ..base_req()
        };
        let on = TaskRequest {
            want_frontier: true,
            ..base_req()
        };

        let p_off = context_for_task(&os, root, &off).expect("off");
        let p_on = context_for_task(&os, root, &on).expect("on");

        assert!(
            p_off.frontier.is_empty(),
            "want_frontier=false must leave frontier empty"
        );
        assert!(
            !p_on.frontier.is_empty(),
            "want_frontier=true must populate the frontier for a fixture with edges"
        );
    }

    /// A proposed signature change on `target` must surface the cross-file caller as
    /// a Renegotiated upstream contract on the packet.
    #[test]
    fn frontier_served_on_packet_for_signature_change_of_target() {
        use crate::contracts::{ChangeKind, ContractStatus, EditSite, FrontierDir, ProposedChange};
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build");
        let target = *ix
            .by_name
            .get("target")
            .and_then(|v| v.first())
            .expect("target id");

        let req = TaskRequest {
            proposed_change: Some(ProposedChange {
                edit_sites: vec![EditSite {
                    symbol: target,
                    kind: ChangeKind::SignatureModified,
                }],
            }),
            ..base_req()
        };
        let packet = context_for_task(&os, root, &req).expect("context_for_task");

        // The cross-file caller (src/a.rs::caller) must appear as a Renegotiated upstream contract.
        let up = packet.contracts.iter().find(|c| {
            c.direction == FrontierDir::Upstream && c.relier_name_path.contains("caller")
        });
        assert!(
            up.is_some(),
            "cross-file caller must be an upstream contract; contracts={:?}",
            packet
                .contracts
                .iter()
                .map(|c| (&c.relier_name_path, c.status))
                .collect::<Vec<_>>()
        );
        assert_eq!(
            up.expect("checked above").status,
            ContractStatus::Renegotiated
        );
    }

    /// No proposed change => no contracts section served.
    #[test]
    fn no_proposed_change_yields_empty_contracts() {
        let (_tmp, os, root) = build_two_file_fixture();
        let packet = context_for_task(&os, root, &base_req()).expect("context_for_task");
        assert!(
            packet.contracts.is_empty(),
            "no proposed_change => no contracts served"
        );
    }

    /// THE golden cross-file test: `caller` from `src/a.rs` must appear in the packet
    /// when we seed on `target` from `src/b.rs`.  This proves the resolver fix end-to-end
    /// (top-level fn→fn Calls edges now exist).
    #[test]
    fn cross_file_caller_included() {
        let (_tmp, os, root) = build_two_file_fixture();
        let packet = context_for_task(&os, root, &base_req()).expect("context_for_task");

        // Find target item and caller item.
        let target_item = packet
            .items
            .iter()
            .find(|i| i.name_path.contains("target") && !i.name_path.contains("caller"));
        let caller_item = packet.items.iter().find(|i| i.name_path.contains("caller"));

        assert!(
            target_item.is_some(),
            "target must appear in items; items: {:?}",
            packet
                .items
                .iter()
                .map(|i| &i.name_path)
                .collect::<Vec<_>>()
        );
        assert!(
            caller_item.is_some(),
            "caller must appear in items (cross-file connection); items: {:?}",
            packet
                .items
                .iter()
                .map(|i| &i.name_path)
                .collect::<Vec<_>>()
        );

        // THE key assertion: caller and target live in different files.
        let target_file = &target_item.unwrap().file;
        let caller_file = &caller_item.unwrap().file;
        assert_ne!(
            target_file, caller_file,
            "caller ({caller_file}) and target ({target_file}) must be in different files"
        );
    }

    /// With ample budget the seed symbol (`target`) must be emitted as `FullBody`.
    #[test]
    fn target_seed_full_body() {
        let (_tmp, os, root) = build_two_file_fixture();
        let packet = context_for_task(&os, root, &base_req()).expect("context_for_task");

        let target_item = packet
            .items
            .iter()
            .find(|i| i.name_path.contains("target") && !i.name_path.contains("caller"))
            .expect("target must appear in items");

        assert_eq!(
            target_item.mode,
            SliceMode::FullBody,
            "target seed must be FullBody with ample budget"
        );
    }

    /// `used_tokens` must never exceed the budget.
    #[test]
    fn used_le_budget() {
        let (_tmp, os, root) = build_two_file_fixture();
        let packet = context_for_task(&os, root, &base_req()).expect("context_for_task");

        assert!(
            packet.used_tokens <= packet.budget,
            "used_tokens ({}) must be <= budget ({})",
            packet.used_tokens,
            packet.budget
        );
    }

    /// `advisory_seeds` is always empty in v1.
    #[test]
    fn advisory_seeds_empty() {
        let (_tmp, os, root) = build_two_file_fixture();
        let packet = context_for_task(&os, root, &base_req()).expect("context_for_task");
        assert!(
            packet.advisory_seeds.is_empty(),
            "advisory_seeds must be empty in v1"
        );
    }

    /// Monotonicity: a stricter `confidence_floor` expands to a subset of candidates.
    ///
    /// Item-count monotonicity over the PACKED output is NOT a true invariant under a
    /// fixed budget (extra candidates can push others out).  The genuinely monotonic
    /// object is the PRE-PACK candidate set: a stricter floor only adds skips, never
    /// new edges, so `Exact.candidates.len() <= Textual.candidates.len()`.
    #[test]
    fn monotonic_confidence_floor() {
        let (_tmp, os, root) = build_two_file_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let exact_req = TaskRequest {
            confidence_floor: Confidence::Exact,
            ..base_req()
        };
        let textual_req = base_req();

        let exact_seeds = seed(&ix, &to_locate(&exact_req));
        let textual_seeds = seed(&ix, &to_locate(&textual_req));

        let exact_exp = expand(
            &ix,
            &exact_seeds,
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Exact,
        );
        let textual_exp = expand(
            &ix,
            &textual_seeds,
            MAX_DEPTH,
            MAX_FRONTIER,
            Confidence::Textual,
        );

        assert!(
            exact_exp.candidates.len() <= textual_exp.candidates.len(),
            "Exact floor ({} candidates) must produce ≤ candidates than Textual floor ({} candidates)",
            exact_exp.candidates.len(),
            textual_exp.candidates.len()
        );

        // Ample-budget sanity check: with budget 2000 both fits should be under budget.
        let exact_scored = rank(&ix, &exact_seeds, &exact_exp.candidates, &exact_req);
        let textual_scored = rank(&ix, &textual_seeds, &textual_exp.candidates, &textual_req);
        let exact_packet = crate::pack::pack(&ix, &exact_scored, &exact_seeds, &exact_req);
        let textual_packet = crate::pack::pack(&ix, &textual_scored, &textual_seeds, &textual_req);
        // Under ample budget both should fit without overrun (ample-budget-only assertion).
        assert!(
            exact_packet.used < 2000,
            "ample budget: exact used ({}) should be < 2000",
            exact_packet.used,
        );
        assert!(
            textual_packet.used < 2000,
            "ample budget: textual used ({}) should be < 2000",
            textual_packet.used,
        );
    }

    /// Snapshot and git_commit fields are populated.
    #[test]
    fn snapshot_and_git_commit_populated() {
        let (_tmp, os, root) = build_two_file_fixture();
        let packet = context_for_task(&os, root, &base_req()).expect("context_for_task");

        assert!(!packet.snapshot.is_empty(), "snapshot must be non-empty");
        assert!(
            !packet.git_commit.is_empty(),
            "git_commit must be non-empty"
        );
        assert_eq!(
            packet.snapshot,
            root.to_string(),
            "snapshot must equal root hash"
        );
    }
}
