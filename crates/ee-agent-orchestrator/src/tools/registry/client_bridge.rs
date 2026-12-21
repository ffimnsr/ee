//! Native client-bridge tools.

use std::path::PathBuf;

use ee_agent_acp_server::ClientBridge;
use ee_agent_protocol::approval_meta::mark_classifier_auto_approved;
use ee_agent_protocol::{
    CreateElicitationRequest, CreateTerminalRequest, ElicitationFormMode, ElicitationMode,
    ElicitationSchema, ElicitationScope, ElicitationSessionScope, KillTerminalRequest,
    ReadTextFileRequest, ReleaseTerminalRequest, SessionId, TerminalOutputRequest,
    WaitForTerminalExitRequest, WriteTextFileRequest,
};
use tokio::sync::watch;

use crate::tools::definition::{
    TerminalWaitLimits, ToolCallContext, ToolDefinition, ToolFuture, ToolResult,
};

use super::{
    ServerTool, bridge_error, optional_string_arg, string_arg, terminal_arg, terminal_wait_timeout,
};

/// Which framework `ClientBridge` method a built-in tool wraps.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BridgeCall {
    ReadTextFile,
    WriteTextFile,
    CreateTerminal,
    TerminalOutput,
    WaitForTerminalExit,
    KillTerminal,
    ReleaseTerminal,
    CreateElicitation,
}

/// A built-in tool performing editor/client operations through the
/// framework's [`ClientBridge`].
#[derive(Clone)]
pub(crate) struct ClientBridgeTool {
    session_id: SessionId,
    call: BridgeCall,
    definition: ToolDefinition,
}

impl ClientBridgeTool {
    pub(super) fn new(
        call: BridgeCall,
        session_id: &SessionId,
        definition: ToolDefinition,
    ) -> Self {
        Self { session_id: session_id.clone(), call, definition }
    }

