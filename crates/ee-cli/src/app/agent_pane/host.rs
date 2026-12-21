//! Host worker bridge: `AgentHostBridge`, `HostCommand`, worker loop.

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc as std_mpsc;
use std::time::Duration;

use ee_agent_host::{
    AgentError, AgentEvent, AgentManager, AgentThread, CriticProgressEvent, CriticRevisionObserver,
    CriticWarmPool, EvidenceRevision, ExternalCriticConfig, ExternalCritiqueOutcome,
    ExternalCritiqueRequest,
};
use ee_agent_protocol::{
    ContentBlock, McpServer, McpServerStdio, SessionConfigOptionValue, SessionModeId,
};
use tokio::runtime::Builder as TokioBuilder;
use tokio::sync::{mpsc as tokio_mpsc, watch};

use super::constants::{AGENT_LIFECYCLE_CONCURRENCY, DEFAULT_AGENT_MODE_ID};

// ── Host bridge ──────────────────────────────────────────────────────────────

#[derive(Debug)]
pub(super) struct FixedCriticRevision(String);

impl CriticRevisionObserver for FixedCriticRevision {
    fn current_revision(&self, _worktree_roots: &[PathBuf]) -> Result<String, String> {
        Ok(self.0.clone())
    }
}

/// Commands the UI enqueues for the host worker thread.
pub(super) enum HostCommand {
    NewSession {
        agent_id: String,
        roots: Vec<PathBuf>,
        mcp_servers: Vec<McpServer>,
        /// Stdio `ee --mcp-proxy` fallback entry (proxy mode on); the host
        /// swaps it for an ACP-native entry when the agent supports
        /// MCP-over-ACP (Phase 6b).
        ee_proxy_stdio_fallback: Option<McpServerStdio>,
        reply: std_mpsc::Sender<Result<AgentThread, AgentError>>,
    },
    ReconnectSession {
        agent_id: String,
        session_id: String,
        cwd: PathBuf,
        additional_directories: Vec<PathBuf>,
        mcp_servers: Vec<McpServer>,
        /// Stdio ee-proxy entry used when the agent has no ACP-native MCP
        /// route. Never added to `mcp_servers` directly.
        ee_proxy_stdio_fallback: Option<McpServerStdio>,
        reply: std_mpsc::Sender<Result<AgentThread, AgentError>>,
    },
    /// Refreshes a live session's MCP entries without replaying history or
    /// replacing its thread handle.
    RefreshSessionMcp {
        agent_id: String,
        session_id: String,
        cwd: PathBuf,
        additional_directories: Vec<PathBuf>,
        mcp_servers: Vec<McpServer>,
        ee_proxy_stdio_fallback: Option<McpServerStdio>,
        reply: std_mpsc::Sender<Result<(), AgentError>>,
    },
    ForkSession {
        agent_id: String,
        parent_session_id: String,
        roots: Vec<PathBuf>,
        mcp_servers: Vec<McpServer>,
        ee_proxy_stdio_fallback: Option<McpServerStdio>,
        reply: std_mpsc::Sender<Result<AgentThread, AgentError>>,
    },
    ListSessions {
        agent_id: String,
        cwd: Option<PathBuf>,
        cursor: Option<String>,
        reply: std_mpsc::Sender<Result<ee_agent_protocol::ListSessionsResponse, String>>,
    },
    DeleteSession {
        agent_id: String,
        session_id: String,
        reply: std_mpsc::Sender<Result<(), String>>,
    },
    Authenticate {
        agent_id: String,
        method_id: ee_agent_protocol::AuthMethodId,
        reply: std_mpsc::Sender<Result<(), String>>,
    },
    Logout {
        agent_id: String,
        reply: std_mpsc::Sender<Result<(), String>>,
    },
    SendPrompt {
        thread: AgentThread,
        blocks: Vec<ContentBlock>,
        /// Editor-computed workspace baseline revision recorded as the turn's
        /// first evidence observation (see [`AgentThread::send_prompt_with_baseline`]).
        baseline: Option<EvidenceRevision>,
    },
    ResumePrompt {
        thread: AgentThread,
        blocks: Vec<ContentBlock>,
        /// Editor-computed workspace baseline revision recorded on the reused
        /// evidence turn (see [`AgentThread::resume_prompt_with_baseline`]).
        baseline: Option<EvidenceRevision>,
    },
    /// Delivers a prompt into the running turn (or its queue) without
    /// cancelling that turn.
    SteerPrompt {
        thread: AgentThread,
        blocks: Vec<ContentBlock>,
    },
    SetMode {
        thread: AgentThread,
        mode_id: SessionModeId,
        reply: std_mpsc::Sender<Result<String, String>>,
    },
    SetConfigOption {
        thread: AgentThread,
        config_id: ee_agent_protocol::SessionConfigId,
        value: SessionConfigOptionValue,
        reply: std_mpsc::Sender<Result<String, String>>,
    },
    SetModel {
        thread: AgentThread,
        model_id: String,
        reply: std_mpsc::Sender<Result<String, String>>,
    },
    TurnDiff {
        thread: AgentThread,
        turn: Option<u64>,
        include_patches: bool,
        path: Option<String>,
        reply: std_mpsc::Sender<Result<ee_agent_protocol::SessionTurnDiffResponse, String>>,
    },
    Cancel {
        thread: AgentThread,
        reply: std_mpsc::Sender<Result<(), String>>,
    },
    ExternalCritique {
        config: ExternalCriticConfig,
        timeout: Option<Duration>,
        request: ExternalCritiqueRequest,
        cancel: watch::Receiver<bool>,
        progress: std_mpsc::Sender<CriticProgressEvent>,
        reply: std_mpsc::Sender<ExternalCritiqueOutcome>,
    },
    Reconfigure {
        config: ee_agent_host::AgentManagerConfig,
        reply: std_mpsc::Sender<()>,
    },
    Shutdown,
}

