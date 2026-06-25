//! The single shared token accounting used by BOTH benchmark arms and Phase 05's packer.

/// Estimate the number of tokens in a span of `byte_len` bytes (chars/4, ceiling division).
///
/// This is a direct re-export of `codedb_context::pack::est_tokens` — the SINGLE authoritative
/// token estimator across all benchmark arms and the context packer. Never duplicate this logic.
pub use codedb_context::pack::est_tokens as count_tokens;

/// Merge overlapping or adjacent byte ranges per file, then return the total token estimate.
///
/// `ranges` is a slice of `(file_path, (start_byte, end_byte))` pairs (end is exclusive).
/// Ranges for the same file are unioned before counting so that overlaps are not double-counted.
/// The result is `count_tokens(total_merged_byte_length)`.
#[must_use]
pub fn account(ranges: &[(String, (u32, u32))]) -> u32 {
    use std::collections::HashMap;

    // Group intervals by file.
    let mut by_file: HashMap<&str, Vec<(u32, u32)>> = HashMap::new();
    for (file, interval) in ranges {
        by_file.entry(file.as_str()).or_default().push(*interval);
    }

    // For each file, sort intervals and merge overlapping/adjacent ones, then sum lengths.
    let total_bytes: u32 = by_file
        .values()
        .map(|intervals| {
            let mut sorted = intervals.clone();
            sorted.sort_unstable_by_key(|&(s, _)| s);

            let mut merged_len: u32 = 0;
            let mut cur_start = sorted[0].0;
            let mut cur_end = sorted[0].1;

            for &(s, e) in &sorted[1..] {
                if s <= cur_end {
                    // Overlapping or adjacent — extend current interval.
                    cur_end = cur_end.max(e);
                } else {
                    merged_len += cur_end.saturating_sub(cur_start);
                    cur_start = s;
                    cur_end = e;
                }
            }
            merged_len += cur_end.saturating_sub(cur_start);
            merged_len
        })
        .sum();

    count_tokens(total_bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn count_tokens_sanity() {
        assert_eq!(count_tokens(8), 2);
    }

    #[test]
    fn account_deduplicates_overlaps() {
        // Ranges [0,10) and [5,15) on the same file → merged length = 15 → count_tokens(15)
        let result = account(&[("f".to_owned(), (0, 10)), ("f".to_owned(), (5, 15))]);
        assert_eq!(result, count_tokens(15));
    }

    #[test]
    fn account_is_order_invariant() {
        let forward = account(&[("f".to_owned(), (0, 10)), ("f".to_owned(), (5, 15))]);
        let reversed = account(&[("f".to_owned(), (5, 15)), ("f".to_owned(), (0, 10))]);
        assert_eq!(forward, reversed);
    }

    #[test]
    fn account_two_files_sum_independently() {
        // File "a": [0,8) → 8 bytes; File "b": [0,4) → 4 bytes. Total = 12 bytes.
        let result = account(&[("a".to_owned(), (0, 8)), ("b".to_owned(), (0, 4))]);
        assert_eq!(result, count_tokens(12));
    }
}
