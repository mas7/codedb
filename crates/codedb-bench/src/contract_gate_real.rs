//! Real-repo IMPACT contract gate: extends the seeded gate to run on real git
//! commits via half-apply isolation (Option A).
//!
//! This module is built incrementally (Tasks 1–6 in the implementation plan).
//! Task 1 is the only implemented task; Tasks 2–6 stubs will follow in subsequent
//! commits.

use codedb_context::contracts::ChangeKind;
use codedb_memory::change_fact::SymbolChangeKind;

/// Translate the mechanical symbol-change kind into the contract change kind.
///
/// Variant-for-variant identical: `contracts::ChangeKind` is a documented plain
/// copy of `SymbolChangeKind`. Translation is total and infallible; the exhaustive
/// `match` (no wildcard) is the compile-time proof.
// Tasks 2+ will call this; allow dead_code until then.
#[allow(dead_code)]
pub(crate) fn to_change_kind(k: &SymbolChangeKind) -> ChangeKind {
    match k {
        SymbolChangeKind::Added => ChangeKind::Added,
        SymbolChangeKind::Removed => ChangeKind::Removed,
        SymbolChangeKind::BodyModified => ChangeKind::BodyModified,
        SymbolChangeKind::SignatureModified => ChangeKind::SignatureModified,
        SymbolChangeKind::Moved => ChangeKind::Moved,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_context::contracts::ChangeKind;
    use codedb_memory::change_fact::SymbolChangeKind;

    /// Every `SymbolChangeKind` variant maps to the corresponding `ChangeKind`
    /// variant. The exhaustive `match` in `to_change_kind` (no wildcard arm) means
    /// the compiler enforces this at build time; this test makes the mapping
    /// observable at runtime for documentation and regression purposes.
    #[test]
    fn symbolchangekind_maps_one_to_one() {
        assert_eq!(to_change_kind(&SymbolChangeKind::Added), ChangeKind::Added);
        assert_eq!(
            to_change_kind(&SymbolChangeKind::Removed),
            ChangeKind::Removed
        );
        assert_eq!(
            to_change_kind(&SymbolChangeKind::BodyModified),
            ChangeKind::BodyModified
        );
        assert_eq!(
            to_change_kind(&SymbolChangeKind::SignatureModified),
            ChangeKind::SignatureModified
        );
        assert_eq!(to_change_kind(&SymbolChangeKind::Moved), ChangeKind::Moved);
    }
}
