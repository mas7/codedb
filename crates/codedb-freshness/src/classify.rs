//! Six-state freshness classifier for derived facts.
//!
//! A derived fact carries a [`VersionVector`] recording which version of each
//! input was used to produce it.  Given the current [`ViewVector`] (which
//! version of each input the live view presents) and the [`Lineage`] ordering,
//! [`freshness`] classifies the fact as one of [`Freshness`]'s six states.
//!
//! # Fail-closed invariant
//!
//! Only [`Freshness::Current`] (all-Equal) is considered "fresh".  Every other
//! path returns a non-fresh state.  The catch-all for unknown ordering is
//! [`Freshness::Unknown`] — we never assume freshness from absence of evidence.

use std::collections::{BTreeMap, BTreeSet};

use serde::{Deserialize, Serialize};

use crate::{
    lineage::{Cmp, Lineage},
    vector::{InputId, VersionCoord, VersionVector},
};

// ---------------------------------------------------------------------------
// ViewVector
// ---------------------------------------------------------------------------

/// The set of versioned inputs that a view presents, split into present coords
/// and tombstoned (deleted) inputs.
///
/// Built by [`crate::view_vector::view_vector_for`] from an
/// [`codedb_view::effective::EffectiveView`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ViewVector {
    /// Present coords: `InputId` → the coordinate the view currently exposes.
    pub coords: BTreeMap<InputId, VersionCoord>,
    /// Inputs that are deleted (tombstoned) in the current view.
    pub tombstoned: BTreeSet<InputId>,
}

// ---------------------------------------------------------------------------
// Freshness
// ---------------------------------------------------------------------------

/// Six-state freshness classification for a derived fact.
///
/// The six states partition the space of possible fact/view relationships.
/// Only [`Freshness::Current`] means the fact is up-to-date.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Freshness {
    /// All fact inputs exactly match the view — the fact is up-to-date.
    Current,
    /// The view has advanced past some inputs — the fact is out-of-date.
    Stale,
    /// A file input the fact depended on is tombstoned (deleted) in the view.
    Orphaned,
    /// Two inputs have diverged in an incomparable fork — irreconcilable conflict.
    Conflicted,
    /// At least one input coord is absent from the lineage — ordering undefined.
    Unknown,
    /// The fact's coord is newer than the view — the view is behind
    /// (wrong-view scenario).
    AheadOfView,
}

impl std::fmt::Display for Freshness {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Freshness::Current => f.write_str("Current"),
            Freshness::Stale => f.write_str("Stale"),
            Freshness::Orphaned => f.write_str("Orphaned"),
            Freshness::Conflicted => f.write_str("Conflicted"),
            Freshness::Unknown => f.write_str("Unknown"),
            Freshness::AheadOfView => f.write_str("AheadOfView"),
        }
    }
}

// ---------------------------------------------------------------------------
// freshness
// ---------------------------------------------------------------------------

