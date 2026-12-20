//! Background terminal job registry.
//!
//! Terminals created through the client bridge keep running after
//! `create_terminal` returns. This registry records those jobs, projects their
//! status into the runtime snapshot, and polls the bridge at each model-step
//! boundary so an exited job surfaces a bounded system notice without the
//! model blocking on `wait_for_terminal_exit`.

use std::collections::BTreeMap;
use std::fmt;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

use ee_agent_acp_server::ClientBridge;
use ee_agent_protocol::{
    KillTerminalRequest, ReleaseTerminalRequest, SessionId, TerminalId, TerminalOutputRequest,
};
use serde_json::Value;
use tokio::sync::{Notify, watch};

use crate::mcp::McpSessionManager;

/// Maximum bytes of terminal output retained in one completion notice.
pub const BACKGROUND_JOB_TAIL_BYTES: usize = 2_000;
/// Maximum characters of a background subagent description in the runtime
/// snapshot.
pub const BACKGROUND_SUBAGENT_DESCRIPTION_CHARS: usize = 200;

/// Lifecycle state of one background terminal job.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BackgroundJobStatus {
    /// Command is still running.
    Running,
    /// Command exited; the code is unknown when the host reported only a signal.
    Exited {
        /// Process exit code, when the host reported one.
        exit_code: Option<u32>,
    },
    /// Job was killed by session cancellation or `/discard`.
    Terminated,
}

/// Which transport owns polling and cleanup for one background job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackgroundJobSource {
    /// Native ACP v1 client-bridge terminal methods.
    ClientBridge,
    /// ee MCP proxy terminal tools executed through the session manager.
    McpProxy,
}

/// Whether the job is one-shot command mode or a persistent PTY session.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BackgroundJobKind {
    /// One-shot command terminal.
    Command,
    /// Persistent interactive PTY session.
    Session,
}

/// One background terminal job owned by the runtime.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BackgroundJob {
    /// Host terminal id.
    pub terminal_id: String,
    /// Command line the model requested.
    pub command: String,
    /// Current lifecycle state.
    pub status: BackgroundJobStatus,
    /// Bounded tail of captured output, filled on exit.
    pub tail: String,
    /// Whether the model was already told the job exited.
    pub noticed: bool,
    source: BackgroundJobSource,
    kind: BackgroundJobKind,
}

impl BackgroundJob {
    fn new(
        terminal_id: impl Into<String>,
        command: impl Into<String>,
        source: BackgroundJobSource,
        kind: BackgroundJobKind,
    ) -> Self {
        Self {
            terminal_id: terminal_id.into(),
            command: command.into(),
            status: BackgroundJobStatus::Running,
            tail: String::new(),
            noticed: false,
            source,
            kind,
        }
    }

    fn status_line(&self) -> String {
        match self.status {
            BackgroundJobStatus::Running => String::from("running"),
            BackgroundJobStatus::Exited { exit_code: Some(code) } => format!("exited ({code})"),
            BackgroundJobStatus::Exited { exit_code: None } => String::from("exited (unknown)"),
            BackgroundJobStatus::Terminated => String::from("terminated"),
        }
    }
}

/// Lifecycle state of one background subagent job.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BackgroundSubagentStatus {
    /// Child is still running (or waiting for a concurrency permit).
    Running,
    /// Child completed and produced a handoff summary.
    Completed,
    /// Child failed.
    Failed,
    /// Child was cancelled by request or session control.
    Cancelled,
    /// Session cancellation marked the job terminated before it reported.
    Terminated,
}

impl BackgroundSubagentStatus {
    fn status_line(self) -> &'static str {
        match self {
            Self::Running => "running",
            Self::Completed => "completed",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Terminated => "terminated",
        }
    }
}

