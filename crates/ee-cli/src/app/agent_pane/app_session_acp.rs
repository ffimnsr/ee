//! ACP session extras wired into the pane: `session/fork`, `session/list`,
//! `session/delete`, and `authenticate`/`logout`.
//!
//! Every path degrades to the existing local behavior when the agent does not
//! advertise the capability; nothing here starts a connection on its own.

use std::collections::BTreeSet;
use std::sync::mpsc as std_mpsc;

use super::super::*;
use super::format::thread_state_label;
use super::state::{PendingFork, PendingSession, PersistedAgentSession, RemoteAgentSession};

/// One pending reply as observed by the pump: outer error means the channel
/// disconnected, inner error is the host result.
type ReplyOutcome<T> = Result<Result<T, String>, String>;

impl App {
    /// Whether the live connection for `agent_id` advertises `session/fork`.
    pub(super) fn agent_supports_fork(&self, agent_id: &str) -> bool {
        self.agents.host.as_ref().is_some_and(|host| {
            host.manager
                .negotiated_agent_capabilities(agent_id)
                .is_some_and(|capabilities| capabilities.session_capabilities.fork.is_some())
        })
    }

    /// Enqueues a provider-side fork and tracks it as a pending session.
    pub(super) fn start_session_acp_fork(
        &mut self,
        agent_id: String,
        parent_session_id: String,
        activate_child: bool,
    ) {
        if self.agents.host.is_none() {
            return;
        }
        let roots = self.agents_workspace_roots();
        let mcp_servers = self.mcp_forward_entries(&agent_id);
        let ee_proxy_stdio_fallback =
            self.agents.mcp.proxy.as_ref().map(crate::app::agents_mcp::proxy_stdio_fallback_entry);
        let Some(host) = &self.agents.host else {
            return;
        };
        let reply = host.request_fork_session(
            agent_id.clone(),
            parent_session_id.clone(),
            roots,
            mcp_servers,
            ee_proxy_stdio_fallback,
        );
        let key = self.agents.next_lifecycle_key(agent_id, None);
        self.agents.pending_sessions.insert(
            key,
            PendingSession {
                reply,
                fork: Some(PendingFork {
                    parent_session_id,
                    seed: Vec::new(),
                    activate_child,
                    provider_side: true,
                }),
            },
        );
    }

    /// Asks the active session's agent for its `session/list` rows.
    ///
    /// The local picker opens immediately; the reply extends it with remote
    /// rows that can be reconnected from the picker.
    pub(super) fn request_session_list_for_active(&mut self) {
        let Some(active) = self.agents.active_thread else {
            return;
        };
        let Some(thread) = self.agents.threads.get(active) else {
            return;
        };
        let agent_id = thread.agent_id.clone();
        let supported = self.agents.host.as_ref().is_some_and(|host| {
            host.manager
                .negotiated_agent_capabilities(&agent_id)
                .is_some_and(|capabilities| capabilities.session_capabilities.list.is_some())
        });
        if !supported || self.agents.pending_session_lists.contains_key(&agent_id) {
            return;
        }
        let cwd = self.agents_workspace_roots().into_iter().next();
        let Some(host) = &self.agents.host else {
            return;
        };
        let reply = host.request_list_sessions(agent_id.clone(), cwd, None);
        self.agents.pending_session_lists.insert(agent_id, reply);
    }

