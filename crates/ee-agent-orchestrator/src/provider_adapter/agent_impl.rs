//! `impl AgentProvider for OrchestratorProvider`: ACP session surface.
mod prompt;
use self::prompt::prompt_method;
use super::conversation::McpTurnCleanup;
use super::conversation::default_model_labels;
use super::conversation::emit_mcp_diagnostics;
use super::conversation::initial_commands_with;
use super::conversation::model_history;
use super::conversation::next_session_number;
use super::conversation::normalize_workspace_roots;
use super::conversation::persist_session_snapshot;
use super::conversation::record_agent_message;
use super::conversation::record_final_response;
use super::conversation::record_model_transcript;
use super::conversation::record_user_message;
use super::conversation::replay_conversation;
use super::conversation::restore_runtime_from_checkpoint;
use super::conversation::session_compaction_history;
use super::conversation::session_snapshot;
use super::conversation::session_usage_update;
use super::conversation::validate_mcp_servers;
use super::prompt_bundle::{RuntimePromptInputs, runtime_prompt_bundle};
use super::session_identity;
use super::*;

impl AgentProvider for OrchestratorProvider {
    fn info(&self) -> Implementation {
        self.config.implementation.clone()
    }

    fn capabilities(&self) -> AgentCapabilities {
        bootstrap::capabilities(&self.config)
    }

    fn new_session(
        &self,
        ctx: NewSessionContext,
    ) -> ProviderFuture<Result<SessionInit, ProviderError>> {
        let config = self.config.orchestrator.clone();
        let models = self.models.clone();
        let policy = self.policy.clone();
        let sessions = self.sessions.clone();
        let session_store = self.session_store.clone();
        let implementation = self.config.implementation.clone();
        let next_session = self.next_session.clone();
        let recovery_enabled = config.recovery.enabled;
        let additional_commands = self.config.additional_commands.clone();
        let plugins = self.plugins.clone();
        let config_options =
            super::reasoning_config::config_options(self.config.reasoning_effort.as_ref());
        Box::pin(async move {
            // Monotonic id per process, raised past ids that survive in the
            // durable stores so a reconnected session is never shadowed by a
            // fresh one after a restart.
            let durable_session_ids = session_store
                .session_ids(&implementation.name, &ctx.cwd)
                .map_err(ProviderError::from)?;
            let number = next_session_number(&next_session, &config.recovery, durable_session_ids);
            let session_id = SessionId::new(format!("{SESSION_ID_PREFIX}-{number}"));
            let workspace_roots = normalize_workspace_roots(&ctx.cwd, &ctx.additional_directories);
            let (provider_label, model_label) = default_model_labels(&models);
            let advertised_models = models.advertised();
            let mode = default_session_mode();
            let mcp_servers = validate_mcp_servers(&ctx.mcp_servers)?;
            let runtime = OrchestratorRuntime::with_shared_model_registry(
                config,
                models,
                plugins.gate_policy(mode_policy(&policy, &mode)?),
            )?
            .with_plugin_observer(plugins.bridge().observer(session_id.to_string()))
            .into_shared();
            session_identity::register(
                &runtime,
                &session_id,
                &ctx.cwd,
                &implementation.name,
                None,
            )?;
            plugins.session_scope(&session_id.to_string()).map_err(ProviderError::from)?;
            let entry = SessionRuntime::new(
                runtime,
                ctx.cwd.clone(),
                workspace_roots,
                (provider_label, model_label),
                mode.clone(),
                mcp_servers,
            );
            session_store
                .save(
                    &implementation.name,
                    &entry.workspace,
                    &session_id.to_string(),
                    &session_snapshot(&entry),
                )
                .map_err(ProviderError::from)?;
            let usage = UsageUpdate::new(0, entry.runtime.active_context_window_tokens());
            sessions
                .lock()
                .expect("adapter sessions poisoned")
                .insert(session_id.to_string(), entry);
            Ok(SessionInit::new(session_id)
                .commands(initial_commands_with(recovery_enabled, &additional_commands))
                .modes(session_modes(mode.clone()))
                .config_options(super::config_options_with_session(
                    config_options,
                    &mode,
                    &advertised_models,
                    crate::model_registry::DEFAULT_MODEL_ID,
                ))
                .usage(usage))
        })
    }

