use super::*;

pub(super) use super::event_batch::state_after_turn_activity;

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
        const MAX_AGENT_EVENTS_PER_TICK: usize = 256;
        let (early_events, events) = {
            let Some(host) = &mut self.agents.host else {
                return;
            };
            let mut early = Vec::new();
            let mut events = Vec::new();
            let mut drained = 0usize;
            while drained < MAX_AGENT_EVENTS_PER_TICK {
                let Ok(event) = host.events.try_recv() else {
                    break;
                };
                drained += 1;
                if matches!(event, ee_agent_host::AgentEvent::PermissionAutoResolved { .. }) {
                    early.push(event);
                } else {
                    events.push(event);
                }
            }
            (early, events)
        };
        for event in early_events {
            self.handle_agent_event(event);
        }
        // New-session replies must register their thread before bridge
        // requests or host events for that session. The host can emit an
        // ACP-native MCP proxy call immediately after `session/new`, and those
        // requests resolve terminal ownership against registered threads; a
        // request pumped first fails closed with `terminal_not_owned`. Host
        // events also include `ThreadCreated` and permission/elicitation/
        // session-update events that lose state keyed by a missing thread.
        // New-session replies must register their thread before bridge
        // requests or host events for that session. The host can emit an
        // ACP-native MCP proxy call immediately after `session/new`, and those
        // requests resolve terminal ownership against registered threads; a
        // request pumped first fails closed with `terminal_not_owned`. Host
        // events also include `ThreadCreated` and permission/elicitation/
        // session-update events that lose state keyed by a missing thread.
        self.pump_session_reply();

        // Client requests can causally precede host events (for example URL
        // elicitation creation before elicitation completion). Present queued
        // requests before events so completion events always find their UI state.
        self.pump_bridge_requests();

        for event in super::event_batch::coalesce_agent_events(events) {
            self.handle_agent_event(event);
        }

        self.agents_prune_settled_pending_steers();
        self.pump_cancel_reply();
        self.pump_thread_action_reply();
        self.pump_turn_changes();
        self.pump_terminal_attach();
        self.pump_session_list_reply();
        self.pump_session_delete_reply();
        self.pump_session_mcp_refreshes();
        self.pump_auth_reply();
        self.pump_external_critic_progress();
        self.pump_external_critic_reply();
        self.pump_mcp_events();
        self.pump_mcp_replies();
        self.pump_pending_proxy_ops();
        self.pump_permission_prompt_timeouts();
        self.pump_bridge_prompt_timeouts();
    }
}
