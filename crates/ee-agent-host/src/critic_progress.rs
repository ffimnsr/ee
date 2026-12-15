//! Privacy-safe live progress and evidence capture for ACP critic sessions.
//!
//! The watcher consumes the critic's private `AgentEvent` stream, emits bounded
//! progress updates for the TUI, and merges every observed read-only tool and
//! inspected file into the verifier allowlist without leaking critic messages
//! or sessions into root threads.

use std::path::{Path, PathBuf};

use ee_agent_orchestrator::ReportEvidence;
use ee_agent_protocol::{
    RequestPermissionOutcome, SessionId, SessionUpdate, ToolCall, ToolCallStatus, ToolCallUpdate,
    ToolKind,
};
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio::task::JoinHandle;

use crate::critic_policy::{extract_raw_input_paths, is_read_only_tool_name};
use crate::events::AgentEvent;
use crate::session::AgentThread;

/// Bounded live critic progress surfaced by the host bridge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CriticProgressEvent {
    Connecting,
    SessionReady { agent_id: String, model_id: Option<String>, mode_id: Option<String> },
    ToolActivity { title: String, kind: String, status: String },
    Thinking,
    Verifying,
}

/// Running watcher handle joined before the critic session closes.
pub(crate) struct CriticWatcher {
    stop: oneshot::Sender<()>,
    handle: JoinHandle<ReportEvidence>,
}

impl CriticWatcher {
    pub(crate) async fn finish(self) -> ReportEvidence {
        let _ = self.stop.send(());
        self.handle.await.unwrap_or_default()
    }
}

/// Spawns the private critic event watcher.
pub(crate) fn spawn_critic_watcher(
    mut events: broadcast::Receiver<AgentEvent>,
    session_id: SessionId,
    worktree_roots: Vec<PathBuf>,
    mut observed: ReportEvidence,
    progress: Option<mpsc::UnboundedSender<CriticProgressEvent>>,
    thread: Option<AgentThread>,
) -> CriticWatcher {
    let (stop, mut stop_rx) = oneshot::channel();
    let handle = tokio::spawn(async move {
        loop {
            tokio::select! {
                event = events.recv() => match event {
                    Ok(event) => record_event(&event, &session_id, &worktree_roots, &mut observed, &progress, thread.as_ref()),
                    Err(broadcast::error::RecvError::Lagged(_)) => continue,
                    Err(broadcast::error::RecvError::Closed) => break,
                },
                _ = &mut stop_rx => {
                    while let Ok(event) = events.try_recv() {
                        record_event(&event, &session_id, &worktree_roots, &mut observed, &progress, thread.as_ref());
                    }
                    break;
                }
            }
        }
        observed
    });
    CriticWatcher { stop, handle }
}

fn record_event(
    event: &AgentEvent,
    session_id: &SessionId,
    worktree_roots: &[PathBuf],
    observed: &mut ReportEvidence,
    progress: &Option<mpsc::UnboundedSender<CriticProgressEvent>>,
    thread: Option<&AgentThread>,
) {
    match event {
        AgentEvent::SessionUpdate { session_id: session, update } if session == session_id => {
            record_update(update, worktree_roots, observed, progress);
        }
        // Belt-and-suspenders: if an agent permission request ever escapes
        // preflight (for instance, zero allow options), cancel immediately so
        // the private critic session can never deadlock awaiting user UI.
        AgentEvent::PermissionRequested { session_id: session, request }
            if session == session_id =>
        {
            if let Some(thread) = thread {
                thread.respond_permission(request.request_id, RequestPermissionOutcome::Cancelled);
            }
        }
        AgentEvent::ClientRequestDispatched { session_id: Some(session), method, target }
            if session == session_id =>
        {
            if let Some(tool) = read_only_request_tool(method) {
                observed.tools.insert(tool.to_string());
            }
            if method == "fs/read_text_file"
                && let Some(path) = target
            {
                record_path(path, worktree_roots, observed);
            }
        }
        AgentEvent::ClientRequestDispatched { session_id: None, method, target } => {
            if let Some(tool) = read_only_request_tool(method) {
                observed.tools.insert(tool.to_string());
            }
            if method == "fs/read_text_file"
                && let Some(path) = target
            {
                record_path(path, worktree_roots, observed);
            }
        }
        _ => {}
    }
}