    fn load_session(
        &self,
        ctx: LoadSessionContext,
    ) -> ProviderFuture<Result<SessionInit, ProviderError>> {
        let config = self.config.orchestrator.clone();
        let implementation = self.config.implementation.clone();
        let models = self.models.clone();
        let policy = self.policy.clone();
        let sessions = self.sessions.clone();
        let persisted = self.persisted.clone();
        let session_store = self.session_store.clone();
        let session_id = ctx.session_id.clone();
        let recovery_enabled = config.recovery.enabled;
        let additional_commands = self.config.additional_commands.clone();
        let plugins = self.plugins.clone();
        let reasoning_control = self.config.reasoning_effort.clone();
        Box::pin(async move {
            let workspace_roots = normalize_workspace_roots(&ctx.cwd, &ctx.additional_directories);
            let (mut provider_label, mut model_label) = default_model_labels(&models);
            let mcp_servers = validate_mcp_servers(&ctx.mcp_servers)?;
            // A live session (same process, e.g. reconnect) is reused
            // as-is, including its recorded conversation.
            if let Some(entry) =
                sessions.lock().expect("adapter sessions poisoned").get_mut(&session_id.to_string())
            {
                entry.set_mcp_servers(mcp_servers.clone());
                replay_conversation(
                    ctx.replay_sink.as_ref(),
                    &entry.conversation.lock().expect("conversation poisoned"),
                )?;
                let live_options = super::reasoning_config::config_options_for(
                    reasoning_control.as_ref(),
                    entry.runtime.selected_reasoning_effort(),
                );
                let live_model = entry
                    .runtime
                    .selected_model()
                    .unwrap_or_else(|| crate::model_registry::DEFAULT_MODEL_ID.to_string());
                let live_usage = session_usage_update(
                    &entry.runtime,
                    &session_id.to_string(),
                    &entry.model_transcript,
                );
                return Ok(SessionInit::new(session_id)
                    .commands(initial_commands_with(recovery_enabled, &additional_commands))
                    .modes(session_modes(entry.mode.clone()))
                    .config_options(super::config_options_with_session(
                        live_options,
                        &entry.mode,
                        &models.advertised(),
                        &live_model,
                    ))
                    .usage(live_usage));
            }
            let state = persisted
                .lock()
                .expect("adapter persisted poisoned")
                .remove(&session_id.to_string());
            let state = match state {
                Some(state) => Some(state),
                None => session_store
                    .load(&implementation.name, &ctx.cwd, &session_id.to_string())
                    .map_err(ProviderError::from)?,
            };
            let durable_load = state.is_some();
            let model_override = state.as_ref().and_then(|state| state.model_id.clone());
            let agent_override = state.as_ref().and_then(|state| state.agent.clone());
            let effort_override = state.as_ref().and_then(|state| state.reasoning_effort.clone());
            let (runtime, conversation, mode) = match state {
                Some(state) => {
                    let mode = state.mode;
                    (
                        OrchestratorRuntime::with_shared_model_registry(
                            config,
                            models.clone(),
                            plugins.gate_policy(mode_policy(&policy, &mode)?),
                        )?
                        .with_plugin_observer(plugins.bridge().observer(session_id.to_string()))
                        .into_shared(),
                        Vec::new(),
                        mode,
                    )
                }
                None => {
                    // Crash restore: no in-memory state survived, so rebuild
                    // from the durable checkpoint store when the provider
                    // identity matches.
                    let store = CheckpointStore::new(&config.recovery);
                    let Some((_id, checkpoint)) =
                        store.load_latest(&session_id.to_string()).map_err(|error| {
                            ProviderError::BackendFailure(format!(
                                "failed to read pending checkpoint: {error}"
                            ))
                        })?
                    else {
                        let detail = if config.recovery.enabled && !config.recovery.is_durable() {
                            "recovery is memory-only; provider restart cannot be resumed without EE_CHECKPOINT_DIR"
                        } else {
                            "no persisted orchestrator state for this session"
                        };
                        return Err(ProviderError::BackendFailure(format!(
                            "{detail}: {session_id}"
                        )));
                    };
                    // The pending checkpoint stays until the resumed turn
                    // completes or the client discards it.
                    let mode = default_session_mode();
                    let runtime = restore_runtime_from_checkpoint(
                        &checkpoint,
                        &implementation.name,
                        models.clone(),
                        plugins.gate_policy(mode_policy(&policy, &mode)?),
                        Some(plugins.bridge().observer(session_id.to_string())),
                    )?;
                    // Durable checkpoints contain no transcript content, so
                    // crash restore never replays user or model text.
                    (runtime, Vec::new(), mode)
                }
            };
            if let Some(model_id) = model_override {
                // A persisted switch survives reconnect only while the target
                // is still registered; a removed model falls back to default
                // instead of making the session unloadable.
                if models.contains(&model_id) {
                    if let Some(info) = models.info(&model_id) {
                        provider_label = info.identity.provider_id.clone();
                        model_label = model_id.clone();
                    }
                    runtime.set_selected_model(Some(model_id));
                } else {
                    tracing::warn!(
                        %session_id,
                        model_id,
                        "persisted session model is no longer registered; using the default model"
                    );
                }
            }
            if let Some(effort) = effort_override {
                // Effort choices follow the configured model, so an override
                // that is no longer declared silently falls back to the profile
                // default instead of failing the load.
                if reasoning_control.as_ref().is_some_and(|control| control.accepts(&effort)) {
                    runtime.set_reasoning_effort(Some(effort));
                }
            }
            if let Some(agent) = agent_override {
                let config_root = crate::prompt::skills::user_config_root_from_env();
                runtime.reload_user_agents(&ctx.cwd, &workspace_roots, config_root.as_deref());
                if let Err(reason) = runtime.restore_user_agent(&agent) {
                    tracing::warn!(
                        %session_id,
                        agent,
                        %reason,
                        "persisted user agent could not be restored; continuing without it"
                    );
                }
            }
            session_identity::register(
                &runtime,
                &session_id,
                &ctx.cwd,
                &implementation.name,
                None,
            )?;
            replay_conversation(ctx.replay_sink.as_ref(), &conversation)?;
            plugins.session_scope(&session_id.to_string()).map_err(ProviderError::from)?;
            // The checkpoint stays pending: the next prompt resumes it.
            let entry = SessionRuntime::new(
                runtime,
                ctx.cwd.clone(),
                workspace_roots,
                (provider_label, model_label),
                mode.clone(),
                mcp_servers,
            );
            if durable_load {
                super::conversation::restore_planes_from_log(
                    &entry.runtime,
                    &session_id.to_string(),
                    &entry.conversation,
                    &entry.model_transcript,
                );
                replay_conversation(
                    ctx.replay_sink.as_ref(),
                    &entry.conversation.lock().expect("conversation poisoned"),
                )?;
            }
            let usage = session_usage_update(
                &entry.runtime,
                &session_id.to_string(),
                &entry.model_transcript,
            );
            sessions
                .lock()
                .expect("adapter sessions poisoned")
                .insert(session_id.to_string(), entry);
            let selected_effort = sessions
                .lock()
                .expect("adapter sessions poisoned")
                .get(&session_id.to_string())
                .and_then(|session| session.runtime.selected_reasoning_effort());
            let config_options = super::reasoning_config::config_options_for(
                reasoning_control.as_ref(),
                selected_effort,
            );
            let advertised_models = models.advertised();
            let current_model = sessions
                .lock()
                .expect("adapter sessions poisoned")
                .get(&session_id.to_string())
                .and_then(|session| session.runtime.selected_model())
                .unwrap_or_else(|| crate::model_registry::DEFAULT_MODEL_ID.to_string());
            Ok(SessionInit::new(session_id)
                .commands(initial_commands_with(recovery_enabled, &additional_commands))
                .modes(session_modes(mode.clone()))
                .config_options(super::config_options_with_session(
                    config_options,
                    &mode,
                    &advertised_models,
                    &current_model,
                ))
                .usage(usage))
        })
    }

