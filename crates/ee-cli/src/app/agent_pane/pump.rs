use super::*;

pub(super) fn state_after_turn_activity(current: ThreadUiState) -> ThreadUiState {
    match current {
        ThreadUiState::AwaitingPermission | ThreadUiState::AwaitingElicitation => current,
        _ => ThreadUiState::Running,
    }
}

impl App {
    /// Drains bridge requests, host events, and asynchronous replies.
    /// Called from the main loop on every tick; safe to call from tests.
    pub(crate) fn pump_agents(&mut self) {
        let active_buffer = self.backend.active().id;
        if self.agents.trust_active_buffer.get() != Some(active_buffer) {
            self.agents.trust_active_buffer.set(Some(active_buffer));
            self.refresh_workspace_trust_context_if_changed();
        }
        // Onboarding workers must drain even when no agent host exists yet.
        self.pump_agent_setup();
        // ACP preflight decisions must be recorded before a causally later
        // bridge request is evaluated, or a configured/saved allow prompts
        // twice. `PermissionAutoResolved` has no UI state, so it is safe to
        // apply before client requests; every other event keeps the existing
        // ordering below (requests, session reply, then events).
        let mut events = {
            let Some(host) = &mut self.agents.host else {
                return;
            };
            let mut events = Vec::new();
            while let Ok(event) = host.events.try_recv() {
                events.push(event);
            }
            events
        };
        events.retain(|event| {
            if matches!(event, ee_agent_host::AgentEvent::PermissionAutoResolved { .. }) {
                self.handle_agent_event(event.clone());
                false
            } else {
                true
            }
        });
        // Client requests can causally precede host events (for example URL
        // elicitation creation before elicitation completion). Present queued
        // requests first so completion events always find their UI state.
        self.pump_bridge_requests();

        // New-session replies must register their thread before this pass
        // applies host events for that session. The host emits `ThreadCreated`
        // and can emit permission/elicitation/session-update events for a
        // session before the pane has pumped its session reply; applying those
        // events first loses state keyed by the missing thread.
        self.pump_session_reply();

        for event in events {
            self.handle_agent_event(event);
        }

        self.pump_cancel_reply();
        self.pump_thread_action_reply();
        self.pump_session_list_reply();
        self.pump_session_delete_reply();
        self.pump_auth_reply();
        self.pump_external_critic_progress();
        self.pump_external_critic_reply();
        self.pump_mcp_events();
        self.pump_mcp_replies();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn turn_activity_preserves_modal_states() {
        assert_eq!(
            state_after_turn_activity(ThreadUiState::AwaitingPermission),
            ThreadUiState::AwaitingPermission
        );
        assert_eq!(
            state_after_turn_activity(ThreadUiState::AwaitingElicitation),
            ThreadUiState::AwaitingElicitation
        );
        assert_eq!(state_after_turn_activity(ThreadUiState::Ready), ThreadUiState::Running);
    }
}
