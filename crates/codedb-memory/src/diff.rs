//! Unified-diff parser: file operations + hunk ranges, `.rs` files only.
//!
//! # Ported helpers
//!
//! [`build_line_starts`], [`line_to_byte`], and the internal hunk-header parser
//! are ported from `codedb-bench/src/ground_truth.rs` (private helpers there).
//! The porting extends the hunk struct to include both the old- and new-side
//! line ranges (the bench version only tracked the old side).
//!
//! Credit: original implementation in `codedb-bench/src/ground_truth.rs`.

use crate::change_fact::{FileOp, Hunk};

// ---------------------------------------------------------------------------
// Public diff model
// ---------------------------------------------------------------------------

/// A single file's entry in a unified diff.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiffFile {
    /// Repo-relative path of the file (new-side for renames).
    pub path: String,
    /// Old-side path; `Some` only for renames.
    pub old_path: Option<String>,
    /// The operation performed on this file.
    pub op: FileOp,
    /// All hunks for this file.
    pub hunks: Vec<Hunk>,
}

/// The result of parsing a full unified diff.
#[derive(Debug, Clone)]
pub struct UnifiedDiff {
    /// Parsed file entries (`.rs` only).
    pub files: Vec<DiffFile>,
}

// ---------------------------------------------------------------------------
// Ported helpers from codedb-bench/src/ground_truth.rs
// ---------------------------------------------------------------------------

/// Build a line-to-byte-offset table for `content`.
///
/// Returns a `Vec<u32>` where `line_starts[i]` is the byte offset of the first
/// byte of 1-based line `i+1` (so `line_starts[0]` = byte offset of line 1,
/// which is always 0).
///
/// The returned vec has exactly `line_count` entries, where `line_count` is the
/// number of `\n`-terminated lines plus any unterminated trailing content.
///
/// Ported from `codedb-bench/src/ground_truth.rs::build_line_starts`.
pub(crate) fn build_line_starts(content: &[u8]) -> Vec<u32> {
    let mut starts = vec![0u32];
    for (i, &b) in content.iter().enumerate() {
        if b == b'\n' {
            starts.push((i + 1) as u32);
        }
    }
    starts
}

/// Return the byte offset of 1-based line `line` in `line_starts`, or `None`
/// when `line` is out of range.
///
/// Returning `None` for out-of-range lines prevents clamping to the EOF byte,
/// which would misattribute a trailing symbol to a hunk that does not actually
/// touch it.
///
/// Ported from `codedb-bench/src/ground_truth.rs::line_to_byte`.
pub(crate) fn line_to_byte(line_starts: &[u32], line: u32) -> Option<u32> {
    if line_starts.is_empty() {
        return None;
    }
    // 1-based line → 0-based index.
    let idx = (line as usize).saturating_sub(1);
    if idx >= line_starts.len() {
        return None;
    }
    Some(line_starts[idx])
}

// ---------------------------------------------------------------------------
// Internal hunk-header parser
// ---------------------------------------------------------------------------

/// Parse `@@ -a[,b] +c[,d] @@` headers from unified diff output.
///
/// Both the old side (`-a,b`) and new side (`+c,d`) are extracted.
/// If `,b` is absent, `b` defaults to 1 (git convention).
/// Returns one [`Hunk`] per `@@` header line found in `diff_text`.
///
/// Adapted from `codedb-bench/src/ground_truth.rs::parse_hunks`; extended to
/// capture the new-side fields (`new_start`, `new_count`).
fn parse_hunks_from_text(diff_text: &str) -> Vec<Hunk> {
    let mut hunks = Vec::new();

    for line in diff_text.lines() {
        let line = line.trim();
        if !line.starts_with("@@") {
            continue;
        }

        // Format: @@ -a,b +c,d @@ [optional context]
        // Find the old-side segment after " -".
        let after_minus = match line.find(" -") {
            Some(pos) => &line[pos + 2..],
            None => continue,
        };
        // End of old-side segment: up to the next " +".
        let plus_pos = match after_minus.find(" +") {
            Some(pos) => pos,
            None => continue,
        };
        let old_range = &after_minus[..plus_pos];

        // New-side segment: after " +".
        let after_plus = &after_minus[plus_pos + 2..];
        let new_end = after_plus.find(' ').unwrap_or(after_plus.len());
        let new_range = &after_plus[..new_end];

        let (old_start, old_count) = parse_range(old_range);
        let (new_start, new_count) = parse_range(new_range);

        hunks.push(Hunk {
            old_start,
            old_count,
            new_start,
            new_count,
        });
    }

    hunks
}