pub(super) async fn ensure_default_agent_mode(
    result: Result<AgentThread, AgentError>,
) -> Result<AgentThread, AgentError> {
    let thread = result?;
    thread.ensure_mode(SessionModeId::new(DEFAULT_AGENT_MODE_ID)).await?;
    Ok(thread)
}

/// Runs async host operations on a dedicated worker thread.
///
/// The whole loop runs inside `block_on` and awaits commands over a tokio
/// channel, so the single-threaded runtime keeps driving spawned tasks
/// (connection driver, permission responders, elicitation handler futures)
/// even while no command is queued. Lifecycle operations run in bounded tasks:
/// connection drivers preserve protocol ordering while independent sessions
/// can overlap without wedging later control commands.
pub(super) fn host_worker(
    runtime: tokio::runtime::Runtime,
    manager: AgentManager,
    mut rx: tokio_mpsc::UnboundedReceiver<HostCommand>,
) {
    runtime.block_on(async move {
        let lifecycle_slots = Arc::new(tokio::sync::Semaphore::new(AGENT_LIFECYCLE_CONCURRENCY));
        let mut lifecycle_tasks = tokio::task::JoinSet::new();
        let mut detached_tasks = tokio::task::JoinSet::new();
        let warm_critics = Arc::new(CriticWarmPool::new(manager.clone()));
        loop {
            // Reap completed task outputs instead of retaining every finished
            // JoinSet entry until host shutdown.
            while lifecycle_tasks.try_join_next().is_some() {}
            while detached_tasks.try_join_next().is_some() {}
            let command = tokio::select! {
                command = rx.recv() => command,
                joined = lifecycle_tasks.join_next(), if !lifecycle_tasks.is_empty() => {
                    if let Some(Err(error)) = joined {
                        tracing::warn!(?error, "agent lifecycle task failed");
                    }
                    continue;
                }
                joined = detached_tasks.join_next(), if !detached_tasks.is_empty() => {
                    if let Some(Err(error)) = joined {
                        tracing::warn!(?error, "agent host task failed");
                    }
                    continue;
                }
            };
            let Some(command) = command else {
                break;
            };
            match command {
                HostCommand::NewSession {
                    agent_id,
                    roots,
                    mcp_servers,
                    ee_proxy_stdio_fallback,
                    reply,
                } => {
                    let manager = manager.clone();
                    let lifecycle_slots = lifecycle_slots.clone();
                    lifecycle_tasks.spawn(async move {
                        let Ok(_slot) = lifecycle_slots.acquire_owned().await else {
                            let _ = reply.send(Err(AgentError::Io(String::from(
                                "agent lifecycle scheduler stopped",
                            ))));
                            return;
                        };
                        let result = manager
                            .new_session(&agent_id, roots, mcp_servers, ee_proxy_stdio_fallback)
                            .await;
                        let result = ensure_default_agent_mode(result).await;
                        let _ = reply.send(result);
                    });
                }
                HostCommand::ReconnectSession {
                    agent_id,
                    session_id,
                    cwd,
                    additional_directories,
                    mcp_servers,
                    ee_proxy_stdio_fallback,
                    reply,
                } => {
                    let manager = manager.clone();
                    let lifecycle_slots = lifecycle_slots.clone();
                    lifecycle_tasks.spawn(async move {
                        let Ok(_slot) = lifecycle_slots.acquire_owned().await else {
                            let _ = reply.send(Err(AgentError::Io(String::from(
                                "agent lifecycle scheduler stopped",
                            ))));
                            return;
                        };
                        // Prefer `session/load`: it replays the conversation into
                        // the client. Fall back to `session/resume` only when load
                        // is not advertised.
                        let session_id = ee_agent_protocol::SessionId::new(session_id);
                        let result = match manager
                            .load_session(
                                &agent_id,
                                session_id.clone(),
                                cwd.clone(),
                                additional_directories.clone(),
                                mcp_servers.clone(),
                                ee_proxy_stdio_fallback.clone(),
                            )
                            .await
                        {
                            Ok(thread) => Ok(thread),
                            Err(AgentError::CapabilityUnsupported { method })
                                if method == "session/load" =>
                            {
                                manager
                                    .resume_session(
                                        &agent_id,
                                        session_id,
                                        cwd,
                                        additional_directories,
                                        mcp_servers,
                                        ee_proxy_stdio_fallback,
                                    )
                                    .await
                            }
                            Err(error) => Err(error),
                        };
                        let result = ensure_default_agent_mode(result).await;
                        let _ = reply.send(result);
                    });
                }
                HostCommand::RefreshSessionMcp {
                    agent_id,
                    session_id,
                    cwd,
                    additional_directories,
                    mcp_servers,
                    ee_proxy_stdio_fallback,
                    reply,
                } => {
                    let manager = manager.clone();
                    let lifecycle_slots = lifecycle_slots.clone();
                    lifecycle_tasks.spawn(async move {
                        let Ok(_slot) = lifecycle_slots.acquire_owned().await else {
                            let _ = reply.send(Err(AgentError::Io(String::from(
                                "agent lifecycle scheduler stopped",
                            ))));
                            return;
                        };
                        let result = manager
                            .refresh_session_mcp_servers(
                                &agent_id,
                                ee_agent_protocol::SessionId::new(session_id),
                                cwd,
                                additional_directories,
                                mcp_servers,
                                ee_proxy_stdio_fallback,
                            )
                            .await;
                        let _ = reply.send(result);
                    });
                }
                HostCommand::ForkSession {
                    agent_id,
                    parent_session_id,
                    roots,
                    mcp_servers,
                    ee_proxy_stdio_fallback,
                    reply,
                } => {
                    let manager = manager.clone();
                    let lifecycle_slots = lifecycle_slots.clone();
                    lifecycle_tasks.spawn(async move {
                        let Ok(_slot) = lifecycle_slots.acquire_owned().await else {
                            let _ = reply.send(Err(AgentError::Io(String::from(
                                "agent lifecycle scheduler stopped",
                            ))));
                            return;
                        };
                        let result = manager
                            .fork_session(
                                &agent_id,
                                ee_agent_protocol::SessionId::new(parent_session_id),
                                roots,
                                mcp_servers,
                                ee_proxy_stdio_fallback,
                            )
                            .await;
                        let result = ensure_default_agent_mode(result).await;
                        let _ = reply.send(result);
                    });
                }
                HostCommand::ListSessions { agent_id, cwd, cursor, reply } => {
                    let manager = manager.clone();
                    let lifecycle_slots = lifecycle_slots.clone();
                    lifecycle_tasks.spawn(async move {
                        let Ok(_slot) = lifecycle_slots.acquire_owned().await else {
                            let _ =
                                reply.send(Err(String::from("agent lifecycle scheduler stopped")));
                            return;
                        };
                        let result = manager.list_sessions(&agent_id, cwd, cursor).await;
                        let _ = reply.send(result.map_err(|error| error.to_string()));
                    });
                }
                HostCommand::DeleteSession { agent_id, session_id, reply } => {
                    let manager = manager.clone();
                    let lifecycle_slots = lifecycle_slots.clone();
                    lifecycle_tasks.spawn(async move {
                        let Ok(_slot) = lifecycle_slots.acquire_owned().await else {
                            let _ =
                                reply.send(Err(String::from("agent lifecycle scheduler stopped")));
                            return;
                        };
                        let result = manager
                            .delete_session(
                                &agent_id,
                                ee_agent_protocol::SessionId::new(session_id),
                            )
                            .await;
                        let _ = reply.send(result.map(|_| ()).map_err(|error| error.to_string()));
                    });
                }
                HostCommand::Authenticate { agent_id, method_id, reply } => {
                    let manager = manager.clone();
                    let lifecycle_slots = lifecycle_slots.clone();
                    lifecycle_tasks.spawn(async move {
                        let Ok(_slot) = lifecycle_slots.acquire_owned().await else {
                            let _ =
                                reply.send(Err(String::from("agent lifecycle scheduler stopped")));
                            return;
                        };
                        let result = manager.authenticate(&agent_id, method_id).await;
                        let _ = reply.send(result.map(|_| ()).map_err(|error| error.to_string()));
                    });
                }
                HostCommand::Logout { agent_id, reply } => {
                    let manager = manager.clone();
                    let lifecycle_slots = lifecycle_slots.clone();
                    lifecycle_tasks.spawn(async move {
                        let Ok(_slot) = lifecycle_slots.acquire_owned().await else {
                            let _ =
                                reply.send(Err(String::from("agent lifecycle scheduler stopped")));
                            return;
                        };
                        let result = manager.logout(&agent_id).await;
                        let _ = reply.send(result.map(|_| ()).map_err(|error| error.to_string()));
                    });
                }
                HostCommand::SendPrompt { thread, blocks, baseline } => {
                    // Detached: the turn streams through host events, and a
                    // later `Cancel` command must be able to run while the
                    // prompt is still in flight (sequential execution would
                    // deadlock against an agent that waits for the cancel
                    // before answering the prompt).  Terminal turn events
                    // (completed/cancelled/failed) arrive through the event
                    // stream; the host's `send_prompt` owns them.
                    detached_tasks.spawn(async move {
                        let _ = thread.send_prompt_with_baseline(blocks, baseline).await;
                    });
                }
                HostCommand::ResumePrompt { thread, blocks, baseline } => {
                    detached_tasks.spawn(async move {
                        let _ = thread.resume_prompt_with_baseline(blocks, baseline).await;
                    });
                }
                HostCommand::SteerPrompt { thread, blocks } => {
                    detached_tasks.spawn(async move {
                        let _ = thread
                            .send_prompt_with_delivery(
                                blocks,
                                ee_agent_protocol::PromptDelivery::Steer,
                            )
                            .await;
                    });
                }
                HostCommand::SetMode { thread, mode_id, reply } => {
                    let message = format!("mode set: {}", mode_id.0);
                    detached_tasks.spawn(async move {
                        let result = thread.set_mode(mode_id).await.map(|()| message);
                        let _ = reply.send(result.map_err(|error| error.to_string()));
                    });
                }
                HostCommand::SetConfigOption { thread, config_id, value, reply } => {
                    let message = format!("config set: {}", config_id.0);
                    detached_tasks.spawn(async move {
                        let result =
                            thread.set_config_option(config_id, value).await.map(|()| message);
                        let _ = reply.send(result.map_err(|error| error.to_string()));
                    });
                }
                HostCommand::SetModel { thread, model_id, reply } => {
                    let message = format!("model switched: {model_id}");
                    detached_tasks.spawn(async move {
                        let result = thread.set_model(model_id).await.map(|()| message);
                        let _ = reply.send(result.map_err(|error| error.to_string()));
                    });
                }
                HostCommand::TurnDiff { thread, turn, include_patches, path, reply } => {
                    detached_tasks.spawn(async move {
                        let result = thread
                            .session_turn_diff(turn, include_patches, path)
                            .await
                            .map_err(|error| error.to_string());
                        let _ = reply.send(result);
                    });
                }
                HostCommand::Cancel { thread, reply } => {
                    detached_tasks.spawn(async move {
                        let result = thread.cancel().await;
                        let _ = reply.send(result.map_err(|error| error.to_string()));
                    });
                }
                HostCommand::ExternalCritique {
                    config,
                    timeout,
                    request,
                    cancel,
                    progress,
                    reply,
                } => {
                    let warm_critics = warm_critics.clone();
                    let agent_id = config.agent_id.clone();
                    lifecycle_tasks.spawn(async move {
                        let observer = Arc::new(FixedCriticRevision(request.revision.clone()));
                        let (progress_tx, mut progress_rx) = tokio_mpsc::unbounded_channel();
                        let forward = tokio::spawn(async move {
                            while let Some(event) = progress_rx.recv().await {
                                let _ = progress.send(event);
                            }
                        });
                        let outcome = match warm_critics.broker(config, timeout, observer) {
                            Ok(broker) => broker.critique(request, cancel, Some(progress_tx)).await,
                            Err(error) => ExternalCritiqueOutcome::Failed {
                                reason: error.to_string().chars().take(512).collect(),
                            },
                        };
                        if matches!(outcome, ExternalCritiqueOutcome::Failed { .. }) {
                            warm_critics.evict(&agent_id).await;
                        }
                        let _ = tokio::time::timeout(Duration::from_secs(2), forward).await;
                        let _ = reply.send(outcome);
                    });
                }
                HostCommand::Reconfigure { config, reply } => {
                    let warm_critics = warm_critics.clone();
                    let manager = manager.clone();
                    detached_tasks.spawn(async move {
                        warm_critics.clear().await;
                        manager.reconfigure(config).await;
                        let _ = reply.send(());
                    });
                }
                HostCommand::Shutdown => {
                    warm_critics.clear().await;
                    break;
                }
            }
        }
        detached_tasks.shutdown().await;
        lifecycle_tasks.shutdown().await;
        let _ = manager.shutdown().await;
    });
}

