//! Tree-sitter parse → [`FileFact`] + [`RangeFact`]s + [`SymbolFact`]s + walk skeleton.
//!
//! [`walk_file`] is the main entry point. It parses one file's bytes with the
//! bundled Rust tree-sitter grammar and emits:
//!
//! - One [`FileFact`] describing the file (path, blob hash, dimensions, parse status).
//! - A sequence of [`RangeFact`]s in pre-order visit order:
//!   - A whole-file range (always first).
//!   - One range per *named item-ish node* in the tree.
//!   - A name range for every item-ish node that has a `name` child.
//! - A sequence of [`SymbolFact`]s, one per named definition node.
//!
//! Imports and reference occurrences are left empty; they are filled in by Task 5.

use codedb_store::Hash;

use crate::coords::LineIndex;
use crate::facts::{
    FileFact, ImportFact, ImportKind, ParseStatus, RangeFact, RefKind, RefOccurrenceFact,
    SymbolFact, SymbolKind, Visibility,
};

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

/// Node kinds that directly produce a [`SymbolFact`].
const SYMBOL_ITEM_KINDS: &[&str] = &[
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
    // Associated items inside impl/trait blocks.
    "function_signature_item",
    "associated_type",
];

/// Node kinds that are "containers": they push a name segment onto the mod/type
/// path stack when entered, and pop it when exited.
///
/// `impl_item` is intentionally absent — it handles path management specially.
const SCOPE_KINDS: &[&str] = &[
    "mod_item",
    "struct_item",
    "enum_item",
    "union_item",
    "trait_item",
];

// ---------------------------------------------------------------------------
// Output bundle
// ---------------------------------------------------------------------------

/// Everything extracted from one file.
///
/// Imports and ref occurrences are populated in Task 5; they are always empty
/// `Vec`s from this task.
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
// Private helpers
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

/// Derive the base module path segments from a file path.
///
/// The module path is always relative to the nearest `src/` directory ancestor,
/// so that multi-crate workspace layouts produce correct `crate::`-prefixed paths
/// without leaking directory segments from the workspace root.
///
/// Mapping rules:
/// - `src/lib.rs`              → `["crate"]`       (single-crate root)
/// - `src/main.rs`             → `["crate"]`
/// - `src/foo.rs`              → `["crate", "foo"]`
/// - `src/foo/mod.rs`          → `["crate", "foo"]`
/// - `src/foo/bar.rs`          → `["crate", "foo", "bar"]`
/// - `crates/ignore/src/walk.rs` → `["crate", "walk"]`  (workspace layout)
/// - `crates/foo/src/lib.rs`   → `["crate"]`
/// - `crates/foo/src/a/b.rs`   → `["crate", "a", "b"]`
///
/// **Fallback** — files not under any `src/` segment (e.g. `build.rs`,
/// `tests/x.rs`): emits `["crate", "<stem>"]`, never directory segments.
///
/// **Known limitation**: module paths are crate-root-relative with a `crate::`
/// prefix only. Symbols sharing the same module path in *different* workspace
/// crates are indistinguishable by `name_path` alone (their content-hash `id`s
/// remain unique; cross-crate exact resolution may degrade to Probable).
/// Qualifying paths with a crate name is left as a future improvement.
fn module_path_for(path: &str) -> Vec<String> {
    // Normalise separators and strip leading `./`.
    let norm = path.replace('\\', "/");
    let norm = norm.trim_start_matches("./");

    // Find the LAST occurrence of `/src/` in the path. Everything after it is
    // the crate-relative portion. This correctly handles both single-crate
    // (`src/net.rs`) and multi-crate workspace layouts
    // (`crates/ignore/src/walk.rs`).
    let after_src: &str = if let Some(idx) = norm.rfind("/src/") {
        // idx points to the `/` before `src`; skip past `/src/`.
        &norm[idx + "/src/".len()..]
    } else if let Some(rest) = norm.strip_prefix("src/") {
        // Leading `src/` with no directory prefix.
        rest
    } else {
        // No `src/` segment at all (e.g. `build.rs`, `tests/x.rs`).
        // Fallback: use only the file stem, no directory components.
        let stem = norm
            .rsplit('/')
            .next()
            .unwrap_or(norm)
            .strip_suffix(".rs")
            .unwrap_or(norm.rsplit('/').next().unwrap_or(norm));
        let mut result = vec!["crate".to_owned()];
        if !stem.is_empty() && !matches!(stem, "lib" | "main" | "mod") {
            result.push(stem.to_owned());
        }
        return result;
    };

    // Strip `.rs` extension.
    let stem = after_src.strip_suffix(".rs").unwrap_or(after_src);

    // Split on `/` to get module segments.
    let mut parts: Vec<&str> = stem.split('/').collect();

    // `lib`, `main`, or `mod` as the final component → drop it.
    if matches!(
        parts.last().copied(),
        Some("lib") | Some("main") | Some("mod")
    ) {
        parts.pop();
    }

    let mut result = vec!["crate".to_owned()];
    for p in parts {
        if !p.is_empty() {
            result.push(p.to_owned());
        }
    }
    result
}

