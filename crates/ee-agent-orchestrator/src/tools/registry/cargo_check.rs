//! Built-in `cargo_check` validation tool.

use std::path::Path;

use ee_agent_acp_server::ClientBridge;
use ee_agent_protocol::approval_meta::mark_classifier_auto_approved;
use ee_agent_protocol::{
    CreateTerminalRequest, KillTerminalRequest, ReleaseTerminalRequest, SessionId,
    TerminalOutputRequest, WaitForTerminalExitRequest,
};
use tokio::sync::watch;

use crate::tools::definition::{
    SideEffectClass, ToolCallContext, ToolDefinition, ToolErrorKind, ToolFuture, ToolResult,
};

use super::{ServerTool, bridge_error, optional_string_arg};

/// Fixed validation command routed through the existing approved terminal
/// lifecycle. The command is code-owned; callers cannot replace its argv.
#[derive(Clone)]
pub(super) struct CargoCheckTool {
    pub(super) session_id: SessionId,
}

impl ServerTool for CargoCheckTool {
    fn definition(&self) -> ToolDefinition {
        ToolDefinition::new("cargo_check", "Runs focused cargo check through editor terminal")
            .side_effect_class(SideEffectClass::Execute)
            .classifier_eligible()
            .input_schema(serde_json::json!({
                "type": "object",
                "properties": { "path": { "type": "string" } },
                "required": [],
            }))
    }

    fn execute(
        &self,
        arguments: serde_json::Value,
        client: ClientBridge,
        cancel: watch::Receiver<bool>,
        context: ToolCallContext,
    ) -> ToolFuture<ToolResult> {
        let session_id = self.session_id.clone();
        let wait_timeout = context.terminal_wait.default;
        let auto_approved = context.auto_approved;
        Box::pin(async move {
            if *cancel.borrow() {
                return ToolResult::failure(ToolErrorKind::Cancelled, "validation cancelled");
            }
            let mut request = CreateTerminalRequest::new(session_id.clone(), "cargo check --quiet");
            if auto_approved {
                request.meta = Some(mark_classifier_auto_approved(request.meta.take()));
            }
            if let Some(path) = optional_string_arg(&arguments, "path")
                && let Some(parent) =
                    Path::new(&path).parent().filter(|parent| parent.is_absolute())
            {
                request = request.cwd(parent.to_path_buf());
            }
            let terminal = match client.create_terminal(request).await {
                Ok(response) => response.terminal_id,
                Err(error) => return bridge_error(error),
            };
            let wait = client.wait_for_terminal_exit(WaitForTerminalExitRequest::new(
                session_id.clone(),
                terminal.clone(),
            ));
            let mut cancel_wait = cancel.clone();
            let waited = tokio::select! {
                result = tokio::time::timeout(wait_timeout, wait) => result,
                changed = cancel_wait.changed() => {
                    let _ = changed;
                    let _ = client.kill_terminal(KillTerminalRequest::new(session_id.clone(), terminal.clone())).await;
                    let _ = client.release_terminal(ReleaseTerminalRequest::new(session_id, terminal)).await;
                    return ToolResult::failure(ToolErrorKind::Cancelled, "validation cancelled");
                }
            };
            let wait = match waited {
                Ok(Ok(response)) => response,
                Ok(Err(error)) => return bridge_error(error),
                Err(_) => {
                    let _ = client
                        .kill_terminal(KillTerminalRequest::new(
                            session_id.clone(),
                            terminal.clone(),
                        ))
                        .await;
                    let _ = client
                        .release_terminal(ReleaseTerminalRequest::new(session_id, terminal))
                        .await;
                    return ToolResult::failure(ToolErrorKind::Timeout, "cargo check timed out");
                }
            };
            let output = client
                .terminal_output(TerminalOutputRequest::new(session_id.clone(), terminal.clone()))
                .await;
            let _ =
                client.release_terminal(ReleaseTerminalRequest::new(session_id, terminal)).await;
            let output = match output {
                Ok(output) => output,
                Err(error) => return bridge_error(error),
            };
            let exit_code = serde_json::to_value(wait.exit_status)
                .ok()
                .and_then(|value| {
                    value
                        .get("exitCode")
                        .or_else(|| value.get("exit_code"))
                        .and_then(serde_json::Value::as_u64)
                })
                .and_then(|code| i32::try_from(code).ok());
            if exit_code == Some(0) {
                ToolResult::success_structured(
                    "cargo check passed",
                    serde_json::json!({
                        "exit_status": exit_code,
                        "output": output.output,
                        "truncated": output.truncated,
                    }),
                )
            } else {
                ToolResult::failure(
                    ToolErrorKind::CommandFailed,
                    format!(
                        "cargo check failed (exit: {}): {}",
                        exit_code.map_or_else(|| "unknown".into(), |code| code.to_string()),
                        output.output
                    ),
                )
            }
        })
    }
}
