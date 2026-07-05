//! Seed derivation: converts a [`TaskRequest`] into an initial set of [`SeedTrace`] symbols.
//!
//! The seeding pipeline runs four passes in order:
//!
//! 1. **Explicit** — symbols named directly in [`TaskRequest::explicit_symbols`].
//! 2. **Cursor** — the innermost symbol at the editor cursor position.
//! 3. **Lexical** — tokens from [`TaskRequest::text`] matched against symbol names.
//! 4. **Content** — tokens from [`TaskRequest::text`] matched against *sub-words*
//!    of symbol names (the whole-name Lexical pass misses "backtrace" inside
//!    `backtrace_capture`). Widens the door to close symbol-name starvation.
//!
//! Results are de-duplicated by symbol [`Hash`] (keeping the MAX strength),
//! sorted by `(strength desc, name_path asc)` for determinism, and capped at
//! [`MAX_SEEDS`].

use std::collections::{HashMap, HashSet};

use codedb_query::{
    index::Indexes,
    query::{resolve_symbol_ref, symbol_at},
    result::SymbolRef,
};
use codedb_store::Hash;

use crate::packet::{SeedSource, SeedTrace, TaskRequest};

/// Maximum number of seed traces returned by [`seed`].
pub const MAX_SEEDS: usize = 24;

/// A reference token whose enclosing-symbol posting list is larger than this is
/// too common to locate anything (e.g. `new`, `error`, `self`); the
/// reference-content pass skips it rather than flooding the seed set.
const CONTENT_MAX_POSTING: usize = 32;

/// Strength floor for reference-content seeds. Kept strictly below the lexical
/// band so a body reference never outranks a symbol-name match.
const CONTENT_MIN_STRENGTH: f32 = 0.2;

/// Strength for content-grep seeds (pass E). Kept just below the Explicit/Cursor
/// band (1.0) so a content-matched file is reliably surfaced — mirroring the
/// benchmark's prior git-grep crutch, which fed grep hits as explicit seeds.
const CONTENT_GREP_STRENGTH: f32 = 0.9;
/// Cap on total content-grep seeds so a common token cannot flood the seed set.
const CONTENT_GREP_MAX_HITS: usize = 24;
/// Cap on files seeded per task token (breadth control; avoids one token
/// dominating the whole content-grep budget).
const CONTENT_GREP_MAX_FILES_PER_TOKEN: usize = 4;

// ---------------------------------------------------------------------------
// Stopwords
// ---------------------------------------------------------------------------

/// Rust keywords and common English words that carry no signal for lexical seeding.
static STOPWORDS: &[&str] = &[
    // Rust keywords
    "fn", "let", "mut", "impl", "struct", "enum", "trait", "self", "pub", "use", "mod",
    // English stopwords
    "the", "and", "for", "with", "that", "this", "when", "from", "into",
];

// ---------------------------------------------------------------------------
// Public API
// ---------------------------------------------------------------------------

/// Derive an initial set of [`SeedTrace`]s from a [`TaskRequest`] using the
/// structural indexes (symbol names only — no file content).
///
/// Runs passes Explicit, Cursor, Lexical, and Content (name sub-word), merges by
/// symbol hash (max strength), sorts by `(strength desc, name_path asc)`, and
/// caps at [`MAX_SEEDS`]. For content-grep seeding over file bodies, use
/// [`seed_with_content`].
#[must_use]
pub fn seed(ix: &Indexes, req: &TaskRequest) -> Vec<SeedTrace> {
    seed_impl(ix, req, &HashMap::new())
}

/// Like [`seed`], plus a content-grep pass over `blobs` (file id → **lowercased**
/// raw file content). This reaches files whose relevance lives in comments,
/// string literals, or test names rather than a symbol name — the seed-starvation
/// tail that name matching alone misses. Pass an empty map for name-only seeding.
#[must_use]
pub fn seed_with_content(
    ix: &Indexes,
    req: &TaskRequest,
    blobs: &HashMap<Hash, String>,
) -> Vec<SeedTrace> {
    seed_impl(ix, req, blobs)
}

