//! Shared exponential-backoff primitive.
//!
//! Tool retries (`ee-agent-orchestrator`) and transport retries
//! (`ee-chat-completions`) use the same growth and cap rule. Keeping it in one
//! place prevents one retry path from drifting from the other.

use std::time::Duration;

use serde::{Deserialize, Serialize};

/// Returns `base * multiplier^attempt`, capped at `max`.
///
/// Saturating: a huge attempt never overflows and never exceeds `max`. A
/// multiplier of 0 or 1 keeps the base delay.
#[must_use]
pub fn exponential_backoff(
    base: Duration,
    max: Duration,
    multiplier: u32,
    attempt: u32,
) -> Duration {
    if multiplier <= 1 {
        return base.min(max);
    }
    let mut delay = base;
    for _ in 0..attempt {
        match delay.checked_mul(multiplier) {
            Some(next) => delay = next,
            None => return max,
        }
        if delay >= max {
            return max;
        }
    }
    delay.min(max)
}

/// Canonical bounded exponential-backoff policy shared by transport and tool
/// retries. Crates must not re-implement the growth/cap rule.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct RetryBackoff {
    /// Delay before the first retry (attempt 0).
    pub base_delay: Duration,
    /// Hard cap on any single delay.
    pub max_delay: Duration,
    /// Multiplier applied after every retry.
    pub multiplier: u32,
}

impl Default for RetryBackoff {
    fn default() -> Self {
        Self {
            base_delay: Duration::from_millis(100),
            max_delay: Duration::from_secs(2),
            multiplier: 2,
        }
    }
}

impl RetryBackoff {
    /// Creates a policy with the given base, cap, and multiplier.
    #[must_use]
    pub const fn new(base_delay: Duration, max_delay: Duration, multiplier: u32) -> Self {
        Self { base_delay, max_delay, multiplier }
    }

    /// Delay before the attempt-th retry: `base * multiplier^attempt`,
    /// capped at `max_delay` (saturating, never overflowing).
    #[must_use]
    pub fn delay_for(&self, attempt: usize) -> Duration {
        exponential_backoff(
            self.base_delay,
            self.max_delay,
            self.multiplier,
            u32::try_from(attempt).unwrap_or(u32::MAX),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doubles_until_the_cap_and_never_overflows() {
        let base = Duration::from_millis(100);
        let max = Duration::from_secs(2);
        assert_eq!(exponential_backoff(base, max, 2, 0), base);
        assert_eq!(exponential_backoff(base, max, 2, 1), Duration::from_millis(200));
        assert_eq!(exponential_backoff(base, max, 2, 4), Duration::from_millis(1600));
        assert_eq!(exponential_backoff(base, max, 2, 5), max);
        assert_eq!(exponential_backoff(base, max, 2, u32::MAX), max);
    }

    #[test]
    fn non_growing_multipliers_keep_the_base_delay() {
        let base = Duration::from_millis(50);
        let max = Duration::from_secs(1);
        assert_eq!(exponential_backoff(base, max, 0, 10), base);
        assert_eq!(exponential_backoff(base, max, 1, 10), base);
    }

    #[test]
    fn retry_backoff_uses_the_shared_growth_rule() {
        let policy = RetryBackoff::new(Duration::from_millis(100), Duration::from_secs(1), 2);
        assert_eq!(policy.delay_for(0), Duration::from_millis(100));
        assert_eq!(policy.delay_for(1), Duration::from_millis(200));
        assert_eq!(policy.delay_for(9), Duration::from_secs(1));
    }
}
