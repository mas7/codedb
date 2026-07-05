//! Multi-step (agentic) editor loop.
//!
//! Unlike the single-shot edit stage (one model call → SEARCH/REPLACE → apply →
//! test), this loop lets the model work over several turns: it can READ a file's
//! full current content, EDIT via SEARCH/REPLACE, see the resulting `cargo test`
//! output, and revise — until tests pass or a turn budget is exhausted.
//!
//! This is both the realistic way an agent would use CodeDB context and the
//! natural remedy for the single-shot disadvantage of compressed context: the
//! agent reads full file content on demand rather than depending on the initial
//! context carrying every literal line it needs to edit.
//!
//! Both benchmark arms run the SAME loop with the SAME read tool — they differ
//! only in their *initial* context, so the comparison isolates which starting
//! context gets the agent to a passing edit in fewer turns.

use std::collections::{BTreeSet, HashSet};
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::azure_editor::{parse_search_replace, AzureOpenAiEditor};
use crate::edit_stage::{failing_tests, passing_tests, EditOutcome};
use crate::replay::BenchError;
use crate::types::SurfacedItem;

/// System prompt describing the agentic READ/EDIT protocol.
const AGENTIC_SYSTEM_PROMPT: &str = "\
You are a coding agent fixing a Rust repository. Work in steps. Each turn, output \
EITHER read requests OR edits — never both.

To read a file's full current content, output one or more lines of the form:
READ: path/to/file.rs
You will receive the contents next turn. READ a file before editing it if you are \
not certain of its exact current lines.

To edit, output one or more SEARCH/REPLACE blocks. Each block is exactly:
path/to/file.rs
<<<<<<< SEARCH
the exact current lines
=======
the new lines
>>>>>>> REPLACE
The first line is a bare relative path (no brackets/quotes). The SEARCH text must \
match the CURRENT file content EXACTLY (whitespace-sensitive); copy it verbatim.

After each edit the test suite runs automatically and you receive the result. If \
tests fail, read the output, revise, and continue. You decide how many turns you \
need — the loop ends on its own once tests pass.

Make the SMALLEST change that makes the failing tests pass: change the fewest lines \
possible — often a single expression, attribute, or `#[cfg(...)]` predicate at the \
exact failing site. Do NOT refactor, consolidate macros, rename, or restructure \
code the task does not require; broad rewrites usually break compilation. Prefer \
the one-line fix at the precise site over a larger change elsewhere.

Never resubmit an edit that already failed. If you are stuck on the current \
(already-edited) code and cannot find a better fix from here, output a single line \
RESET to discard ALL of your changes and start over from the original files.

Output ONLY READ lines, SEARCH/REPLACE blocks, or a lone RESET — no other prose.";

/// Maximum characters of `cargo test` output fed back to the model per turn.
const MAX_FEEDBACK_CHARS: usize = 2000;

// ---------------------------------------------------------------------------
// Worktree guard (cumulative edit state lives here across turns)
// ---------------------------------------------------------------------------

struct WorktreeGuard<'a> {
    repo: &'a Path,
    path: std::path::PathBuf,
}