    /// Polls `session/list` replies and extends the open thread picker.
    pub(super) fn pump_session_list_reply(&mut self) {
        let completed: Vec<(String, ReplyOutcome<ee_agent_protocol::ListSessionsResponse>)> = self
            .agents
            .pending_session_lists
            .iter()
            .filter_map(|(agent_id, reply)| match reply.try_recv() {
                Ok(result) => Some((agent_id.clone(), Ok(result))),
                Err(std_mpsc::TryRecvError::Empty) => None,
                Err(std_mpsc::TryRecvError::Disconnected) => {
                    Some((agent_id.clone(), Err(String::from("agent host stopped"))))
                }
            })
            .collect();
        for (agent_id, result) in completed {
            self.agents.pending_session_lists.remove(&agent_id);
            match result {
                Ok(Ok(response)) => {
                    self.agents.remote_sessions.retain(|session| session.agent_id != agent_id);
                    for info in response.sessions {
                        let session_id = info.session_id.0.to_string();
                        let open = self.agents.threads.iter().any(|thread| {
                            thread.agent_id == agent_id && thread.session_id == session_id
                        });
                        if open {
                            continue;
                        }
                        self.agents.remote_sessions.push(RemoteAgentSession {
                            agent_id: agent_id.clone(),
                            session_id,
                            title: info.title,
                            updated_at: info.updated_at,
                        });
                    }
                    self.refresh_agent_thread_picker_with_remote();
                }
                Ok(Err(error)) => {
                    self.backend.status_message =
                        Some(format!("session/list failed for {agent_id}: {error}"));
                }
                Err(error) => {
                    self.backend.status_message =
                        Some(format!("session/list reply lost for {agent_id}: {error}"));
                }
            }
        }
    }

    /// Rebuilds the open agent-thread picker with local and ACP-listed rows.
    fn refresh_agent_thread_picker_with_remote(&mut self) {
        if self
            .picker
            .as_ref()
            .is_none_or(|picker| picker.kind != crate::picker::PickerKind::AgentThreads)
        {
            return;
        }
        let mut items = Vec::new();
        for (index, thread) in self.agents.threads.iter().enumerate() {
            let unread = if thread.unread > 0 {
                format!(" · unread:{}", thread.unread)
            } else {
                String::new()
            };
            items.push(crate::picker::PickerItem {
                label: thread.display_name.clone(),
                detail: Some(format!(
                    "agent:{} · {}{unread} · session:{}",
                    thread.agent_id,
                    thread_state_label(thread.state),
                    thread.session_id
                )),
                path: None,
                buf_id: None,
                line: None,
                col: None,
                choice_index: Some(index),
            });
        }
        let open: BTreeSet<(String, String)> = self
            .agents
            .threads
            .iter()
            .map(|thread| (thread.agent_id.clone(), thread.session_id.clone()))
            .collect();
        for (position, session) in self.agents.remote_sessions.iter().enumerate() {
            if open.contains(&(session.agent_id.clone(), session.session_id.clone())) {
                continue;
            }
            let label = session.title.clone().unwrap_or_else(|| session.session_id.clone());
            let updated = session
                .updated_at
                .as_deref()
                .map(|updated| format!(" · updated:{updated}"))
                .unwrap_or_default();
            items.push(crate::picker::PickerItem {
                label,
                detail: Some(format!(
                    "remote · agent:{} · session:{}{updated}",
                    session.agent_id, session.session_id
                )),
                path: None,
                buf_id: None,
                line: None,
                col: None,
                choice_index: Some(crate::picker::AGENT_REMOTE_SESSION_CHOICE_TAG | position),
            });
        }
        if let Some(picker) = self.picker.as_mut() {
            picker.replace_agent_thread_items(items);
        }
    }

    /// Reconnects one ACP-listed session selected from the thread picker.
    pub(crate) fn open_remote_agent_session(&mut self, position: usize) {
        let Some(session) = self.agents.remote_sessions.get(position).cloned() else {
            self.backend.status_message =
                Some(String::from("remote session list changed; reopen /sessions"));
            return;
        };
        if let Some(index) = self.agents.threads.iter().position(|thread| {
            thread.agent_id == session.agent_id && thread.session_id == session.session_id
        }) {
            self.focus_thread(index);
            return;
        }
        self.request_persisted_agent_reconnect(PersistedAgentSession {
            agent_id: session.agent_id,
            session_id: session.session_id,
            last_prompt: None,
            session_name: session.title,
            transcript: Vec::new(),
        });
    }

