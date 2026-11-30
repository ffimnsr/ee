//! Orchestrator-side MCP transport plumbing.
//!
//! The official `rmcp` SDK is the only MCP wire implementation.  ACP-native
//! servers are adapted by [`super::acp_transport`]; stdio servers spawn a
//! child process here.  Both paths share the same client handler, lifecycle
//! (2026-07-28 only), timeout, and cancellation behavior.

use ee_agent_protocol::McpServerStdio;
use rmcp::model::{ClientCapabilities, Implementation, InitializeRequestParams, ProtocolVersion};
use rmcp::service::{ClientLifecycleMode, RoleClient, RunningService};
use rmcp::{ClientHandler, ClientServiceExt};
use serde_json::Value;
use tokio::sync::watch;

/// Minimal rmcp client handler: pins the ee identity and the 2026-07-28
/// protocol version; every other handler behavior stays at rmcp's fail-closed
/// defaults (sampling and elicitation requests are rejected).
///
/// `ee-mcp`'s `EeClientHandler` is deliberately not reused here: it is bound
/// to the CLI host's event channel and host-side elicitation round trips,
/// neither of which exist on the provider side.
#[derive(Debug, Clone, Copy)]
pub(super) struct OrchestratorClientHandler;

impl ClientHandler for OrchestratorClientHandler {
    fn get_info(&self) -> InitializeRequestParams {
        InitializeRequestParams::new(
            ClientCapabilities::default(),
            Implementation::new("ee-agent-orchestrator", env!("CARGO_PKG_VERSION")),
        )
        .with_protocol_version(ProtocolVersion::V_2026_07_28)
    }
}

/// Serves the rmcp client lifecycle (Discover, 2026-07-28 only).
pub(super) async fn serve_client<T, E, A>(
    transport: T,
) -> Result<
    RunningService<RoleClient, OrchestratorClientHandler>,
    Box<rmcp::service::ClientInitializeError>,
>
where
    T: rmcp::transport::IntoTransport<RoleClient, E, A>,
    E: std::error::Error + Send + Sync + 'static,
{
    OrchestratorClientHandler
        .serve_with_lifecycle(
            transport,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .map_err(Box::new)
}

/// Spawns the stdio MCP server child process (rmcp child-process transport).
pub(super) fn spawn_stdio(
    stdio: &McpServerStdio,
    name: &str,
) -> Result<rmcp::transport::child_process::TokioChildProcess, String> {
    use rmcp::transport::child_process::TokioChildProcess;
    use std::process::Stdio;

    let mut command = tokio::process::Command::new(&stdio.command);
    command.args(&stdio.args);
    for variable in &stdio.env {
        command.env(&variable.name, &variable.value);
    }
    if let Some(cwd) = stdio_cwd(stdio) {
        command.current_dir(cwd);
    }
    let (transport, _stderr) = TokioChildProcess::builder(command)
        .stderr(Stdio::null())
        .spawn()
        .map_err(|error| format!("cannot spawn mcp server {name:?}: {error}"))?;
    Ok(transport)
}

/// The stdio working directory carried in the `_meta.ee.cwd` extension.
pub(super) fn stdio_cwd(stdio: &McpServerStdio) -> Option<std::path::PathBuf> {
    let meta = stdio.meta.as_ref()?;
    let cwd = meta.get("ee").and_then(Value::as_object)?.get("cwd")?;
    let cwd = cwd.as_str()?;
    Some(std::path::PathBuf::from(cwd))
}

/// Cancellation helper: resolves when the watch flips to `true`.  A dropped
/// sender means no further cancellation signals can arrive; the helper then
/// waits forever (the call's own timeout still bounds the wait).
pub(super) async fn cancelled_watch(cancel: &watch::Receiver<bool>) {
    if *cancel.borrow() {
        return;
    }
    let mut cancel = cancel.clone();
    loop {
        match cancel.changed().await {
            Ok(()) => {
                if *cancel.borrow() {
                    return;
                }
            }
            Err(_) => std::future::pending::<()>().await,
        }
    }
}
