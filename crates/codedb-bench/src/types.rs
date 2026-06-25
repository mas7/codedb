//! Shared result and task types for the CodeDB v1 git-replay benchmark.

use std::collections::BTreeSet;

// ---------------------------------------------------------------------------
// Context surfacing result
// ---------------------------------------------------------------------------

/// A single item surfaced by a context arm (one file span with its token estimate).
///
/// **Invariant**: `est_tokens == count_tokens(content.len() as u32)` for every item.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct SurfacedItem {
    /// Path to the file containing this item.
    pub file: String,
    /// Byte range `(start, end)` within the file (end is exclusive).
    pub byte_range: (u32, u32),
    /// Estimated token count for this item's byte span.
    ///
    /// Must equal `count_tokens(content.len() as u32)`.
    pub est_tokens: u32,
    /// Exact content of the surfaced span (UTF-8; lossy for non-UTF-8 files).
    pub content: String,
}

/// The complete result produced by one benchmark arm for a single task.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ContextResult {
    /// Name of the benchmark arm that produced this result.
    pub arm: String,
    /// Items surfaced by this arm, in emission order.
    pub items: Vec<SurfacedItem>,
    /// Total estimated tokens across all items.
    pub total_tokens: u32,
    /// Deduplicated set of file paths present in `items`.
    pub surfaced_files: BTreeSet<String>,
    /// Deduplicated set of symbol names present in `items`.
    pub surfaced_symbols: BTreeSet<String>,
}

// ---------------------------------------------------------------------------
// Task classification
// ---------------------------------------------------------------------------

/// High-level classification of a replay task's specificity.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TaskClass {
    /// Task description clearly identifies files and symbols.
    Clear,
    /// Task description is ambiguous or under-specified.
    Vague,
    /// Task description lacks type or module information.
    Untyped,
}

// ---------------------------------------------------------------------------
// Test discovery signal
// ---------------------------------------------------------------------------

/// Indicates where test coverage for a task's ground-truth symbols should be sourced.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TestSignal {
    /// Use the given commit hashes (or refs) to locate tests.
    CommitTests(Vec<String>),
    /// Fall back to the repository's default test discovery strategy.
    RepoDefault,
}

// ---------------------------------------------------------------------------
// Replay task
// ---------------------------------------------------------------------------

/// A ground-truth labelled task entry used as input to the git-replay harness.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ReplayTask {
    /// Unique identifier for this task.
    pub id: String,
    /// Parent commit SHA at which this task was observed.
    pub parent: String,
    /// Natural-language description of the task.
    pub task_text: String,
    /// Ground-truth set of files relevant to this task.
    pub gt_files: BTreeSet<String>,
    /// Ground-truth set of symbols relevant to this task.
    pub gt_symbols: BTreeSet<String>,
    /// How tests for this task should be located.
    pub test_signal: TestSignal,
    /// Specificity classification of the task description.
    pub class: TaskClass,
    /// `true` when the task description contains information that would
    /// directly reveal the ground-truth answer to a naive retriever.
    pub leakage_flag: bool,
}

// ---------------------------------------------------------------------------
// Size stratification
// ---------------------------------------------------------------------------

/// Stratification bucket based on the number of ground-truth files in a task.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum SizeBucket {
    /// 1 ground-truth file.
    Small,
    /// 2–4 ground-truth files.
    Medium,
    /// 5 or more ground-truth files.
    Large,
}

impl SizeBucket {
    /// Classify a task by its ground-truth file count.
    ///
    /// `0` maps to `Small` (a task with no ground-truth files is at most as
    /// hard as a single-file task; mapping it to `Large` would be wrong).
    #[must_use]
    pub fn of(gt_file_count: usize) -> Self {
        match gt_file_count {
            0 | 1 => Self::Small,
            2..=4 => Self::Medium,
            _ => Self::Large,
        }
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn size_bucket_zero_maps_to_small() {
        // Zero gt-files must not fall through to `_` (Large); it belongs to Small.
        assert_eq!(SizeBucket::of(0), SizeBucket::Small);
    }

    #[test]
    fn size_bucket_small() {
        assert_eq!(SizeBucket::of(1), SizeBucket::Small);
    }

    #[test]
    fn size_bucket_medium() {
        assert_eq!(SizeBucket::of(2), SizeBucket::Medium);
        assert_eq!(SizeBucket::of(3), SizeBucket::Medium);
        assert_eq!(SizeBucket::of(4), SizeBucket::Medium);
    }

    #[test]
    fn size_bucket_large() {
        assert_eq!(SizeBucket::of(5), SizeBucket::Large);
        assert_eq!(SizeBucket::of(7), SizeBucket::Large);
    }

    #[test]
    fn context_result_serde_roundtrip() {
        use crate::tokens::count_tokens;

        // 100 ASCII bytes → content.len() == 100.
        let content = "a".repeat(100);
        let est_tokens = count_tokens(content.len() as u32);
        let result = ContextResult {
            arm: "codedb-v1".to_owned(),
            items: vec![SurfacedItem {
                file: "src/lib.rs".to_owned(),
                byte_range: (0, content.len() as u32),
                est_tokens,
                content: content.clone(),
            }],
            total_tokens: est_tokens,
            surfaced_files: BTreeSet::from(["src/lib.rs".to_owned()]),
            surfaced_symbols: BTreeSet::from(["my_fn".to_owned()]),
        };

        // Invariant: est_tokens == count_tokens(content.len()).
        assert_eq!(
            result.items[0].est_tokens,
            count_tokens(result.items[0].content.len() as u32),
            "SurfacedItem invariant violated in test fixture"
        );

        let json = serde_json::to_string(&result).expect("serialize");
        let decoded: ContextResult = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(result, decoded);
    }
}
