//! Incident detection: identifies which stale facts an overlay delta shadows.
//!
//! [`resolve_incident`] shadows all stale edges (intra-file and cross-file)
//! produced by an overlay delta and emits newly-resolved edges.
//!
//! This is the Task 4 resolution pass deferred from `extract.rs`:
//!
//! 1. Shadow all old intra-file edges for the changed file.
//! 2. Shadow all cross-file edges that touch the changed file.
//! 3. Re-run the full resolver pipeline on the merged effective fact set.
//! 4. Emit all newly-resolved edges (intra- and cross-file alike).
//!
//! [`ShadowFact`]: crate::shadow::ShadowFact

use std::collections::{BTreeMap, HashSet};

use codedb_query::index::Indexes;
use codedb_resolve::{build_scopes, derive_implements_trait, derive_tests_covers, resolve_edges};
use codedb_store::{Hash, ObjectStore};
use codedb_view::{stamp::ViewStamp, version::RepoPath};

use crate::{
    delta::{OverlayDelta, OverlayFact},
    materialize::effective_facts_with_store,
    shadow::ShadowFact,
    view_facts::{cross_file_incident, file_owned},
};

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Re-resolve all edges touched by a changed file and update `delta` in place.
///
/// # What this does
///
/// 1. Collects ALL old edge ids that are owned by or incident to `path`:
///    - Intra-file edges (both endpoints in `path`) via [`file_owned`].
///    - Cross-file edges and external ref-occurrence ids via [`cross_file_incident`].
/// 2. Shadows all those old edges (`SupersededBy { old==new }` or `InvalidatedBy`).
/// 3. Builds the effective merged fact set via [`effective_facts_with_store`].
/// 4. Re-runs the full resolver pipeline (`resolve_edges` + `derive_implements_trait`
///    + `derive_tests_covers`) on the merged facts.
/// 5. Appends all newly-resolved edges to `delta.new_facts` (edges whose logical
///    id was not in the old edge set are genuinely new; edges whose id matches an
///    old one are already represented by a `SupersededBy` shadow).
///
/// The `in_view` stamp is derived from the changed file's [`FileVersion`] in
/// `delta`, matching the convention in `extract.rs`.
///
/// # `store_root` parameter
///
/// When `store_root` is `Some((&os, root))`, the full `RangeFact` set
/// (including call-site ranges for unchanged files) is loaded from the object
/// store and used to build the merged `Loaded`.  This is required for the
/// resolver's `build_encloser_index` to locate function-body enclosers for
/// call-site ref occurrences, enabling correct `Calls`-edge derivation.
///
/// Pass `None` to fall back to the def-range-only reconstruction (safe for
/// tombstones or contexts where the store is unavailable, but `Calls` edges
/// from standalone-fn call-sites may be absent).
///
/// # Note on re-resolution approach
///
/// This implementation uses a **full effective-set re-resolve**: it feeds
/// the complete merged fact set to the resolver and takes its output as the
/// new ground truth.  This is correct but not minimal.  A minimal
/// incident-only resolver is left for a future phase.
///
/// [`file_owned`]: crate::view_facts::file_owned
/// [`cross_file_incident`]: crate::view_facts::cross_file_incident
/// [`FileVersion`]: codedb_view::version::FileVersion
pub fn resolve_incident(
    path: &RepoPath,
    delta: &mut OverlayDelta,
    ix: &Indexes,
    store_root: Option<(&ObjectStore, Hash)>,
) {
    // ------------------------------------------------------------------
    // Step 1a: collect ALL old intra-file edge ids for `path`.
    // ------------------------------------------------------------------
    let owned = file_owned(ix, path);

    // ------------------------------------------------------------------
    // Step 1b: collect cross-file incident edge ids and external refs.
    // ------------------------------------------------------------------
    let incident = cross_file_incident(ix, path);

    // If neither intra-file edges nor incident exist, there is nothing to
    // shadow or re-resolve — return early.
    if owned.intra_edges.is_empty()
        && incident.edges.is_empty()
        && incident.external_refs.is_empty()
    {
        return;
    }

    // Build the full set of old edge ids to shadow.
    let mut old_edge_ids: HashSet<Hash> = HashSet::new();
    old_edge_ids.extend(owned.intra_edges.iter().copied());
    old_edge_ids.extend(incident.edges.iter().copied());

    // ------------------------------------------------------------------
    // Step 2: build effective merged fact set.
    // ------------------------------------------------------------------
    let loaded = effective_facts_with_store(ix, delta, store_root);

    // ------------------------------------------------------------------
    // Step 3: re-run the full resolver pipeline.
    // ------------------------------------------------------------------
    let scopes = build_scopes(&loaded);
    let mut new_edges = resolve_edges(&loaded, &scopes);

    let impl_edges = derive_implements_trait(&loaded, &scopes);
    new_edges.extend(impl_edges);

    let test_edges = derive_tests_covers(&loaded, &new_edges, 2);
    new_edges.extend(test_edges);

    // Build a set of new edge ids for O(1) lookup.
    let new_edge_ids: HashSet<Hash> = new_edges.iter().map(|e| e.id).collect();

    // ------------------------------------------------------------------
    // Step 4: build the scoped ViewStamp for the changed file.
    // ------------------------------------------------------------------
    let in_view = {
        let mut map: BTreeMap<RepoPath, codedb_view::version::FileVersion> = BTreeMap::new();
        map.insert(delta.file_version.path.clone(), delta.file_version.clone());
        ViewStamp::of(&map)
    };

    // ------------------------------------------------------------------
    // Step 5a: shadow all old touched edges.
    // ------------------------------------------------------------------
    for old_edge_id in &old_edge_ids {
        if new_edge_ids.contains(old_edge_id) {
            // Same logical edge still exists — emit SupersededBy { old == new }
            // to signal "still valid, re-validated at this view stamp".
            delta.shadows.push(ShadowFact::SupersededBy {
                old: *old_edge_id,
                new: *old_edge_id,
                in_view: in_view.clone(),
            });
        } else {
            // Edge no longer exists after the change.
            delta.shadows.push(ShadowFact::InvalidatedBy {
                old: *old_edge_id,
                cause: delta.file_version.clone(),
                in_view: in_view.clone(),
            });
        }
    }

    // ------------------------------------------------------------------
    // Step 5b: append genuinely new edges to delta.new_facts.
    // ------------------------------------------------------------------
    // An edge whose id was NOT in old_edge_ids is genuinely new.  An edge whose
    // id WAS in old_edge_ids is represented by a SupersededBy shadow and does
    // not need to be re-added.
    //
    // Membership against the growing `new_facts` vec is done through a HashSet
    // seeded with the ids already present, then updated on each insert.  This
    // keeps the pass O(n) — a prior `new_facts.iter().any(..)` per edge made it
    // O(n²) over the full re-resolved edge set (the dominant per-edit cost).
    let mut present_ids: HashSet<Hash> = delta.new_facts.iter().map(|f| f.id()).collect();
    for edge in &new_edges {
        if !old_edge_ids.contains(&edge.id) && present_ids.insert(edge.id) {
            delta.new_facts.push(OverlayFact::Edge(edge.clone()));
        }
    }

    // Step 5c: external ref-occurrence ids.
    //
    // External refs (ref occurrences in OTHER files whose text matches a name
    // defined by `path`) are NOT shadowed as facts — the ref occurrence itself
    // is still valid (the other file hasn't changed).  Only the EDGES those
    // refs produce may become stale, and those are handled as cross-file
    // edges in Step 5a.
    //
    // Shadowing the ref occurrence ID would incorrectly exclude it from the
    // effective Loaded fed to the resolver, preventing the re-resolution from
    // producing the new edges.
    let _ = &incident.external_refs; // retained for potential future use
}