/// One detached delegate job tracked by the parent session.
#[derive(Debug)]
pub struct BackgroundSubagentJob {
    /// Stable background job id returned to the model immediately.
    pub job_id: String,
    /// Delegated role name.
    pub role: String,
    /// Bounded delegated prompt/description.
    pub description: String,
    /// Current lifecycle state.
    pub status: BackgroundSubagentStatus,
    /// Internal child id once the child reported.
    pub child_id: Option<String>,
    /// Bounded completion summary, when reported.
    pub summary: Option<String>,
    /// Bounded structured handoff JSON from a completed child.
    pub handoff_json: Option<String>,
    /// Whether the model was already told the job settled.
    pub noticed: bool,
    cancel: watch::Sender<bool>,
}

impl BackgroundSubagentJob {
    fn status_line(&self) -> String {
        let mut line = format!("{} {} [{}]", self.job_id, self.role, self.status.status_line());
        if let Some(child_id) = &self.child_id {
            line.push_str(&format!(" child={child_id}"));
        }
        line.push_str(&format!(": {}", self.description));
        line
    }
}

/// Weak handle to the session MCP manager used to poll MCP-created jobs.
struct McpTerminalSource(Weak<McpSessionManager>);

impl fmt::Debug for McpTerminalSource {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter.debug_struct("McpTerminalSource").field("live", &self.0.strong_count()).finish()
    }
}

/// Shared per-runtime background terminal job registry.
#[derive(Debug, Default)]
pub struct BackgroundJobRegistry {
    jobs: Mutex<BTreeMap<String, BackgroundJob>>,
    subagents: Mutex<BTreeMap<String, BackgroundSubagentJob>>,
    next_subagent: AtomicU64,
    changed: Notify,
    mcp_terminal_source: Mutex<Option<McpTerminalSource>>,
}

impl BackgroundJobRegistry {
    /// Creates an empty registry.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Attaches the session's current MCP manager so MCP-created terminal
    /// jobs can be polled and cleaned up through the MCP proxy tools. Held as
    /// a weak reference; a replaced or closed manager simply disables polling
    /// until the next prompt attaches a live manager.
    pub(crate) fn attach_mcp_manager(&self, manager: &Arc<McpSessionManager>) {
        *self.mcp_terminal_source.lock().expect("background jobs poisoned") =
            Some(McpTerminalSource(Arc::downgrade(manager)));
    }

    fn mcp_manager(&self) -> Option<Arc<McpSessionManager>> {
        self.mcp_terminal_source
            .lock()
            .expect("background jobs poisoned")
            .as_ref()
            .and_then(|source| source.0.upgrade())
    }

    /// Registers one detached delegate and returns its job id plus the
    /// cancellation receiver the child observes.
    pub fn register_subagent(
        &self,
        role: impl Into<String>,
        description: impl Into<String>,
    ) -> (String, watch::Receiver<bool>) {
        let sequence = self.next_subagent.fetch_add(1, Ordering::Relaxed) + 1;
        let job_id = format!("delegate-{sequence}");
        let (cancel, cancel_rx) = watch::channel(false);
        self.subagents.lock().expect("background jobs poisoned").insert(
            job_id.clone(),
            BackgroundSubagentJob {
                job_id: job_id.clone(),
                role: role.into(),
                description: truncate_chars(
                    description.into(),
                    BACKGROUND_SUBAGENT_DESCRIPTION_CHARS,
                ),
                status: BackgroundSubagentStatus::Running,
                child_id: None,
                summary: None,
                handoff_json: None,
                noticed: false,
                cancel,
            },
        );
        (job_id, cancel_rx)
    }

