//! Tests the arithmetic of the `budgets` bench, which has no test harness of its own.

#[path = "../benches/budgets/stats.rs"]
// The bench reports the fields that no test reads.
#[allow(dead_code)]
mod stats;

use std::time::Duration;

use stats::{Measurement, exit_code, percentile};

fn millis(values: impl IntoIterator<Item = u64>) -> Vec<Duration> {
    values.into_iter().map(Duration::from_millis).collect()
}

#[test]
fn p95_of_1_to_100_is_95() {
    let sorted = millis(1..=100);
    assert_eq!(percentile(&sorted, 95), Duration::from_millis(95));
    assert_eq!(percentile(&sorted, 50), Duration::from_millis(50));
    assert_eq!(percentile(&sorted[..1], 95), Duration::from_millis(1));
    assert_eq!(percentile(&[], 95), Duration::ZERO);
}

#[test]
fn the_first_sample_is_dropped_and_the_rest_is_sorted() {
    let samples = millis([1_000, 3, 1, 2]);
    let measured = Measurement::new("attach", 100, samples);
    assert_eq!(measured.median_ms, 2.0);
    assert_eq!(measured.p95_ms, 3.0);
    assert!(measured.within_budget());
}

#[test]
fn only_enforce_turns_a_missed_budget_into_an_error() {
    let met = Measurement::new("attach", 100, millis([0, 100]));
    let missed = Measurement::new("tui_frame", 16, millis([0, 17]));
    assert!(met.within_budget());
    assert!(!missed.within_budget());

    assert_eq!(exit_code(std::slice::from_ref(&met), true), 0);
    let both = [met, missed];
    assert_eq!(exit_code(&both, false), 0);
    assert_eq!(exit_code(&both, true), 1);
}
