//! Azure OpenAI gpt-4o editor and SEARCH/REPLACE applier.
//!
//! This module wires a real LLM editor into the [`EditorModel`] harness and
//! provides a SEARCH/REPLACE format parser and sandbox applier that is more
//! robust than the unified-diff path (no fabricated line numbers, no
//! `git apply` I/O failures).
//!
//! ## Key items
//!
//! - [`AzureOpenAiEditor`] — LLM editor backed by Azure OpenAI, configured
//!   entirely from environment variables (no credentials in source).
//! - [`SrBlock`] — a single parsed SEARCH/REPLACE block.
//! - [`parse_search_replace`] — extract SR blocks from raw model output.
//! - [`apply_search_replace_and_test`] — apply SR blocks to a sandboxed git
//!   worktree and run `cargo test`.

use std::io::Write as IoWrite;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use crate::edit_stage::{EditOutcome, EditorModel};
use crate::replay::BenchError;
use crate::types::TestSignal;

// ---------------------------------------------------------------------------
// System prompt
// ---------------------------------------------------------------------------

/// Instruction text sent as the system message to the Azure OpenAI deployment.
///
/// Tells the model to emit ONLY SEARCH/REPLACE blocks in the canonical format
/// and to make the smallest possible edit.
const SYSTEM_PROMPT: &str = "\
You are a code editor. Produce edits as SEARCH/REPLACE blocks in the exact \
format shown below. Output ONLY the blocks — no prose, no markdown fences, \
no explanation.

Format for each block. The FIRST line is the file path written plainly, with NO \
surrounding angle brackets, quotes, or backticks:

path/to/file.rs
<<<<<<< SEARCH
the exact existing lines to find
=======
the replacement lines
>>>>>>> REPLACE

Rules:
- The first line of each block is a bare relative file path (e.g. src/probe.rs).
- The SEARCH text must match the file content EXACTLY (whitespace-sensitive); copy it verbatim.
- Do not use line numbers.
- Make the smallest edit that satisfies the task.
- You may output one or more blocks.";

// ---------------------------------------------------------------------------
// AzureOpenAiEditor
// ---------------------------------------------------------------------------

/// An [`EditorModel`] backed by an Azure OpenAI deployment (e.g. gpt-4o).
///
/// Configured entirely from environment variables; see [`AzureOpenAiEditor::from_env`].
/// The HTTP request is made by shelling out to `curl` — no heavy async HTTP
/// dependency is introduced.  The API key is never written to disk; it travels
/// only as a `curl` command-line argument.
pub struct AzureOpenAiEditor {
    endpoint: String,
    api_key: String,
    deployment: String,
    api_version: String,
}

impl AzureOpenAiEditor {
    /// Construct an editor from environment variables.
    ///
    /// **Required variables**
    ///
    /// | Variable | Example |
    /// |---|---|
    /// | `AZURE_OPENAI_ENDPOINT` | `https://my-resource.openai.azure.com/` |
    /// | `AZURE_OPENAI_API_KEY` | `<your key>` |
    /// | `AZURE_OPENAI_DEPLOYMENT` | `gpt-4o` |
    ///
    /// **Optional**
    ///
    /// | Variable | Default |
    /// |---|---|
    /// | `AZURE_OPENAI_API_VERSION` | `2025-01-01-preview` |
    ///
    /// # Errors
    ///
    /// Returns [`BenchError::Gate`] if any required variable is unset.
    pub fn from_env() -> Result<Self, BenchError> {
        let require = |name: &str| -> Result<String, BenchError> {
            std::env::var(name).map_err(|_| BenchError::Gate(format!("env var {name} is not set")))
        };
        let endpoint = require("AZURE_OPENAI_ENDPOINT")?;
        let api_key = require("AZURE_OPENAI_API_KEY")?;
        let deployment = require("AZURE_OPENAI_DEPLOYMENT")?;
        let api_version = std::env::var("AZURE_OPENAI_API_VERSION")
            .unwrap_or_else(|_| "2025-01-01-preview".to_owned());
        Ok(Self {
            endpoint,
            api_key,
            deployment,
            api_version,
        })
    }
}

