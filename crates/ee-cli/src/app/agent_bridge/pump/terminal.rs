//! Terminal bridge pump handlers extracted from `pump.rs`.

use ee_agent_host::{AgentError, ClientRequestResponse, ClientRequestResult};
use ee_agent_protocol::{
    CreateTerminalRequest, EnvVariable, KillTerminalRequest, ReleaseTerminalRequest, SessionId,
    TerminalId, TerminalOutputRequest, WaitForTerminalExitRequest,
};
use tokio::sync::oneshot;

use crate::app::App;
use crate::app::agent_bridge::ApprovalPrompt;
use crate::app::agent_bridge::terminal::{
    self, TerminalCompletion, TerminalOutputStream, TerminalOwner,
};
use crate::app::agents_mcp::ProxyRoute;

impl App {
    /// Handles one direct ACP `terminal/create` bridge request.
    pub(super) fn handle_terminal_create_message(
        &mut self,
        request: CreateTerminalRequest,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        // Validate shell-interpolated names before the approval is
        // rendered or queued: an invalid name would execute shell
        // syntax ahead of the visible command line.
        if let Err(error) = terminal::validate_terminal_env(&request) {
            self.backend.status_message = Some(error.to_string());
            let _ = reply.send(Err(error));
            return;
        }
        let thread = self.session_thread(&request.session_id);
        let agent_id = thread
            .and_then(|index| self.agents.threads.get(index))
            .map(|thread| thread.agent_id.clone());
        // Normalize after request validation and before approval
        // queue insertion: only validated invocations may offer
        // persistent command trust (Phase 2).
        let always_allowed = self.terminal_trust_invocation(&request).is_some();
        let classifier_auto = self.classifier_auto_approval(
            agent_id.as_deref(),
            request.session_id.0.as_ref(),
            request.meta.as_ref(),
        );
        self.request_bridge_approval(
            ApprovalPrompt::terminal(
                thread,
                agent_id,
                &request.session_id,
                &request,
                reply,
                always_allowed,
            )
            .with_classifier_auto(classifier_auto),
        );
    }

    /// Handles one completed terminal notification for evidence collection.
    pub(super) fn handle_terminal_completed(&mut self, completion: TerminalCompletion) {
        self.record_terminal_validation(completion);
    }

