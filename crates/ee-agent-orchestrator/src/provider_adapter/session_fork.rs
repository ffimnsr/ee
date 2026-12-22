//! `session/fork`: copies one session's conversation state into a new session.
//!
//! ACP `session/fork` creates a sibling session without replaying the
//! conversation to the client. The provider therefore snapshots the parent's
//! client-visible conversation and model-visible transcript, creates an
//! independent runtime for the child, and persists the child snapshot so a
//! later `session/load` or another fork can use it.

use super::conversation::{
    default_model_labels, initial_commands_with, next_session_number, normalize_workspace_roots,
    restore_planes_from_log, session_snapshot, session_usage_update, validate_mcp_servers,
};
use super::*;

/// Parent state copied into the fork.
struct ParentForkState {
    mode: SessionModeId,
    model_id: Option<String>,
    reasoning_effort: Option<String>,
    agent: Option<String>,
    conversation: Vec<ConversationMessage>,
    model_transcript: Vec<ModelMessage>,
}

/// Creates a new session from the parent's live or persisted context.
pub(super) fn fork_session(
    provider: &OrchestratorProvider,
    ctx: ForkSessionContext,
) -> ProviderFuture<Result<SessionInit, ProviderError>> {
    let config = provider.config.orchestrator.clone();
    let implementation = provider.config.implementation.clone();
    let models = provider.models.clone();
    let policy = provider.policy.clone();
    let sessions = provider.sessions.clone();
    let persisted = provider.persisted.clone();
    let session_store = provider.session_store.clone();
    let next_session = provider.next_session.clone();
    let recovery_enabled = config.recovery.enabled;
    let additional_commands = provider.config.additional_commands.clone();
    let plugins = provider.plugins.clone();
    let reasoning_control = provider.config.reasoning_effort.clone();
    Box::pin(async move {
        let parent_id = ctx.parent_session_id.to_string();
        let parent = parent_fork_state(
            &sessions,
            &persisted,
            &session_store,
            &implementation.name,
            &ctx.cwd,
            &parent_id,
        )?;
        let workspace_roots = normalize_workspace_roots(&ctx.cwd, &ctx.additional_directories);
        let mcp_servers = validate_mcp_servers(&ctx.mcp_servers)?;
        let durable_session_ids = session_store
            .session_ids(&implementation.name, &ctx.cwd)
            .map_err(ProviderError::from)?;
        let number = next_session_number(&next_session, &config.recovery, durable_session_ids);
        let session_id = SessionId::new(format!("{SESSION_ID_PREFIX}-{number}"));
        let (mut provider_label, mut model_label) = default_model_labels(&models);
        let runtime = OrchestratorRuntime::with_shared_model_registry(
            config,
            models.clone(),
            plugins.gate_policy(mode_policy(&policy, &parent.mode)?),
        )?
        .with_plugin_observer(plugins.bridge().observer(session_id.to_string()))
        .into_shared();
        if let Some(model_id) = parent.model_id {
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
                    "parent session model is no longer registered; using the default model"
                );
            }
        }
        if let Some(effort) = parent.reasoning_effort
            && reasoning_control.as_ref().is_some_and(|control| control.accepts(&effort))
        {
            runtime.set_reasoning_effort(Some(effort));
        }
        if let Some(agent) = parent.agent {
            let config_root = crate::prompt::skills::user_config_root_from_env();
            runtime.reload_user_agents(&ctx.cwd, &workspace_roots, config_root.as_deref());
            if let Err(reason) = runtime.restore_user_agent(&agent) {
                tracing::warn!(
                    %session_id,
                    agent,
                    %reason,
                    "parent user agent could not be restored; continuing without it"
                );
            }
        }
        session_identity::register(
            &runtime,
            &session_id,
            &ctx.cwd,
            &implementation.name,
            Some(&parent_id),
        )?;
        plugins.session_scope(&session_id.to_string()).map_err(ProviderError::from)?;
        let conversation = Arc::new(Mutex::new(parent.conversation));
        let model_transcript = Arc::new(Mutex::new(parent.model_transcript));
        // A persisted parent has no live planes; its session log is the source
        // of the copied context. A live parent already supplied the planes.
        if conversation.lock().expect("conversation poisoned").is_empty()
            && model_transcript.lock().expect("model transcript poisoned").is_empty()
        {
            restore_planes_from_log(&runtime, &parent_id, &conversation, &model_transcript, None);
        }
        let entry = SessionRuntime {
            runtime,
            workspace: ctx.cwd.clone(),
            workspace_roots,
            provider_label,
            model_label,
            mode: parent.mode.clone(),
            mcp_servers,
            mcp_generation: 0,
            mcp_state: Arc::new(tokio::sync::Mutex::new(None)),
            conversation,
            model_transcript,
            // Forked session owns a fresh session log; ids start empty so the
            // first turn logs its inherited history into the child's own log.
            model_transcript_ids: Arc::new(Mutex::new(Vec::new())),
            remote_instructions: Arc::new(Mutex::new(None)),
        };
        session_store
            .save(
                &implementation.name,
                &entry.workspace,
                &session_id.to_string(),
                &session_snapshot(&entry),
            )
            .map_err(ProviderError::from)?;
        let selected_effort = entry.runtime.selected_reasoning_effort();
        let current_model = entry
            .runtime
            .selected_model()
            .unwrap_or_else(|| crate::model_registry::DEFAULT_MODEL_ID.to_string());
        let config_options = super::reasoning_config::config_options_for(
            reasoning_control.as_ref(),
            selected_effort,
        );
        let advertised_models = models.advertised();
        let usage = session_usage_update(&entry.runtime, &parent_id, &entry.model_transcript);
        sessions.lock().expect("adapter sessions poisoned").insert(session_id.to_string(), entry);
        Ok(SessionInit::new(session_id)
            .commands(initial_commands_with(recovery_enabled, &additional_commands))
            .modes(session_modes(parent.mode.clone()))
            .config_options(super::config_options_with_session(
                config_options,
                &parent.mode,
                &advertised_models,
                &current_model,
            ))
            .usage(usage))
    })
}

