//! Resolution statistics and human-readable diagnostics.

use crate::{Confidence, EdgeKind};
use std::collections::BTreeMap;

/// Aggregate statistics produced by [`resolve_snapshot`].
///
/// [`resolve_snapshot`]: crate::resolve_snapshot::resolve_snapshot
#[derive(Debug, Clone)]
pub struct ResolveStats {
    /// Counts indexed by `(EdgeKind, Confidence)` pair (sorted by BTreeMap).
    pub by_kind_conf: BTreeMap<(EdgeKindLabel, ConfLabel), usize>,
    /// Total edge count (before any filtering is recorded here; this is the
    /// count of edges that were actually published to the segment).
    pub total: usize,
}

impl ResolveStats {
    /// Build a `ResolveStats` from an iterator of `(EdgeKind, Confidence)` pairs.
    #[must_use]
    pub fn from_edges<'a>(
        pairs: impl Iterator<Item = (&'a EdgeKind, &'a Confidence)>,
        total: usize,
    ) -> Self {
        let mut by_kind_conf: BTreeMap<(EdgeKindLabel, ConfLabel), usize> = BTreeMap::new();
        for (kind, conf) in pairs {
            *by_kind_conf
                .entry((EdgeKindLabel::from(*kind), ConfLabel::from(*conf)))
                .or_insert(0) += 1;
        }
        Self {
            by_kind_conf,
            total,
        }
    }

    /// Return a sorted, human-readable summary (one line per `kind+confidence` bucket,
    /// then a `total:` line).
    ///
    /// Lines are stable and sorted lexicographically by `(kind, confidence)`.
    #[must_use]
    pub fn summary_lines(&self) -> Vec<String> {
        let mut lines: Vec<String> = self
            .by_kind_conf
            .iter()
            .map(|((kind, conf), count)| format!("  {kind} / {conf}: {count}"))
            .collect();
        lines.push(format!("total: {}", self.total));
        lines
    }
}

// ---------------------------------------------------------------------------
// Stable string labels for deterministic display + BTreeMap ordering
// ---------------------------------------------------------------------------

/// A stable, sortable string label for an [`EdgeKind`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct EdgeKindLabel(pub &'static str);

impl From<EdgeKind> for EdgeKindLabel {
    fn from(k: EdgeKind) -> Self {
        Self(match k {
            EdgeKind::Defines => "Defines",
            EdgeKind::ModuleContains => "ModuleContains",
            EdgeKind::Imports => "Imports",
            EdgeKind::References => "References",
            EdgeKind::Calls => "Calls",
            EdgeKind::ImplementsTrait => "ImplementsTrait",
            EdgeKind::TestsCovers => "TestsCovers",
        })
    }
}

impl std::fmt::Display for EdgeKindLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

/// A stable, sortable string label for a [`Confidence`].
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct ConfLabel(pub &'static str);

impl From<Confidence> for ConfLabel {
    fn from(c: Confidence) -> Self {
        Self(match c {
            Confidence::Unknown => "Unknown",
            Confidence::Textual => "Textual",
            Confidence::Syntactic => "Syntactic",
            Confidence::Probable => "Probable",
            Confidence::Exact => "Exact",
        })
    }
}

impl std::fmt::Display for ConfLabel {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summary_lines_sorted_and_deterministic() {
        let pairs = vec![
            (EdgeKind::Calls, Confidence::Exact),
            (EdgeKind::Defines, Confidence::Syntactic),
            (EdgeKind::Calls, Confidence::Exact),
        ];
        let stats = ResolveStats::from_edges(pairs.iter().map(|(k, c)| (k, c)), pairs.len());
        let lines = stats.summary_lines();
        assert_eq!(stats.summary_lines(), lines, "deterministic");
        // Last line is the total.
        assert!(lines.last().unwrap().starts_with("total:"));
        // Calls/Exact count = 2, Defines/Syntactic count = 1.
        let calls_exact = lines
            .iter()
            .find(|l| l.contains("Calls") && l.contains("Exact"))
            .expect("Calls/Exact line");
        assert!(calls_exact.ends_with('2'), "count 2: {calls_exact}");
    }

    #[test]
    fn empty_stats_has_total_zero() {
        let stats = ResolveStats::from_edges(std::iter::empty(), 0);
        let lines = stats.summary_lines();
        assert_eq!(lines, vec!["total: 0"]);
    }
}
