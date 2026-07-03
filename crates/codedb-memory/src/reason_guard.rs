//! Reason quality guard — structural validation of agent-supplied reasons.
//!
//! **No LLM is called.**  The guard performs three structural checks:
//!
//! 1. [`EmptyIntent`][RejectReason::EmptyIntent] — `reason.intent` is blank.
//! 2. [`DiffRestatement`][RejectReason::DiffRestatement] — `reason.intent` has
//!    Jaccard similarity > 0.8 with the diff text *and* no constraints are set
//!    (pure restatement without grounding).
//! 3. [`UngroundedInvariant`][RejectReason::UngroundedInvariant] — at least one
//!    [`Constraint::Invariant`][crate::change_fact::Constraint::Invariant] is
//!    declared **and** `suite_status == SuiteStatus::NotRun` (the invariant is
//!    unverified).
//!
//! Rejection **downgrades** to `reason = None` in the calling path — it never
//! blocks the change.  See [`crate::record::record_change_rich`].
//!
//! The guard takes `mech: &Mechanical` to allow future expansions that compare
//! the reason against the extracted symbols (e.g. "intent mentions function X
//! but X is not in mech.symbols").  Currently only `mech.diff_text` is used.

use crate::change_fact::{Constraint, Reason, SuiteStatus};
use crate::mechanical::Mechanical;

// ---------------------------------------------------------------------------
// RejectReason
// ---------------------------------------------------------------------------

/// Why the reason quality guard rejected the supplied [`Reason`].
#[derive(Clone, Debug, PartialEq)]
pub enum RejectReason {
    /// The intent field is empty or contains only whitespace.
    EmptyIntent,
    /// The intent is a Jaccard-near-duplicate of the diff text with no constraints.
    DiffRestatement {
        /// Jaccard similarity that triggered the rejection (> 0.8).
        jaccard: f64,
    },
    /// At least one `Invariant` constraint is present but the suite was not run.
    UngroundedInvariant,
}

// ---------------------------------------------------------------------------
// guard_reason
// ---------------------------------------------------------------------------

/// Structural quality check on an agent-supplied reason.
///
/// Returns `Ok(())` if the reason passes all checks, or `Err(RejectReason)`
/// identifying the first failure.
///
/// # Checks (in order)
///
/// 1. **EmptyIntent** — `reason.intent.trim().is_empty()`.
/// 2. **DiffRestatement** — Jaccard(intent_tokens, diff_content_tokens) >= 0.8 AND
///    `reason.constraints.is_empty()`. Tokens are ascii-alphanumeric runs of len>=3,
///    lowercased. Diff content tokens only (metadata stripped: removes lines starting
///    with `diff `, `@@`, `---`, `+++`; strips leading change marker from body lines).
/// 3. **UngroundedInvariant** — any `Constraint::Invariant { .. }` present
///    AND `reason.verification.suite_status == SuiteStatus::NotRun`.
pub fn guard_reason(reason: &Reason, mech: &Mechanical) -> Result<(), RejectReason> {
    // Check 1: empty intent.
    if reason.intent.trim().is_empty() {
        return Err(RejectReason::EmptyIntent);
    }

    // Check 2: diff restatement (Jaccard >= 0.8, no constraints).
    if reason.constraints.is_empty() {
        let diff_content = strip_diff_metadata(&mech.diff_text);
        let j = jaccard_words(&reason.intent, &diff_content);
        if j >= 0.8 {
            return Err(RejectReason::DiffRestatement { jaccard: j });
        }
    }

    // Check 3: ungrounded invariant.
    let has_invariant = reason
        .constraints
        .iter()
        .any(|c| matches!(c, Constraint::Invariant { .. }));
    if has_invariant && reason.verification.suite_status == SuiteStatus::NotRun {
        return Err(RejectReason::UngroundedInvariant);
    }

    Ok(())
}

// ---------------------------------------------------------------------------
// Internal: Jaccard similarity on surface tokens
// ---------------------------------------------------------------------------

/// Extract surface tokens for Jaccard comparison.
///
/// Tokens are contiguous ascii-alphanumeric runs of length >= 3, lowercased.
/// Splitting on any non-alphanumeric character naturally filters punctuation,
/// diff metadata symbols (`@@`, `---`), and short noise tokens that carry
/// little semantic weight.
fn surface_tokens(text: &str) -> std::collections::HashSet<String> {
    let mut tokens = std::collections::HashSet::new();
    let mut buf = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            buf.push(c.to_ascii_lowercase());
        } else if !buf.is_empty() {
            if buf.len() >= 3 {
                tokens.insert(buf.clone());
            }
            buf.clear();
        }
    }
    if buf.len() >= 3 {
        tokens.insert(buf);
    }
    tokens
}