    pub(crate) async fn run(
        call: BridgeCall,
        session_id: SessionId,
        arguments: serde_json::Value,
        client: &ClientBridge,
        terminal_wait: TerminalWaitLimits,
        auto_approved: bool,
    ) -> Result<ToolResult, ToolResult> {
        let outcome = match call {
            BridgeCall::ReadTextFile => {
                let path = string_arg(&arguments, "path")?;
                let response = client
                    .read_text_file(ReadTextFileRequest::new(session_id, PathBuf::from(path)))
                    .await;
                match response {
                    Ok(response) => ToolResult::success(response.content),
                    Err(error) => bridge_error(error),
                }
            }
            BridgeCall::WriteTextFile => {
                let path = string_arg(&arguments, "path")?;
                let content = string_arg(&arguments, "content")?;
                let mut request =
                    WriteTextFileRequest::new(session_id, PathBuf::from(path), content);
                if auto_approved {
                    request.meta = Some(mark_classifier_auto_approved(request.meta.take()));
                }
                let response = client.write_text_file(request).await;
                match response {
                    Ok(_) => ToolResult::success("file written"),
                    Err(error) => bridge_error(error),
                }
            }
            BridgeCall::CreateTerminal => {
                let command = string_arg(&arguments, "command")?;
                let mut request = CreateTerminalRequest::new(session_id, command);
                if auto_approved {
                    request.meta = Some(mark_classifier_auto_approved(request.meta.take()));
                }
                if let Some(cwd) = optional_string_arg(&arguments, "cwd") {
                    request = request.cwd(PathBuf::from(cwd));
                }
                match client.create_terminal(request).await {
                    Ok(response) => {
                        let terminal_id = response.terminal_id.0.as_ref();
                        ToolResult::success_structured(
                            format!("terminal created: {terminal_id}"),
                            serde_json::json!({ "terminal_id": terminal_id }),
                        )
                    }
                    Err(error) => bridge_error(error),
                }
            }
            BridgeCall::TerminalOutput => {
                let terminal_id = terminal_arg(&arguments)?;
                match client
                    .terminal_output(TerminalOutputRequest::new(session_id, terminal_id))
                    .await
                {
                    Ok(response) => ToolResult::success_structured(
                        response.output.clone(),
                        serde_json::json!({ "output": response.output, "truncated": response.truncated }),
                    ),
                    Err(error) => bridge_error(error),
                }
            }
            BridgeCall::WaitForTerminalExit => {
                let terminal_id = terminal_arg(&arguments)?;
                let timeout = terminal_wait_timeout(&arguments, terminal_wait)?;
                let wait = client.wait_for_terminal_exit(WaitForTerminalExitRequest::new(
                    session_id.clone(),
                    terminal_id.clone(),
                ));
                tokio::pin!(wait);

                tokio::select! {
                    response = &mut wait => match response {
                        Ok(response) => ToolResult::success_structured(
                            "terminal exited",
                            serde_json::to_value(response.exit_status)
                                .unwrap_or_else(|_| serde_json::json!(null)),
                        ),
                        Err(error) => bridge_error(error),
                    },
                    () = tokio::time::sleep(timeout) => {
                        let timeout_ms = timeout.as_millis() as u64;
                        if let Err(error) = client
                            .kill_terminal(KillTerminalRequest::new(session_id.clone(), terminal_id.clone()))
                            .await
                        {
                            // ACP release also kills a still-running terminal. Attempt it even
                            // when the explicit kill failed so timeout cleanup cannot leak work.
                            let _ = client
                                .release_terminal(ReleaseTerminalRequest::new(session_id, terminal_id))
                                .await;
                            return Ok(bridge_error(error));
                        }

                        let output = client
                            .terminal_output(TerminalOutputRequest::new(session_id.clone(), terminal_id.clone()))
                            .await;
                        let released = client
                            .release_terminal(ReleaseTerminalRequest::new(session_id, terminal_id))
                            .await;

                        match (output, released) {
                            (Ok(output), Ok(_)) => ToolResult::success_structured(
                                format!("terminal timed out after {timeout_ms}ms and was terminated"),
                                serde_json::json!({
                                    "timed_out": true,
                                    "timeout_ms": timeout_ms,
                                    "output": output.output,
                                    "truncated": output.truncated,
                                    "exit_status": output.exit_status,
                                    "released": true,
                                }),
                            ),
                            (Err(error), _) => bridge_error(error),
                            (_, Err(error)) => bridge_error(error),
                        }
                    }
                }
            }
            BridgeCall::KillTerminal => {
                let terminal_id = terminal_arg(&arguments)?;
                let response =
                    client.kill_terminal(KillTerminalRequest::new(session_id, terminal_id)).await;
                match response {
                    Ok(_) => ToolResult::success("terminal killed"),
                    Err(error) => bridge_error(error),
                }
            }
            BridgeCall::ReleaseTerminal => {
                let terminal_id = terminal_arg(&arguments)?;
                let response = client
                    .release_terminal(ReleaseTerminalRequest::new(session_id, terminal_id))
                    .await;
                match response {
                    Ok(_) => ToolResult::success("terminal released"),
                    Err(error) => bridge_error(error),
                }
            }
            BridgeCall::CreateElicitation => {
                let message = string_arg(&arguments, "message")?;
                let scope = ElicitationScope::Session(ElicitationSessionScope::new(session_id));
                let mode = ElicitationMode::Form(ElicitationFormMode::new(
                    scope,
                    ElicitationSchema::new(),
                ));
                let response =
                    client.create_elicitation(CreateElicitationRequest::new(mode, message)).await;
                match response {
                    Ok(_) => ToolResult::success("elicitation created"),
                    Err(error) => bridge_error(error),
                }
            }
        };
        Ok(outcome)
    }
}

impl ServerTool for ClientBridgeTool {
    fn definition(&self) -> ToolDefinition {
        self.definition.clone()
    }

    fn execute(
        &self,
        arguments: serde_json::Value,
        client: ClientBridge,
        _cancel: watch::Receiver<bool>,
        context: ToolCallContext,
    ) -> ToolFuture<ToolResult> {
        let call = self.call;
        let session_id = self.session_id.clone();
        Box::pin(async move {
            Self::run(
                call,
                session_id,
                arguments,
                &client,
                context.terminal_wait,
                context.auto_approved,
            )
            .await
            .unwrap_or_else(|result| result)
        })
    }
}
