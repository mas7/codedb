//! CodeDB context arm for the git-replay benchmark.

use std::collections::BTreeSet;
use std::path::Path;
use std::process::Command;

use codedb_context::context::context_for_task;
use codedb_context::frontier::FrontierDirection;
use codedb_context::packet::{ContextPacket, SliceMode, TaskRequest};
use codedb_query::index::Indexes;
use codedb_resolve::Confidence;
use codedb_store::StoreError;

use crate::replay::BenchError;
use crate::snapshot::build_parent_snapshot;
use crate::tokens::count_tokens;
use crate::types::{ContextResult, ReplayTask, SurfacedItem};

/// Maximum number of content-grep-derived seed symbols fed to the CodeDB arm.
///
/// Matches the context seeder's own `MAX_SEEDS` cap so the seeder never has to
/// truncate; grep hits arrive in rank order (match-count desc), so the most
/// relevant symbols seed first.
pub(crate) const GREP_SEED_MAX: usize = 24;

// ---------------------------------------------------------------------------
// Public types
// ---------------------------------------------------------------------------

/// Output from the CodeDB context arm.
pub struct CodedbArm {
    /// Benchmark-comparable result (token accounting, surfaced files/symbols).
    pub result: ContextResult,
    /// The raw packet (Task 5 needs `why` for connection-surfacing metrics).
    pub packet: ContextPacket,
}

// ---------------------------------------------------------------------------
// Public entry point
// ---------------------------------------------------------------------------

/// Run the CodeDB context arm for `task` against `parent_sha` in `repo`.
///
/// Builds the parent snapshot, calls `context_for_task`, and maps each
/// `PackedItem` into a `SurfacedItem` with exact content.
///
/// # Content materialization
///
/// - `SliceMode::Signature` items: use `item.text` (the stored signature string).
/// - `SliceMode::FullBody` / `SliceMode::Slice` items: read the file bytes at
///   `parent_sha` via `git show <parent>:<file>`, then slice `byte_range`.
///
/// In both cases `est_tokens == count_tokens(content.len() as u32)` is maintained
/// because the packer set `est_tokens = est_tokens(text.len())` for Signature and
/// `est_tokens = est_tokens(byte_range.1 - byte_range.0)` for FullBody — and
/// `content.len()` equals `text.len()` / `(end-start)` respectively (UTF-8 slice
/// of raw git bytes).
///
/// # Errors
///
/// Returns [`BenchError`] for git subprocess, UTF-8, or store failures.
pub fn codedb_arm(
    repo: &Path,
    parent_sha: &str,
    task: &ReplayTask,
    budget: u32,
) -> Result<CodedbArm, BenchError> {
    // Build the parent snapshot (extract + resolve + index).
    let snap = build_parent_snapshot(repo, parent_sha)?;

    // Seed the CodeDB arm from the SAME content-grep the baselines use, mapped to
    // enclosing symbols. Without this, CodeDB's lexical seeder only matches task
    // terms against symbol NAMES, so a task whose text names a concept (not a
    // symbol) seeds nothing and surfaces nothing — while the baselines' content
    // grep always finds a hit. Feeding these through `explicit_symbols` levels the
    // doorway; CodeDB's structural expansion then runs from the same start.
    //
    // This is a HARNESS crutch, not a library capability. Set `CODEDB_NO_GREP_SEED`
    // to disable it and measure the library's *native* seeding (explicit + cursor
    // + lexical whole-name + Content name-sub-word) standing on its own — the
    // honest test of whether the shipped `codedb context` seed door is enough.
    let explicit_symbols = if std::env::var_os("CODEDB_NO_GREP_SEED").is_some() {
        Vec::new()
    } else {
        crate::baseline::grep_seed_symbols(repo, parent_sha, &task.task_text, &snap, GREP_SEED_MAX)?
    };

    // Run context_for_task via the shared request builder + packet mapper.
    let req = build_request(task, budget, explicit_symbols, vec![], vec![], None);
    let packet = context_for_task(&snap.os, snap.root, &req)
        .map_err(|e: StoreError| BenchError::Io(std::io::Error::other(e.to_string())))?;
    let mut result = result_from_packet(repo, parent_sha, &packet)?;
    // Surface the module dependencies the surfaced code actually uses (imported
    // symbols referenced in the code) — language-agnostic, from codedb's import
    // facts. This points the model at the definitions it may need (e.g. the
    // `Ref`/`Own` types in another file) instead of leaving it to guess.
    if let Some(dep) = referenced_imports_item(&result.items, &snap.ix) {
        result.total_tokens += dep.est_tokens;
        result.items.push(dep);
    }
    Ok(CodedbArm { result, packet })
}