    /// Handles one MCP proxy `ee_terminal_create` call.
    pub(super) fn handle_proxy_terminal_create(
        &mut self,
        request: CreateTerminalRequest,
        route: ProxyRoute,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        // Run env-name validation before any approval prompt: an invalid
        // or reserved name must never reach shell interpolation.
        if let Err(error) = terminal::validate_terminal_env(&request) {
            self.backend.status_message = Some(error.to_string());
            let _ = reply.send(Err(error));
            return;
        }
        let scope = request.session_id.0.to_string();
        let owner = match self.resolve_proxy_terminal_owner(&scope) {
            Ok(owner) => owner,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        let mut request = request;
        let owner_session = SessionId::new(owner.session_id.clone());
        request.session_id = owner_session.clone();
        let always_allowed = self.command_invocation_for_request(&request).is_ok();
        let mcp = self.mcp_invocation_for_tool("ee_terminal_create", serde_json::json!({}), route);
        let thread_index = self.session_thread_by_id(&owner.session_id);
        let prompt = ApprovalPrompt::terminal(
            thread_index,
            Some(owner.agent_id),
            &owner_session,
            &request,
            reply,
            always_allowed,
        )
        .with_mcp(mcp)
        .with_proxy_scope(scope);
        self.request_bridge_approval(prompt);
    }

    /// Handles one MCP proxy `ee_terminal_output` call.
    pub(super) fn handle_proxy_terminal_output(
        &mut self,
        session_id: String,
        terminal_id: String,
        since: Option<u64>,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        let owner = match self.resolve_proxy_terminal_owner_for_terminal(&session_id, &terminal_id)
        {
            Ok(owner) => owner,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        if let Err(error) = self.agents.terminals.ensure_owner(&terminal_id, &owner) {
            let _ = reply.send(Err(error));
            return;
        }
        let request = ee_agent_protocol::TerminalOutputRequest::new(
            SessionId::new(owner.session_id),
            TerminalId::new(terminal_id),
        );
        let result = self.agents.terminals.output_snapshot(&request).map(|snapshot| {
            ClientRequestResponse::ProxyValue(proxy_terminal_output_value(snapshot, since))
        });
        let _ = reply.send(result);
    }

    /// Handles one MCP proxy `ee_terminal_wait`/`ee_terminal_wait_long` call.
    pub(super) fn handle_proxy_terminal_wait(
        &mut self,
        session_id: String,
        terminal_id: String,
        timeout_ms: Option<u64>,
        route: ProxyRoute,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        let owner = match self.resolve_proxy_terminal_owner_for_terminal(&session_id, &terminal_id)
        {
            Ok(owner) => owner,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        if let Err(error) = self.agents.terminals.ensure_owner(&terminal_id, &owner) {
            let _ = reply.send(Err(error));
            return;
        }
        let completion_session = owner.session_id.clone();
        let completion_terminal = terminal_id.clone();
        let request = WaitForTerminalExitRequest::new(
            SessionId::new(owner.session_id),
            TerminalId::new(terminal_id),
        );
        let wait_request = request.clone();
        let wait_terminals = self.agents.terminals.clone();
        let terminals = self.agents.terminals.clone();
        let bridge_tx = self.agents.bridge_tx.clone();
        let notify_completion = route == ProxyRoute::AcpNative;
        spawn_terminal_task("ee-terminal-wait", move || {
            let outcome = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(runtime) => runtime.block_on(async move {
                    if let Some(timeout_ms) = timeout_ms {
                        match tokio::time::timeout(
                            std::time::Duration::from_millis(timeout_ms.max(1)),
                            wait_terminals.wait_for_exit(&wait_request),
                        )
                        .await
                        {
                            Ok(result) => result.map(ClientRequestResponse::WaitForTerminalExit),
                            Err(_) => Err(AgentError::HandlerError(format!(
                                "terminal wait timed out after {timeout_ms}ms"
                            ))),
                        }
                    } else {
                        wait_terminals
                            .wait_for_exit(&wait_request)
                            .await
                            .map(ClientRequestResponse::WaitForTerminalExit)
                    }
                }),
                Err(error) => {
                    Err(AgentError::HandlerError(format!("terminal wait runtime failed: {error}")))
                }
            };
            if outcome.is_ok() && notify_completion {
                let completion_request = WaitForTerminalExitRequest::new(
                    SessionId::new(completion_session),
                    TerminalId::new(completion_terminal),
                );
                if let Ok(completion) = terminals.completion(&completion_request) {
                    let _ = bridge_tx.send(
                        crate::app::agent_bridge::bridge_ui::BridgeUiMessage::TerminalCompleted {
                            completion,
                        },
                    );
                }
            }
            let _ = reply.send(outcome);
        });
    }

    /// Handles one MCP proxy `ee_terminal_kill` call.
    pub(super) fn handle_proxy_terminal_kill(
        &mut self,
        session_id: String,
        terminal_id: String,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        let owner = match self.resolve_proxy_terminal_owner_for_terminal(&session_id, &terminal_id)
        {
            Ok(owner) => owner,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        if let Err(error) = self.agents.terminals.ensure_owner(&terminal_id, &owner) {
            let _ = reply.send(Err(error));
            return;
        }
        let request = KillTerminalRequest::new(
            SessionId::new(owner.session_id),
            TerminalId::new(terminal_id),
        );
        let result = self.agents.terminals.kill(&request).map(ClientRequestResponse::KillTerminal);
        let _ = reply.send(result);
    }

    /// Handles one MCP proxy `ee_terminal_release` call.
    pub(super) fn handle_proxy_terminal_release(
        &mut self,
        session_id: String,
        terminal_id: String,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        let owner = match self.resolve_proxy_terminal_owner_for_terminal(&session_id, &terminal_id)
        {
            Ok(owner) => owner,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        if let Err(error) = self.agents.terminals.ensure_owner(&terminal_id, &owner) {
            let _ = reply.send(Err(error));
            return;
        }
        let request = ReleaseTerminalRequest::new(
            SessionId::new(owner.session_id),
            TerminalId::new(terminal_id),
        );
        let result =
            self.agents.terminals.release(&request).map(ClientRequestResponse::ReleaseTerminal);
        let _ = reply.send(result);
    }

    /// Handles one MCP proxy `ee_terminal_open` call through the terminal
    /// approval/trust pipeline; the PTY session is spawned only after that
    /// pipeline resolves.
    pub(super) fn handle_proxy_terminal_open(
        &mut self,
        session_id: String,
        request: ee_mcp::TerminalOpenParams,
        route: ProxyRoute,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        if let Err(error) = validate_terminal_open_params(&request) {
            self.backend.status_message = Some(error.to_string());
            let _ = reply.send(Err(error));
            return;
        }
        let owner = match self.resolve_proxy_terminal_owner(&session_id) {
            Ok(owner) => owner,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        if !self.trusted_mode_allows(&owner.session_id) {
            let _ = reply.send(Err(AgentError::PermissionDenied {
                reason: String::from("terminal open denied in read-only mode"),
            }));
            return;
        }
        let default_shell = request.command.is_none();
        let session = SessionId::new(owner.session_id.clone());
        let resolved_command = request
            .command
            .clone()
            .unwrap_or_else(|| terminal::resolve_pty_shell(std::env::var("SHELL").ok().as_deref()));
        let mut trust_request = CreateTerminalRequest::new(session.clone(), resolved_command);
        trust_request.args = request.args.clone();
        trust_request.cwd = request.cwd.as_ref().map(std::path::PathBuf::from);
        trust_request.env = request
            .env
            .iter()
            .map(|(name, value)| EnvVariable::new(name.clone(), value.clone()))
            .collect();
        let thread_index = self.session_thread_by_id(&owner.session_id);
        let always_allowed = self.command_invocation_for_request(&trust_request).is_ok();
        let mcp = self.mcp_invocation_for_tool("ee_terminal_open", serde_json::json!({}), route);
        let pty = crate::app::agent_bridge::prompt::PtyApprovalOptions {
            cols: request.cols,
            rows: request.rows,
            name: request.name,
            default_shell,
        };
        let agent_id = Some(owner.agent_id);
        let prompt = ApprovalPrompt::terminal_open(
            thread_index,
            agent_id,
            &session,
            &trust_request,
            pty,
            reply,
            always_allowed,
        )
        .with_mcp(mcp)
        .with_proxy_scope(session_id);
        self.request_bridge_approval(prompt);
    }

    /// Handles one MCP proxy `ee_terminal_list` call.
    pub(super) fn handle_proxy_terminal_list(
        &mut self,
        session_id: String,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        let owner = match self.resolve_proxy_terminal_owner(&session_id) {
            Ok(owner) => owner,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        let summaries = self.agents.terminals.list_owned(&owner, 0);
        let truncated = summaries.len() > ee_mcp::MAX_TERMINAL_LIST_RESULTS;
        let terminals = summaries
            .into_iter()
            .take(ee_mcp::MAX_TERMINAL_LIST_RESULTS)
            .map(terminal_summary_dto)
            .collect::<Result<Vec<_>, AgentError>>()
            .and_then(|terminals| {
                serde_json::to_value(ee_mcp::TerminalListResult { terminals, truncated }).map_err(
                    |error| {
                        AgentError::HandlerError(format!(
                            "terminal list serialization failed: {error}"
                        ))
                    },
                )
            });
        let _ = reply.send(terminals.map(ClientRequestResponse::ProxyValue));
    }

    /// Handles one MCP proxy `ee_terminal_input` call. The owning approved
    /// PTY session authorizes input; read-only modes deny it.
    pub(super) fn handle_proxy_terminal_input(
        &mut self,
        session_id: String,
        terminal_id: String,
        input: String,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        let owner = match self.resolve_proxy_terminal_owner_for_terminal(&session_id, &terminal_id)
        {
            Ok(owner) => owner,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        if let Err(error) = validate_terminal_id(&terminal_id) {
            let _ = reply.send(Err(error));
            return;
        }
        if let Err(error) = self.agents.terminals.ensure_owner(&terminal_id, &owner) {
            let _ = reply.send(Err(error));
            return;
        }
        if !self.trusted_mode_allows(&owner.session_id) {
            let _ = reply.send(Err(AgentError::PermissionDenied {
                reason: String::from("terminal input denied in read-only mode"),
            }));
            return;
        }
        let request = terminal::TerminalInputRequest {
            session_id: SessionId::new(owner.session_id),
            terminal_id: terminal_id.clone(),
            bytes: input.into_bytes(),
        };
        let result = self.agents.terminals.input(&request).and_then(|result| {
            serde_json::to_value(ee_mcp::TerminalInputResult {
                terminal_id,
                bytes_written: result.bytes_written as u64,
            })
            .map(ClientRequestResponse::ProxyValue)
            .map_err(|error| {
                AgentError::HandlerError(format!("terminal input serialization failed: {error}"))
            })
        });
        let _ = reply.send(result);
    }

    /// Handles one MCP proxy `ee_terminal_resize` call. No additional prompt is
    /// issued after the owning PTY session was approved; read-only modes deny it.
    pub(super) fn handle_proxy_terminal_resize(
        &mut self,
        session_id: String,
        terminal_id: String,
        cols: u16,
        rows: u16,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        let owner = match self.resolve_proxy_terminal_owner_for_terminal(&session_id, &terminal_id)
        {
            Ok(owner) => owner,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        if let Err(error) = validate_terminal_id(&terminal_id) {
            let _ = reply.send(Err(error));
            return;
        }
        if !(terminal::MIN_PTY_COLS..=terminal::MAX_PTY_COLS).contains(&cols)
            || !(terminal::MIN_PTY_ROWS..=terminal::MAX_PTY_ROWS).contains(&rows)
        {
            let _ = reply.send(Err(AgentError::invalid_params(format!(
                "terminal resize must be {}..={} cols and {}..={} rows",
                terminal::MIN_PTY_COLS,
                terminal::MAX_PTY_COLS,
                terminal::MIN_PTY_ROWS,
                terminal::MAX_PTY_ROWS
            ))));
            return;
        }
        if let Err(error) = self.agents.terminals.ensure_owner(&terminal_id, &owner) {
            let _ = reply.send(Err(error));
            return;
        }
        if !self.trusted_mode_allows(&owner.session_id) {
            let _ = reply.send(Err(AgentError::PermissionDenied {
                reason: String::from("terminal resize denied in read-only mode"),
            }));
            return;
        }
        let request = terminal::TerminalResizeRequest {
            session_id: SessionId::new(owner.session_id),
            terminal_id: terminal_id.clone(),
            cols,
            rows,
        };
        let result = self.agents.terminals.resize(&request).and_then(|result| {
            serde_json::to_value(ee_mcp::TerminalResizeResult {
                terminal_id,
                cols: result.cols,
                rows: result.rows,
                revision: result.revision,
            })
            .map(ClientRequestResponse::ProxyValue)
            .map_err(|error| {
                AgentError::HandlerError(format!("terminal resize serialization failed: {error}"))
            })
        });
        let _ = reply.send(result);
    }

    /// Handles one MCP proxy `ee_terminal_screen` call.
    pub(super) fn handle_proxy_terminal_screen(
        &mut self,
        session_id: String,
        terminal_id: String,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        let owner = match self.resolve_proxy_terminal_owner_for_terminal(&session_id, &terminal_id)
        {
            Ok(owner) => owner,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        if let Err(error) = validate_terminal_id(&terminal_id) {
            let _ = reply.send(Err(error));
            return;
        }
        if let Err(error) = self.agents.terminals.ensure_owner(&terminal_id, &owner) {
            let _ = reply.send(Err(error));
            return;
        }
        let request = terminal::TerminalScreenRequest {
            session_id: SessionId::new(owner.session_id),
            terminal_id,
        };
        let result = self.agents.terminals.screen(&request).and_then(|result| {
            let exit_status =
                result.exit_status.map(serde_json::to_value).transpose().map_err(|error| {
                    AgentError::HandlerError(format!(
                        "terminal screen exit status serialization failed: {error}"
                    ))
                })?;
            serde_json::to_value(ee_mcp::TerminalScreenResult {
                text: result.text,
                cols: result.cols,
                rows: result.rows,
                cursor_row: result.cursor_row,
                cursor_col: result.cursor_col,
                alternate_screen: result.alternate_screen,
                revision: result.revision,
                output_revision: result.output_revision,
                running: result.running,
                exit_status,
            })
            .map(ClientRequestResponse::ProxyValue)
            .map_err(|error| {
                AgentError::HandlerError(format!("terminal screen serialization failed: {error}"))
            })
        });
        let _ = reply.send(result);
    }

    /// Handles one MCP proxy `ee_terminal_wait_activity` call.
    pub(super) fn handle_proxy_terminal_wait_activity(
        &mut self,
        session_id: String,
        terminal_id: String,
        timeout_ms: u64,
        after_seq: Option<u64>,
        after_revision: Option<u64>,
        reply: oneshot::Sender<ClientRequestResult>,
    ) {
        let owner = match self.resolve_proxy_terminal_owner_for_terminal(&session_id, &terminal_id)
        {
            Ok(owner) => owner,
            Err(error) => {
                let _ = reply.send(Err(error));
                return;
            }
        };
        if let Err(error) = validate_terminal_id(&terminal_id) {
            let _ = reply.send(Err(error));
            return;
        }
        if !(1..=terminal::MAX_WAIT_ACTIVITY_TIMEOUT_MS).contains(&timeout_ms) {
            let _ = reply.send(Err(AgentError::invalid_params(format!(
                "terminal wait timeout_ms must be 1..={}",
                terminal::MAX_WAIT_ACTIVITY_TIMEOUT_MS
            ))));
            return;
        }
        if let Err(error) = self.agents.terminals.ensure_owner(&terminal_id, &owner) {
            let _ = reply.send(Err(error));
            return;
        }
        let session = SessionId::new(owner.session_id.clone());
        let output_session_id = owner.session_id;
        let baseline_seq = match after_seq {
            Some(seq) => seq,
            None => match self.agents.terminals.output_snapshot(&TerminalOutputRequest::new(
                session.clone(),
                TerminalId::new(terminal_id.clone()),
            )) {
                Ok(snapshot) => snapshot.output_revision,
                Err(error) => {
                    let _ = reply.send(Err(error));
                    return;
                }
            },
        };
        let wait_request = terminal::TerminalWaitActivityRequest {
            session_id: session,
            terminal_id: terminal_id.clone(),
            timeout_ms,
            after_output_sequence: Some(baseline_seq),
            after_screen_revision: after_revision,
        };
        let output_terminal = terminal_id;
        let terminals = self.agents.terminals.clone();
        spawn_terminal_task("ee-terminal-wait-activity", move || {
            let output_request = || {
                TerminalOutputRequest::new(
                    SessionId::new(output_session_id.clone()),
                    TerminalId::new(output_terminal.clone()),
                )
            };
            let outcome = match tokio::runtime::Builder::new_current_thread().enable_all().build() {
                Ok(runtime) => runtime.block_on(async move {
                    let result = terminals.wait_activity(&wait_request).await?;
                    let snapshot = terminals.output_since(&output_request(), baseline_seq)?;
                    let chunks = snapshot
                        .chunks
                        .into_iter()
                        .map(|chunk| ee_mcp::TerminalOutputChunk {
                            sequence: chunk.sequence,
                            stream: match chunk.stream {
                                TerminalOutputStream::Stdout => String::from("stdout"),
                                TerminalOutputStream::Stderr => String::from("stderr"),
                            },
                            text: chunk.text,
                        })
                        .collect();
                    let exit_status =
                        result.exit_status.map(serde_json::to_value).transpose().map_err(
                            |error| {
                                AgentError::HandlerError(format!(
                                    "terminal activity exit status serialization failed: {error}"
                                ))
                            },
                        )?;
                    serde_json::to_value(ee_mcp::TerminalWaitActivityResult {
                        activity: result.activity.as_str().to_string(),
                        output_sequence: result.output_sequence,
                        screen_revision: result.screen_revision,
                        chunks,
                        output: snapshot.combined_output,
                        output_truncated: snapshot.truncated,
                        running: result.running,
                        exit_status,
                        elapsed_ms: result.elapsed_ms,
                    })
                    .map(ClientRequestResponse::ProxyValue)
                    .map_err(|error| {
                        AgentError::HandlerError(format!(
                            "terminal activity serialization failed: {error}"
                        ))
                    })
                }),
                Err(error) => Err(AgentError::HandlerError(format!(
                    "terminal activity wait runtime failed: {error}"
                ))),
            };
            let _ = reply.send(outcome);
        });
    }

    /// Resolves one MCP proxy connection scope to an agent/session owner.
    /// Per-connection scopes stay stable. A shared ACP-native scope (multiple
    /// sessions on one agent process) re-resolves to the unambiguous running
    /// session instead of pinning forever to the first owner; ambiguity fails
    /// closed rather than borrowing another session's owner.
    fn resolve_proxy_terminal_owner(&mut self, scope: &str) -> Result<TerminalOwner, AgentError> {
        if let Some(owner) = self.agents.proxy_terminal_owners.get(scope).cloned() {
            let known = self.agents.threads.iter().any(|thread| {
                thread.agent_id == owner.agent_id && thread.session_id == owner.session_id
            });
            let scope_is_session =
                self.agents.threads.iter().any(|thread| thread.session_id == scope);
            let shared_agent_scope = !scope_is_session
                && match proxy_scope_agent_id(scope) {
                    Some(agent_id) => {
                        self.agents
                            .threads
                            .iter()
                            .filter(|thread| thread.agent_id == agent_id)
                            .count()
                            > 1
                    }
                    None => self.agents.threads.len() > 1,
                };
            if known && !shared_agent_scope {
                return Ok(owner);
            }
        }
        let owner = self.unbound_proxy_terminal_owner(scope)?;
        let changed = self.agents.proxy_terminal_owners.get(scope) != Some(&owner);
        if changed {
            self.agents.proxy_terminal_owners.insert(scope.to_owned(), owner.clone());
        }
        Ok(owner)
    }

    /// Resolves the owning session for one terminal operation. A terminal
    /// created through a proxy scope is pinned to that scope's recorded owner
    /// so later focus or running-state changes cannot borrow it across
    /// sessions; unknown ids still report `terminal_not_found` through the
    /// registry.
    fn resolve_proxy_terminal_owner_for_terminal(
        &mut self,
        scope: &str,
        terminal_id: &str,
    ) -> Result<TerminalOwner, AgentError> {
        if let Some(owners) = self.agents.proxy_terminal_ids.get(scope) {
            if let Some(owner) = owners.get(terminal_id) {
                return Ok(owner.clone());
            }
            if !owners.is_empty() {
                return Err(terminal::TerminalError::NotOwned.into());
            }
        }
        self.resolve_proxy_terminal_owner(scope)
    }

    fn unbound_proxy_terminal_owner(&self, scope: &str) -> Result<TerminalOwner, AgentError> {
        if let Some(thread) = self.agents.threads.iter().find(|thread| thread.session_id == scope) {
            return Ok(TerminalOwner {
                agent_id: thread.agent_id.clone(),
                session_id: thread.session_id.clone(),
            });
        }
        let agent_id = proxy_scope_agent_id(scope);
        let candidates = self
            .agents
            .threads
            .iter()
            .filter(|thread| agent_id.as_deref().is_none_or(|id| thread.agent_id == id))
            .collect::<Vec<_>>();
        if candidates.len() == 1 {
            let thread = candidates[0];
            return Ok(TerminalOwner {
                agent_id: thread.agent_id.clone(),
                session_id: thread.session_id.clone(),
            });
        }
        if candidates.len() > 1 {
            let mut running = candidates.iter().filter(|thread| thread.host.is_turn_running());
            if let Some(thread) = running.next()
                && running.next().is_none()
            {
                return Ok(TerminalOwner {
                    agent_id: thread.agent_id.clone(),
                    session_id: thread.session_id.clone(),
                });
            }
            // Deterministic fallback for multi-session agents: bind to the
            // focused thread instead of failing every terminal tool while
            // other sessions merely exist.
            if let Some(active) =
                self.agents.active_thread_index().and_then(|index| self.agents.threads.get(index))
                && candidates.iter().any(|candidate| candidate.session_id == active.session_id)
            {
                return Ok(TerminalOwner {
                    agent_id: active.agent_id.clone(),
                    session_id: active.session_id.clone(),
                });
            }
        }
        Err(AgentError::invalid_params(String::from(if candidates.is_empty() {
            "terminal_not_owned: proxy connection has no owning agent session"
        } else {
            "terminal_not_owned: proxy connection has no unambiguous owning session"
        })))
    }

    /// Records a terminal id created through one MCP proxy connection scope.
    pub(crate) fn record_proxy_terminal_created(&mut self, scope: &str, terminal_id: &str) {
        if let Some(owner) = self.agents.proxy_terminal_owners.get(scope).cloned() {
            self.agents
                .proxy_terminal_ids
                .entry(scope.to_owned())
                .or_default()
                .insert(terminal_id.to_owned(), owner);
        }
    }

    /// Kills and drops terminals created through one MCP proxy connection.
    pub(crate) fn cleanup_proxy_terminal_scope(&mut self, scope: &str) {
        self.agents.proxy_terminal_owners.remove(scope);
        if let Some(ids) = self.agents.proxy_terminal_ids.remove(scope) {
            for id in ids.into_keys() {
                self.agents.terminals.force_release(&id);
            }
        }
        self.agents.approvals.retain(|prompt| {
            prompt.proxy_scope.as_deref() != Some(scope) && prompt.session_id != scope
        });
    }

    /// Kills and drops every terminal owned by one closed/discarded session.
    /// Shared ACP-native scopes may also hold other sessions' terminals, so
    /// only ids recorded for this session are released here.
    pub(crate) fn cleanup_session_terminals(&mut self, session_id: &str) {
        let mut released = Vec::new();
        for ids in self.agents.proxy_terminal_ids.values_mut() {
            let owned = ids
                .iter()
                .filter(|(_, owner)| owner.session_id == session_id)
                .map(|(id, _)| id.clone())
                .collect::<Vec<_>>();
            for id in owned {
                ids.remove(&id);
                released.push(id);
            }
        }
        self.agents.proxy_terminal_ids.retain(|_, ids| !ids.is_empty());
        self.agents.proxy_terminal_owners.retain(|_, owner| owner.session_id != session_id);
        for id in released {
            self.agents.terminals.force_release(&id);
        }
        self.agents.terminals.force_release_owned_session(session_id);
        self.agents.approvals.retain(|prompt| prompt.session_id != session_id);
    }
}

fn spawn_terminal_task<F>(name: &str, task: F)
where
    F: FnOnce() + Send + 'static,
{
    if let Err(error) = std::thread::Builder::new().name(name.to_owned()).spawn(task) {
        eprintln!("ee: failed to spawn {name}: {error}");
    }
}

fn proxy_scope_agent_id(scope: &str) -> Option<String> {
    const PREFIX: &str = "ee-mcp:ee-mcp-proxy:";
    let tail = scope.strip_prefix(PREFIX)?;
    let (agent_id, counter) = tail.rsplit_once(':')?;
    if agent_id.is_empty()
        || counter.is_empty()
        || !counter.bytes().all(|byte| byte.is_ascii_digit())
    {
        return None;
    }
    Some(agent_id.to_owned())
}

fn validate_terminal_id(terminal_id: &str) -> Result<(), AgentError> {
    if terminal_id.is_empty() {
        return Err(AgentError::invalid_params("terminal_id must not be empty"));
    }
    if terminal_id.len() > ee_mcp::MAX_TERMINAL_ID_BYTES {
        return Err(AgentError::invalid_params(format!(
            "terminal_id exceeds {} byte cap",
            ee_mcp::MAX_TERMINAL_ID_BYTES
        )));
    }
    Ok(())
}

fn validate_terminal_open_params(request: &ee_mcp::TerminalOpenParams) -> Result<(), AgentError> {
    terminal::validate_terminal_env_pairs(&request.env)?;
    if request.env.iter().any(|(name, _)| terminal::is_secret_env_key(name)) {
        return Err(AgentError::invalid_params(
            "secret-like environment keys are not allowed in the ee proxy",
        ));
    }
    if let Some(cwd) = &request.cwd
        && !std::path::Path::new(cwd).is_absolute()
    {
        return Err(AgentError::invalid_params(format!(
            "terminal cwd must be absolute, got {cwd}"
        )));
    }
    if let Some(command) = &request.command
        && command.trim().is_empty()
    {
        return Err(AgentError::invalid_params("terminal command must not be empty"));
    }
    if let Some(name) = &request.name
        && (name.is_empty() || name.len() > ee_mcp::MAX_TERMINAL_NAME_BYTES)
    {
        return Err(AgentError::invalid_params(format!(
            "terminal name must be 1 to {} bytes",
            ee_mcp::MAX_TERMINAL_NAME_BYTES
        )));
    }
    if let Some(cols) = request.cols
        && !(terminal::MIN_PTY_COLS..=terminal::MAX_PTY_COLS).contains(&cols)
    {
        return Err(AgentError::invalid_params(format!(
            "terminal cols must be {}..={}",
            terminal::MIN_PTY_COLS,
            terminal::MAX_PTY_COLS
        )));
    }
    if let Some(rows) = request.rows
        && !(terminal::MIN_PTY_ROWS..=terminal::MAX_PTY_ROWS).contains(&rows)
    {
        return Err(AgentError::invalid_params(format!(
            "terminal rows must be {}..={}",
            terminal::MIN_PTY_ROWS,
            terminal::MAX_PTY_ROWS
        )));
    }
    Ok(())
}

fn terminal_summary_dto(
    summary: terminal::OwnedTerminalSummary,
) -> Result<ee_mcp::TerminalSummary, AgentError> {
    let exit_status =
        summary.exit_status.map(serde_json::to_value).transpose().map_err(|error| {
            AgentError::HandlerError(format!(
                "terminal summary exit status serialization failed: {error}"
            ))
        })?;
    let (cols, rows) = match summary.kind {
        terminal::TerminalKind::Pty => (Some(summary.cols), Some(summary.rows)),
        terminal::TerminalKind::Command => (None, None),
    };
    Ok(ee_mcp::TerminalSummary {
        terminal_id: summary.terminal_id,
        kind: summary.kind.as_str().to_string(),
        name: summary.name,
        command: summary.command,
        args: summary.args,
        cwd: summary.cwd.map(|path| path.display().to_string()),
        cols,
        rows,
        running: summary.running,
        exit_status,
        elapsed_ms: summary.elapsed_ms,
        last_activity_ms: summary.last_activity_ms,
        output_revision: summary.output_revision,
        screen_revision: summary.screen_revision,
        output_total_bytes: summary.output_total_bytes,
        output_truncated: summary.output_truncated,
    })
}

/// Maps an editor terminal snapshot onto the structured proxy tool result.
fn proxy_terminal_output_value(
    mut snapshot: terminal::TerminalOutputSnapshot,
    since: Option<u64>,
) -> serde_json::Value {
    if let Some(since) = since {
        snapshot.chunks.retain(|chunk| chunk.sequence > since);
        snapshot.combined_output =
            snapshot.chunks.iter().map(|chunk| chunk.text.as_str()).collect();
    }
    let chunks = snapshot
        .chunks
        .into_iter()
        .map(|chunk| ee_mcp::TerminalOutputChunk {
            sequence: chunk.sequence,
            stream: match chunk.stream {
                TerminalOutputStream::Stdout => String::from("stdout"),
                TerminalOutputStream::Stderr => String::from("stderr"),
            },
            text: chunk.text,
        })
        .collect();
    serde_json::to_value(ee_mcp::TerminalOutputResult {
        output: snapshot.combined_output,
        chunks,
        total_bytes: snapshot.total_bytes,
        truncated: snapshot.truncated,
        exit_status: snapshot.exit_status.and_then(|status| serde_json::to_value(status).ok()),
        running: snapshot.running,
        elapsed_ms: snapshot.elapsed_ms,
    })
    .unwrap_or_else(|error| {
        serde_json::json!({ "error": format!("terminal output serialization failed: {error}") })
    })
}
