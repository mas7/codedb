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

use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::azure_editor::{parse_search_replace, AzureOpenAiEditor};
use crate::edit_stage::EditOutcome;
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

After each edit the test suite runs and you receive the result. If tests fail, read \
the output, revise, and continue. Stop once tests pass. Output ONLY READ lines or \
SEARCH/REPLACE blocks — no other prose.";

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

/// Run the agentic edit loop for one (task, arm) pair.
///
/// Creates a single git worktree at `parent_sha` whose edit state accumulates
/// across turns.  Returns an [`EditOutcome`] (`passed` is `true` if `cargo test`
/// passed on any turn; `applied` is `true` if any edit was ever applied).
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
        "# Agentic transcript\n\ntask: {task_text}\nmax_turns: {max_turns}\ncontext_items: {}\n\n## Initial context\n{initial_context}\n",
        context_items.len()
    ));

    let mut any_applied = false;
    let mut any_timed_out = false;
    let mut passed_final = false;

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
        let reads = parse_read_requests(&resp);
        if !reads.is_empty() {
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
            messages.push(("user".to_owned(), reply));
            continue;
        }

        let blocks = parse_search_replace(&resp);
        if blocks.is_empty() {
            tr.push_str("[action] NONE (no READ request, no SEARCH/REPLACE block) — stopping\n");
            break;
        }

        // Apply every block; collect any whose SEARCH was not found.
        let mut not_found: Vec<String> = Vec::new();
        for b in &blocks {
            if apply_block(&wt, &b.path, &b.search, &b.replace) {
                any_applied = true;
                tr.push_str(&format!("[apply] {} OK\n", b.path));
            } else {
                not_found.push(b.path.clone());
                tr.push_str(&format!("[apply] {} SEARCH-NOT-FOUND\n", b.path));
            }
        }

        if !not_found.is_empty() {
            tr.push_str("[feedback] SEARCH not found; asked model to READ and retry\n");
            messages.push((
                "user".to_owned(),
                format!(
                    "SEARCH text not found in: {}. READ the file(s) for their exact current \
                     content and retry the edit.",
                    not_found.join(", ")
                ),
            ));
            continue;
        }

        // All blocks applied — run the test suite.
        let (passed, timed_out, tail) = run_cargo_test(&wt, timeout);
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
            break;
        }
        messages.push((
            "user".to_owned(),
            format!("Tests did not pass. Output:\n{tail}\n\nRevise and continue."),
        ));
    }

    let outcome = EditOutcome {
        applied: any_applied,
        passed: passed_final,
        timed_out: any_timed_out,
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