/// True if `name` occurs in `text` as a standalone identifier (not as a substring
/// of a larger word). Language-agnostic — identifiers are alphanumeric + `_` in
/// every language codedb parses.
fn contains_identifier(text: &str, name: &str) -> bool {
    let bytes = text.as_bytes();
    let is_ident = |c: u8| c.is_ascii_alphanumeric() || c == b'_';
    let mut from = 0;
    while let Some(pos) = text[from..].find(name) {
        let start = from + pos;
        let end = start + name.len();
        let before_ok = start == 0 || !is_ident(bytes[start - 1]);
        let after_ok = end >= bytes.len() || !is_ident(bytes[end]);
        if before_ok && after_ok {
            return true;
        }
        from = start + 1;
    }
    false
}

/// Build a context block naming the imported symbols the surfaced code references
/// (the import's local name appears as an identifier in a surfaced item), with
/// where each is imported from. Returns `None` if nothing is referenced.
///
/// Language-agnostic: uses codedb's import facts + identifier presence, no
/// per-language rules. Capped to bound noise.
fn referenced_imports_item(items: &[SurfacedItem], ix: &Indexes) -> Option<SurfacedItem> {
    use std::collections::BTreeMap;
    const MAX_DEPS: usize = 15;
    let mut deps: BTreeMap<String, String> = BTreeMap::new();
    for item in items {
        let Some(file_id) = ix.path_to_file.get(&item.file) else {
            continue;
        };
        for imp in ix.imports.iter().filter(|i| i.file == *file_id) {
            let name = imp.local_name.clone().unwrap_or_else(|| {
                imp.imported_path
                    .rsplit("::")
                    .next()
                    .unwrap_or(&imp.imported_path)
                    .to_owned()
            });
            if name.len() >= 2 && contains_identifier(&item.content, &name) {
                deps.insert(name, imp.imported_path.clone());
            }
        }
    }
    if deps.is_empty() {
        return None;
    }
    let mut txt = String::from(
        "codedb module dependencies — imported symbols the surfaced code uses; their \
         definitions live elsewhere and may matter for your edit (READ them if needed):\n",
    );
    for (name, path) in deps.iter().take(MAX_DEPS) {
        txt.push_str(&format!("  {name} — from {path}\n"));
    }
    let est_tokens = count_tokens(txt.len() as u32);
    Some(SurfacedItem {
        file: "codedb: module dependencies".to_owned(),
        byte_range: (0, 0),
        est_tokens,
        content: txt,
    })
}

/// Build the `TaskRequest` shared by the cold and served arms.
///
/// Cold arm: `advisory_candidates`/`memory_fragments` empty, `memory_budget`
/// `None` (⇒ `reclaim_mem = false`, byte-identical to the v1 request). The
/// `want_frontier: true`, `beliefs: []`, `proposed_change: None` fields reproduce
/// the exact values the inlined `codedb_arm` body set, preserving its behavior.
pub(crate) fn build_request(
    task: &ReplayTask,
    budget: u32,
    explicit_symbols: Vec<String>,
    advisory_candidates: Vec<codedb_context::advisory::AdvisoryCandidate>,
    memory_fragments: Vec<codedb_context::advisory::MemoryFragment>,
    memory_budget: Option<u32>,
) -> TaskRequest {
    TaskRequest {
        text: task.task_text.clone(),
        cursor: None,
        explicit_symbols,
        token_budget: budget,
        confidence_floor: Confidence::Probable,
        memory_budget,
        advisory_candidates,
        memory_fragments,
        reclaim_mem: memory_budget.is_some(),
        want_frontier: true,
        beliefs: vec![],
        proposed_change: None,
    }
}

