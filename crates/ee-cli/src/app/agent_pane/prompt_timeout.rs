//! Countdown and expiry resolution for ACP permission prompts.

use std::collections::BTreeSet;
use std::time::SystemTime;

use ee_agent_host::PermissionRequestId;
use ee_agent_protocol::{PermissionOption, PermissionOptionKind, RequestPermissionOutcome};

use super::super::prompt_timeout::{PromptTimeoutView, timeout_view};
use super::super::*;
use super::app_thread_sync::select_permission_option;
use super::state::{AgentPaneState, PermissionPrompt};
use crate::config::AgentApprovalTimeoutAction;

impl AgentPaneState {
    fn arm_permission_prompt_timers(&mut self, now: SystemTime) {
        let mut active = BTreeSet::new();
        for (session_id, queue) in &self.permissions {
            for prompt in queue {
                let key = (session_id.clone(), prompt.request_id);
                self.permission_prompt_started.entry(key.clone()).or_insert(now);
                active.insert(key);
            }
        }
        self.permission_prompt_started.retain(|key, _| active.contains(key));
    }

    fn take_queued_permission(
        &mut self,
        session_id: &str,
        request_id: PermissionRequestId,
    ) -> Option<PermissionPrompt> {
        let queue = self.permissions.get_mut(session_id)?;
        let index = queue.iter().position(|prompt| prompt.request_id == request_id)?;
        let prompt = queue.remove(index)?;
        if queue.is_empty() {
            self.permissions.remove(session_id);
        }
        Some(prompt)
    }
}

fn permission_timeout_outcome(
    options: &[PermissionOption],
    action: AgentApprovalTimeoutAction,
) -> (RequestPermissionOutcome, String) {
    let kinds: &[PermissionOptionKind] = match action {
        AgentApprovalTimeoutAction::Allow => {
            &[PermissionOptionKind::AllowOnce, PermissionOptionKind::AllowAlways]
        }
        AgentApprovalTimeoutAction::Deny => {
            &[PermissionOptionKind::RejectOnce, PermissionOptionKind::RejectAlways]
        }
    };
    let outcome = kinds.iter().find_map(|kind| select_permission_option(options, &[*kind]));
    let Some(outcome) = outcome else {
        return (RequestPermissionOutcome::Cancelled, String::from("cancelled"));
    };
    let label = match &outcome {
        RequestPermissionOutcome::Selected(selected) => options
            .iter()
            .find(|option| option.option_id == selected.option_id)
            .map(|option| option.name.clone())
            .unwrap_or_else(|| selected.option_id.0.to_string()),
        _ => String::from("cancelled"),
    };
    (outcome, label)
}

impl App {
    fn permission_timeout_action(
        &self,
        options: &[PermissionOption],
    ) -> (RequestPermissionOutcome, String) {
        permission_timeout_outcome(options, self.config.agents.approval.on_timeout)
    }

    /// Arms new ACP permission timers and resolves expired prompts across all
    /// session queues. Only requests that reached the explicit prompt path
    /// are present; policy and safeguard denials resolve before queueing.
    pub(crate) fn pump_permission_prompt_timeouts(&mut self) {
        let now = self.trust_clock.now();
        self.agents.arm_permission_prompt_timers(now);
        let approval = self.config.agents.approval.clone();
        if approval.prompt_timeout().is_none() {
            return;
        }
        let awaitable: Vec<(String, PermissionRequestId)> = self
            .agents
            .permissions
            .iter()
            .flat_map(|(session_id, queue)| {
                queue.iter().filter_map(|prompt| {
                    let started = self
                        .agents
                        .permission_prompt_started
                        .get(&(session_id.clone(), prompt.request_id))?;
                    approval
                        .prompt_expired(*started, now)
                        .then(|| (session_id.clone(), prompt.request_id))
                })
            })
            .collect();
        for (session_id, request_id) in awaitable {
            let Some(thread_index) = self.agents.thread_index(&session_id) else {
                continue;
            };
            let Some(prompt) = self.agents.take_queued_permission(&session_id, request_id) else {
                continue;
            };
            self.agents.permission_prompt_started.remove(&(session_id.clone(), request_id));
            let (outcome, label) = self.permission_timeout_action(&prompt.options);
            let host = self.agents.threads[thread_index].host.clone();
            let resolved = host.respond_permission(request_id, outcome);
            let notice = if resolved {
                format!("approval: {label} (auto after timeout)")
            } else {
                format!("approval: {label} (stale)")
            };
            if let Some(thread) = self.agents.threads.get_mut(thread_index) {
                thread.push_system(notice);
            }
            if resolved {
                self.refresh_thread_runtime_state(&session_id);
                self.backend.status_message = Some(format!("permission {label} after timeout"));
            }
        }
    }

    /// Remaining countdown for the front permission prompt of the active
    /// thread, if the prompt timeout is enabled.
    #[must_use]
    pub(crate) fn permission_prompt_timeout(
        &self,
        prompt: &PermissionPrompt,
    ) -> Option<PromptTimeoutView> {
        let started = self
            .agents
            .permission_prompt_started
            .get(&(prompt.session_id.clone(), prompt.request_id))?;
        timeout_view(Some(*started), &self.config.agents.approval, self.trust_clock.now())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn option(id: &'static str, kind: PermissionOptionKind) -> PermissionOption {
        PermissionOption::new(id, id, kind)
    }

    #[test]
    fn timeout_outcome_prefers_one_shot_allow_and_deny() {
        let options = [
            option("always", PermissionOptionKind::AllowAlways),
            option("once", PermissionOptionKind::AllowOnce),
            option("reject", PermissionOptionKind::RejectOnce),
        ];
        let (outcome, label) =
            permission_timeout_outcome(&options, AgentApprovalTimeoutAction::Allow);
        assert_eq!(
            outcome,
            RequestPermissionOutcome::Selected(ee_agent_protocol::SelectedPermissionOutcome::new(
                "once"
            ))
        );
        assert_eq!(label, "once");

        let (outcome, label) =
            permission_timeout_outcome(&options, AgentApprovalTimeoutAction::Deny);
        assert_eq!(
            outcome,
            RequestPermissionOutcome::Selected(ee_agent_protocol::SelectedPermissionOutcome::new(
                "reject"
            ))
        );
        assert_eq!(label, "reject");
    }

    #[test]
    fn timeout_outcome_cancels_when_no_allow_option_was_offered() {
        let options = [option("reject", PermissionOptionKind::RejectOnce)];
        let (outcome, label) =
            permission_timeout_outcome(&options, AgentApprovalTimeoutAction::Allow);
        assert_eq!(outcome, RequestPermissionOutcome::Cancelled);
        assert_eq!(label, "cancelled");
    }
}
