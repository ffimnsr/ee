//! `/ralph` slash command: fresh-context outer loop over persistent workspace state.
//!
//! Runs after session MCP discovery and prompt-bundle assembly so every outer
//! iteration inherits the session's active tools, workspace instructions, and
//! policy, while resetting the conversation transcript between iterations.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use ee_agent_acp_server::{ClientBridge, PromptResult, ProviderError, UpdateSink};
use ee_agent_protocol::{ContentBlock, RALPH_COMMAND_NAME, SessionId, SessionUpdate};
use tokio::sync::watch;

use super::conversation::{
    persist_session_snapshot, record_agent_message, record_final_response,
    record_model_transcript_with_ids, record_user_message,
};
use super::{
    ConversationMessage, ProviderTelemetryTurn, SessionRuntime, emit_final_response,
    finish_provider_telemetry,
};
use crate::model::ModelMessage;
use crate::observability::{TelemetryRecorder, TelemetryTurnOutcome};
use crate::prompt::PromptBundle;
use crate::ralph::{
    RalphRunRequest, RalphStopReason, WorkspaceCommandVerifier, parse_ralph_args, run_ralph_loop,
};
use crate::runtime::{OrchestratorRuntime, StrategicRecoveryContext};
use crate::session_store::SessionStateStore;
use crate::strategy::StrategicInput;
use crate::validation::WorkspaceValidationConfig;

/// Inputs for one `/ralph` slash-command invocation.
pub(super) struct RalphCommand<'a> {
    pub(super) runtime: &'a Arc<OrchestratorRuntime>,
    pub(super) sessions: &'a Arc<Mutex<HashMap<String, SessionRuntime>>>,
    pub(super) session_store: &'a Arc<SessionStateStore>,
    pub(super) implementation_name: &'a str,
    pub(super) next_final_response: &'a Arc<AtomicU64>,
    pub(super) sink: UpdateSink,
    pub(super) client: ClientBridge,
    pub(super) cancel: watch::Receiver<bool>,
    pub(super) session_id: &'a SessionId,
    pub(super) prompt_text: String,
    pub(super) instructions: Option<&'a str>,
    pub(super) workspace: &'a Path,
    pub(super) workspace_roots: &'a [PathBuf],
    pub(super) bundle: PromptBundle,
    pub(super) validation_workspace: WorkspaceValidationConfig,
    pub(super) conversation: &'a Arc<Mutex<Vec<ConversationMessage>>>,
    pub(super) model_transcript: &'a Arc<Mutex<Vec<ModelMessage>>>,
    pub(super) model_transcript_ids: &'a Arc<Mutex<Vec<Option<String>>>>,
    pub(super) telemetry: &'a Arc<Mutex<TelemetryRecorder>>,
    pub(super) telemetry_turn: &'a str,
    pub(super) telemetry_started_at: Instant,
    pub(super) telemetry_event_start: usize,
}