    /// Enqueues `session/delete` when the agent advertises it.
    ///
    /// Returns `true` when the provider delete was sent; the caller continues
    /// with the local transcript deletion either way.
    pub(super) fn request_provider_session_delete(
        &mut self,
        agent_id: &str,
        session_id: &str,
    ) -> bool {
        let supported = self.agents.host.as_ref().is_some_and(|host| {
            host.manager
                .negotiated_agent_capabilities(agent_id)
                .is_some_and(|capabilities| capabilities.session_capabilities.delete.is_some())
        });
        if !supported {
            return false;
        }
        let Some(host) = &self.agents.host else {
            return false;
        };
        let reply = host.request_delete_session(agent_id.to_owned(), session_id.to_owned());
        self.agents.pending_session_deletes.insert(session_id.to_owned(), reply);
        true
    }

    /// Polls `session/delete` replies.
    pub(super) fn pump_session_delete_reply(&mut self) {
        let completed: Vec<(String, ReplyOutcome<()>)> = self
            .agents
            .pending_session_deletes
            .iter()
            .filter_map(|(session_id, reply)| match reply.try_recv() {
                Ok(result) => Some((session_id.clone(), Ok(result))),
                Err(std_mpsc::TryRecvError::Empty) => None,
                Err(std_mpsc::TryRecvError::Disconnected) => {
                    Some((session_id.clone(), Err(String::from("agent host stopped"))))
                }
            })
            .collect();
        for (session_id, result) in completed {
            self.agents.pending_session_deletes.remove(&session_id);
            match result {
                Ok(Ok(())) => {
                    self.backend.status_message =
                        Some(format!("provider session {session_id} deleted"));
                }
                Ok(Err(error)) => {
                    self.backend.status_message =
                        Some(format!("provider session delete failed for {session_id}: {error}"));
                }
                Err(error) => {
                    self.backend.status_message = Some(format!(
                        "provider session delete reply lost for {session_id}: {error}"
                    ));
                }
            }
        }
    }

    /// Polls live-session MCP refresh replies after trust/config changes.
    pub(super) fn pump_session_mcp_refreshes(&mut self) {
        let completed: Vec<(String, ReplyOutcome<()>)> = self
            .agents
            .pending_session_mcp_refreshes
            .iter()
            .filter_map(|(session_id, reply)| match reply.try_recv() {
                Ok(result) => {
                    Some((session_id.clone(), Ok(result.map_err(|error| error.to_string()))))
                }
                Err(std_mpsc::TryRecvError::Empty) => None,
                Err(std_mpsc::TryRecvError::Disconnected) => {
                    Some((session_id.clone(), Err(String::from("agent host stopped"))))
                }
            })
            .collect();
        for (session_id, result) in completed {
            self.agents.pending_session_mcp_refreshes.remove(&session_id);
            match result {
                Ok(Ok(())) => {
                    if let Some(index) = self.agents.thread_index(&session_id) {
                        self.sync_thread_snapshot_fields(index);
                    }
                }
                Ok(Err(error)) => {
                    let message = format!(
                        "live MCP refresh failed for session {session_id}: {error}; run /reconnect to apply trust"
                    );
                    if let Some(index) = self.agents.thread_index(&session_id) {
                        self.agents.threads[index].push_system(message.clone());
                    }
                    self.backend.status_message = Some(message);
                }
                Err(error) => {
                    let message =
                        format!("live MCP refresh reply lost for session {session_id}: {error}");
                    if let Some(index) = self.agents.thread_index(&session_id) {
                        self.agents.threads[index].push_system(message.clone());
                    }
                    self.backend.status_message = Some(message);
                }
            }
        }
    }

    /// `/login [method-id]` — authenticate through the agent's advertised method.
    pub(super) fn agents_login_command(&mut self, args: &str) {
        let Some(active) = self.agents.active_thread else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        let Some(thread) = self.agents.threads.get(active) else {
            return;
        };
        let agent_id = thread.agent_id.clone();
        self.agents_login_for_agent(&agent_id, args);
    }