impl Drop for WorktreeGuard<'_> {
    fn drop(&mut self) {
        let _ = Command::new("git")
            .arg("-C")
            .arg(self.repo)
            .args(["worktree", "remove", "--force"])
            .arg(&self.path)
            .output();
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

// ---------------------------------------------------------------------------
// READ-request parsing
// ---------------------------------------------------------------------------

/// Extract `READ: <path>` requests from a model turn (one path per matching line).
fn parse_read_requests(resp: &str) -> Vec<String> {
    resp.lines()
        .filter_map(|line| {
            let t = line.trim();
            let rest = t
                .strip_prefix("READ:")
                .or_else(|| t.strip_prefix("READ "))?;
            let p = rest
                .trim()
                .trim_matches(|c: char| matches!(c, '`' | '<' | '>' | '"'))
                .trim();
            if p.is_empty() {
                None
            } else {
                Some(p.to_owned())
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Loop-control helpers (RESET + state fingerprint)
// ---------------------------------------------------------------------------

/// True if the model is asking to discard all edits and restart: a line that is
/// exactly `RESET` (case-insensitive) with no SEARCH/REPLACE block present.
fn is_reset_request(resp: &str) -> bool {
    let has_block = resp.lines().any(|l| l.trim() == "<<<<<<< SEARCH");
    !has_block && resp.lines().any(|l| l.trim().eq_ignore_ascii_case("RESET"))
}

/// Fingerprint the current on-disk content of every touched file.
///
/// Hashing the *resulting state* (not the SEARCH/REPLACE blocks) lets the loop
/// detect a model that edits its way back to a state it has already tried and
/// failed — even when the blocks that produced it differ (e.g. one turn reverts
/// the previous turn). `touched` is the set of paths edited at least once.
fn state_fingerprint(wt: &Path, touched: &BTreeSet<String>) -> u64 {
    use std::collections::hash_map::DefaultHasher;
    use std::hash::{Hash, Hasher};
    let mut h = DefaultHasher::new();
    for p in touched {
        p.hash(&mut h);
        match std::fs::read(wt.join(p)) {
            Ok(bytes) => bytes.hash(&mut h),
            Err(_) => 0u8.hash(&mut h),
        }
    }
    h.finish()
}

/// Restore every tracked file in the worktree to its `parent_sha` (detached-HEAD)
/// content, discarding all accumulated edits. The loop only ever edits existing
/// tracked files, so `git reset --hard` (reset index + working tree to HEAD)
/// fully reverts. Returns `true` on success.
fn restore_worktree(wt: &Path) -> bool {
    Command::new("git")
        .arg("-C")
        .arg(wt)
        .args(["reset", "--hard"])
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// SR apply to the persistent worktree
// ---------------------------------------------------------------------------

/// Apply one SEARCH/REPLACE block to a file in `wt`. Returns `true` if the
/// search text was found and replaced; `false` if the file is missing or the
/// search text does not occur (the caller surfaces that to the model).
fn apply_block(wt: &Path, path: &str, search: &str, replace: &str) -> bool {
    let full = wt.join(path);
    let Ok(content) = std::fs::read_to_string(&full) else {
        return false;
    };
    let Some(pos) = content.find(search) else {
        return false;
    };
    let mut updated = String::with_capacity(content.len() + replace.len());
    updated.push_str(&content[..pos]);
    updated.push_str(replace);
    updated.push_str(&content[pos + search.len()..]);
    std::fs::write(&full, updated).is_ok()
}

// ---------------------------------------------------------------------------
// cargo test with timeout
// ---------------------------------------------------------------------------

/// Run `cargo test` in `wt`, polling with a timeout. Returns
/// `(passed, timed_out, output_tail)`.
fn run_cargo_test(wt: &Path, timeout: Duration) -> (bool, bool, String) {
    let mut child = match Command::new("cargo")
        .arg("test")
        .args(["--lib", "--tests"]) // skip doctests (docs examples, not the fix's pass/fail signal)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(wt)
        .spawn()
    {
        Ok(c) => c,
        Err(e) => return (false, false, format!("failed to spawn cargo test: {e}")),
    };

    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let out = child.wait_with_output().ok();
                let mut buf = String::new();
                if let Some(o) = out {
                    buf.push_str(&String::from_utf8_lossy(&o.stdout));
                    buf.push_str(&String::from_utf8_lossy(&o.stderr));
                }
                let tail = if buf.len() > MAX_FEEDBACK_CHARS {
                    buf[buf.len() - MAX_FEEDBACK_CHARS..].to_owned()
                } else {
                    buf
                };
                return (status.success(), false, tail);
            }
            Ok(None) => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait();
                    return (false, true, "cargo test timed out".to_owned());
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            Err(e) => return (false, false, format!("try_wait failed: {e}")),
        }
    }
}

// ---------------------------------------------------------------------------
// The agentic loop
// ---------------------------------------------------------------------------

/// Render the initial context block (files + ranges + content) for the prompt.
fn render_context(task_text: &str, items: &[SurfacedItem]) -> String {
    let mut buf = String::new();
    buf.push_str("Task: ");
    buf.push_str(task_text);
    buf.push_str("\n\nInitial context (you may READ any file for its full current content):\n\n");
    for item in items {
        buf.push_str(&format!(
            "File: {} (bytes {}..{})\n```\n{}\n```\n\n",
            item.file, item.byte_range.0, item.byte_range.1, item.content
        ));
    }
    buf
}

/// Distil the first compiler error (its diagnostic line plus any
/// `expected … found …` hint) from a `cargo test` tail into one compact line for
/// the failed-attempts ledger. Falls back to a generic message if none is found.
fn extract_key_error(tail: &str) -> String {
    let mut lines = tail.lines();
    while let Some(l) = lines.next() {
        let t = l.trim();
        if t.starts_with("error[") || (t.starts_with("error:") && !t.contains("could not compile"))
        {
            let mut out = t.to_owned();
            for follow in lines.by_ref().take(8) {
                let f = follow.trim();
                if f.contains("expected") && f.contains("found") {
                    out.push_str(" — ");
                    out.push_str(f);
                    break;
                }
            }
            return out;
        }
    }
    "tests failed".to_owned()
}

/// Render the accumulated failed attempts as an explicit "do not repeat" block,
/// so the model gets a structured failure memory each turn instead of only the
/// raw compiler dump. Empty when nothing has failed yet.
fn render_attempt_ledger(attempts: &[String]) -> String {
    // A/B toggle: CODEDB_NO_LEDGER=1 suppresses the ledger so the model gets only
    // the raw cargo output (the pre-ledger behavior), to measure the ledger's effect.
    if attempts.is_empty() || std::env::var_os("CODEDB_NO_LEDGER").is_some() {
        return String::new();
    }
    let mut s =
        String::from("\nAPPROACHES ALREADY TRIED AND FAILED — do NOT repeat any of these:\n");
    for (i, a) in attempts.iter().enumerate() {
        s.push_str(&format!("  {}. {}\n", i + 1, a));
    }
    s
}

/// Push a user message to the conversation AND log it verbatim to the transcript,
/// so the FULL exchange the model sees (feedback, nudges, the failure ledger, READ
/// replies) is debuggable after the fact — not just the model's own turns.
fn push_user(messages: &mut Vec<(String, String)>, tr: &mut String, msg: String) {
    tr.push_str(&format!("\n### served to model\n{msg}\n"));
    messages.push(("user".to_owned(), msg));
}

/// Run the agentic edit loop for one (task, arm) pair.
///
/// Creates a single git worktree at `parent_sha` whose edit state accumulates
/// across turns.  Returns an [`EditOutcome`] (`passed` is `true` if `cargo test`
/// passed on any turn; `applied` is `true` if any edit was ever applied).
///
/// `max_turns` is a **safety ceiling**, not a fixed schedule. The model decides
/// when it is finished: the loop ends early when tests pass, when the model emits
/// `RESET`-then-stalls, or after `MAX_STALL` consecutive non-progress turns
/// (repeated unappliable edits, or oscillation back into a previously-failed
/// state). This prevents the run-out-of-turns-while-looping failure mode while
/// still bounding cost.
///
/// # Errors
///
/// Returns [`BenchError`] only on git/worktree setup failure; model and
/// apply/test failures are captured in the loop, not propagated.
#[allow(clippy::too_many_arguments)]
pub fn run_agentic_edit(
    repo: &Path,
    parent_sha: &str,
    task_text: &str,
    context_items: &[SurfacedItem],
    editor: &AzureOpenAiEditor,
    max_turns: u32,
    timeout: Duration,
    audit: Option<&Path>,
) -> Result<EditOutcome, BenchError> {
    // Unique, not-yet-existing worktree path.
    let wt_tmp = tempfile::TempDir::new().map_err(BenchError::Io)?;
    let wt = wt_tmp.path().to_path_buf();
    drop(wt_tmp);

    let add = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["worktree", "add", "--detach"])
        .arg(&wt)
        .arg(parent_sha)
        .output()
        .map_err(BenchError::Io)?;
    if !add.status.success() {
        return Err(BenchError::Git(format!(
            "worktree add failed: {}",
            String::from_utf8_lossy(&add.stderr)
        )));
    }
    let _guard = WorktreeGuard {
        repo,
        path: wt.clone(),
    };

    let initial_context = render_context(task_text, context_items);
    let mut messages: Vec<(String, String)> = vec![
        ("system".to_owned(), AGENTIC_SYSTEM_PROMPT.to_owned()),
        ("user".to_owned(), initial_context.clone()),
    ];

    // Full audit transcript: every model response, parsed action, apply result,
    // and test outcome, so a run can be inspected turn-by-turn after the fact.
    let mut tr = String::new();
    tr.push_str(&format!(
        "# Agentic transcript\n\ntask: {task_text}\nmax_turns: {max_turns}\ncontext_items: {}\n\n## System prompt\n{AGENTIC_SYSTEM_PROMPT}\n\n## Initial context\n{initial_context}\n",
        context_items.len()
    ));

    let mut any_applied = false;
    let mut any_timed_out = false;
    let mut passed_final = false;

    // Loop-control state. `max_turns` is a SAFETY CEILING, not a fixed schedule:
    // the loop ends as soon as tests pass, or the model stalls (`MAX_STALL`
    // consecutive turns with no new testable progress), so the model effectively
    // decides when it is finished.
    //  - `touched`       = every file edited at least once (fingerprint domain).
    //  - `failed_states` = fingerprints of edited-file states that already failed
    //    tests, so the model cannot burn turns oscillating back into a known-bad
    //    state (the exact failure mode seen in task 7fe62b51).
    //  - `stall`         = consecutive non-progress turns; a genuinely new attempt
    //    (READ, RESET, or a not-yet-seen failing state) resets it to 0.
    const MAX_STALL: u32 = 2;
    // Consecutive READ-only turns tolerated before the loop stops rewarding reads
    // and requires an edit. A model that keeps reading without editing burns the
    // turn budget (seen post-RESET in 7fe62b51/efdb11a2); reading is progress only
    // up to a point. Reset to 0 whenever the model attempts an edit.
    const MAX_READS_WITHOUT_EDIT: u32 = 3;
    let mut reads_without_edit: u32 = 0;
    let mut touched: BTreeSet<String> = BTreeSet::new();
    let mut failed_states: HashSet<u64> = HashSet::new();
    let mut stall: u32 = 0;
    // Reflection accumulator (P5 feedback): tests that ever failed, the tests
    // passing on the final turn, and the number of tested rounds. A test in
    // (last_passing ∩ ever_failed) is one the task broke and then recovered — the
    // catching test of an R1 repeat-hazard.
    let mut ever_failed: BTreeSet<String> = BTreeSet::new();
    let mut last_passing: BTreeSet<String> = BTreeSet::new();
    let mut test_rounds: u32 = 0;
    // Structured failure memory served back each turn: "edited X → <error>", so the
    // model gets an explicit "do not repeat" signal, not just the raw cargo dump.
    let mut failed_attempts: Vec<String> = Vec::new();

    for turn in 0..max_turns.max(1) {
        let resp = editor.chat(&messages)?;
        tr.push_str(&format!(
            "\n## Turn {} — model response\n{resp}\n",
            turn + 1
        ));
        if resp.trim().is_empty() {
            tr.push_str("[action] EMPTY response (rate-limited or refused) — stopping\n");
            break;
        }
        messages.push(("assistant".to_owned(), resp.clone()));

        // READ requests take priority: a turn that asks to read does not edit.
        // Reading is progress (the model is gathering context), so reset stall.
        let reads = parse_read_requests(&resp);
        if !reads.is_empty() {
            reads_without_edit += 1;
            if reads_without_edit > MAX_READS_WITHOUT_EDIT {
                // The model keeps reading without ever editing — stop rewarding it
                // and require an edit (the contents are already in the transcript).
                stall += 1;
                tr.push_str(&format!(
                    "[action] READ (excessive: {reads_without_edit} read-only turns, no edit) — requiring an edit\n"
                ));
                if stall >= MAX_STALL {
                    tr.push_str("[stop] stalled (kept reading without editing)\n");
                    break;
                }
                push_user(
                    &mut messages,
                    &mut tr,
                    "You have read enough — the file contents are already above. Do NOT READ \
                     again. Output your minimal SEARCH/REPLACE edit NOW."
                        .to_owned(),
                );
                continue;
            }
            stall = 0;
            tr.push_str(&format!("[action] READ {reads:?}\n"));
            let mut reply = String::new();
            for path in &reads {
                match std::fs::read_to_string(wt.join(path)) {
                    Ok(c) => {
                        tr.push_str(&format!("  - {path}: {} bytes\n", c.len()));
                        reply.push_str(&format!("{path}:\n```\n{c}\n```\n\n"));
                    }
                    Err(_) => {
                        tr.push_str(&format!("  - {path}: NOT FOUND\n"));
                        reply.push_str(&format!("{path}: FILE NOT FOUND\n\n"));
                    }
                }
            }
            push_user(&mut messages, &mut tr, reply);
            continue;
        }

        // RESET: discard all edits and restore the original files so the model can
        // escape a hole it dug itself into. A deliberate restart counts as progress.
        if is_reset_request(&resp) {
            let ok = restore_worktree(&wt);
            touched.clear();
            stall = 0;
            tr.push_str(&format!(
                "[action] RESET — worktree restore {}\n",
                if ok { "OK" } else { "FAILED" }
            ));
            push_user(
                &mut messages,
                &mut tr,
                format!(
                    "All changes discarded; every file is back to its ORIGINAL content. Choose a \
                     DIFFERENT and SMALLER edit than before — the minimal change at the exact \
                     failing site. If you are unsure of the exact current lines, READ the file \
                     ONCE, then output your edit as a SEARCH/REPLACE block.{}",
                    render_attempt_ledger(&failed_attempts)
                ),
            );
            continue;
        }

        let blocks = parse_search_replace(&resp);
        if blocks.is_empty() {
            // The model produced neither a READ nor a valid edit block — usually it
            // wrote a plan in prose. Nudge it to emit the actual edit rather than
            // quitting the whole run (a real fragility: one prose turn ended the arm
            // with zero edits).
            stall += 1;
            tr.push_str("[action] NONE (prose, no edit block) — nudging for the edit\n");
            if stall >= MAX_STALL {
                tr.push_str("[stop] stalled (no edit produced after nudges)\n");
                break;
            }
            push_user(
                &mut messages,
                &mut tr,
                "You did not output a SEARCH/REPLACE block. Do NOT explain — output the \
                 exact edit NOW as one or more SEARCH/REPLACE blocks (or a READ line, or \
                 RESET). Follow the block format exactly."
                    .to_owned(),
            );
            continue;
        }

        // The model is attempting an edit (not looping on reads) — refresh the
        // read budget so a later, post-edit re-read is allowed again.
        reads_without_edit = 0;

        // Apply every block; collect any whose SEARCH was not found.
        let mut not_found: Vec<String> = Vec::new();
        for b in &blocks {
            if apply_block(&wt, &b.path, &b.search, &b.replace) {
                any_applied = true;
                touched.insert(b.path.clone());
                tr.push_str(&format!("[apply] {} OK\n", b.path));
            } else {
                not_found.push(b.path.clone());
                tr.push_str(&format!("[apply] {} SEARCH-NOT-FOUND\n", b.path));
            }
        }

        if !not_found.is_empty() {
            stall += 1;
            tr.push_str("[feedback] SEARCH not found; asked model to READ and retry\n");
            if stall >= MAX_STALL {
                tr.push_str("[stop] stalled (repeated unappliable edits)\n");
                break;
            }
            push_user(
                &mut messages,
                &mut tr,
                format!(
                    "SEARCH text not found in: {}. READ the file(s) for their exact current \
                     content and retry the edit.",
                    not_found.join(", ")
                ),
            );
            continue;
        }

        // Loop-break: if these edits reproduce a state already tested-and-failed,
        // do not waste a test run — require a substantially different tack or RESET.
        let fp = state_fingerprint(&wt, &touched);
        if failed_states.contains(&fp) {
            stall += 1;
            tr.push_str("[loop] edit reproduces a previously-failed state — not re-testing\n");
            if stall >= MAX_STALL {
                tr.push_str("[stop] stalled (oscillating into a previously-failed state)\n");
                break;
            }
            push_user(
                &mut messages,
                &mut tr,
                "That edit reproduces a code state you already tried, whose tests failed. \
                 Do NOT repeat it. Make a substantially different fix, or output RESET on \
                 its own line to discard all changes and start over."
                    .to_owned(),
            );
            continue;
        }

        // A genuinely new state — run the test suite.
        let (passed, timed_out, tail) = run_cargo_test(&wt, timeout);
        test_rounds += 1;
        if timed_out {
            any_timed_out = true;
        }
        let verdict = if passed {
            "PASSED"
        } else if timed_out {
            "TIMED_OUT"
        } else {
            "FAILED"
        };
        tr.push_str(&format!("[test] {verdict}\n{tail}\n"));
        if passed {
            passed_final = true;
            last_passing = passing_tests(&tail);
            break;
        }
        // Record which named tests failed this round (for R1 recovery detection).
        ever_failed.extend(failing_tests(&tail));
        // Distil this failure into the "already tried" ledger: which files were
        // edited + the key compiler error. Served explicitly below so the model
        // stops repeating the same failing approach.
        let edited: Vec<&str> = blocks.iter().map(|b| b.path.as_str()).collect();
        failed_attempts.push(format!(
            "edited {} → {}",
            edited.join(", "),
            extract_key_error(&tail)
        ));
        // New failing state: record it (to catch later oscillation) and keep going.
        // A new attempt is progress, so reset the stall counter.
        failed_states.insert(fp);
        stall = 0;
        let ledger = render_attempt_ledger(&failed_attempts);
        let guidance = if ledger.is_empty() {
            "Revise and continue."
        } else {
            "Revise and continue with a DIFFERENT function or idiom (do not repeat a \
             failed approach above)."
        };
        push_user(
            &mut messages,
            &mut tr,
            format!(
                "Tests did not pass. Output:\n{tail}\n{ledger}\n{guidance} If stuck, output \
                 RESET on its own line to start over."
            ),
        );
    }

    // A recovered test is one that failed on some earlier round and passes on the
    // final round — the task broke it and then fixed it (an R1 catching test).
    let recovered_tests: BTreeSet<String> =
        last_passing.intersection(&ever_failed).cloned().collect();
    let outcome = EditOutcome {
        applied: any_applied,
        passed: passed_final,
        timed_out: any_timed_out,
        turns_used: test_rounds,
        edited_files: touched,
        recovered_tests,
    };
    tr.push_str(&format!(
        "\n## OUTCOME: applied={} passed={} timed_out={}\n",
        outcome.applied, outcome.passed, outcome.timed_out
    ));
    if let Some(p) = audit {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let _ = std::fs::write(p, &tr);
    }
    Ok(outcome)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parse_read_requests_variants() {
        let r =
            parse_read_requests("READ: src/lib.rs\nREAD `src/a.rs`\nnot a read\nREAD: <src/b.rs>");
        assert_eq!(r, vec!["src/lib.rs", "src/a.rs", "src/b.rs"]);
        assert!(parse_read_requests("no reads here").is_empty());
    }

    #[test]
    fn is_reset_request_recognizes_lone_reset() {
        assert!(is_reset_request("RESET"));
        assert!(is_reset_request("reset")); // case-insensitive
        assert!(is_reset_request("I'm stuck.\nRESET\n"));
        // A RESET alongside an actual edit block is NOT a reset (the edit wins).
        assert!(!is_reset_request(
            "RESET\nsrc/a.rs\n<<<<<<< SEARCH\nx\n=======\ny\n>>>>>>> REPLACE"
        ));
        assert!(!is_reset_request("READ: src/a.rs"));
        assert!(!is_reset_request("no control token here"));
    }

    #[test]
    fn state_fingerprint_distinguishes_states() {
        let tmp = tempfile::TempDir::new().expect("tmp");
        let wt = tmp.path();
        std::fs::write(wt.join("a.rs"), "fn a() {}\n").expect("write a");
        let mut touched = BTreeSet::new();
        touched.insert("a.rs".to_owned());

        let fp1 = state_fingerprint(wt, &touched);
        // Same content → same fingerprint (deterministic).
        assert_eq!(fp1, state_fingerprint(wt, &touched));

        // Different content → different fingerprint.
        std::fs::write(wt.join("a.rs"), "fn a() { 1 }\n").expect("rewrite a");
        let fp2 = state_fingerprint(wt, &touched);
        assert_ne!(fp1, fp2);

        // Restoring the original content reproduces the original fingerprint —
        // this is exactly how oscillation back to a failed state is detected.
        std::fs::write(wt.join("a.rs"), "fn a() {}\n").expect("restore a");
        assert_eq!(fp1, state_fingerprint(wt, &touched));
    }

    #[test]
    fn apply_block_found_and_not_found() {
        let tmp = tempfile::TempDir::new().expect("tmp");
        let f = tmp.path().join("x.rs");
        std::fs::write(&f, "fn a() -> u32 { 0 }\n").expect("write");
        assert!(apply_block(
            tmp.path(),
            "x.rs",
            "fn a() -> u32 { 0 }",
            "fn a() -> u32 { 42 }"
        ));
        assert_eq!(
            std::fs::read_to_string(&f).expect("read"),
            "fn a() -> u32 { 42 }\n"
        );
        // Search no longer present → not found.
        assert!(!apply_block(tmp.path(), "x.rs", "fn a() -> u32 { 0 }", "z"));
        // Missing file → not found.
        assert!(!apply_block(tmp.path(), "missing.rs", "a", "b"));
    }
}