/// Parses and executes `/ralph [max=N] [stalled=N] [verify="<cmd>"] [promise=<TOKEN>] <goal>`.
pub(super) async fn handle_ralph_command(
    ctx: RalphCommand<'_>,
) -> Result<PromptResult, ProviderError> {
    let config = parse_ralph_args(ctx.instructions).map_err(ProviderError::InvalidRequest)?;
    record_user_message(ctx.conversation, ctx.prompt_text);
    persist_session_snapshot(
        ctx.session_store,
        ctx.implementation_name,
        ctx.session_id,
        ctx.sessions,
    )?;

    let recording_conversation = ctx.conversation.clone();
    let sink = ctx.sink.with_observer(Arc::new(move |update| {
        if let SessionUpdate::AgentMessageChunk(chunk) = update {
            let text = match &chunk.content {
                ContentBlock::Text(text) => text.text.clone(),
                _ => String::new(),
            };
            if !text.is_empty() {
                let is_final_response = chunk
                    .message_id
                    .as_ref()
                    .is_some_and(|message_id| message_id.0.starts_with("ee-final-response-"));
                if is_final_response {
                    record_final_response(&recording_conversation, text);
                } else {
                    record_agent_message(&recording_conversation, &text);
                }
            }
        }
    }));

    let snapshot_roots: Vec<PathBuf> = {
        let mut roots = Vec::with_capacity(ctx.workspace_roots.len() + 1);
        roots.push(ctx.workspace.to_path_buf());
        roots.extend(
            ctx.workspace_roots.iter().filter(|root| root.as_path() != ctx.workspace).cloned(),
        );
        roots
    };
    let snapshot_turn = match ctx
        .runtime
        .workspace_snapshots()
        .begin_turn(&ctx.session_id.to_string(), &snapshot_roots)
    {
        Ok(record) => Some(record.turn),
        Err(error) => {
            tracing::warn!(%error, "workspace snapshot capture failed for /ralph");
            None
        }
    };

    let verifier = config.verify_command.as_ref().map(|_| {
        Arc::new(WorkspaceCommandVerifier::new(
            ctx.workspace.to_path_buf(),
            config.verify_timeout,
            ctx.runtime.policy(),
        )) as Arc<dyn crate::ralph::RalphVerifier>
    });
    let strategic_input = StrategicInput {
        validation_workspace: ctx.validation_workspace,
        ..StrategicInput::default()
    };
    let recovery_context = StrategicRecoveryContext::new(
        strategic_input,
        ctx.bundle,
        ctx.implementation_name.to_string(),
    );

    let run_result = run_ralph_loop(
        ctx.runtime,
        RalphRunRequest {
            session_id: ctx.session_id.clone(),
            config: config.clone(),
            sink: sink.clone(),
            client: ctx.client,
            cancel: ctx.cancel,
            recovery_context,
            verifier,
        },
    )
    .await;

    if let Some(turn) = snapshot_turn
        && let Err(error) = ctx.runtime.workspace_snapshots().finish_turn(
            &ctx.session_id.to_string(),
            turn,
            &snapshot_roots,
        )
    {
        tracing::warn!(%error, "workspace snapshot end capture failed for /ralph");
    }

    let events = ctx.runtime.event_snapshot();
    match run_result {
        Ok(outcome) => {
            record_model_transcript_with_ids(
                ctx.model_transcript,
                ctx.model_transcript_ids,
                ctx.runtime.last_turn_transcript_with_ids(),
            );
            let summary = outcome.render_summary(&config);
            let _ = sink.agent_message_chunk(RALPH_COMMAND_NAME, format!("\n{summary}\n"));
            if let Some(final_response) = &outcome.final_response {
                emit_final_response(&sink, final_response, ctx.next_final_response)?;
            }
            let prompt_result = outcome.into_prompt_result();
            let telemetry_outcome = match outcome.stop_reason {
                RalphStopReason::Verified => TelemetryTurnOutcome::Succeeded,
                RalphStopReason::Cancelled => TelemetryTurnOutcome::Cancelled,
                RalphStopReason::MaxIterations
                | RalphStopReason::Stalled
                | RalphStopReason::BudgetExhausted => TelemetryTurnOutcome::Failed,
            };
            let (terminal_state, evidence_ids) =
                outcome.final_response.as_ref().map_or((None, Vec::new()), |response| {
                    (Some(response.completion.state), response.completion.evidence_ids.clone())
                });
            finish_provider_telemetry(
                ctx.telemetry,
                ProviderTelemetryTurn {
                    turn_id: ctx.telemetry_turn,
                    started_at: ctx.telemetry_started_at,
                    events: &events[ctx.telemetry_event_start..],
                    outcome: telemetry_outcome,
                    terminal_state,
                    evidence_ids,
                    usage: prompt_result.usage.as_ref(),
                },
            );
            persist_session_snapshot(
                ctx.session_store,
                ctx.implementation_name,
                ctx.session_id,
                ctx.sessions,
            )?;
            Ok(prompt_result)
        }
        Err(error) => {
            let provider_error = ProviderError::from(error);
            let telemetry_outcome =
                if provider_error.to_string().to_ascii_lowercase().contains("cancel") {
                    TelemetryTurnOutcome::Cancelled
                } else {
                    TelemetryTurnOutcome::Failed
                };
            finish_provider_telemetry(
                ctx.telemetry,
                ProviderTelemetryTurn {
                    turn_id: ctx.telemetry_turn,
                    started_at: ctx.telemetry_started_at,
                    events: &events[ctx.telemetry_event_start..],
                    outcome: telemetry_outcome,
                    terminal_state: None,
                    evidence_ids: Vec::new(),
                    usage: None,
                },
            );
            let _ = persist_session_snapshot(
                ctx.session_store,
                ctx.implementation_name,
                ctx.session_id,
                ctx.sessions,
            );
            Err(provider_error)
        }
    }
}
