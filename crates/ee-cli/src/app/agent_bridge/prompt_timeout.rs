//! Countdown and expiry resolution for queued bridge approval prompts.

use std::time::SystemTime;

use super::super::prompt_timeout::{PromptTimeoutView, timeout_view};
use super::super::*;
use super::approval::ApprovalChoice;
use super::prompt::ApprovalPrompt;
use crate::config::AgentApprovalTimeoutAction;

impl App {
    fn arm_bridge_prompt_timers(&mut self, now: SystemTime) {
        for prompt in &mut self.agents.approvals {
            if prompt.started_at.is_none() {
                prompt.started_at = Some(now);
            }
        }
    }

    fn bridge_timeout_action(
        prompt: &ApprovalPrompt,
        configured: AgentApprovalTimeoutAction,
    ) -> AgentApprovalTimeoutAction {
        if prompt.confirming_deny { AgentApprovalTimeoutAction::Deny } else { configured }
    }

    /// Arms new bridge approval timers and resolves expired prompts across
    /// every session queue. Prompts only reach this queue after policy and
    /// safeguard evaluation, so hard denials never expire through here.
    pub(crate) fn pump_bridge_prompt_timeouts(&mut self) {
        let now = self.trust_clock.now();
        self.arm_bridge_prompt_timers(now);
        let approval = self.config.agents.approval.clone();
        if approval.prompt_timeout().is_none() {
            return;
        }
        while let Some(index) = self.agents.approvals.iter().position(|prompt| {
            prompt.started_at.is_some_and(|started| approval.prompt_expired(started, now))
        }) {
            let Some(prompt) = self.agents.approvals.remove(index) else {
                break;
            };
            let action = Self::bridge_timeout_action(&prompt, approval.on_timeout);
            let (choice, label) = match action {
                AgentApprovalTimeoutAction::Allow => (ApprovalChoice::AllowOnce, "auto-allowed"),
                AgentApprovalTimeoutAction::Deny => (ApprovalChoice::DenyOnce, "auto-denied"),
            };
            if let Some(thread_index) = prompt.thread_index
                && let Some(thread) = self.agents.threads.get_mut(thread_index)
            {
                thread.push_system(format!("approval: {label} after timeout"));
            }
            self.backend.status_message = Some(format!("approval {label} after timeout"));
            self.resolve_approval(prompt, choice);
        }
    }

    /// Remaining countdown for the queued bridge approval prompt, if enabled.
    #[must_use]
    pub(crate) fn approval_prompt_timeout(
        &self,
        prompt: &ApprovalPrompt,
    ) -> Option<PromptTimeoutView> {
        let mut view =
            timeout_view(prompt.started_at, &self.config.agents.approval, self.trust_clock.now())?;
        view.action = Self::bridge_timeout_action(prompt, view.action);
        Some(view)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn confirming_deny_overrides_timeout_action() {
        let (reply, _receiver) = tokio::sync::oneshot::channel();
        let mut prompt = ApprovalPrompt::workspace_memory_management(
            super::super::approval::WorkspaceMemoryApprovalOperation::Clear,
            String::from("all"),
            super::super::approval::WorkspaceMemoryApprovalTarget::Clear,
            reply,
        );
        assert!(!prompt.confirming_deny);
        assert_eq!(
            App::bridge_timeout_action(&prompt, AgentApprovalTimeoutAction::Allow),
            AgentApprovalTimeoutAction::Allow
        );
        prompt.confirming_deny = true;
        assert_eq!(
            App::bridge_timeout_action(&prompt, AgentApprovalTimeoutAction::Allow),
            AgentApprovalTimeoutAction::Deny
        );
    }
}