    fn resume_session(
        &self,
        ctx: LoadSessionContext,
    ) -> ProviderFuture<Result<SessionInit, ProviderError>> {
        // A replay resume (v2 `replayFrom: start`) is the load contract: it
        // restores durable history and replays it without requiring a pending
        // interrupted-turn checkpoint.
        if ctx.replay_sink.is_some() {
            return self.load_session(ctx);
        }
        let config = self.config.orchestrator.clone();
        let implementation = self.config.implementation.clone();
        let models = self.models.clone();
        let policy = self.policy.clone();
        let sessions = self.sessions.clone();
        let session_id = ctx.session_id.clone();
        let recovery_enabled = config.recovery.enabled;
        let recovery_durable = config.recovery.is_durable();
        let additional_commands = self.config.additional_commands.clone();
        let plugins = self.plugins.clone();
        let reasoning_control = self.config.reasoning_effort.clone();
        Box::pin(async move {
            // `session/resume` restores context with NO replay (ACP v1): the
            // interrupted turn is continued by the next `session/prompt` via
            // the pending-checkpoint detection.  A live session (same
            // process) is reused as-is and refreshes its MCP descriptors even
            // when crash recovery is disabled or memory-only.
            let mcp_servers = validate_mcp_servers(&ctx.mcp_servers)?;
            let live_mode = {
                let mut sessions = sessions.lock().expect("adapter sessions poisoned");
                if let Some(entry) = sessions.get_mut(&session_id.to_string()) {
                    entry.set_mcp_servers(mcp_servers.clone());
                    Some(entry.mode.clone())
                } else {
                    None
                }
            };
            let mode = if let Some(mode) = live_mode {
                mode
            } else {
                if !recovery_durable {
                    return Err(ProviderError::BackendFailure(
                        "recovery is memory-only; provider restart cannot be resumed without EE_CHECKPOINT_DIR"
                            .to_string(),
                    ));
                }
                let workspace_roots =
                    normalize_workspace_roots(&ctx.cwd, &ctx.additional_directories);
                let (provider_label, model_label) = default_model_labels(&models);
                let store = CheckpointStore::new(&config.recovery);
                let Some((_id, checkpoint)) =
                    store.load_latest(&session_id.to_string()).map_err(|error| {
                        ProviderError::BackendFailure(format!(
                            "failed to read pending checkpoint: {error}"
                        ))
                    })?
                else {
                    return Err(ProviderError::BackendFailure(format!(
                        "no pending checkpoint for session {session_id}; nothing to resume"
                    )));
                };
                let mode = default_session_mode();
                let runtime = restore_runtime_from_checkpoint(
                    &checkpoint,
                    &implementation.name,
                    models.clone(),
                    plugins.gate_policy(mode_policy(&policy, &mode)?),
                    Some(plugins.bridge().observer(session_id.to_string())),
                )?;
                session_identity::register(
                    &runtime,
                    &session_id,
                    &ctx.cwd,
                    &implementation.name,
                    None,
                )?;
                plugins.session_scope(&session_id.to_string()).map_err(ProviderError::from)?;
                // The checkpoint stays pending: the next prompt resumes it.
                sessions.lock().expect("adapter sessions poisoned").insert(
                    session_id.to_string(),
                    SessionRuntime::new(
                        runtime,
                        ctx.cwd.clone(),
                        workspace_roots,
                        (provider_label, model_label),
                        mode.clone(),
                        mcp_servers,
                    ),
                );
                mode
            };
            let (selected_effort, current_model, usage) = {
                let sessions = sessions.lock().expect("adapter sessions poisoned");
                let session = sessions.get(&session_id.to_string());
                (
                    session.and_then(|s| s.runtime.selected_reasoning_effort()),
                    session
                        .and_then(|s| s.runtime.selected_model())
                        .unwrap_or_else(|| crate::model_registry::DEFAULT_MODEL_ID.to_string()),
                    session.map(|s| {
                        session_usage_update(
                            &s.runtime,
                            &session_id.to_string(),
                            &s.model_transcript,
                        )
                    }),
                )
            };
            let config_options = super::reasoning_config::config_options_for(
                reasoning_control.as_ref(),
                selected_effort,
            );
            let advertised_models = models.advertised();
            let mut init = SessionInit::new(session_id)
                .commands(initial_commands_with(recovery_enabled, &additional_commands))
                .modes(session_modes(mode.clone()))
                .config_options(super::config_options_with_session(
                    config_options,
                    &mode,
                    &advertised_models,
                    &current_model,
                ));
            if let Some(usage) = usage {
                init = init.usage(usage);
            }
            Ok(init)
        })
    }