/// Extract the text of a node from the raw bytes.
///
/// Always uses `from_utf8_lossy` so that non-UTF-8 input does not panic.
fn node_text(node: tree_sitter::Node<'_>, src: &[u8]) -> String {
    String::from_utf8_lossy(&src[node.start_byte()..node.end_byte()]).into_owned()
}

/// Expand a `use` tree node into one [`ImportFact`] per leaf, prefixing nested
/// paths. Handles simple/scoped paths, `{...}` lists, `as` renames, and globs;
/// unknown forms fall back to emitting the whole text as a single `Use` import.
fn collect_use_paths(
    node: tree_sitter::Node<'_>,
    src: &[u8],
    prefix: &str,
    file_loc: Hash,
    range_id: Hash,
    out: &mut Vec<ImportFact>,
) {
    let joined = |leaf: &str| {
        if prefix.is_empty() {
            leaf.to_owned()
        } else {
            format!("{prefix}::{leaf}")
        }
    };
    match node.kind() {
        "identifier" | "scoped_identifier" => {
            out.push(ImportFact::new(
                file_loc,
                ImportKind::Use,
                &joined(&node_text(node, src)),
                None,
                range_id,
            ));
        }
        "use_wildcard" => {
            let text = node_text(node, src);
            let base = text.trim_end_matches('*').trim_end_matches("::").to_owned();
            out.push(ImportFact::new(
                file_loc,
                ImportKind::GlobUse,
                &joined(&base),
                None,
                range_id,
            ));
        }
        "use_as_clause" => {
            let path = node
                .child_by_field_name("path")
                .map(|n| node_text(n, src))
                .unwrap_or_default();
            let alias = node.child_by_field_name("alias").map(|n| node_text(n, src));
            out.push(ImportFact::new(
                file_loc,
                ImportKind::Use,
                &joined(&path),
                alias,
                range_id,
            ));
        }
        "scoped_use_list" => {
            let base = node
                .child_by_field_name("path")
                .map(|n| node_text(n, src))
                .unwrap_or_default();
            let new_prefix = joined(&base);
            let mut c = node.walk();
            for child in node.children(&mut c) {
                if child.kind() == "use_list" {
                    collect_use_paths(child, src, &new_prefix, file_loc, range_id, out);
                }
            }
        }
        "use_list" => {
            let mut c = node.walk();
            for child in node.children(&mut c) {
                if child.is_named() {
                    collect_use_paths(child, src, prefix, file_loc, range_id, out);
                }
            }
        }
        _ => {
            let text = node_text(node, src);
            if !text.is_empty() {
                out.push(ImportFact::new(
                    file_loc,
                    ImportKind::Use,
                    &joined(&text),
                    None,
                    range_id,
                ));
            }
        }
    }
}

/// Parse the `visibility_modifier` child of a node and return a [`Visibility`].
///
/// The tree-sitter-rust grammar does NOT expose visibility as a named field;
/// it is just an unnamed leading child of kind `"visibility_modifier"`.
/// We scan the first few children (before the first keyword token) to find it.
fn parse_visibility(node: tree_sitter::Node<'_>, src: &[u8]) -> Visibility {
    let child_count = node.child_count();
    for i in 0..child_count.min(3) {
        let child = node.child(i as u32).expect("child index in bounds");
        if child.kind() == "visibility_modifier" {
            let text = node_text(child, src);
            return if text == "pub" {
                Visibility::Pub
            } else if text.starts_with("pub(crate)") {
                Visibility::PubCrate
            } else if let Some(inner) = text
                .strip_prefix("pub(in ")
                .and_then(|s| s.strip_suffix(')'))
            {
                Visibility::PubIn(inner.trim().to_owned())
            } else if text.starts_with("pub(") {
                // pub(self), pub(super) — treat as PubCrate for our purposes.
                Visibility::PubCrate
            } else {
                Visibility::Pub
            };
        }
    }
    Visibility::Private
}

/// Collect outer `attribute_item` siblings that immediately precede `node`.
///
/// Walks backwards through previous siblings while they are `attribute_item`
/// nodes, collecting them in forward order. Returns `"@parse-error"` tag if
/// any ancestor is an ERROR node.
fn collect_attrs(node: tree_sitter::Node<'_>, src: &[u8], in_error: bool) -> Vec<String> {
    let mut attrs: Vec<String> = Vec::new();

    // Walk backwards through preceding siblings.
    let mut cursor = node;
    while let Some(prev) = cursor.prev_sibling() {
        if prev.kind() == "attribute_item" {
            attrs.push(node_text(prev, src));
            cursor = prev;
        } else {
            break;
        }
    }

    attrs.reverse();

    if in_error {
        attrs.push("@parse-error".to_owned());
    }

    attrs
}

