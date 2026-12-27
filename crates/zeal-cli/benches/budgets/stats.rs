//! Percentiles and budgets of the `budgets` bench.

use std::time::Duration;

/// Result of one measurement.
#[derive(Debug)]
pub struct Measurement {
    pub name: &'static str,
    pub median_ms: f64,
    pub p95_ms: f64,
    /// Upper limit for the 95th percentile.
    pub budget_ms: u32,
}

impl Measurement {
    /// Summarizes `samples`, without the first one, which also pays for cold caches.
    pub fn new(name: &'static str, budget_ms: u32, mut samples: Vec<Duration>) -> Self {
        if !samples.is_empty() {
            samples.remove(0);
        }
        samples.sort_unstable();
        let ms = |percent| percentile(&samples, percent).as_secs_f64() * 1_000.0;
        Self {
            name,
            median_ms: ms(50),
            p95_ms: ms(95),
            budget_ms,
        }
    }

    pub fn within_budget(&self) -> bool {
        self.p95_ms <= f64::from(self.budget_ms)
    }
}

/// The smallest of the `sorted` values that `percent` percent of them do not exceed.
pub fn percentile(sorted: &[Duration], percent: usize) -> Duration {
    let rank = (sorted.len() * percent).div_ceil(100);
    sorted
        .get(rank.saturating_sub(1))
        .copied()
        .unwrap_or_default()
}

/// 1 if `enforce` is set and a budget is missed, else 0.
pub fn exit_code(measurements: &[Measurement], enforce: bool) -> u8 {
    u8::from(enforce && !measurements.iter().all(Measurement::within_budget))
}