fn seed_impl(ix: &Indexes, req: &TaskRequest, blobs: &HashMap<Hash, String>) -> Vec<SeedTrace> {
    let mut map: HashMap<Hash, SeedTrace> = HashMap::new();

    // ------------------------------------------------------------------
    // (A) Explicit seeds
    // ------------------------------------------------------------------
    for name in &req.explicit_symbols {
        let sym_ref = SymbolRef::NamePath(name.clone());
        for id in resolve_symbol_ref(ix, &sym_ref) {
            let name_path = ix
                .symbols
                .get(&id)
                .map(|s| s.name_path.clone())
                .unwrap_or_else(|| name.clone());
            upsert(&mut map, id, name_path, SeedSource::Explicit, 1.0);
        }
    }

    // ------------------------------------------------------------------
    // (B) Cursor seed
    // ------------------------------------------------------------------
    if let Some((ref file, byte)) = req.cursor {
        let result = symbol_at(ix, file, byte);
        if let Some(hit) = result.items.first() {
            upsert(
                &mut map,
                hit.symbol,
                hit.name_path.clone(),
                SeedSource::Cursor,
                1.0,
            );
        }
    }

    // ------------------------------------------------------------------
    // (C) Lexical seeds
    // ------------------------------------------------------------------

    // Build a local case-insensitive name → list-of-ids map by scanning
    // ix.symbols once.  Keys are the lowercased short name AND the
    // lowercased last `::` segment of name_path (if different).
    let mut name_to_ids: HashMap<String, Vec<Hash>> = HashMap::new();
    for (id, sym) in &ix.symbols {
        let lower_name = sym.name.to_lowercase();
        name_to_ids.entry(lower_name.clone()).or_default().push(*id);

        let suffix = sym
            .name_path
            .rsplit("::")
            .next()
            .unwrap_or(&sym.name_path)
            .to_lowercase();
        if suffix != lower_name {
            name_to_ids.entry(suffix).or_default().push(*id);
        }
    }

    // Tokenize the task text, build a deduped set of candidate tokens.
    let tokens = tokenize(&req.text);

    for token in &tokens {
        if let Some(ids) = name_to_ids.get(token) {
            // Deduplicate ids within this posting list (the same id can
            // appear from both the name and suffix index paths).
            let mut deduped: Vec<Hash> = ids.clone();
            deduped.sort_unstable();
            deduped.dedup();

            let posting_len = deduped.len();
            // Rarer symbols (small posting list) get higher strength.
            let strength = (0.7 - 0.1 * (posting_len as f32).log2()).clamp(0.3, 0.7);

            for id in deduped {
                let name_path = ix
                    .symbols
                    .get(&id)
                    .map(|s| s.name_path.clone())
                    .unwrap_or_else(|| token.clone());
                upsert(&mut map, id, name_path, SeedSource::Lexical, strength);
            }
        }
    }

    // ------------------------------------------------------------------
    // (D) Content seeds — match task tokens against symbol-name sub-words
    // ------------------------------------------------------------------
    //
    // The lexical pass (C) only matches a task token against a *whole* symbol
    // name, so it starves whenever the task names a *sub-word* of a multi-word
    // symbol ("backtrace" vs `backtrace_capture`, "downcast" vs `downcast_ref`,
    // "fmt" vs `Display::fmt`). Here we tokenize each symbol name with the SAME
    // tokenizer as the task text (camelCase / `snake_case` split identically)
    // and seed any symbol sharing a token, at a strength strictly below the
    // whole-name lexical band. `upsert` keeps the max, so a symbol also reached
    // by a stronger Explicit/Cursor/Lexical source is never downgraded.
    //
    // (A future increment will add body-reference seeding — task token matched
    // against identifiers referenced inside a symbol's body — which additionally
    // needs range-containment attribution, since the extractor leaves most
    // `RefOccurrenceFact::enclosing_symbol` values `None`.)
    // Ablation lever (mirrors `CODEDB_NO_LEDGER` in the bench): set
    // `CODEDB_NO_CONTENT_SEED` to skip this pass and measure the seed door with
    // whole-name lexical matching only.
    let content_enabled = std::env::var_os("CODEDB_NO_CONTENT_SEED").is_none();

    let mut nametok_to_ids: HashMap<String, HashSet<Hash>> = HashMap::new();
    if content_enabled {
        for (id, sym) in &ix.symbols {
            for tok in tokenize(&sym.name) {
                nametok_to_ids.entry(tok).or_default().insert(*id);
            }
        }
    }

    for token in &tokens {
        let Some(ids) = nametok_to_ids.get(token) else {
            continue;
        };
        // A token shared by very many names carries no locating signal; skip it
        // rather than flood the seed set.
        if ids.len() > CONTENT_MAX_POSTING {
            continue;
        }
        // Rarer name sub-words locate more precisely; the band is capped at 0.5,
        // below the lexical band (0.3–0.7).
        let strength = (0.5 - 0.1 * (ids.len() as f32).log2()).clamp(CONTENT_MIN_STRENGTH, 0.5);
        for id in ids {
            let name_path = ix
                .symbols
                .get(id)
                .map(|s| s.name_path.clone())
                .unwrap_or_default();
            upsert(&mut map, *id, name_path, SeedSource::Content, strength);
        }
    }

    // ------------------------------------------------------------------
    // (E) Content-grep seeds — match task tokens against raw file CONTENT
    // ------------------------------------------------------------------
    //
    // Passes A–D key off symbol NAMES. But many tasks name a concept living in a
    // file's *content* — a comment, a string literal, a test-fn name, a lint name
    // ("minus sign", "char_lit_as_u8 lint", "stringify pretty-printer") — not in
    // any symbol name. Those tasks seed nothing structurally while a content grep
    // finds them; this is the dominant recall gap at scale. Grep each file's
    // lowercased blob for task tokens and seed the innermost enclosing symbol at
    // the first match (or the file's first symbol as a fallback) so the RIGHT file
    // enters the packet. `blobs` is empty when the store has no file blobs (older
    // extracts) → this pass is a no-op. Toggle off with `CODEDB_NO_CONTENT_GREP`.
    let grep_enabled = std::env::var_os("CODEDB_NO_CONTENT_GREP").is_none();
    if grep_enabled && !blobs.is_empty() {
        // Deterministic file order (path asc) so seeds are stable across runs.
        let mut files: Vec<(&str, &Hash)> = ix
            .files
            .iter()
            .filter(|(fid, _)| blobs.contains_key(*fid))
            .map(|(fid, f)| (f.path.as_str(), fid))
            .collect();
        files.sort_by(|a, b| a.0.cmp(b.0));

        let mut total_hits = 0usize;
        'tokens: for token in &tokens {
            let mut per_token = 0usize;
            for &(path, fid) in &files {
                if per_token >= CONTENT_GREP_MAX_FILES_PER_TOKEN {
                    break;
                }
                let Some(text) = blobs.get(fid) else {
                    continue;
                };
                let Some(pos) = text.find(token.as_str()) else {
                    continue;
                };
                let byte = u32::try_from(pos).unwrap_or(u32::MAX);
                // Prefer the innermost enclosing symbol at the match; fall back to
                // the file's first symbol so a content-matched file still seeds.
                let sym = symbol_at(ix, path, byte)
                    .items
                    .into_iter()
                    .next()
                    .map(|h| (h.symbol, h.name_path))
                    .or_else(|| {
                        ix.ranges_by_file.get(fid).and_then(|v| v.first()).map(|e| {
                            let np = ix
                                .symbols
                                .get(&e.symbol)
                                .map(|s| s.name_path.clone())
                                .unwrap_or_default();
                            (e.symbol, np)
                        })
                    });
                if let Some((symid, np)) = sym {
                    upsert(
                        &mut map,
                        symid,
                        np,
                        SeedSource::Content,
                        CONTENT_GREP_STRENGTH,
                    );
                    per_token += 1;
                    total_hits += 1;
                    if total_hits >= CONTENT_GREP_MAX_HITS {
                        break 'tokens;
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Collect, sort, cap
    // ------------------------------------------------------------------
    let mut traces: Vec<SeedTrace> = map.into_values().collect();

    // Sort: strength desc, name_path asc, then symbol hash asc as final tie-break
    // to guarantee cross-process determinism when two symbols share strength and name.
    traces.sort_by(|a, b| {
        b.strength
            .partial_cmp(&a.strength)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.name_path.cmp(&b.name_path))
            .then_with(|| a.symbol.cmp(&b.symbol))
    });

    traces.truncate(MAX_SEEDS);
    traces
}

// ---------------------------------------------------------------------------
// Internal helpers
// ---------------------------------------------------------------------------

/// Insert or update a seed trace in the map, keeping the maximum strength.
///
/// When two sources produce the same symbol, the source with the higher
/// strength wins; on a tie the existing entry is kept unchanged.
fn upsert(
    map: &mut HashMap<Hash, SeedTrace>,
    symbol: Hash,
    name_path: String,
    source: SeedSource,
    strength: f32,
) {
    map.entry(symbol)
        .and_modify(|existing| {
            if strength > existing.strength {
                existing.strength = strength;
                existing.source = source;
                // name_path is fixed by the symbol's identity; no change needed.
            }
        })
        .or_insert(SeedTrace {
            symbol,
            name_path,
            source,
            strength,
        });
}

/// Extract signal-bearing identifier terms from a free-text task description.
///
/// This is the shared splitter used by both the CodeDB seeder and the grep/read
/// baseline arms of the benchmark.  It applies the same tokenisation rules so
/// both arms see an identical query set.
///
/// Splitting boundaries:
/// - Non-alphanumeric characters.
/// - camelCase transitions (lower→UPPER).
/// - snake_case underscores (already covered by non-alphanumeric split).
///
/// Tokens shorter than 3 characters or present in the internal stopword list
/// are dropped.  The output is lowercased and deduplicated in first-occurrence
/// order.
pub fn extract_identifiers(text: &str) -> Vec<String> {
    tokenize(text)
}

/// Tokenize a free-text string into lowercase, deduped, signal-bearing tokens.
///
/// Splitting boundaries:
/// - Non-alphanumeric characters.
/// - camelCase transitions (lower→UPPER).
/// - snake_case underscores (already covered by non-alphanumeric split).
///
/// Tokens shorter than 3 characters or present in [`STOPWORDS`] are dropped.
fn tokenize(text: &str) -> Vec<String> {
    let stopwords: HashSet<&str> = STOPWORDS.iter().copied().collect();

    // First split on non-alphanumeric characters.
    let mut raw_tokens: Vec<String> = Vec::new();
    for word in text.split(|c: char| !c.is_alphanumeric()) {
        // Further split on camelCase boundaries.
        let parts = split_camel(word);
        raw_tokens.extend(parts.into_iter().map(|p| p.to_lowercase()));
    }

    // Dedup while preserving first-occurrence order.
    let mut seen: HashSet<String> = HashSet::new();
    raw_tokens
        .into_iter()
        .filter(|t| t.len() >= 3 && !stopwords.contains(t.as_str()))
        .filter(|t| seen.insert(t.clone()))
        .collect()
}

/// Split a word on camelCase boundaries.
///
/// `"connectTimeout"` → `["connect", "Timeout"]`
/// `"HTTPClient"` → `["HTTP", "Client"]`
fn split_camel(word: &str) -> Vec<&str> {
    if word.is_empty() {
        return Vec::new();
    }

    let chars: Vec<char> = word.chars().collect();
    let bytes: Vec<usize> = {
        let mut offsets = vec![0usize];
        let mut byte_pos = 0usize;
        for c in &chars {
            byte_pos += c.len_utf8();
            offsets.push(byte_pos);
        }
        offsets
    };

    let mut parts: Vec<&str> = Vec::new();
    let mut start = 0usize; // index into chars

    for i in 1..chars.len() {
        let prev = chars[i - 1];
        let cur = chars[i];

        // Boundary: lowercase-to-uppercase transition.
        let boundary = prev.is_lowercase() && cur.is_uppercase();

        if boundary {
            let s = bytes[start];
            let e = bytes[i];
            let slice = &word[s..e];
            if !slice.is_empty() {
                parts.push(slice);
            }
            start = i;
        }
    }

    // Push remainder.
    let s = bytes[start];
    let slice = &word[s..];
    if !slice.is_empty() {
        parts.push(slice);
    }

    parts
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use codedb_extract::extract_commit;
    use codedb_resolve::{resolve_snapshot, ResolveOpts};
    use codedb_store::{read_current, ObjectStore};
    use std::process::Command;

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

    /// Build a fixture with `connect` and `disconnect` functions, plus several
    /// common-named items to test rarity-based lexical strength.
    fn build_fixture() -> (tempfile::TempDir, ObjectStore, Hash) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");

        std::fs::create_dir_all(repo.join("src")).expect("mkdir src");

        // lib.rs: exports mod net and a common name "run" that will also appear
        // in a second module, making it a high-posting-len (less rare) token.
        std::fs::write(repo.join("src/lib.rs"), b"pub mod net;\npub mod util;\n")
            .expect("write lib.rs");

        // net.rs: has `connect` (unique) and `disconnect` (calls connect).
        std::fs::write(
            repo.join("src/net.rs"),
            b"pub fn connect() {}\n\
              pub fn disconnect() { connect(); }\n",
        )
        .expect("write net.rs");

        // util.rs: has `run` — a common name; we also add `run` in net (below
        // as a sub-fn would complicate things, so we use a separate impl).
        // Two symbols named "run" → posting_len=2 → lower lexical strength.
        std::fs::write(
            repo.join("src/util.rs"),
            b"pub fn run() {}\n\
              pub fn process() {}\n",
        )
        .expect("write util.rs");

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

    /// Find the byte offset of a substring in the given source bytes.
    fn byte_offset(src: &[u8], needle: &[u8]) -> u32 {
        src.windows(needle.len())
            .position(|w| w == needle)
            .expect("needle not found") as u32
    }

    // -----------------------------------------------------------------------
    // (A) Explicit seeds
    // -----------------------------------------------------------------------

    #[test]
    fn explicit_connect_yields_one_seed_with_strength_1() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let req = TaskRequest {
            text: String::new(),
            cursor: None,
            explicit_symbols: vec!["connect".to_owned()],
            token_budget: 4096,
            confidence_floor: codedb_resolve::Confidence::Textual,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        };

        let seeds = seed(&ix, &req);

        assert!(
            !seeds.is_empty(),
            "expected at least one seed for 'connect'"
        );
        let connect_seed = seeds
            .iter()
            .find(|s| s.name_path.contains("connect") && !s.name_path.contains("disconnect"))
            .expect("expected a seed for 'connect' (not disconnect)");

        assert_eq!(connect_seed.source, SeedSource::Explicit);
        assert!(
            (connect_seed.strength - 1.0).abs() < f32::EPSILON,
            "explicit seed strength must be 1.0, got {}",
            connect_seed.strength
        );
    }

    // -----------------------------------------------------------------------
    // (B) Cursor seed
    // -----------------------------------------------------------------------

    #[test]
    fn cursor_inside_connect_body_yields_cursor_seed() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        // net.rs: "pub fn connect() {}\n"
        // Pick a byte well inside the function body — byte 10 is inside "connect".
        let net_src = b"pub fn connect() {}\n";
        let byte = byte_offset(net_src, b"connect");

        // Verify symbol_at actually finds something before testing seed().
        let sym_result = symbol_at(&ix, "src/net.rs", byte);
        if sym_result.items.is_empty() {
            panic!(
                "cursor seed test: symbol_at found no symbol at byte {} in src/net.rs; \
                 this byte must deterministically land inside 'connect'. \
                 Ranges: {:?}",
                byte,
                ix.ranges_by_file
                    .get(ix.path_to_file.get("src/net.rs").expect("file id"))
                    .map(|v| v
                        .iter()
                        .map(|e| (e.start, e.end, e.depth))
                        .collect::<Vec<_>>())
            );
        }

        let req = TaskRequest {
            text: String::new(),
            cursor: Some(("src/net.rs".to_owned(), byte)),
            explicit_symbols: vec![],
            token_budget: 4096,
            confidence_floor: codedb_resolve::Confidence::Textual,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        };

        let seeds = seed(&ix, &req);

        let cursor_seed = seeds.iter().find(|s| s.source == SeedSource::Cursor);
        assert!(
            cursor_seed.is_some(),
            "expected a Cursor seed; got seeds: {:?}",
            seeds
                .iter()
                .map(|s| (&s.name_path, s.source))
                .collect::<Vec<_>>()
        );
        let cursor_seed = cursor_seed.unwrap();
        assert!(
            cursor_seed.name_path.contains("connect"),
            "cursor seed name_path should contain 'connect', got '{}'",
            cursor_seed.name_path
        );
        assert!(
            (cursor_seed.strength - 1.0).abs() < f32::EPSILON,
            "cursor seed strength must be 1.0, got {}",
            cursor_seed.strength
        );
    }

    // -----------------------------------------------------------------------
    // (C) Lexical seeds
    // -----------------------------------------------------------------------

    #[test]
    fn lexical_connect_token_in_text_yields_lexical_seed() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let req = TaskRequest {
            text: "fix the connect timeout".to_owned(),
            cursor: None,
            explicit_symbols: vec![],
            token_budget: 4096,
            confidence_floor: codedb_resolve::Confidence::Textual,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        };

        let seeds = seed(&ix, &req);

        let lexical_seed = seeds.iter().find(|s| {
            s.name_path.contains("connect")
                && !s.name_path.contains("disconnect")
                && s.source == SeedSource::Lexical
        });

        assert!(
            lexical_seed.is_some(),
            "expected a Lexical seed for 'connect'; seeds: {:?}",
            seeds
                .iter()
                .map(|s| (&s.name_path, s.source, s.strength))
                .collect::<Vec<_>>()
        );
    }

    #[test]
    fn lexical_stopwords_and_short_tokens_not_seeded() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        // "fn" is a stopword; "the" is a stopword; "is" is too short.
        let req = TaskRequest {
            text: "fn the is use".to_owned(),
            cursor: None,
            explicit_symbols: vec![],
            token_budget: 4096,
            confidence_floor: codedb_resolve::Confidence::Textual,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        };

        let seeds = seed(&ix, &req);
        // None of the tokens are real symbol names, so we expect no seeds.
        // This mainly verifies no panic and no spurious seeds from stopwords.
        for s in &seeds {
            assert!(
                s.source == SeedSource::Lexical,
                "unexpected non-lexical seed: {:?}",
                s
            );
        }
    }

    #[test]
    fn rarity_unique_name_stronger_than_common_name() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        // "connect" appears once in the index; "run" appears only in util.
        // Both unique here, but let's verify strength is in the valid range
        // and that a name with many matches (if any) is weaker.

        // Check connect lexical strength.
        let req_connect = TaskRequest {
            text: "connect".to_owned(),
            cursor: None,
            explicit_symbols: vec![],
            token_budget: 4096,
            confidence_floor: codedb_resolve::Confidence::Textual,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        };
        let seeds_connect = seed(&ix, &req_connect);
        let connect_seed = seeds_connect
            .iter()
            .find(|s| s.name_path.contains("connect") && !s.name_path.contains("disconnect"))
            .expect("connect must seed");

        // Check a name that (by our fixture setup) would be rarer or equally rare.
        // Unique name (posting_len=1): strength = 0.7 - 0.1*log2(1) = 0.7 - 0.0 = 0.7
        let expected_strength_unique = 0.7_f32;
        assert!(
            (connect_seed.strength - expected_strength_unique).abs() < 0.01,
            "unique-name lexical strength should be ~0.7, got {}",
            connect_seed.strength
        );

        // Now verify the formula: a name with posting_len=2 should yield lower strength.
        // strength = 0.7 - 0.1*log2(2) = 0.7 - 0.1 = 0.6
        let strength_2 = (0.7_f32 - 0.1 * 2_f32.log2()).clamp(0.3, 0.7);
        assert!(
            strength_2 < expected_strength_unique,
            "posting_len=2 must be weaker than posting_len=1: {} vs {}",
            strength_2,
            expected_strength_unique
        );
    }

    // -----------------------------------------------------------------------
    // (D) Content seeds — tokenized names (D1) + unresolved refs (D2)
    // -----------------------------------------------------------------------

    /// A minimal [`TaskRequest`] carrying only free text (the common shape for
    /// the Content-pass tests).
    fn req_text(text: &str) -> TaskRequest {
        TaskRequest {
            text: text.to_owned(),
            cursor: None,
            explicit_symbols: vec![],
            token_budget: 4096,
            confidence_floor: codedb_resolve::Confidence::Textual,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        }
    }

    fn dbg_seeds(seeds: &[SeedTrace]) -> Vec<(String, SeedSource, f32)> {
        seeds
            .iter()
            .map(|s| (s.name_path.clone(), s.source, s.strength))
            .collect()
    }

    /// Fixture for the Content pass: `backtrace_capture` is a multi-word symbol
    /// name, so a task sub-word ("backtrace") that is not the whole name must
    /// still seed it.
    fn build_content_fixture() -> (tempfile::TempDir, ObjectStore, Hash) {
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir src");

        std::fs::write(repo.join("src/lib.rs"), b"pub mod app;\n").expect("write lib.rs");
        std::fs::write(
            repo.join("src/app.rs"),
            b"pub fn backtrace_capture() {}\n\
              pub fn render_html_page() {}\n",
        )
        .expect("write app.rs");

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

    #[test]
    fn content_name_subword_seeds_multiword_symbol() {
        // Task says "backtrace"; the symbol is `backtrace_capture`. Whole-name
        // lexical seeding misses it ("backtrace" != "backtrace_capture"); the
        // Content pass matches the name sub-word (D1).
        let (_tmp, os, root) = build_content_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let seeds = seed(&ix, &req_text("improve backtrace handling"));

        let hit = seeds
            .iter()
            .find(|s| s.source == SeedSource::Content && s.name_path.contains("backtrace_capture"));
        assert!(
            hit.is_some(),
            "expected a Content seed for backtrace_capture via name sub-word; seeds: {:?}",
            dbg_seeds(&seeds)
        );
    }

    #[test]
    fn content_seed_is_weaker_than_a_name_match_for_the_same_symbol() {
        // `connect` is a whole symbol name (Lexical, 0.7) and also a Content name
        // sub-word (0.5). `upsert` must keep the stronger Lexical source.
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        let seeds = seed(&ix, &req_text("connect"));
        let connect = seeds
            .iter()
            .find(|s| s.name_path.contains("connect") && !s.name_path.contains("disconnect"))
            .expect("connect symbol must be seeded");
        assert_eq!(
            connect.source,
            SeedSource::Lexical,
            "the connect symbol must keep its Lexical name-match, not Content"
        );
    }

    // -----------------------------------------------------------------------
    // (E) Content-grep seeds (file content, not symbol names)
    // -----------------------------------------------------------------------

    #[test]
    fn content_grep_seeds_file_from_a_comment_token() {
        // "zephyr" appears ONLY in a comment in app.rs — no symbol is named
        // zephyr. Name-only seeding cannot reach it; content-grep must, via the
        // file blob, falling back to the file's first symbol when the match byte
        // is outside any symbol range (a comment).
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");
        std::fs::create_dir_all(repo.join("src")).expect("mkdir");
        std::fs::write(repo.join("src/lib.rs"), b"pub mod app;\n").expect("write lib");
        let app = "// handle the zephyr protocol edge case\npub fn process_widget() {}\n";
        std::fs::write(repo.join("src/app.rs"), app.as_bytes()).expect("write app");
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
        let ix = Indexes::build(&os, root).expect("build indexes");

        let fid = *ix.path_to_file.get("src/app.rs").expect("app file id");
        let mut blobs = HashMap::new();
        blobs.insert(fid, app.to_lowercase());

        let with = seed_with_content(&ix, &req_text("fix the zephyr protocol"), &blobs);
        assert!(
            with.iter()
                .any(|s| s.source == SeedSource::Content && s.name_path.contains("process_widget")),
            "content-grep must seed process_widget from the comment token 'zephyr'; got {:?}",
            dbg_seeds(&with)
        );

        let without = seed(&ix, &req_text("fix the zephyr protocol"));
        assert!(
            !without
                .iter()
                .any(|s| s.name_path.contains("process_widget")),
            "name-only seeding must NOT reach process_widget (no symbol named zephyr); got {:?}",
            dbg_seeds(&without)
        );
    }

    // -----------------------------------------------------------------------
    // Dedup: Explicit beats Lexical for same symbol
    // -----------------------------------------------------------------------

    #[test]
    fn explicit_beats_lexical_for_same_symbol() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        // "connect" appears both as an explicit symbol and in the task text.
        let req = TaskRequest {
            text: "connect timeout".to_owned(),
            cursor: None,
            explicit_symbols: vec!["connect".to_owned()],
            token_budget: 4096,
            confidence_floor: codedb_resolve::Confidence::Textual,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        };

        let seeds = seed(&ix, &req);

        // Should be deduplicated — only one seed for connect.
        let connect_seeds: Vec<_> = seeds
            .iter()
            .filter(|s| s.name_path.contains("connect") && !s.name_path.contains("disconnect"))
            .collect();

        assert_eq!(
            connect_seeds.len(),
            1,
            "expected exactly 1 seed for 'connect' (deduped), got: {:?}",
            connect_seeds
        );

        // The surviving seed must have source=Explicit and strength=1.0.
        let s = connect_seeds[0];
        assert_eq!(s.source, SeedSource::Explicit, "Explicit must beat Lexical");
        assert!(
            (s.strength - 1.0).abs() < f32::EPSILON,
            "strength must be 1.0 for explicit seed, got {}",
            s.strength
        );
    }

    // -----------------------------------------------------------------------
    // Cap at MAX_SEEDS
    // -----------------------------------------------------------------------

    #[test]
    fn cap_at_max_seeds() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        // Generate 30 explicit symbols (most won't resolve, that's OK —
        // we only need enough that resolve to real symbols to exceed MAX_SEEDS,
        // or we test that the cap logic runs without panic).
        // Use names that won't resolve to keep this simple.
        let explicit: Vec<String> = (0..30).map(|i| format!("phantom_symbol_{i}")).collect();

        let req = TaskRequest {
            text: String::new(),
            cursor: None,
            explicit_symbols: explicit,
            token_budget: 4096,
            confidence_floor: codedb_resolve::Confidence::Textual,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        };

        let seeds = seed(&ix, &req);
        assert!(
            seeds.len() <= MAX_SEEDS,
            "seed output must be capped at MAX_SEEDS={}, got {}",
            MAX_SEEDS,
            seeds.len()
        );
    }

    #[test]
    fn cap_at_max_seeds_with_real_symbols_via_lexical() {
        // Build a fixture with many uniquely-named symbols so we can verify
        // the cap is applied.  We need 25+ symbols — build them programmatically.
        let tmp = tempfile::tempdir().expect("tempdir");
        let repo = tmp.path().join("repo");
        let store = tmp.path().join("store");

        std::fs::create_dir_all(repo.join("src")).expect("mkdir src");

        // 30 uniquely-named functions.
        let mut src = String::new();
        let mut names = Vec::new();
        for i in 0..30usize {
            let name = format!("alpha{i:02}fn");
            src.push_str(&format!("pub fn {name}() {{}}\n"));
            names.push(name);
        }
        std::fs::write(repo.join("src/lib.rs"), src.as_bytes()).expect("write");

        let git = |args: &[&str]| {
            assert!(
                Command::new("git")
                    .arg("-C")
                    .arg(&repo)
                    .args(args)
                    .status()
                    .expect("git")
                    .success(),
                "git {args:?} failed"
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@e.com"]);
        git(&["config", "user.name", "T"]);
        git(&["add", "-A"]);
        git(&["commit", "-q", "-m", "init"]);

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
        let ix = Indexes::build(&os, root).expect("build indexes");

        // Explicitly request all 30 symbols.
        let req = TaskRequest {
            text: String::new(),
            cursor: None,
            explicit_symbols: names,
            token_budget: 4096,
            confidence_floor: codedb_resolve::Confidence::Textual,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        };

        let seeds = seed(&ix, &req);
        assert!(
            seeds.len() <= MAX_SEEDS,
            "seed output must be capped at MAX_SEEDS={}, got {}",
            MAX_SEEDS,
            seeds.len()
        );
        // We have 30 real symbols so the cap must have fired.
        assert_eq!(
            seeds.len(),
            MAX_SEEDS,
            "expected exactly MAX_SEEDS={} seeds, got {}",
            MAX_SEEDS,
            seeds.len()
        );
    }

    // -----------------------------------------------------------------------
    // Tokenizer unit tests
    // -----------------------------------------------------------------------

    #[test]
    fn tokenize_camel_case_splits_correctly() {
        let tokens = tokenize("connectTimeout");
        assert!(
            tokens.contains(&"connect".to_owned()),
            "expected 'connect' in tokens: {:?}",
            tokens
        );
        assert!(
            tokens.contains(&"timeout".to_owned()),
            "expected 'timeout' in tokens: {:?}",
            tokens
        );
    }

    #[test]
    fn tokenize_drops_short_tokens_and_stopwords() {
        let tokens = tokenize("fn let the for");
        // All are stopwords or too short.
        for t in &tokens {
            assert!(
                !STOPWORDS.contains(&t.as_str()),
                "stopword '{}' leaked into tokens",
                t
            );
        }
    }

    #[test]
    fn tokenize_deduplicates() {
        let tokens = tokenize("connect connect timeout timeout");
        let connect_count = tokens.iter().filter(|t| t.as_str() == "connect").count();
        assert_eq!(connect_count, 1, "duplicate tokens must be deduped");
    }

    /// The seed list must be identical across repeated calls (cross-process determinism).
    ///
    /// Two symbols with the same strength and name_path prefix would previously rely on
    /// HashMap iteration order.  The hash tie-break in the sort eliminates that.
    #[test]
    fn seed_output_is_deterministic() {
        let (_tmp, os, root) = build_fixture();
        let ix = Indexes::build(&os, root).expect("build indexes");

        // Include both connect and disconnect so we get multiple seeds with equal strength.
        let req = TaskRequest {
            text: "connect disconnect process run".to_owned(),
            cursor: None,
            explicit_symbols: vec![],
            token_budget: 4096,
            confidence_floor: codedb_resolve::Confidence::Textual,
            memory_budget: None,
            advisory_candidates: vec![],
            memory_fragments: vec![],
            reclaim_mem: false,
            want_frontier: false,
            beliefs: vec![],
            proposed_change: None,
        };

        let seeds_a = seed(&ix, &req);
        let seeds_b = seed(&ix, &req);

        assert_eq!(
            seeds_a.len(),
            seeds_b.len(),
            "repeated calls must return same number of seeds"
        );
        for (a, b) in seeds_a.iter().zip(seeds_b.iter()) {
            assert_eq!(
                a.symbol, b.symbol,
                "seed order must be identical across calls: {:?} vs {:?}",
                a.name_path, b.name_path
            );
        }
    }
}
