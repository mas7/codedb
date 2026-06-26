//! [`Lineage`]: the partial order on [`VersionCoord`] values inferred from
//! supersession edges in [`codedb_overlay::shadow::ShadowFact`].
//!
//! The order is a DAG: `x < y` means `y` is reachable from `x` via successor
//! edges.  [`Lineage::compare`] answers the four-way comparison defined by
//! [`Cmp`].

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};

use codedb_overlay::shadow::ShadowFact;
use codedb_store::Hash;

use crate::vector::VersionCoord;

// ---------------------------------------------------------------------------
// Cmp
// ---------------------------------------------------------------------------

/// Four-way comparison result for two [`VersionCoord`] values.
///
/// The distinction between [`Cmp::Incomparable`] and [`Cmp::NotComparable`]
/// is load-bearing for freshness classification:
///
/// - `Incomparable` — both coords are known but diverge (a genuine fork).
///   The join-semilattice join returns `Err(Conflict)` in this case.
/// - `NotComparable` — at least one coord is absent from the lineage (a
///   tool-gap or code-generated coord): the order is simply undefined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Cmp {
    /// `x == y`.
    Equal,
    /// `x` is strictly before `y` (y is reachable from x).
    XBeforeY,
    /// `y` is strictly before `x` (x is reachable from y).
    YBeforeX,
    /// Both coords are known to the lineage but neither is reachable from the
    /// other — a genuine fork.
    Incomparable,
    /// At least one coord is absent from the lineage — ordering is undefined.
    NotComparable,
}

// ---------------------------------------------------------------------------
// Lineage
// ---------------------------------------------------------------------------

/// The partial order on [`VersionCoord`] values derived from supersession
/// edges.
///
/// Internally this is a DAG stored as a successor adjacency map.  The
/// [`Lineage::compare`] method answers the ordering via BFS reachability,
/// with results memoized to amortise repeated queries.
#[derive(Debug, Default)]
pub struct Lineage {
    /// Successor edges: `succ[x]` = set of coords directly after `x`.
    succ: BTreeMap<VersionCoord, BTreeSet<VersionCoord>>,
    /// Memoised reachability: `memo[(x, y)] = true` means `y` is reachable
    /// from `x` (not necessarily in one step).
    memo: HashMap<(VersionCoord, VersionCoord), bool>,
}

impl Lineage {
    /// Construct the equality-only (trivial) order — useful as the ⊥ lineage
    /// for pure lattice-law tests.
    ///
    /// In this lineage no coord is a successor of any other, so `compare`
    /// returns [`Cmp::Equal`] iff the coords are equal and [`Cmp::NotComparable`]
    /// otherwise.
    pub fn empty() -> Self {
        Self::default()
    }

    /// Build a `Lineage` from a slice of [`ShadowFact`] values.
    ///
    /// Only `SupersededBy` and `MovedSource` contribute successor edges
    /// (`old → new`).  `InvalidatedBy` has no direct successor and is ignored.
    pub fn from_shadows(shadows: &[ShadowFact]) -> Self {
        let mut lin = Self::default();
        for shadow in shadows {
            match shadow {
                ShadowFact::SupersededBy { old, new, .. } => {
                    lin.add_edge(VersionCoord::Content(*old), VersionCoord::Content(*new));
                }
                ShadowFact::MovedSource { old, new, .. } => {
                    lin.add_edge(VersionCoord::Content(*old), VersionCoord::Content(*new));
                }
                ShadowFact::InvalidatedBy { .. } => {
                    // No successor — intentionally ignored.
                }
            }
        }
        lin
    }

    /// Add a direct successor edge `from → to`.
    ///
    /// Both `from` and `to` become known coords in the lineage, even if
    /// they are not endpoints of any other edge.
    pub fn add_edge(&mut self, from: VersionCoord, to: VersionCoord) {
        // Ensure both nodes exist in the map (may already be there).
        self.succ.entry(to.clone()).or_default();
        self.succ
            .entry(from.clone())
            .or_default()
            .insert(to.clone());
        // Invalidate memo entries that involve either endpoint.
        self.memo
            .retain(|(a, b), _| a != &from && b != &from && a != &to && b != &to);
    }

    /// Add a linear chain of tool versions: `coords[0] → coords[1] → … → coords[n-1]`.
    ///
    /// Useful for recording extractor / resolver version histories.
    pub fn add_tool_chain(&mut self, coords: &[VersionCoord]) {
        for window in coords.windows(2) {
            self.add_edge(window[0].clone(), window[1].clone());
        }
        // Ensure isolated single-element chains are still "known".
        if coords.len() == 1 {
            self.succ.entry(coords[0].clone()).or_default();
        }
    }