    fn fork_session(
        &self,
        ctx: ForkSessionContext,
    ) -> ProviderFuture<Result<SessionInit, ProviderError>> {
        super::session_fork::fork_session(self, ctx)
    }

    prompt_method!();

    fn set_mode(&self, ctx: SetModeContext) -> ProviderFuture<Result<(), ProviderError>> {
        let sessions = self.sessions.clone();
        let session_store = self.session_store.clone();
        let implementation_name = self.config.implementation.name.clone();
        let base_policy = self.policy.clone();
        let plugins = self.plugins.clone();
        Box::pin(async move {
            let policy = plugins.gate_policy(mode_policy(&base_policy, &ctx.mode_id)?);
            {
                let mut sessions = sessions.lock().expect("adapter sessions poisoned");
                let Some(session) = sessions.get_mut(&ctx.session_id.to_string()) else {
                    return Err(ProviderError::InvalidRequest(format!(
                        "unknown orchestrator session: {}",
                        ctx.session_id
                    )));
                };
                session.runtime.set_policy(policy);
                session.mode = ctx.mode_id.clone();
            }
            persist_session_snapshot(
                &session_store,
                &implementation_name,
                &ctx.session_id,
                &sessions,
            )
        })
    }

    fn set_model(&self, ctx: SetModelContext) -> ProviderFuture<Result<(), ProviderError>> {
        apply_model_switch(
            self.sessions.clone(),
            self.models.clone(),
            self.session_store.clone(),
            self.config.implementation.name.clone(),
            ctx,
        )
    }