    /// Records a detached delegate's terminal result.
    ///
    /// A job already marked terminated by session control stays terminated so
    /// a late report cannot resurrect it.
    pub fn finish_subagent(
        &self,
        job_id: &str,
        status: BackgroundSubagentStatus,
        child_id: Option<String>,
        summary: Option<String>,
        handoff_json: Option<String>,
    ) {
        {
            let mut subagents = self.subagents.lock().expect("background jobs poisoned");
            let Some(job) = subagents.get_mut(job_id) else { return };
            if job.status == BackgroundSubagentStatus::Terminated {
                return;
            }
            job.status = status;
            job.child_id = child_id;
            job.summary = summary.map(|summary| truncate_chars(summary, BACKGROUND_JOB_TAIL_BYTES));
            job.handoff_json = handoff_json
                .filter(|json| json.len() <= crate::subagent_handoff::MAX_SUBAGENT_HANDOFF_BYTES);
        }
        self.changed.notify_one();
    }

    /// Whether any detached delegate is still running.
    #[must_use]
    pub fn has_running_subagents(&self) -> bool {
        self.subagents
            .lock()
            .expect("background jobs poisoned")
            .values()
            .any(|job| job.status == BackgroundSubagentStatus::Running)
    }

    /// Waits until a background job reports a terminal state.
    pub async fn wait_for_change(&self) {
        self.changed.notified().await;
    }

    /// Marks every running delegate terminated and signals its child.
    pub fn cancel_subagents(&self) {
        let mut subagents = self.subagents.lock().expect("background jobs poisoned");
        for job in subagents.values_mut() {
            if job.status == BackgroundSubagentStatus::Running {
                let _ = job.cancel.send(true);
                job.status = BackgroundSubagentStatus::Terminated;
            }
        }
    }

    /// Collects and marks settled delegate notices for the model.
    pub fn take_subagent_notices(&self) -> Vec<String> {
        let mut subagents = self.subagents.lock().expect("background jobs poisoned");
        let mut notices = Vec::new();
        for job in subagents.values_mut() {
            if job.noticed || job.status == BackgroundSubagentStatus::Running {
                continue;
            }
            job.noticed = true;
            let mut notice = format!(
                "[background delegate {}] {} {}.",
                job.status.status_line(),
                job.job_id,
                job.role
            );
            if let Some(child_id) = &job.child_id {
                notice.push_str(&format!(" Child id: {child_id}."));
            }
            if let Some(handoff) = &job.handoff_json
                && !handoff.trim().is_empty()
            {
                notice.push_str("\nHandoff:\n");
                notice.push_str(handoff.trim_end());
            } else if let Some(summary) = &job.summary
                && !summary.trim().is_empty()
            {
                notice.push_str("\nSummary:\n");
                notice.push_str(summary.trim_end());
            }
            notices.push(notice);
        }
        notices
    }

    /// Records a terminal as a background job. Re-registering the same
    /// terminal id keeps the first command and state.
    pub fn register(&self, terminal_id: impl Into<String>, command: impl Into<String>) {
        self.register_with(
            terminal_id,
            command,
            BackgroundJobSource::ClientBridge,
            BackgroundJobKind::Command,
        );
    }

    /// Records an MCP-created one-shot command terminal as a background job.
    pub(crate) fn register_mcp_terminal(
        &self,
        terminal_id: impl Into<String>,
        command: impl Into<String>,
    ) {
        self.register_with(
            terminal_id,
            command,
            BackgroundJobSource::McpProxy,
            BackgroundJobKind::Command,
        );
    }

    /// Records an MCP-created persistent PTY session as a background job.
    pub(crate) fn register_mcp_session(
        &self,
        terminal_id: impl Into<String>,
        command: impl Into<String>,
    ) {
        self.register_with(
            terminal_id,
            command,
            BackgroundJobSource::McpProxy,
            BackgroundJobKind::Session,
        );
    }

    fn register_with(
        &self,
        terminal_id: impl Into<String>,
        command: impl Into<String>,
        source: BackgroundJobSource,
        kind: BackgroundJobKind,
    ) {
        let terminal_id = terminal_id.into();
        let command = command.into();
        let mut jobs = self.jobs.lock().expect("background jobs poisoned");
        jobs.entry(terminal_id)
            .or_insert_with_key(|id| BackgroundJob::new(id.clone(), command, source, kind));
    }

