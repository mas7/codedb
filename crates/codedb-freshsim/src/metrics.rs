//! Aggregate metrics over a completed simulation run.
//!
//! [`aggregate`] reduces a slice of [`SimEvent`]s into a [`GateMetrics`]
//! struct suitable for the mechanical gate in [`crate::gate`].

use serde::{Deserialize, Serialize};

use crate::latency::{percentiles, Pcts};
use crate::sim::SimEvent;

// ---------------------------------------------------------------------------
// GateMetrics
// ---------------------------------------------------------------------------

/// Aggregated statistics for one simulation run.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GateMetrics {
    /// Total number of write attempts evaluated.
    pub n_attempts: usize,
    /// Count of attempts the engine-independent labeller marked genuinely stale.
    ///
    /// Makes the catch-rate legible: a `catch_rate` of 1.0 is only meaningful
    /// when `n_genuinely_stale > 0`. A run with zero stale attempts proves
    /// nothing about the barrier's catch behaviour (vacuous pass).
    pub n_genuinely_stale: usize,
    /// Count of attempts the barrier decided to `Block`.
    pub n_blocked: usize,
    /// Count of steps where `label_stale && allowed` (missed stale writes).
    pub false_negatives: usize,
    /// Count of steps where `!label_stale && blocked` (over-conservative blocks).
    pub over_blocks: usize,
    /// 1 − (false_negatives / genuinely_stale); 1.0 when no genuinely-stale steps.
    pub catch_rate: f64,
    /// over_blocks / (n_attempts − n_genuinely_stale); 0.0 when no fresh steps.
    pub over_block_rate: f64,
    /// Warm-path latency percentiles (nanoseconds).
    pub latency_warm: Pcts,
    /// Cold-path latency percentiles (nanoseconds).
    pub latency_cold: Pcts,
    /// Mean of `eq_ok` across all steps (1.0 = all incremental paths match full rebuild).
    pub eq_rate: f64,
}

// ---------------------------------------------------------------------------
// aggregate
// ---------------------------------------------------------------------------

/// Aggregate a slice of [`SimEvent`]s into [`GateMetrics`].
///
/// Returns sane defaults (1.0 catch_rate, 0.0 over_block_rate, 1.0 eq_rate)
/// when the input is empty.
#[must_use]
pub fn aggregate(events: &[SimEvent]) -> GateMetrics {
    let n_attempts = events.len();

    let false_negatives = events.iter().filter(|e| e.label_stale && e.allowed).count();

    let over_blocks = events
        .iter()
        .filter(|e| !e.label_stale && e.blocked)
        .count();

    let n_genuinely_stale = events.iter().filter(|e| e.label_stale).count();
    let n_blocked = events.iter().filter(|e| e.blocked).count();
    let n_fresh = n_attempts.saturating_sub(n_genuinely_stale);

    let catch_rate = if n_genuinely_stale == 0 {
        1.0
    } else {
        1.0 - false_negatives as f64 / n_genuinely_stale as f64
    };

    let over_block_rate = if n_fresh == 0 {
        0.0
    } else {
        over_blocks as f64 / n_fresh as f64
    };

    let warm_ns: Vec<u64> = events.iter().map(|e| e.latency_warm.total_ns).collect();
    let cold_ns: Vec<u64> = events.iter().map(|e| e.latency_cold.total_ns).collect();

    let eq_rate = if n_attempts == 0 {
        1.0
    } else {
        events.iter().filter(|e| e.eq_ok).count() as f64 / n_attempts as f64
    };

    GateMetrics {
        n_attempts,
        n_genuinely_stale,
        n_blocked,
        false_negatives,
        over_blocks,
        catch_rate,
        over_block_rate,
        latency_warm: percentiles(&warm_ns),
        latency_cold: percentiles(&cold_ns),
        eq_rate,
    }
}

