//! Latency measurement types for the freshness simulator.
//!
//! [`LatencySample`] captures a best-effort timing decomposition of one
//! `check_freshness_before_write` call.  [`percentiles`] reduces a slice of
//! nanosecond measurements to p50/p95/p99.
#![allow(clippy::doc_markdown)]

use serde::{Deserialize, Serialize};

// ---------------------------------------------------------------------------
// LatencySample
// ---------------------------------------------------------------------------

/// Timing breakdown for one `check_freshness_before_write` invocation.
///
/// `total_ns` is the only gated number; `stamp_ns`, `classify_ns`, and
/// `barrier_ns` are best-effort proxies obtained by timing adjacent
/// sub-operations.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct LatencySample {
    /// Total wall-clock time of `check_freshness_before_write`, in nanoseconds.
    pub total_ns: u64,
    /// Proxy for the `ViewStamp::for_scope` phase, in nanoseconds.
    pub stamp_ns: u64,
    /// Proxy for the classify-loop phase (hash iteration), in nanoseconds.
    pub classify_ns: u64,
    /// Residual attributed to barrier overhead (`total_ns - stamp_ns - classify_ns`).
    pub barrier_ns: u64,
}

// ---------------------------------------------------------------------------
// Pcts
// ---------------------------------------------------------------------------

/// p50 / p95 / p99 percentiles of a nanosecond sample set.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
pub struct Pcts {
    /// 50th-percentile nanoseconds.
    pub p50: u64,
    /// 95th-percentile nanoseconds.
    pub p95: u64,
    /// 99th-percentile nanoseconds.
    pub p99: u64,
}

/// Compute p50, p95, and p99 percentiles from a slice of nanosecond samples.
///
/// Sorts a copy of the slice; picks `samples[len * k / 100]` for each k.
/// Returns all-zero [`Pcts`] for an empty input.
#[must_use]
pub fn percentiles(samples_ns: &[u64]) -> Pcts {
    let n = samples_ns.len();
    if n == 0 {
        return Pcts::default();
    }
    let mut sorted = samples_ns.to_vec();
    sorted.sort_unstable();
    Pcts {
        p50: sorted[n * 50 / 100],
        p95: sorted[n * 95 / 100],
        p99: sorted[n * 99 / 100],
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn percentiles_on_known_sequence() {
        // [1..=10] → sorted [1,2,3,4,5,6,7,8,9,10]
        // n=10: p50 = sorted[5] = 6, p95 = sorted[9] = 10, p99 = sorted[9] = 10
        let samples: Vec<u64> = (1..=10).collect();
        let p = percentiles(&samples);
        assert_eq!(p.p50, 6, "p50");
        assert_eq!(p.p95, 10, "p95");
        assert_eq!(p.p99, 10, "p99");
    }

    #[test]
    fn percentiles_empty_returns_zeros() {
        let p = percentiles(&[]);
        assert_eq!(p.p50, 0);
        assert_eq!(p.p95, 0);
        assert_eq!(p.p99, 0);
    }

    #[test]
    fn percentiles_single_element() {
        let p = percentiles(&[42]);
        assert_eq!(p.p50, 42);
        assert_eq!(p.p95, 42);
        assert_eq!(p.p99, 42);
    }

    #[test]
    fn percentiles_20_elements() {
        // n=20: indices p50=10, p95=19, p99=19
        let samples: Vec<u64> = (1..=20).collect();
        let p = percentiles(&samples);
        assert_eq!(p.p50, 11, "p50 = sorted[10]");
        assert_eq!(p.p95, 20, "p95 = sorted[19]");
    }
}