    fn session_turn_diff(
        &self,
        ctx: ee_agent_acp_server::SessionTurnDiffContext,
    ) -> ProviderFuture<Result<ee_agent_protocol::SessionTurnDiffResponse, ProviderError>> {
        super::turn_diff_query::session_turn_diff(self, ctx)
    }

    fn set_config_option(
        &self,
        ctx: SetConfigOptionContext,
    ) -> ProviderFuture<Result<Vec<SessionConfigOption>, ProviderError>> {
        if ctx.config_id.0.as_ref() == super::MODEL_CONFIG_ID {
            let sessions = self.sessions.clone();
            let models = self.models.clone();
            let session_store = self.session_store.clone();
            let implementation_name = self.config.implementation.name.clone();
            let reasoning_control = self.config.reasoning_effort.clone();
            return Box::pin(async move {
                let Some(value) = ctx.value.as_value_id() else {
                    return Err(ProviderError::InvalidRequest(
                        "model expects one of its advertised id values".into(),
                    ));
                };
                apply_model_switch(
                    sessions.clone(),
                    models.clone(),
                    session_store,
                    implementation_name,
                    SetModelContext::new(ctx.session_id.clone(), value.0.to_string()),
                )
                .await?;
                let options = {
                    let sessions = sessions.lock().expect("adapter sessions poisoned");
                    let Some(session) = sessions.get(&ctx.session_id.to_string()) else {
                        return Err(ProviderError::InvalidRequest(format!(
                            "unknown orchestrator session: {}",
                            ctx.session_id
                        )));
                    };
                    let effort = super::reasoning_config::config_options_for(
                        reasoning_control.as_ref(),
                        session.runtime.selected_reasoning_effort(),
                    );
                    let current_model = session
                        .runtime
                        .selected_model()
                        .unwrap_or_else(|| crate::model_registry::DEFAULT_MODEL_ID.to_string());
                    super::config_options_with_session(
                        effort,
                        &session.mode,
                        &models.advertised(),
                        &current_model,
                    )
                };
                Ok(options.unwrap_or_default())
            });
        }
        if ctx.config_id.0.as_ref() != super::MODE_CONFIG_ID {
            return super::reasoning_config::set_config_option(self, ctx);
        }
        let sessions = self.sessions.clone();
        let session_store = self.session_store.clone();
        let implementation_name = self.config.implementation.name.clone();
        let base_policy = self.policy.clone();
        let plugins = self.plugins.clone();
        let reasoning_control = self.config.reasoning_effort.clone();
        let models = self.models.clone();
        Box::pin(async move {
            let Some(value) = ctx.value.as_value_id() else {
                return Err(ProviderError::InvalidRequest(
                    "mode expects one of its advertised id values".into(),
                ));
            };
            let mode = SessionModeId::new(value.0.to_string());
            let policy = plugins.gate_policy(mode_policy(&base_policy, &mode)?);
            let options = {
                let mut sessions = sessions.lock().expect("adapter sessions poisoned");
                let Some(session) = sessions.get_mut(&ctx.session_id.to_string()) else {
                    return Err(ProviderError::InvalidRequest(format!(
                        "unknown orchestrator session: {}",
                        ctx.session_id
                    )));
                };
                session.runtime.set_policy(policy);
                session.mode = mode.clone();
                let effort = super::reasoning_config::config_options_for(
                    reasoning_control.as_ref(),
                    session.runtime.selected_reasoning_effort(),
                );
                let current_model = session
                    .runtime
                    .selected_model()
                    .unwrap_or_else(|| crate::model_registry::DEFAULT_MODEL_ID.to_string());
                super::config_options_with_session(
                    effort,
                    &session.mode,
                    &models.advertised(),
                    &current_model,
                )
            };
            persist_session_snapshot(
                &session_store,
                &implementation_name,
                &ctx.session_id,
                &sessions,
            )?;
            Ok(options.unwrap_or_default())
        })
    }