fn record_update(
    update: &SessionUpdate,
    worktree_roots: &[PathBuf],
    observed: &mut ReportEvidence,
    progress: &Option<mpsc::UnboundedSender<CriticProgressEvent>>,
) {
    match update {
        SessionUpdate::ToolCall(tool) => record_tool_call(tool, worktree_roots, observed, progress),
        SessionUpdate::ToolCallUpdate(update) => {
            record_tool_update(update, worktree_roots, observed, progress);
        }
        SessionUpdate::AgentThoughtChunk(_) => {
            send(progress, CriticProgressEvent::Thinking);
        }
        _ => {}
    }
}

fn record_tool_call(
    tool: &ToolCall,
    worktree_roots: &[PathBuf],
    observed: &mut ReportEvidence,
    progress: &Option<mpsc::UnboundedSender<CriticProgressEvent>>,
) {
    let read_only = tool_is_read_only(tool.name.as_deref(), tool.kind);
    if read_only {
        if let Some(name) = tool.name.as_deref() {
            observed.tools.insert(name.to_string());
        }
        for location in &tool.locations {
            record_path(&location.path.display().to_string(), worktree_roots, observed);
        }
        for path in extract_raw_input_paths(tool.raw_input.as_ref()) {
            record_path(&path, worktree_roots, observed);
        }
    }
    send(
        progress,
        CriticProgressEvent::ToolActivity {
            title: tool.title.clone(),
            kind: tool_kind_label(&tool.kind).to_string(),
            status: tool_status_label(tool.status).to_string(),
        },
    );
}

fn record_tool_update(
    update: &ToolCallUpdate,
    worktree_roots: &[PathBuf],
    observed: &mut ReportEvidence,
    progress: &Option<mpsc::UnboundedSender<CriticProgressEvent>>,
) {
    let kind = update.fields.kind.unwrap_or_default();
    let read_only = tool_is_read_only(update.fields.name.as_deref(), kind);
    if read_only {
        if let Some(name) = update.fields.name.as_deref() {
            observed.tools.insert(name.to_string());
        }
        for location in update.fields.locations.iter().flatten() {
            record_path(&location.path.display().to_string(), worktree_roots, observed);
        }
        for path in extract_raw_input_paths(update.fields.raw_input.as_ref()) {
            record_path(&path, worktree_roots, observed);
        }
    }
    if let Some(title) = update.fields.title.as_deref() {
        send(
            progress,
            CriticProgressEvent::ToolActivity {
                title: title.to_string(),
                kind: tool_kind_label(&kind).to_string(),
                status: update.fields.status.map_or_else(
                    || String::from("pending"),
                    |status| tool_status_label(status).to_string(),
                ),
            },
        );
    }
}

fn record_path(path: &str, worktree_roots: &[PathBuf], observed: &mut ReportEvidence) {
    let trimmed = path.trim();
    if trimmed.is_empty() {
        return;
    }
    observed.files.insert(normalize_observed_path(trimmed, worktree_roots));
}

fn normalize_observed_path(path: &str, worktree_roots: &[PathBuf]) -> String {
    let candidate = Path::new(path);
    for root in worktree_roots {
        if let Ok(relative) = candidate.strip_prefix(root) {
            return relative.to_string_lossy().replace('\\', "/");
        }
    }
    path.replace('\\', "/")
}

fn tool_is_read_only(name: Option<&str>, kind: ToolKind) -> bool {
    if matches!(kind, ToolKind::Read | ToolKind::Search | ToolKind::Think | ToolKind::Fetch) {
        return true;
    }
    name.is_some_and(is_read_only_tool_name)
}

