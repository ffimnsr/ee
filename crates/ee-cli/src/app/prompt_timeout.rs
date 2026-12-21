//! Shared countdown helpers for unanswered approval and permission prompts.

use std::time::{Duration, SystemTime};

use crate::config::{AgentApprovalSettings, AgentApprovalTimeoutAction};

/// Remaining countdown and the action that runs at expiry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct PromptTimeoutView {
    pub(crate) remaining: Duration,
    pub(crate) action: AgentApprovalTimeoutAction,
}

impl PromptTimeoutView {
    /// Compact countdown label rendered in the composer.
    #[must_use]
    pub(crate) fn label(self) -> String {
        let remaining_ms = self.remaining.as_millis();
        let seconds = remaining_ms.div_ceil(1000);
        let verb = match self.action {
            AgentApprovalTimeoutAction::Allow => "auto-allow",
            AgentApprovalTimeoutAction::Deny => "auto-deny",
        };
        format!("{verb} in {seconds}s")
    }
}

/// Builds the countdown view for a prompt armed at `started_at`.
pub(crate) fn timeout_view(
    started_at: Option<SystemTime>,
    config: &AgentApprovalSettings,
    now: SystemTime,
) -> Option<PromptTimeoutView> {
    let remaining = config.prompt_remaining(started_at?, now)?;
    Some(PromptTimeoutView { remaining, action: config.on_timeout })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn countdown_label_rounds_partial_seconds_up() {
        let allow = PromptTimeoutView {
            remaining: Duration::from_millis(1),
            action: AgentApprovalTimeoutAction::Allow,
        };
        assert_eq!(allow.label(), "auto-allow in 1s");
        let deny = PromptTimeoutView {
            remaining: Duration::from_secs(30),
            action: AgentApprovalTimeoutAction::Deny,
        };
        assert_eq!(deny.label(), "auto-deny in 30s");
    }

    #[test]
    fn disabled_timeout_has_no_countdown() {
        let config = AgentApprovalSettings { prompt_timeout_ms: 0, ..Default::default() };
        let now = SystemTime::UNIX_EPOCH + Duration::from_secs(10);
        assert!(timeout_view(Some(now), &config, now).is_none());
        assert!(timeout_view(None, &AgentApprovalSettings::default(), now).is_none());
    }
}
