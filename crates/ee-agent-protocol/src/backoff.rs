//! Shared exponential-backoff primitive.
//!
//! Tool retries (`ee-agent-orchestrator`) and transport retries
//! (`ee-chat-completions`) use the same growth and cap rule. Keeping it in one
//! place prevents one retry path from drifting from the other.

use std::time::Duration;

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
}