    /// Compare two [`VersionCoord`] values in the partial order.
    ///
    /// # Semantics
    ///
    /// - [`Cmp::Equal`] — `x == y`.
    /// - [`Cmp::XBeforeY`] — `y` is reachable from `x` (x is older).
    /// - [`Cmp::YBeforeX`] — `x` is reachable from `y` (y is older).
    /// - [`Cmp::Incomparable`] — both coords are known but form a fork.
    /// - [`Cmp::NotComparable`] — at least one coord is absent from the
    ///   lineage.
    pub fn compare(&mut self, x: &VersionCoord, y: &VersionCoord) -> Cmp {
        if x == y {
            return Cmp::Equal;
        }

        // Check that both coords are known.
        let x_known = self.succ.contains_key(x);
        let y_known = self.succ.contains_key(y);
        if !x_known || !y_known {
            return Cmp::NotComparable;
        }

        let x_before_y = self.reachable(x, y);
        let y_before_x = self.reachable(y, x);

        match (x_before_y, y_before_x) {
            (true, false) => Cmp::XBeforeY,
            (false, true) => Cmp::YBeforeX,
            (false, false) => Cmp::Incomparable,
            (true, true) => {
                // A cycle — structurally unsound but degrade gracefully.
                Cmp::Incomparable
            }
        }
    }

    /// BFS reachability check: can we reach `target` from `start`?
    ///
    /// Results are memoised in `self.memo`.
    fn reachable(&mut self, start: &VersionCoord, target: &VersionCoord) -> bool {
        let key = (start.clone(), target.clone());
        if let Some(&cached) = self.memo.get(&key) {
            return cached;
        }

        // BFS over successor edges.
        let mut visited: BTreeSet<VersionCoord> = BTreeSet::new();
        let mut queue: VecDeque<VersionCoord> = VecDeque::new();
        queue.push_back(start.clone());

        let mut result = false;
        'bfs: while let Some(current) = queue.pop_front() {
            if !visited.insert(current.clone()) {
                continue;
            }
            if let Some(succs) = self.succ.get(&current) {
                for s in succs {
                    if s == target {
                        result = true;
                        break 'bfs;
                    }
                    if !visited.contains(s) {
                        queue.push_back(s.clone());
                    }
                }
            }
        }

        self.memo.insert(key, result);
        result
    }
}

// ---------------------------------------------------------------------------
// Hash → VersionCoord helper (internal use)
// ---------------------------------------------------------------------------

