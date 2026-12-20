//! PTY terminal backend methods for [`HostProxyBackend`].
use super::*;

impl HostProxyBackend {
    pub(super) fn proxy_terminal_open(
        &self,
        request: TerminalOpenParams,
    ) -> Result<String, ProxyToolError> {
        let session_id = SessionId::new(self.scope.clone());
        match self.call(ClientRequest::ProxyTerminalOpen { session_id, request })? {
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

    pub(super) fn proxy_terminal_list(&self) -> Result<TerminalListResult, ProxyToolError> {
        let session_id = SessionId::new(self.scope.clone());
        proxy_value(self.call(ClientRequest::ProxyTerminalList { session_id })?, "terminal_list")
    }

    pub(super) fn proxy_terminal_input(
        &self,
        terminal_id: String,
        input: String,
    ) -> Result<TerminalInputResult, ProxyToolError> {
        let session_id = SessionId::new(self.scope.clone());
        proxy_value(
            self.call(ClientRequest::ProxyTerminalInput { session_id, terminal_id, input })?,
            "terminal_input",
        )
    }

    pub(super) fn proxy_terminal_resize(
        &self,
        terminal_id: String,
        cols: u16,
        rows: u16,
    ) -> Result<TerminalResizeResult, ProxyToolError> {
        let session_id = SessionId::new(self.scope.clone());
        proxy_value(
            self.call(ClientRequest::ProxyTerminalResize { session_id, terminal_id, cols, rows })?,
            "terminal_resize",
        )
    }

    pub(super) fn proxy_terminal_screen(
        &self,
        terminal_id: String,
    ) -> Result<TerminalScreenResult, ProxyToolError> {
        let session_id = SessionId::new(self.scope.clone());
        proxy_value(
            self.call(ClientRequest::ProxyTerminalScreen { session_id, terminal_id })?,
            "terminal_screen",
        )
    }

    pub(super) fn proxy_terminal_wait_activity(
        &self,
        terminal_id: String,
        timeout_ms: u64,
        after_seq: Option<u64>,
        after_revision: Option<u64>,
    ) -> Result<TerminalWaitActivityResult, ProxyToolError> {
        let session_id = SessionId::new(self.scope.clone());
        let timeout = Duration::from_millis(timeout_ms.min(5 * 60 * 1_000).saturating_add(5_000));
        match self.call_with_timeout(
            ClientRequest::ProxyTerminalWaitActivity {
                session_id,
                terminal_id,
                timeout_ms,
                after_seq,
                after_revision,
            },
            timeout,
        )? {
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