/// Classify a derived fact's [`VersionVector`] against a live [`ViewVector`].
///
/// # Algorithm
///
/// For each `(id, coord)` in the fact vector, we look up `id` in the view:
///
/// - If `id` is tombstoned → [`Freshness::Orphaned`] (immediate return).
/// - If `id` is absent and not tombstoned → [`Freshness::Unknown`] (immediate).
/// - If `id` is present:
///   - `Equal` → OK, continue.
///   - `XBeforeY` (view is later) → mark as stale, continue.
///   - `YBeforeX` (fact is newer than view) → [`Freshness::AheadOfView`].
///   - `Incomparable` → [`Freshness::Conflicted`] (immediate).
///   - `NotComparable` → [`Freshness::Unknown`] (immediate).
///
/// After all entries: if any were stale → [`Freshness::Stale`], else
/// [`Freshness::Current`].
///
/// # Fail-closed
///
/// Only `Current` (all-Equal) is "fresh".  Every other path is not-fresh.
/// The catch-all is `Unknown`.  No "assume fresh".
pub fn freshness(fact_v: &VersionVector, view_v: &ViewVector, lin: &mut Lineage) -> Freshness {
    let mut any_stale = false;
    for (id, coord) in &fact_v.entries {
        match view_v.coords.get(id) {
            None if view_v.tombstoned.contains(id) => return Freshness::Orphaned,
            None => return Freshness::Unknown,
            Some(vc) => match lin.compare(coord, vc) {
                Cmp::Equal => {}
                Cmp::XBeforeY => any_stale = true, // view coord is later → fact is old
                Cmp::YBeforeX => return Freshness::AheadOfView,
                Cmp::Incomparable => return Freshness::Conflicted,
                Cmp::NotComparable => return Freshness::Unknown,
            },
        }
    }
    if any_stale {
        Freshness::Stale
    } else {
        Freshness::Current
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_overlay::shadow::ShadowFact;
    use codedb_store::Hash;
    use codedb_view::{stamp::ViewStamp, version::RepoPath};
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

    fn path(s: &str) -> RepoPath {
        RepoPath::new(s)
    }

    // -----------------------------------------------------------------------
    // Test 1: Current — all coords match exactly
    // -----------------------------------------------------------------------

    #[test]
    fn state_current_all_coords_equal() {
        let p = path("src/lib.rs");
        let hash = h(b"h0");
        let coord = c(b"h0");
        let id = InputId::File(p.clone());

        let fact_v = VersionVector::empty().with(id.clone(), coord.clone());

        let mut coords = BTreeMap::new();
        coords.insert(id.clone(), coord.clone());
        let view_v = ViewVector {
            coords,
            tombstoned: BTreeSet::new(),
        };

        // Empty lineage — Equal only for identical coords.
        let mut lin = Lineage::empty();
        // Register the coord so it is "known" (though Equal short-circuits before
        // the known-check, this ensures the test doesn't accidentally hit NotComparable).
        lin.add_tool_chain(&[coord.clone()]);

        let _ = hash; // used to build coord via h(b"h0") above
        assert_eq!(freshness(&fact_v, &view_v, &mut lin), Freshness::Current);
    }

    // -----------------------------------------------------------------------
    // Test 2: Stale — fact@h0, view@h1 via SupersededBy chain
    // -----------------------------------------------------------------------

    #[test]
    fn state_stale_view_advanced_past_fact() {
        let p = path("src/lib.rs");
        let h0 = h(b"h0");
        let h1 = h(b"h1");
        let id = InputId::File(p.clone());

        let shadows = vec![ShadowFact::SupersededBy {
            old: h0,
            new: h1,
            in_view: empty_stamp(),
        }];
        let mut lin = Lineage::from_shadows(&shadows);

        let fact_v = VersionVector::empty()
            .with(id.clone(), VersionCoord::Content(h0));

        let mut coords = BTreeMap::new();
        coords.insert(id.clone(), VersionCoord::Content(h1));
        let view_v = ViewVector {
            coords,
            tombstoned: BTreeSet::new(),
        };

        assert_eq!(freshness(&fact_v, &view_v, &mut lin), Freshness::Stale);
    }

    // -----------------------------------------------------------------------
    // Test 3: Orphaned — fact depends on File(p), but view has tombstoned it
    // -----------------------------------------------------------------------

    #[test]
    fn state_orphaned_file_deleted_in_view() {
        let p = path("src/gone.rs");
        let id = InputId::File(p.clone());

        let fact_v = VersionVector::empty()
            .with(id.clone(), c(b"some_content"));

        // The view has tombstoned this id; coords is empty for it.
        let mut tombstoned = BTreeSet::new();
        tombstoned.insert(id.clone());
        let view_v = ViewVector {
            coords: BTreeMap::new(),
            tombstoned,
        };

        let mut lin = Lineage::empty();
        assert_eq!(freshness(&fact_v, &view_v, &mut lin), Freshness::Orphaned);
    }

    // -----------------------------------------------------------------------
    // Test 4: Conflicted — fork: h0→h1 and h0→h2; fact@h1, view@h2
    // -----------------------------------------------------------------------

    #[test]
    fn state_conflicted_fork_in_lineage() {
        let p = path("src/lib.rs");
        let h0 = h(b"h0");
        let h1 = h(b"h1");
        let h2 = h(b"h2");
        let id = InputId::File(p.clone());

        // Build fork: h0 → h1 and h0 → h2
        let shadows = vec![
            ShadowFact::SupersededBy {
                old: h0,
                new: h1,
                in_view: empty_stamp(),
            },
            ShadowFact::SupersededBy {
                old: h0,
                new: h2,
                in_view: empty_stamp(),
            },
        ];
        let mut lin = Lineage::from_shadows(&shadows);

        // fact is at h1, view is at h2 — incomparable fork
        let fact_v = VersionVector::empty()
            .with(id.clone(), VersionCoord::Content(h1));

        let mut coords = BTreeMap::new();
        coords.insert(id.clone(), VersionCoord::Content(h2));
        let view_v = ViewVector {
            coords,
            tombstoned: BTreeSet::new(),
        };

        assert_eq!(freshness(&fact_v, &view_v, &mut lin), Freshness::Conflicted);
    }

    // -----------------------------------------------------------------------
    // Test 5a: Unknown — view missing a coord the fact has (no tombstone)
    // -----------------------------------------------------------------------

    #[test]
    fn state_unknown_view_missing_coord() {
        let p = path("src/lib.rs");
        let id = InputId::File(p.clone());

        let fact_v = VersionVector::empty()
            .with(id.clone(), c(b"h0"));

        // View has an empty coords map (and no tombstone for this id) → Unknown
        let view_v = ViewVector {
            coords: BTreeMap::new(),
            tombstoned: BTreeSet::new(),
        };

        let mut lin = Lineage::empty();
        assert_eq!(freshness(&fact_v, &view_v, &mut lin), Freshness::Unknown);
    }

    // -----------------------------------------------------------------------
    // Test 5b: Unknown — NotComparable: coords not in lineage at all
    // -----------------------------------------------------------------------

    #[test]
    fn state_unknown_coords_not_in_lineage() {
        let p = path("src/lib.rs");
        let id = InputId::File(p.clone());

        // Neither hash is in the lineage → NotComparable → Unknown
        let fact_coord = VersionCoord::Content(h(b"fact_unknown"));
        let view_coord = VersionCoord::Content(h(b"view_unknown"));

        let fact_v = VersionVector::empty()
            .with(id.clone(), fact_coord.clone());

        let mut coords = BTreeMap::new();
        coords.insert(id.clone(), view_coord.clone());
        let view_v = ViewVector {
            coords,
            tombstoned: BTreeSet::new(),
        };

        // Empty lineage: neither coord is registered
        let mut lin = Lineage::empty();
        assert_eq!(
            freshness(&fact_v, &view_v, &mut lin),
            Freshness::Unknown,
            "Coords absent from lineage must yield Unknown"
        );
    }

    // -----------------------------------------------------------------------
    // Test 6: AheadOfView — fact@h1, view@h0 (chain h0→h1)
    // -----------------------------------------------------------------------

    #[test]
    fn state_ahead_of_view_fact_is_newer() {
        let p = path("src/lib.rs");
        let h0 = h(b"h0");
        let h1 = h(b"h1");
        let id = InputId::File(p.clone());

        let shadows = vec![ShadowFact::SupersededBy {
            old: h0,
            new: h1,
            in_view: empty_stamp(),
        }];
        let mut lin = Lineage::from_shadows(&shadows);

        // fact is at h1 (newer), view is at h0 (older) → AheadOfView
        let fact_v = VersionVector::empty()
            .with(id.clone(), VersionCoord::Content(h1));

        let mut coords = BTreeMap::new();
        coords.insert(id.clone(), VersionCoord::Content(h0));
        let view_v = ViewVector {
            coords,
            tombstoned: BTreeSet::new(),
        };

        assert_eq!(
            freshness(&fact_v, &view_v, &mut lin),
            Freshness::AheadOfView
        );
    }

    // -----------------------------------------------------------------------
    // Display impl smoke test
    // -----------------------------------------------------------------------

    #[test]
    fn freshness_display() {
        assert_eq!(format!("{}", Freshness::Current), "Current");
        assert_eq!(format!("{}", Freshness::Stale), "Stale");
        assert_eq!(format!("{}", Freshness::Orphaned), "Orphaned");
        assert_eq!(format!("{}", Freshness::Conflicted), "Conflicted");
        assert_eq!(format!("{}", Freshness::Unknown), "Unknown");
        assert_eq!(format!("{}", Freshness::AheadOfView), "AheadOfView");
    }
}