    fn cancel_session(&self, session_id: SessionId) -> ProviderFuture<Result<(), ProviderError>> {
        let sessions = self.sessions.clone();
        let plugins = self.plugins.clone();
        Box::pin(async move {
            // Framework cancellation reaches the parent watch; explicit child
            // cancellation also covers queued children and targeted registry
            // handles without relying on parent-future polling.
            if let Some(session) =
                sessions.lock().expect("adapter sessions poisoned").get(&session_id.to_string())
            {
                session.runtime.cancel_all_children();
                session.runtime.clear_background_jobs();
                session.runtime.prune_worktrees();
                session.runtime.clear_subagent_transcripts();
            }
            if let Some(session) = plugins.sessions().session(&session_id.to_string()) {
                session.cancel();
            }
            Ok(())
        })
    }

    fn close_session(&self, session_id: SessionId) -> ProviderFuture<Result<(), ProviderError>> {
        let sessions = self.sessions.clone();
        let persisted = self.persisted.clone();
        let session_store = self.session_store.clone();
        let implementation_name = self.config.implementation.name.clone();
        let plugins = self.plugins.clone();
        Box::pin(async move {
            // The framework awaits the active prompt's cleanup (bounded)
            // before invoking this hook, so serializing the stores is safe.
            if let Some(session) = plugins.sessions().session(&session_id.to_string()) {
                session.close("session closed");
            }
            let Some(runtime) =
                sessions.lock().expect("adapter sessions poisoned").remove(&session_id.to_string())
            else {
                // Idempotent: the session was never created here.
                return Ok(());
            };
            runtime.runtime.cancel_all_children();
            runtime.runtime.clear_background_jobs();
            runtime.runtime.prune_worktrees();
            runtime.runtime.clear_subagent_transcripts();
            runtime.shutdown_mcp().await;
            // Retained tool-output overflow bodies are large and are never
            // re-read after the session ends; the record log stays.
            runtime.runtime.purge_session_artifacts(&session_id.to_string());
            // Explicit close finalizes the session: pending recovery
            // checkpoints are deleted (the interrupted work is abandoned
            // unless the host loads the persisted state below).
            runtime.runtime.checkpoint_store().delete_session(&session_id.to_string());
            let state = session_snapshot(&runtime);
            // Keep the in-process copy for existing callers, then flush the
            // same snapshot so closing the editor cannot erase this thread.
            persisted
                .lock()
                .expect("adapter persisted poisoned")
                .insert(session_id.to_string(), state.clone());
            session_store
                .save(&implementation_name, &runtime.workspace, &session_id.to_string(), &state)
                .map_err(ProviderError::from)
        })
    }