// ---------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;
    use crate::latency::LatencySample;
    use crate::sim::{Edit, SimKnobs, SimStep};
    use codedb_barrier::barrier::{BlockCode, WriteBlock, WriteDecision};
    use codedb_view::stamp::ViewStamp;

    fn stub_view_stamp() -> ViewStamp {
        ViewStamp(codedb_store::Hash::of(b"test"))
    }

    fn stub_block() -> WriteDecision {
        WriteDecision::Block(WriteBlock::new(
            BlockCode::StaleContext,
            vec![],
            stub_view_stamp(),
            stub_view_stamp(),
            vec![],
        ))
    }

    fn stub_allow() -> WriteDecision {
        WriteDecision::Allow {
            view: stub_view_stamp(),
            attested_inputs: vec![],
        }
    }

    fn make_event(
        label_stale: bool,
        blocked: bool,
        eq_ok: bool,
        warm_total_ns: u64,
        cold_total_ns: u64,
    ) -> SimEvent {
        SimEvent {
            step: 0,
            decision: if blocked { stub_block() } else { stub_allow() },
            label_stale,
            blocked,
            allowed: !blocked,
            latency_cold: LatencySample {
                total_ns: cold_total_ns,
                ..Default::default()
            },
            latency_warm: LatencySample {
                total_ns: warm_total_ns,
                ..Default::default()
            },
            eq_ok,
        }
    }

    #[test]
    fn empty_events_returns_safe_defaults() {
        let m = aggregate(&[]);
        assert_eq!(m.n_attempts, 0);
        assert_eq!(m.false_negatives, 0);
        assert_eq!(m.over_blocks, 0);
        assert!((m.catch_rate - 1.0).abs() < f64::EPSILON);
        assert!((m.over_block_rate).abs() < f64::EPSILON);
        assert!((m.eq_rate - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn false_negative_counted_correctly() {
        // stale=true, allowed=true → false negative
        let events = vec![
            make_event(true, false, true, 100, 200),  // FN
            make_event(true, true, true, 100, 200),   // correct block
            make_event(false, false, true, 100, 200), // correct allow
        ];
        let m = aggregate(&events);
        assert_eq!(m.false_negatives, 1);
        assert_eq!(m.n_attempts, 3);
        // Two events were genuinely stale (one missed, one blocked).
        assert_eq!(m.n_genuinely_stale, 2);
        // One event was blocked (the correct block).
        assert_eq!(m.n_blocked, 1);
    }

    #[test]
    fn over_block_counted_correctly() {
        // not stale, blocked → over-block
        let events = vec![
            make_event(false, true, true, 100, 200),  // over-block
            make_event(false, false, true, 100, 200), // correct allow
            make_event(true, true, true, 100, 200),   // correct block
        ];
        let m = aggregate(&events);
        assert_eq!(m.over_blocks, 1);
        // n_fresh = 2 (two non-stale events)
        let expected = 1.0 / 2.0;
        assert!((m.over_block_rate - expected).abs() < 1e-9);
    }

    #[test]
    fn catch_rate_with_no_stale_events_is_one() {
        let events = vec![
            make_event(false, false, true, 100, 200),
            make_event(false, false, true, 100, 200),
        ];
        let m = aggregate(&events);
        assert!((m.catch_rate - 1.0).abs() < f64::EPSILON);
    }

    #[test]
    fn eq_rate_computed_correctly() {
        let events = vec![
            make_event(false, false, true, 100, 200),
            make_event(false, false, false, 100, 200),
            make_event(false, false, true, 100, 200),
            make_event(false, false, true, 100, 200),
        ];
        let m = aggregate(&events);
        let expected = 3.0 / 4.0;
        assert!((m.eq_rate - expected).abs() < 1e-9);
    }

    #[test]
    fn latency_percentiles_populated() {
        // 10 events with distinct warm total_ns values 1..=10 (ms converted to ns for realism)
        let events: Vec<SimEvent> = (1u64..=10)
            .map(|i| make_event(false, false, true, i * 1_000_000, i * 2_000_000))
            .collect();
        let m = aggregate(&events);
        // warm p50 = sorted[5] = 6_000_000
        assert_eq!(m.latency_warm.p50, 6_000_000);
        // cold p50 = sorted[5] = 12_000_000
        assert_eq!(m.latency_cold.p50, 12_000_000);
    }

    #[test]
    fn real_sim_has_nonzero_total_ns() {
        use crate::sim::run_sim;

        let files = vec![
            ("src/a.rs".into(), "pub fn a() -> u32 { 1 }\n".into()),
            ("src/b.rs".into(), "pub fn b() -> u32 { 2 }\n".into()),
        ];
        let steps = vec![SimStep {
            packet_input_paths: vec!["src/a.rs".into()],
            edit: Some(Edit {
                path: "src/a.rs".into(),
                new_content: Some("pub fn a() -> u32 { 99 }\n".into()),
            }),
        }];
        let knobs = SimKnobs::default();
        let events = run_sim(&files, &steps, &knobs);
        assert!(!events.is_empty());
        // Both cold and warm should be non-zero on a real run.
        assert!(
            events[0].latency_cold.total_ns > 0,
            "cold total_ns should be > 0"
        );
        assert!(
            events[0].latency_warm.total_ns > 0,
            "warm total_ns should be > 0"
        );
    }
}