/// Parse a `a[,b]` range string into `(start, count)`.
/// When `,b` is absent, `count` defaults to 1.
fn parse_range(range: &str) -> (u32, u32) {
    if let Some(comma) = range.find(',') {
        let a: u32 = range[..comma].trim().parse().unwrap_or(0);
        let b: u32 = range[comma + 1..].trim().parse().unwrap_or(0);
        (a, b)
    } else {
        let a: u32 = range.trim().parse().unwrap_or(0);
        (a, 1) // b defaults to 1 when comma is absent
    }
}

// ---------------------------------------------------------------------------
// parse_unified_diff
// ---------------------------------------------------------------------------

/// Parse a unified diff (e.g. from `git diff --unified=0`) into a [`UnifiedDiff`].
///
/// Only `.rs` files are retained.  Non-Rust files are silently skipped.
///
/// # File operations
///
/// - `--- /dev/null` → [`FileOp::Added`]
/// - `+++ /dev/null` → [`FileOp::Deleted`]
/// - `rename from` / `rename to` headers → [`FileOp::Renamed`]
/// - differing `a/` and `b/` paths → [`FileOp::Renamed`]
/// - identical paths → [`FileOp::Modified`]
pub fn parse_unified_diff(diff_text: &str) -> UnifiedDiff {
    let mut files = Vec::new();

    // Collect lines that start a new file record ("diff --git ...")
    // and group subsequent lines under each record.
    let mut current_lines: Vec<&str> = Vec::new();
    let mut in_record = false;

    for line in diff_text.lines() {
        if line.starts_with("diff --git ") {
            if in_record && !current_lines.is_empty() {
                if let Some(df) = parse_diff_record(&current_lines) {
                    files.push(df);
                }
            }
            current_lines.clear();
            current_lines.push(line);
            in_record = true;
        } else if in_record {
            current_lines.push(line);
        }
    }

    // Process the final record.
    if in_record && !current_lines.is_empty() {
        if let Some(df) = parse_diff_record(&current_lines) {
            files.push(df);
        }
    }

    UnifiedDiff { files }
}

/// Parse a single file-level diff record (all lines from one `diff --git` to the next).
fn parse_diff_record(lines: &[&str]) -> Option<DiffFile> {
    let mut old_path_raw: Option<&str> = None;
    let mut new_path_raw: Option<&str> = None;
    let mut rename_from: Option<String> = None;
    let mut rename_to: Option<String> = None;

    for line in lines {
        if let Some(rest) = line.strip_prefix("--- ") {
            old_path_raw = Some(rest);
        } else if let Some(rest) = line.strip_prefix("+++ ") {
            new_path_raw = Some(rest);
        } else if let Some(rest) = line.strip_prefix("rename from ") {
            rename_from = Some(rest.to_owned());
        } else if let Some(rest) = line.strip_prefix("rename to ") {
            rename_to = Some(rest.to_owned());
        }
    }

    let old = old_path_raw.unwrap_or("");
    let new = new_path_raw.unwrap_or("");

    let (path, op, old_path) = determine_op(old, new, rename_from, rename_to);

    // Filter: only keep .rs files.
    if !path.ends_with(".rs") {
        return None;
    }

    // Rejoin the record lines as a single string for hunk parsing.
    let record_text = lines.join("\n");
    let hunks = parse_hunks_from_text(&record_text);

    Some(DiffFile {
        path,
        old_path,
        op,
        hunks,
    })
}