/// Strip diff metadata lines and the leading change-marker from body lines.
///
/// Removes lines starting with: `diff `, `@@`, `---`, `+++`.
/// For remaining body lines, strips the leading `+`, `-`, or ` ` marker.
/// Returns the resulting content concatenated with spaces.
fn strip_diff_metadata(diff_text: &str) -> String {
    diff_text
        .lines()
        .filter(|line| {
            !line.starts_with("diff ")
                && !line.starts_with("@@")
                && !line.starts_with("---")
                && !line.starts_with("+++")
        })
        .map(|line| {
            if line.starts_with(['+', '-', ' ']) {
                &line[1..]
            } else {
                line
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Compute Jaccard similarity between two strings treated as surface-token sets.
///
/// Tokens are ascii-alphanumeric runs of len>=3, lowercased.  If both sets are
/// empty, similarity is 0.0.
fn jaccard_words(a: &str, b: &str) -> f64 {
    let tokens_a = surface_tokens(a);
    let tokens_b = surface_tokens(b);
    if tokens_a.is_empty() && tokens_b.is_empty() {
        return 0.0;
    }
    let intersection = tokens_a.intersection(&tokens_b).count() as f64;
    let union = tokens_a.union(&tokens_b).count() as f64;
    if union == 0.0 {
        0.0
    } else {
        intersection / union
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::change_fact::{Constraint, Reason, SuiteStatus, Verification};
    use crate::mechanical::Mechanical;

    fn make_mech(diff_text: &str) -> Mechanical {
        Mechanical {
            files: vec![],
            symbols: vec![],
            diff_text: diff_text.to_owned(),
        }
    }

    fn make_reason(
        intent: &str,
        constraints: Vec<Constraint>,
        suite_status: SuiteStatus,
    ) -> Reason {
        Reason {
            intent: intent.to_owned(),
            constraints,
            verification: Verification {
                tests_passed: vec![],
                suite_status,
                anchors_at_verify: vec![],
            },
        }
    }

    // -----------------------------------------------------------------------
    // EmptyIntent
    // -----------------------------------------------------------------------

    #[test]
    fn empty_intent_rejected() {
        let mech = make_mech("diff text here");
        let reason = make_reason("", vec![], SuiteStatus::AllGreen);
        assert_eq!(guard_reason(&reason, &mech), Err(RejectReason::EmptyIntent));
    }

    #[test]
    fn whitespace_only_intent_rejected() {
        let mech = make_mech("diff text here");
        let reason = make_reason("   \t\n  ", vec![], SuiteStatus::AllGreen);
        assert_eq!(guard_reason(&reason, &mech), Err(RejectReason::EmptyIntent));
    }

    #[test]
    fn non_empty_intent_not_empty() {
        let mech = make_mech("some diff");
        let reason = make_reason("fix the crash in loader", vec![], SuiteStatus::AllGreen);
        assert_ne!(guard_reason(&reason, &mech), Err(RejectReason::EmptyIntent));
    }

    // -----------------------------------------------------------------------
    // DiffRestatement
    // -----------------------------------------------------------------------

    #[test]
    fn high_jaccard_no_constraints_rejected_as_restatement() {
        // Intent that copies most words from the diff text.
        let diff = "change the foo bar baz qux to handle edge case";
        let intent = "change the foo bar baz qux to handle edge case";
        let mech = make_mech(diff);
        let reason = make_reason(intent, vec![], SuiteStatus::AllGreen);
        match guard_reason(&reason, &mech) {
            Err(RejectReason::DiffRestatement { jaccard }) => {
                assert!(jaccard > 0.8, "expected jaccard > 0.8, got {jaccard}");
            }
            other => panic!("expected DiffRestatement, got {other:?}"),
        }
    }

    #[test]
    fn high_jaccard_with_constraints_not_restatement() {
        // When constraints are present, the DiffRestatement check is skipped.
        let diff = "change the foo bar baz qux to handle edge case";
        let intent = "change the foo bar baz qux to handle edge case";
        let mech = make_mech(diff);
        let constraints = vec![Constraint::Convention {
            statement: "no unwrap".into(),
        }];
        let reason = make_reason(intent, constraints, SuiteStatus::AllGreen);
        assert!(
            !matches!(
                guard_reason(&reason, &mech),
                Err(RejectReason::DiffRestatement { .. })
            ),
            "with constraints, DiffRestatement should not trigger"
        );
    }

    #[test]
    fn low_jaccard_no_constraints_accepted() {
        let diff = "@@ -1 +1 @@ - let x = 1; + let x = 99;";
        let intent = "fix performance bottleneck in hot path";
        let mech = make_mech(diff);
        let reason = make_reason(intent, vec![], SuiteStatus::AllGreen);
        assert!(
            guard_reason(&reason, &mech).is_ok(),
            "low Jaccard, no constraints should pass"
        );
    }

    // -----------------------------------------------------------------------
    // UngroundedInvariant
    // -----------------------------------------------------------------------

    #[test]
    fn invariant_without_tests_rejected() {
        let mech = make_mech("some diff");
        let constraints = vec![Constraint::Invariant {
            statement: "loop count must equal N".into(),
            guard_test: None,
        }];
        let reason = make_reason("important refactor", constraints, SuiteStatus::NotRun);
        assert_eq!(
            guard_reason(&reason, &mech),
            Err(RejectReason::UngroundedInvariant)
        );
    }

    #[test]
    fn invariant_with_suite_green_accepted() {
        let mech = make_mech("some diff");
        let constraints = vec![Constraint::Invariant {
            statement: "loop count must equal N".into(),
            guard_test: None,
        }];
        let reason = make_reason("important refactor", constraints, SuiteStatus::AllGreen);
        assert!(
            guard_reason(&reason, &mech).is_ok(),
            "Invariant with AllGreen suite should pass"
        );
    }

    #[test]
    fn convention_constraint_with_not_run_accepted() {
        // UngroundedInvariant only triggers for Invariant constraints, not Convention.
        let mech = make_mech("some diff");
        let constraints = vec![Constraint::Convention {
            statement: "no unwrap".into(),
        }];
        let reason = make_reason("clean up unwraps", constraints, SuiteStatus::NotRun);
        assert!(
            guard_reason(&reason, &mech).is_ok(),
            "Convention constraint should not trigger UngroundedInvariant"
        );
    }

    // -----------------------------------------------------------------------
    // FIX F: Realistic diff restatement detection
    // -----------------------------------------------------------------------

    #[test]
    fn realistic_diff_restatement_detected() {
        // With a realistic unified diff, the metadata lines (diff --git, @@, ---, +++)
        // previously drowned out the body tokens, making Jaccard artificially low
        // even when the intent parrots the code changes. After FIX F (strip metadata,
        // filter tokens), the restatement is correctly detected.
        let diff_text = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1 +1 @@
-pub fn handle() { alpha(); }
+pub fn handle() { beta(); }";

        // Intent parrots the body content tokens (handle, alpha, beta, pub).
        let intent = "pub handle alpha beta function";
        let mech = make_mech(diff_text);
        let reason = make_reason(intent, vec![], SuiteStatus::AllGreen);
        assert!(
            matches!(
                guard_reason(&reason, &mech),
                Err(RejectReason::DiffRestatement { .. })
            ),
            "parroting intent with realistic diff should be DiffRestatement"
        );
    }

    #[test]
    fn genuine_distinct_intent_passes_restatement_check() {
        // A distinct intent that doesn't overlap the diff content tokens passes.
        let diff_text = "\
diff --git a/src/lib.rs b/src/lib.rs
--- a/src/lib.rs
+++ b/src/lib.rs
@@ -1 +1 @@
-pub fn handle() { alpha(); }
+pub fn handle() { beta(); }";

        let intent = "improve reliability of the connection manager";
        let mech = make_mech(diff_text);
        let reason = make_reason(intent, vec![], SuiteStatus::AllGreen);
        assert!(
            guard_reason(&reason, &mech).is_ok(),
            "distinct intent must pass restatement check"
        );
    }

    // -----------------------------------------------------------------------
    // Jaccard edge cases
    // -----------------------------------------------------------------------

    #[test]
    fn jaccard_empty_strings_zero() {
        assert_eq!(jaccard_words("", ""), 0.0);
    }

    #[test]
    fn jaccard_identical_strings_one() {
        let j = jaccard_words("hello world", "hello world");
        assert!((j - 1.0).abs() < 1e-9, "identical should be 1.0, got {j}");
    }

    #[test]
    fn jaccard_disjoint_strings_zero() {
        let j = jaccard_words("alpha beta", "gamma delta");
        assert_eq!(j, 0.0);
    }
}
