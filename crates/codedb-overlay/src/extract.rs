//! Single-file re-extraction that produces an `OverlayDelta`.
//!
//! [`extract_into_overlay`] is the main entry point.  Given the new content
//! for a single file (or a tombstone signal), the current effective view, and
//! the in-memory indexes, it:
//!
//! 1. Builds a fresh [`FileVersion`] at the Editor layer.
//! 2. Runs [`codedb_extract::walk_file`] on the new bytes (or produces an
//!    empty fact set for a tombstone).
//! 3. Queries the existing indexes for the file-owned fact ids that are now
//!    stale.
//! 4. Computes [`ShadowFact`]s:
//!    - Symbols whose `name_path` survives in the new extraction → [`ShadowFact::SupersededBy`].
//!    - Symbols whose `name_path` is gone (deleted or tombstoned) → [`ShadowFact::InvalidatedBy`].
//!    - All old ranges, imports, and ref-occurrences (byte-derived) →
//!      [`ShadowFact::InvalidatedBy`] (new ones are in `new_facts`).
//!    - The old [`FileFact`] → [`ShadowFact::SupersededBy`] for bytes or
//!      [`ShadowFact::InvalidatedBy`] for a tombstone.
//!
//! Intra-file edge shadows are deferred to Task 4's resolution pass.
//!
//! [`ShadowFact`]: crate::shadow::ShadowFact

use codedb_extract::{
    facts::{RefKind, SymbolKind},
    walk::walk_file,
};
use codedb_query::index::Indexes;
use codedb_resolve::Endpoint;
use codedb_store::{Hash, ObjectStore};
use codedb_view::{
    effective::EffectiveView,
    stamp::ViewStamp,
    version::{FileState, FileVersion, LayerKind, RepoPath, TOMBSTONE_HASH},
};