/// Determine the [`FileOp`] and canonical paths from the `---`/`+++` headers.
fn determine_op(
    old: &str,
    new: &str,
    rename_from: Option<String>,
    rename_to: Option<String>,
) -> (String, FileOp, Option<String>) {
    if old == "/dev/null" {
        // Added: new file.
        let p = new.strip_prefix("b/").unwrap_or(new).to_owned();
        (p, FileOp::Added, None)
    } else if new == "/dev/null" {
        // Deleted: file removed.
        let p = old.strip_prefix("a/").unwrap_or(old).to_owned();
        (p, FileOp::Deleted, None)
    } else if let (Some(from), Some(to)) = (rename_from, rename_to) {
        // Renamed via explicit `rename from` / `rename to` headers.
        let op = FileOp::Renamed { from: from.clone() };
        (to, op, Some(from))
    } else {
        // Paths from --- and +++ headers.
        let old_p = old.strip_prefix("a/").unwrap_or(old);
        let new_p = new.strip_prefix("b/").unwrap_or(new);
        if old_p != new_p && !old_p.is_empty() && !new_p.is_empty() {
            // Differing paths without explicit rename headers → still a rename.
            let op = FileOp::Renamed {
                from: old_p.to_owned(),
            };
            (new_p.to_owned(), op, Some(old_p.to_owned()))
        } else {
            (new_p.to_owned(), FileOp::Modified, None)
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change_fact::FileOp;

    // -----------------------------------------------------------------------
    // build_line_starts and line_to_byte (ported from codedb-bench)
    // -----------------------------------------------------------------------

    #[test]
    fn build_line_starts_empty() {
        let starts = build_line_starts(b"");
        assert_eq!(starts, vec![0u32]);
    }

    #[test]
    fn build_line_starts_two_newlines() {
        // "ab\ncd\n" → lines start at 0, 3, 6.
        let starts = build_line_starts(b"ab\ncd\n");
        assert_eq!(starts, vec![0, 3, 6]);
    }

    #[test]
    fn line_to_byte_returns_none_for_out_of_range() {
        let starts = vec![0u32, 5, 10];
        assert_eq!(line_to_byte(&starts, 100), None);
        assert_eq!(line_to_byte(&starts, 4), None);
    }

    #[test]
    fn line_to_byte_valid_lines() {
        let starts = vec![0u32, 5, 10];
        assert_eq!(line_to_byte(&starts, 1), Some(0));
        assert_eq!(line_to_byte(&starts, 2), Some(5));
        assert_eq!(line_to_byte(&starts, 3), Some(10));
    }

    #[test]
    fn line_to_byte_empty_starts() {
        let starts: Vec<u32> = vec![];
        assert_eq!(line_to_byte(&starts, 1), None);
    }

    // -----------------------------------------------------------------------
    // Hunk parsing
    // -----------------------------------------------------------------------

    #[test]
    fn parse_hunks_standard_header() {
        let diff = "@@ -5,3 +7,2 @@ fn foo() {";
        let hunks = parse_hunks_from_text(diff);
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0].old_start, 5);
        assert_eq!(hunks[0].old_count, 3);
        assert_eq!(hunks[0].new_start, 7);
        assert_eq!(hunks[0].new_count, 2);
    }

    #[test]
    fn parse_hunks_pure_addition() {
        // @@ -5,0 +6,3 @@ means 0 parent lines removed.
        let diff = "@@ -5,0 +6,3 @@ context";
        let hunks = parse_hunks_from_text(diff);
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0].old_start, 5);
        assert_eq!(hunks[0].old_count, 0);
        assert_eq!(hunks[0].new_start, 6);
        assert_eq!(hunks[0].new_count, 3);
    }

    #[test]
    fn parse_hunks_no_comma_in_range() {
        // @@ -7 +8 @@ — b defaults to 1.
        let diff = "@@ -7 +8 @@ context";
        let hunks = parse_hunks_from_text(diff);
        assert_eq!(hunks.len(), 1);
        assert_eq!(hunks[0].old_start, 7);
        assert_eq!(hunks[0].old_count, 1);
        assert_eq!(hunks[0].new_start, 8);
        assert_eq!(hunks[0].new_count, 1);
    }

    #[test]
    fn parse_hunks_multiple_headers() {
        let diff = "\
@@ -1,2 +1,2 @@ first
-old
+new
@@ -10,1 +10,1 @@ second
-x
+y";
        let hunks = parse_hunks_from_text(diff);
        assert_eq!(hunks.len(), 2);
        assert_eq!(hunks[0].old_start, 1);
        assert_eq!(hunks[0].old_count, 2);
        assert_eq!(hunks[1].old_start, 10);
        assert_eq!(hunks[1].old_count, 1);
    }

    // -----------------------------------------------------------------------
    // parse_unified_diff: file operation detection
    // -----------------------------------------------------------------------

    const MODIFIED_DIFF: &str = r#"diff --git a/src/lib.rs b/src/lib.rs