/// Owns the lazy host: manager, event receiver, and worker thread.
pub(crate) struct AgentHostBridge {
    pub(crate) manager: AgentManager,
    pub(crate) events: tokio_mpsc::UnboundedReceiver<AgentEvent>,
    commands: tokio_mpsc::UnboundedSender<HostCommand>,
}

impl AgentHostBridge {
    pub(super) fn new(
        manager: AgentManager,
        events: tokio_mpsc::UnboundedReceiver<AgentEvent>,
    ) -> Self {
        let (commands_tx, commands_rx) = tokio_mpsc::unbounded_channel();
        let runtime =
            TokioBuilder::new_current_thread().enable_all().build().expect("agents host runtime");
        let worker_manager = manager.clone();
        std::thread::Builder::new()
            .name(String::from("ee-agent-host"))
            .spawn(move || host_worker(runtime, worker_manager, commands_rx))
            .expect("spawn agents host worker");
        Self { manager, events, commands: commands_tx }
    }

    /// Enqueues a new-session request.
    pub(super) fn request_new_session(
        &self,
        agent_id: String,
        roots: Vec<PathBuf>,
        mcp_servers: Vec<McpServer>,
        ee_proxy_stdio_fallback: Option<McpServerStdio>,
    ) -> std_mpsc::Receiver<Result<AgentThread, AgentError>> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        let _ = self.commands.send(HostCommand::NewSession {
            agent_id,
            roots,
            mcp_servers,
            ee_proxy_stdio_fallback,
            reply: reply_tx,
        });
        reply_rx
    }

    /// Enqueues a live-session MCP refresh (no replay, same thread handle).
    pub(crate) fn request_refresh_session_mcp(
        &self,
        agent_id: String,
        session_id: String,
        cwd: PathBuf,
        additional_directories: Vec<PathBuf>,
        mcp_servers: Vec<McpServer>,
        ee_proxy_stdio_fallback: Option<McpServerStdio>,
    ) -> std_mpsc::Receiver<Result<(), AgentError>> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        let _ = self.commands.send(HostCommand::RefreshSessionMcp {
            agent_id,
            session_id,
            cwd,
            additional_directories,
            mcp_servers,
            ee_proxy_stdio_fallback,
            reply: reply_tx,
        });
        reply_rx
    }

    /// Enqueues a reconnect request (load, falling back to resume).
    pub(super) fn request_reconnect(
        &self,
        agent_id: String,
        session_id: String,
        cwd: PathBuf,
        additional_directories: Vec<PathBuf>,
        mcp_servers: Vec<McpServer>,
        ee_proxy_stdio_fallback: Option<McpServerStdio>,
    ) -> std_mpsc::Receiver<Result<AgentThread, AgentError>> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        let _ = self.commands.send(HostCommand::ReconnectSession {
            agent_id,
            session_id,
            cwd,
            additional_directories,
            mcp_servers,
            ee_proxy_stdio_fallback,
            reply: reply_tx,
        });
        reply_rx
    }

    /// Enqueues a provider-side session fork request.
    pub(super) fn request_fork_session(
        &self,
        agent_id: String,
        parent_session_id: String,
        roots: Vec<PathBuf>,
        mcp_servers: Vec<McpServer>,
        ee_proxy_stdio_fallback: Option<McpServerStdio>,
    ) -> std_mpsc::Receiver<Result<AgentThread, AgentError>> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        let _ = self.commands.send(HostCommand::ForkSession {
            agent_id,
            parent_session_id,
            roots,
            mcp_servers,
            ee_proxy_stdio_fallback,
            reply: reply_tx,
        });
        reply_rx
    }

    /// Enqueues a `session/list` request.
    pub(super) fn request_list_sessions(
        &self,
        agent_id: String,
        cwd: Option<PathBuf>,
        cursor: Option<String>,
    ) -> std_mpsc::Receiver<Result<ee_agent_protocol::ListSessionsResponse, String>> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        let _ = self.commands.send(HostCommand::ListSessions {
            agent_id,
            cwd,
            cursor,
            reply: reply_tx,
        });
        reply_rx
    }

    /// Enqueues a `session/delete` request.
    pub(super) fn request_delete_session(
        &self,
        agent_id: String,
        session_id: String,
    ) -> std_mpsc::Receiver<Result<(), String>> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        let _ = self.commands.send(HostCommand::DeleteSession {
            agent_id,
            session_id,
            reply: reply_tx,
        });
        reply_rx
    }

    /// Enqueues an `authenticate` / `auth/login` request.
    pub(super) fn request_authenticate(
        &self,
        agent_id: String,
        method_id: ee_agent_protocol::AuthMethodId,
    ) -> std_mpsc::Receiver<Result<(), String>> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        let _ =
            self.commands.send(HostCommand::Authenticate { agent_id, method_id, reply: reply_tx });
        reply_rx
    }

    /// Enqueues a `logout` / `auth/logout` request.
    pub(super) fn request_logout(
        &self,
        agent_id: String,
    ) -> std_mpsc::Receiver<Result<(), String>> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        let _ = self.commands.send(HostCommand::Logout { agent_id, reply: reply_tx });
        reply_rx
    }

    /// Enqueues a prompt turn (fire-and-forget; events carry the outcome).
    /// `baseline` is the editor workspace revision recorded as the turn's
    /// first evidence observation.
    pub(super) fn send_prompt(
        &self,
        thread: AgentThread,
        blocks: Vec<ContentBlock>,
        baseline: Option<EvidenceRevision>,
    ) {
        let _ = self.commands.send(HostCommand::SendPrompt { thread, blocks, baseline });
    }

    /// Enqueues a recoverable-turn resume without allocating a new host
    /// evidence turn. `baseline` is the editor workspace revision recorded on
    /// the reused turn before the resumed response is awaited.
    pub(super) fn resume_prompt(
        &self,
        thread: AgentThread,
        blocks: Vec<ContentBlock>,
        baseline: Option<EvidenceRevision>,
    ) {
        let _ = self.commands.send(HostCommand::ResumePrompt { thread, blocks, baseline });
    }

    /// Enqueues a steer delivery into the running turn without cancelling it.
    pub(super) fn steer_prompt(&self, thread: AgentThread, blocks: Vec<ContentBlock>) {
        let _ = self.commands.send(HostCommand::SteerPrompt { thread, blocks });
    }

    /// Enqueues a mode change.
    pub(super) fn set_mode(
        &self,
        thread: AgentThread,
        mode_id: SessionModeId,
    ) -> std_mpsc::Receiver<Result<String, String>> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        let _ = self.commands.send(HostCommand::SetMode { thread, mode_id, reply: reply_tx });
        reply_rx
    }

    /// Enqueues a session config option change.
    pub(super) fn set_config_option(
        &self,
        thread: AgentThread,
        config_id: ee_agent_protocol::SessionConfigId,
        value: SessionConfigOptionValue,
    ) -> std_mpsc::Receiver<Result<String, String>> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        let _ = self.commands.send(HostCommand::SetConfigOption {
            thread,
            config_id,
            value,
            reply: reply_tx,
        });
        reply_rx
    }

    /// Enqueues a session model switch.
    pub(super) fn set_model(
        &self,
        thread: AgentThread,
        model_id: String,
    ) -> std_mpsc::Receiver<Result<String, String>> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        let _ = self.commands.send(HostCommand::SetModel { thread, model_id, reply: reply_tx });
        reply_rx
    }

    /// Enqueues a read-only per-turn workspace diff query.
    pub(super) fn request_turn_diff(
        &self,
        thread: AgentThread,
        turn: Option<u64>,
        include_patches: bool,
        path: Option<String>,
    ) -> std_mpsc::Receiver<Result<ee_agent_protocol::SessionTurnDiffResponse, String>> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        let _ = self.commands.send(HostCommand::TurnDiff {
            thread,
            turn,
            include_patches,
            path,
            reply: reply_tx,
        });
        reply_rx
    }

    /// Enqueues a turn cancellation.
    pub(super) fn cancel(&self, thread: AgentThread) -> std_mpsc::Receiver<Result<(), String>> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        let _ = self.commands.send(HostCommand::Cancel { thread, reply: reply_tx });
        reply_rx
    }

    /// Enqueues one host-isolated external critique without starting it during discovery.
    pub(super) fn request_external_critique(
        &self,
        config: ExternalCriticConfig,
        timeout: Option<Duration>,
        request: ExternalCritiqueRequest,
        cancel: watch::Receiver<bool>,
        progress: std_mpsc::Sender<CriticProgressEvent>,
    ) -> std_mpsc::Receiver<ExternalCritiqueOutcome> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        let _ = self.commands.send(HostCommand::ExternalCritique {
            config,
            timeout,
            request,
            cancel,
            progress,
            reply: reply_tx,
        });
        reply_rx
    }
    pub(super) fn request_reconfigure(
        &self,
        config: ee_agent_host::AgentManagerConfig,
    ) -> std_mpsc::Receiver<()> {
        let (reply_tx, reply_rx) = std_mpsc::channel();
        let _ = self.commands.send(HostCommand::Reconfigure { config, reply: reply_tx });
        reply_rx
    }
}

impl std::fmt::Debug for AgentHostBridge {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AgentHostBridge").field("manager", &self.manager).finish_non_exhaustive()
    }
}

impl Drop for AgentHostBridge {
    fn drop(&mut self) {
        // Ask the worker to shut the manager down; the worker exits after
        // the current command resolves (all commands are internally bounded).
        let _ = self.commands.send(HostCommand::Shutdown);
    }
}
