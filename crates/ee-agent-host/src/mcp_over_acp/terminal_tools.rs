//! PTY terminal backend methods for [`HostProxyBackend`].
use super::*;

impl HostProxyBackend {
    pub(super) async fn proxy_terminal_open(
        &self,
        request: TerminalOpenParams,
    ) -> Result<String, ProxyToolError> {
        let session_id = SessionId::new(self.scope.clone());
        match self.call(ClientRequest::ProxyTerminalOpen { session_id, request }).await? {
            ClientRequestResponse::ProxyValue(serde_json::Value::String(id)) => Ok(id),
            ClientRequestResponse::ProxyValue(_) => Err(ProxyToolError {
                message: String::from("proxy terminal open returned an invalid payload"),
                is_permission_denied: false,
            }),
            _ => Err(ProxyToolError {
                message: String::from("proxy terminal open returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    pub(super) async fn proxy_terminal_list(&self) -> Result<TerminalListResult, ProxyToolError> {
        let session_id = SessionId::new(self.scope.clone());
        proxy_value(
            self.call(ClientRequest::ProxyTerminalList { session_id }).await?,
            "terminal_list",
        )
    }

    pub(super) async fn proxy_terminal_input(
        &self,
        terminal_id: String,
        input: String,
    ) -> Result<TerminalInputResult, ProxyToolError> {
        let session_id = SessionId::new(self.scope.clone());
        proxy_value(
            self.call(ClientRequest::ProxyTerminalInput { session_id, terminal_id, input }).await?,
            "terminal_input",
        )
    }

    pub(super) async fn proxy_terminal_resize(
        &self,
        terminal_id: String,
        cols: u16,
        rows: u16,
    ) -> Result<TerminalResizeResult, ProxyToolError> {
        let session_id = SessionId::new(self.scope.clone());
        proxy_value(
            self.call(ClientRequest::ProxyTerminalResize { session_id, terminal_id, cols, rows })
                .await?,
            "terminal_resize",
        )
    }

    pub(super) async fn proxy_terminal_screen(
        &self,
        terminal_id: String,
    ) -> Result<TerminalScreenResult, ProxyToolError> {
        let session_id = SessionId::new(self.scope.clone());
        proxy_value(
            self.call(ClientRequest::ProxyTerminalScreen { session_id, terminal_id }).await?,
            "terminal_screen",
        )
    }

    pub(super) async fn proxy_terminal_wait_activity(
        &self,
        terminal_id: String,
        timeout_ms: u64,
        after_seq: Option<u64>,
        after_revision: Option<u64>,
    ) -> Result<TerminalWaitActivityResult, ProxyToolError> {
        let session_id = SessionId::new(self.scope.clone());
        let timeout = Duration::from_millis(timeout_ms.min(5 * 60 * 1_000).saturating_add(5_000));
        match self
            .call_with_timeout(
                ClientRequest::ProxyTerminalWaitActivity {
                    session_id,
                    terminal_id,
                    timeout_ms,
                    after_seq,
                    after_revision,
                },
                timeout,
            )
            .await?
        {
            Some(ClientRequestResponse::ProxyValue(value)) => serde_json::from_value(value)
                .map_err(|error| ProxyToolError {
                    message: format!(
                        "proxy terminal_wait_activity returned invalid payload: {error}"
                    ),
                    is_permission_denied: false,
                }),
            Some(_) => Err(ProxyToolError {
                message: String::from(
                    "proxy terminal_wait_activity returned an unexpected response",
                ),
                is_permission_denied: false,
            }),
            None => Err(ProxyToolError {
                message: String::from("terminal activity wait timed out in the host bridge"),
                is_permission_denied: false,
            }),
        }
    }
}

impl HostProxyBackend {
    pub(super) async fn proxy_terminal_create(
        &self,
        command: String,
        args: Vec<String>,
        cwd: Option<String>,
        env: Vec<(String, String)>,
    ) -> Result<String, ProxyToolError> {
        let mut request = ee_agent_protocol::CreateTerminalRequest::new(
            SessionId::new(self.scope.clone()),
            command,
        );
        request.args = args;
        if let Some(cwd) = cwd {
            request.cwd = Some(std::path::PathBuf::from(cwd));
        }
        request.env = env
            .into_iter()
            .map(|(name, value)| ee_agent_protocol::EnvVariable::new(name, value))
            .collect();
        match self.call(ClientRequest::ProxyTerminalCreate(request)).await? {
            ClientRequestResponse::CreateTerminal(response) => {
                Ok(response.terminal_id.0.to_string())
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy terminal create returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    pub(super) async fn proxy_terminal_output(
        &self,
        terminal_id: String,
    ) -> Result<TerminalOutputResult, ProxyToolError> {
        let request = TerminalOutputRequest::new(
            SessionId::new(self.scope.clone()),
            TerminalId::new(terminal_id),
        );
        match self.call(ClientRequest::ProxyTerminalOutput(request)).await? {
            ClientRequestResponse::ProxyValue(value) => {
                serde_json::from_value(value).map_err(|error| ProxyToolError {
                    message: format!("proxy terminal output returned invalid payload: {error}"),
                    is_permission_denied: false,
                })
            }
            _ => Err(ProxyToolError {
                message: String::from("proxy terminal output returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    pub(super) async fn proxy_terminal_output_since(
        &self,
        terminal_id: String,
        since_seq: u64,
    ) -> Result<TerminalOutputResult, ProxyToolError> {
        let mut output = self.proxy_terminal_output(terminal_id).await?;
        output.chunks.retain(|chunk| chunk.sequence > since_seq);
        output.output = output.chunks.iter().map(|chunk| chunk.text.as_str()).collect();
        Ok(output)
    }

    pub(super) async fn proxy_terminal_wait(
        &self,
        terminal_id: String,
    ) -> Result<TerminalWaitResult, ProxyToolError> {
        let request = WaitForTerminalExitRequest::new(
            SessionId::new(self.scope.clone()),
            TerminalId::new(terminal_id),
        );
        match self
            .call_with_timeout(
                ClientRequest::ProxyTerminalWait(request),
                MCP_OVER_ACP_APPROVAL_TIMEOUT,
            )
            .await?
        {
            Some(ClientRequestResponse::WaitForTerminalExit(response)) => {
                let exit_status =
                    serde_json::to_value(response.exit_status).map_err(|error| ProxyToolError {
                        message: format!(
                            "proxy terminal wait returned an invalid exit status: {error}"
                        ),
                        is_permission_denied: false,
                    })?;
                Ok(TerminalWaitResult { completed: true, exit_status: Some(exit_status) })
            }
            Some(_) => Err(ProxyToolError {
                message: String::from("proxy terminal wait returned an unexpected response"),
                is_permission_denied: false,
            }),
            None => Ok(TerminalWaitResult { completed: false, exit_status: None }),
        }
    }

    pub(super) async fn proxy_terminal_wait_long(
        &self,
        terminal_id: String,
        timeout_ms: u64,
    ) -> Result<TerminalWaitResult, ProxyToolError> {
        let timeout = Duration::from_millis(timeout_ms.min(5 * 60 * 1_000));
        let request = WaitForTerminalExitRequest::new(
            SessionId::new(self.scope.clone()),
            TerminalId::new(terminal_id),
        );
        match self.call_with_timeout(ClientRequest::ProxyTerminalWait(request), timeout).await? {
            Some(ClientRequestResponse::WaitForTerminalExit(response)) => {
                let exit_status =
                    serde_json::to_value(response.exit_status).map_err(|error| ProxyToolError {
                        message: format!(
                            "proxy terminal wait returned an invalid exit status: {error}"
                        ),
                        is_permission_denied: false,
                    })?;
                Ok(TerminalWaitResult { completed: true, exit_status: Some(exit_status) })
            }
            Some(_) => Err(ProxyToolError {
                message: String::from("proxy terminal wait returned an unexpected response"),
                is_permission_denied: false,
            }),
            None => Ok(TerminalWaitResult { completed: false, exit_status: None }),
        }
    }

    pub(super) async fn proxy_terminal_kill(
        &self,
        terminal_id: String,
    ) -> Result<(), ProxyToolError> {
        let request = KillTerminalRequest::new(
            SessionId::new(self.scope.clone()),
            TerminalId::new(terminal_id),
        );
        match self.call(ClientRequest::ProxyTerminalKill(request)).await? {
            ClientRequestResponse::KillTerminal(_) => Ok(()),
            _ => Err(ProxyToolError {
                message: String::from("proxy terminal kill returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }

    pub(super) async fn proxy_terminal_release(
        &self,
        terminal_id: String,
    ) -> Result<(), ProxyToolError> {
        let request = ReleaseTerminalRequest::new(
            SessionId::new(self.scope.clone()),
            TerminalId::new(terminal_id),
        );
        match self.call(ClientRequest::ProxyTerminalRelease(request)).await? {
            ClientRequestResponse::ReleaseTerminal(_) => Ok(()),
            _ => Err(ProxyToolError {
                message: String::from("proxy terminal release returned an unexpected response"),
                is_permission_denied: false,
            }),
        }
    }
}
