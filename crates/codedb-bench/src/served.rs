//! Served-arm belief store and belief-augmented serve (P6).

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use codedb_context::advisory::{
    AdvisoryCandidate, AdvisorySource, FragKind, FreshnessTag, MemoryFragment,
};
use codedb_context::context::context_for_task;
use codedb_resolve::Confidence;
use codedb_store::{Hash, StoreError};

use crate::codedb_arm::{build_request, result_from_packet, CodedbArm, GREP_SEED_MAX};
use crate::ground_truth::GroundTruth;
use crate::replay::BenchError;
use crate::snapshot::ParentSnapshot;
use crate::tokens::count_tokens;
use crate::types::ReplayTask;

/// Whether a longitudinal task is served cold (no accumulated beliefs) or
/// served (beliefs deposited by prior tasks in the same touched area).
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ServeMode {
    /// No accumulated beliefs — the control arm.
    Cold,
    /// Beliefs from prior positions in the same touched area are served.
    Served,
}

impl ServeMode {
    /// Stable arm label written to every [`crate::longitudinal::LongTaskRecord`].
    #[must_use]
    pub fn arm_label(self) -> &'static str {
        match self {
            ServeMode::Cold => "codedb-cold",
            ServeMode::Served => "codedb-served",
        }
    }
}

/// One belief deposited from a finished task's ground truth: the intent that
/// landed on a specific edited symbol in a specific file (the touched-area scope).
///
/// Deterministic and verified-by-construction (the symbol *was* edited by the
/// replayed commit), so it is served as an authority-band advisory + an intent
/// fragment — never re-ranking structure above a seed, per the `rank.rs` bands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deposit {
    /// Touched-area key: the repo-relative file path of the edited symbol.
    pub scope: String,
    /// The edited symbol id.
    pub symbol: Hash,
    /// The symbol's `name_path` (for the advisory candidate).
    pub name_path: String,
    /// Distilled task intent (deterministic; the answer-scrubbed replayed task text).
    pub intent: String,
}

/// A deterministic, accumulating belief store keyed by touched-area scope.
#[derive(Debug, Default)]
pub struct BeliefStore {
    by_scope: BTreeMap<String, Vec<Deposit>>,
}

impl BeliefStore {
    /// Create an empty store.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Deposit beliefs (idempotent per `(symbol,intent)`, kept sorted).
    pub fn deposit(&mut self, deposits: &[Deposit]) {
        for d in deposits {
            let v = self.by_scope.entry(d.scope.clone()).or_default();
            if !v
                .iter()
                .any(|e| e.symbol == d.symbol && e.intent == d.intent)
            {
                v.push(d.clone());
            }
            v.sort_by(|a, b| {
                a.symbol
                    .cmp(&b.symbol)
                    .then_with(|| a.intent.cmp(&b.intent))
            });
        }
    }

    /// Gather beliefs whose scope is in `scopes` as advisory candidates +
    /// memory fragments, deterministically ordered.
    #[must_use]
    pub fn serve(
        &self,
        scopes: &BTreeSet<String>,
    ) -> (Vec<AdvisoryCandidate>, Vec<MemoryFragment>) {
        let mut cands = Vec::new();
        let mut frags = Vec::new();
        for scope in scopes {
            if let Some(ds) = self.by_scope.get(scope) {
                for d in ds {
                    cands.push(AdvisoryCandidate {
                        symbol: d.symbol,
                        name_path: d.name_path.clone(),
                        strength: 1.0,
                        source: AdvisorySource::ExactCoupling,
                    });
                    let text = format!("prior task intent for {}: {}", d.name_path, d.intent);
                    let est = count_tokens(text.len() as u32);
                    frags.push(MemoryFragment {
                        text,
                        source_change: d.scope.clone(),
                        freshness: FreshnessTag::Applies,
                        kind: FragKind::Intent,
                        confidence: Confidence::Probable,
                        est_tokens: est,
                        tier: None,
                    });
                }
            }
        }
        cands.sort_by_key(|a| a.symbol);
        frags.sort_by(|a, b| {
            a.source_change
                .cmp(&b.source_change)
                .then_with(|| a.text.cmp(&b.text))
        });
        (cands, frags)
    }
}