/// Convert a [`Hash`] into a `Content` coordinate.
#[allow(dead_code)]
pub(crate) fn content(h: Hash) -> VersionCoord {
    VersionCoord::Content(h)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_overlay::shadow::ShadowFact;
    use codedb_store::Hash;
    use codedb_view::stamp::ViewStamp;
    use std::collections::BTreeMap;

    fn h(b: &[u8]) -> Hash {
        Hash::of(b)
    }

    fn c(b: &[u8]) -> VersionCoord {
        VersionCoord::Content(h(b))
    }

    fn empty_stamp() -> ViewStamp {
        ViewStamp::of(&BTreeMap::new())
    }

    // -----------------------------------------------------------------------
    // Basic chain: h0 → h1 → h2
    // -----------------------------------------------------------------------

    fn chain_lineage() -> Lineage {
        let mut lin = Lineage::empty();
        lin.add_edge(c(b"h0"), c(b"h1"));
        lin.add_edge(c(b"h1"), c(b"h2"));
        lin
    }

    #[test]
    fn chain_x_before_y_direct() {
        let mut lin = chain_lineage();
        assert_eq!(lin.compare(&c(b"h0"), &c(b"h1")), Cmp::XBeforeY);
    }

    #[test]
    fn chain_x_before_y_transitive() {
        let mut lin = chain_lineage();
        assert_eq!(lin.compare(&c(b"h0"), &c(b"h2")), Cmp::XBeforeY);
    }

    #[test]
    fn chain_y_before_x() {
        let mut lin = chain_lineage();
        assert_eq!(lin.compare(&c(b"h2"), &c(b"h0")), Cmp::YBeforeX);
    }

    #[test]
    fn chain_equal() {
        let mut lin = chain_lineage();
        assert_eq!(lin.compare(&c(b"h1"), &c(b"h1")), Cmp::Equal);
    }

    // -----------------------------------------------------------------------
    // Fork: h0 → h1, h0 → h2  (h1 and h2 are Incomparable)
    // -----------------------------------------------------------------------

    fn fork_lineage() -> Lineage {
        let mut lin = Lineage::empty();
        lin.add_edge(c(b"h0"), c(b"h1"));
        lin.add_edge(c(b"h0"), c(b"h2"));
        lin
    }

    #[test]
    fn fork_incomparable() {
        let mut lin = fork_lineage();
        assert_eq!(lin.compare(&c(b"h1"), &c(b"h2")), Cmp::Incomparable);
    }

    // -----------------------------------------------------------------------
    // Unknown coord → NotComparable
    // -----------------------------------------------------------------------

    #[test]
    fn unknown_coord_not_comparable() {
        let mut lin = chain_lineage();
        // c(b"unknown") is not in the lineage.
        assert_eq!(lin.compare(&c(b"h0"), &c(b"unknown")), Cmp::NotComparable);
        assert_eq!(lin.compare(&c(b"unknown"), &c(b"h0")), Cmp::NotComparable);
    }

    // -----------------------------------------------------------------------
    // from_shadows builds correct edges
    // -----------------------------------------------------------------------

    #[test]
    fn from_shadows_superseded_by() {
        let old = h(b"old");
        let new = h(b"new");
        let shadows = vec![ShadowFact::SupersededBy {
            old,
            new,
            in_view: empty_stamp(),
        }];
        let mut lin = Lineage::from_shadows(&shadows);
        assert_eq!(
            lin.compare(&c(b"old"), &c(b"new")),
            Cmp::XBeforeY,
            "SupersededBy must produce old → new edge"
        );
    }

    #[test]
    fn from_shadows_moved_source() {
        use codedb_view::version::RepoPath;
        let old = h(b"old-moved");
        let new = h(b"new-moved");
        let shadows = vec![ShadowFact::MovedSource {
            old,
            new_path: RepoPath::new("src/renamed.rs"),
            new,
            in_view: empty_stamp(),
        }];
        let mut lin = Lineage::from_shadows(&shadows);
        assert_eq!(
            lin.compare(&c(b"old-moved"), &c(b"new-moved")),
            Cmp::XBeforeY,
            "MovedSource must produce old → new edge"
        );
    }

    #[test]
    fn from_shadows_invalidated_by_ignored() {
        use codedb_view::version::{FileState, FileVersion, LayerKind, RepoPath};
        let old = h(b"stale");
        let cause = FileVersion {
            path: RepoPath::new("src/foo.rs"),
            content_hash: h(b"trigger"),
            layer: LayerKind::Worktree,
            layer_seq: 1,
            state: FileState::Present,
        };
        let shadows = vec![ShadowFact::InvalidatedBy {
            old,
            cause,
            in_view: empty_stamp(),
        }];
        // InvalidatedBy carries no successor — so both old and the cause are
        // not in the lineage at all.
        let mut lin = Lineage::from_shadows(&shadows);
        // The coord for `old` was never inserted, so it is NotComparable with
        // itself (well, Equal first from the short-circuit, but let's check a
        // different pair).
        let other = c(b"something_else");
        assert_eq!(lin.compare(&c(b"stale"), &other), Cmp::NotComparable);
    }

    // -----------------------------------------------------------------------
    // add_tool_chain produces a linear order
    // -----------------------------------------------------------------------

    #[test]
    fn tool_chain_ordered() {
        let v0 = VersionCoord::Tool {
            semver: "0.1.0".into(),
            commit: "aaa".into(),
        };
        let v1 = VersionCoord::Tool {
            semver: "0.2.0".into(),
            commit: "bbb".into(),
        };
        let v2 = VersionCoord::Tool {
            semver: "0.3.0".into(),
            commit: "ccc".into(),
        };
        let mut lin = Lineage::empty();
        lin.add_tool_chain(&[v0.clone(), v1.clone(), v2.clone()]);
        assert_eq!(lin.compare(&v0, &v2), Cmp::XBeforeY);
        assert_eq!(lin.compare(&v2, &v0), Cmp::YBeforeX);
        assert_eq!(lin.compare(&v1, &v1), Cmp::Equal);
    }

    // -----------------------------------------------------------------------
    // empty Lineage: only Equal for identical coords
    // -----------------------------------------------------------------------

    #[test]
    fn empty_lineage_not_comparable() {
        let mut lin = Lineage::empty();
        assert_eq!(lin.compare(&c(b"a"), &c(b"b")), Cmp::NotComparable);
        assert_eq!(lin.compare(&c(b"a"), &c(b"a")), Cmp::Equal);
    }
}
