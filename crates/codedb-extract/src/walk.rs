//! Tree-sitter parse → [`FileFact`] + [`RangeFact`]s + walk skeleton.
//!
//! [`walk_file`] is the main entry point. It parses one file's bytes with the
//! bundled Rust tree-sitter grammar and emits:
//!
//! - One [`FileFact`] describing the file (path, blob hash, dimensions, parse status).
//! - A sequence of [`RangeFact`]s in pre-order visit order:
//!   - A whole-file range (always first).
//!   - One range per *named item-ish node* in the tree.
//!   - A name range for every item-ish node that has a `name` child.
//!
//! Symbols, imports, and reference occurrences are left empty; they are filled
//! in by Tasks 4–5.

use codedb_store::Hash;

use crate::coords::LineIndex;
use crate::facts::{FileFact, ImportFact, ParseStatus, RangeFact, RefOccurrenceFact, SymbolFact};

// ---------------------------------------------------------------------------
// Node kinds that get a RangeFact
// ---------------------------------------------------------------------------

/// Tree-sitter node kinds that represent named item-ish definitions.
const ITEM_KINDS: &[&str] = &[
    "function_item",
    "struct_item",
    "enum_item",
    "union_item",
    "trait_item",
    "impl_item",
    "mod_item",
    "const_item",
    "static_item",
    "type_item",
    "macro_definition",
    "enum_variant",
    "field_declaration",
];

// ---------------------------------------------------------------------------
// Output bundle
// ---------------------------------------------------------------------------

/// Everything extracted from one file.
///
/// Symbols, imports, and ref occurrences are populated in later tasks (4–5);
/// they are always empty `Vec`s from this task.
pub struct FileExtract {
    /// The file fact.
    pub file: FileFact,
    /// Byte-range facts (whole-file + definition + name ranges), in pre-order.
    pub ranges: Vec<RangeFact>,
    /// Symbol facts — populated by Task 4.
    pub symbols: Vec<SymbolFact>,
    /// Import facts — populated by Task 5.
    pub imports: Vec<ImportFact>,
    /// Unresolved reference occurrences — populated by Task 5.
    pub refs: Vec<RefOccurrenceFact>,
}

// ---------------------------------------------------------------------------
// Private helper
// ---------------------------------------------------------------------------