    /// Removes a job because the model waited on it in the foreground; the
    /// wait result already carries the exit status and output tail.
    pub fn note_foreground_wait(&self, terminal_id: &str) {
        self.jobs.lock().expect("background jobs poisoned").remove(terminal_id);
    }

    /// Removes a job after an explicit kill or release.
    pub(crate) fn note_terminal_closed(&self, terminal_id: &str) {
        self.jobs.lock().expect("background jobs poisoned").remove(terminal_id);
    }

    /// Whether any job is currently tracked.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.jobs.lock().expect("background jobs poisoned").is_empty()
            && self.subagents.lock().expect("background jobs poisoned").is_empty()
    }

    /// Drops all tracked jobs without touching the host terminals.
    pub fn clear(&self) {
        self.jobs.lock().expect("background jobs poisoned").clear();
        self.subagents.lock().expect("background jobs poisoned").clear();
    }

    /// Renders the deterministic `BACKGROUND_JOBS` runtime-context section.
    /// Returns `None` when no job is tracked so an idle session does not pay
    /// for an empty section.
    #[must_use]
    pub fn snapshot_text(&self) -> Option<String> {
        let jobs = self.jobs.lock().expect("background jobs poisoned");
        let subagents = self.subagents.lock().expect("background jobs poisoned");
        if jobs.is_empty() && subagents.is_empty() {
            return None;
        }
        let mut text = String::from(
            "Background jobs. Exit/completion notices also arrive as system reminders between steps.",
        );
        for job in jobs.values() {
            text.push_str(&format!(
                "\n- terminal {} [{}]: {}",
                job.terminal_id,
                job.status_line(),
                job.command
            ));
        }
        for job in subagents.values() {
            text.push_str(&format!("\n- subagent {}", job.status_line()));
        }
        Some(text)
    }

    /// Polls every running job once and returns model-visible notices for jobs
    /// that exited since the previous poll.
    ///
    /// A bridge failure is treated as "still running": the host may not expose
    /// output for a terminal that is still live, and a transient transport
    /// error must not fabricate an exit.
    pub async fn poll(&self, client: &ClientBridge, session_id: &SessionId) -> Vec<String> {
        let mut notices = self.take_subagent_notices();
        let running: Vec<(String, String, BackgroundJobSource)> = {
            let jobs = self.jobs.lock().expect("background jobs poisoned");
            jobs.values()
                .filter(|job| job.status == BackgroundJobStatus::Running)
                .map(|job| (job.terminal_id.clone(), job.command.clone(), job.source))
                .collect()
        };
        if running.is_empty() {
            return notices;
        }
        let manager = self.mcp_manager();
        for (terminal_id, command, source) in running {
            let Some((exit_code, output)) =
                probe_terminal(client, session_id, manager.as_ref(), source, &terminal_id).await
            else {
                continue;
            };
            let tail = tail_bytes(&output);
            let mut jobs = self.jobs.lock().expect("background jobs poisoned");
            let Some(job) = jobs.get_mut(&terminal_id) else {
                continue;
            };
            job.status = BackgroundJobStatus::Exited { exit_code };
            job.tail = tail;
            if job.noticed {
                continue;
            }
            job.noticed = true;
            let code = exit_code.map_or_else(|| String::from("unknown"), |code| code.to_string());
            let mut notice = format!(
                "[background job exited] terminal {terminal_id} ({command}) exited with code {code}."
            );
            if !job.tail.trim().is_empty() {
                notice.push_str("\nOutput tail:\n");
                notice.push_str(job.tail.trim_end());
            }
            notices.push(notice);
        }
        notices
    }

    /// Kills and releases every running job, then clears the registry.
    ///
    /// Used on `session/cancel` and `/discard` so no background child outlives
    /// its session.
    pub async fn terminate_all(&self, client: &ClientBridge, session_id: &SessionId) {
        self.cancel_subagents();
        let targets: Vec<(String, BackgroundJobSource)> = {
            let jobs = self.jobs.lock().expect("background jobs poisoned");
            jobs.values()
                .filter(|job| {
                    job.status == BackgroundJobStatus::Running
                        || (job.kind == BackgroundJobKind::Session
                            && job.status != BackgroundJobStatus::Terminated)
                })
                .map(|job| (job.terminal_id.clone(), job.source))
                .collect()
        };
        let manager = self.mcp_manager();
        for (terminal_id, source) in targets {
            match source {
                BackgroundJobSource::ClientBridge => {
                    let terminal = TerminalId::new(terminal_id);
                    let _ = client
                        .kill_terminal(KillTerminalRequest::new(
                            session_id.clone(),
                            terminal.clone(),
                        ))
                        .await;
                    let _ = client
                        .release_terminal(ReleaseTerminalRequest::new(session_id.clone(), terminal))
                        .await;
                }
                BackgroundJobSource::McpProxy => {
                    if let Some(manager) = manager.as_ref() {
                        let arguments = serde_json::json!({ "terminal_id": terminal_id });
                        let _ = manager.call_tool("ee_terminal_kill", arguments.clone()).await;
                        let _ = manager.call_tool("ee_terminal_release", arguments).await;
                    } else {
                        let terminal = TerminalId::new(terminal_id);
                        let _ = client
                            .kill_terminal(KillTerminalRequest::new(
                                session_id.clone(),
                                terminal.clone(),
                            ))
                            .await;
                        let _ = client
                            .release_terminal(ReleaseTerminalRequest::new(
                                session_id.clone(),
                                terminal,
                            ))
                            .await;
                    }
                }
            }
        }
        self.clear();
    }
}