/// Map a served `ContextPacket` into the benchmark-comparable `ContextResult`.
///
/// Signature items use `pi.text`; FullBody/Slice read `git show <parent>:<file>`
/// bytes sliced by `byte_range` (identical to the original `codedb_arm` body).
///
/// # Errors
/// Returns [`BenchError`] on git subprocess or store failure.
pub(crate) fn result_from_packet(
    repo: &Path,
    parent_sha: &str,
    packet: &ContextPacket,
) -> Result<ContextResult, BenchError> {
    let mut items: Vec<SurfacedItem> = Vec::with_capacity(packet.items.len());
    let mut surfaced_files: BTreeSet<String> = BTreeSet::new();
    let mut surfaced_symbols: BTreeSet<String> = BTreeSet::new();
    for pi in &packet.items {
        let content = match pi.mode {
            SliceMode::Signature => pi.text.clone().unwrap_or_default(),
            SliceMode::FullBody | SliceMode::Slice => {
                let bytes = git_show_bytes(repo, parent_sha, &pi.file)?;
                let start = pi.byte_range.0 as usize;
                let end = (pi.byte_range.1 as usize).min(bytes.len());
                let slice = bytes.get(start..end).unwrap_or(&[]);
                String::from_utf8_lossy(slice).into_owned()
            }
        };
        let est_tokens = count_tokens(content.len() as u32);
        items.push(SurfacedItem {
            file: pi.file.clone(),
            byte_range: pi.byte_range,
            est_tokens,
            content,
        });
        surfaced_files.insert(pi.file.clone());
        surfaced_symbols.insert(pi.name_path.clone());
    }

    // Serve codedb's computed blast radius (who-calls / depends-on) as an explicit
    // context block. Without this the frontier is computed + measured but never
    // shown to the model — the point of P1 is lost at the prompt boundary.
    let mut extra_tokens = 0u32;
    if !packet.frontier.is_empty() {
        let mut txt = String::from(
            "codedb blast radius for the seeded code — structural connections. \
             Changing a symbol may require changing what connects to it:\n",
        );
        for fi in &packet.frontier {
            let rel = match fi.direction {
                FrontierDirection::Upstream => "USED BY (caller — a change here may break it)",
                FrontierDirection::Downstream => "DEPENDS ON",
            };
            txt.push_str(&format!("  {} — {} [{}]\n", fi.name_path, rel, fi.file));
        }
        let est_tokens = count_tokens(txt.len() as u32);
        extra_tokens += est_tokens;
        items.push(SurfacedItem {
            file: "codedb: blast radius".to_owned(),
            byte_range: (0, 0),
            est_tokens,
            content: txt,
        });
    }

    Ok(ContextResult {
        arm: "codedb".to_owned(),
        items,
        total_tokens: packet.used_tokens + extra_tokens,
        surfaced_files,
        surfaced_symbols,
    })
}

// ---------------------------------------------------------------------------
// Internal git helper
// ---------------------------------------------------------------------------

/// Fetch the raw bytes of `<parent>:<file>` from the git object database.
fn git_show_bytes(repo: &Path, parent: &str, file: &str) -> Result<Vec<u8>, BenchError> {
    let output = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(["show", &format!("{parent}:{file}")])
        .output()
        .map_err(BenchError::Io)?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
        return Err(BenchError::Git(stderr.trim().to_owned()));
    }

    Ok(output.stdout)
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{TaskClass, TestSignal};
    use std::process::Command as Cmd;

    fn make_repo() -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::TempDir::new().expect("tempdir");
        let path = dir.path().to_path_buf();
        let run = |args: &[&str]| {
            assert!(
                Cmd::new("git")
                    .arg("-C")
                    .arg(&path)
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
        (dir, path)
    }

    fn write_commit(repo: &std::path::Path, files: &[(&str, &str)], message: &str) -> String {
        for (name, content) in files {
            if let Some(parent) = std::path::Path::new(name).parent() {
                std::fs::create_dir_all(repo.join(parent)).expect("mkdir");
            }
            std::fs::write(repo.join(name), content).expect("write");
        }
        let out = |args: &[&str]| {
            Cmd::new("git")
                .arg("-C")
                .arg(repo)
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

    /// `codedb_arm` items satisfy `est_tokens == count_tokens(content.len())`.
    #[test]
    fn codedb_arm_est_tokens_matches_content_len() {
        let (dir, repo) = make_repo();

        let parent_sha = write_commit(
            &repo,
            &[
                ("src/lib.rs", "pub mod auth;\n"),
                (
                    "src/auth.rs",
                    "/// Authenticate.\npub fn authenticate_user() -> bool { true }\n",
                ),
            ],
            "initial implementation",
        );

        // Child commit (so parent_sha is a valid parent, not HEAD).
        write_commit(
            &repo,
            &[(
                "src/auth.rs",
                "/// Authenticate.\npub fn authenticate_user() -> bool { false }\n",
            )],
            "flip default",
        );

        let task = ReplayTask {
            id: "t1".to_owned(),
            parent: parent_sha.clone(),
            task_text: "authenticate user".to_owned(),
            gt_files: BTreeSet::from(["src/auth.rs".to_owned()]),
            gt_symbols: BTreeSet::new(),
            test_signal: TestSignal::RepoDefault,
            class: TaskClass::Clear,
            leakage_flag: false,
        };

        let arm = codedb_arm(&repo, &parent_sha, &task, 8192).expect("codedb_arm");

        for item in &arm.result.items {
            let expected = count_tokens(item.content.len() as u32);
            assert_eq!(
                item.est_tokens, expected,
                "est_tokens mismatch for {}: est={} expected={}",
                item.file, item.est_tokens, expected
            );
        }

        drop(dir);
    }
}
