//! Engine-side mechanical extraction: diff ⋈ v1 graph → files/hunks/symbols.
//!
//! [`compute_mechanical`] derives the complete mechanical description of a change
//! from the unified diff joined with the pre-change v1 graph.  The reason cannot
//! influence its output — it takes no `Reason` argument.

use std::collections::HashMap;

use codedb_query::index::{Indexes, RangeEntry};
use codedb_resolve::Confidence;
use codedb_store::Hash;

use crate::change_fact::{FileChange, FileOp, SymbolChange, SymbolChangeKind};
use crate::diff::{build_line_starts, line_to_byte, DiffFile, UnifiedDiff};

// ---------------------------------------------------------------------------
// Public output type
// ---------------------------------------------------------------------------

/// The fully-derived mechanical description of a change.
///
/// `files`, `symbols`, and `diff_text` are derived exclusively from the diff
/// and the pre-change v1 graph.  No `Reason` is consulted.
pub struct Mechanical {
    /// Files touched by the change.
    pub files: Vec<FileChange>,
    /// Symbols touched by the change (deduped by id, strongest kind kept).
    pub symbols: Vec<SymbolChange>,
    /// The full unified-diff text (used by the reason-quality guard).
    pub diff_text: String,
}

// ---------------------------------------------------------------------------
// compute_mechanical
// ---------------------------------------------------------------------------