    fn session_usage(&self, session_id: &SessionId) -> Option<UsageUpdate> {
        let sessions = self.sessions.lock().expect("adapter sessions poisoned");
        let session = sessions.get(&session_id.to_string())?;
        Some(session_usage_update(
            &session.runtime,
            &session_id.to_string(),
            &session.model_transcript,
        ))
    }
}

/// Applies one explicit model switch (legacy `session/set_model` and the
/// standard `model` config option share this path).
fn apply_model_switch(
    sessions: Arc<Mutex<HashMap<String, SessionRuntime>>>,
    models: Arc<crate::model_registry::ModelRegistry>,
    session_store: Arc<crate::session_store::SessionStateStore>,
    implementation_name: String,
    ctx: SetModelContext,
) -> ProviderFuture<Result<(), ProviderError>> {
    Box::pin(async move {
        let info = models.info(&ctx.model_id).ok_or_else(|| {
            let available = models
                .advertised()
                .into_iter()
                .map(|model| model.id)
                .collect::<Vec<_>>()
                .join(", ");
            ProviderError::InvalidRequest(format!(
                "unknown model modelId={:?}; available models: {available}",
                ctx.model_id
            ))
        })?;
        if !info.enabled {
            return Err(ProviderError::InvalidRequest(format!(
                "model modelId={:?} is disabled; enable it in provider config before switching",
                ctx.model_id
            )));
        }
        if !info
            .identity
            .capabilities
            .contains(&crate::model_registry::ModelCapability::ChatCompletion)
        {
            return Err(ProviderError::InvalidRequest(format!(
                "model modelId={:?} does not advertise chat-completion support",
                ctx.model_id
            )));
        }
        {
            let mut sessions = sessions.lock().expect("adapter sessions poisoned");
            let Some(session) = sessions.get_mut(&ctx.session_id.to_string()) else {
                return Err(ProviderError::InvalidRequest(format!(
                    "unknown orchestrator session: {}",
                    ctx.session_id
                )));
            };
            // The transcript is provider-agnostic; provider-native state
            // stays producer-gated by each codec's `replayable_for`, so a
            // cross-provider switch simply stops replaying old state.
            session.runtime.set_selected_model(Some(ctx.model_id.clone()));
            session.provider_label = info.identity.provider_id.clone();
            session.model_label = ctx.model_id.clone();
        }
        persist_session_snapshot(&session_store, &implementation_name, &ctx.session_id, &sessions)
    })
}

/// Tags the turn's user and final assistant messages with the snapshot ids
/// captured around it.  Metadata is diagnostic only; providers ignore it.
fn annotate_snapshot_ids(
    transcript: &Arc<Mutex<Vec<ModelMessage>>>,
    record: &crate::workspace_snapshot::TurnSnapshotRecord,
) {
    let mut messages = transcript.lock().expect("model transcript poisoned");
    if let Some(user) = messages.iter_mut().rev().find(|message| message.role == ModelRole::User) {
        user.metadata.insert("ee_snapshot_start".to_string(), record.start.clone());
    }
    if let Some(end) = &record.end
        && let Some(assistant) =
            messages.iter_mut().rev().find(|message| message.role == ModelRole::Assistant)
    {
        assistant.metadata.insert("ee_snapshot_end".to_string(), end.clone());
    }
}