index abc..def 100644
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -3,1 +3,1 @@
-old line
+new line"#;

    #[test]
    fn parse_modified_file() {
        let ud = parse_unified_diff(MODIFIED_DIFF);
        assert_eq!(ud.files.len(), 1);
        let f = &ud.files[0];
        assert_eq!(f.path, "src/lib.rs");
        assert_eq!(f.op, FileOp::Modified);
        assert!(f.old_path.is_none());
        assert_eq!(f.hunks.len(), 1);
        assert_eq!(f.hunks[0].old_start, 3);
        assert_eq!(f.hunks[0].old_count, 1);
        assert_eq!(f.hunks[0].new_start, 3);
        assert_eq!(f.hunks[0].new_count, 1);
    }

    const ADDED_DIFF: &str = r#"diff --git a/src/new.rs b/src/new.rs
new file mode 100644
index 000000..abc123
--- /dev/null
+++ b/src/new.rs
@@ -0,0 +1,3 @@
+pub fn foo() {}
+pub fn bar() {}
+"#;

    #[test]
    fn parse_added_file() {
        let ud = parse_unified_diff(ADDED_DIFF);
        assert_eq!(ud.files.len(), 1);
        let f = &ud.files[0];
        assert_eq!(f.path, "src/new.rs");
        assert_eq!(f.op, FileOp::Added);
        assert!(f.old_path.is_none());
        assert_eq!(f.hunks[0].old_count, 0); // pure addition
    }

    const DELETED_DIFF: &str = r#"diff --git a/src/old.rs b/src/old.rs
deleted file mode 100644
--- a/src/old.rs
+++ /dev/null
@@ -1,3 +0,0 @@
-pub fn gone() {}
-pub fn gone2() {}
-"#;

    #[test]
    fn parse_deleted_file() {
        let ud = parse_unified_diff(DELETED_DIFF);
        assert_eq!(ud.files.len(), 1);
        let f = &ud.files[0];
        assert_eq!(f.path, "src/old.rs");
        assert_eq!(f.op, FileOp::Deleted);
        assert!(f.old_path.is_none());
        assert_eq!(f.hunks[0].new_count, 0); // pure deletion
    }

    const RENAMED_DIFF: &str = r#"diff --git a/src/old.rs b/src/renamed.rs
similarity index 90%
rename from src/old.rs
rename to src/renamed.rs
--- a/src/old.rs
+++ b/src/renamed.rs
@@ -1,1 +1,1 @@
-pub fn old() {}
+pub fn renamed() {}"#;

    #[test]
    fn parse_renamed_file() {
        let ud = parse_unified_diff(RENAMED_DIFF);
        assert_eq!(ud.files.len(), 1);
        let f = &ud.files[0];
        assert_eq!(f.path, "src/renamed.rs");
        assert_eq!(
            f.op,
            FileOp::Renamed {
                from: "src/old.rs".into()
            }
        );
        assert_eq!(f.old_path.as_deref(), Some("src/old.rs"));
    }

    const MULTI_FILE_DIFF: &str = r#"diff --git a/src/a.rs b/src/a.rs
--- a/src/a.rs
+++ b/src/a.rs
@@ -1,1 +1,1 @@
-pub fn a() {}
+pub fn a2() {}
diff --git a/src/b.rs b/src/b.rs
--- a/src/b.rs
+++ b/src/b.rs
@@ -2,1 +2,1 @@
-pub fn b() {}
+pub fn b2() {}"#;

    #[test]
    fn parse_multi_file_diff() {
        let ud = parse_unified_diff(MULTI_FILE_DIFF);
        assert_eq!(ud.files.len(), 2);
        assert_eq!(ud.files[0].path, "src/a.rs");
        assert_eq!(ud.files[1].path, "src/b.rs");
    }

    const NON_RS_DIFF: &str = r#"diff --git a/README.md b/README.md
--- a/README.md
+++ b/README.md
@@ -1,1 +1,1 @@
-old
+new
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1,1 +1,1 @@
-pub fn a() {}
+pub fn b() {}"#;

    #[test]
    fn non_rs_files_filtered_out() {
        let ud = parse_unified_diff(NON_RS_DIFF);
        assert_eq!(ud.files.len(), 1, "only .rs files should be kept");
        assert_eq!(ud.files[0].path, "src/lib.rs");
    }
}
