//! Injectable policy clock.
//!
//! The evaluator itself never reads the clock — time is injected per
//! evaluation — but grant creation, store-load validation, and lifecycle
//! surfaces need a clock, and tests must never depend on wall-clock sleeps.
//! Production uses [`PolicyClock::System`]; tests use a deterministic
//! [`PolicyClock::Fake`] whose time advances only on demand.

#[cfg(test)]
use std::sync::{Arc, Mutex};
use std::time::SystemTime;
#[cfg(test)]
use std::time::{Duration, UNIX_EPOCH};

/// Injectable clock for trust-policy time reads.
#[derive(Debug, Clone)]
pub(crate) enum PolicyClock {
    /// Real wall clock (production).
    System,
    /// Deterministic fake clock for tests; advances only via [`Self::advance`].
    #[cfg(test)]
    Fake(Arc<Mutex<SystemTime>>),
}

#[allow(clippy::derivable_impls)]
impl Default for PolicyClock {
    fn default() -> Self {
        #[cfg(test)]
        {
            Self::fake_at(fixture_now())
        }
        #[cfg(not(test))]
        {
            Self::System
        }
    }
}

/// Stable test time before static trust-fixture expiry (`2026-08-08`).
///
/// Static fixtures exercise parsing and policy semantics, not wall-clock time.
/// Expiry-specific tests must inject their own `PolicyClock::fake_at` value.
#[cfg(test)]
pub(crate) fn fixture_now() -> SystemTime {
    UNIX_EPOCH + Duration::from_secs(1_786_104_000)
}

impl PolicyClock {
    /// Fake clock starting at `start` (tests).
    #[cfg(test)]
    pub(crate) fn fake_at(start: SystemTime) -> Self {
        PolicyClock::Fake(Arc::new(Mutex::new(start)))
    }

    /// Current policy time.
    pub(crate) fn now(&self) -> SystemTime {
        match self {
            PolicyClock::System => SystemTime::now(),
            #[cfg(test)]
            PolicyClock::Fake(inner) => *inner.lock().expect("fake clock poisoned"),
        }
    }

    /// Advances a fake clock by `duration`; a no-op for the system clock.
    #[cfg(test)]
    pub(crate) fn advance(&self, duration: Duration) {
        if let PolicyClock::Fake(inner) = self {
            *inner.lock().expect("fake clock poisoned") += duration;
        }
    }
}