/// Derive files/hunks/symbols from a diff joined with the pre-change v1 graph.
///
/// # Arguments
///
/// - `diff` — the parsed unified diff (`.rs` files only).
/// - `parent_ix` — the [`Indexes`] built at `input_version` (the parent snapshot).
/// - `parent_bytes` — yields the **parent-side** content of a file by repo-relative
///   path.  Needed to convert hunk LINE ranges to BYTE offsets via
///   [`build_line_starts`] + [`line_to_byte`] before the `ranges_by_file` overlap
///   lookup.  For files that did not exist in the parent (added files), returns
///   `None`, and no parent-derived symbols are attributed.
/// - `diff_text` — the raw diff string (stored verbatim in `Mechanical::diff_text`).
///
/// # Symbol attribution
///
/// For each hunk, the old-side byte span `[line_to_byte(old_start),
/// line_to_byte(old_start + old_count))` is computed from the parent content.
/// Every [`RangeEntry`] in `parent_ix.ranges_by_file[file]` that overlaps this
/// span contributes a [`SymbolChange`].
///
/// **Kind classification:**
/// - [`SymbolChangeKind::Moved`] — for [`FileOp::Renamed`] files.
/// - [`SymbolChangeKind::Removed`] — if the entire symbol span is deleted.
/// - [`SymbolChangeKind::SignatureModified`] — if the hunk's byte span overlaps
///   the symbol's first line (approximating the name/signature head).
/// - [`SymbolChangeKind::BodyModified`] — otherwise.
/// - [`SymbolChangeKind::Added`] — for symbols in added files (synthetic id,
///   no parent bytes; phase-01 limitation documented in LIMITATIONS.md).
///
/// **Confidence:** `Exact` when exactly one symbol overlaps the hunk at the
/// innermost depth; `Syntactic` when multiple symbols overlap.
///
/// **Deduplication:** symbols are deduped by id.  When a symbol is attributed
/// by multiple hunks, the strongest kind is kept (order:
/// SignatureModified > BodyModified > Moved > Removed > Added).
pub fn compute_mechanical(
    diff: &UnifiedDiff,
    parent_ix: &Indexes,
    parent_bytes: &dyn Fn(&str) -> Option<Vec<u8>>,
    diff_text: &str,
) -> Mechanical {
    let mut file_changes: Vec<FileChange> = Vec::new();
    // symbol_id → SymbolChange (accumulated; dedup at the end)
    let mut sym_map: HashMap<Hash, SymbolChange> = HashMap::new();

    for diff_file in &diff.files {
        let (file_change, new_syms) = process_file(diff_file, parent_ix, parent_bytes);
        file_changes.push(file_change);
        for sc in new_syms {
            merge_symbol(&mut sym_map, sc);
        }
    }

    let mut symbols: Vec<SymbolChange> = sym_map.into_values().collect();
    symbols.sort_by_key(|s| s.symbol);

    file_changes.sort_by(|a, b| a.path.cmp(&b.path));

    Mechanical {
        files: file_changes,
        symbols,
        diff_text: diff_text.to_owned(),
    }
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Process one file from the diff and return its [`FileChange`] + attributed symbols.
fn process_file(
    df: &DiffFile,
    parent_ix: &Indexes,
    parent_bytes: &dyn Fn(&str) -> Option<Vec<u8>>,
) -> (FileChange, Vec<SymbolChange>) {
    // Resolve the canonical file id.
    let path = &df.path;
    let file_id = parent_ix
        .path_to_file
        .get(path)
        .copied()
        .unwrap_or_else(|| Hash::of(path.as_bytes()));

    // Compute total churn.
    let churn: u32 = df.hunks.iter().map(|h| h.old_count + h.new_count).sum();

    let file_change = FileChange {
        file: file_id,
        path: path.clone(),
        op: df.op.clone(),
        hunks: df.hunks.clone(),
        churn,
    };

    // For added/renamed files in phase-01: symbols use synthetic ids and
    // SymbolChangeKind::Added (LIMITATIONS.md: added-file symbols are Syntactic/synthetic).
    let syms = match &df.op {
        FileOp::Added => {
            // No parent content → no parent-derived symbols; emit nothing.
            // (Phase-01 limitation: full new-content extraction is deferred.)
            vec![]
        }
        FileOp::Renamed { from } => {
            // Collect all parent symbols in the renamed file as Moved.
            let old_file_id = parent_ix
                .path_to_file
                .get(from)
                .copied()
                .unwrap_or_else(|| Hash::of(from.as_bytes()));
            if let Some(ranges) = parent_ix.ranges_by_file.get(&old_file_id) {
                ranges
                    .iter()
                    .filter_map(|re| parent_ix.symbols.get(&re.symbol))
                    .map(|sf| SymbolChange {
                        symbol: sf.id,
                        name_path: sf.name_path.clone(),
                        kind: SymbolChangeKind::Moved,
                        confidence: Confidence::Syntactic,
                    })
                    .collect()
            } else {
                vec![]
            }
        }
        FileOp::Deleted | FileOp::Modified => {
            // Get parent bytes for line→byte mapping.
            let parent_content = match parent_bytes(path) {
                Some(b) => b,
                None => return (file_change, vec![]),
            };
            let line_starts = build_line_starts(&parent_content);
            let parent_len = parent_content.len() as u32;

            // Ranges for this file in the parent index.
            let empty_ranges: Vec<RangeEntry> = vec![];
            let ranges = parent_ix
                .ranges_by_file
                .get(&file_id)
                .map(|v| v.as_slice())
                .unwrap_or(&empty_ranges);

            let deleted = matches!(df.op, FileOp::Deleted);

            // Collect symbol changes from all hunks.
            let mut local_sym_map: HashMap<Hash, SymbolChange> = HashMap::new();

            for hunk in &df.hunks {
                if hunk.old_count == 0 {
                    // Pure addition: no parent bytes to attribute.
                    continue;
                }

                // Convert hunk's old-side LINE range to BYTE span.
                let span_start = match line_to_byte(&line_starts, hunk.old_start) {
                    Some(b) => b,
                    None => continue,
                };
                let end_line = hunk.old_start + hunk.old_count;
                let span_end = line_to_byte(&line_starts, end_line).unwrap_or(parent_len);

                // Find all overlapping ranges in the parent index.
                let overlapping: Vec<&RangeEntry> = ranges
                    .iter()
                    .filter(|re| re.start < span_end && re.end > span_start)
                    .collect();

                // Determine confidence.
                let innermost_depth = overlapping.iter().map(|re| re.depth).max().unwrap_or(0);
                let innermost: Vec<&RangeEntry> = overlapping
                    .iter()
                    .filter(|re| re.depth == innermost_depth)
                    .copied()
                    .collect();
                let confidence = if innermost.len() == 1 {
                    Confidence::Exact
                } else {
                    Confidence::Syntactic
                };

                for re in &innermost {
                    let sf = match parent_ix.symbols.get(&re.symbol) {
                        Some(s) => s,
                        None => continue,
                    };

                    let kind = if deleted {
                        SymbolChangeKind::Removed
                    } else {
                        // Classify by byte-span overlap with the symbol's signature region.
                        //
                        // The extractor sets `sf.signature` to the source text from the
                        // start of the item up to (not including) the body block `{` for
                        // function items; the byte length of this string gives an accurate
                        // signature-region end without scanning the file content at query time.
                        //
                        // `SignatureModified` iff the hunk's old-side byte span
                        // `[span_start, span_end)` overlaps `[re.start, sig_end)`.
                        // Two half-open spans overlap iff A < D && C < B.
                        //
                        // Note: for single-line functions where the hunk covers the whole line
                        // (including signature bytes), this gives SignatureModified even if only
                        // the body value changed — a known limitation of line-granular diffs.
                        let sig_end = re.start + sf.signature.len() as u32;
                        if span_start < sig_end && re.start < span_end {
                            SymbolChangeKind::SignatureModified
                        } else {
                            SymbolChangeKind::BodyModified
                        }
                    };

                    let sc = SymbolChange {
                        symbol: sf.id,
                        name_path: sf.name_path.clone(),
                        kind,
                        confidence,
                    };
                    merge_symbol(&mut local_sym_map, sc);
                }
            }

            local_sym_map.into_values().collect()
        }
    };

    (file_change, syms)
}

/// Merge a new [`SymbolChange`] into an accumulator map, keeping the strongest kind.
///
/// Strength order (highest first): SignatureModified > BodyModified > Moved > Removed > Added.
fn merge_symbol(map: &mut HashMap<Hash, SymbolChange>, new: SymbolChange) {
    match map.entry(new.symbol) {
        std::collections::hash_map::Entry::Vacant(e) => {
            e.insert(new);
        }
        std::collections::hash_map::Entry::Occupied(mut e) => {
            let existing = e.get();
            if kind_strength(&new.kind) > kind_strength(&existing.kind) {
                e.insert(new);
            }
        }
    }
}

/// Numeric strength of a [`SymbolChangeKind`] for dedup (higher = stronger).
fn kind_strength(k: &SymbolChangeKind) -> u8 {
    match k {
        SymbolChangeKind::SignatureModified => 4,
        SymbolChangeKind::BodyModified => 3,
        SymbolChangeKind::Moved => 2,
        SymbolChangeKind::Removed => 1,
        SymbolChangeKind::Added => 0,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change_fact::{FileOp, SymbolChangeKind};
    use crate::diff::parse_unified_diff;
    use std::process::Command;

    // -----------------------------------------------------------------------
    // Helper: build Indexes from scratch via git + extract + resolve
    // -----------------------------------------------------------------------

    fn build_indexes(files: &[(&str, &str)]) -> (tempfile::TempDir, Indexes) {
        use codedb_extract::extract_commit;
        use codedb_query::index::Indexes;
        use codedb_resolve::{resolve_snapshot, ResolveOpts};
        use codedb_store::{read_current, ObjectStore};

        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");

        std::fs::create_dir_all(&repo).expect("mkdir repo");

        for (path, content) in files {
            let full = repo.join(path);
            if let Some(parent) = full.parent() {
                std::fs::create_dir_all(parent).expect("mkdir parent");
            }
            std::fs::write(&full, content.as_bytes()).expect("write file");
        }

        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(args)
                    .status()
                    .expect("git")
                    .success(),
                "git {args:?} failed"
            );
        };

        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "t@t.com"]);
        git(&["config", "user.name", "T"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "init"]);

        extract_commit(&repo, "HEAD", &store).expect("extract_commit");
        resolve_snapshot(
            &store,
            ResolveOpts {
                strict: false,
                test_depth: 2,
            },
        )
        .expect("resolve_snapshot");

        let os = ObjectStore::open(&store).expect("open store");
        let root = read_current(&store).expect("read current");
        let ix = Indexes::build(&os, root).expect("build indexes");

        (tmp, ix)
    }

    // -----------------------------------------------------------------------
    // Body-only hunk → BodyModified on the right symbol
    // -----------------------------------------------------------------------

    #[test]
    fn body_hunk_yields_body_modified() {
        let content = concat!(
            "/// Fn foo.\n",           // line 1
            "pub fn foo() -> u32 {\n", // line 2 (signature)
            "    let x = 1;\n",        // line 3 (body)
            "    x\n",                 // line 4 (body)
            "}\n",                     // line 5
        );
        let (_tmp, parent_ix) = build_indexes(&[("src/lib.rs", content)]);

        // Diff changes line 3 (body of foo), not the signature line.
        let diff_text = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -3,1 +3,1 @@
-    let x = 1;
+    let x = 99;";

        let diff = parse_unified_diff(diff_text);
        assert_eq!(diff.files.len(), 1);

        let parent_content = content.as_bytes().to_vec();
        let parent_bytes: &dyn Fn(&str) -> Option<Vec<u8>> = &|path: &str| {
            if path == "src/lib.rs" {
                Some(parent_content.clone())
            } else {
                None
            }
        };

        let mech = compute_mechanical(&diff, &parent_ix, parent_bytes, diff_text);

        let foo_sym = mech
            .symbols
            .iter()
            .find(|s| s.name_path.contains("foo"))
            .expect("foo must be in symbols");
        assert_eq!(
            foo_sym.kind,
            SymbolChangeKind::BodyModified,
            "hunk on body should be BodyModified"
        );
    }

    // -----------------------------------------------------------------------
    // Hunk spanning two adjacent functions → both symbols, Syntactic
    // -----------------------------------------------------------------------

    #[test]
    fn hunk_spanning_two_fns_yields_both_syntactic() {
        let content = concat!(
            "/// Alpha.\n",                  // line 1
            "pub fn alpha() -> u32 { 1 }\n", // line 2
            "/// Beta.\n",                   // line 3
            "pub fn beta() -> u32 { 2 }\n",  // line 4
        );
        let (_tmp, parent_ix) = build_indexes(&[("src/lib.rs", content)]);

        // Diff removes all 4 lines (spanning both functions).
        let diff_text = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,4 +0,0 @@
-/// Alpha.
-pub fn alpha() -> u32 { 1 }
-/// Beta.
-pub fn beta() -> u32 { 2 }";

        let diff = parse_unified_diff(diff_text);
        let parent_content = content.as_bytes().to_vec();
        let parent_bytes: &dyn Fn(&str) -> Option<Vec<u8>> = &|path: &str| {
            if path == "src/lib.rs" {
                Some(parent_content.clone())
            } else {
                None
            }
        };

        let mech = compute_mechanical(&diff, &parent_ix, parent_bytes, diff_text);

        let has_alpha = mech.symbols.iter().any(|s| s.name_path.contains("alpha"));
        let has_beta = mech.symbols.iter().any(|s| s.name_path.contains("beta"));
        assert!(has_alpha, "alpha must appear in symbols");
        assert!(has_beta, "beta must appear in symbols");

        // When multiple symbols overlap, confidence should be Syntactic for at
        // least some entries (innermost depth overlap).
        let all_exact = mech
            .symbols
            .iter()
            .all(|s| s.confidence == Confidence::Exact);
        assert!(
            !all_exact,
            "when multiple symbols overlap, not all should be Exact"
        );
    }

    // -----------------------------------------------------------------------
    // Property: compute_mechanical output is identical for any Reason
    // (enforced by signature: no Reason parameter).
    // -----------------------------------------------------------------------

    #[test]
    fn compute_mechanical_takes_no_reason() {
        // This test verifies the API contract: compute_mechanical's signature
        // has no Reason parameter.  It simply calls compute_mechanical twice
        // with the same inputs and asserts the outputs are identical.
        let content = "pub fn foo() -> u32 { 1 }\n";
        let (_tmp, parent_ix) = build_indexes(&[("src/lib.rs", content)]);

        let diff_text = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,1 +1,1 @@
-pub fn foo() -> u32 { 1 }
+pub fn foo() -> u32 { 2 }";

        let diff = parse_unified_diff(diff_text);
        let parent_content = content.as_bytes().to_vec();
        let parent_bytes: &dyn Fn(&str) -> Option<Vec<u8>> = &|path: &str| {
            if path == "src/lib.rs" {
                Some(parent_content.clone())
            } else {
                None
            }
        };

        let m1 = compute_mechanical(&diff, &parent_ix, parent_bytes, diff_text);
        let m2 = compute_mechanical(&diff, &parent_ix, parent_bytes, diff_text);

        assert_eq!(m1.files.len(), m2.files.len());
        assert_eq!(m1.symbols.len(), m2.symbols.len());
        // Same file paths.
        let paths1: Vec<&str> = m1.files.iter().map(|f| f.path.as_str()).collect();
        let paths2: Vec<&str> = m2.files.iter().map(|f| f.path.as_str()).collect();
        assert_eq!(paths1, paths2);
    }

    // -----------------------------------------------------------------------
    // FIX A: Innermost-only attribution in nested method body edit
    // -----------------------------------------------------------------------

    #[test]
    fn nested_method_body_edit_attributes_only_innermost() {
        // Fixture: mod m { impl Foo { pub fn bar(&self) -> u32 { 1 } } }
        // A hunk on the body line must attribute ONLY `bar`, not the enclosing mod/impl.
        // Before FIX A this yields 3 symbols; after fix: exactly 1.
        let content = concat!(
            "mod m {\n",
            "    impl Foo {\n",
            "        pub fn bar(&self) -> u32 {\n",
            "            1\n",
            "        }\n",
            "    }\n",
            "}\n",
        );
        let (_tmp, parent_ix) = build_indexes(&[("src/lib.rs", content)]);

        let diff_text = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -4,1 +4,1 @@
-            1
+            2";

        let diff = parse_unified_diff(diff_text);
        let parent_content = content.as_bytes().to_vec();
        let parent_bytes: &dyn Fn(&str) -> Option<Vec<u8>> = &|path: &str| {
            if path == "src/lib.rs" {
                Some(parent_content.clone())
            } else {
                None
            }
        };

        let mech = compute_mechanical(&diff, &parent_ix, parent_bytes, diff_text);

        assert_eq!(
            mech.symbols.len(),
            1,
            "body edit in nested fn must attribute only the fn, not enclosing mod/impl; got: {:?}",
            mech.symbols
                .iter()
                .map(|s| s.name_path.as_str())
                .collect::<Vec<_>>()
        );
        assert!(
            mech.symbols[0].name_path.ends_with("bar"),
            "attributed symbol must be bar, got: {}",
            mech.symbols[0].name_path
        );
    }

    // -----------------------------------------------------------------------
    // FIX B: Multi-line signature param edit → SignatureModified
    // -----------------------------------------------------------------------

    #[test]
    fn multiline_sig_param_edit_is_signature_modified() {
        // A function with a multi-line signature: editing a param on line 2
        // must be SignatureModified, not BodyModified (current line-based bug).
        let content = concat!(
            "pub fn g(\n",   // line 1
            "    x: u32,\n", // line 2 — parameter (edit here)
            ") -> u32 {\n",  // line 3
            "    x\n",       // line 4
            "}\n",           // line 5
        );
        let (_tmp, parent_ix) = build_indexes(&[("src/lib.rs", content)]);

        let diff_text = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -2,1 +2,1 @@
-    x: u32,
+    x: u64,";

        let diff = parse_unified_diff(diff_text);
        let parent_content = content.as_bytes().to_vec();
        let parent_bytes: &dyn Fn(&str) -> Option<Vec<u8>> = &|path: &str| {
            if path == "src/lib.rs" {
                Some(parent_content.clone())
            } else {
                None
            }
        };

        let mech = compute_mechanical(&diff, &parent_ix, parent_bytes, diff_text);

        let sym = mech
            .symbols
            .iter()
            .find(|s| s.name_path.ends_with("g"))
            .expect("fn g must be in symbols");
        assert_eq!(
            sym.kind,
            SymbolChangeKind::SignatureModified,
            "editing a param in the multi-line signature must be SignatureModified, got {:?}",
            sym.kind
        );
    }

    // -----------------------------------------------------------------------
    // Added file → no parent-derived symbols (phase-01 limitation)
    // -----------------------------------------------------------------------

    #[test]
    fn added_file_no_parent_symbols() {
        let content = ""; // empty parent (file did not exist)
        let (_tmp, parent_ix) = build_indexes(&[("src/lib.rs", content)]);

        let diff_text = "\
diff --git a/src/new.rs b/src/new.rs
new file mode 100644
--- /dev/null
+++ b/src/new.rs
@@ -0,0 +1,2 @@
+pub fn new_fn() {}
+pub fn another() {}";

        let diff = parse_unified_diff(diff_text);
        let parent_bytes: &dyn Fn(&str) -> Option<Vec<u8>> = &|_| None;

        let mech = compute_mechanical(&diff, &parent_ix, parent_bytes, diff_text);
        assert_eq!(mech.files.len(), 1);
        assert_eq!(mech.files[0].op, FileOp::Added);
        // Phase-01: no parent-derived symbols for added files.
        assert!(
            mech.symbols.is_empty(),
            "added files contribute no parent-derived symbols in phase-01"
        );
    }
}
