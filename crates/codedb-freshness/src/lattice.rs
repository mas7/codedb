//! The join-semilattice over [`VersionVector`] parameterised by a
//! [`Lineage`] coordinate order.
//!
//! # Semilattice laws
//!
//! For all vectors `a`, `b`, `c` (using an equality-only [`Lineage`]):
//!
//! - **idempotent**: `join(a, a) == a`
//! - **commutative**: `join(a, b) == join(b, a)` (modulo `Ok`)
//! - **associative**: `join(join(a,b), c) == join(a, join(b,c))`
//! - **`leq` reflexive**: `leq(a, a)`
//! - **`leq` transitive**: `leq(a,b) ∧ leq(b,c) ⇒ leq(a,c)`
//! - **bottom**: `leq(bottom(), x)` for all `x`

use std::collections::BTreeMap;

use crate::lineage::{Cmp, Lineage};
use crate::vector::{InputId, VersionCoord, VersionVector};

// ---------------------------------------------------------------------------
// Conflict
// ---------------------------------------------------------------------------

/// Returned by [`join`] when two vectors assign incomparable coordinates to
/// the same [`InputId`].
///
/// An incomparable assignment represents a genuine fork in the version history
/// and cannot be resolved automatically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Conflict {
    /// The [`InputId`] whose coordinates are incomparable.
    pub id: InputId,
}

// ---------------------------------------------------------------------------
// bottom
// ---------------------------------------------------------------------------

/// The bottom element ⊥ of the semilattice.
///
/// Equivalent to [`VersionVector::empty`].  Every vector dominates ⊥.
pub fn bottom() -> VersionVector {
    VersionVector::empty()
}

// ---------------------------------------------------------------------------
// leq
// ---------------------------------------------------------------------------

/// `b` dominates `a` (`a ≤ b`) in the semilattice.
///
/// For every [`InputId`] present in `a`, `b` must carry the same-or-later
/// [`VersionCoord`] according to `lin.compare`.  Any id present only in `b`
/// is ignored (adding more information is always an advance).
///
/// Returns `true` if `a` is dominated by `b`.
pub fn leq(a: &VersionVector, b: &VersionVector, lin: &mut Lineage) -> bool {
    for (id, coord_a) in &a.entries {
        match b.entries.get(id) {
            None => return false, // b is missing an id that a has
            Some(coord_b) => {
                let cmp = lin.compare(coord_a, coord_b);
                match cmp {
                    // coord_a == coord_b or coord_a < coord_b: OK
                    Cmp::Equal | Cmp::XBeforeY => {}
                    // coord_b < coord_a: b is strictly behind on this id
                    Cmp::YBeforeX => return false,
                    // Incomparable or NotComparable: can't conclude dominance
                    Cmp::Incomparable | Cmp::NotComparable => return false,
                }
            }
        }
    }
    true
}

// ---------------------------------------------------------------------------
// join
// ---------------------------------------------------------------------------

/// Compute the least upper bound of `a` and `b` in the semilattice.
///
/// For each [`InputId`]:
/// - If it appears in only one vector, carry it through unchanged.
/// - If it appears in both, take the *later* coordinate per `lin.compare`.
/// - If the two coordinates are **incomparable** (a fork), return
///   `Err(Conflict { id })`.
/// - If the coordinates are **not comparable** (absent from the lineage),
///   treat them as equal-if-identical or return `Err(Conflict)` if they
///   differ.
pub fn join(
    a: &VersionVector,
    b: &VersionVector,
    lin: &mut Lineage,
) -> Result<VersionVector, Conflict> {
    let mut out: BTreeMap<InputId, VersionCoord> = BTreeMap::new();

    // Collect all ids from both.
    let all_ids: std::collections::BTreeSet<&InputId> =
        a.entries.keys().chain(b.entries.keys()).collect();

    for id in all_ids {
        let ca = a.entries.get(id);
        let cb = b.entries.get(id);
        let chosen = match (ca, cb) {
            (Some(c), None) => c.clone(),
            (None, Some(c)) => c.clone(),
            (Some(ca), Some(cb)) => {
                let cmp = lin.compare(ca, cb);
                match cmp {
                    Cmp::Equal => ca.clone(),
                    Cmp::XBeforeY => cb.clone(), // take the later one
                    Cmp::YBeforeX => ca.clone(),
                    Cmp::Incomparable => {
                        return Err(Conflict { id: id.clone() });
                    }
                    Cmp::NotComparable => {
                        // If the coords are identical we can still merge;
                        // otherwise this is an unresolvable conflict.
                        if ca == cb {
                            ca.clone()
                        } else {
                            return Err(Conflict { id: id.clone() });
                        }
                    }
                }
            }
            (None, None) => unreachable!("id collected from one of the maps"),
        };
        out.insert(id.clone(), chosen);
    }

    Ok(VersionVector { entries: out })
}