/// Derive beliefs from a finished task's ground truth (pure — no model).
///
/// For each `name_path` in `gt.symbols`, resolve every matching symbol id via
/// `snap.ix.by_name_path` (`HashMap<String, Vec<Hash>>`), map it to its owning
/// file path (the scope), and emit a [`Deposit`] carrying the answer-scrubbed
/// task intent. Deterministic: `gt.symbols` is a `BTreeSet`, resolved ids are
/// sorted, and the output is stable-sorted + deduped before return.
#[must_use]
pub fn deposits_from_ground_truth(
    gt: &GroundTruth,
    task: &ReplayTask,
    snap: &ParentSnapshot,
) -> Vec<Deposit> {
    let mut out: Vec<Deposit> = Vec::new();
    for name_path in &gt.symbols {
        let Some(ids) = snap.ix.by_name_path.get(name_path) else {
            continue;
        };
        let mut ids_sorted: Vec<Hash> = ids.clone();
        ids_sorted.sort();
        for sym_id in ids_sorted {
            let scope = snap
                .ix
                .symbols
                .get(&sym_id)
                .and_then(|s| snap.ix.files.get(&s.file))
                .map(|f| f.path.clone());
            if let Some(scope) = scope {
                out.push(Deposit {
                    scope,
                    symbol: sym_id,
                    name_path: name_path.clone(),
                    intent: task.task_text.clone(),
                });
            }
        }
    }
    out.sort_by(|a, b| {
        a.scope
            .cmp(&b.scope)
            .then_with(|| a.symbol.cmp(&b.symbol))
            .then_with(|| a.intent.cmp(&b.intent))
    });
    out.dedup();
    out
}