/// Collect leading doc-comment text from `///` or `/** */` comments immediately
/// above `node`.
///
/// Returns `None` if no doc comments are found.
fn collect_doc(node: tree_sitter::Node<'_>, src: &[u8]) -> Option<String> {
    let mut lines: Vec<String> = Vec::new();

    // Walk backwards through preceding siblings, but skip attribute_item nodes.
    let mut cursor = node;
    while let Some(prev) = cursor.prev_sibling() {
        match prev.kind() {
            "line_comment" => {
                let text = node_text(prev, src);
                // Only capture `///` or `//!` doc comments.
                if text.starts_with("///") || text.starts_with("//!") {
                    // Strip the leading `/// ` or `///`.
                    let stripped = text
                        .strip_prefix("///")
                        .or_else(|| text.strip_prefix("//!"))
                        .unwrap_or("")
                        .trim_start_matches(' ')
                        .to_owned();
                    lines.push(stripped);
                    cursor = prev;
                } else {
                    // Plain comment — stop.
                    break;
                }
            }
            "block_comment" => {
                let text = node_text(prev, src);
                if text.starts_with("/**") {
                    let inner = text
                        .strip_prefix("/**")
                        .and_then(|s| s.strip_suffix("*/"))
                        .unwrap_or("")
                        .trim()
                        .to_owned();
                    lines.push(inner);
                    cursor = prev;
                } else {
                    break;
                }
            }
            // Skip attribute_item nodes so attrs above the doc comment don't
            // interrupt collection.
            "attribute_item" => {
                cursor = prev;
            }
            _ => break,
        }
    }

    if lines.is_empty() {
        None
    } else {
        lines.reverse();
        Some(lines.join("\n"))
    }
}

/// Extract the signature string for a definition node.
///
/// For `function_item`/`function_signature_item`: the text from the start of
/// the item up to (not including) the body block. If there is no body, returns
/// the whole item text.
///
/// For block-bodied containers (`impl_item`, `trait_item`, `mod_item`): the
/// header text up to (and excluding) the first `{`. This prevents enormous
/// impl blocks from being indexed as a multi-thousand-token "signature".
///
/// For all other items: the full item text.
fn extract_signature(node: tree_sitter::Node<'_>, src: &[u8]) -> String {
    // For function items, return the text up to (but not including) the body block.
    if matches!(node.kind(), "function_item" | "function_signature_item") {
        if let Some(body) = node.child_by_field_name("body") {
            let sig_end = body.start_byte();
            let sig_bytes = &src[node.start_byte()..sig_end];
            return String::from_utf8_lossy(sig_bytes).trim_end().to_owned();
        }
        return node_text(node, src);
    }

    // For block-bodied containers, emit only the header: text up to the first `{`.
    // This keeps signatures compact even for large impl blocks (~18 KB bodies).
    if matches!(node.kind(), "impl_item" | "trait_item" | "mod_item") {
        let full = node_text(node, src);
        if let Some(brace_pos) = full.find('{') {
            return full[..brace_pos].trim_end().to_owned();
        }
        return full;
    }

    // Default: return full item text.
    node_text(node, src)
}

// ---------------------------------------------------------------------------
// Symbol emission state
// ---------------------------------------------------------------------------

/// Transient stack frame used during the pre-order walk.
#[derive(Clone)]
struct Frame {
    /// Kind of the container node that pushed this frame.
    node_kind: &'static str,
    /// The path segment this frame added to the mod path (e.g. `"Client"`).
    /// For `impl_item` this is the Self-type identifier (e.g. `"Client"`).
    segment: String,
    /// The `SymbolFact` id of the symbol that opened this scope (for `parent`
    /// on child symbols).
    symbol_id: Option<crate::facts::Loc>,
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

    // --- Compute file_loc (path + blob only; independent of parse_status) ---
    let file_loc = FileFact::new(path, blob, byte_len, line_len, ParseStatus::Clean).id;

    // --- Base module path derived from the file path ---
    let base_mod_path: Vec<String> = module_path_for(path);

    // --- Walk state ---
    let mut error_count: u32 = 0;
    let mut ranges: Vec<RangeFact> = Vec::new();
    let mut symbols: Vec<SymbolFact> = Vec::new();
    let mut imports: Vec<ImportFact> = Vec::new();
    let mut refs: Vec<RefOccurrenceFact> = Vec::new();

