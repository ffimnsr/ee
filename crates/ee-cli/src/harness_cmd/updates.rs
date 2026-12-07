//! Harness session event collection and transcript summaries.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use ee_agent_host::AgentEvent;
use ee_agent_protocol::{ContentBlock, SessionUpdate, ToolCallStatus};
use ee_agent_remote::RemoteHost;
use ee_agent_remote::protocol::PermissionDecision;
use tokio::sync::Notify;

use super::{MAX_OUTPUT_CHARS, truncate};

#[derive(Default)]
pub(super) struct EventCollector {
    updates: Mutex<BTreeMap<String, Vec<SessionUpdate>>>,
    pub(super) done: Mutex<BTreeMap<String, String>>,
    pub(super) failed: Mutex<BTreeMap<String, String>>,
    usage: Mutex<BTreeMap<String, u64>>,
    pub(super) notify: Notify,
}

impl EventCollector {
    pub(super) fn take(&self, session: &str) -> Vec<SessionUpdate> {
        self.updates.lock().expect("updates").remove(session).unwrap_or_default()
    }

    pub(super) fn take_usage(&self, session: &str) -> Option<u64> {
        self.usage.lock().expect("usage").remove(session)
    }
}

pub(super) fn spawn_collector(
    mut events: tokio::sync::mpsc::UnboundedReceiver<AgentEvent>,
    host: RemoteHost,
    collector: Arc<EventCollector>,
) {
    // The headless handler's write/terminal/network gate and ACP permission
    // requests both broadcast through the host bus. Answer them here instead of
    // waiting for the approval timeout (300 s) with no remote client attached.
    let mut approvals = host.bus().subscribe();
    let approval_host = host.clone();
    tokio::spawn(async move {
        while let Some(frame) = approvals.receiver.recv().await {
            if frame.get("method").and_then(serde_json::Value::as_str)
                != Some(ee_agent_remote::protocol::PERMISSION_REQUEST_APPROVAL)
            {
                continue;
            }
            let Some(request_id) = frame
                .pointer("/params/requestId")
                .or_else(|| frame.pointer("/params/request_id"))
                .and_then(serde_json::Value::as_u64)
            else {
                continue;
            };
            // One-time allow: the harness run root has its own trust document,
            // and an always-allow would persist authority for later runs.
            if let Err(error) = approval_host.approvals().respond(
                request_id,
                PermissionDecision::Allow,
                None,
                "harness",
            ) {
                eprintln!("ee: warning: harness approval could not be answered: {error}");
            }
        }
    });
    tokio::spawn(async move {
        while let Some(event) = events.recv().await {
            match event {
                AgentEvent::SessionUpdate { session_id, update } => {
                    collector
                        .updates
                        .lock()
                        .expect("updates")
                        .entry(session_id.to_string())
                        .or_default()
                        .push(*update);
                }
                AgentEvent::TurnCompleted { session_id, stop_reason, metrics } => {
                    if let Some(tokens) = metrics.tokens.as_ref() {
                        collector
                            .usage
                            .lock()
                            .expect("usage")
                            .insert(session_id.to_string(), tokens.total_tokens);
                    }
                    collector
                        .done
                        .lock()
                        .expect("done")
                        .insert(session_id.to_string(), format!("{stop_reason:?}"));
                    collector.notify.notify_waiters();
                }
                AgentEvent::TurnFailed { session_id, error, .. } => {
                    collector
                        .failed
                        .lock()
                        .expect("failed")
                        .insert(session_id.to_string(), error.to_string());
                    collector.notify.notify_waiters();
                }
                AgentEvent::TurnCancelled { session_id, .. } => {
                    collector
                        .failed
                        .lock()
                        .expect("failed")
                        .insert(session_id.to_string(), String::from("turn cancelled"));
                    collector.notify.notify_waiters();
                }
                _ => {}
            }
        }
    });
}

pub(super) fn assistant_text(updates: &[SessionUpdate]) -> String {
    let mut text = String::new();
    for update in updates {
        if let SessionUpdate::AgentMessageChunk(chunk) = update
            && let ContentBlock::Text(content) = &chunk.content
        {
            text.push_str(&content.text);
        }
    }
    truncate(&text, MAX_OUTPUT_CHARS)
}

pub(super) struct ToolState {
    pub(super) name: String,
    pub(super) title: String,
    pub(super) success: bool,
}

pub(super) fn tool_states(updates: &[SessionUpdate]) -> Vec<ToolState> {
    let mut tools: BTreeMap<String, ToolState> = BTreeMap::new();
    for update in updates {
        match update {
            SessionUpdate::ToolCall(call) => {
                tools.insert(
                    call.tool_call_id.to_string(),
                    ToolState {
                        name: call.name.clone().unwrap_or_else(|| call.title.clone()),
                        title: call.title.clone(),
                        success: call.status == ToolCallStatus::Completed,
                    },
                );
            }
            SessionUpdate::ToolCallUpdate(patch) => {
                let entry =
                    tools.entry(patch.tool_call_id.to_string()).or_insert_with(|| ToolState {
                        name: patch
                            .fields
                            .name
                            .clone()
                            .or_else(|| patch.fields.title.clone())
                            .unwrap_or_else(|| String::from("tool")),
                        title: patch.fields.title.clone().unwrap_or_default(),
                        success: false,
                    });
                if let Some(name) = &patch.fields.name {
                    entry.name = name.clone();
                }
                if let Some(title) = &patch.fields.title {
                    entry.title = title.clone();
                }
                if let Some(status) = &patch.fields.status {
                    entry.success = *status == ToolCallStatus::Completed;
                }
            }
            _ => {}
        }
    }
    tools.into_values().collect()
}
