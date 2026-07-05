//! Served-arm belief store and belief-augmented serve (P6).

use std::collections::{BTreeMap, BTreeSet};

use codedb_context::advisory::{
    AdvisoryCandidate, AdvisorySource, FragKind, FreshnessTag, MemoryFragment,
};
use codedb_resolve::Confidence;
use codedb_store::Hash;

use crate::tokens::count_tokens;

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
}