    // Whole-file range (always first).
    if byte_len == 0 {
        ranges.push(RangeFact::new(file_loc, 0, 0, 0, 0, 0, 0));
    } else {
        let (end_line, end_col) = line_index.line_col(byte_len);
        ranges.push(RangeFact::new(
            file_loc, 0, byte_len, 0, 0, end_line, end_col,
        ));
    }

    // Scope stack. Each entry records the container that pushed it. The
    // `segment` field is the path component added when entering that container.
    // At any point, the current module/type path is:
    //   base_mod_path + [frame.segment for frame in scope_stack]
    //
    // Additionally, for impl_item frames we record the Self-type text so that
    // children can build `crate::net::Client::connect`.
    let mut scope_stack: Vec<Frame> = Vec::new();

    // Track error-subtree depth so we can tag symbols inside ERROR nodes.
    let mut error_depth: u32 = 0;

    // Pre-order tree walk using TreeCursor.
    let root = tree.root_node();
    let mut cursor = root.walk();
    let mut depth: usize = 0;

    // We implement the walk as a manual pre-order traversal, tracking depth.
    // On each node we decide whether to push a scope frame and emit a symbol.
    // On ascent past a node's depth we pop scope frames.

    // To detect "leaving a node" we maintain a stack of (depth, scope_len_before)
    // indexed by the depth at which a scope was pushed. When we ascend from
    // depth D back to D-1 and depth D had a scope pushed, we pop it.
    // We use a Vec<Option<usize>> indexed by depth: scope_at_depth[d] = Some(idx) means
    // the scope at depth d was pushed at scope_stack index idx.
    let mut scope_depth_map: Vec<Option<usize>> = Vec::new(); // depth → scope_stack index (or None)
    let mut error_depth_set: std::collections::HashSet<usize> = std::collections::HashSet::new();

    // Helper to ensure scope_depth_map is large enough.
    let ensure_depth = |map: &mut Vec<Option<usize>>, d: usize| {
        while map.len() <= d {
            map.push(None);
        }
    };

    loop {
        let node = cursor.node();

        // Count error / missing nodes.
        if node.is_error() || node.is_missing() {
            error_count = error_count.saturating_add(1);
            error_depth_set.insert(depth);
            error_depth = error_depth.saturating_add(1);
        }

        // Emit ranges for named item-ish nodes.
        let kind = node.kind();
        if ITEM_KINDS.contains(&kind) {
            ranges.push(mk_range(file_loc, node, &line_index));
            if let Some(name_node) = node.child_by_field_name("name") {
                ranges.push(mk_range(file_loc, name_node, &line_index));
            }
        }

        // --- Symbol emission ---
        if SYMBOL_ITEM_KINDS.contains(&kind) {
            let in_error = error_depth > 0;
            let sym_opt = emit_symbol(
                node,
                kind,
                src,
                file_loc,
                &line_index,
                &base_mod_path,
                &scope_stack,
                in_error,
                &mut ranges,
            );
            if let Some(sym) = sym_opt {
                // Check if this node kind pushes a scope for its children.
                let should_push_scope = SCOPE_KINDS.contains(&kind) || kind == "impl_item";

                if should_push_scope {
                    let sym_id = sym.id;
                    let segment = match kind {
                        "impl_item" => {
                            // The impl segment is the Self-type text.
                            impl_self_type_text(node, src)
                        }
                        _ => {
                            // For all other scope kinds, the segment is the name.
                            node.child_by_field_name("name")
                                .map(|n| node_text(n, src))
                                .unwrap_or_default()
                        }
                    };
                    let frame = Frame {
                        node_kind: kind_to_static(kind),
                        segment,
                        symbol_id: Some(sym_id),
                    };
                    let frame_idx = scope_stack.len();
                    scope_stack.push(frame);

                    // Record that this depth pushed a scope frame.
                    ensure_depth(&mut scope_depth_map, depth);
                    scope_depth_map[depth] = Some(frame_idx);
                }

                symbols.push(sym);
            }
        }

        // --- Import emission ---
        if kind == "use_declaration" {
            if let Some(arg) = node.child_by_field_name("argument") {
                let r = mk_range(file_loc, node, &line_index);
                let range_id = r.id;
                ranges.push(r);
                collect_use_paths(arg, src, "", file_loc, range_id, &mut imports);
            }
        } else if kind == "extern_crate_declaration" {
            let r = mk_range(file_loc, node, &line_index);
            let rid = r.id;
            ranges.push(r);
            let name = node
                .child_by_field_name("name")
                .map(|n| node_text(n, src))
                .unwrap_or_else(|| node_text(node, src));
            imports.push(ImportFact::new(
                file_loc,
                ImportKind::ExternCrate,
                &name,
                None,
                rid,
            ));
        }

        // --- Reference occurrence emission ---
        // Best-effort enclosing symbol = nearest scope-pushing symbol. Phase 03
        // refines the precise enclosing function via range containment.
        let enclosing = scope_stack.last().and_then(|f| f.symbol_id);
        match kind {
            "call_expression" => {
                if let Some(callee) = node.child_by_field_name("function") {
                    let r = mk_range(file_loc, callee, &line_index);
                    let rid = r.id;
                    ranges.push(r);
                    refs.push(RefOccurrenceFact::new(
                        file_loc,
                        &node_text(callee, src),
                        RefKind::CallCallee,
                        rid,
                        enclosing,
                    ));
                }
            }
            "macro_invocation" => {
                let mac = node.child_by_field_name("macro").unwrap_or(node);
                let r = mk_range(file_loc, mac, &line_index);
                let rid = r.id;
                ranges.push(r);
                refs.push(RefOccurrenceFact::new(
                    file_loc,
                    &node_text(mac, src),
                    RefKind::MacroInvoke,
                    rid,
                    enclosing,
                ));
            }
            "type_identifier" | "scoped_type_identifier" => {
                let r = mk_range(file_loc, node, &line_index);
                let rid = r.id;
                ranges.push(r);
                refs.push(RefOccurrenceFact::new(
                    file_loc,
                    &node_text(node, src),
                    RefKind::TypeRef,
                    rid,
                    enclosing,
                ));
            }
            _ => {}
        }

        // Advance cursor: depth-first pre-order.
        if cursor.goto_first_child() {
            depth += 1;
            ensure_depth(&mut scope_depth_map, depth);
            continue;
        }

        // Can't go deeper — start ascending.
        loop {
            // Before ascending from current depth, pop any scope frame opened
            // at this depth.
            pop_scope_at_depth(
                depth,
                &mut scope_stack,
                &mut scope_depth_map,
                &mut error_depth,
                &mut error_depth_set,
            );

            if depth == 0 {
                break;
            }

            if cursor.goto_next_sibling() {
                // Stay at same depth level, but clear the depth slot because
                // we've moved to a sibling (the old frame was for the just-left
                // node, not the sibling).
                ensure_depth(&mut scope_depth_map, depth);
                // (The new sibling may push its own frame; this depth slot is now free.)
                break;
            }

            cursor.goto_parent();
            depth -= 1;
        }

        if depth == 0 {
            break;
        }
    }