impl AzureOpenAiEditor {
    /// Multi-turn chat completion against the Azure deployment.
    ///
    /// `messages` is a list of `(role, content)` pairs where `role` is one of
    /// `"system"`, `"user"`, or `"assistant"`.  Returns the assistant's reply
    /// text (the `choices[0].message.content`).
    ///
    /// Shares the robust transport with [`AzureOpenAiEditor::edit`]: status-aware
    /// retry with exponential backoff on transient failures (429/5xx/empty), and
    /// graceful degradation to an empty string on a persistent or non-retryable
    /// failure (so a benchmark loop is never aborted by one bad call).
    ///
    /// # Errors
    ///
    /// Returns [`BenchError`] only on local I/O failure (temp file / curl spawn).
    pub fn chat(&self, messages: &[(String, String)]) -> Result<String, BenchError> {
        let msg_json: Vec<serde_json::Value> = messages
            .iter()
            .map(|(role, content)| serde_json::json!({"role": role, "content": content}))
            .collect();
        let body = serde_json::json!({
            "messages": msg_json,
            "temperature": 0,
            "max_tokens": 4096
        });
        let body_str = serde_json::to_string(&body)
            .map_err(|e| BenchError::Gate(format!("serialize body: {e}")))?;

        let endpoint = self.endpoint.trim_end_matches('/');
        let url = format!(
            "{endpoint}/openai/deployments/{dep}/chat/completions?api-version={ver}",
            dep = self.deployment,
            ver = self.api_version,
        );

        const MAX_ATTEMPTS: u32 = 8;
        let mut attempt: u32 = 0;
        loop {
            attempt += 1;

            let mut body_file = tempfile::NamedTempFile::new().map_err(BenchError::Io)?;
            body_file
                .write_all(body_str.as_bytes())
                .map_err(BenchError::Io)?;
            body_file.flush().map_err(BenchError::Io)?;

            let output = Command::new("curl")
                .args([
                    "-s",
                    "-w",
                    "\n__META__%{http_code}|%header{retry-after}",
                    "-X",
                    "POST",
                ])
                .arg(&url)
                .arg("-H")
                .arg("Content-Type: application/json")
                .arg("-H")
                .arg(format!("api-key: {}", self.api_key))
                .arg("-d")
                .arg(format!("@{}", body_file.path().display()))
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .map_err(BenchError::Io)?;
            drop(body_file);

            let raw = String::from_utf8_lossy(&output.stdout).into_owned();
            // Tail format: "<body>\n__META__<http_code>|<retry-after-seconds>".
            let (body_part, status_code, retry_after_secs): (&str, u16, Option<u64>) =
                match raw.rsplit_once("__META__") {
                    Some((b, meta)) => {
                        let (code, ra) = meta.split_once('|').unwrap_or((meta, ""));
                        (
                            b,
                            code.trim().parse().unwrap_or(0),
                            ra.trim().parse::<u64>().ok(),
                        )
                    }
                    None => (raw.as_str(), 0, None),
                };

            let transient = !output.status.success()
                || status_code == 429
                || (500..=599).contains(&status_code)
                || status_code == 0;

            if transient {
                if attempt >= MAX_ATTEMPTS {
                    eprintln!(
                        "azure editor: giving up after {attempt} attempts (last HTTP {status_code}); treating as empty reply"
                    );
                    return Ok(String::new());
                }
                // Honor Azure's Retry-After (seconds) on a 429/throttle; otherwise
                // exponential backoff in seconds. Capped at 90s so one call can ride
                // out a full per-minute (TPM/RPM) window without a pathological wait.
                let exp = 1u64 << (attempt - 1); // 1, 2, 4, 8, 16, 32, 64
                let wait = retry_after_secs.filter(|&r| r > 0).unwrap_or(exp).min(90);
                std::thread::sleep(Duration::from_secs(wait));
                continue;
            }

            let json: serde_json::Value = match serde_json::from_str(body_part.trim()) {
                Ok(v) => v,
                Err(_) => {
                    eprintln!("azure editor: unparseable body (HTTP {status_code}); empty reply");
                    return Ok(String::new());
                }
            };
            if let Some(err_obj) = json.get("error") {
                eprintln!("azure editor: API error (HTTP {status_code}): {err_obj}; empty reply");
                return Ok(String::new());
            }
            let content = json["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or("");
            return Ok(content.to_owned());
        }
    }
}

impl EditorModel for AzureOpenAiEditor {
    /// Send `prompt` to the Azure OpenAI deployment and return the raw model output.
    ///
    /// Callers should pass the returned string through [`parse_search_replace`]
    /// to extract the edit blocks, then feed them to
    /// [`apply_search_replace_and_test`].
    ///
    /// The request body (containing the prompt) is serialised to a temporary
    /// file that is removed before this function returns.  The API key is
    /// passed directly as a `curl` argument and is never written to disk.
    ///
    /// # Errors
    ///
    /// Returns [`BenchError`] on I/O failure, non-zero `curl` exit, or an
    /// unexpected JSON structure in the Azure response.
    fn edit(&self, prompt: &str) -> Result<String, BenchError> {
        // Build the JSON request body.  The API key is NOT included here.
        // `max_tokens` is 4096 (Azure's default gpt-4o cap) so a long
        // SEARCH/REPLACE response is not truncated to `finish_reason: length`.
        let body = serde_json::json!({
            "messages": [
                {"role": "system",  "content": SYSTEM_PROMPT},
                {"role": "user",    "content": prompt}
            ],
            "temperature": 0,
            "max_tokens": 4096
        });
        let body_str = serde_json::to_string(&body)
            .map_err(|e| BenchError::Gate(format!("serialize body: {e}")))?;

        let endpoint = self.endpoint.trim_end_matches('/');
        let url = format!(
            "{endpoint}/openai/deployments/{dep}/chat/completions?api-version={ver}",
            dep = self.deployment,
            ver = self.api_version,
        );

        // Transient failures (429 rate-limit, 5xx, empty/garbled body, network
        // blips) are retried with exponential backoff per Azure guidance.  A
        // persistent failure degrades to an EMPTY edit (an unsolved task) rather
        // than a fatal error, so one bad call never aborts a whole benchmark run.
        const MAX_ATTEMPTS: u32 = 5;
        let mut attempt: u32 = 0;
        loop {
            attempt += 1;

            // Write the body to a temp file so curl reads it from a path.
            let mut body_file = tempfile::NamedTempFile::new().map_err(BenchError::Io)?;
            body_file
                .write_all(body_str.as_bytes())
                .map_err(BenchError::Io)?;
            body_file.flush().map_err(BenchError::Io)?;

            // `-w` appends the HTTP status after the body so we can distinguish a
            // 200 from a 429/5xx (curl's exit code is 0 for any HTTP response).
            let output = Command::new("curl")
                .args(["-s", "-w", "\nHTTPSTATUS:%{http_code}", "-X", "POST"])
                .arg(&url)
                .arg("-H")
                .arg("Content-Type: application/json")
                .arg("-H")
                .arg(format!("api-key: {}", self.api_key))
                .arg("-d")
                .arg(format!("@{}", body_file.path().display()))
                .stdout(Stdio::piped())
                .stderr(Stdio::piped())
                .output()
                .map_err(BenchError::Io)?;
            drop(body_file);

            let raw = String::from_utf8_lossy(&output.stdout).into_owned();
            let (body_part, status_code): (&str, u16) = match raw.rsplit_once("HTTPSTATUS:") {
                Some((b, s)) => (b, s.trim().parse().unwrap_or(0)),
                None => (raw.as_str(), 0),
            };

            let transient = !output.status.success()
                || status_code == 429
                || (500..=599).contains(&status_code)
                || status_code == 0;

            if transient {
                if attempt >= MAX_ATTEMPTS {
                    eprintln!(
                        "azure editor: giving up after {attempt} attempts (last HTTP {status_code}); treating as no-edit"
                    );
                    return Ok(String::new());
                }
                // 0.5s, 1s, 2s, 4s exponential backoff.
                let backoff = Duration::from_millis(500u64 * 2u64.pow(attempt - 1));
                std::thread::sleep(backoff);
                continue;
            }

            // A real, non-retryable HTTP status (2xx, or a 4xx like 400/content
            // filter).  Parse the body; any non-JSON / API-error / missing-content
            // case degrades to an empty edit (unsolved task), never fatal.
            let json: serde_json::Value = match serde_json::from_str(body_part.trim()) {
                Ok(v) => v,
                Err(_) => {
                    eprintln!("azure editor: unparseable body (HTTP {status_code}); no-edit");
                    return Ok(String::new());
                }
            };
            if let Some(err_obj) = json.get("error") {
                eprintln!("azure editor: API error (HTTP {status_code}): {err_obj}; no-edit");
                return Ok(String::new());
            }
            // A null/absent content (e.g. finish_reason content_filter) is a
            // no-edit, not an error.
            let content = json["choices"][0]["message"]["content"]
                .as_str()
                .unwrap_or("");
            return Ok(content.to_owned());
        }
    }

