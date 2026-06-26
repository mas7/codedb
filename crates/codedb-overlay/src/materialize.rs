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
//!
//! When a `(ObjectStore, root Hash)` pair is supplied, the full `RangeFact`
//! set is loaded directly from the store (including call-site ranges).  This
//! ensures that the resolver's `build_encloser_index` can locate which
//! function body contains a call-site ref occurrence, making the incremental
//! `Calls`-edge derivation identical to a full rebuild.

use std::collections::HashSet;

use codedb_extract::facts::{ImportFact, RangeFact, RefOccurrenceFact, SymbolFact};
use codedb_query::index::Indexes;
use codedb_resolve::{load_snapshot, Loaded};
use codedb_store::{Hash, ObjectStore};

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
/// When `store_root` is `Some((os, root))`, all [`RangeFact`]s (including
/// call-site ranges) are loaded directly from the object store.  This is the
/// correct path for incremental re-resolution: without call-site ranges the
/// resolver cannot find which function body encloses a call-site ref, so
/// `Calls` edges would be missing from the incremental output.
///
/// When `store_root` is `None`, the fallback reconstructs minimal def-range
/// `RangeFact`s from the `Indexes.ranges_by_file` proxy entries.  This is
/// sufficient for tests or contexts where the store is unavailable, but means
/// call-site-range-dependent `Calls` edges may not be produced.
///
/// # Complexity
///
/// Linear in the total number of facts plus shadow records (plus one store
/// scan when `store_root` is `Some`).
///
/// [`RangeEntry`]: codedb_query::index::RangeEntry
#[must_use]
pub fn effective_facts(base: &Indexes, delta: &OverlayDelta) -> Loaded {
    effective_facts_with_store(base, delta, None)
}

/// Like [`effective_facts`], but accepts an optional `(ObjectStore, root Hash)`
/// pair for loading the full `RangeFact` set (including call-site ranges).
///
/// Pass `Some((&os, root))` from `resolve_incident` to ensure `Calls` edges
/// are derived correctly in the incremental path.  Pass `None` to fall back
/// to the def-range-only reconstruction (safe for tests without a store).
#[must_use]
pub fn effective_facts_with_store(
    base: &Indexes,
    delta: &OverlayDelta,
    store_root: Option<(&ObjectStore, Hash)>,
) -> Loaded {
    // Step 1: collect all shadowed (stale) fact ids into a HashSet for O(1) lookup.
    let shadowed: HashSet<Hash> = delta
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

    // Step 3: build the range set for surviving (non-shadowed) facts.
    //
    // The resolver's `build_encloser_index` needs `loaded.range(occ.range)` to
    // find which function body contains a call-site ref occurrence.  Two paths:
    //
    // (A) Full path (store_root = Some): load ALL RangeFacts from the store.
    //     This includes call-site ranges that are NOT stored in Indexes, so
    //     Calls edges can be derived correctly.  Shadowed ranges are filtered out.
    //
    // (B) Fallback (store_root = None): reconstruct def-range-only RangeFacts
    //     from Indexes.ranges_by_file proxies.  Call-site ranges are absent, so
    //     Calls edges from standalone-fn call-sites may not be produced.
    let mut ranges: Vec<RangeFact> = if let Some((os, root)) = store_root {
        // Path (A): load the full range set from the store.
        let full_ranges = load_snapshot(os, root)
            .map(|loaded| loaded.ranges)
            .unwrap_or_default();
        full_ranges
            .into_iter()
            .filter(|r| !shadowed.contains(&r.id))
            .collect()
    } else {
        // Path (B): reconstruct def-range-only proxies.
        //
        // The `RangeFact::new` id = Hash(file_id, start_byte, end_byte).
        // This is exactly the id that `SymbolFact.def_range` was set to
        // during extraction (see `walk.rs`'s `mk_range`).  Line/col fields
        // are non-identity and are zeroed here.
        let mut v = Vec::new();
        for (file_id, entries) in &base.ranges_by_file {
            for entry in entries {
                if shadowed.contains(&entry.symbol) {
                    continue;
                }
                let range = RangeFact::new(
                    *file_id,
                    entry.start,
                    entry.end,
                    0, // start_line — non-identity, zero is fine
                    0, // start_col — non-identity
                    0, // end_line — non-identity
                    0, // end_col — non-identity
                );
                v.push(range);
            }
        }
        v
    };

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