    // Pop any remaining scope frames (in case walk ended without ascending fully).
    for d in (0..scope_depth_map.len()).rev() {
        pop_scope_at_depth(
            d,
            &mut scope_stack,
            &mut scope_depth_map,
            &mut error_depth,
            &mut error_depth_set,
        );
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
        symbols,
        imports,
        refs,
    }
}

// ---------------------------------------------------------------------------
// Pop scope helper
// ---------------------------------------------------------------------------

fn pop_scope_at_depth(
    depth: usize,
    scope_stack: &mut Vec<Frame>,
    scope_depth_map: &mut [Option<usize>],
    error_depth: &mut u32,
    error_depth_set: &mut std::collections::HashSet<usize>,
) {
    if depth < scope_depth_map.len() {
        if let Some(frame_idx) = scope_depth_map[depth].take() {
            // Pop everything from frame_idx onwards (should be exactly one frame
            // since we push at most one per depth, but truncate to be safe).
            if frame_idx < scope_stack.len() {
                scope_stack.truncate(frame_idx);
            }
        }
    }
    if error_depth_set.remove(&depth) {
        *error_depth = error_depth.saturating_sub(1);
    }
}

// ---------------------------------------------------------------------------
// impl_item Self-type extraction
// ---------------------------------------------------------------------------

/// Return the Self-type text for an `impl_item` node (e.g. `"Client"`).
///
/// For `impl Trait for Type`, returns `"Type"`.
/// For `impl Type`, returns `"Type"`.
fn impl_self_type_text(node: tree_sitter::Node<'_>, src: &[u8]) -> String {
    if let Some(type_node) = node.child_by_field_name("type") {
        // Extract just the base type identifier, stripping generic parameters.
        // For `Client<T>` we want `Client`. We extract the first named child
        // that is a type_identifier or scoped_type_identifier.
        let text = node_text(type_node, src);
        // Strip generic brackets: take everything up to `<` if present.
        let base = text.split('<').next().unwrap_or(&text).trim();
        // For scoped types like `foo::Bar`, keep only the last segment.
        let last_seg = base.split("::").last().unwrap_or(base);
        return last_seg.to_owned();
    }
    String::new()
}

// ---------------------------------------------------------------------------
// SymbolKind derivation
// ---------------------------------------------------------------------------