use crate::{
    delta::{BufferInput, OverlayDelta, OverlayFact},
    incident::resolve_incident,
    shadow::ShadowFact,
    view_facts::file_owned,
};

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Re-extract one changed file and produce an [`OverlayDelta`].
///
/// # Parameters
///
/// - `path` — the repo-relative path of the changed file.
/// - `input` — either live file bytes ([`BufferInput::Bytes`]) or a deletion
///   signal ([`BufferInput::Tombstone`]).
/// - `view` — the current [`EffectiveView`] (used to derive the `layer_seq`
///   for the new `FileVersion` and to build the scoped [`ViewStamp`]).
/// - `ix` — the current in-memory [`Indexes`] (used to identify stale facts
///   that must be shadowed).
/// - `store_root` — optional `(ObjectStore, root Hash)` for loading the full
///   `RangeFact` set (including call-site ranges) from the durable snapshot.
///   Pass `Some((&os, ix.root))` to enable correct `Calls`-edge derivation in
///   the incremental re-resolution pass.  Pass `None` to use the def-range-only
///   fallback (sufficient when call-site ranges are not needed).
///
/// # Returns
///
/// An [`OverlayDelta`] whose `new_facts` contains every fact produced from
/// the new content (empty for a tombstone) and whose `shadows` contains a
/// [`ShadowFact`] for every stale fact from the previous snapshot.
///
/// Intra-file edge shadows are **not** emitted here; that is deferred to the
/// Task 4 resolution pass.
#[must_use]
pub fn extract_into_overlay(
    path: RepoPath,
    input: BufferInput,
    view: &EffectiveView,
    ix: &Indexes,
    store_root: Option<(&ObjectStore, Hash)>,
) -> OverlayDelta {
    // ------------------------------------------------------------------
    // Step 1: build the new FileVersion at the Editor layer.
    // ------------------------------------------------------------------
    let (content_hash, state) = match &input {
        BufferInput::Bytes(b) => (Hash::of(b), FileState::Present),
        BufferInput::Tombstone => (*TOMBSTONE_HASH, FileState::Tombstone),
    };

    // layer_seq = existing Editor seq for this path + 1, else 1.
    let layer_seq: u64 = view
        .resolved
        .get(&path)
        .filter(|fv| fv.layer == LayerKind::Editor)
        .map(|fv| fv.layer_seq + 1)
        .unwrap_or(1);

    let new_fv = FileVersion {
        path: path.clone(),
        content_hash,
        layer: LayerKind::Editor,
        layer_seq,
        state,
    };

    // ------------------------------------------------------------------
    // Step 2: extract new facts from the bytes (empty for tombstone).
    // ------------------------------------------------------------------
    let new_owned_facts: Vec<OverlayFact> = match &input {
        BufferInput::Bytes(b) => {
            // Convert bytes to str (lossy — same as walk_file's internal encoding).
            let src = String::from_utf8_lossy(b);
            let extracted = walk_file(path.as_str(), src.as_bytes());

            let mut facts: Vec<OverlayFact> = Vec::new();
            facts.push(OverlayFact::File(extracted.file));
            for sym in extracted.symbols {
                facts.push(OverlayFact::Symbol(sym));
            }
            for range in extracted.ranges {
                facts.push(OverlayFact::Range(range));
            }
            for import in extracted.imports {
                facts.push(OverlayFact::Import(import));
            }
            for r in extracted.refs {
                facts.push(OverlayFact::Ref(r));
            }
            facts
        }
        BufferInput::Tombstone => Vec::new(),
    };

    // ------------------------------------------------------------------
    // Step 3: identify stale file-owned facts in the current indexes.
    // ------------------------------------------------------------------
    let old_owned = file_owned(ix, &path);

    // ------------------------------------------------------------------
    // Step 4: build a scoped ViewStamp over `path`.
    // ------------------------------------------------------------------
    let in_view = ViewStamp::for_scope(&view.resolved, std::slice::from_ref(&path));

    // ------------------------------------------------------------------
    // Step 5: compute ShadowFacts.
    // ------------------------------------------------------------------
    let mut shadows: Vec<ShadowFact> = Vec::new();

    // Build a name_path → new-symbol-id map from the fresh extraction so we
    // can match old symbols by name_path for the SupersededBy case.
    let new_sym_by_name_path: std::collections::HashMap<&str, Hash> = new_owned_facts
        .iter()
        .filter_map(|f| match f {
            OverlayFact::Symbol(s) => Some((s.name_path.as_str(), s.id)),
            _ => None,
        })
        .collect();

    // Old FileFact shadow: SupersededBy if Bytes, InvalidatedBy if Tombstone.
    if let Some(&old_file_id) = ix.path_to_file.get(path.as_str()) {
        match &input {
            BufferInput::Bytes(_) => {
                // Find the new FileFact id from the new_owned_facts.
                let new_file_id = new_owned_facts.iter().find_map(|f| match f {
                    OverlayFact::File(ff) => Some(ff.id),
                    _ => None,
                });
                if let Some(new_id) = new_file_id {
                    shadows.push(ShadowFact::SupersededBy {
                        old: old_file_id,
                        new: new_id,
                        in_view: in_view.clone(),
                    });
                } else {
                    // Extraction produced no FileFact (shouldn't happen for Bytes).
                    shadows.push(ShadowFact::InvalidatedBy {
                        old: old_file_id,
                        cause: new_fv.clone(),
                        in_view: in_view.clone(),
                    });
                }
            }
            BufferInput::Tombstone => {
                shadows.push(ShadowFact::InvalidatedBy {
                    old: old_file_id,
                    cause: new_fv.clone(),
                    in_view: in_view.clone(),
                });
            }
        }
    }

    // Old symbol shadows: SupersededBy if same name_path exists in new, else InvalidatedBy.
    for &old_sym_id in &old_owned.symbols {
        // Look up the old symbol's name_path.
        let old_name_path = ix
            .symbols
            .get(&old_sym_id)
            .map(|s| s.name_path.as_str())
            .unwrap_or("");

        if let Some(&new_sym_id) = new_sym_by_name_path.get(old_name_path) {
            shadows.push(ShadowFact::SupersededBy {
                old: old_sym_id,
                new: new_sym_id,
                in_view: in_view.clone(),
            });
        } else {
            shadows.push(ShadowFact::InvalidatedBy {
                old: old_sym_id,
                cause: new_fv.clone(),
                in_view: in_view.clone(),
            });
        }
    }

    // Old range shadows: the `Indexes` exposes `RangeEntry.symbol` (a symbol id)
    // as the range-fact proxy — not the raw `RangeFact` id.  Those ids are
    // already covered by the symbol loop above.  Emitting a second shadow for
    // the same hash would create conflicting `SupersededBy` + `InvalidatedBy`
    // records for the same id, which is incorrect.
    //
    // Raw `RangeFact` ids are byte-derived and cannot be recovered from the
    // current `Indexes` representation; their shadowing is therefore deferred
    // to Task 4, which operates on the full fact store.

    // Old import shadows: all InvalidatedBy.
    for &old_import_id in &old_owned.imports {
        shadows.push(ShadowFact::InvalidatedBy {
            old: old_import_id,
            cause: new_fv.clone(),
            in_view: in_view.clone(),
        });
    }

    // Old ref-occurrence shadows: all InvalidatedBy.
    for &old_ref_id in &old_owned.refs {
        shadows.push(ShadowFact::InvalidatedBy {
            old: old_ref_id,
            cause: new_fv.clone(),
            in_view: in_view.clone(),
        });
    }

    // Intra-file edge shadows: deferred to Task 4's resolution pass.
    // `old_owned.intra_edges` is intentionally not processed here.

    // ------------------------------------------------------------------
    // Step 6: detect macro-related items — fail-closed.
    //
    // A file that contains a `macro_rules!` definition or a macro invocation
    // (`RefKind::MacroInvoke`) may generate items invisible to the byte
    // extractor.  We conservatively set `non_incremental = true` whenever:
    //
    // (a) A newly-extracted symbol has `SymbolKind::MacroRules`, OR
    // (b) A newly-extracted ref has `RefKind::MacroInvoke`, OR
    // (c) The resolved incident facts contain an `Endpoint::Opaque` endpoint
    //     for any of the file's refs in the existing index (meaning the old
    //     snapshot already couldn't fully see the macro expansion).
    //
    // This is intentionally conservative (false-positives are safe
    // over-flagging; false-negatives are unsound).
    // ------------------------------------------------------------------
    let non_incremental = match &input {
        BufferInput::Tombstone => false,
        BufferInput::Bytes(_) => {
            // (a) MacroRules definition present in new extraction.
            let has_macro_def = new_owned_facts
                .iter()
                .any(|f| matches!(f, OverlayFact::Symbol(s) if s.kind == SymbolKind::MacroRules));

            // (b) Macro invocation in new extraction.
            let has_macro_invoke = new_owned_facts
                .iter()
                .any(|f| matches!(f, OverlayFact::Ref(r) if r.kind == RefKind::MacroInvoke));

            // (c) Opaque endpoint for any ref already in the index for this file.
            //
            // Check: does any ref occurrence owned by this file have a stored edge
            // to `Endpoint::Opaque` in `edges_out`?  This means the old snapshot
            // already could not see through a macro expansion at that call site.
            //
            // `edges_out` is keyed by the source endpoint id; for a ref occurrence,
            // the key IS the ref id.  We look up each file-owned ref's id directly.
            let file_id_opt = ix.path_to_file.get(path.as_str()).copied();
            let has_opaque_ref = file_id_opt.is_some_and(|file_id| {
                ix.refs.iter().filter(|r| r.file == file_id).any(|r| {
                    // Look up the edges emitted FROM this specific ref occurrence.
                    ix.edges_out.get(&r.id).is_some_and(|ers| {
                        ers.iter().any(|er| matches!(&er.other, Endpoint::Opaque))
                    })
                })
            });

            has_macro_def || has_macro_invoke || has_opaque_ref
        }
    };

    // ------------------------------------------------------------------
    // Assemble the delta (before the resolution pass).
    // ------------------------------------------------------------------
    let mut delta = OverlayDelta {
        new_facts: new_owned_facts,
        shadows,
        file_version: new_fv,
        non_incremental,
    };

    // ------------------------------------------------------------------
    // Task 4: resolve cross-file incident edges.
    // ------------------------------------------------------------------
    resolve_incident(&path, &mut delta, ix, store_root);

    delta
}