    /// Returns `"azure:<deployment>"`, e.g. `"azure:gpt-4o"`.
    fn id(&self) -> String {
        format!("azure:{}", self.deployment)
    }
}

// ---------------------------------------------------------------------------
// SrBlock
// ---------------------------------------------------------------------------

/// A single SEARCH/REPLACE block parsed from model output.
///
/// When applying, the SEARCH text is located in the target file as an exact
/// substring and the first occurrence is replaced with the REPLACE text.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SrBlock {
    /// Path to the target file, relative to the repository root.
    pub path: String,
    /// Text to locate in the file.  Must match the file content exactly
    /// (whitespace-sensitive); the first occurrence is replaced.
    pub search: String,
    /// Replacement text that substitutes the first occurrence of
    /// [`SrBlock::search`].
    pub replace: String,
}

// ---------------------------------------------------------------------------
// parse_search_replace
// ---------------------------------------------------------------------------

/// Extract every well-formed SEARCH/REPLACE block from `s`.
///
/// The expected block format is:
///
/// ```text
/// <path/to/file.rs>
/// <<<<<<< SEARCH
/// <exact existing lines>
/// =======
/// <replacement lines>
/// >>>>>>> REPLACE
/// ```
///
/// The parser is tolerant of surrounding prose and markdown code fences.
/// Only lines that are structurally part of a block are consumed; prose
/// between blocks is silently ignored.  Malformed or incomplete blocks
/// (missing path, separator, or terminator) are skipped without error.
pub fn parse_search_replace(s: &str) -> Vec<SrBlock> {
    let mut blocks = Vec::new();
    let lines: Vec<&str> = s.lines().collect();
    let n = lines.len();
    let mut i = 0;
    // `last_block_end` is the index one-past the end of the previous block.
    // The backward path-scan is bounded to `last_block_end..i` so it cannot
    // reach into a prior block's content and mistake it for a file path.
    let mut last_block_end: usize = 0;

    while i < n {
        if lines[i].trim() == "<<<<<<< SEARCH" {
            // Scan backward (from i-1 to last_block_end) for the path line.
            // Skip blank lines and markdown fence lines (``` …).
            let mut path = String::new();
            for j in (last_block_end..i).rev() {
                let t = lines[j].trim();
                if t.is_empty() || t.starts_with("```") {
                    continue;
                }
                // Strip surrounding backticks (`src/lib.rs`) AND angle brackets
                // (<src/lib.rs>) — models often echo the prompt's `<path>`
                // placeholder literally, which must not leak into the file path.
                path = t
                    .trim_matches(|c: char| matches!(c, '`' | '<' | '>'))
                    .trim()
                    .to_owned();
                break;
            }

            if path.is_empty() {
                i += 1;
                continue;
            }

            // Collect search text: lines from (i+1) up to the `=======` separator.
            // Trim the separator line: gpt-4o often appends Markdown hard-break
            // trailing whitespace (`=======  `), which must still be recognized
            // (matching the trimmed `<<<<<<< SEARCH` / `>>>>>>> REPLACE` checks).
            let search_start = i + 1;
            let sep_idx = match (search_start..n).find(|&k| lines[k].trim() == "=======") {
                Some(k) => k,
                None => {
                    i += 1;
                    continue;
                }
            };

            // Collect replace text: lines from (sep+1) up to `>>>>>>> REPLACE`.
            let replace_start = sep_idx + 1;
            let end_idx = match (replace_start..n)
                .find(|&k| lines[k].trim().starts_with(">>>>>>> REPLACE"))
            {
                Some(k) => k,
                None => {
                    i += 1;
                    continue;
                }
            };

            // Strip trailing whitespace from each content line. gpt-4o emits
            // Markdown hard-break trailing double-spaces on every line; if left in
            // the SEARCH text, the exact substring match against rustfmt-clean
            // (trailing-whitespace-free) source fails and the edit is lost. Leading
            // whitespace (indentation) is preserved — only the trailing run is cut.
            let search = lines[search_start..sep_idx]
                .iter()
                .map(|l| l.trim_end())
                .collect::<Vec<_>>()
                .join("\n");
            let replace = lines[replace_start..end_idx]
                .iter()
                .map(|l| l.trim_end())
                .collect::<Vec<_>>()
                .join("\n");

            blocks.push(SrBlock {
                path,
                search,
                replace,
            });

            last_block_end = end_idx + 1;
            i = last_block_end;
        } else {
            i += 1;
        }
    }

    blocks
}