/// Determine the [`SymbolKind`] for a node given its tree-sitter kind string
/// and whether it's directly inside an impl or trait block.
fn node_kind_to_symbol_kind(kind: &str, parent_node_kind: Option<&str>) -> Option<SymbolKind> {
    match kind {
        "function_item" | "function_signature_item" => {
            // AssocFn if directly inside an impl_item or trait_item.
            match parent_node_kind {
                Some("impl_item") | Some("trait_item") => Some(SymbolKind::AssocFn),
                _ => Some(SymbolKind::Fn),
            }
        }
        "struct_item" => Some(SymbolKind::Struct),
        "enum_item" => Some(SymbolKind::Enum),
        "union_item" => Some(SymbolKind::Union),
        "trait_item" => Some(SymbolKind::Trait),
        "impl_item" => {
            // Will be determined below based on presence of a `trait` field.
            Some(SymbolKind::ImplInherent) // placeholder; refined in emit_symbol
        }
        "mod_item" => Some(SymbolKind::Mod),
        "const_item" => match parent_node_kind {
            Some("impl_item") | Some("trait_item") => Some(SymbolKind::AssocConst),
            _ => Some(SymbolKind::Const),
        },
        "static_item" => Some(SymbolKind::Static),
        "type_item" => Some(SymbolKind::TypeAlias),
        "associated_type" => Some(SymbolKind::AssocType),
        "macro_definition" => Some(SymbolKind::MacroRules),
        "enum_variant" => Some(SymbolKind::Variant),
        "field_declaration" => Some(SymbolKind::Field),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Core symbol emitter
// ---------------------------------------------------------------------------

/// Emit a [`SymbolFact`] for a node, returning `None` if the node does not
/// map to a symbol.
///
/// Also emits the def_range and name_range into `ranges` (they may duplicate
/// entries from the range-only walk; that is acceptable — they have stable ids).
#[allow(clippy::too_many_arguments)]
fn emit_symbol(
    node: tree_sitter::Node<'_>,
    kind: &str,
    src: &[u8],
    file_loc: Hash,
    line_index: &LineIndex,
    base_mod_path: &[String],
    scope_stack: &[Frame],
    in_error: bool,
    ranges: &mut Vec<RangeFact>,
) -> Option<SymbolFact> {
    // Determine the direct parent container kind (the innermost scope frame).
    let parent_frame = scope_stack.last();
    let parent_node_kind: Option<&str> = parent_frame.map(|f| f.node_kind);

    // Map to SymbolKind.
    let mut sym_kind = node_kind_to_symbol_kind(kind, parent_node_kind)?;

    // Refine impl_item: ImplInherent vs ImplTrait.
    if kind == "impl_item" {
        if node.child_by_field_name("trait").is_some() {
            sym_kind = SymbolKind::ImplTrait;
        } else {
            sym_kind = SymbolKind::ImplInherent;
        }
    }

    // --- Name ---
    let name: String = match kind {
        "impl_item" => {
            // The "name" of an impl block is the Self-type.
            impl_self_type_text(node, src)
        }
        _ => {
            let name_node = node.child_by_field_name("name")?;
            node_text(name_node, src)
        }
    };

    if name.is_empty() {
        return None;
    }

    // --- name_path ---
    // Build: base_mod_path + [frame.segment for frame in scope_stack] + name
    // For impl_item children (AssocFn, AssocConst, AssocType), the innermost
    // scope frame is the impl's Self-type. So `connect` → `crate::net::Client::connect`.
    let name_path: String = {
        let mut parts: Vec<&str> = Vec::with_capacity(base_mod_path.len() + scope_stack.len() + 1);
        for seg in base_mod_path {
            parts.push(seg.as_str());
        }
        for frame in scope_stack {
            if !frame.segment.is_empty() {
                parts.push(frame.segment.as_str());
            }
        }
        // For impl_item itself, name_path uses the Self-type (already in `name`).
        // For other items, append name.
        // Note: impl_item's own frame is NOT in scope_stack yet when we emit it;
        // the frame is pushed AFTER this function returns.
        parts.push(name.as_str());
        parts.join("::")
    };

    // --- Ranges ---
    let def_range = mk_range(file_loc, node, line_index);
    let start_byte = def_range.start_byte;
    let end_byte = def_range.end_byte;
    let def_loc = def_range.id;
    ranges.push(def_range);

    let name_range_loc: crate::facts::Loc = if kind == "impl_item" {
        // impl_item has no `name` field — use the Self-type node range if
        // available, otherwise fall back to the def_range.
        node.child_by_field_name("type")
            .map(|type_node| {
                let r = mk_range(file_loc, type_node, line_index);
                let loc = r.id;
                ranges.push(r);
                loc
            })
            .unwrap_or(def_loc)
    } else {
        node.child_by_field_name("name")
            .map(|name_node| {
                let r = mk_range(file_loc, name_node, line_index);
                let loc = r.id;
                ranges.push(r);
                loc
            })
            .unwrap_or(def_loc)
    };

    // --- Signature ---
    let signature = extract_signature(node, src);

    // --- Visibility ---
    let visibility = parse_visibility(node, src);

    // --- Attributes ---
    let mut attrs = collect_attrs(node, src, in_error);

    // Tag error subtree.
    if in_error && !attrs.iter().any(|a| a == "@parse-error") {
        attrs.push("@parse-error".to_owned());
    }

    // --- Doc comment ---
    let doc = collect_doc(node, src);

    // --- Parent ---
    let parent: Option<crate::facts::Loc> = parent_frame.and_then(|f| f.symbol_id);

    let sym = SymbolFact::new(
        file_loc,
        sym_kind,
        &name,
        &name_path,
        def_loc,
        name_range_loc,
        &signature,
        visibility,
        parent,
        attrs,
        doc,
        start_byte,
        end_byte,
    );

    Some(sym)
}

// ---------------------------------------------------------------------------
// Static kind string conversion
// ---------------------------------------------------------------------------

/// Convert a runtime kind string to a `&'static str` for `Frame::node_kind`.
///
/// Only called for the node kinds in `SCOPE_KINDS` + `"impl_item"`.
fn kind_to_static(kind: &str) -> &'static str {
    match kind {
        "mod_item" => "mod_item",
        "struct_item" => "struct_item",
        "enum_item" => "enum_item",
        "union_item" => "union_item",
        "trait_item" => "trait_item",
        "impl_item" => "impl_item",
        _ => "unknown",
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
    fn symbols_not_empty_for_fn() {
        let src = "use std::collections::HashMap;\nfn main() {}\n";
        let out = walk_file("src/m.rs", src.as_bytes());
        assert!(!out.symbols.is_empty(), "expected at least fn main");
        // Task 5: the `use` declaration is now captured as an import.
        assert!(
            out.imports
                .iter()
                .any(|i| i.imported_path == "std::collections::HashMap"),
            "imports: {:?}",
            out.imports
        );
    }

    #[test]
    fn module_path_helper() {
        assert_eq!(module_path_for("src/lib.rs"), vec!["crate"]);
        assert_eq!(module_path_for("src/main.rs"), vec!["crate"]);
        assert_eq!(module_path_for("src/net.rs"), vec!["crate", "net"]);
        assert_eq!(module_path_for("src/foo/mod.rs"), vec!["crate", "foo"]);
        assert_eq!(
            module_path_for("src/foo/bar.rs"),
            vec!["crate", "foo", "bar"]
        );
    }

    // --- Fix 1: multi-crate workspace paths use `src/`-relative module paths ---

    #[test]
    fn module_path_workspace_walk_rs() {
        // `crates/ignore/src/walk.rs` must yield `crate::walk`, NOT `crate::crates::ignore::src::walk`
        assert_eq!(
            module_path_for("crates/ignore/src/walk.rs"),
            vec!["crate", "walk"]
        );
    }

    #[test]
    fn module_path_workspace_lib_rs() {
        // `crates/ignore/src/lib.rs` → crate root
        assert_eq!(module_path_for("crates/ignore/src/lib.rs"), vec!["crate"]);
    }

    #[test]
    fn module_path_workspace_nested() {
        // `crates/foo/src/a/b.rs` → `crate::a::b`
        assert_eq!(
            module_path_for("crates/foo/src/a/b.rs"),
            vec!["crate", "a", "b"]
        );
    }

    #[test]
    fn module_path_single_crate_unchanged() {
        // `src/net.rs` → `crate::net` (unchanged for single-crate repos)
        assert_eq!(module_path_for("src/net.rs"), vec!["crate", "net"]);
    }

    #[test]
    fn module_path_fallback_build_rs() {
        // Files not under any `src/` use stem-only fallback; no dir segments emitted.
        let result = module_path_for("build.rs");
        assert_eq!(result, vec!["crate", "build"]);
    }

    #[test]
    fn module_path_fallback_tests_file() {
        // `tests/x.rs` — not under `src/`; fallback = `crate::x` (stem only, no `tests` dir)
        let result = module_path_for("tests/x.rs");
        assert_eq!(result, vec!["crate", "x"]);
    }

    // --- Fix 1: walk_file emits correct name_path for workspace layout ---

    #[test]
    fn walk_file_workspace_layout_name_paths() {
        // Simulates `crates/ignore/src/walk.rs` with a struct and impl.
        let src = b"pub struct WalkBuilder;\n\
                     impl WalkBuilder { pub fn build(&self) {} }\n";
        let out = walk_file("crates/ignore/src/walk.rs", src);
        let paths: Vec<&str> = out.symbols.iter().map(|s| s.name_path.as_str()).collect();
        // struct: `crate::walk::WalkBuilder`
        assert!(
            paths.contains(&"crate::walk::WalkBuilder"),
            "expected crate::walk::WalkBuilder in {paths:?}"
        );
        // impl: also `crate::walk::WalkBuilder`
        // method: `crate::walk::WalkBuilder::build`
        assert!(
            paths.contains(&"crate::walk::WalkBuilder::build"),
            "expected crate::walk::WalkBuilder::build in {paths:?}"
        );
        // Must NOT contain directory segments
        for p in &paths {
            assert!(
                !p.contains("crates::") && !p.contains("ignore::") && !p.contains("src::"),
                "directory segment leaked into name_path: {p}"
            );
        }
    }

    #[test]
    fn walk_file_single_crate_src_unchanged() {
        // Single-crate `src/net.rs` paths must be unchanged.
        let src = b"pub fn connect() {}\n";
        let out = walk_file("src/net.rs", src);
        let paths: Vec<&str> = out.symbols.iter().map(|s| s.name_path.as_str()).collect();
        assert!(
            paths.contains(&"crate::net::connect"),
            "expected crate::net::connect in {paths:?}"
        );
    }

    #[test]
    fn walk_file_lib_rs_workspace_is_crate_root() {
        let src = b"pub fn x() {}\n";
        let out = walk_file("crates/foo/src/lib.rs", src);
        let paths: Vec<&str> = out.symbols.iter().map(|s| s.name_path.as_str()).collect();
        assert!(
            paths.contains(&"crate::x"),
            "expected crate::x (lib.rs = crate root) in {paths:?}"
        );
    }

    // --- Fix 2: impl/trait/mod container signatures are header-only ---

    #[test]
    fn impl_signature_is_header_only() {
        // A large impl block must produce a signature of just `impl WalkBuilder`, not the body.
        let src = b"pub struct WalkBuilder;\n\
                     impl WalkBuilder {\n\
                         pub fn build(&self) -> bool { true }\n\
                         pub fn new() -> Self { WalkBuilder }\n\
                     }\n";
        let out = walk_file("src/x.rs", src);
        let impl_sym = out
            .symbols
            .iter()
            .find(|s| s.kind == crate::facts::SymbolKind::ImplInherent)
            .expect("ImplInherent symbol");
        assert_eq!(
            impl_sym.signature.trim(),
            "impl WalkBuilder",
            "impl signature should be header only, got: {:?}",
            impl_sym.signature
        );
        // Sanity: no `{` in signature
        assert!(
            !impl_sym.signature.contains('{'),
            "impl signature must not contain body opening brace: {:?}",
            impl_sym.signature
        );
    }

    #[test]
    fn impl_trait_signature_is_header_only() {
        let src = b"pub trait Foo { fn x(&self); }\n\
                     pub struct Bar;\n\
                     impl Foo for Bar {\n\
                         fn x(&self) {}\n\
                     }\n";
        let out = walk_file("src/x.rs", src);
        let impl_sym = out
            .symbols
            .iter()
            .find(|s| s.kind == crate::facts::SymbolKind::ImplTrait)
            .expect("ImplTrait symbol");
        assert!(
            !impl_sym.signature.contains('{'),
            "ImplTrait signature must not contain body brace: {:?}",
            impl_sym.signature
        );
        assert!(
            impl_sym.signature.contains("impl") && impl_sym.signature.contains("for"),
            "ImplTrait signature should contain impl...for: {:?}",
            impl_sym.signature
        );
    }

    #[test]
    fn mod_item_signature_is_header_only() {
        let src = b"pub mod walk {\n    pub fn f() {}\n}\n";
        let out = walk_file("src/x.rs", src);
        let mod_sym = out
            .symbols
            .iter()
            .find(|s| s.kind == crate::facts::SymbolKind::Mod && s.name == "walk")
            .expect("mod walk symbol");
        assert!(
            !mod_sym.signature.contains('{'),
            "mod signature must not contain body brace: {:?}",
            mod_sym.signature
        );
        assert_eq!(
            mod_sym.signature.trim(),
            "pub mod walk",
            "mod signature should be header only, got: {:?}",
            mod_sym.signature
        );
    }

    #[test]
    fn trait_item_signature_is_header_only() {
        let src = b"pub trait Walker {\n    fn walk(&self);\n}\n";
        let out = walk_file("src/x.rs", src);
        let trait_sym = out
            .symbols
            .iter()
            .find(|s| s.kind == crate::facts::SymbolKind::Trait)
            .expect("Trait symbol");
        assert!(
            !trait_sym.signature.contains('{'),
            "trait signature must not contain body brace: {:?}",
            trait_sym.signature
        );
        assert_eq!(
            trait_sym.signature.trim(),
            "pub trait Walker",
            "trait signature should be header only, got: {:?}",
            trait_sym.signature
        );
    }
}