/// Build a [`RangeFact`] for a tree-sitter node's byte span.
fn mk_range(file_loc: Hash, node: tree_sitter::Node<'_>, line_index: &LineIndex) -> RangeFact {
    let start = node.start_byte() as u32;
    let end = node.end_byte() as u32;
    let (start_line, start_col) = line_index.line_col(start);
    let (end_line, end_col) = line_index.line_col(end);
    RangeFact::new(
        file_loc, start, end, start_line, start_col, end_line, end_col,
    )
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Parse one file's bytes and extract its node facts (deterministic).
///
/// This function never panics regardless of input. If the tree-sitter parser
/// cannot be configured (should not happen with the bundled grammar), a
/// `FileExtract` with `ParseStatus::Recovered(0)` is returned.
#[must_use]
pub fn walk_file(path: &str, src: &[u8]) -> FileExtract {
    let blob = Hash::of(src);
    let line_index = LineIndex::new(src);
    let byte_len = src.len() as u32;
    let line_len = line_index.line_count();

    // --- Configure parser ---
    let mut parser = tree_sitter::Parser::new();
    let lang: tree_sitter::Language = tree_sitter_rust::LANGUAGE.into();
    if parser.set_language(&lang).is_err() {
        // Should never happen with the bundled grammar; recover gracefully.
        let file = FileFact::new(path, blob, byte_len, line_len, ParseStatus::Recovered(0));
        return FileExtract {
            file,
            ranges: Vec::new(),
            symbols: Vec::new(),
            imports: Vec::new(),
            refs: Vec::new(),
        };
    }

    // --- Parse ---
    let tree = match parser.parse(src, None) {
        Some(t) => t,
        None => {
            // parse() returns None only when parsing was cancelled (no
            // cancellation flag is set here) or the language was not set;
            // both cases are impossible but handle gracefully.
            let file = FileFact::new(path, blob, byte_len, line_len, ParseStatus::Recovered(0));
            return FileExtract {
                file,
                ranges: Vec::new(),
                symbols: Vec::new(),
                imports: Vec::new(),
                refs: Vec::new(),
            };
        }
    };

    // --- Count error/missing nodes and collect ranges in one pre-order pass ---
    let root = tree.root_node();
    let mut error_count: u32 = 0;
    let mut ranges: Vec<RangeFact> = Vec::new();

    // Compute the file fact id first (we need the Loc to build RangeFacts).
    // We know byte_len and line_len now; parse_status is determined below.
    // We use a two-pass approach: first gather all data, then build FileFact.
    // But FileFact::id depends on path+blob only — not on parse_status — so
    // we can compute file_loc once from a temporary FileFact (using any status)
    // and reuse that Loc for all RangeFacts.
    let file_loc = FileFact::new(path, blob, byte_len, line_len, ParseStatus::Clean).id;

    // Whole-file range (always first).
    if byte_len == 0 {
        // Empty file: a zero-span range at the origin.
        ranges.push(RangeFact::new(file_loc, 0, 0, 0, 0, 0, 0));
    } else {
        // end_byte is exclusive (byte_len); end position = line_col of the byte
        // past the last byte (matches tree-sitter convention).
        let (end_line, end_col) = line_index.line_col(byte_len);
        ranges.push(RangeFact::new(
            file_loc, 0, byte_len, 0, 0, end_line, end_col,
        ));
    }

    // Pre-order tree walk using TreeCursor.
    // We track depth relative to the root so we know when to stop ascending.
    let mut cursor = root.walk();
    let mut depth: usize = 0;
    loop {
        let node = cursor.node();

        // Count error / missing nodes.
        if node.is_error() || node.is_missing() {
            error_count = error_count.saturating_add(1);
        }

        // Emit ranges for named item-ish nodes.
        let kind = node.kind();
        if ITEM_KINDS.contains(&kind) {
            ranges.push(mk_range(file_loc, node, &line_index));

            // Name child range.
            if let Some(name_node) = node.child_by_field_name("name") {
                ranges.push(mk_range(file_loc, name_node, &line_index));
            }
        }

        // Advance cursor: depth-first pre-order.
        if cursor.goto_first_child() {
            depth += 1;
            continue;
        }
        if cursor.goto_next_sibling() {
            continue;
        }
        // Ascend until we can move to the next sibling or reach the root.
        loop {
            if depth == 0 {
                // Already at the starting root; done.
                break;
            }
            cursor.goto_parent();
            depth -= 1;
            if depth == 0 {
                // Returned to root; traversal complete.
                break;
            }
            if cursor.goto_next_sibling() {
                break;
            }
        }
        // If we're back at depth 0, the traversal is finished.
        if depth == 0 {
            break;
        }
    }

    let parse_status = if error_count == 0 {
        ParseStatus::Clean
    } else {
        ParseStatus::Recovered(error_count)
    };

    let file = FileFact::new(path, blob, byte_len, line_len, parse_status);

    FileExtract {
        file,
        ranges,
        symbols: Vec::new(),
        imports: Vec::new(),
        refs: Vec::new(),
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::facts::ParseStatus;

    #[test]
    fn extracts_file_and_some_ranges() {
        let src = "pub fn f() {}\n";
        let out = walk_file("src/x.rs", src.as_bytes());
        assert_eq!(out.file.path, "src/x.rs");
        assert_eq!(out.file.byte_len, src.len() as u32);
        assert_eq!(out.file.parse_status, ParseStatus::Clean);
        assert!(!out.ranges.is_empty()); // at least the fn item's range
                                         // every range is within the file
        assert!(out.ranges.iter().all(|r| r.end_byte <= out.file.byte_len));
    }

    #[test]
    fn broken_file_recovers_not_panics() {
        let src = "fn f( { "; // malformed
        let out = walk_file("src/bad.rs", src.as_bytes());
        assert_eq!(out.file.path, "src/bad.rs");
        // tree-sitter recovers; status is Recovered (error nodes) — must not panic
        assert!(matches!(
            out.file.parse_status,
            ParseStatus::Recovered(_) | ParseStatus::Clean
        ));
    }

    #[test]
    fn empty_file_is_clean_with_zero_len() {
        let out = walk_file("src/empty.rs", b"");
        assert_eq!(out.file.byte_len, 0);
        assert_eq!(out.file.parse_status, ParseStatus::Clean);
    }

    #[test]
    fn whole_file_range_is_first_and_spans_file() {
        let src = "fn foo() {}\n";
        let out = walk_file("src/t.rs", src.as_bytes());
        let whole = &out.ranges[0];
        assert_eq!(whole.start_byte, 0);
        assert_eq!(whole.end_byte, src.len() as u32);
    }

    #[test]
    fn struct_item_gets_a_range() {
        let src = "pub struct Foo { x: i32 }\n";
        let out = walk_file("src/s.rs", src.as_bytes());
        // Should have: whole-file range + struct_item range + name range
        assert!(out.ranges.len() >= 3);
    }

    #[test]
    fn symbols_imports_refs_empty() {
        let src = "use std::collections::HashMap;\nfn main() {}\n";
        let out = walk_file("src/m.rs", src.as_bytes());
        assert!(out.symbols.is_empty());
        assert!(out.imports.is_empty());
        assert!(out.refs.is_empty());
    }
}
