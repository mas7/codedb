//! Materializes an `OverlayDelta` into an equivalent full-rebuild `Indexes`.
//!
//! [`effective_facts`] merges the base [`Indexes`] with an [`OverlayDelta`] by:
//!
//! 1. Collecting every fact id that is shadowed (stale) in the delta.
//! 2. Starting from the base snapshot facts, filtering out any shadowed ids.
//! 3. Adding the new facts from the delta.
//!
//! The result is a `Loaded` suitable for passing directly to the resolver,
//! producing the same edges a full rebuild would.

use std::collections::HashSet;

use codedb_extract::facts::{ImportFact, RangeFact, RefOccurrenceFact, SymbolFact};
use codedb_query::index::Indexes;
use codedb_resolve::Loaded;

use crate::{
    delta::{OverlayDelta, OverlayFact},
    shadow::ShadowFact,
};

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Merge `base` indexes with `delta` into an effective [`Loaded`] fact set.
///
/// The returned [`Loaded`] reflects the state of the repository after applying
/// the single-file overlay described by `delta`:
///
/// - All facts from the base snapshot whose ids do **not** appear in
///   `delta.shadows` are carried forward.
/// - All new facts in `delta.new_facts` are appended.
/// - The snapshot root is taken from `base.root`.
///
/// # Ranges
///
/// Because [`Indexes`] stores [`RangeEntry`] proxies rather than raw
/// [`RangeFact`]s, we reconstruct minimal `RangeFact`s for symbols that are
/// NOT shadowed using their byte-span from the `ranges_by_file` index.
/// This is sufficient for the resolver's range-based `innermost_enclosing`
/// lookup (which only needs `file`, `start_byte`, and `end_byte`).  The
/// line/column fields are filled with zeros; they do not affect the fact id
/// or any resolver logic.
///
/// # Complexity
///
/// Linear in the total number of facts plus shadow records.
///
/// [`RangeEntry`]: codedb_query::index::RangeEntry
#[must_use]
pub fn effective_facts(base: &Indexes, delta: &OverlayDelta) -> Loaded {
    // Step 1: collect all shadowed (stale) fact ids into a HashSet for O(1) lookup.
    let shadowed: HashSet<codedb_store::Hash> = delta
        .shadows
        .iter()
        .map(|sh| match sh {
            ShadowFact::SupersededBy { old, .. }
            | ShadowFact::InvalidatedBy { old, .. }
            | ShadowFact::MovedSource { old, .. } => *old,
        })
        .collect();

    // Step 2: carry forward base facts that are not shadowed.
    let mut symbols: Vec<SymbolFact> = base
        .symbols
        .values()
        .filter(|s| !shadowed.contains(&s.id))
        .cloned()
        .collect();

    let mut imports: Vec<ImportFact> = base
        .imports
        .iter()
        .filter(|i| !shadowed.contains(&i.id))
        .cloned()
        .collect();

    let mut refs: Vec<RefOccurrenceFact> = base
        .refs
        .iter()
        .filter(|r| !shadowed.contains(&r.id))
        .cloned()
        .collect();

    // Step 3: reconstruct RangeFacts for surviving (non-shadowed) symbols.
    //
    // The resolver's `build_encloser_index` needs `loaded.range(sym.def_range)`
    // to find which function body contains a call-site ref occurrence.  The
    // `Indexes` type stores `RangeEntry { start, end, symbol }` rather than
    // raw `RangeFact`s, but we can reconstruct the `RangeFact` because the
    // id is computed solely from `(file, start_byte, end_byte)` — the
    // line/column fields are non-identity and can be zeroed.
    let mut ranges: Vec<RangeFact> = Vec::new();

    for (file_id, entries) in &base.ranges_by_file {
        for entry in entries {
            // Only include ranges for symbols that survived the shadow filter.
            if shadowed.contains(&entry.symbol) {
                continue;
            }
            // Reconstruct a RangeFact whose id matches `sym.def_range`.
            // The `RangeFact::new` id = Hash(file_id, start_byte, end_byte).
            // This is exactly the id that `SymbolFact.def_range` was set to
            // during extraction (see `walk.rs`'s `mk_range`).
            let range = RangeFact::new(
                *file_id,
                entry.start,
                entry.end,
                0, // start_line — non-identity, zero is fine
                0, // start_col — non-identity
                0, // end_line — non-identity
                0, // end_col — non-identity
            );
            ranges.push(range);
        }
    }

    // Step 4: append new facts from the delta.
    for fact in &delta.new_facts {
        match fact {
            OverlayFact::Symbol(s) => symbols.push(s.clone()),
            OverlayFact::Import(i) => imports.push(i.clone()),
            OverlayFact::Ref(r) => refs.push(r.clone()),
            OverlayFact::Range(r) => ranges.push(r.clone()),
            // File facts and Edge facts are handled by the indexes layer,
            // not by the Loaded resolver input.
            OverlayFact::File(_) | OverlayFact::Edge(_) => {}
        }
    }

    // Step 5: construct the Loaded with the merged fact sets.
    Loaded::from_parts(symbols, imports, refs, ranges, base.root)
}
