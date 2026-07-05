//! Longitudinal served-vs-cold driver + report (P6).

use std::collections::BTreeMap;
use std::path::Path;

use codedb_store::Hash;

use crate::replay::{build_task, is_in_scope, selected_commits, BenchError};

/// A touched-area window: the oldest-first sequence of in-scope commits whose
/// diff touched a single `.rs` file.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct TouchedWindow {
    /// Stable 64-hex id: `blake3(scope | first_commit | last_commit)`.
    pub window_id: String,
    /// The touched-area key: a repo-relative `.rs` file path.
    pub scope: String,
    /// In-scope commit SHAs touching `scope`, oldest-first.
    pub commits: Vec<String>,
}

/// Enumerate touched-area windows from git history.
///
/// For every in-scope commit (see [`is_in_scope`]), each changed `.rs` file is
/// credited; the per-file commit lists are then reversed to oldest-first,
/// filtered to `len >= min_len`, sorted by scope, and capped at `max_windows`.
/// Deterministic: `selected_commits` is newest-first and `BTreeMap` keeps scope
/// order stable.
///
/// # Errors
/// Returns [`BenchError`] on git failure.
pub fn touched_windows(
    repo: &Path,
    max_windows: usize,
    min_len: usize,
) -> Result<Vec<TouchedWindow>, BenchError> {
    let shas = selected_commits(repo, 100_000)?;
    let mut by_scope: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for sha in &shas {
        let task = match build_task(repo, sha)? {
            Some(t) => t,
            None => continue,
        };
        // build_task already enforces scope; this re-check keeps the touched set
        // to substantive .rs changes and documents the invariant.
        if !is_in_scope(repo, &task.parent, sha)? {
            continue;
        }
        for file in task.gt_files.iter().filter(|f| f.ends_with(".rs")) {
            by_scope.entry(file.clone()).or_default().push(sha.clone());
        }
    }

    let mut windows = Vec::new();
    for (scope, mut commits_newest_first) in by_scope {
        if commits_newest_first.len() < min_len {
            continue;
        }
        commits_newest_first.reverse(); // now oldest-first
        let commits = commits_newest_first;
        let first = commits.first().cloned().unwrap_or_default();
        let last = commits.last().cloned().unwrap_or_default();
        let key = format!("{scope}|{first}|{last}");
        let window_id = Hash::of(key.as_bytes()).to_string();
        windows.push(TouchedWindow {
            window_id,
            scope,
            commits,
        });
    }
    windows.sort_by(|a, b| a.scope.cmp(&b.scope));
    windows.truncate(max_windows);
    Ok(windows)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command as Cmd;

    fn tiny_repo_touching_one_file(n: usize) -> (tempfile::TempDir, std::path::PathBuf) {
        let dir = tempfile::TempDir::new().unwrap();
        let repo = dir.path().to_path_buf();
        let git = |a: &[&str]| {
            assert!(Cmd::new("git")
                .arg("-C")
                .arg(&repo)
                .args(a)
                .status()
                .unwrap()
                .success())
        };
        git(&["init", "-b", "main"]);
        git(&["config", "user.email", "t@e.com"]);
        git(&["config", "user.name", "T"]);
        std::fs::create_dir_all(repo.join("src")).unwrap();
        for i in 0..n {
            std::fs::write(
                repo.join("src/lib.rs"),
                format!("/// f\npub fn compute() -> u32 {{ {i} }}\n"),
            )
            .unwrap();
            git(&["add", "."]);
            git(&[
                "commit",
                "-m",
                &format!("update compute constant to iteration {i} value"),
            ]);
        }
        (dir, repo)
    }

    #[test]
    fn touched_windows_groups_one_file_oldest_first() {
        let (_d, repo) = tiny_repo_touching_one_file(4);
        // The root commit has no parent (skipped); 3 in-scope child commits touch src/lib.rs.
        let windows = touched_windows(&repo, 8, 2).unwrap();
        let w = windows
            .iter()
            .find(|w| w.scope == "src/lib.rs")
            .expect("window for src/lib.rs");
        assert!(w.commits.len() >= 2, "min_len honored");
        assert_eq!(w.window_id.len(), 64);
        assert_eq!(windows, touched_windows(&repo, 8, 2).unwrap());
    }

    #[test]
    fn touched_windows_drops_windows_below_min_len() {
        let (_d, repo) = tiny_repo_touching_one_file(2); // only 1 in-scope child
        let windows = touched_windows(&repo, 8, 3).unwrap();
        assert!(windows.iter().all(|w| w.commits.len() >= 3));
    }
}