// ---------------------------------------------------------------------------
// Tests — deterministic + proptest lattice laws
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lineage::Lineage;
    use crate::vector::{InputId, VersionCoord, VersionVector};
    use codedb_store::Hash;
    use proptest::prelude::*;

    // -----------------------------------------------------------------------
    // Helpers
    // -----------------------------------------------------------------------

    fn h(b: &[u8]) -> Hash {
        Hash::of(b)
    }

    fn c(b: &[u8]) -> VersionCoord {
        VersionCoord::Content(h(b))
    }

    fn id_a() -> InputId {
        InputId::File(codedb_view::version::RepoPath::new("a.rs"))
    }
    fn id_b() -> InputId {
        InputId::File(codedb_view::version::RepoPath::new("b.rs"))
    }

    // Equality-only lineage for pure law tests.
    fn trivial() -> Lineage {
        Lineage::empty()
    }

    // -----------------------------------------------------------------------
    // bottom ≤ x
    // -----------------------------------------------------------------------

    #[test]
    fn bottom_leq_any() {
        let x = VersionVector::empty()
            .with(id_a(), c(b"v1"))
            .with(id_b(), c(b"v2"));
        assert!(leq(&bottom(), &x, &mut trivial()));
    }

    #[test]
    fn bottom_leq_bottom() {
        assert!(leq(&bottom(), &bottom(), &mut trivial()));
    }

    // -----------------------------------------------------------------------
    // leq reflexive
    // -----------------------------------------------------------------------

    #[test]
    fn leq_reflexive() {
        let v = VersionVector::empty().with(id_a(), c(b"v1"));
        assert!(leq(&v, &v, &mut trivial()));
    }

    // -----------------------------------------------------------------------
    // join idempotent
    // -----------------------------------------------------------------------

    #[test]
    fn join_idempotent() {
        let v = VersionVector::empty()
            .with(id_a(), c(b"v1"))
            .with(id_b(), c(b"v2"));
        let j = join(&v, &v, &mut trivial()).unwrap();
        assert_eq!(j, v);
    }

    // -----------------------------------------------------------------------
    // join commutative (on non-conflicting vectors)
    // -----------------------------------------------------------------------

    #[test]
    fn join_commutative_disjoint() {
        let a = VersionVector::empty().with(id_a(), c(b"v1"));
        let b = VersionVector::empty().with(id_b(), c(b"v2"));
        let ab = join(&a, &b, &mut trivial()).unwrap();
        let ba = join(&b, &a, &mut trivial()).unwrap();
        assert_eq!(ab, ba);
    }

    // -----------------------------------------------------------------------
    // join associative (on non-conflicting vectors)
    // -----------------------------------------------------------------------

    #[test]
    fn join_associative_disjoint() {
        let id_c = InputId::Extractor;
        let a = VersionVector::empty().with(id_a(), c(b"v1"));
        let b = VersionVector::empty().with(id_b(), c(b"v2"));
        let cv = VersionVector::empty().with(id_c, c(b"v3"));
        let ab_c = join(&join(&a, &b, &mut trivial()).unwrap(), &cv, &mut trivial()).unwrap();
        let a_bc = join(&a, &join(&b, &cv, &mut trivial()).unwrap(), &mut trivial()).unwrap();
        assert_eq!(ab_c, a_bc);
    }

    // -----------------------------------------------------------------------
    // Conflict on incomparable same-id coords
    // -----------------------------------------------------------------------

    #[test]
    fn join_conflict_on_same_id_different_unknown_coords() {
        // In trivial Lineage, c(b"v1") and c(b"v2") are NotComparable and
        // differ, so join must return Err(Conflict).
        let a = VersionVector::empty().with(id_a(), c(b"v1"));
        let b = VersionVector::empty().with(id_a(), c(b"v2"));
        let result = join(&a, &b, &mut trivial());
        assert!(result.is_err(), "expected Conflict, got Ok");
        assert_eq!(result.unwrap_err().id, id_a());
    }

    // -----------------------------------------------------------------------
    // join with ordered lineage: later coord wins
    // -----------------------------------------------------------------------

    #[test]
    fn join_takes_later_coord() {
        let mut lin = Lineage::empty();
        lin.add_edge(c(b"v1"), c(b"v2"));

        let a = VersionVector::empty().with(id_a(), c(b"v1"));
        let b = VersionVector::empty().with(id_a(), c(b"v2"));
        let j = join(&a, &b, &mut lin).unwrap();
        assert_eq!(j.coord(&id_a()), Some(&c(b"v2")));
    }

    #[test]
    fn join_incomparable_yields_conflict() {
        let mut lin = Lineage::empty();
        // Fork: v0 → v1 and v0 → v2; v1 ∥ v2
        lin.add_edge(c(b"v0"), c(b"v1"));
        lin.add_edge(c(b"v0"), c(b"v2"));

        let a = VersionVector::empty().with(id_a(), c(b"v1"));
        let b = VersionVector::empty().with(id_a(), c(b"v2"));
        let result = join(&a, &b, &mut lin);
        assert!(result.is_err());
    }

    // -----------------------------------------------------------------------
    // leq with ordered lineage
    // -----------------------------------------------------------------------

    #[test]
    fn leq_with_lineage() {
        let mut lin = Lineage::empty();
        lin.add_edge(c(b"v1"), c(b"v2"));

        let old_vv = VersionVector::empty().with(id_a(), c(b"v1"));
        let new_vv = VersionVector::empty().with(id_a(), c(b"v2"));
        assert!(leq(&old_vv, &new_vv, &mut lin));
        assert!(!leq(&new_vv, &old_vv, &mut lin));
    }

    // -----------------------------------------------------------------------
    // Proptest lattice laws with equality-only (trivial) Lineage
    //
    // We generate VersionVectors over a small shared-id/shared-coord domain
    // so many vectors will share ids with the same coord, enabling non-trivial
    // joins while keeping conflicts predictable.
    // -----------------------------------------------------------------------

    /// A tiny domain: 3 possible ids × 3 possible coords.
    /// Vectors are generated as subsets of (id, coord) pairs.
    fn arb_vv() -> impl Strategy<Value = VersionVector> {
        // id index 0..3, coord index 0..3 — same coord index means same coord
        // value, so same-id pairs will often match (idempotent / commutative
        // friendly).
        let entry = (0usize..3, 0usize..3);
        prop::collection::vec(entry, 0..4).prop_map(|pairs| {
            let ids = [
                InputId::Extractor,
                InputId::Resolver,
                InputId::File(codedb_view::version::RepoPath::new("x.rs")),
            ];
            let coords = [c(b"ca"), c(b"cb"), c(b"cc")];
            let mut vv = VersionVector::empty();
            for (i, j) in pairs {
                vv = vv.with(ids[i].clone(), coords[j].clone());
            }
            vv
        })
    }

    proptest! {
        // join(a, a) == a
        #[test]
        fn prop_join_idempotent(a in arb_vv()) {
            let j = join(&a, &a, &mut trivial());
            // With trivial lineage + same coords, join(a,a) is always Ok.
            prop_assume!(j.is_ok());
            prop_assert_eq!(j.unwrap(), a);
        }

        // join(a, b) == join(b, a) (when both succeed)
        #[test]
        fn prop_join_commutative(a in arb_vv(), b in arb_vv()) {
            let ab = join(&a, &b, &mut trivial());
            let ba = join(&b, &a, &mut trivial());
            match (ab, ba) {
                (Ok(ab), Ok(ba)) => prop_assert_eq!(ab, ba),
                (Err(_), Err(_)) => {} // both conflict: commutative at the error level
                (Ok(_), Err(_)) | (Err(_), Ok(_)) => prop_assert!(false, "commutativity violated"),
            }
        }

        // join(join(a,b), c) == join(a, join(b,c)) (when all succeed)
        #[test]
        fn prop_join_associative(a in arb_vv(), b in arb_vv(), c in arb_vv()) {
            let ab = join(&a, &b, &mut trivial());
            let bc = join(&b, &c, &mut trivial());
            match (ab, bc) {
                (Ok(ab), Ok(bc)) => {
                    let ab_c = join(&ab, &c, &mut trivial());
                    let a_bc = join(&a, &bc, &mut trivial());
                    match (ab_c, a_bc) {
                        (Ok(l), Ok(r)) => prop_assert_eq!(l, r),
                        (Err(_), Err(_)) => {}
                        _ => prop_assert!(false, "associativity violated"),
                    }
                }
                _ => {} // partial join failed; skip
            }
        }

        // leq(a, a) (reflexive)
        #[test]
        fn prop_leq_reflexive(a in arb_vv()) {
            prop_assert!(leq(&a, &a, &mut trivial()));
        }

        // leq(bottom(), x) for all x
        #[test]
        fn prop_leq_bottom_least(x in arb_vv()) {
            prop_assert!(leq(&bottom(), &x, &mut trivial()));
        }

        // leq transitivity: leq(a,b) ∧ leq(b,c) ⇒ leq(a,c)
        #[test]
        fn prop_leq_transitive(a in arb_vv(), b in arb_vv(), c in arb_vv()) {
            if leq(&a, &b, &mut trivial()) && leq(&b, &c, &mut trivial()) {
                prop_assert!(leq(&a, &c, &mut trivial()));
            }
        }

        // leq antisymmetry: leq(a,b) ∧ leq(b,a) ⇒ a==b (on trivial Lineage
        // where same coord = same coord)
        #[test]
        fn prop_leq_antisymmetric(a in arb_vv(), b in arb_vv()) {
            if leq(&a, &b, &mut trivial()) && leq(&b, &a, &mut trivial()) {
                prop_assert_eq!(a, b);
            }
        }
    }
}
