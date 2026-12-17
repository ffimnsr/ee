//! Agent event batch coalescing and turn-activity state transitions.

use std::collections::HashSet;

use ee_agent_host::AgentEvent;
use ee_agent_protocol::SessionUpdate;

use super::thread_ui::ThreadUiState;

pub(super) fn state_after_turn_activity(current: ThreadUiState) -> ThreadUiState {
    match current {
        ThreadUiState::AwaitingPermission | ThreadUiState::AwaitingElicitation => current,
        _ => ThreadUiState::Running,
    }
}

/// Collapses repeated tool-call update signals for the same call within one
/// pump batch. The host already reduced their state; the UI only needs the
/// latest snapshot, so syncing a large streamed tool detail once per frame
/// instead of once per chunk avoids quadratic formatting on the UI thread.
pub(super) fn coalesce_agent_events(events: Vec<AgentEvent>) -> Vec<AgentEvent> {
    let mut seen_tools: HashSet<(String, String)> = HashSet::new();
    let mut kept = Vec::with_capacity(events.len());
    for event in events.into_iter().rev() {
        let keep =
            match &event {
                AgentEvent::SessionUpdate { session_id, update } => match update.as_ref() {
                    SessionUpdate::ToolCall(call) => seen_tools
                        .insert((session_id.0.to_string(), call.tool_call_id.0.to_string())),
                    SessionUpdate::ToolCallUpdate(update) => seen_tools
                        .insert((session_id.0.to_string(), update.tool_call_id.0.to_string())),
                    _ => true,
                },
                _ => true,
            };
        if keep {
            kept.push(event);
        }
    }
    kept.reverse();
    kept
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