/// Serve a task against a pre-built parent snapshot, threading accumulated
/// beliefs (`advisory_candidates` + `memory_fragments` under `memory_budget`).
///
/// With empty beliefs and `memory_budget = None` this is byte-identical to the
/// cold arm (see `cold_serve_equals_codedb_arm_control_invariant`). Sharing the
/// snapshot lets one commit's cold+served pair run from a single extract/resolve.
///
/// # Errors
/// Returns [`BenchError`] on git/store failure.
#[allow(clippy::too_many_arguments)]
pub fn serve_with_beliefs(
    repo: &Path,
    parent_sha: &str,
    snap: &ParentSnapshot,
    task: &ReplayTask,
    budget: u32,
    advisory_candidates: Vec<AdvisoryCandidate>,
    memory_fragments: Vec<MemoryFragment>,
    memory_budget: Option<u32>,
) -> Result<CodedbArm, BenchError> {
    let explicit_symbols =
        crate::baseline::grep_seed_symbols(repo, parent_sha, &task.task_text, snap, GREP_SEED_MAX)?;
    let req = build_request(
        task,
        budget,
        explicit_symbols,
        advisory_candidates,
        memory_fragments,
        memory_budget,
    );
    let packet = context_for_task(&snap.os, snap.root, &req)
        .map_err(|e: StoreError| BenchError::Io(std::io::Error::other(e.to_string())))?;
    let result = result_from_packet(repo, parent_sha, &packet)?;
    Ok(CodedbArm { result, packet })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn deposit(scope: &str, sym: u8, intent: &str) -> Deposit {
        Deposit {
            scope: scope.to_owned(),
            symbol: codedb_store::Hash::of(&[sym]),
            name_path: format!("crate::s{sym}"),
            intent: intent.to_owned(),
        }
    }

    #[test]
    fn empty_store_serves_nothing() {
        let store = BeliefStore::new();
        let scopes: BTreeSet<String> = BTreeSet::from(["src/a.rs".to_owned()]);
        let (cands, frags) = store.serve(&scopes);
        assert!(cands.is_empty() && frags.is_empty());
    }

    #[test]
    fn deposit_then_serve_same_scope_yields_candidate_and_fragment() {
        let mut store = BeliefStore::new();
        store.deposit(&[deposit("src/a.rs", 1, "flip default")]);
        let scopes: BTreeSet<String> = BTreeSet::from(["src/a.rs".to_owned()]);
        let (cands, frags) = store.serve(&scopes);
        assert_eq!(cands.len(), 1);
        assert_eq!(frags.len(), 1);
        assert_eq!(
            cands[0].source,
            codedb_context::advisory::AdvisorySource::ExactCoupling
        );
        assert_eq!(frags[0].kind, codedb_context::advisory::FragKind::Intent);
        assert_eq!(
            frags[0].freshness,
            codedb_context::advisory::FreshnessTag::Applies
        );
    }

    #[test]
    fn serve_ignores_other_scopes() {
        let mut store = BeliefStore::new();
        store.deposit(&[deposit("src/a.rs", 1, "x")]);
        let scopes: BTreeSet<String> = BTreeSet::from(["src/b.rs".to_owned()]);
        assert!(store.serve(&scopes).0.is_empty());
    }

    #[test]
    fn deposit_is_idempotent_and_deterministically_ordered() {
        let mut store = BeliefStore::new();
        let d = deposit("src/a.rs", 2, "same");
        store.deposit(std::slice::from_ref(&d));
        store.deposit(std::slice::from_ref(&d)); // duplicate
        let scopes: BTreeSet<String> = BTreeSet::from(["src/a.rs".to_owned()]);
        let (cands, _) = store.serve(&scopes);
        assert_eq!(cands.len(), 1, "duplicate deposit must not double-serve");
    }

    #[test]
    fn arm_labels_are_stable() {
        assert_eq!(ServeMode::Cold.arm_label(), "codedb-cold");
        assert_eq!(ServeMode::Served.arm_label(), "codedb-served");
    }

    #[test]
    fn deposits_from_gt_map_each_symbol_to_its_file_scope() {
        use crate::ground_truth::ground_truth;
        use crate::replay::build_task;
        use crate::snapshot::build_parent_snapshot;
        use std::process::Command as Cmd;

        let dir = tempfile::TempDir::new().expect("tempdir");
        let repo = dir.path().to_path_buf();
        let git = |a: &[&str]| {
            assert!(Cmd::new("git")
                .arg("-C")
                .arg(&repo)
                .args(a)
                .status()
                .expect("git")
                .success())
        };
        git(&["init", "-b", "main"]);
        git(&["config", "user.email", "t@e.com"]);
        git(&["config", "user.name", "T"]);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(
            repo.join("src/lib.rs"),
            "/// c\npub fn compute() -> u32 { 1 }\n",
        )
        .unwrap();
        git(&["add", "."]);
        git(&[
            "commit",
            "-m",
            "add compute function for calculation pipeline",
        ]);
        std::fs::write(
            repo.join("src/lib.rs"),
            "/// c\npub fn compute() -> u32 { 2 }\n",
        )
        .unwrap();
        git(&["add", "."]);
        git(&[
            "commit",
            "-m",
            "change compute return value to new constant",
        ]);
        let child = String::from_utf8(
            Cmd::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_owned();

        let task = build_task(&repo, &child).unwrap().unwrap();
        let snap = build_parent_snapshot(&repo, &task.parent).unwrap();
        let gt = ground_truth(&repo, &task, &snap).unwrap();
        assert!(
            !gt.symbols.is_empty(),
            "precondition: compute is a gt symbol"
        );

        let deposits = deposits_from_ground_truth(&gt, &task, &snap);
        assert!(
            !deposits.is_empty(),
            "each resolvable gt symbol yields a deposit"
        );
        assert!(deposits.iter().all(|d| d.scope == "src/lib.rs"));
        assert!(deposits.iter().any(|d| d.name_path.contains("compute")));
        assert_eq!(deposits, deposits_from_ground_truth(&gt, &task, &snap));
    }

    #[test]
    fn cold_serve_equals_codedb_arm_control_invariant() {
        use crate::codedb_arm::codedb_arm;
        use crate::snapshot::build_parent_snapshot;
        use std::process::Command as Cmd;

        let dir = tempfile::TempDir::new().unwrap();
        let repo = dir.path().to_path_buf();
        let git = |a: &[&str]| {
            assert!(Cmd::new("git")
                .arg("-C")
                .arg(&repo)
                .args(a)
                .status()
                .unwrap()
                .success())
        };
        git(&["init", "-b", "main"]);
        git(&["config", "user.email", "t@e.com"]);
        git(&["config", "user.name", "T"]);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        std::fs::write(
            repo.join("src/auth.rs"),
            "/// a\npub fn authenticate_user() -> bool { true }\n",
        )
        .unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "add authenticate user entry point"]);
        std::fs::write(
            repo.join("src/auth.rs"),
            "/// a\npub fn authenticate_user() -> bool { false }\n",
        )
        .unwrap();
        git(&["add", "."]);
        git(&["commit", "-m", "flip authenticate default to false"]);
        let child = String::from_utf8(
            Cmd::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["rev-parse", "HEAD"])
                .output()
                .unwrap()
                .stdout,
        )
        .unwrap()
        .trim()
        .to_owned();

        let task = crate::replay::build_task(&repo, &child).unwrap().unwrap();
        let snap = build_parent_snapshot(&repo, &task.parent).unwrap();

        let baseline = codedb_arm(&repo, &task.parent, &task, 8192).unwrap();
        let cold = serve_with_beliefs(
            &repo,
            &task.parent,
            &snap,
            &task,
            8192,
            vec![],
            vec![],
            None,
        )
        .unwrap();

        assert_eq!(
            baseline.result, cold.result,
            "empty-store serve must equal codedb_arm"
        );
        assert_eq!(baseline.packet.items.len(), cold.packet.items.len());
        assert_eq!(baseline.packet.used_tokens, cold.packet.used_tokens);
    }
}