/// Shared handle used by the runtime, loop engine, and tool executor.
pub type SharedBackgroundJobs = Arc<BackgroundJobRegistry>;

/// Probes one running job through its owning transport. Returns the exit code
/// (or `None` when the host reported a signal/unknown code) and output only
/// once the process has exited; transport or bridge errors stay "running".
async fn probe_terminal(
    client: &ClientBridge,
    session_id: &SessionId,
    manager: Option<&Arc<McpSessionManager>>,
    source: BackgroundJobSource,
    terminal_id: &str,
) -> Option<(Option<u32>, String)> {
    match source {
        BackgroundJobSource::ClientBridge => {
            let response = client
                .terminal_output(TerminalOutputRequest::new(
                    session_id.clone(),
                    TerminalId::new(terminal_id.to_owned()),
                ))
                .await
                .ok()?;
            let exit_status = response.exit_status.as_ref()?;
            Some((exit_status.exit_code, response.output))
        }
        BackgroundJobSource::McpProxy => {
            let manager = manager?;
            let result = manager
                .call_tool("ee_terminal_output", serde_json::json!({ "terminal_id": terminal_id }))
                .await;
            if !result.success {
                return None;
            }
            let payload = result.structured_output.as_ref()?;
            mcp_terminal_exit(payload)
        }
    }
}

fn mcp_terminal_exit(payload: &Value) -> Option<(Option<u32>, String)> {
    let status = payload.get("exitStatus").or_else(|| payload.get("exit_status"))?;
    if status.is_null() {
        return None;
    }
    let exit_code = status
        .get("exitCode")
        .or_else(|| status.get("exit_code"))
        .and_then(Value::as_u64)
        .and_then(|code| u32::try_from(code).ok());
    let output = payload.get("output").and_then(Value::as_str).unwrap_or_default().to_owned();
    Some((exit_code, output))
}

fn tail_bytes(text: &str) -> String {
    if text.len() <= BACKGROUND_JOB_TAIL_BYTES {
        return text.to_string();
    }
    let mut start = text.len() - BACKGROUND_JOB_TAIL_BYTES;
    while !text.is_char_boundary(start) {
        start += 1;
    }
    text[start..].to_string()
}