/// Snapshots the parent's context. A live session wins; otherwise the durable
/// snapshot is used and the planes are rebuilt from the session log by the
/// caller.
fn parent_fork_state(
    sessions: &Arc<Mutex<HashMap<String, SessionRuntime>>>,
    persisted: &Arc<Mutex<HashMap<String, PersistedSession>>>,
    session_store: &SessionStateStore,
    implementation_name: &str,
    workspace: &std::path::Path,
    parent_id: &str,
) -> Result<ParentForkState, ProviderError> {
    let live = {
        let sessions = sessions.lock().expect("adapter sessions poisoned");
        sessions.get(parent_id).map(|entry| ParentForkState {
            mode: entry.mode.clone(),
            model_id: entry.runtime.selected_model(),
            reasoning_effort: entry.runtime.selected_reasoning_effort(),
            agent: entry.runtime.active_user_agent_name(),
            conversation: entry.conversation.lock().expect("conversation poisoned").clone(),
            model_transcript: entry
                .model_transcript
                .lock()
                .expect("model transcript poisoned")
                .clone(),
        })
    };
    if let Some(live) = live {
        return Ok(live);
    }
    let state = persisted.lock().expect("adapter persisted poisoned").get(parent_id).cloned();
    let state = match state {
        Some(state) => Some(state),
        None => session_store
            .load(implementation_name, workspace, parent_id)
            .map_err(ProviderError::from)?,
    };
    state.map_or_else(
        || {
            Err(ProviderError::InvalidRequest(format!(
                "cannot fork unknown session {parent_id}: no live or persisted state"
            )))
        },
        |state| {
            Ok(ParentForkState {
                mode: state.mode,
                model_id: state.model_id,
                reasoning_effort: state.reasoning_effort,
                agent: state.agent,
                conversation: Vec::new(),
                model_transcript: Vec::new(),
            })
        },
    )
}