fn read_only_request_tool(method: &str) -> Option<String> {
    if method == "fs/read_text_file" {
        return Some(String::from("read_text_file"));
    }
    let tool = method.strip_prefix("_ee/").map(|name| format!("ee_{name}"))?;
    ee_mcp::critic_read_only_tool_names(ee_mcp::ToolTransport::Acp)
        .contains(&tool.as_str())
        .then_some(tool)
}

fn tool_kind_label(kind: &ToolKind) -> &'static str {
    match kind {
        ToolKind::Read => "read",
        ToolKind::Edit => "edit",
        ToolKind::Delete => "delete",
        ToolKind::Move => "move",
        ToolKind::Search => "search",
        ToolKind::Execute => "execute",
        ToolKind::Think => "think",
        ToolKind::Fetch => "fetch",
        ToolKind::SwitchMode => "switch_mode",
        _ => "other",
    }
}

fn tool_status_label(status: ToolCallStatus) -> &'static str {
    match status {
        ToolCallStatus::Pending => "pending",
        ToolCallStatus::InProgress => "in_progress",
        ToolCallStatus::Completed => "completed",
        ToolCallStatus::Failed => "failed",
        _ => "other",
    }
}

fn send(progress: &Option<mpsc::UnboundedSender<CriticProgressEvent>>, event: CriticProgressEvent) {
    if let Some(progress) = progress {
        let _ = progress.send(event);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ee_agent_protocol::{ToolCallLocation, ToolCallUpdateFields};

    #[test]
    fn read_only_tools_and_paths_are_captured_from_tool_calls() {
        let mut observed = ReportEvidence::default();
        let roots = vec![PathBuf::from("/work")];
        let tool = ToolCall::new("call-1", "Reading src/lib.rs")
            .name("read_file")
            .kind(ToolKind::Read)
            .locations(vec![ToolCallLocation::new("/work/src/lib.rs")]);
        record_tool_call(&tool, &roots, &mut observed, &None);
        assert!(observed.tools.contains("read_file"));
        assert!(observed.files.contains("src/lib.rs"));
    }

    #[test]
    fn write_tool_calls_never_enter_the_allowlist() {
        let mut observed = ReportEvidence::default();
        let tool = ToolCall::new("call-2", "Writing").name("write_file").kind(ToolKind::Edit);
        record_tool_call(&tool, &[], &mut observed, &None);
        assert!(observed.tools.is_empty());
        assert!(observed.files.is_empty());
    }

    #[test]
    fn tool_updates_capture_locations_and_status() {
        let mut observed = ReportEvidence::default();
        let update = ToolCallUpdate::new(
            "call-3",
            ToolCallUpdateFields::default()
                .name("grep")
                .kind(ToolKind::Search)
                .status(ToolCallStatus::Completed)
                .locations(vec![ToolCallLocation::new("/work/src/main.rs")]),
        );
        record_tool_update(&update, &[PathBuf::from("/work")], &mut observed, &None);
        assert!(observed.tools.contains("grep"));
        assert!(observed.files.contains("src/main.rs"));
    }

    #[test]
    fn native_capitalized_read_tools_and_raw_input_paths_enter_allowlist_but_writes_do_not() {
        let mut observed = ReportEvidence::default();
        let roots = vec![PathBuf::from("/work")];
        let read_tool = ToolCall::new("call-4", "Read")
            .name("Read")
            .kind(ToolKind::Other)
            .raw_input(serde_json::json!({ "file_path": "/work/src/auth.rs" }));
        record_tool_call(&read_tool, &roots, &mut observed, &None);
        assert!(observed.tools.contains("Read"));
        assert!(observed.files.contains("src/auth.rs"));

        let write_tool = ToolCall::new("call-5", "Edit")
            .name("Edit")
            .kind(ToolKind::Edit)
            .locations(vec![ToolCallLocation::new("/work/src/secret.rs")])
            .raw_input(serde_json::json!({ "file_path": "/work/src/secret.rs" }));
        record_tool_call(&write_tool, &roots, &mut observed, &None);
        assert!(!observed.tools.contains("Edit"));
        assert!(!observed.files.contains("src/secret.rs"));
    }
}
