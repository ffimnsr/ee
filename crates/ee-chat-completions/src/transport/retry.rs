//! The shared retry boundary for buffered and streaming attempts.

use std::future::Future;
use std::time::Instant;

use ee_agent_acp_server::ProviderError;

use crate::profile::RetryPolicy;
use crate::wire::{
    StreamDelta, is_retryable, is_timeout, is_unreachable, retry_after_of, retry_delay,
    unreachable_delay,
};

use super::{DeltaSink, StreamAttempt};

/// Shared allowance state for buffered and streaming attempts.
#[derive(Default)]
struct RetryState {
    retries: u32,
    timeouts: u32,
    unreachable_since: Option<Instant>,
}

impl RetryState {
    /// Returns the delay before the next attempt, or `None` when the failure
    /// is permanent or the policy budget is exhausted.
    fn next_delay(
        &mut self,
        policy: &RetryPolicy,
        error: &ProviderError,
    ) -> Option<std::time::Duration> {
        if !is_retryable(error) {
            return None;
        }
        let unreachable = is_unreachable(error);
        if unreachable {
            // Unreachable failures do not spend the general allowance; an
            // outage usually outlasts it and every attempt fails before
            // reaching the provider.
            let since = *self.unreachable_since.get_or_insert_with(Instant::now);
            if since.elapsed() >= policy.unreachable_window {
                return None;
            }
            Some(unreachable_delay(policy, self.retries))
        } else {
            if self.retries >= policy.max_attempts {
                return None;
            }
            if is_timeout(error) {
                self.timeouts += 1;
                if self.timeouts > policy.max_timeout_retries {
                    return None;
                }
            }
            self.retries += 1;
            Some(retry_delay(policy, self.retries.saturating_sub(1), retry_after_of(error)))
        }
    }
}

/// Runs a buffered attempt under a retry policy.
///
/// Only rate-limited and transient failures are retried, and only while the
/// attempt budget lasts; every other failure returns immediately.
///
/// # Errors
///
/// Returns the last failure when the budget is exhausted.
pub async fn with_buffered_retry<T, F, Fut>(
    policy: &RetryPolicy,
    mut attempt: F,
) -> Result<T, ProviderError>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, ProviderError>>,
{
    let mut state = RetryState::default();
    loop {
        match attempt().await {
            Ok(value) => return Ok(value),
            Err(error) => {
                let Some(delay) = state.next_delay(policy, &error) else {
                    return Err(error);
                };
                tokio::time::sleep(delay).await;
            }
        }
    }
}

/// Runs a streaming attempt under a retry policy.
///
/// A retry happens only when no delta reached `sink` yet: once streamed output
/// exists, repeating the request would duplicate it, so the failure surfaces
/// instead. This is the "no retry after first output" rule.
///
/// # Errors
///
/// Returns the last failure when the budget is exhausted.
pub async fn with_stream_retry<T>(
    policy: &RetryPolicy,
    sink: DeltaSink<'_>,
    attempt: &mut dyn StreamAttempt<T>,
) -> Result<T, ProviderError> {
    let mut state = RetryState::default();
    loop {
        let mut started = false;
        let result = {
            let mut forward = |delta: StreamDelta| {
                started = true;
                (*sink)(delta)
            };
            attempt.run(&mut forward).await
        };
        // Once streamed output exists, repeating the request would duplicate it,
        // so the failure surfaces instead.
        let error = match result {
            Ok(value) => return Ok(value),
            Err(error) if started => return Err(error),
            Err(error) => error,
        };
        let Some(delay) = state.next_delay(policy, &error) else {
            return Err(error);
        };
        tokio::time::sleep(delay).await;
    }
}