// ---------------------------------------------------------------------------
// Local RAII worktree guard
// ---------------------------------------------------------------------------

/// RAII guard that removes a git worktree on drop.
struct WorktreeGuard<'a> {
    repo: &'a Path,
    worktree_path: std::path::PathBuf,
}

impl<'a> WorktreeGuard<'a> {
    fn new(repo: &'a Path, worktree_path: std::path::PathBuf) -> Self {
        Self {
            repo,
            worktree_path,
        }
    }
}

impl Drop for WorktreeGuard<'_> {
    fn drop(&mut self) {
        // Best-effort: ignore errors in cleanup.
        let _ = Command::new("git")
            .arg("-C")
            .arg(self.repo)
            .args(["worktree", "remove", "--force"])
            .arg(&self.worktree_path)
            .output();
        let _ = std::fs::remove_dir_all(&self.worktree_path);
    }
}

// ---------------------------------------------------------------------------
// apply_search_replace_and_test
// ---------------------------------------------------------------------------

/// Apply SEARCH/REPLACE blocks to a sandboxed git worktree and run `cargo test`.
///
/// # Sandbox guarantee
///
/// The source `repo` is never modified.  All changes live in a temporary git
/// worktree that is removed (via RAII) before this function returns, even on
/// error.
///
/// # Algorithm
///
/// 1. Return `applied:false` immediately for an empty `sr` slice.
/// 2. Create a detached worktree at `parent_sha`.
/// 3. For each [`SrBlock`] in `sr`:
///    - Read the file at `block.path` inside the worktree.
///    - If the file does not exist or `block.search` is not a substring:
///      return `EditOutcome { applied: false, .. }`.
///    - Replace the first occurrence of `block.search` with `block.replace`
///      and write the file back.
/// 4. If all blocks applied: spawn `cargo test` and poll with `timeout`.
///    Kill the child if the timeout elapses.
///
/// This function deliberately avoids `git apply`; it performs a direct
/// substring replacement so fabricated line numbers or minor whitespace
/// differences in the model output do not cause silent apply failures.
///
/// # Errors
///
/// Returns [`BenchError`] for git or I/O failures in the setup phase.
/// Test-runner failures are captured in [`EditOutcome`], not propagated.
pub fn apply_search_replace_and_test(
    repo: &Path,
    parent_sha: &str,
    sr: &[SrBlock],
    test_signal: &TestSignal,
    timeout: Duration,
) -> Result<EditOutcome, BenchError> {
    // Fast path: no blocks → nothing to apply.
    if sr.is_empty() {
        return Ok(EditOutcome {
            applied: false,
            passed: false,
            timed_out: false,
            ..Default::default()
        });
    }

    // Acquire a unique worktree path via TempDir then drop the dir so that
    // `git worktree add` can create it at that path.
    let wt_tmp = tempfile::TempDir::new().map_err(BenchError::Io)?;
    let wt_path = wt_tmp.path().to_path_buf();
    drop(wt_tmp);

    let add_out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["worktree", "add", "--detach"])
        .arg(&wt_path)
        .arg(parent_sha)
        .output()
        .map_err(BenchError::Io)?;

    if !add_out.status.success() {
        let stderr = String::from_utf8_lossy(&add_out.stderr);
        return Err(BenchError::Git(format!("worktree add failed: {stderr}")));
    }

    // RAII guard removes the worktree even on early return.
    let _guard = WorktreeGuard::new(repo, wt_path.clone());

    // Apply each SR block via exact substring replacement.
    for block in sr {
        let file_path = wt_path.join(&block.path);
        let content = match std::fs::read_to_string(&file_path) {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                // File named in the block does not exist → not applied.
                return Ok(EditOutcome {
                    applied: false,
                    passed: false,
                    timed_out: false,
                    ..Default::default()
                });
            }
            Err(e) => return Err(BenchError::Io(e)),
        };

        if !content.contains(block.search.as_str()) {
            return Ok(EditOutcome {
                applied: false,
                passed: false,
                timed_out: false,
                ..Default::default()
            });
        }

        let new_content = content.replacen(block.search.as_str(), block.replace.as_str(), 1);
        std::fs::write(&file_path, new_content).map_err(BenchError::Io)?;
    }

    // Run the test oracle with a poll-and-kill timeout loop (mirrors apply_and_test).
    // `--lib --tests` skips doctests (docs examples ≠ the fix's pass/fail signal;
    // see apply_and_test for the rationale).
    let _ = test_signal;
    let mut cmd = Command::new("cargo");
    cmd.arg("test")
        .args(["--lib", "--tests"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .current_dir(&wt_path);

    let mut child = cmd.spawn().map_err(BenchError::Io)?;

    let start = Instant::now();
    let passed;
    let timed_out;
    loop {
        match child.try_wait().map_err(BenchError::Io)? {
            Some(status) => {
                passed = status.success();
                timed_out = false;
                break;
            }
            None => {
                if start.elapsed() >= timeout {
                    let _ = child.kill();
                    let _ = child.wait(); // reap to avoid zombie
                    passed = false;
                    timed_out = true;
                    break;
                }
                std::thread::sleep(Duration::from_millis(10));
            }
        }
    }

    Ok(EditOutcome {
        applied: true,
        passed,
        timed_out,
        turns_used: 1,
        edited_files: sr.iter().map(|b| b.path.clone()).collect(),
        ..Default::default()
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as Cmd;

    // -----------------------------------------------------------------------
    // parse_search_replace — unit tests (no network, no cargo)
    // -----------------------------------------------------------------------

    /// A realistic gpt-4o-style response: prose preamble, a markdown fence,
    /// and the SR block inside it.
    const REALISTIC_RESPONSE: &str = "
I'll fix the `answer` function to return 42.

```rust
src/lib.rs
<<<<<<< SEARCH
pub fn answer() -> u32 { 0 }
=======
pub fn answer() -> u32 { 42 }
>>>>>>> REPLACE
```
";

    #[test]
    fn parse_extracts_block_from_realistic_response() {
        let blocks = parse_search_replace(REALISTIC_RESPONSE);
        assert_eq!(blocks.len(), 1, "expected 1 block, got {}", blocks.len());
        assert_eq!(blocks[0].path, "src/lib.rs");
        assert_eq!(blocks[0].search, "pub fn answer() -> u32 { 0 }");
        assert_eq!(blocks[0].replace, "pub fn answer() -> u32 { 42 }");
    }

    #[test]
    fn parse_multiple_blocks() {
        let s = "src/a.rs\n<<<<<<< SEARCH\nfn a(){}\n=======\nfn a(){1}\n>>>>>>> REPLACE\nsrc/b.rs\n<<<<<<< SEARCH\nfn b(){}\n=======\nfn b(){2}\n>>>>>>> REPLACE\n";
        let blocks = parse_search_replace(s);
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].path, "src/a.rs");
        assert_eq!(blocks[0].search, "fn a(){}");
        assert_eq!(blocks[0].replace, "fn a(){1}");
        assert_eq!(blocks[1].path, "src/b.rs");
        assert_eq!(blocks[1].search, "fn b(){}");
        assert_eq!(blocks[1].replace, "fn b(){2}");
    }

    #[test]
    fn parse_backtick_wrapped_path() {
        // Model sometimes wraps the path in inline backticks.
        let s = "`src/lib.rs`\n<<<<<<< SEARCH\nold\n=======\nnew\n>>>>>>> REPLACE\n";
        let blocks = parse_search_replace(s);
        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].path, "src/lib.rs");
    }

    #[test]
    fn parse_malformed_returns_empty() {
        let blocks = parse_search_replace("this is not a valid response at all");
        assert!(blocks.is_empty(), "malformed input must yield no blocks");
    }

    #[test]
    fn parse_missing_search_marker_returns_empty() {
        // Has a path and REPLACE terminator but no <<<<<<< SEARCH.
        let blocks = parse_search_replace("src/lib.rs\n=======\nfoo\n>>>>>>> REPLACE");
        assert!(
            blocks.is_empty(),
            "missing SEARCH marker must yield no blocks"
        );
    }

    #[test]
    fn parse_incomplete_block_skipped() {
        // <<<<<<< SEARCH present but no ======= or >>>>>>> REPLACE.
        let s = "src/lib.rs\n<<<<<<< SEARCH\nsome content\n";
        let blocks = parse_search_replace(s);
        assert!(blocks.is_empty(), "incomplete block must be skipped");
    }

    #[test]
    fn parse_no_path_before_search_skipped() {
        // <<<<<<< SEARCH with no preceding path line.
        let s = "<<<<<<< SEARCH\nold\n=======\nnew\n>>>>>>> REPLACE\n";
        let blocks = parse_search_replace(s);
        assert!(blocks.is_empty(), "block without path must be skipped");
    }

    #[test]
    fn parse_block_with_trailing_whitespace_on_every_line() {
        // gpt-4o frequently emits Markdown "hard break" trailing DOUBLE-SPACES on
        // every line — including the `=======` separator and the SEARCH/REPLACE
        // content. The parser must tolerate this: (a) trim the separator line, and
        // (b) strip trailing whitespace from content lines so the SEARCH still
        // matches rustfmt-clean (trailing-whitespace-free) source.
        //
        // Regression: the un-trimmed `lines[k] == "======="` check failed to find
        // the separator, so the WHOLE block was silently dropped (`[action] NONE`)
        // — this is exactly what sank tasks 5bdb0e24 and 6e8c0006 in the agentic
        // benchmark, where the model had produced the correct edit.
        let s = "Cargo.toml  \n<<<<<<< SEARCH  \nversion = \"1.0.102\"  \n=======  \nversion = \"1.0.103\"  \n>>>>>>> REPLACE  \n";
        let blocks = parse_search_replace(s);
        assert_eq!(
            blocks.len(),
            1,
            "trailing-whitespace block must still parse"
        );
        assert_eq!(blocks[0].path, "Cargo.toml");
        assert_eq!(blocks[0].search, "version = \"1.0.102\"");
        assert_eq!(blocks[0].replace, "version = \"1.0.103\"");
    }

    // -----------------------------------------------------------------------
    // apply_search_replace_and_test helpers
    // -----------------------------------------------------------------------

    fn init_git_repo(path: &std::path::Path) {
        let run = |args: &[&str]| {
            assert!(
                Cmd::new("git")
                    .arg("-C")
                    .arg(path)
                    .args(args)
                    .status()
                    .expect("git")
                    .success(),
                "git {args:?} failed"
            );
        };
        run(&["init", "-b", "main"]);
        run(&["config", "user.email", "test@example.com"]);
        run(&["config", "user.name", "Test"]);
    }

    fn git_commit_all(path: &std::path::Path, message: &str) -> String {
        let out = |args: &[&str]| {
            Cmd::new("git")
                .arg("-C")
                .arg(path)
                .args(args)
                .output()
                .expect("git")
        };
        assert!(out(&["add", "."]).status.success());
        let commit = out(&["commit", "-m", message]);
        assert!(
            commit.status.success(),
            "commit failed: {}",
            String::from_utf8_lossy(&commit.stderr)
        );
        let sha = out(&["rev-parse", "HEAD"]);
        String::from_utf8(sha.stdout)
            .expect("utf8")
            .trim()
            .to_owned()
    }

    /// Build a minimal Cargo crate with a failing test and return its commit SHA.
    ///
    /// The crate has `pub fn answer() -> u32 { 0 }` and a test that asserts
    /// `answer() == 42`, so the test suite fails out of the box and can be
    /// fixed by an SR block that changes the return value.
    fn build_failing_crate(dir: &std::path::Path) -> String {
        init_git_repo(dir);
        std::fs::write(
            dir.join("Cargo.toml"),
            "[package]\nname = \"sr-test-crate\"\nversion = \"0.1.0\"\nedition = \"2021\"\n",
        )
        .expect("write Cargo.toml");
        std::fs::create_dir_all(dir.join("src")).expect("mkdir src");
        std::fs::write(
            dir.join("src/lib.rs"),
            "pub fn answer() -> u32 { 0 }\n\n\
             #[cfg(test)]\nmod tests {\n    use super::*;\n    #[test]\n    \
             fn check_answer() {\n        assert_eq!(answer(), 42);\n    }\n}\n",
        )
        .expect("write src/lib.rs");
        git_commit_all(dir, "initial failing test")
    }

    // -----------------------------------------------------------------------
    // apply_search_replace_and_test tests
    // -----------------------------------------------------------------------

    #[test]
    fn sr_apply_empty_slice_returns_not_applied() {
        // Empty slice must short-circuit before touching any repo.
        let outcome = apply_search_replace_and_test(
            std::path::Path::new("/nonexistent"),
            "deadbeef",
            &[],
            &TestSignal::RepoDefault,
            Duration::from_secs(1),
        )
        .expect("empty slice must return Ok without touching repo");
        assert!(!outcome.applied, "empty SR slice must yield applied:false");
        assert!(!outcome.passed);
        assert!(!outcome.timed_out);
    }

    #[test]
    fn sr_apply_fixing_block_applied_and_passes() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let repo = dir.path();
        let sha = build_failing_crate(repo);

        let sr = vec![SrBlock {
            path: "src/lib.rs".to_owned(),
            search: "pub fn answer() -> u32 { 0 }".to_owned(),
            replace: "pub fn answer() -> u32 { 42 }".to_owned(),
        }];

        let outcome = apply_search_replace_and_test(
            repo,
            &sha,
            &sr,
            &TestSignal::RepoDefault,
            Duration::from_secs(120),
        )
        .expect("apply_search_replace_and_test");

        assert!(outcome.applied, "SR block should apply");
        assert!(outcome.passed, "fixed test should pass");
        assert!(!outcome.timed_out);
    }

    #[test]
    fn sr_apply_search_not_found_returns_not_applied() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let repo = dir.path();
        let sha = build_failing_crate(repo);

        let sr = vec![SrBlock {
            path: "src/lib.rs".to_owned(),
            // This text does NOT exist in the initial file.
            search: "pub fn answer() -> u32 { 999 }".to_owned(),
            replace: "pub fn answer() -> u32 { 42 }".to_owned(),
        }];

        let outcome = apply_search_replace_and_test(
            repo,
            &sha,
            &sr,
            &TestSignal::RepoDefault,
            Duration::from_secs(120),
        )
        .expect("apply_search_replace_and_test");

        assert!(
            !outcome.applied,
            "search not found must yield applied:false"
        );
        assert!(!outcome.passed);
        assert!(!outcome.timed_out);
    }

    #[test]
    fn sr_apply_wrong_fix_applied_but_test_fails() {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let repo = dir.path();
        let sha = build_failing_crate(repo);

        let sr = vec![SrBlock {
            path: "src/lib.rs".to_owned(),
            search: "pub fn answer() -> u32 { 0 }".to_owned(),
            // Returns 1 — still fails (test expects 42).
            replace: "pub fn answer() -> u32 { 1 }".to_owned(),
        }];

        let outcome = apply_search_replace_and_test(
            repo,
            &sha,
            &sr,
            &TestSignal::RepoDefault,
            Duration::from_secs(120),
        )
        .expect("apply_search_replace_and_test");

        assert!(outcome.applied, "SR block should apply");
        assert!(!outcome.passed, "wrong answer should still fail tests");
        assert!(!outcome.timed_out);
    }

    // -----------------------------------------------------------------------
    // Live network test — skipped in normal CI
    // -----------------------------------------------------------------------

    /// Live pong: send a trivial prompt to the configured Azure OpenAI
    /// deployment and assert that the response contains at least one parseable
    /// SEARCH/REPLACE block.
    ///
    /// Requires the following environment variables to be set:
    /// - `AZURE_OPENAI_ENDPOINT`
    /// - `AZURE_OPENAI_API_KEY`
    /// - `AZURE_OPENAI_DEPLOYMENT`
    ///
    /// Invoke with:
    /// ```sh
    /// cargo test -p codedb-bench azure_editor_live_pong -- --ignored
    /// ```
    #[test]
    #[ignore]
    fn azure_editor_live_pong() {
        let editor = match AzureOpenAiEditor::from_env() {
            Ok(e) => e,
            Err(_) => {
                // Env vars not configured — skip gracefully rather than panic.
                return;
            }
        };
        let result = editor
            .edit(
                "Output a single SEARCH/REPLACE block that changes \
                 `fn a()->u32{0}` in src/lib.rs to return 1.",
            )
            .expect("edit should succeed when env vars are valid");
        let blocks = parse_search_replace(&result);
        assert!(
            !blocks.is_empty(),
            "expected at least one SR block in the response, got:\n{result}"
        );
    }
}