    /// Authenticates one configured agent without requiring a live thread.
    /// Used by `/login` and by the automatic prompt after `-32000`.
    pub(super) fn agents_login_for_agent(&mut self, agent_id: &str, args: &str) {
        let agent_id = agent_id.to_string();
        let methods = self
            .agents
            .host
            .as_ref()
            .map(|host| host.manager.auth_methods(&agent_id))
            .unwrap_or_default();
        let requested = args.trim();
        let method_id = if requested.is_empty() {
            match methods.as_slice() {
                [] => {
                    self.backend.status_message =
                        Some(format!("agent `{agent_id}` advertises no authentication method"));
                    return;
                }
                [method] => method.id().clone(),
                _ => {
                    let advertised = methods
                        .iter()
                        .map(|method| method.id().0.to_string())
                        .collect::<Vec<_>>()
                        .join(", ");
                    self.backend.status_message =
                        Some(format!("usage: /login <method-id>; advertised: {advertised}"));
                    return;
                }
            }
        } else {
            ee_agent_protocol::AuthMethodId::new(requested)
        };
        if !methods.is_empty()
            && !methods.iter().any(|method| method.id().0.as_ref() == method_id.0.as_ref())
        {
            self.backend.status_message =
                Some(format!("unknown authentication method `{requested}` for `{agent_id}`"));
            return;
        }
        let Some(host) = &self.agents.host else {
            self.backend.status_message = Some(String::from("agent host is not running"));
            return;
        };
        let reply = host.request_authenticate(agent_id.clone(), method_id);
        self.agents.pending_auth.insert(agent_id.clone(), reply);
        self.backend.status_message = Some(format!("authenticating with `{agent_id}`…"));
    }

    /// `/logout` — clear the agent's current authentication when advertised.
    pub(super) fn agents_logout_command(&mut self) {
        let Some(active) = self.agents.active_thread else {
            self.backend.status_message = Some(String::from("no active agent session"));
            return;
        };
        let Some(thread) = self.agents.threads.get(active) else {
            return;
        };
        let agent_id = thread.agent_id.clone();
        let supported = self.agents.host.as_ref().is_some_and(|host| {
            host.manager
                .negotiated_agent_capabilities(&agent_id)
                .is_some_and(|capabilities| capabilities.auth.logout.is_some())
        });
        if !supported {
            self.backend.status_message =
                Some(format!("agent `{agent_id}` does not advertise logout"));
            return;
        }
        let Some(host) = &self.agents.host else {
            self.backend.status_message = Some(String::from("agent host is not running"));
            return;
        };
        let reply = host.request_logout(agent_id.clone());
        self.agents.pending_auth.insert(agent_id.clone(), reply);
        self.backend.status_message = Some(format!("logging out of `{agent_id}`…"));
    }

    /// Polls login/logout replies.
    pub(super) fn pump_auth_reply(&mut self) {
        let completed: Vec<(String, ReplyOutcome<()>)> = self
            .agents
            .pending_auth
            .iter()
            .filter_map(|(agent_id, reply)| match reply.try_recv() {
                Ok(result) => Some((agent_id.clone(), Ok(result))),
                Err(std_mpsc::TryRecvError::Empty) => None,
                Err(std_mpsc::TryRecvError::Disconnected) => {
                    Some((agent_id.clone(), Err(String::from("agent host stopped"))))
                }
            })
            .collect();
        for (agent_id, result) in completed {
            self.agents.pending_auth.remove(&agent_id);
            match result {
                Ok(Ok(())) => {
                    self.backend.status_message =
                        Some(format!("authentication updated for {agent_id}"));
                }
                Ok(Err(error)) => {
                    self.backend.status_message =
                        Some(format!("authentication failed for {agent_id}: {error}"));
                }
                Err(error) => {
                    self.backend.status_message =
                        Some(format!("authentication reply lost for {agent_id}: {error}"));
                }
            }
        }
    }
}