fn truncate_chars(value: String, limit: usize) -> String {
    if value.chars().count() <= limit {
        return value;
    }
    let mut truncated: String = value.chars().take(limit).collect();
    truncated.push('…');
    truncated
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    #[test]
    fn empty_registry_emits_no_section() {
        let registry = BackgroundJobRegistry::new();
        assert!(registry.snapshot_text().is_none());
        assert!(registry.is_empty());
    }

    #[test]
    fn snapshot_is_sorted_and_reports_exit_status() {
        let registry = BackgroundJobRegistry::new();
        registry.register("term-b", "cargo test");
        registry.register("term-a", "cargo build");
        registry.note_foreground_wait("term-b");
        assert_eq!(
            registry.snapshot_text().as_deref(),
            Some(
                "Background jobs. Exit/completion notices also arrive as system reminders between steps.\n- terminal term-a [running]: cargo build"
            )
        );
    }

    #[test]
    fn tail_truncates_at_char_boundaries() {
        let text = "é".repeat(BACKGROUND_JOB_TAIL_BYTES);
        let tail = tail_bytes(&text);
        assert!(tail.len() <= BACKGROUND_JOB_TAIL_BYTES);
        assert!(tail.chars().all(|ch| ch == 'é'));
    }

    #[test]
    fn foreground_wait_removes_the_job() {
        let registry = BackgroundJobRegistry::new();
        registry.register("term-1", "cargo build");
        registry.note_foreground_wait("term-1");
        assert!(registry.is_empty());
    }

    #[test]
    fn mcp_terminal_exit_requires_non_null_status_and_preserves_tail() {
        assert_eq!(
            mcp_terminal_exit(&serde_json::json!({ "output": "tail", "exitStatus": null })),
            None
        );
        assert_eq!(
            mcp_terminal_exit(&serde_json::json!({
                "output": "done",
                "exitStatus": { "exitCode": 0 }
            })),
            Some((Some(0), String::from("done")))
        );
        assert_eq!(
            mcp_terminal_exit(&serde_json::json!({
                "output": "signal",
                "exitStatus": { "exitCode": null, "signal": "9" }
            })),
            Some((None, String::from("signal")))
        );
    }

    #[tokio::test]
    async fn poll_exits_native_job_and_emits_notice_once() {
        use ee_agent_acp_server::server::OutboundEvent;
        use ee_agent_protocol::{RawJsonRpcMessage, RawJsonRpcParams, Response, SessionId};

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let bridge = ClientBridge::new_for_test(Duration::from_secs(5), tx);
        let registry = Arc::new(BackgroundJobRegistry::new());
        registry.register("term-1", "cargo build");
        let poll_registry = Arc::clone(&registry);
        let poll_bridge = bridge.clone();
        let task =
            tokio::spawn(
                async move { poll_registry.poll(&poll_bridge, &SessionId::new("s-1")).await },
            );
        let OutboundEvent::ClientRequest { frame } =
            rx.recv().await.expect("outbound poll request")
        else {
            panic!("expected client request");
        };
        let RawJsonRpcMessage::Request(request) = frame else {
            panic!("expected request frame");
        };
        assert_eq!(request.method.as_ref(), "terminal/output");
        let params = match request.params.clone() {
            Some(RawJsonRpcParams::Object(map)) => Value::Object(map),
            other => panic!("unexpected params: {other:?}"),
        };
        assert_eq!(params["terminalId"], serde_json::json!("term-1"));
        bridge.handle_response(Response::Result {
            id: request.id,
            result: serde_json::json!({
                "output": "finished output",
                "truncated": false,
                "exitStatus": { "exitCode": 0 },
            }),
        });
        let notices = task.await.expect("poll joins");
        assert_eq!(notices.len(), 1);
        assert!(notices[0].contains("exited with code 0"), "{notices:?}");
        assert!(notices[0].contains("finished output"), "{notices:?}");
        assert!(registry.poll(&bridge, &SessionId::new("s-1")).await.is_empty());
    }
}
