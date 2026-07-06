//! `locate_core`: the validated LOCATE pipeline — build indexes, seed (incl.
//! content-grep), rank the seeds structurally, pack within the token budget.

use std::collections::{HashMap, HashSet};

use codedb_query::index::Indexes;
use codedb_store::{Hash, ObjectStore, StoreError};

use crate::pack::pack;
use crate::packet::{ContextFlag, FlagKind, LocatePacket, LocateRequest};
use crate::rank::rank;
use crate::seed::seed_with_content;

/// Run the validated LOCATE pipeline over the snapshot at `root`, producing a
/// [`LocatePacket`]. Seed-only: no graph expansion (that is a layer). Prefetches
/// each file's lowercased blob so the content-grep seed pass can match file
/// content, degrading to name-only seeding when a blob is absent.
///
/// # Errors
/// Returns [`StoreError`] if the indexes cannot be built from the store.
pub fn locate_core(
    os: &ObjectStore,
    root: Hash,
    req: &LocateRequest,
) -> Result<LocatePacket, StoreError> {
    let ix = Indexes::build(os, root)?;

    // Prefetch lowercased file blobs for content-grep seeding.
    let blobs: HashMap<Hash, String> = ix
        .files
        .iter()
        .filter_map(|(fid, f)| {
            os.get(f.blob)
                .ok()
                .and_then(|b| String::from_utf8(b).ok())
                .map(|t| (*fid, t.to_lowercase()))
        })
        .collect();

    let seeds = seed_with_content(&ix, req, &blobs);
    let scored = rank(&ix, &seeds, &[], req); // empty candidates: seed-only, no expansion
    let packed = pack(&ix, &scored, &seeds, req);

    // Flags: budget-truncation + ambiguous-resolution (no expansion/frontier here).
    let mut flags: Vec<ContextFlag> = Vec::new();
    if packed.truncated {
        flags.push(ContextFlag {
            kind: FlagKind::BudgetTruncated,
            detail: format!(
                "packed.truncated={} dropped={}",
                packed.truncated, packed.dropped
            ),
            related: None,
        });
    }
    let mut seen_ambiguous: HashSet<String> = HashSet::new();
    for name in &req.explicit_symbols {
        if seen_ambiguous.contains(name) {
            continue;
        }
        let count = ix
            .by_name_path
            .get(name)
            .map(Vec::len)
            .unwrap_or(0)
            .max(ix.by_name.get(name).map(Vec::len).unwrap_or(0));
        if count > 1 {
            seen_ambiguous.insert(name.clone());
            flags.push(ContextFlag {
                kind: FlagKind::AmbiguousResolution,
                detail: format!("symbol name '{name}' resolved to {count} candidates"),
                related: None,
            });
        }
    }

    Ok(LocatePacket {
        task: req.text.clone(),
        snapshot: root.to_string(),
        git_commit: ix.git_commit.clone(),
        budget: req.token_budget,
        used_tokens: packed.used,
        truncated: packed.truncated,
        dropped_count: packed.dropped,
        seeds,
        items: packed.items,
        flags,
    })
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_extract::extract_commit;
    use codedb_resolve::{resolve_snapshot, Confidence, ResolveOpts};
    use codedb_store::{read_current, ObjectStore};
    use std::process::Command;

    use crate::packet::LocateRequest;

    fn git(repo: &std::path::Path, args: &[&str]) {
        assert!(
            Command::new("git")
                .arg("-C")
                .arg(repo)
                .args(args)
                .status()
                .expect("git")
                .success(),
            "git {args:?} failed"
        );
    }

    /// Build a two-file snapshot (`src/lib.rs` declaring `pub mod app;` plus
    /// `src/app.rs` with `app_src`), extract + resolve it, and open the store.
    /// Returns the store and the current snapshot root.
    fn build_snapshot(app_src: &[u8]) -> (tempfile::TempDir, ObjectStore, Hash) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir src");

        std::fs::write(repo.join("src/lib.rs"), b"pub mod app;\n").expect("write lib.rs");
        std::fs::write(repo.join("src/app.rs"), app_src).expect("write app.rs");

        git(&repo, &["init", "-q"]);
        git(&repo, &["config", "user.email", "t@e.com"]);
        git(&repo, &["config", "user.name", "T"]);
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-q", "-m", "init"]);

        extract_commit(&repo, "HEAD", &store).expect("extract");
        resolve_snapshot(
            &store,
            ResolveOpts {
                strict: false,
                test_depth: 2,
            },
        )
        .expect("resolve");

        let root = read_current(&store).expect("read_current");
        let os = ObjectStore::open(&store).expect("open store");
        (tmp, os, root)
    }

    fn req_text(text: &str, budget: u32) -> LocateRequest {
        LocateRequest {
            text: text.to_owned(),
            cursor: None,
            explicit_symbols: vec![],
            token_budget: budget,
            confidence_floor: Confidence::Textual,
        }
    }

    /// End-to-end: a task naming a symbol surfaces that symbol as a packed item,
    /// with non-empty seeds and a budget-respecting token count — exercising the
    /// full seed → rank → pack pipeline through `locate_core`.
    #[test]
    fn locate_core_surfaces_explicit_lexical_match() {
        let (_tmp, os, root) = build_snapshot(b"pub fn parse_config() {}\n");

        let req = req_text("fix parse_config", 4096);
        let packet = locate_core(&os, root, &req).expect("locate_core");

        assert!(
            !packet.seeds.is_empty(),
            "expected non-empty seeds for 'parse_config'; packet: {:?}",
            packet
                .seeds
                .iter()
                .map(|s| &s.name_path)
                .collect::<Vec<_>>()
        );
        assert!(
            packet
                .items
                .iter()
                .any(|i| i.name_path.contains("parse_config")),
            "expected a packed item for parse_config; items: {:?}",
            packet
                .items
                .iter()
                .map(|i| &i.name_path)
                .collect::<Vec<_>>()
        );
        assert!(
            packet.used_tokens <= packet.budget || packet.truncated,
            "used_tokens ({}) must be <= budget ({}) unless truncated ({})",
            packet.used_tokens,
            packet.budget,
            packet.truncated
        );
    }

    /// End-to-end: the content-grep seed pass runs through `locate_core`. The
    /// token `zephyr` appears ONLY in a comment (no symbol is named zephyr), so
    /// name-only seeding cannot reach it; only content-grep over the prefetched
    /// file blob surfaces the enclosing/first symbol `handle_request`.
    #[test]
    fn locate_core_surfaces_content_grep_comment_token() {
        let (_tmp, os, root) =
            build_snapshot(b"// zephyr protocol handler\npub fn handle_request() {}\n");

        let req = req_text("fix the zephyr protocol", 4096);
        let packet = locate_core(&os, root, &req).expect("locate_core");

        assert!(
            packet
                .items
                .iter()
                .any(|i| i.name_path.contains("handle_request")),
            "content-grep must surface handle_request from the comment token 'zephyr'; \
             seeds: {:?}, items: {:?}",
            packet
                .seeds
                .iter()
                .map(|s| (&s.name_path, s.source))
                .collect::<Vec<_>>(),
            packet
                .items
                .iter()
                .map(|i| &i.name_path)
                .collect::<Vec<_>>()
        );
    }
}
